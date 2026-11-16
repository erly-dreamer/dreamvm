//! Process-wide atom identities used by immediate atom terms.
//!
//! An atom execution word stores a compact registry index. This module
//! maps that index back to the canonical `erly_symbols::Atom` needed by term
//! comparison, hashing, and formatting.
//!
//! # Guarantees
//!
//! - A name has one process-wide index. Repeated calls through the fixed-name
//!   or fallible dynamic paths return the same identity.
//! - Indices are monotonic and never recycled. Atom entries live for the rest
//!   of the process, so references returned by
//!   [`resolve`](crate::atom_registry::resolve) remain valid.
//! - Identity still belongs to `erly_symbols::Atom`; [`AtomIndex`] is its
//!   compact in-VM handle.
//!
//! Reads by index are lock-free. Interning hashes each name to an independent
//! lookup shard and reserves its monotonic index atomically before publishing
//! into an append-only segmented store. The registry has a 24-bit hard ceiling.
//! Higher-level atom-table policy applies a smaller OTP limit to dynamically
//! created atoms.

use std::collections::{HashMap, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};

use erly_symbols::{Atom, AtomError};

use crate::AtomIndex;

/// The 24-bit index ceiling (`(1 << 24) - 1`), matching [`AtomIndex`]'s
/// `INDEX_BITS` and `dreamvm-atom-table`'s hard index ceiling. A monotonic,
/// never-recycled registry that fills this space reports
/// [`AtomRegistryError::CapacityExceeded`] on the fallible path.
const INDEX_CEILING: usize = (1 << 24) - 1;
const INDEX_CAPACITY: usize = INDEX_CEILING + 1;

/// Name lookup shards. A power of two keeps selection to a mask while giving
/// scheduler-heavy hosts enough independent lock words.
const INTERN_SHARD_COUNT: usize = 64;

const _: () = assert!(
    INTERN_SHARD_COUNT.is_power_of_two(),
    "atom registry shard count must be a power of two"
);

/// Why a dynamic atom could not be added to an [`AtomRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomRegistryError {
    /// The name violates the canonical atom representation's constraints.
    InvalidName(AtomError),
    /// Every representable immediate-atom index has been assigned.
    CapacityExceeded {
        /// The number of distinct names the registry can represent.
        capacity: usize,
    },
}

impl std::fmt::Display for AtomRegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidName(error) => error.fmt(f),
            Self::CapacityExceeded { capacity } => {
                write!(f, "atom registry capacity exceeded ({capacity} atoms)")
            }
        }
    }
}

impl std::error::Error for AtomRegistryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidName(error) => Some(error),
            Self::CapacityExceeded { .. } => None,
        }
    }
}

/// Capacity of segment 0. Later segments double, so segment `s` holds
/// `FIRST_SEGMENT_LEN << s` slots. 64 keeps the first few dozen atoms in one
/// allocation (skipping the degenerate 1/2/4-slot early segments a base of 1
/// would produce) while staying tiny.
const FIRST_SEGMENT_LEN: usize = 64;

/// `log2(FIRST_SEGMENT_LEN)`. Kept in lock-step with [`FIRST_SEGMENT_LEN`] by
/// [`assert_first_segment_len_is_a_power_of_two`].
const FIRST_SEGMENT_SHIFT: u32 = 6;

/// Number of segment slots. Segment `s` covers indices up to
/// `FIRST_SEGMENT_LEN << (s + 1)`; with `FIRST_SEGMENT_LEN == 64`, segment 26
/// already covers the whole `u32` index space, so 32 is comfortable headroom
/// (each unused slot is one empty `OnceLock` -- a machine word). Kept adequate
/// for the 24-bit [`INDEX_CEILING`] by [`ceiling_index_fits_the_segments`].
const SEGMENT_COUNT: usize = 32;

/// Compile-time check that the shift and length stay consistent.
const _: () = assert!(
    FIRST_SEGMENT_LEN == 1 << FIRST_SEGMENT_SHIFT,
    "FIRST_SEGMENT_SHIFT must be log2(FIRST_SEGMENT_LEN)"
);

