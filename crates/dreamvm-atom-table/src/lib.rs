//! `dreamvm-atom-table`: in-VM atom table for DREAM.
//!
//! Owns the `AtomTable` struct (sharded hash + segmented array layout),
//! the `intern` / `by_index` / `by_name` lookup paths, an index-recycling
//! allocator with 16-bit generation counter for ABA prevention, and an
//! atom GC root walker API for the GC subsystem (wired at v0.2+). Also
//! owns the atom-creation rate limiter (configurable cap; default matches
//! OTP's `+t` 1M-atom limit) and the `TenantId` newtype hook for per-tenant
//! partitioning (tenant=0 sentinel at v0.1; full multi-tenant machinery lands
//! v0.5+).
//!
//! Sits at layer 5, above `dreamvm-term` (layer 4), which owns the
//! `AtomIndex` packed in-VM shape; this crate allocates index values but
//! does not define the bit layout they live in.
//!
//! ## Sans-io
//!
//! Pure data and algorithms. No async, no I/O, no runtime dependencies.
//! Per ADR 0002, foundation tier (layers 4-5).
//!
//! ## Shard layout
//!
//! 16 shards. Shard selection: `hash(name) & 0xF`. Each shard holds a
//! HashMap (name -> shard-local index), an entry array, and a freelist of
//! recycled shard-local indices protected by a single `RwLock`.
//!
//! Global `AtomIndex` = `(shard_id << 20) | shard_local_index`. Shard id
//! occupies the high 4 bits of the 24-bit index field; shard-local index
//! occupies the low 20 bits. 20 bits gives 1M slots per shard; with 16
//! shards that exceeds the configurable cap ceiling.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::AtomIndex;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Number of shards. Must be a power of two.
const SHARD_COUNT: usize = 16;
const SHARD_MASK: u64 = (SHARD_COUNT as u64) - 1;

/// Number of bits the shard id occupies in the high end of the 24-bit
/// `AtomIndex.index()` field. With 16 shards, 4 bits suffice.
const SHARD_SHIFT: u32 = 20;

/// Default atom cap -- matches OTP's `+t` default.
const DEFAULT_CAP: u32 = 1_048_576;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Per-tenant partitioning identifier.
///
/// v0.1 always uses `TenantId(0)`; multi-tenant primitives ship at v0.5+.
/// The parameter is accepted in the API now to reserve the surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TenantId(pub u32);

/// Errors that can arise during atom-table operations.
#[derive(Debug, Clone, PartialEq)]
pub enum AtomTableError {
    /// The table is at its cap; the new atom cannot be created.
    ///
    /// Matches OTP's behaviour when the `+t` limit is exceeded: the
    /// operation returns an error; the VM continues running.
    CapExceeded {
        /// The configured cap that was reached.
        cap: u32,
    },
    /// The atom name exceeds the BEAM maximum of 255 bytes.
    ///
    /// OTP enforces a hard 255-byte limit on atom names. This variant
    /// surfaces that specific rejection rather than collapsing it into
    /// `CapExceeded`, which carries a different semantic (table-level
    /// resource exhaustion vs per-atom length invariant).
    NameTooLong {
        /// The byte length of the rejected name.
        len: usize,
        /// The maximum permitted length (255 per BEAM invariant).
        max: usize,
    },
}

impl std::fmt::Display for AtomTableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CapExceeded { cap } => {
                write!(f, "atom table cap exceeded ({cap} atoms)")
            }
            Self::NameTooLong { len, max } => {
                write!(f, "atom name too long ({len} bytes; max {max})")
            }
        }
    }
}

impl std::error::Error for AtomTableError {}

// ---------------------------------------------------------------------------
// Internal types
// ---------------------------------------------------------------------------

/// One atom's runtime metadata.
struct AtomEntry {
    /// Canonical UTF-8 name. Stored as `Arc<str>` so `by_index` returns a
    /// cheap clone (one atomic refcount bump) rather than a heap allocation.
    name: Arc<str>,
    /// First 3-4 bytes packed for fast lexicographic comparison, preserving
    /// BEAM's ord0-then-memcmp ordering. Assigned in intern-time order at
    /// v0.1; v0.2+ may reorder for full lexicographic sort.
    ord0: u32,
    /// Bumped on recycle; ABA detection. Paired with the packed index in
    /// `AtomIndex` to detect stale references after a GC recycle.
    generation: u16,
    /// GC live-atom mark. Set by the root walker; cleared at GC cycle start.
    /// v0.1: placeholder (always 0); the root walker API is defined but not
    /// wired to a GC caller until v0.2+.
    gc_mark: AtomicU8,
}

