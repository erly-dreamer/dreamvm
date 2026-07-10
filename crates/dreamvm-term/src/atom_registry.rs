//! The process-global, immortal, monotonic atom registry -- the load-bearing
//! prerequisite for immediate atoms (task #40 step-b, ADR 0013 section 1.3).
//!
//! # Why this exists
//!
//! Making an atom a tagged-immediate word (`0b011`, ADR 0013 / the N3 playbook
//! section 1.3) means the word carries only a packed *index*, not the canonical
//! `erly_symbols::Atom` (`Arc<str>`). `Term`'s `PartialEq`/`Ord`/`Hash`/`Display`
//! are trait impls with **no atom-table parameter**, so to recover an atom's
//! string / collation key from an immediate word they need a process-global
//! `index -> (Atom, ord0)` table they can reach without threading a runtime
//! handle. `dreamvm-atom-table` cannot serve this: it is a **per-runtime**
//! sharded instance (constructed ~30 places), it recycles indices with a
//! generation counter, and it sits at layer 5 -- *above* `dreamvm-term` (layer
//! 4), so `Term`'s trait impls cannot depend on it. This registry is that
//! missing piece, and it lives here in `dreamvm-term` precisely so the
//! parameterless trait impls can reach it.
//!
//! # The invariants that make immediate atoms sound
//!
//! - **Canonical.** One index per unique atom name, process-wide. Every atom
//!   `Term` routes its index assignment through [`intern`], so
//!   index-equality `<=>` name-equality -- which is what lets an immediate
//!   atom's `Eq` be a bare word compare (OTP `am_X == am_Y`). Two different
//!   `dreamvm-atom-table` instances assign *different* per-shard indices to the
//!   same name; this registry is the single source of index truth that the
//!   immediate word encodes, so those per-runtime indices never leak into atom
//!   identity.
//! - **Immortal + monotonic.** Atoms are never recycled: an index, once
//!   assigned, is valid for the life of the process. This is MORE OTP-faithful
//!   than the per-runtime table's generational recycling (OTP's atom table is
//!   effectively never GC'd; atom GC is experimental and off by default) and it
//!   removes the generation/ABA machinery entirely -- an immediate word needs
//!   no generation bits.
//! - **Stable-address entries.** Each entry is `Box::leak`ed to a `&'static
//!   AtomEntry`, so its address never changes even as the index space grows.
//!   This is what lets [`resolve`] hand out a `&'static AtomEntry` (hence a
//!   `&'static AtomIndex`) that the `Term::view` projection can return as
//!   `ReprView::Atom(&'a AtomIndex)` with **zero downstream churn** -- the
//!   ~320 workspace sites that match `ReprView::Atom(a)` keep borrowing a real
//!   `&AtomIndex`, now pointing into the immortal registry instead of a boxed
//!   payload. (An index-only-by-value arm would have forced edits across all of
//!   them; the immortal registry is what avoids that.)
//!
//! # Concurrency: lock-free reads, locked (rare) writes
//!
//! `resolve` / `ord0` are hot -- an immediate atom's every `view()` resolves the
//! word to its `&'static AtomIndex`, so the multi-scheduler default hammers this
//! path from every core. Interns are rare: one per unique name, and effectively
//! zero after warmup (atoms are immortal, and the hot constant atoms are cached
//! in [`crate::cached_atom`]). The store is split to match that asymmetry:
//!
//! - **Reads take NO lock.** The index space is an append-only array of
//!   exponentially-sized [`Segments`] whose slots are [`OnceLock`]s of the
//!   `Box::leak`ed entries. [`Segments::get`] is two `OnceLock` loads (an
//!   `Acquire` load of each level's initialized-flag, then the value) plus a
//!   little index arithmetic -- pure loads, no atomic RMW, so the shared cache
//!   lines stay in the `Shared` state across every reader instead of bouncing
//!   on a lock word. This replaced a single `RwLock<Vec>` whose per-`view()`
//!   read-lock RMW measured as a net regression on the atom-heavy rows (the
//!   immediate-atom flip's Wall-3 follow-up: `docs/perf/runs/`).
//! - **Writes take the `interns` lock.** Interning a *new* name assigns the next
//!   monotonic index, `Box::leak`s the entry, and publishes it into its segment
//!   slot (a `OnceLock::set`, which `Release`-orders the fully-built entry before
//!   the flag flips). The name->index map lookup for an *already-present* name is
//!   a read-lock (concurrent), so warm re-interns of the same name do not
//!   serialize. A segment slot only ever holds a fully-published entry, so a
//!   reader that races an in-progress intern sees either the finished entry or
//!   an un-set slot (`None`) -- never a torn one.
//!
//! Segments never move or reallocate (each is a fixed boxed slice allocated
//! once), so a `&'static AtomEntry` handed out by [`resolve`] stays valid for
//! the life of the process even as later interns append new segments.
//!
//! # ADR 0004
//!
//! This does not fork identity. The registry maps an index to the canonical
//! `erly_symbols::Atom` (via [`AtomIndex`], which wraps it); `Atom` remains the
//! identity type and the authority for equality/ordering. The registry is an
//! index cache over it -- the exact "in-VM packed handle over a canonical
//! identity" shape ADR 0004 already blesses for `AtomIndex`.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use erly_symbols::Atom;