/// One immortal registry entry: the canonical [`AtomIndex`] for a name plus its
/// OTP `ord0` collation key.
///
/// Entries are `Box::leak`ed, so `&'static AtomEntry` references handed out by
/// [`AtomRegistry::resolve`] are valid for the life of the process and never
/// move as the index space grows.
#[derive(Debug)]
pub struct AtomEntry {
    /// The canonical identity: the `erly_symbols::Atom` (`Arc<str>`) packed with
    /// this registry's monotonic index (generation 0 -- atoms never recycle).
    atom_index: AtomIndex,
    /// The OTP `ord0` collation key: the first up-to-4 name bytes packed with
    /// OTP's staggered-shift formula, for lexicographic atom ordering without a
    /// full string compare (BEAM's ord0-then-memcmp). See [`ord0_of`].
    ord0: u32,
}

impl AtomEntry {
    /// The canonical [`AtomIndex`] (carries the `Atom` and the registry index).
    #[inline]
    pub fn atom_index(&self) -> &AtomIndex {
        &self.atom_index
    }

    /// The canonical atom name.
    #[inline]
    pub fn name(&self) -> &str {
        self.atom_index.atom().as_str()
    }

    /// The monotonic registry index (the value an immediate atom word encodes).
    #[inline]
    pub fn index(&self) -> u32 {
        self.atom_index.index()
    }

    /// The OTP `ord0` collation key used as the first atom-ordering comparison.
    #[inline]
    pub fn ord0(&self) -> u32 {
        self.ord0
    }
}

/// The lock-free, append-only index -> entry store.
///
/// A fixed array of exponentially-sized segments (boxcar/elsa shape). Segment
/// `s` is a `Box<[OnceLock<&'static AtomEntry>]>` of `FIRST_SEGMENT_LEN << s`
/// slots, itself published through a `OnceLock` so both the segment pointer and
/// each entry pointer are handed to readers via lock-free `OnceLock` loads.
/// Segments and entries are immortal (never freed, never moved), so every
/// reference the store hands out is `&'static`.
struct Segments {
    segments: [OnceLock<Box<[OnceLock<&'static AtomEntry>]>>; SEGMENT_COUNT],
}

/// Locate the `(segment, offset)` an index lives at. `O(1)`: a count-leading-
/// zeros to pick the segment, a subtract to find the offset within it.
///
/// With `pos = index + FIRST_SEGMENT_LEN`, `segment = floor(log2(pos)) -
/// FIRST_SEGMENT_SHIFT` and `offset = pos - 2^floor(log2(pos))`. This maps
/// `[0, 64) -> seg 0`, `[64, 192) -> seg 1`, `[192, 448) -> seg 2`, ... with
/// segment `s` spanning `FIRST_SEGMENT_LEN << s` indices.
#[inline(always)]
fn locate(index: usize) -> (usize, usize) {
    let pos = index + FIRST_SEGMENT_LEN;
    let hi = (usize::BITS - 1 - pos.leading_zeros()) as usize; // floor(log2(pos))
    (hi - FIRST_SEGMENT_SHIFT as usize, pos - (1 << hi))
}

/// The slot count of segment `s`.
#[inline]
fn segment_len(segment: usize) -> usize {
    FIRST_SEGMENT_LEN << segment
}

impl Segments {
    fn new() -> Self {
        Self {
            segments: std::array::from_fn(|_| OnceLock::new()),
        }
    }

    /// Recover the entry at `index`, or `None` if it was never published.
    /// Lock-free: two `OnceLock` loads plus [`locate`]'s arithmetic.
    #[inline(always)]
    fn get(&self, index: u32) -> Option<&'static AtomEntry> {
        let (segment, offset) = locate(index as usize);
        // `segment` is `< SEGMENT_COUNT` for every `u32` index (the array covers
        // the whole index space -- see `ceiling_index_fits_the_segments`), so
        // this cannot be out of bounds; `.get` keeps it panic-free regardless.
        let slots = self.segments.get(segment)?.get()?;
        slots.get(offset)?.get().copied()
    }

    /// Publish `entry` at `index`. The registry reserves each monotonic index
    /// exactly once, so each slot still has one writer even when different name
    /// shards publish concurrently.
    fn publish(&self, index: u32, entry: &'static AtomEntry) {
        let (segment, offset) = locate(index as usize);
        let slots = self.segments[segment]
            .get_or_init(|| (0..segment_len(segment)).map(|_| OnceLock::new()).collect());
        slots[offset]
            .set(entry)
            .expect("append-only registry never republishes an index");
    }
}

/// One cache-line-separated name -> canonical-index shard.
#[repr(align(64))]
struct Interns {
    /// Name -> canonical monotonic index. The key is an owned `Box<str>` so the
    /// map does not borrow a leaked entry's `Arc<str>` and interning does not
    /// double-allocate the name on the hot (already-present) path.
    by_name: HashMap<Box<str>, u32>,
}

/// The process-global atom registry. See the [module docs](self).
pub struct AtomRegistry {
    /// Lock-free index -> immortal entry (the hot `resolve` path).
    entries: Segments,
    /// The intern path: a name touches only its selected lookup shard.
    interns: [RwLock<Interns>; INTERN_SHARD_COUNT],
    /// Process-local randomized shard selection, shared by every lookup.
    shard_hasher: RandomState,
    /// Monotonic index reservation.
    next_index: AtomicUsize,
    /// Entries fully published into both the index store and a name shard.
    entry_count: AtomicUsize,
    /// Maximum number of entries. The process singleton uses the full 24-bit
    /// immediate-atom space; tests use smaller registries to cover exhaustion.
    capacity: usize,
}

static REGISTRY: OnceLock<AtomRegistry> = OnceLock::new();

#[cold]
#[inline(never)]
fn init_global() -> &'static AtomRegistry {
    REGISTRY.get_or_init(AtomRegistry::new)
}