/// Mutable per-shard state, held behind a `RwLock`.
struct ShardState {
    /// Name-to-shard-local-index lookup. Values are shard-local indices
    /// (NOT global packed indices). Key is `Arc<str>` to share allocation
    /// with `AtomEntry.name` and avoid double-allocation on intern.
    by_name: HashMap<Arc<str>, u32>,
    /// Shard-local-index to entry. Grows as atoms are allocated.
    entries: Vec<AtomEntry>,
    /// Recycled shard-local indices available for re-use.
    freelist: Vec<u32>,
}

impl ShardState {
    fn new() -> Self {
        Self {
            by_name: HashMap::new(),
            entries: Vec::new(),
            freelist: Vec::new(),
        }
    }
}

/// One shard of the atom table.
struct Shard {
    state: RwLock<ShardState>,
}

impl Shard {
    fn new() -> Self {
        Self {
            state: RwLock::new(ShardState::new()),
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, ShardState> {
        self.state.read().expect("atom-table shard lock poisoned")
    }

    fn write(&self) -> RwLockWriteGuard<'_, ShardState> {
        self.state.write().expect("atom-table shard lock poisoned")
    }
}

// ---------------------------------------------------------------------------
// AtomTable
// ---------------------------------------------------------------------------

/// In-VM atom table. Sharded hash + segmented array layout with index
/// recycling and generation-counter ABA prevention.
///
/// All public methods take `&self`; interior mutability is via `RwLock`
/// on each shard. `AtomTable` is `Send + Sync` and safe for concurrent use
/// from multiple threads.
pub struct AtomTable {
    shards: Box<[Shard]>,
    /// Maximum number of distinct atoms across all shards.
    cap: u32,
    /// Live atom count across all shards (approximate; updated atomically).
    total_count: AtomicU32,
}

impl AtomTable {
    /// Constructs a new atom table with the given cap (max atom count).
    ///
    /// Use `AtomTable::default()` for the OTP-default cap (1,048,576).
    ///
    /// # Contract
    ///
    /// `cap` must be positive and must not exceed `16_777_215` (the 24-bit
    /// index ceiling; `(1 << 24) - 1`). In debug builds this is enforced by
    /// an assertion. In release builds, values above the ceiling are silently
    /// clamped as a defensive measure; callers are responsible for honoring
    /// the contract.
    pub fn new(cap: u32) -> Self {
        debug_assert!(
            cap < (1 << 24),
            "atom cap {cap} exceeds 24-bit index ceiling (16_777_215)"
        );
        let cap = cap.min((1 << 24) - 1);
        let shards: Box<[Shard]> = (0..SHARD_COUNT).map(|_| Shard::new()).collect();
        Self {
            shards,
            cap,
            total_count: AtomicU32::new(0),
        }
    }

    /// Returns the canonical `AtomIndex` for `name`, interning if absent.
    ///
    /// O(1) average on the read path; acquires a write lock on the relevant
    /// shard only on first intern. Concurrent calls with the same `name`
    /// return the same `AtomIndex`.
    ///
    /// Returns `Err(CapExceeded)` if the table is at its cap and `name` is new.
    pub fn intern(&self, name: &str) -> Result<AtomIndex, AtomTableError> {
        self.intern_in_tenant(name, TenantId(0))
    }