use crate::AtomIndex;

/// The 24-bit index ceiling (`(1 << 24) - 1`), matching [`AtomIndex`]'s
/// `INDEX_BITS` and `dreamvm-atom-table`'s hard index ceiling. A monotonic,
/// never-recycled registry that reaches this bound is a `system_limit`
/// condition; see [`AtomRegistry::intern_atom`].
const INDEX_CEILING: usize = (1 << 24) - 1;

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

    /// The OTP `ord0` collation key (see [`ord0_of`]).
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
#[inline]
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
    #[inline]
    fn get(&self, index: u32) -> Option<&'static AtomEntry> {
        let (segment, offset) = locate(index as usize);
        // `segment` is `< SEGMENT_COUNT` for every `u32` index (the array covers
        // the whole index space -- see `ceiling_index_fits_the_segments`), so
        // this cannot be out of bounds; `.get` keeps it panic-free regardless.
        let slots = self.segments.get(segment)?.get()?;
        slots.get(offset)?.get().copied()
    }

    /// Publish `entry` at `index`. The caller assigns `index` monotonically under
    /// the registry's write lock, so this is single-writer and each slot is
    /// written exactly once.
    fn publish(&self, index: u32, entry: &'static AtomEntry) {
        let (segment, offset) = locate(index as usize);
        let slots = self.segments[segment]
            .get_or_init(|| (0..segment_len(segment)).map(|_| OnceLock::new()).collect());
        slots[offset]
            .set(entry)
            .expect("append-only registry never republishes an index");
    }
}

/// Name -> canonical index, plus the append cursor. Guards only the rare intern
/// (write) path; `resolve` never touches it.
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
    /// The intern (write) path: name -> index assignment. Read-locked for an
    /// already-present name, write-locked to mint a new one.
    interns: RwLock<Interns>,
}

static REGISTRY: OnceLock<AtomRegistry> = OnceLock::new();

/// The process-global registry singleton.
#[inline]
pub fn global() -> &'static AtomRegistry {
    REGISTRY.get_or_init(AtomRegistry::new)
}

/// Intern `name` into the global registry, returning its canonical [`AtomIndex`].
///
/// Convenience wrapper over [`global`] + [`AtomRegistry::intern`].
#[inline]
pub fn intern(name: &str) -> AtomIndex {
    global().intern(name)
}

/// Intern `atom` into the global registry, returning its canonical [`AtomIndex`].
///
/// Convenience wrapper over [`global`] + [`AtomRegistry::intern_atom`].
#[inline]
pub fn intern_atom(atom: &Atom) -> AtomIndex {
    global().intern_atom(atom)
}