/// The process-global registry singleton.
#[inline(always)]
pub fn global() -> &'static AtomRegistry {
    match REGISTRY.get() {
        Some(reg) => reg,
        None => init_global(),
    }
}

/// Intern `name` into the global registry, returning its canonical [`AtomIndex`].
///
/// Convenience wrapper over [`global`] + [`AtomRegistry::intern`].
#[inline]
pub fn intern(name: &str) -> AtomIndex {
    global().intern(name)
}

/// Intern `name` into the global registry, returning only its 24-bit monotonic
/// registry index without cloning an [`AtomIndex`] (`Arc<str>`) on shard hits.
#[inline]
pub fn intern_index(name: &str) -> u32 {
    global().intern_index(name)
}

/// Fallibly intern a dynamic `name` into the global registry.
///
/// VM-owned atom tables use this path so process-wide immediate-term capacity
/// exhaustion remains a typed error. Fixed protocol atoms may keep using the
/// infallible constructor because an invalid fixed name is a programming error.
///
/// # Errors
///
/// Returns [`AtomRegistryError::InvalidName`] if `name` does not parse as a
/// valid `erly_symbols::Atom`, or [`AtomRegistryError::CapacityExceeded`] if
/// the registry's 24-bit index space is already full.
#[inline]
pub fn try_intern(name: &str) -> Result<AtomIndex, AtomRegistryError> {
    global().try_intern(name)
}

/// Intern `atom` into the global registry, returning its canonical [`AtomIndex`].
///
/// Convenience wrapper over [`global`] + [`AtomRegistry::intern_atom`].
#[inline]
pub fn intern_atom(atom: &Atom) -> AtomIndex {
    global().intern_atom(atom)
}

/// Fallibly intern a dynamic canonical atom into the global registry.
///
/// # Errors
///
/// Returns [`AtomRegistryError::CapacityExceeded`] if the registry's 24-bit
/// index space is already full. `atom` is already a valid canonical [`Atom`],
/// so [`AtomRegistryError::InvalidName`] cannot occur on this path.
#[inline]
pub fn try_intern_atom(atom: &Atom) -> Result<AtomIndex, AtomRegistryError> {
    global().try_intern_atom(atom)
}