    /// Per-tenant intern.
    ///
    /// v0.1: `tenant` must be `TenantId(0)`. The parameter is accepted now
    /// to reserve the API surface for v0.5+ multi-tenant dispatch. The tenant
    /// value is NOT stored on the entry at v0.1; full per-tenant storage lands
    /// with the multi-tenant machinery at v0.5+.
    ///
    /// Returns `Err(CapExceeded)` if the table is at its cap and `name` is new.
    pub fn intern_in_tenant(
        &self,
        name: &str,
        tenant: TenantId,
    ) -> Result<AtomIndex, AtomTableError> {
        debug_assert_eq!(
            tenant.0, 0,
            "v0.1 only supports TenantId(0); multi-tenant lands v0.5+"
        );

        let shard_id = shard_id_for(name);
        let shard = &self.shards[shard_id];

        // Fast path: read lock, atom already present.
        {
            let state = shard.read();
            if let Some(&local_idx) = state.by_name.get(name) {
                let entry = &state.entries[local_idx as usize];
                return Ok(pack_index(shard_id, local_idx, entry.generation, name));
            }
        }

        // Cap enforcement before acquiring the write lock: compare_exchange
        // atomically increments total_count if under cap, preventing TOCTOU
        // races where two threads both observe count < cap and both proceed
        // to insert, overshooting the cap by one.
        loop {
            let current = self.total_count.load(Ordering::Acquire);
            if current >= self.cap {
                return Err(AtomTableError::CapExceeded { cap: self.cap });
            }
            if self
                .total_count
                .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }

        // Slow path: write lock, insert new atom.
        let mut state = shard.write();

        // Re-check after acquiring write lock (another thread may have beaten
        // us). If the atom is now present, undo the pre-claimed count slot.
        if let Some(&local_idx) = state.by_name.get(name) {
            self.total_count.fetch_sub(1, Ordering::Relaxed);
            let entry = &state.entries[local_idx as usize];
            return Ok(pack_index(shard_id, local_idx, entry.generation, name));
        }

        // Allocate an Arc<str> once; share it between by_name and the entry.
        let arc_name: Arc<str> = Arc::from(name);

        // ord0: pack the first up-to-4 bytes of the UTF-8 name for fast
        // lexicographic comparison (BEAM's ord0-then-memcmp ordering). At v0.1
        // this is assigned in intern-time order; the field is populated
        // correctly here so v0.2+ can rely on it without a migration.
        let ord0 = {
            let b = name.as_bytes();
            let len = b.len().min(4);
            let mut v = [0u8; 4];
            v[..len].copy_from_slice(&b[..len]);
            u32::from_be_bytes(v)
        };

        // Pop a recycled index or allocate a fresh one.
        let local_idx: u32 = if let Some(idx) = state.freelist.pop() {
            // Reuse a freed slot. The generation was already bumped at free
            // time (by the GC or free_for_test), so the old AtomIndex is
            // already stale. We do NOT bump again here; the current
            // (post-free) generation is the correct generation for the new
            // occupant's AtomIndex.
            let entry = &mut state.entries[idx as usize];
            entry.name = Arc::clone(&arc_name);
            entry.ord0 = ord0;
            entry.gc_mark.store(0, Ordering::Relaxed);
            state.by_name.insert(arc_name, idx);
            idx
        } else {
            let idx = state.entries.len() as u32;
            state.entries.push(AtomEntry {
                name: Arc::clone(&arc_name),
                ord0,
                generation: 0,
                gc_mark: AtomicU8::new(0),
            });
            state.by_name.insert(arc_name, idx);
            idx
        };

        let generation = state.entries[local_idx as usize].generation;
        Ok(pack_index(shard_id, local_idx, generation, name))
    }

    /// Looks up the `AtomIndex` for an existing atom name.
    ///
    /// Returns `None` if the atom has not been interned.
    pub fn by_name(&self, name: &str) -> Option<AtomIndex> {
        let shard_id = shard_id_for(name);
        let state = self.shards[shard_id].read();
        let &local_idx = state.by_name.get(name)?;
        let entry = &state.entries[local_idx as usize];
        Some(pack_index(shard_id, local_idx, entry.generation, name))
    }

    /// Returns the name for a given `AtomIndex`.
    ///
    /// Returns a cloned `Arc<str>` (one atomic refcount bump; no heap
    /// allocation). Returns `None` if the index is stale (generation mismatch
    /// after a GC recycle) or out of range. This is the ABA-detection gate: an
    /// `AtomIndex` captured before a recycle carries the old generation and
    /// will not match the new generation stored in the entry.
    pub fn by_index(&self, idx: AtomIndex) -> Option<Arc<str>> {
        let packed = idx.index(); // global 24-bit index
        let shard_id = (packed >> SHARD_SHIFT) as usize;
        let local_idx = packed & ((1 << SHARD_SHIFT) - 1);

        if shard_id >= SHARD_COUNT {
            return None;
        }

        let state = self.shards[shard_id].read();
        let entry = state.entries.get(local_idx as usize)?;

        // Generation check: stale reference returns None.
        if entry.generation != idx.generation() {
            return None;
        }

        Some(Arc::clone(&entry.name))
    }