/// Recover the immortal entry for a canonical registry index, or `None` if the
/// index was never assigned. Convenience wrapper over [`global`]. Lock-free.
#[inline]
pub fn resolve(index: u32) -> Option<&'static AtomEntry> {
    global().resolve(index)
}

impl AtomRegistry {
    /// A fresh, empty registry. Use [`global`] for the process singleton; a
    /// standalone instance exists only for tests (isolation from the singleton's
    /// accumulated state).
    fn new() -> Self {
        Self {
            entries: Segments::new(),
            interns: RwLock::new(Interns {
                by_name: HashMap::new(),
            }),
        }
    }

    /// Intern `name`, returning its canonical [`AtomIndex`] (interning if absent).
    pub fn intern(&self, name: &str) -> AtomIndex {
        let atom = name
            .parse::<Atom>()
            .expect("atom_registry::intern called with a name that is not a valid atom");
        self.intern_atom(&atom)
    }

    /// Intern `atom`, returning its canonical [`AtomIndex`] (interning if absent).
    ///
    /// The returned index is the single process-wide identity for the atom's
    /// name: two calls with equal names return equal indices, regardless of
    /// which thread or which `dreamvm-atom-table` instance the caller came from.
    ///
    /// # Panics
    ///
    /// Panics if the registry would exceed the 24-bit [`INDEX_CEILING`]. A
    /// monotonic, never-recycled registry reaching 16M distinct atoms is a
    /// `system_limit` condition and, in single-tenant DREAM, an invariant
    /// violation: the *tabled* atom path (`list_to_atom` via
    /// `dreamvm-atom-table`) enforces the OTP `+t` cap (default 1M) and returns
    /// a typed error long before this bound, so the only way to reach it is
    /// through the untabled `Term::atom` path, which is compile-time bounded.
    /// A hard cap here is a correctness bound (`docs/stewardship/resilience.md`).
    pub fn intern_atom(&self, atom: &Atom) -> AtomIndex {
        let name = atom.as_str();

        // Fast path: read lock, atom already present. The index -> entry read is
        // lock-free, so only the name -> index map needs the (shared) read lock.
        {
            let interns = self.interns.read().expect("atom registry lock poisoned");
            if let Some(&index) = interns.by_name.get(name) {
                drop(interns);
                return self
                    .entries
                    .get(index)
                    .expect("interned index resolves")
                    .atom_index()
                    .clone();
            }
        }

        // Slow path: write lock, insert if still absent (another writer may have
        // beaten us between the read and the write).
        let mut interns = self.interns.write().expect("atom registry lock poisoned");
        if let Some(&index) = interns.by_name.get(name) {
            return self
                .entries
                .get(index)
                .expect("interned index resolves")
                .atom_index()
                .clone();
        }

        let index_usize = interns.by_name.len();
        assert!(
            index_usize <= INDEX_CEILING,
            "atom registry exceeded the 24-bit index ceiling ({INDEX_CEILING} atoms): \
             system_limit -- the tabled path caps at OTP `+t` (default 1M) well before this"
        );
        let index = index_usize as u32;

        let entry: &'static AtomEntry = Box::leak(Box::new(AtomEntry {
            atom_index: AtomIndex::pack(atom.clone(), index, 0),
            ord0: ord0_of(name),
        }));

        // Publish the entry BEFORE recording the name, so any lookup that
        // observes `index` (only ever obtained from an atom word, which does not
        // exist until this returns) resolves a fully-built entry.
        self.entries.publish(index, entry);
        interns.by_name.insert(Box::from(name), index);

        entry.atom_index().clone()
    }

    /// Recover the immortal entry for `index`, or `None` if `index` was never
    /// assigned. Lock-free; the returned reference is valid for the life of the
    /// process.
    #[inline]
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
        self.interns
            .read()
            .expect("atom registry lock poisoned")
            .by_name
            .len()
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
        // new segments to be allocated. This is what lets `Term::view` return
        // `ReprView::Atom(&'a AtomIndex)` borrowing the registry.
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
        // split one atom into two -- a silent BEAM divergence. This is the
        // registry's load-bearing concurrency contract.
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