/// Recover the immortal entry for a canonical registry index, or `None` if the
/// index was never assigned. Convenience wrapper over [`global`]. Lock-free.
#[inline(always)]
pub fn resolve(index: u32) -> Option<&'static AtomEntry> {
    global().resolve(index)
}

impl AtomRegistry {
    /// A fresh, empty registry. Use [`global`] for the process singleton; a
    /// standalone instance exists only for tests (isolation from the singleton's
    /// accumulated state).
    fn new() -> Self {
        Self::with_capacity(INDEX_CAPACITY)
    }

    fn with_capacity(capacity: usize) -> Self {
        assert!(capacity <= INDEX_CAPACITY, "registry capacity fits 24 bits");
        Self {
            entries: Segments::new(),
            interns: std::array::from_fn(|_| {
                RwLock::new(Interns {
                    by_name: HashMap::new(),
                })
            }),
            shard_hasher: RandomState::new(),
            next_index: AtomicUsize::new(0),
            entry_count: AtomicUsize::new(0),
            capacity,
        }
    }

    #[inline]
    fn shard_index(&self, name: &str) -> usize {
        self.shard_hasher.hash_one(name) as usize & (INTERN_SHARD_COUNT - 1)
    }

    /// Intern `name`, returning its canonical [`AtomIndex`] (interning if absent).
    ///
    /// # Panics
    ///
    /// Panics if `name` is invalid or the registry is full. Use a VM atom table
    /// for dynamic names; it applies VM policy and uses the fallible registry
    /// path internally.
    pub fn intern(&self, name: &str) -> AtomIndex {
        self.try_intern(name)
            .expect("atom_registry::intern requires a valid fixed atom within registry capacity")
    }

    /// Return the canonical 24-bit registry index for `name` without cloning
    /// [`AtomIndex`] (`Arc<str>`) when already interned.
    ///
    /// # Panics
    ///
    /// Panics if `name` is invalid, the registry is full, or a registry lock
    /// is poisoned.
    #[inline]
    pub fn intern_index(&self, name: &str) -> u32 {
        let shard = &self.interns[self.shard_index(name)];
        {
            let interns = shard.read().expect("atom registry shard lock poisoned");
            if let Some(&index) = interns.by_name.get(name) {
                return index;
            }
        }
        self.intern(name).index()
    }