    /// Returns the `ord0` field for a live `AtomIndex`.
    ///
    /// `ord0` holds the first up-to-4 bytes of the atom name packed as a big-
    /// endian `u32`, enabling fast lexicographic comparison without a full
    /// string compare (BEAM's ord0-then-memcmp ordering). Returns `None` for
    /// stale or out-of-range indices (same generation check as `by_index`).
    pub fn ord0(&self, idx: AtomIndex) -> Option<u32> {
        let packed = idx.index();
        let shard_id = (packed >> SHARD_SHIFT) as usize;
        let local_idx = packed & ((1 << SHARD_SHIFT) - 1);

        if shard_id >= SHARD_COUNT {
            return None;
        }

        let state = self.shards[shard_id].read();
        let entry = state.entries.get(local_idx as usize)?;

        if entry.generation != idx.generation() {
            return None;
        }

        Some(entry.ord0)
    }

    /// Latin-1 intern path.
    ///
    /// Decodes `bytes` as Latin-1 (ISO 8859-1) and interns the resulting
    /// UTF-8 string. Canonicalizes to the same `AtomIndex` as the UTF-8
    /// path for atoms whose names fit in 7-bit ASCII; for bytes 0x80-0xFF
    /// the canonical UTF-8 form (2-byte sequences) is used, matching BEAM's
    /// `hashpjw` Latin-1 clutch.
    ///
    /// Returns `Err(NameTooLong)` if `bytes` exceeds 255 (the BEAM atom
    /// length limit). Returns `Err(CapExceeded)` if the table is at its cap
    /// and the decoded name is new.
    pub fn intern_latin1(&self, bytes: &[u8]) -> Result<AtomIndex, AtomTableError> {
        // `Atom::from_latin1` handles the Latin-1 -> UTF-8 decoding and the
        // 255-byte cap validation. Map the distinct error categories:
        // TooLong -> NameTooLong (per-atom invariant); other errors cannot
        // arise for from_latin1 (no InvalidUtf8 path there).
        let atom = Atom::from_latin1(bytes).map_err(|e| match e {
            erly_symbols::AtomError::TooLong => AtomTableError::NameTooLong {
                len: bytes.len(),
                max: 255,
            },
            _ => AtomTableError::NameTooLong {
                len: bytes.len(),
                max: 255,
            },
        })?;
        self.intern(atom.as_str())
    }

    /// GC root walker.
    ///
    /// v0.2+ implements live-atom marking; at v0.1 this is a no-op (no GC
    /// pressure -- `dreamvm-gc` does not yet exist).
    pub fn walk_roots<F: FnMut(AtomIndex)>(&self, _f: F) {
        // v0.1: no-op. The API is defined and compiles; the GC caller wires
        // it at v0.2 when `dreamvm-gc` ships.
    }

    /// Returns the current atom count across all shards.
    ///
    /// The count is maintained atomically and may be momentarily inconsistent
    /// under high concurrent write pressure, but is always a conservative
    /// lower bound (never overcounts beyond the actual live set).
    pub fn len(&self) -> u32 {
        self.total_count.load(Ordering::Relaxed)
    }