    /// Intern a dynamic name without panicking on invalid input or exhaustion.
    ///
    /// # Errors
    ///
    /// Returns [`AtomRegistryError::InvalidName`] if `name` does not parse as
    /// a valid `erly_symbols::Atom`, or [`AtomRegistryError::CapacityExceeded`]
    /// if the registry is full (see
    /// [`try_intern_atom`](Self::try_intern_atom)).
    ///
    /// # Panics
    ///
    /// Panics if the selected name shard's lock is poisoned or an interned
    /// index does not resolve to its published entry. New-name insertion has
    /// the same bookkeeping invariants as [`try_intern_atom`](Self::try_intern_atom).
    pub fn try_intern(&self, name: &str) -> Result<AtomIndex, AtomRegistryError> {
        // Existing names already passed canonical atom validation. Avoid creating
        // another text owner or entering an allocation scope on this hit.
        let shard = &self.interns[self.shard_index(name)];
        {
            let interns = shard.read().expect("atom registry shard lock poisoned");
            if let Some(&index) = interns.by_name.get(name) {
                return Ok(self
                    .entries
                    .get(index)
                    .expect("interned index resolves")
                    .atom_index()
                    .clone());
            }
        }
        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Atom, || {
            let atom = name
                .parse::<Atom>()
                .map_err(AtomRegistryError::InvalidName)?;
            self.try_intern_atom(&atom)
        })
    }

    /// Intern `atom`, returning its canonical [`AtomIndex`] (interning if absent).
    ///
    /// The returned index is the single process-wide identity for the atom's
    /// name: two calls with equal names return equal indices, regardless of
    /// which thread or which `dreamvm-atom-table` instance the caller came from.
    ///
    /// # Panics
    ///
    /// Panics if the registry is full. This constructor is for fixed atoms and
    /// identities already admitted by a VM. Dynamic names enter through the
    /// VM atom table, which returns a typed error.
    pub fn intern_atom(&self, atom: &Atom) -> AtomIndex {
        self.try_intern_atom(atom)
            .expect("atom_registry::intern_atom requires registry capacity for a fixed atom")
    }

    /// Intern a dynamic canonical atom without panicking on exhaustion.
    ///
    /// # Errors
    ///
    /// Returns [`AtomRegistryError::CapacityExceeded`] when every index in
    /// this registry's `capacity` has already been reserved by a prior
    /// intern.
    ///
    /// # Panics
    ///
    /// Panics if a name shard's `RwLock` is poisoned -- i.e. another thread
    /// panicked while holding the same shard's lock -- or if an internal
    /// bookkeeping invariant is violated (a just-reserved index fails to
    /// resolve, or the append-only segment store observes its monotonic index
    /// already published). Both are internal consistency invariants of the
    /// registry, not conditions `name` or `atom` can trigger through ordinary
    /// use.
    pub fn try_intern_atom(&self, atom: &Atom) -> Result<AtomIndex, AtomRegistryError> {
        let name = atom.as_str();
        let shard = &self.interns[self.shard_index(name)];

        // Fast path: only this name's shard is read-locked. The index -> entry
        // read remains lock-free.
        {
            let interns = shard.read().expect("atom registry shard lock poisoned");
            if let Some(&index) = interns.by_name.get(name) {
                drop(interns);
                return Ok(self
                    .entries
                    .get(index)
                    .expect("interned index resolves")
                    .atom_index()
                    .clone());
            }
        }

        // Slow path: write-lock only the selected shard, then insert if another
        // writer did not beat us between locks.
        let mut interns = shard.write().expect("atom registry shard lock poisoned");
        if let Some(&index) = interns.by_name.get(name) {
            return Ok(self
                .entries
                .get(index)
                .expect("interned index resolves")
                .atom_index()
                .clone());
        }

        let index_usize = self
            .next_index
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |next| {
                (next < self.capacity).then_some(next + 1)
            })
            .map_err(|_| AtomRegistryError::CapacityExceeded {
                capacity: self.capacity,
            })?;
        let index = index_usize as u32;

        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Atom, || {
            let entry: &'static AtomEntry = Box::leak(Box::new(AtomEntry {
                atom_index: AtomIndex::pack(atom.clone(), index, 0),
                ord0: ord0_of(name),
            }));

            // Publish the entry BEFORE recording the name, so any lookup that
            // observes `index` (only ever obtained from an atom word, which does not
            // exist until this returns) resolves a fully-built entry.
            self.entries.publish(index, entry);
            interns.by_name.insert(Box::from(name), index);
            self.entry_count.fetch_add(1, Ordering::Release);

            Ok(entry.atom_index().clone())
        })
    }

    /// Recover the immortal entry for `index`, or `None` if `index` was never
    /// assigned. Lock-free; the returned reference is valid for the life of the
    /// process.
    #[inline(always)]
    pub fn resolve(&self, index: u32) -> Option<&'static AtomEntry> {
        self.entries.get(index)
    }

    /// The OTP `ord0` collation key for `index`, or `None` if unassigned.
    #[inline]
    pub fn ord0(&self, index: u32) -> Option<u32> {
        self.resolve(index).map(AtomEntry::ord0)
    }

    /// The number of distinct atoms interned so far.
    pub fn len(&self) -> usize {
        self.entry_count.load(Ordering::Acquire)
    }

    /// Whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Compute the OTP-compatible `ord0` collation key for an atom name.
///
/// Packs the first up-to-4 bytes with OTP's staggered-shift formula
/// `(c[0] << 23) + (c[1] << 15) + (c[2] << 7) + (c[3] >> 1)` (missing bytes
/// treated as `0`). The shifts space the bytes so a signed difference of two
/// ord0 values reproduces lexicographic order without byte-boundary aliasing,
/// and leave the sign bit clear so the subtraction never overflows into it.
/// Verified against OTP `erts/emulator/beam/atom.c:173-184`.
///
/// This duplicates `dreamvm-atom-table`'s `ord0_of` by necessity: that crate is
/// at layer 5 (above `dreamvm-term`), so it cannot be imported here. The formula
/// is a small, frozen, OTP-defined pure function; both copies are pinned to the
/// same OTP source and guarded by the same collation tests.
fn ord0_of(name: &str) -> u32 {
    let b = name.as_bytes();
    let byte = |i: usize| -> u32 { u32::from(if i < b.len() { b[i] } else { 0 }) };
    (byte(0) << 23) + (byte(1) << 15) + (byte(2) << 7) + (byte(3) >> 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assert_first_segment_len_is_a_power_of_two() {
        assert_eq!(FIRST_SEGMENT_LEN, 1 << FIRST_SEGMENT_SHIFT);
    }

    #[test]
    fn locate_maps_indices_to_the_expected_segments() {
        // Segment 0 spans [0, 64), segment 1 [64, 192), segment 2 [192, 448).
        assert_eq!(locate(0), (0, 0));
        assert_eq!(locate(63), (0, 63));
        assert_eq!(locate(64), (1, 0));
        assert_eq!(locate(191), (1, 127));
        assert_eq!(locate(192), (2, 0));
        assert_eq!(locate(447), (2, 255));
        // Every offset stays inside its segment's slot count.
        for index in [0usize, 1, 63, 64, 65, 191, 192, 1000, 100_000] {
            let (segment, offset) = locate(index);
            assert!(offset < segment_len(segment), "offset in range for {index}");
        }
    }

    #[test]
    fn ceiling_index_fits_the_segments() {
        // The registry's own 24-bit ceiling -- and every u32 index -- must land
        // in a segment slot the fixed array actually has.
        let (segment, _) = locate(INDEX_CEILING);
        assert!(
            segment < SEGMENT_COUNT,
            "ceiling segment {segment} in bounds"
        );
        let (segment, _) = locate(u32::MAX as usize);
        assert!(
            segment < SEGMENT_COUNT,
            "u32::MAX segment {segment} in bounds"
        );
    }

    #[test]
    fn intern_same_name_twice_returns_canonical_equal_index() {
        let reg = AtomRegistry::new();
        let a = reg.intern("ok");
        let b = reg.intern("ok");
        // Canonical: equal names -> equal packed index (identity), not just
        // equal-by-string. This is the property immediate-atom `Eq` relies on:
        // index-equality <=> name-equality.
        assert_eq!(
            a.index(),
            b.index(),
            "same name must get the same registry index"
        );
        assert_eq!(a, b);
    }

    #[test]
    fn intern_different_names_get_distinct_monotonic_indices() {
        let reg = AtomRegistry::new();
        let a = reg.intern("alpha");
        let b = reg.intern("beta");
        let c = reg.intern("gamma");
        assert_eq!(a.index(), 0);
        assert_eq!(b.index(), 1);
        assert_eq!(c.index(), 2);
        assert_ne!(a.index(), b.index());
    }

    #[test]
    fn dynamic_intern_reports_capacity_without_panicking_or_mutating() {
        let reg = AtomRegistry::with_capacity(2);
        reg.try_intern("first").unwrap();
        reg.try_intern("second").unwrap();

        assert_eq!(
            reg.try_intern("third"),
            Err(AtomRegistryError::CapacityExceeded { capacity: 2 })
        );
        assert_eq!(reg.len(), 2);
        assert!(reg.resolve(2).is_none());
        assert_eq!(reg.try_intern("first").unwrap().index(), 0);
    }

    #[test]
    fn dynamic_intern_preserves_atom_validation_error() {
        let reg = AtomRegistry::with_capacity(1);
        let too_long = "a".repeat(256);

        assert_eq!(
            reg.try_intern(&too_long),
            Err(AtomRegistryError::InvalidName(AtomError::TooLong))
        );
        assert!(reg.is_empty());
    }

    #[test]
    fn resolve_round_trips_name_and_index() {
        let reg = AtomRegistry::new();
        let idx = reg.intern("hello_world");
        let entry = reg.resolve(idx.index()).expect("just interned");
        assert_eq!(entry.name(), "hello_world");
        assert_eq!(entry.index(), idx.index());
        assert_eq!(entry.atom_index(), &idx);
    }

    #[test]
    fn resolve_unassigned_index_is_none() {
        let reg = AtomRegistry::new();
        reg.intern("only");
        assert!(reg.resolve(1).is_none(), "index 1 was never assigned");
        assert!(reg.resolve(999).is_none());
        // An index far past the ceiling's first segment is still cleanly None,
        // not a panic.
        assert!(reg.resolve(1_000_000).is_none());
    }

    #[test]
    fn ord0_matches_the_otp_staggered_shift_formula() {
        let reg = AtomRegistry::new();
        let idx = reg.intern("abcd");
        // OTP packs "abcd" as (0x61<<23)+(0x62<<15)+(0x63<<7)+(0x64>>1) =
        // 0x30B131B2 (erts/emulator/beam/atom.c:173-184).
        let expected = (u32::from(b'a') << 23)
            + (u32::from(b'b') << 15)
            + (u32::from(b'c') << 7)
            + (u32::from(b'd') >> 1);
        assert_eq!(expected, 0x30B1_31B2);
        assert_eq!(reg.ord0(idx.index()), Some(expected));
    }

    #[test]
    fn ord0_preserves_lexicographic_order_for_short_and_differing_names() {
        let reg = AtomRegistry::new();
        // "apple" < "zebra": ord0 must reflect it (first byte differs).
        let apple = reg.ord0(reg.intern("apple").index()).unwrap();
        let zebra = reg.ord0(reg.intern("zebra").index()).unwrap();
        assert!(apple < zebra);
        // Short name zero-pads the missing bytes (OTP `for(; i<4; ++i) c[i]=0`).
        let ab = reg.ord0(reg.intern("ab").index()).unwrap();
        assert_eq!(ab, (u32::from(b'a') << 23) + (u32::from(b'b') << 15));
    }

    #[test]
    fn resolved_reference_stays_valid_across_further_interns() {
        // The immortal / stable-address invariant: a `&'static AtomEntry` handed
        // out by `resolve` must remain valid even after many more interns force
        // new segments to be allocated. Scoped execution-word projections
        // may borrow the entry while the registry grows.
        let reg = AtomRegistry::new();
        let first = reg.resolve(reg.intern("first").index()).unwrap();
        let first_name_ptr = first.name().as_ptr();
        for i in 0..10_000 {
            reg.intern(&format!("filler_{i}"));
        }
        // The original reference is still readable and unmoved.
        assert_eq!(first.name(), "first");
        assert_eq!(first.name().as_ptr(), first_name_ptr, "entry must not move");
    }

    #[test]
    fn spans_multiple_segments_and_resolves_every_index() {
        // Cross several segment boundaries (0..64, 64..192, 192..448, ...) and
        // confirm every interned index resolves to the right entry -- exercises
        // the segment allocation + publication under the append cursor.
        let reg = AtomRegistry::new();
        let count = 2000; // well into segment 4
        for i in 0..count {
            let idx = reg.intern(&format!("atom_{i}"));
            assert_eq!(idx.index(), i);
        }
        assert_eq!(reg.len(), count as usize);
        for i in 0..count {
            let entry = reg.resolve(i).expect("every interned index resolves");
            assert_eq!(entry.name(), format!("atom_{i}"));
            assert_eq!(entry.index(), i);
        }
        // One past the last remains unassigned.
        assert!(reg.resolve(count).is_none());
    }

    #[test]
    fn concurrent_interns_agree_on_the_canonical_index() {
        use std::sync::Arc;
        use std::thread;

        // The canonicality guarantee under contention: every thread interning
        // the same name must observe the SAME index. If two threads could mint
        // two indices for one name, immediate-atom identity (word == word) would
        // split one atom into two -- a silent BEAM divergence. That is the
        // registry's concurrency contract, and this test is what holds it.
        let reg = Arc::new(AtomRegistry::new());
        let names: Vec<String> = (0..64).map(|i| format!("shared_{i}")).collect();
        let names = Arc::new(names);

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let reg = Arc::clone(&reg);
                let names = Arc::clone(&names);
                thread::spawn(move || {
                    names
                        .iter()
                        .map(|n| (n.clone(), reg.intern(n).index()))
                        .collect::<Vec<_>>()
                })
            })
            .collect();

        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        // All threads must agree on the index for any given name.
        let mut canonical: HashMap<String, u32> = HashMap::new();
        for thread_result in &results {
            for (name, index) in thread_result {
                let entry = canonical.entry(name.clone()).or_insert(*index);
                assert_eq!(*entry, *index, "threads disagree on the index for {name:?}");
            }
        }
        // Exactly 64 distinct atoms were interned, no duplicates minted.
        assert_eq!(reg.len(), 64);
    }

    #[test]
    fn disjoint_existing_names_do_not_share_an_intern_lock() {
        use std::sync::Arc;
        use std::sync::mpsc;
        use std::thread;
        use std::time::Duration;

        let reg = Arc::new(AtomRegistry::new());
        let first = "locked_shard";
        let first_shard = reg.shard_index(first);
        let second = (0..10_000)
            .map(|i| format!("other_shard_{i}"))
            .find(|name| reg.shard_index(name) != first_shard)
            .expect("randomized registry has another shard");
        reg.intern(first);
        let second_index = reg.intern(&second);

        let held = reg.interns[first_shard].write().expect("first shard lock");
        let (tx, rx) = mpsc::channel();
        let worker_registry = Arc::clone(&reg);
        let worker_name = second.clone();
        let worker = thread::spawn(move || {
            tx.send(worker_registry.intern(&worker_name).index())
                .expect("receiver remains live");
        });

        let observed = rx.recv_timeout(Duration::from_secs(2));
        drop(held);
        worker.join().expect("lookup worker");
        assert_eq!(
            observed.expect("another shard must not wait for the held lock"),
            second_index.index()
        );
    }

    #[test]
    fn concurrent_unique_interns_respect_the_exact_capacity() {
        use std::collections::HashSet;
        use std::sync::Arc;
        use std::thread;

        const CAPACITY: usize = 32;
        let reg = Arc::new(AtomRegistry::with_capacity(CAPACITY));
        let workers: Vec<_> = (0..8)
            .map(|worker| {
                let reg = Arc::clone(&reg);
                thread::spawn(move || {
                    (0..16)
                        .filter_map(|item| {
                            reg.try_intern(&format!("capacity_{worker}_{item}"))
                                .ok()
                                .map(|atom| atom.index())
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();

        let indices: Vec<_> = workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("capacity worker"))
            .collect();
        let unique: HashSet<_> = indices.iter().copied().collect();
        assert_eq!(indices.len(), CAPACITY);
        assert_eq!(unique.len(), CAPACITY);
        assert_eq!(reg.len(), CAPACITY);
        assert_eq!(unique, (0..CAPACITY as u32).collect());
    }

    #[test]
    fn concurrent_reads_race_a_writer_without_tearing() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::thread;

        // Readers resolving indices while a writer appends new atoms must only
        // ever see fully-built entries (or `None` for a not-yet-published slot),
        // never a torn one. This is the lock-free read path's core contract.
        let reg = Arc::new(AtomRegistry::new());
        let stop = Arc::new(AtomicBool::new(false));

        let readers: Vec<_> = (0..4)
            .map(|_| {
                let reg = Arc::clone(&reg);
                let stop = Arc::clone(&stop);
                thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        for i in 0..500u32 {
                            if let Some(entry) = reg.resolve(i) {
                                // If it resolves, the name must be well-formed and
                                // its index must match -- proof it is not torn.
                                assert_eq!(entry.index(), i);
                                assert_eq!(entry.name(), format!("racer_{i}"));
                            }
                        }
                    }
                })
            })
            .collect();

        for i in 0..500 {
            let idx = reg.intern(&format!("racer_{i}"));
            assert_eq!(idx.index(), i);
        }
        stop.store(true, Ordering::Relaxed);
        for r in readers {
            r.join().unwrap();
        }
        assert_eq!(reg.len(), 500);
    }
}