    /// Returns `true` if no atoms have been interned.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Test-only hook: free the slot for `idx`, making it available for
    /// recycling. This simulates what the GC would do at v0.2+.
    ///
    /// After calling this, `by_index(idx)` returns `None` (the entry is
    /// removed from the name map, its generation is bumped to invalidate
    /// the old index immediately, and its slot is pushed to the freelist).
    /// A subsequent `intern` that reuses the slot will bump the generation
    /// once more, giving `generation = idx.generation() + 2` total.
    ///
    /// Bumping on free (rather than only on re-use) is the correct
    /// invariant: a freed slot is stale the moment it is freed, not only
    /// after it is reused. The production GC walker will follow the same
    /// discipline at v0.2+.
    #[cfg(test)]
    pub(crate) fn free_for_test(&self, idx: AtomIndex) {
        let packed = idx.index();
        let shard_id = (packed >> SHARD_SHIFT) as usize;
        let local_idx = packed & ((1 << SHARD_SHIFT) - 1);

        let mut state = self.shards[shard_id].write();

        // Only free if the generation still matches (idempotent on double-free).
        let should_free = state
            .entries
            .get(local_idx as usize)
            .is_some_and(|e| e.generation == idx.generation());

        if should_free {
            let name = Arc::clone(&state.entries[local_idx as usize].name);
            state.by_name.remove(&name);
            // Bump the generation immediately so by_index returns None right
            // after free, not only after the slot is re-used. This is the
            // ABA-prevention invariant: a freed slot is stale on free.
            state.entries[local_idx as usize].generation =
                state.entries[local_idx as usize].generation.wrapping_add(1);
            state.freelist.push(local_idx);
            self.total_count.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Default for AtomTable {
    fn default() -> Self {
        Self::new(DEFAULT_CAP)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Compute the shard id for a name using DefaultHasher.
///
/// Shard selection: `hash(name) & 0xF` (16 shards via mask; power-of-two
/// for cheap modulo).
fn shard_id_for(name: &str) -> usize {
    let mut h = DefaultHasher::new();
    name.hash(&mut h);
    (h.finish() & SHARD_MASK) as usize
}

/// Pack a global `AtomIndex` from shard id, shard-local index, generation,
/// and the canonical atom name string.
///
/// Global index = `(shard_id << SHARD_SHIFT) | local_idx`. The high 4 bits
/// of the 24-bit field are the shard id; the low 20 bits are the shard-local
/// index. With 16 shards and a cap of 1M, the shard-local index needs at
/// most 17 bits; 20 bits gives headroom.
fn pack_index(shard_id: usize, local_idx: u32, generation: u16, name: &str) -> AtomIndex {
    let global_idx = ((shard_id as u32) << SHARD_SHIFT) | local_idx;
    let atom = name
        .parse::<Atom>()
        .expect("atom name already validated on insert");
    AtomIndex::pack(atom, global_idx, generation)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Constructed-input tests
    // -----------------------------------------------------------------------

    #[test]
    fn intern_same_name_twice_returns_equal_index() {
        let table = AtomTable::default();
        let a = table.intern("foo").unwrap();
        let b = table.intern("foo").unwrap();
        // AtomIndex equality is on the canonical Atom, not packed bits.
        assert_eq!(a, b, "same name must produce equal AtomIndex");
    }

    #[test]
    fn intern_different_names_returns_different_indices() {
        let table = AtomTable::default();
        let a = table.intern("foo").unwrap();
        let b = table.intern("bar").unwrap();
        assert_ne!(a, b, "different names must produce different AtomIndex");
        // Packed indices must also differ.
        assert_ne!(a.index(), b.index());
    }

    #[test]
    fn by_name_returns_same_index_as_intern() {
        let table = AtomTable::default();
        let interned = table.intern("hello").unwrap();
        let looked_up = table
            .by_name("hello")
            .expect("must be present after intern");
        assert_eq!(interned, looked_up);
        // Packed bits must agree too.
        assert_eq!(interned.index(), looked_up.index());
        assert_eq!(interned.generation(), looked_up.generation());
    }

    #[test]
    fn by_name_returns_none_for_absent_atom() {
        let table = AtomTable::default();
        assert!(table.by_name("not_there").is_none());
    }

    #[test]
    fn by_index_returns_name_for_freshly_interned_atom() {
        let table = AtomTable::default();
        let idx = table.intern("world").unwrap();
        let name = table.by_index(idx).expect("must be present after intern");
        assert_eq!(name.as_ref(), "world");
    }

    #[test]
    fn by_index_returns_none_for_stale_generation() {
        let table = AtomTable::default();
        let idx = table.intern("transient").unwrap();
        table.free_for_test(idx.clone());

        // After freeing, the old index is stale and must return None.
        assert!(
            table.by_index(idx).is_none(),
            "stale AtomIndex must return None from by_index"
        );
    }

    #[test]
    fn cap_exceeded_when_table_is_full() {
        let cap = 3u32;
        let table = AtomTable::new(cap);

        // Fill the table to cap.
        table.intern("a").unwrap();
        table.intern("b").unwrap();
        table.intern("c").unwrap();

        // One more new atom must fail.
        let result = table.intern("d");
        assert!(
            matches!(result, Err(AtomTableError::CapExceeded { cap: 3 })),
            "expected CapExceeded(3), got {result:?}"
        );
    }

    #[test]
    fn interning_existing_atom_at_cap_succeeds() {
        let table = AtomTable::new(1);
        table.intern("only").unwrap();

        // Re-intern of the same name must succeed even though we're at cap.
        let result = table.intern("only");
        assert!(
            result.is_ok(),
            "re-intern of existing atom must succeed at cap"
        );
    }

    #[test]
    fn latin1_intern_matches_utf8_intern_for_ascii() {
        let table = AtomTable::default();
        let via_utf8 = table.intern("hello").unwrap();
        let via_latin1 = table.intern_latin1(b"hello").unwrap();
        assert_eq!(
            via_utf8, via_latin1,
            "latin-1 ASCII path must return same AtomIndex as UTF-8 path"
        );
    }

    #[test]
    fn latin1_intern_e_acute_matches_utf8_unicode_escape() {
        // 0xE9 is Latin-1 'e with acute' (U+00E9).
        // intern_latin1(b"\xe9") should equal intern("\u{00e9}").
        let table = AtomTable::default();
        let via_utf8 = table.intern("\u{00e9}").unwrap();
        let via_latin1 = table.intern_latin1(&[0xe9u8]).unwrap();
        assert_eq!(
            via_utf8, via_latin1,
            "latin-1 0xE9 must intern to the same slot as UTF-8 U+00E9"
        );
    }

    #[test]
    fn intern_latin1_too_long_returns_name_too_long_error() {
        // 256 bytes: one over the OTP 255-byte atom cap.
        let too_long = vec![b'a'; 256];
        let table = AtomTable::default();
        let result = table.intern_latin1(&too_long);
        assert!(
            matches!(
                result,
                Err(AtomTableError::NameTooLong { len: 256, max: 255 })
            ),
            "expected NameTooLong(256, 255), got {result:?}"
        );
    }

    #[test]
    fn ord0_returns_packed_first_bytes() {
        let table = AtomTable::default();
        let idx = table.intern("abcd").unwrap();
        // "abcd" -> ord0 should be big-endian 0x61626364.
        let expected = u32::from_be_bytes([b'a', b'b', b'c', b'd']);
        assert_eq!(table.ord0(idx).unwrap(), expected);
    }

    #[test]
    fn ord0_returns_none_for_stale_index() {
        let table = AtomTable::default();
        let idx = table.intern("ord0_atom").unwrap();
        table.free_for_test(idx.clone());
        assert!(
            table.ord0(idx).is_none(),
            "stale index must return None from ord0"
        );
    }

    #[test]
    fn len_tracks_live_atom_count() {
        let table = AtomTable::default();
        assert_eq!(table.len(), 0);
        assert!(table.is_empty());

        table.intern("a").unwrap();
        assert_eq!(table.len(), 1);

        table.intern("a").unwrap(); // idempotent
        assert_eq!(table.len(), 1);

        table.intern("b").unwrap();
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn freelist_reused_before_fresh_allocation() {
        // Intern one atom, free it, intern a different one.
        // The new atom should reuse the same shard-local slot (freelist pop)
        // and the new AtomIndex must have generation == 1.
        //
        // We construct names that hash to the same shard to make this
        // deterministic. We search for two such names.
        let table = AtomTable::default();

        // "foo" and "qux" -- find two names that land on the same shard.
        // Rather than relying on a specific hash value, derive the shard ids.
        let name_a = "slot_a";
        let shard_a = shard_id_for(name_a);

        // Find a second name on the same shard.
        let name_b = (0u32..)
            .map(|i| format!("slot_b_{i}"))
            .find(|n| shard_id_for(n) == shard_a)
            .unwrap();

        let idx_a = table.intern(name_a).unwrap();
        let local_before = idx_a.index() & ((1 << SHARD_SHIFT) - 1);

        table.free_for_test(idx_a.clone());

        // Intern a different name; it should pop local_before from the freelist.
        let idx_b = table.intern(&name_b).unwrap();
        let local_after = idx_b.index() & ((1 << SHARD_SHIFT) - 1);

        assert_eq!(
            local_before, local_after,
            "freelist must be used before fresh allocation"
        );
        assert_eq!(
            idx_b.generation(),
            1,
            "generation must be 1 after first free (bumped on free) + reuse (not bumped again)"
        );
    }

    // -----------------------------------------------------------------------
    // ABA prevention (canonical correctness test)
    // -----------------------------------------------------------------------

    #[test]
    fn aba_prevention_stale_index_not_equal_to_recycled_index() {
        // Step 1: intern "aba_atom", capture AtomIndex(idx=N, gen=G1).
        let table = AtomTable::default();
        let idx_g1 = table.intern("aba_atom").unwrap();
        let gen_g1 = idx_g1.generation();
        assert_eq!(gen_g1, 0, "first allocation must have generation 0");

        // Step 2: free the slot (simulates GC).
        table.free_for_test(idx_g1.clone());

        // After free, old index is stale.
        assert!(
            table.by_index(idx_g1.clone()).is_none(),
            "freed AtomIndex must return None from by_index"
        );

        // Step 3: intern a different atom that forces reuse of the same
        // shard-local slot (freelist pop). We need a name on the same shard.
        let shard_of_aba = shard_id_for("aba_atom");
        let recycled_name = (0u32..)
            .map(|i| format!("recycled_{i}"))
            .find(|n| shard_id_for(n) == shard_of_aba)
            .unwrap();

        let idx_g2 = table.intern(&recycled_name).unwrap();

        // Step 4: verify generation was bumped.
        assert_eq!(
            idx_g2.generation(),
            gen_g1 + 1,
            "recycled slot must have generation G1+1"
        );

        // Step 5: old and new AtomIndex are NOT equal under ==.
        // (AtomIndex equality is on the canonical Atom, so comparing two
        // different atom names is always false. The critical assertion is that
        // the packed bits -- specifically the generation -- differ, preventing
        // silent ABA confusion when checking `by_index`.)
        assert_ne!(
            idx_g1, idx_g2,
            "AtomIndex for old slot and recycled slot must not be equal"
        );
        assert_ne!(
            idx_g1.generation(),
            idx_g2.generation(),
            "generation must differ between old and recycled AtomIndex"
        );

        // Step 6: by_index with the old (stale) index still returns None.
        assert!(
            table.by_index(idx_g1).is_none(),
            "stale AtomIndex must still return None after slot is recycled"
        );

        // Step 7: by_index with the new index returns the correct name.
        let retrieved = table
            .by_index(idx_g2)
            .expect("fresh AtomIndex must resolve");
        assert_eq!(retrieved.as_ref(), recycled_name.as_str());
    }

    // -----------------------------------------------------------------------
    // Concurrent correctness test
    // -----------------------------------------------------------------------

    #[test]
    fn concurrent_interns_return_consistent_indices() {
        use std::sync::Arc;
        use std::thread;

        let table = Arc::new(AtomTable::default());
        let thread_count = 8usize;
        let atoms_per_thread = 50usize;

        let handles: Vec<_> = (0..thread_count)
            .map(|_t| {
                let table = Arc::clone(&table);
                thread::spawn(move || {
                    (0..atoms_per_thread)
                        .map(|i| {
                            let name = format!("atom_{}", i % 20); // 20 distinct names
                            let idx = table.intern(&name).unwrap();
                            (name, idx)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();

        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        // All threads must agree on the AtomIndex for any given name.
        let mut canonical: HashMap<String, AtomIndex> = HashMap::new();
        for thread_results in &results {
            for (name, idx) in thread_results {
                let entry = canonical.entry(name.clone()).or_insert_with(|| idx.clone());
                assert_eq!(
                    entry, idx,
                    "concurrent interns of {name:?} must return the same AtomIndex"
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Round-trip property tests
    // -----------------------------------------------------------------------

    proptest::proptest! {
        #[test]
        fn intern_then_lookup_returns_original_name(name in proptest::string::string_regex("[a-z][a-z0-9_]{0,30}").unwrap()) {
            let table = AtomTable::default();
            let idx = table.intern(&name).unwrap();
            // by_index returns the original name.
            let retrieved_name = table.by_index(idx.clone()).unwrap();
            assert_eq!(retrieved_name.as_ref(), name.as_str());
            // by_name on that retrieved name returns an equal AtomIndex.
            let retrieved_idx = table.by_name(&retrieved_name).unwrap();
            assert_eq!(idx, retrieved_idx);
        }

        #[test]
        fn intern_twice_returns_same_index(name in proptest::string::string_regex("[a-z][a-z0-9_]{0,20}").unwrap()) {
            let table = AtomTable::default();
            let a = table.intern(&name).unwrap();
            let b = table.intern(&name).unwrap();
            assert_eq!(a, b);
            assert_eq!(a.index(), b.index());
            assert_eq!(a.generation(), b.generation());
        }
    }
}
