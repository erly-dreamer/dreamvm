//! Per-connection bidirectional atom cache for `DFLAG_DIST_HDR_ATOM_CACHE`.
//!
//! When `DFLAG_DIST_HDR_ATOM_CACHE` is negotiated, the connection maintains
//! two independent 2048-slot tables:
//!
//! - `in_arr`: atoms the peer has taught us (used for decoding).
//! - `out_arr`: atoms we have taught the peer (used for encoding).
//!
//! The cache mirrors `ERTS_ATOM_CACHE_SIZE` from
//! `erts/emulator/beam/external.h:102`.  On the encoder side the starting
//! slot is `fnv1a_64(atom_name_bytes) as usize % 2039`.  OTP's `atom2cix`
//! (`external.c:211-229`) instead reduces the atom's runtime table index,
//! `atom_val(atom) % ERTS_USE_ATOM_CACHE_SIZE`, so the two formulas differ by
//! design; the slot is only a placement hint (see [`prime_2039_hash`]).  On
//! the decoder side, slot assignment is fully determined by the wire bytes.
//!
//! Wire-format references:
//!   `erts/doc/guides/erl_ext_dist.md:108-189` -- distribution header layout.
//!   `erts/emulator/beam/external.c:482-663`   -- encoder finalize pass.
//!   `erts/emulator/beam/external.c:970-1120`  -- decoder.

use erly_symbols::Atom;

/// Number of cache slots per direction, matching `ERTS_ATOM_CACHE_SIZE`.
const CACHE_SIZE: usize = 2048;

/// Prime modulus used to map an atom to a cache slot.
/// Matches `ERTS_USE_ATOM_CACHE_SIZE` at `external.c:211`.
const HASH_MOD: usize = 2039;

/// Maximum atom-cache entries per message.
/// Matches `ERTS_MAX_INTERNAL_ATOM_CACHE_ENTRIES` at `external.h:120`.
pub const MAX_ENTRIES_PER_MSG: usize = 255;

/// Number of `u64` words needed to cover every cache slot with one bit each.
const SEEN_WORDS: usize = CACHE_SIZE / 64;

/// Per-message bitset tracking which cache slots have been marked new in the
/// current inbound distribution header.
///
/// One bit per cache slot (`CACHE_SIZE` = 2048 bits = 32 `u64`s = 256 bytes).
/// Used by [`AtomCache::install_inbound`] to surface
/// [`AtomCacheError::DuplicateNewEntry`] when the header marks the same slot
/// new twice. Stack-allocated; no per-message heap traffic.
pub struct SeenBitset {
    words: [u64; SEEN_WORDS],
}

impl SeenBitset {
    /// Create an empty bitset.
    #[inline]
    pub fn new() -> Self {
        Self {
            words: [0; SEEN_WORDS],
        }
    }

    /// Set bit `idx` and return whether it was already set.
    ///
    /// Returns `true` if the slot had been observed earlier in this message
    /// (the duplicate-new-entry case).
    ///
    /// # Panics
    ///
    /// Panics when `idx >= CACHE_SIZE` (2048): the bitset holds exactly one
    /// bit per cache slot.  The header decoder's `cix < CACHE_SIZE` guard
    /// satisfies this bound before every internal call.
    #[inline]
    pub fn test_and_set(&mut self, idx: usize) -> bool {
        let word = idx / 64;
        let bit = 1u64 << (idx % 64);
        let was_set = self.words[word] & bit != 0;
        self.words[word] |= bit;
        was_set
    }
}

impl Default for SeenBitset {
    fn default() -> Self {
        Self::new()
    }
}

/// Unassigned sentinel in [`AtomCache`]'s `2048`-slot `cix -> tix` table
/// (`MAX_ENTRIES_PER_MSG` is `255`, so valid `tix` indices are `0..255`).
const UNASSIGNED_TIX: u8 = u8::MAX;

/// Power-of-two open-addressing capacity (`> 2 * MAX_ENTRIES_PER_MSG`) used to
/// deduplicate per-message atoms on the stack with zero heap allocations.
const DEDUP_TABLE_CAP: usize = 512;

#[inline]
fn fnv1a_u64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

/// Compute the initial cache slot for an atom given its UTF-8 name bytes.
///
/// This is `fnv1a_64(name_bytes) as usize % 2039`: a 64-bit FNV-1a over the
/// name bytes, reduced after a cast to `usize` (on a 32-bit target only the
/// low 32 hash bits participate).  It is *not* OTP's `atom2cix`, which
/// reduces the atom's index into the runtime atom table -- a value we cannot
/// replicate from the outside (`external.c:211-229`).  No equal-distribution
/// claim is made for the substitute; it is only a deterministic way to pick a
/// *starting slot*, and the decoder always reads the slot from the wire.
///
/// Wire-format compatibility is unaffected by the divergence: each direction
/// of a connection has its own cache state, and the receiver learns slots
/// from the bytes it receives -- not from re-hashing.  An OTP peer and our
/// encoder will place the same atom at different slots, and that is fine.
pub fn prime_2039_hash(name_bytes: &[u8]) -> usize {
    (fnv1a_u64(name_bytes) as usize) % HASH_MOD
}

/// Per-connection bidirectional atom cache.
///
/// Tracks the outbound cache (atoms we have taught the peer) and the inbound
/// cache (atoms the peer has taught us) independently, matching the
/// `erts_atom_cache`'s `out_arr` / `in_arr` layout in `external.h:102-107`.
/// Also owns reusable per-message `tix` and scratch tables so steady-state
/// header and body packing allocate zero heap collections per message.
#[derive(Debug)]
pub struct AtomCache {
    /// Inbound table: index = cache slot, value = atom the peer taught us.
    /// `None` means the slot has not been populated yet.
    in_arr: Box<[Option<Atom>; CACHE_SIZE]>,
    /// Outbound table: index = cache slot, value = atom we taught the peer.
    /// `None` means we have not populated this slot yet.
    out_arr: Box<[Option<Atom>; CACHE_SIZE]>,
    /// Reusable `cix -> tix` lookup table (`UNASSIGNED_TIX` when absent),
    /// reset in `O(dirty_len)` between outbound messages.
    tix_by_cix: Box<[u8; CACHE_SIZE]>,
    dirty_cix: [u16; MAX_ENTRIES_PER_MSG],
    dirty_len: u8,
    /// Reusable per-message outbound unique-atom scratch (`<= 255` entries).
    scratch_atoms: Vec<Atom>,
    /// Reusable per-message outbound `tix -> Atom` table (`<= 255` entries).
    out_attab: Vec<Atom>,
    /// Reusable per-message inbound `tix -> Atom` table (`<= 255` entries).
    in_attab: Vec<Atom>,
    /// Outbound teachings staged by the last encoded distribution header,
    /// applied only when the caller commits the completed frame.
    ///
    /// Encoding a frame teaches its new atoms to the peer as a side effect
    /// of writing the header, but the frame is only valid once the caller's
    /// framing checks pass. Keeping the teachings staged until the frame is
    /// admitted means a rejected frame leaves the outbound cache untouched,
    /// so cache state always agrees with what the peer actually received.
    pending_outbound: Vec<(u16, Atom)>,

    // Observability counters.
    pub(crate) inbound_hits: u64,
    pub(crate) inbound_misses: u64,
    pub(crate) outbound_hits: u64,
    pub(crate) outbound_misses: u64,
}

impl Default for AtomCache {
    fn default() -> Self {
        let none_array = || -> Box<[Option<Atom>; CACHE_SIZE]> {
            vec![None; CACHE_SIZE]
                .into_boxed_slice()
                .try_into()
                .unwrap()
        };
        Self {
            in_arr: none_array(),
            out_arr: none_array(),
            tix_by_cix: Box::new([UNASSIGNED_TIX; CACHE_SIZE]),
            dirty_cix: [0; MAX_ENTRIES_PER_MSG],
            dirty_len: 0,
            scratch_atoms: Vec::with_capacity(MAX_ENTRIES_PER_MSG),
            out_attab: Vec::with_capacity(MAX_ENTRIES_PER_MSG),
            in_attab: Vec::with_capacity(MAX_ENTRIES_PER_MSG),
            pending_outbound: Vec::with_capacity(MAX_ENTRIES_PER_MSG),
            inbound_hits: 0,
            inbound_misses: 0,
            outbound_hits: 0,
            outbound_misses: 0,
        }
    }
}

impl AtomCache {
    /// Return a snapshot of the cache statistics.
    pub fn stats(&self) -> AtomCacheStats {
        AtomCacheStats {
            inbound_entries: self.in_arr.iter().filter(|s| s.is_some()).count() as u16,
            outbound_entries: self.out_arr.iter().filter(|s| s.is_some()).count() as u16,
            inbound_hits: self.inbound_hits,
            inbound_misses: self.inbound_misses,
            outbound_hits: self.outbound_hits,
            outbound_misses: self.outbound_misses,
        }
    }

    // ---- Encoder side ----

    /// Look up `atom` in the outbound cache.
    ///
    /// - If the atom is already taught (cache hit), returns
    ///   `OutboundLookup::Hit { cix }`.
    /// - If the slot is vacant, returns `OutboundLookup::Miss { cix }`.
    ///   The caller should include a new-entry record in the header and call
    ///   [`teach_outbound`](Self::teach_outbound) to install the atom after the header is built.
    /// - If the slot is occupied by a *different* atom (hash collision),
    ///   returns `OutboundLookup::Full`.  The caller must encode this atom in
    ///   full on the wire and must NOT call [`teach_outbound`](Self::teach_outbound); the existing
    ///   entry is kept.
    ///
    /// This mirrors OTP's `insert_acache_map` (external.c:283-295): OTP only
    /// inserts when `cache[ix].iix < 0` (slot empty); a collision does not
    /// evict -- the colliding atom is encoded in full.
    pub fn lookup_outbound(&mut self, atom: &Atom) -> OutboundLookup {
        let cix = prime_2039_hash(atom.as_bytes()) as u16;
        match &self.out_arr[cix as usize] {
            Some(existing) if existing == atom => {
                self.outbound_hits += 1;
                OutboundLookup::Hit { cix }
            }
            None => {
                self.outbound_misses += 1;
                OutboundLookup::Miss { cix }
            }
            Some(_different) => {
                // Slot occupied by a different atom: skip-cache, encode in full.
                // OTP counts these as misses (no new iix assigned); we mirror that.
                self.outbound_misses += 1;
                OutboundLookup::Full
            }
        }
    }

    /// Install `atom` in the outbound cache at `cix`.
    ///
    /// Called after the header has been built and the new-entry record emitted.
    /// Returns [`AtomCacheError::InvalidCacheIndex`] if `cix >= 2048`.
    pub fn teach_outbound(&mut self, cix: u16, atom: Atom) -> Result<(), AtomCacheError> {
        let idx = usize::from(cix);
        let Some(slot) = self.out_arr.get_mut(idx) else {
            return Err(AtomCacheError::InvalidCacheIndex { cix });
        };
        *slot = Some(atom);
        Ok(())
    }

    /// Apply the outbound teachings staged while encoding the last frame.
    ///
    /// The staged frame is valid: the caller commits after its framing
    /// checks pass, so the cache ends up exactly matching the bytes handed
    /// to the transport.
    pub(crate) fn commit_pending_outbound(&mut self) {
        for (cix, atom) in self.pending_outbound.drain(..) {
            self.out_arr[usize::from(cix)] = Some(atom);
        }
    }

    /// Drop the outbound teachings staged while encoding the last frame.
    ///
    /// The staged frame was rejected before being handed to the transport;
    /// the peer never saw its header, so its new atoms must stay untaught.
    pub(crate) fn discard_pending_outbound(&mut self) {
        self.pending_outbound.clear();
    }

    // ---- Decoder side ----

    /// Apply a new-entry record from an inbound distribution header.
    ///
    /// Returns `Err(AtomCacheError::InvalidCacheIndex)` if `cix >= 2048`, or
    /// `Err(AtomCacheError::DuplicateNewEntry)` if the same slot is marked new
    /// twice in the same message header (the header is parsed in a single pass
    /// before body decode, so we detect duplicates here).
    pub fn install_inbound(
        &mut self,
        cix: u16,
        atom: Atom,
        seen_in_this_msg: &mut SeenBitset,
    ) -> Result<(), AtomCacheError> {
        let idx = usize::from(cix);
        if idx >= CACHE_SIZE {
            return Err(AtomCacheError::InvalidCacheIndex { cix });
        }
        if seen_in_this_msg.test_and_set(idx) {
            return Err(AtomCacheError::DuplicateNewEntry { cix });
        }
        self.in_arr[idx] = Some(atom);
        Ok(())
    }

    /// Resolve a cache-reference from the inbound table.
    ///
    /// `cix` is the full 11-bit cache index assembled from the wire nibble +
    /// InternalSegmentIndex byte. Returns `Err(AtomCacheError::InvalidCacheIndex)`
    /// if `cix >= 2048`.
    pub fn resolve_inbound(&mut self, cix: u16) -> Result<Atom, AtomCacheError> {
        let idx = usize::from(cix);
        let Some(slot) = self.in_arr.get(idx) else {
            return Err(AtomCacheError::InvalidCacheIndex { cix });
        };
        match slot {
            Some(atom) => {
                self.inbound_hits += 1;
                Ok(atom.clone())
            }
            None => {
                self.inbound_misses += 1;
                Err(AtomCacheError::UnknownCacheSlot { cix })
            }
        }
    }
}

/// Result of an outbound cache lookup.
#[derive(Debug, Clone, Copy)]
pub enum OutboundLookup {
    /// The atom is already taught at the given slot.
    Hit { cix: u16 },
    /// The slot is vacant; the caller must emit a new-entry record and call
    /// [`AtomCache::teach_outbound`] to install the atom.
    Miss { cix: u16 },
    /// The slot is occupied by a different atom (hash collision).  The caller
    /// must encode this atom in full on the wire; [`AtomCache::teach_outbound`]
    /// must NOT be called.  The existing entry is kept intact.
    ///
    /// OTP's `insert_acache_map` only inserts when the slot is empty
    /// (`cache[ix].iix < 0`); it does not evict on collision.
    Full,
}

/// An observability snapshot of the atom cache state.
///
/// Returned by [`Connection::atom_cache_stats`](crate::Connection::atom_cache_stats).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomCacheStats {
    /// Number of inbound cache slots currently populated (0..=2048).
    pub inbound_entries: u16,
    /// Number of outbound cache slots currently populated (0..=2048).
    pub outbound_entries: u16,
    /// Total inbound cache hits: cache refs resolved to a taught slot by
    /// [`AtomCache::resolve_inbound`], counted for both header decoding and
    /// direct public calls.  Body references resolve through the header's
    /// translation table and are not counted.
    pub inbound_hits: u64,
    /// Total inbound cache misses: cache refs to an untaught slot (each
    /// surfaces as [`AtomCacheError::UnknownCacheSlot`]), counted for both
    /// header decoding and direct public [`AtomCache::resolve_inbound`]
    /// calls.
    pub inbound_misses: u64,
    /// Total outbound cache hits (atoms reused from the outbound table).
    pub outbound_hits: u64,
    /// Total outbound cache misses: cumulative lookups that did not reuse an
    /// existing entry -- either a vacant slot or a collision with a different
    /// atom.  A miss does not imply the atom was taught: a second claimant of
    /// an already-claimed vacant slot and a colliding atom (encoded in full)
    /// are both skipped.  Installed entries are tracked by `outbound_entries`.
    pub outbound_misses: u64,
}

/// Errors from atom-cache encode/decode operations.
///
/// Every variant surfaces inside [`crate::DistError::AtomCache`] so
/// the connection state machine can transition to `Failed` and instruct
/// the adapter to close the socket.
///
/// Cache slot indices (`cix`) are 11-bit values (0..2047) assembled from
/// the wire's 3-bit upper-nibble + 8-bit InternalSegmentIndex byte.  All
/// slot-bearing variants carry `cix: u16` to preserve the full range;
/// truncating to `u8` would silently drop the upper 3 bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomCacheError {
    /// The decoder ran out of bytes before finishing a distribution header
    /// or per-ref entry.  `position` is the byte offset (from the start of
    /// the slice passed to `decode_dist_header`) where the short read began;
    /// `needed` is how many additional bytes were required at that point.
    Truncated {
        /// Byte offset where the short read began.
        position: usize,
        /// How many additional bytes were required.
        needed: usize,
    },
    /// The header referenced a cache slot we have not been taught.  Fires
    /// when a header-time cached ref (NewCacheEntryFlag=0) names a `cix`
    /// whose `in_arr` slot is still `None`.
    UnknownCacheSlot {
        /// The full 11-bit cache slot index.
        cix: u16,
    },
    /// The distribution header marked the same cache slot as a new entry
    /// twice in one message.
    DuplicateNewEntry {
        /// The full 11-bit cache slot index.
        cix: u16,
    },
    /// The distribution header declared more than
    /// `ERTS_MAX_INTERNAL_ATOM_CACHE_ENTRIES` (255) entries.  Structurally
    /// unreachable from valid wire bytes (`N` is encoded in a `u8`); kept
    /// to mirror OTP's defense-in-depth check at `external.c:993-994`.
    OverflowEntries {
        /// The count actually declared.
        count: u16,
    },
    /// A cache index outside the 0..`ERTS_ATOM_CACHE_SIZE` (2048) range
    /// was encoded in the header.  Mathematically unreachable from valid
    /// wire bytes (the wire permits 11 bits = 0..2047), but kept to mirror
    /// OTP's defense-in-depth check at `external.c:1073, 1084`.
    InvalidCacheIndex {
        /// The cache index that exceeded the valid range.
        cix: u16,
    },
    /// A new-entry atom-cache ref carried text that is not valid UTF-8 or
    /// exceeds OTP's 255-character atom length limit.
    InvalidAtomText {
        /// The full 11-bit cache slot index for the offending entry.
        cix: u16,
    },
}

impl std::fmt::Display for AtomCacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated { position, needed } => {
                write!(
                    f,
                    "distribution header truncated at byte {position}: need {needed} more byte(s)"
                )
            }
            Self::UnknownCacheSlot { cix } => {
                write!(f, "ATOM_CACHE_REF to untaught slot {cix}")
            }
            Self::DuplicateNewEntry { cix } => {
                write!(f, "slot {cix} marked new twice in the same header")
            }
            Self::OverflowEntries { count } => {
                write!(f, "header declared {count} entries; max is 255")
            }
            Self::InvalidCacheIndex { cix } => {
                write!(f, "cache index {cix} exceeds ERTS_ATOM_CACHE_SIZE (2048)")
            }
            Self::InvalidAtomText { cix } => {
                write!(
                    f,
                    "new-entry atom at cache slot {cix} is invalid UTF-8 or exceeds 255 characters"
                )
            }
        }
    }
}

impl std::error::Error for AtomCacheError {}

// ---------------------------------------------------------------------------
// Wire-format encoder / decoder helpers
// ---------------------------------------------------------------------------

/// Build a distribution header for `atoms`, updating the outbound cache in
/// `cache`.
///
/// Appends the header bytes to `out` and returns the per-message attab
/// (tix -> Atom).
///
/// `atoms` must contain at most `MAX_ENTRIES_PER_MSG` (255) distinct entries;
/// duplicates in the slice are silently deduplicated (same atom appearing twice
/// in the control tuple + payload produces one header entry).
///
/// Atoms that collide with an existing cache entry (`OutboundLookup::Full`)
/// are omitted from the header and from `attab`; the body encoder will emit
/// them in full because they have no tix assignment.  The existing entry at
/// the colliding slot is kept -- OTP's `insert_acache_map` never evicts.
///
/// Intra-batch collisions (two distinct atoms in the same call that hash to
/// the same vacant slot) are treated identically: only the first atom that
/// claims a slot enters the header; subsequent atoms that would claim the same
/// slot are omitted and encoded in full by the body encoder.  OTP's
/// `insert_acache_map` (external.c:283-295) does the same: it records each
/// atom's slot in a per-message `cix[]` array using the per-slot `iix` field
/// as a claimed sentinel; the second atom hitting the same slot finds `iix >= 0`
/// and is silently skipped.
#[cfg(test)]
pub fn encode_dist_header_into(
    mut atoms: Vec<Atom>,
    cache: &mut AtomCache,
    out: &mut Vec<u8>,
) -> Vec<Atom> {
    dedup_atoms_in_place(&mut atoms);
    let mut attab = Vec::with_capacity(atoms.len());
    encode_ordered_atoms_header(&atoms, cache, &mut attab, out);
    cache.commit_pending_outbound();
    attab
}

/// Encode `control_tuple` and optional `payload` (preceded by a `'D'`
/// distribution header) into `out` using `cache`'s reusable `tix` and scratch
/// tables with zero per-message heap collection allocations.
///
/// New outbound atoms are *staged*, not taught: the caller commits with
/// [`AtomCache::commit_pending_outbound`] once the completed frame has
/// passed its framing checks, or discards with
/// [`AtomCache::discard_pending_outbound`] if the frame was rejected, so a
/// rejected frame never leaves the cache teaching atoms the peer did not
/// receive.
pub(crate) fn encode_outbound_message_into(
    control_tuple: &erly_etf::Term,
    payload: Option<&erly_etf::Term>,
    cache: &mut AtomCache,
    out: &mut Vec<u8>,
) {
    for &cix in &cache.dirty_cix[..usize::from(cache.dirty_len)] {
        cache.tix_by_cix[usize::from(cix)] = UNASSIGNED_TIX;
    }
    cache.dirty_len = 0;
    cache.scratch_atoms.clear();
    cache.out_attab.clear();
    cache.pending_outbound.clear();

    let mut dedup_table = [u16::MAX; DEDUP_TABLE_CAP];
    collect_atoms_capped(control_tuple, &mut cache.scratch_atoms, &mut dedup_table);
    if let Some(payload_term) = payload {
        collect_atoms_capped(payload_term, &mut cache.scratch_atoms, &mut dedup_table);
    }

    // Move `scratch_atoms` and `out_attab` out temporarily so `cache` can be
    // mutated cleanly while retaining both buffers' heap capacities.
    let scratch_atoms = std::mem::take(&mut cache.scratch_atoms);
    let mut out_attab = std::mem::take(&mut cache.out_attab);
    let cix_meta = encode_ordered_atoms_header(&scratch_atoms, cache, &mut out_attab, out);

    for (tix, &(cix, _)) in cix_meta.iter().enumerate() {
        cache.tix_by_cix[usize::from(cix)] = tix as u8;
        cache.dirty_cix[tix] = cix;
    }
    cache.dirty_len = cix_meta.len() as u8;

    CacheRefEncoder {
        out,
        attab: &out_attab,
        tix_by_cix: &cache.tix_by_cix,
        has_attab_collision: false,
    }
    .write_term(control_tuple);
    if let Some(payload_term) = payload {
        CacheRefEncoder {
            out,
            attab: &out_attab,
            tix_by_cix: &cache.tix_by_cix,
            has_attab_collision: false,
        }
        .write_term(payload_term);
    }

    cache.scratch_atoms = scratch_atoms;
    cache.out_attab = out_attab;
}

#[cfg(test)]
fn dedup_atoms_in_place(atoms: &mut Vec<Atom>) {
    let mut table = [u16::MAX; DEDUP_TABLE_CAP];
    let mut write = 0usize;
    for read in 0..atoms.len() {
        let mut slot = (fnv1a_u64(atoms[read].as_bytes()) as usize) & (DEDUP_TABLE_CAP - 1);
        let mut duplicate = false;
        while table[slot] != u16::MAX {
            if atoms[usize::from(table[slot])] == atoms[read] {
                duplicate = true;
                break;
            }
            slot = (slot + 1) & (DEDUP_TABLE_CAP - 1);
        }
        if !duplicate {
            if write != read {
                atoms.swap(write, read);
            }
            table[slot] = write as u16;
            write += 1;
            if write == MAX_ENTRIES_PER_MSG {
                break;
            }
        }
    }
    atoms.truncate(write);
}

fn encode_ordered_atoms_header(
    ordered: &[Atom],
    cache: &mut AtomCache,
    attab: &mut Vec<Atom>,
    out: &mut Vec<u8>,
) -> VecOrStackMeta {
    let mut meta = [(0u16, false); MAX_ENTRIES_PER_MSG];
    let mut meta_len = 0usize;
    let mut long_atoms = false;
    let mut claimed_cix = SeenBitset::new();

    for atom in ordered {
        match cache.lookup_outbound(atom) {
            OutboundLookup::Hit { cix } => {
                meta[meta_len] = (cix, false);
                meta_len += 1;
                attab.push(atom.clone());
            }
            OutboundLookup::Miss { cix } => {
                if claimed_cix.test_and_set(cix as usize) {
                    continue;
                }
                if atom.as_bytes().len() > 255 {
                    long_atoms = true;
                }
                meta[meta_len] = (cix, true);
                meta_len += 1;
                attab.push(atom.clone());
            }
            OutboundLookup::Full => {}
        }
    }

    let entries = &meta[..meta_len];
    let n = meta_len as u8;
    let flag_bytes = if n == 0 { 0 } else { (n as usize / 2) + 1 };
    let ref_data_len = entries
        .iter()
        .zip(attab.iter())
        .map(|((_, is_new), atom)| {
            1 + usize::from(*is_new) * ((if long_atoms { 2 } else { 1 }) + atom.as_bytes().len())
        })
        .sum::<usize>();
    out.reserve(3 + flag_bytes + ref_data_len);

    out.push(131u8); // VERSION_MAGIC
    out.push(b'D'); // DIST_HEADER
    out.push(n);

    if n > 0 {
        let mut flags = [0u8; (MAX_ENTRIES_PER_MSG / 2) + 1];
        for (tix, &(cix, is_new)) in entries.iter().enumerate() {
            let mut nibble: u8 = (cix >> 8) as u8 & 0x07;
            if is_new {
                nibble |= 0x08;
            }
            let byte_idx = tix / 2;
            let bit_shift = (tix & 1) * 4;
            flags[byte_idx] |= nibble << bit_shift;
        }
        if long_atoms {
            let long_byte_idx = n as usize / 2;
            let long_bit_shift = (n as usize & 1) * 4;
            flags[long_byte_idx] |= 0x01 << long_bit_shift;
        }

        out.extend_from_slice(&flags[..flag_bytes]);

        for (&(cix, is_new), atom) in entries.iter().zip(attab.iter()) {
            out.push((cix & 0xFF) as u8);
            if is_new {
                let text = atom.as_bytes();
                if long_atoms {
                    let len = text.len() as u16;
                    out.extend_from_slice(&len.to_be_bytes());
                } else {
                    out.push(text.len() as u8);
                }
                out.extend_from_slice(text);
            }
        }

        for (&(cix, is_new), atom) in entries.iter().zip(attab.iter()) {
            if is_new {
                cache.pending_outbound.push((cix, atom.clone()));
            }
        }
    }

    VecOrStackMeta {
        meta,
        len: meta_len,
    }
}

struct VecOrStackMeta {
    meta: [(u16, bool); MAX_ENTRIES_PER_MSG],
    len: usize,
}

impl std::ops::Deref for VecOrStackMeta {
    type Target = [(u16, bool)];

    fn deref(&self) -> &Self::Target {
        &self.meta[..self.len]
    }
}

/// Cursor over the wire bytes of a distribution header.  Every short read
/// converts uniformly into [`AtomCacheError::Truncated`], so call sites can
/// stay focused on the wire-format semantics rather than bounds checks.
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn read_u8(&mut self) -> Result<u8, AtomCacheError> {
        if self.pos >= self.bytes.len() {
            return Err(AtomCacheError::Truncated {
                position: self.pos,
                needed: 1,
            });
        }
        let v = self.bytes[self.pos];
        self.pos += 1;
        Ok(v)
    }

    fn read_u16_be(&mut self) -> Result<u16, AtomCacheError> {
        let slice = self.read_slice(2)?;
        Ok(u16::from_be_bytes([slice[0], slice[1]]))
    }

    fn read_slice(&mut self, n: usize) -> Result<&'a [u8], AtomCacheError> {
        let available = self.bytes.len().saturating_sub(self.pos);
        if n > available {
            return Err(AtomCacheError::Truncated {
                position: self.pos,
                needed: n - available,
            });
        }
        let s = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
}

/// Parse a distribution header starting immediately after the `'D'` tag byte
/// (i.e. `bytes[0]` is the N count).
///
/// Updates `cache.in_arr` with new-entry atoms and returns a per-message
/// atom translation table: `attab[tix]` = `Atom` for ref index `tix`.
///
/// On error, returns `AtomCacheError` and the cache may be partially updated;
/// the caller must treat the connection as failed.
#[cfg(test)]
pub fn decode_dist_header(
    bytes: &[u8],
    cache: &mut AtomCache,
) -> Result<(Vec<Atom>, usize), AtomCacheError> {
    let (attab, consumed) = decode_dist_header_into(bytes, cache)?;
    Ok((attab.to_vec(), consumed))
}

/// Parse an inbound distribution header directly into `cache`'s reusable
/// `in_attab` table without allocating a per-message `Vec<Atom>`.
pub(crate) fn decode_dist_header_into<'c>(
    bytes: &[u8],
    cache: &'c mut AtomCache,
) -> Result<(&'c [Atom], usize), AtomCacheError> {
    let mut cur = Cursor::new(bytes);

    let n = cur.read_u8()? as usize;

    if n > MAX_ENTRIES_PER_MSG {
        return Err(AtomCacheError::OverflowEntries { count: n as u16 });
    }

    cache.in_attab.clear();
    if n == 0 {
        return Ok((&cache.in_attab, cur.pos));
    }

    let flag_bytes = n / 2 + 1;
    let flags_slice = cur.read_slice(flag_bytes)?;

    let long_byte_idx = n / 2;
    let long_bit_shift = (n & 1) * 4;
    let long_atoms = (flags_slice[long_byte_idx] >> long_bit_shift) & 0x01 != 0;

    let mut seen_in_msg = SeenBitset::new();

    // Move `in_attab` out temporarily so `cache.install_inbound` / `resolve_inbound`
    // can mutate `cache` cleanly while preserving `in_attab`'s heap capacity.
    let mut attab = std::mem::take(&mut cache.in_attab);
    let step: Result<usize, AtomCacheError> = (|| {
        for tix in 0..n {
            let byte_idx = tix / 2;
            let bit_shift = (tix & 1) * 4;
            let nibble = (flags_slice[byte_idx] >> bit_shift) & 0x0F;
            let is_new = (nibble & 0x08) != 0;
            let upper_cix = (nibble & 0x07) as u16;

            let lower_cix = cur.read_u8()? as u16;
            let cix = (upper_cix << 8) | lower_cix;
            if cix as usize >= CACHE_SIZE {
                return Err(AtomCacheError::InvalidCacheIndex { cix });
            }

            let atom = if is_new {
                let atom_len = if long_atoms {
                    cur.read_u16_be()? as usize
                } else {
                    cur.read_u8()? as usize
                };
                let text = cur.read_slice(atom_len)?;
                let atom =
                    Atom::from_utf8(text).map_err(|_| AtomCacheError::InvalidAtomText { cix })?;
                cache.install_inbound(cix, atom.clone(), &mut seen_in_msg)?;
                atom
            } else {
                cache.resolve_inbound(cix)?
            };

            attab.push(atom);
        }
        Ok(cur.pos)
    })();

    cache.in_attab = attab;
    let consumed = step?;
    Ok((&cache.in_attab, consumed))
}

// ---------------------------------------------------------------------------
// Atom collection for outbound encoding
// ---------------------------------------------------------------------------

/// Walk a term tree and collect all atoms into `out`, preserving first-seen
/// order and deduplicating.
///
/// The walk follows every atom-bearing ETF shape that the cache-aware
/// encoder substitutes, including structured terms such as Pids, Ports,
/// References, Exports, and NewFuns.
#[cfg(test)]
pub fn collect_atoms(term: &erly_etf::Term, out: &mut Vec<Atom>) {
    if collect_atom_leaf(term, out) {
        return;
    }

    let Some(mut active) = begin_atom_compound(term, out) else {
        return;
    };
    let mut parents = Vec::new();

    loop {
        if let Some(child) = active.next_child() {
            if !collect_atom_leaf(child, out)
                && let Some(child_frame) = begin_atom_compound(child, out)
            {
                parents.push(active);
                active = child_frame;
            }
        } else if let Some(parent) = parents.pop() {
            active = parent;
        } else {
            return;
        }
    }
}

enum AtomCollectFrame<'a> {
    Tuple {
        elements: &'a [erly_etf::Term],
        next: usize,
    },
    List {
        elements: &'a [erly_etf::Term],
        tail: &'a erly_etf::Term,
        next: usize,
        tail_visited: bool,
    },
    Map {
        pairs: &'a [(erly_etf::Term, erly_etf::Term)],
        next: usize,
        phase: PairPhase,
    },
    NativeRecord {
        fields: &'a [(Atom, erly_etf::Term)],
        next: usize,
    },
    NewFun {
        free_vars: &'a [erly_etf::Term],
        next: usize,
    },
}

#[derive(Clone, Copy)]
enum PairPhase {
    Key,
    Value,
    Next,
}

impl<'a> AtomCollectFrame<'a> {
    fn next_child(&mut self) -> Option<&'a erly_etf::Term> {
        match self {
            Self::Tuple { elements, next } => {
                let child = elements.get(*next)?;
                *next += 1;
                Some(child)
            }
            Self::List {
                elements,
                tail,
                next,
                tail_visited,
            } => {
                if let Some(child) = elements.get(*next) {
                    *next += 1;
                    return Some(child);
                }
                if !*tail_visited {
                    *tail_visited = true;
                    return Some(*tail);
                }
                None
            }
            Self::Map { pairs, next, phase } => loop {
                match phase {
                    PairPhase::Key => {
                        let (key, _) = pairs.get(*next)?;
                        *phase = PairPhase::Value;
                        return Some(key);
                    }
                    PairPhase::Value => {
                        *phase = PairPhase::Next;
                        return Some(&pairs[*next].1);
                    }
                    PairPhase::Next => {
                        *next += 1;
                        *phase = PairPhase::Key;
                    }
                }
            },
            Self::NativeRecord { fields, next } => {
                let (_, value) = fields.get(*next)?;
                *next += 1;
                Some(value)
            }
            Self::NewFun { free_vars, next } => {
                let child = free_vars.get(*next)?;
                *next += 1;
                Some(child)
            }
        }
    }
}

#[inline]
fn is_leaf(term: &erly_etf::Term) -> bool {
    !matches!(
        term,
        erly_etf::Term::Tuple(_)
            | erly_etf::Term::List { .. }
            | erly_etf::Term::Map(_)
            | erly_etf::Term::NativeRecord(_)
            | erly_etf::Term::NewFun(_)
    )
}

#[cfg(test)]
fn collect_atom_leaf(term: &erly_etf::Term, out: &mut Vec<Atom>) -> bool {
    match term {
        erly_etf::Term::Atom(atom) => push_unique_atom(out, atom),
        erly_etf::Term::Pid(pid) => push_unique_atom(out, pid.node()),
        erly_etf::Term::Port(port) => push_unique_atom(out, port.node()),
        erly_etf::Term::Reference(reference) => push_unique_atom(out, reference.node()),
        erly_etf::Term::Export(export) => {
            push_unique_atom(out, &export.module);
            push_unique_atom(out, &export.function);
        }
        erly_etf::Term::Tuple(_)
        | erly_etf::Term::List { .. }
        | erly_etf::Term::Map(_)
        | erly_etf::Term::NativeRecord(_)
        | erly_etf::Term::NewFun(_) => return false,
        _ => {}
    }
    true
}

#[cfg(test)]
fn begin_atom_compound<'a>(
    term: &'a erly_etf::Term,
    out: &mut Vec<Atom>,
) -> Option<AtomCollectFrame<'a>> {
    match term {
        erly_etf::Term::Tuple(elements) => {
            if elements.iter().all(is_leaf) {
                for element in elements {
                    let was_leaf = collect_atom_leaf(element, out);
                    debug_assert!(was_leaf);
                }
                None
            } else {
                Some(AtomCollectFrame::Tuple { elements, next: 0 })
            }
        }
        erly_etf::Term::List { elements, tail } => {
            if elements.iter().all(is_leaf) && is_leaf(tail) {
                for element in elements {
                    let was_leaf = collect_atom_leaf(element, out);
                    debug_assert!(was_leaf);
                }
                let was_leaf = collect_atom_leaf(tail, out);
                debug_assert!(was_leaf);
                None
            } else {
                Some(AtomCollectFrame::List {
                    elements,
                    tail,
                    next: 0,
                    tail_visited: false,
                })
            }
        }
        erly_etf::Term::Map(pairs) => {
            if pairs
                .iter()
                .all(|(key, value)| is_leaf(key) && is_leaf(value))
            {
                for (key, value) in pairs {
                    let key_was_leaf = collect_atom_leaf(key, out);
                    let value_was_leaf = collect_atom_leaf(value, out);
                    debug_assert!(key_was_leaf && value_was_leaf);
                }
                None
            } else {
                Some(AtomCollectFrame::Map {
                    pairs,
                    next: 0,
                    phase: PairPhase::Key,
                })
            }
        }
        erly_etf::Term::NativeRecord(record) => {
            for atom in std::iter::once(&record.module)
                .chain(std::iter::once(&record.name))
                .chain(record.fields.iter().map(|(field_name, _)| field_name))
            {
                push_unique_atom(out, atom);
            }
            if record.fields.iter().all(|(_, value)| is_leaf(value)) {
                for (_, value) in &record.fields {
                    let was_leaf = collect_atom_leaf(value, out);
                    debug_assert!(was_leaf);
                }
                None
            } else {
                Some(AtomCollectFrame::NativeRecord {
                    fields: &record.fields,
                    next: 0,
                })
            }
        }
        erly_etf::Term::NewFun(fun) => {
            push_unique_atom(out, &fun.module);
            push_unique_atom(out, fun.pid.node());
            if fun.free_vars.iter().all(is_leaf) {
                for free_var in &fun.free_vars {
                    let was_leaf = collect_atom_leaf(free_var, out);
                    debug_assert!(was_leaf);
                }
                None
            } else {
                Some(AtomCollectFrame::NewFun {
                    free_vars: &fun.free_vars,
                    next: 0,
                })
            }
        }
        _ => unreachable!("leaf terms are handled before compound traversal"),
    }
}

#[cfg(test)]
fn push_unique_atom(out: &mut Vec<Atom>, atom: &Atom) {
    if !out.iter().any(|existing| existing == atom) {
        out.push(atom.clone());
    }
}

fn push_unique_atom_capped(out: &mut Vec<Atom>, table: &mut [u16; DEDUP_TABLE_CAP], atom: &Atom) {
    if out.len() >= MAX_ENTRIES_PER_MSG {
        return;
    }
    let mut slot = (fnv1a_u64(atom.as_bytes()) as usize) & (DEDUP_TABLE_CAP - 1);
    while table[slot] != u16::MAX {
        if &out[usize::from(table[slot])] == atom {
            return;
        }
        slot = (slot + 1) & (DEDUP_TABLE_CAP - 1);
    }
    table[slot] = out.len() as u16;
    out.push(atom.clone());
}

fn collect_atom_leaf_capped(
    term: &erly_etf::Term,
    out: &mut Vec<Atom>,
    table: &mut [u16; DEDUP_TABLE_CAP],
) -> bool {
    match term {
        erly_etf::Term::Atom(atom) => push_unique_atom_capped(out, table, atom),
        erly_etf::Term::Pid(pid) => push_unique_atom_capped(out, table, pid.node()),
        erly_etf::Term::Port(port) => push_unique_atom_capped(out, table, port.node()),
        erly_etf::Term::Reference(reference) => {
            push_unique_atom_capped(out, table, reference.node());
        }
        erly_etf::Term::Export(export) => {
            push_unique_atom_capped(out, table, &export.module);
            push_unique_atom_capped(out, table, &export.function);
        }
        erly_etf::Term::Tuple(_)
        | erly_etf::Term::List { .. }
        | erly_etf::Term::Map(_)
        | erly_etf::Term::NativeRecord(_)
        | erly_etf::Term::NewFun(_) => return false,
        _ => {}
    }
    true
}

fn begin_atom_compound_capped<'a>(
    term: &'a erly_etf::Term,
    out: &mut Vec<Atom>,
    table: &mut [u16; DEDUP_TABLE_CAP],
) -> Option<AtomCollectFrame<'a>> {
    match term {
        erly_etf::Term::Tuple(elements) => {
            if elements.iter().all(is_leaf) {
                for element in elements {
                    let _ = collect_atom_leaf_capped(element, out, table);
                    if out.len() >= MAX_ENTRIES_PER_MSG {
                        break;
                    }
                }
                None
            } else {
                Some(AtomCollectFrame::Tuple { elements, next: 0 })
            }
        }
        erly_etf::Term::List { elements, tail } => {
            if elements.iter().all(is_leaf) && is_leaf(tail) {
                for element in elements {
                    let _ = collect_atom_leaf_capped(element, out, table);
                    if out.len() >= MAX_ENTRIES_PER_MSG {
                        return None;
                    }
                }
                let _ = collect_atom_leaf_capped(tail, out, table);
                None
            } else {
                Some(AtomCollectFrame::List {
                    elements,
                    tail,
                    next: 0,
                    tail_visited: false,
                })
            }
        }
        erly_etf::Term::Map(pairs) => {
            if pairs
                .iter()
                .all(|(key, value)| is_leaf(key) && is_leaf(value))
            {
                for (key, value) in pairs {
                    let _ = collect_atom_leaf_capped(key, out, table);
                    let _ = collect_atom_leaf_capped(value, out, table);
                    if out.len() >= MAX_ENTRIES_PER_MSG {
                        break;
                    }
                }
                None
            } else {
                Some(AtomCollectFrame::Map {
                    pairs,
                    next: 0,
                    phase: PairPhase::Key,
                })
            }
        }
        erly_etf::Term::NativeRecord(record) => {
            for atom in std::iter::once(&record.module)
                .chain(std::iter::once(&record.name))
                .chain(record.fields.iter().map(|(field_name, _)| field_name))
            {
                push_unique_atom_capped(out, table, atom);
            }
            if record.fields.iter().all(|(_, value)| is_leaf(value)) {
                for (_, value) in &record.fields {
                    let _ = collect_atom_leaf_capped(value, out, table);
                    if out.len() >= MAX_ENTRIES_PER_MSG {
                        break;
                    }
                }
                None
            } else {
                Some(AtomCollectFrame::NativeRecord {
                    fields: &record.fields,
                    next: 0,
                })
            }
        }
        erly_etf::Term::NewFun(fun) => {
            push_unique_atom_capped(out, table, &fun.module);
            push_unique_atom_capped(out, table, fun.pid.node());
            if fun.free_vars.iter().all(is_leaf) {
                for free_var in &fun.free_vars {
                    let _ = collect_atom_leaf_capped(free_var, out, table);
                    if out.len() >= MAX_ENTRIES_PER_MSG {
                        break;
                    }
                }
                None
            } else {
                Some(AtomCollectFrame::NewFun {
                    free_vars: &fun.free_vars,
                    next: 0,
                })
            }
        }
        _ => unreachable!("leaf terms are handled before compound traversal"),
    }
}

fn collect_atoms_capped(
    term: &erly_etf::Term,
    out: &mut Vec<Atom>,
    table: &mut [u16; DEDUP_TABLE_CAP],
) {
    if out.len() >= MAX_ENTRIES_PER_MSG || collect_atom_leaf_capped(term, out, table) {
        return;
    }
    let Some(mut active) = begin_atom_compound_capped(term, out, table) else {
        return;
    };
    let mut parents = Vec::new();
    while out.len() < MAX_ENTRIES_PER_MSG {
        if let Some(child) = active.next_child() {
            if !collect_atom_leaf_capped(child, out, table)
                && out.len() < MAX_ENTRIES_PER_MSG
                && let Some(child_frame) = begin_atom_compound_capped(child, out, table)
            {
                parents.push(active);
                active = child_frame;
            }
        } else if let Some(parent) = parents.pop() {
            active = parent;
        } else {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Replace atoms in an encoded term body with ATOM_CACHE_REF bytes
// ---------------------------------------------------------------------------

/// Append a term to `out`, substituting atoms present in `attab` with
/// `ATOM_CACHE_REF` bytes.
#[cfg(test)]
pub fn encode_term_with_refs_into(term: &erly_etf::Term, attab: &[Atom], out: &mut Vec<u8>) {
    let mut tix_by_cix = [UNASSIGNED_TIX; CACHE_SIZE];
    let mut has_attab_collision = false;
    for (tix, atom) in attab.iter().take(MAX_ENTRIES_PER_MSG).enumerate() {
        let cix = prime_2039_hash(atom.as_bytes());
        if tix_by_cix[cix] == UNASSIGNED_TIX {
            tix_by_cix[cix] = tix as u8;
        } else {
            has_attab_collision = true;
        }
    }
    if attab.len() > MAX_ENTRIES_PER_MSG {
        has_attab_collision = true;
    }
    CacheRefEncoder {
        out,
        attab,
        tix_by_cix: &tix_by_cix,
        has_attab_collision,
    }
    .write_term(term);
}

struct CacheRefEncoder<'a> {
    out: &'a mut Vec<u8>,
    attab: &'a [Atom],
    tix_by_cix: &'a [u8; CACHE_SIZE],
    has_attab_collision: bool,
}

enum CacheEncodeFrame<'a> {
    Tuple {
        elements: &'a [erly_etf::Term],
        next: usize,
    },
    List {
        elements: &'a [erly_etf::Term],
        tail: &'a erly_etf::Term,
        next: usize,
        tail_written: bool,
    },
    Map {
        pairs: &'a [(erly_etf::Term, erly_etf::Term)],
        next: usize,
        phase: PairPhase,
    },
    NativeRecord {
        fields: &'a [(Atom, erly_etf::Term)],
        next: usize,
    },
    NewFun {
        free_vars: &'a [erly_etf::Term],
        next: usize,
        body_start: usize,
    },
}

impl<'a> CacheEncodeFrame<'a> {
    fn next_child(&mut self, encoder: &mut CacheRefEncoder<'_>) -> Option<&'a erly_etf::Term> {
        match self {
            Self::Tuple { elements, next } => {
                let child = elements.get(*next)?;
                *next += 1;
                Some(child)
            }
            Self::List {
                elements,
                tail,
                next,
                tail_written,
            } => {
                if let Some(child) = elements.get(*next) {
                    *next += 1;
                    return Some(child);
                }
                if !*tail_written {
                    *tail_written = true;
                    return Some(*tail);
                }
                None
            }
            Self::Map { pairs, next, phase } => loop {
                match phase {
                    PairPhase::Key => {
                        let (key, _) = pairs.get(*next)?;
                        *phase = PairPhase::Value;
                        return Some(key);
                    }
                    PairPhase::Value => {
                        *phase = PairPhase::Next;
                        return Some(&pairs[*next].1);
                    }
                    PairPhase::Next => {
                        *next += 1;
                        *phase = PairPhase::Key;
                    }
                }
            },
            Self::NativeRecord { fields, next } => {
                let (_, value) = fields.get(*next)?;
                *next += 1;
                Some(value)
            }
            Self::NewFun {
                free_vars,
                next,
                body_start,
            } => {
                if let Some(child) = free_vars.get(*next) {
                    *next += 1;
                    return Some(child);
                }
                patch_new_fun_size(*body_start, encoder.out);
                None
            }
        }
    }
}

impl CacheRefEncoder<'_> {
    fn write_term(&mut self, root: &erly_etf::Term) {
        if self.write_leaf(root) {
            return;
        }

        let Some(mut active) = self.begin_compound(root) else {
            return;
        };
        let mut parents = Vec::new();

        loop {
            if let Some(child) = active.next_child(self) {
                if !self.write_leaf(child)
                    && let Some(child_frame) = self.begin_compound(child)
                {
                    parents.push(active);
                    active = child_frame;
                }
            } else if let Some(parent) = parents.pop() {
                active = parent;
            } else {
                return;
            }
        }
    }

    fn write_leaf(&mut self, term: &erly_etf::Term) -> bool {
        match term {
            erly_etf::Term::Atom(atom) => {
                self.write_atom_ref(atom);
            }
            erly_etf::Term::Pid(pid) => {
                self.out.push(88u8); // NEW_PID_EXT
                self.write_atom_ref(pid.node());
                self.out.extend_from_slice(&pid.id().to_be_bytes());
                self.out.extend_from_slice(&pid.serial().to_be_bytes());
                self.out.extend_from_slice(&pid.creation().to_be_bytes());
            }
            erly_etf::Term::Port(port) => {
                self.out.push(120u8); // V4_PORT_EXT
                self.write_atom_ref(port.node());
                self.out.extend_from_slice(&port.id().to_be_bytes());
                self.out.extend_from_slice(&port.creation().to_be_bytes());
            }
            erly_etf::Term::Reference(reference) => {
                let ids = reference.ids();
                self.out.push(90u8); // NEWER_REFERENCE_EXT
                self.out
                    .extend_from_slice(&(ids.len() as u16).to_be_bytes());
                self.write_atom_ref(reference.node());
                self.out
                    .extend_from_slice(&reference.creation().to_be_bytes());
                for id in ids {
                    self.out.extend_from_slice(&id.to_be_bytes());
                }
            }
            erly_etf::Term::Export(export) => {
                self.out.push(113u8); // EXPORT_EXT
                self.write_atom_ref(&export.module);
                self.write_atom_ref(&export.function);
                self.out.push(97u8); // SMALL_INTEGER_EXT
                self.out.push(export.arity);
            }
            erly_etf::Term::Tuple(_)
            | erly_etf::Term::List { .. }
            | erly_etf::Term::Map(_)
            | erly_etf::Term::NativeRecord(_)
            | erly_etf::Term::NewFun(_) => return false,
            other => erly_etf::encode_term(other, self.out),
        }
        true
    }

    fn write_known_leaf(&mut self, term: &erly_etf::Term) {
        let was_leaf = self.write_leaf(term);
        debug_assert!(was_leaf);
    }

    fn begin_compound<'a>(&mut self, term: &'a erly_etf::Term) -> Option<CacheEncodeFrame<'a>> {
        match term {
            erly_etf::Term::Tuple(elements) => {
                if elements.len() <= 255 {
                    self.out.push(104u8); // SMALL_TUPLE_EXT
                    self.out.push(elements.len() as u8);
                } else {
                    self.out.push(105u8); // LARGE_TUPLE_EXT
                    self.out
                        .extend_from_slice(&(elements.len() as u32).to_be_bytes());
                }
                if elements.iter().all(is_leaf) {
                    for element in elements {
                        self.write_known_leaf(element);
                    }
                    None
                } else {
                    Some(CacheEncodeFrame::Tuple { elements, next: 0 })
                }
            }
            erly_etf::Term::List { elements, tail } => self.begin_list(elements, tail),
            erly_etf::Term::Map(pairs) => {
                self.out.push(116u8); // MAP_EXT
                self.out
                    .extend_from_slice(&(pairs.len() as u32).to_be_bytes());
                if pairs
                    .iter()
                    .all(|(key, value)| is_leaf(key) && is_leaf(value))
                {
                    for (key, value) in pairs {
                        self.write_known_leaf(key);
                        self.write_known_leaf(value);
                    }
                    None
                } else {
                    Some(CacheEncodeFrame::Map {
                        pairs,
                        next: 0,
                        phase: PairPhase::Key,
                    })
                }
            }
            erly_etf::Term::NativeRecord(record) => {
                self.out.push(67u8); // RECORD_EXT
                self.out
                    .extend_from_slice(&(record.fields.len() as u32).to_be_bytes());
                self.out.push(u8::from(record.is_exported));
                self.write_atom_ref(&record.module);
                self.write_atom_ref(&record.name);
                for (field_name, _) in &record.fields {
                    self.write_atom_ref(field_name);
                }
                if record.fields.iter().all(|(_, value)| is_leaf(value)) {
                    for (_, value) in &record.fields {
                        self.write_known_leaf(value);
                    }
                    None
                } else {
                    Some(CacheEncodeFrame::NativeRecord {
                        fields: &record.fields,
                        next: 0,
                    })
                }
            }
            erly_etf::Term::NewFun(fun) => {
                let body_start = self.write_new_fun_header(fun);
                if fun.free_vars.iter().all(is_leaf) {
                    for free_var in &fun.free_vars {
                        self.write_known_leaf(free_var);
                    }
                    patch_new_fun_size(body_start, self.out);
                    None
                } else {
                    Some(CacheEncodeFrame::NewFun {
                        free_vars: &fun.free_vars,
                        next: 0,
                        body_start,
                    })
                }
            }
            _ => unreachable!("leaf terms are handled before compound traversal"),
        }
    }

    fn begin_list<'a>(
        &mut self,
        elements: &'a [erly_etf::Term],
        tail: &'a erly_etf::Term,
    ) -> Option<CacheEncodeFrame<'a>> {
        let is_proper = matches!(tail, erly_etf::Term::Nil);
        let all_bytes = elements
            .iter()
            .all(|element| matches!(element, erly_etf::Term::SmallInteger(_)));

        if elements.is_empty() && is_proper {
            self.out.push(106u8); // NIL_EXT
            return None;
        }
        if is_proper && all_bytes && elements.len() <= u16::MAX as usize {
            self.out.push(107u8); // STRING_EXT
            self.out
                .extend_from_slice(&(elements.len() as u16).to_be_bytes());
            for element in elements {
                let erly_etf::Term::SmallInteger(byte) = element else {
                    unreachable!("all list elements were checked as bytes");
                };
                self.out.push(*byte);
            }
            return None;
        }

        self.out.push(108u8); // LIST_EXT
        self.out
            .extend_from_slice(&(elements.len() as u32).to_be_bytes());
        if elements.iter().all(is_leaf) && is_leaf(tail) {
            for element in elements {
                self.write_known_leaf(element);
            }
            self.write_known_leaf(tail);
            None
        } else {
            Some(CacheEncodeFrame::List {
                elements,
                tail,
                next: 0,
                tail_written: false,
            })
        }
    }

    fn write_new_fun_header(&mut self, fun: &erly_etf::NewFun) -> usize {
        self.out.push(112u8); // NEW_FUN_EXT
        let body_start = self.out.len();
        self.out.extend_from_slice(&0u32.to_be_bytes());

        self.out.push(fun.arity);
        self.out.extend_from_slice(&fun.uniq);
        self.out.extend_from_slice(&fun.index.to_be_bytes());
        self.out.extend_from_slice(&fun.num_free().to_be_bytes());
        self.write_atom_ref(&fun.module);
        encode_integer_field(fun.old_index, self.out);
        encode_integer_field(fun.old_uniq, self.out);
        self.out.push(88u8); // NEW_PID_EXT
        self.write_atom_ref(fun.pid.node());
        self.out.extend_from_slice(&fun.pid.id().to_be_bytes());
        self.out.extend_from_slice(&fun.pid.serial().to_be_bytes());
        self.out
            .extend_from_slice(&fun.pid.creation().to_be_bytes());
        body_start
    }

    #[inline]
    fn write_atom_ref(&mut self, atom: &Atom) {
        if !self.attab.is_empty() {
            let cix = prime_2039_hash(atom.as_bytes());
            let tix = self.tix_by_cix[cix];
            if tix != UNASSIGNED_TIX {
                if &self.attab[usize::from(tix)] == atom {
                    self.out.push(82u8);
                    self.out.push(tix);
                    return;
                }
                if self.has_attab_collision
                    && let Some(pos) = self
                        .attab
                        .iter()
                        .take(MAX_ENTRIES_PER_MSG)
                        .position(|x| x == atom)
                {
                    self.out.push(82u8);
                    self.out.push(pos as u8);
                    return;
                }
            }
        }
        erly_etf::encode_term(&erly_etf::Term::Atom(atom.clone()), self.out);
    }
}

fn patch_new_fun_size(body_start: usize, out: &mut [u8]) {
    let total = u32::try_from(out.len() - body_start)
        .expect("NEW_FUN_EXT body exceeds the 4 GiB u32 wire limit");
    out[body_start..body_start + 4].copy_from_slice(&total.to_be_bytes());
}

fn encode_integer_field(v: i32, out: &mut Vec<u8>) {
    if let Ok(b) = u8::try_from(v) {
        out.push(97u8); // SMALL_INTEGER_EXT
        out.push(b);
    } else {
        out.push(98u8); // INTEGER_EXT
        out.extend_from_slice(&v.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{Export, NewFun, Term};
    use erly_symbols::{Atom, Pid, Port, Ref};

    struct EncodedHeader {
        bytes: Vec<u8>,
        attab: Vec<Atom>,
    }

    fn encode_dist_header(atoms: Vec<Atom>, cache: &mut AtomCache) -> EncodedHeader {
        let mut bytes = Vec::new();
        let attab = encode_dist_header_into(atoms, cache, &mut bytes);
        EncodedHeader { bytes, attab }
    }

    fn encode_term_with_refs(term: &Term, attab: &[Atom]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_term_with_refs_into(term, attab, &mut out);
        out
    }

    #[test]
    fn header_encoder_appends_without_touching_existing_frame_prefix() {
        let atoms = vec![Atom::from_utf8(b"hello").expect("valid atom")];
        let mut expected_cache = AtomCache::default();
        let expected = encode_dist_header(atoms.clone(), &mut expected_cache);

        let mut actual_cache = AtomCache::default();
        let mut out = vec![0xaa, 0xbb, 0xcc, 0xdd];
        let attab = encode_dist_header_into(atoms, &mut actual_cache, &mut out);

        assert_eq!(&out[..4], &[0xaa, 0xbb, 0xcc, 0xdd]);
        assert_eq!(&out[4..], expected.bytes);
        assert_eq!(attab, expected.attab);
    }

    #[test]
    fn cache_ref_encoder_appends_without_touching_existing_frame_bytes() {
        let atom = Atom::from_utf8(b"cached").expect("valid atom");
        let term = Term::Tuple(vec![Term::Atom(atom.clone()), Term::SmallInteger(7)]);
        let expected = encode_term_with_refs(&term, std::slice::from_ref(&atom));

        let mut out = vec![0xaa, 0xbb, 0xcc, 0xdd];
        encode_term_with_refs_into(&term, std::slice::from_ref(&atom), &mut out);

        assert_eq!(&out[..4], &[0xaa, 0xbb, 0xcc, 0xdd]);
        assert_eq!(&out[4..], expected);
    }

    /// OTP's `insert_acache_map` (external.c:283-295) only inserts an atom when
    /// the target slot is empty (`cache[ix].iix < 0`).  When the slot is already
    /// occupied by a *different* atom, the new atom is NOT cached -- it is
    /// encoded in full on the wire and the existing entry is kept intact.
    ///
    /// This test uses two atoms that hash to the same slot (verified by
    /// `prime_2039_hash`): `atom_67` and `atom_164` both land on slot 1726.
    /// After encoding a message with `atom_67` (teaching it to slot 1726),
    /// a second message with `atom_164` must:
    ///   - encode `atom_164` in full (not as an ATOM_CACHE_REF)
    ///   - leave `atom_67` still installed in slot 1726 (not evicted)
    ///
    /// Fails before the fix because `lookup_outbound` returns `Miss { cix }`
    /// for both the empty-slot and collision cases, and `teach_outbound`
    /// then overwrites the existing entry.
    #[test]
    fn collision_does_not_evict_existing_entry() {
        let atom_first = Atom::from_utf8(b"atom_67").unwrap();
        let atom_second = Atom::from_utf8(b"atom_164").unwrap();

        // Verify both hash to the same slot (test precondition).
        let slot_first = prime_2039_hash(atom_first.as_bytes()) as u16;
        let slot_second = prime_2039_hash(atom_second.as_bytes()) as u16;
        assert_eq!(
            slot_first, slot_second,
            "test precondition: both atoms must hash to the same slot; got {} vs {}",
            slot_first, slot_second
        );

        let mut cache = AtomCache::default();

        // Encode a header carrying atom_first -- teaches slot.
        let _encoded_first = encode_dist_header(vec![atom_first.clone()], &mut cache);

        // atom_first must now be cached at slot_first.
        assert!(
            matches!(
                cache.lookup_outbound(&atom_first),
                OutboundLookup::Hit { .. }
            ),
            "atom_first must be a cache Hit after teaching it"
        );

        // Now encode a header carrying atom_second (collides at same slot).
        // OTP behaviour: collision -> atom_second is NOT cached; atom_first stays.
        let encoded_second = encode_dist_header(vec![atom_second.clone()], &mut cache);

        // atom_second must NOT be installed; it should still be a collision (not a Hit).
        // After the fix, the caller treats collision as Full/SkipCache and does not
        // call teach_outbound.  Check that atom_first is still the slot occupant.
        assert!(
            matches!(
                cache.lookup_outbound(&atom_first),
                OutboundLookup::Hit { .. }
            ),
            "atom_first must remain cached at its slot after a collision from atom_second"
        );

        // atom_second must not appear in the attab (no cache reference was assigned).
        // If it is in attab, the header claimed a new-entry slot it should not have.
        // (A correctly encoded collision emits atom_second in full; attab is empty.)
        assert!(
            encoded_second.attab.is_empty(),
            "colliding atom must not be in attab (should be encoded in full, not via cache); \
             attab: {:?}",
            encoded_second.attab
        );
    }

    /// When two distinct atoms in the **same** `encode_dist_header` call hash to
    /// the same vacant slot, the second atom must be treated as a cache miss that
    /// cannot be installed (same as `OutboundLookup::Full`): it is omitted from
    /// the header and from `attab`, and the body encoder emits it in full.
    ///
    /// Without the fix, the classification loop calls `lookup_outbound` for both
    /// atoms before `teach_outbound` is ever called (teaching is deferred until
    /// after the loop).  Both calls return `Miss { cix: 1726 }` and both atoms
    /// are pushed into `entries` with `is_new = true`.  The decoder then sees
    /// the same slot marked new twice and raises `DuplicateNewEntry`.
    ///
    /// OTP's `insert_acache_map` (external.c:283-295) handles this identically:
    /// it records each atom in a per-message `cix[]` array using the per-slot
    /// `iix` field as a "claimed" sentinel; the second atom hitting the same slot
    /// finds `iix >= 0` and is silently skipped, falling back to full wire
    /// encoding.
    ///
    /// This test FAILS before the fix (the round-trip returns `DuplicateNewEntry`)
    /// and PASSES after (the second atom is omitted from the header; attab has
    /// one entry, not two; the decoder succeeds).
    #[test]
    fn intra_batch_hash_collision_round_trips() {
        // atom_67 and atom_164 both hash to slot 1726 under prime_2039_hash.
        // Verified by the brute-force helper below; hardcoded to avoid running
        // the search on every test invocation.
        let atom_a = Atom::from_utf8(b"atom_67").unwrap();
        let atom_b = Atom::from_utf8(b"atom_164").unwrap();

        // Precondition: both atoms hash to the same slot.
        let slot_a = prime_2039_hash(atom_a.as_bytes()) as u16;
        let slot_b = prime_2039_hash(atom_b.as_bytes()) as u16;
        assert_eq!(
            slot_a, slot_b,
            "test precondition: atom_a and atom_b must hash to the same slot; got {} vs {}",
            slot_a, slot_b
        );

        let mut cache = AtomCache::default();

        // Encode both atoms in a single call with a vacant cache.
        let encoded = encode_dist_header(vec![atom_a.clone(), atom_b.clone()], &mut cache);

        // Round-trip: decode the header with a fresh inbound cache.
        let mut inbound_cache = AtomCache::default();
        // The encoded header starts at byte 0; skip the 'D' tag byte (index 1)
        // and pass the rest to decode_dist_header (which expects bytes after 'D').
        // Layout: [131, 'D', ...rest...]  -> rest starts at offset 2.
        let result = decode_dist_header(&encoded.bytes[2..], &mut inbound_cache);
        assert!(
            result.is_ok(),
            "decode_dist_header must succeed after the fix; got: {:?}",
            result.err()
        );

        // atom_a was first: it must be in attab (taught via the header).
        assert!(
            encoded.attab.contains(&atom_a),
            "atom_a (first atom, vacant slot) must appear in attab; attab: {:?}",
            encoded.attab
        );

        // atom_b was second: it collides with atom_a's slot and must NOT be in attab.
        // The body encoder will emit atom_b in full.
        assert!(
            !encoded.attab.contains(&atom_b),
            "atom_b (intra-batch collision) must NOT be in attab; attab: {:?}",
            encoded.attab
        );

        // attab must have exactly one entry (atom_a only).
        assert_eq!(
            encoded.attab.len(),
            1,
            "attab must contain exactly one atom (atom_a); got: {:?}",
            encoded.attab
        );
    }

    /// Brute-force helper used to discover the collision pair above.
    /// Not run as a test (no `#[test]`); kept here for documentation.
    #[allow(dead_code)]
    fn find_collision_pair() -> Option<(String, String, usize)> {
        let mut slots: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
        for i in 0u32..10_000 {
            let name = format!("atom_{}", i);
            let slot = prime_2039_hash(name.as_bytes());
            if let Some(prev) = slots.get(&slot) {
                return Some((prev.clone(), name, slot));
            }
            slots.insert(slot, name);
        }
        None
    }

    #[test]
    fn atom_collection_preserves_wire_first_seen_order_across_every_shape() {
        let atom = |name: &str| Atom::from_utf8(name.as_bytes()).unwrap();
        let names = [
            "tuple",
            "list",
            "tail",
            "map_key",
            "map_value",
            "record_module",
            "record_name",
            "record_field",
            "record_value",
            "pid_node",
            "port_node",
            "ref_node",
            "export_module",
            "export_function",
            "fun_module",
            "fun_creator_node",
            "free_var",
        ];
        let atoms: Vec<Atom> = names.iter().map(|name| atom(name)).collect();

        let term = Term::Tuple(vec![
            Term::Atom(atoms[0].clone()),
            Term::List {
                elements: vec![Term::Atom(atoms[1].clone())],
                tail: Box::new(Term::Atom(atoms[2].clone())),
            },
            Term::Map(vec![(
                Term::Atom(atoms[3].clone()),
                Term::Atom(atoms[4].clone()),
            )]),
            Term::native_record(erly_etf::NativeRecord {
                module: atoms[5].clone(),
                name: atoms[6].clone(),
                is_exported: true,
                fields: vec![(atoms[7].clone(), Term::Atom(atoms[8].clone()))],
            }),
            Term::Pid(Pid::new(atoms[9].clone(), 1, 2, 3)),
            Term::Port(Port::new(atoms[10].clone(), 4, 5)),
            Term::Reference(Ref::new(atoms[11].clone(), 6, &[7]).unwrap()),
            Term::Export(Export {
                module: atoms[12].clone(),
                function: atoms[13].clone(),
                arity: 0,
            }),
            Term::new_fun(NewFun {
                size: 0,
                arity: 0,
                uniq: [0; 16],
                index: 0,
                module: atoms[14].clone(),
                old_index: 0,
                old_uniq: 0,
                pid: Pid::new(atoms[15].clone(), 0, 0, 0),
                free_vars: vec![Term::Atom(atoms[16].clone())],
            }),
        ]);

        let mut collected = Vec::new();
        collect_atoms(&term, &mut collected);
        assert_eq!(collected, atoms);

        let encoded = encode_term_with_refs(&term, &collected);
        let reference_indices: Vec<u8> = encoded
            .windows(2)
            .filter_map(|pair| (pair[0] == 82).then_some(pair[1]))
            .collect();
        assert_eq!(reference_indices, (0..17).collect::<Vec<_>>());
    }

    #[test]
    fn cache_aware_encoding_without_references_matches_standard_etf_bytes() {
        let atom = |name: &str| Atom::from_utf8(name.as_bytes()).unwrap();
        let creator_node = atom("creator@host");
        let term = Term::Map(vec![(
            Term::Tuple(vec![Term::Atom(atom("key")), Term::SmallInteger(1)]),
            Term::native_record(erly_etf::NativeRecord {
                module: atom("record_module"),
                name: atom("record_name"),
                is_exported: false,
                fields: vec![(
                    atom("field"),
                    Term::new_fun(NewFun {
                        size: 0,
                        arity: 1,
                        uniq: [3; 16],
                        index: 4,
                        module: atom("fun_module"),
                        old_index: -5,
                        old_uniq: 6,
                        pid: Pid::new(creator_node, 7, 8, 9),
                        free_vars: vec![Term::List {
                            elements: vec![Term::Atom(atom("free"))],
                            tail: Box::new(Term::Atom(atom("tail"))),
                        }],
                    }),
                )],
            }),
        )]);

        let encoded = encode_term_with_refs(&term, &[]);
        let mut standard = Vec::new();
        erly_etf::encode_term(&term, &mut standard);
        assert_eq!(encoded, standard);
    }

    #[test]
    fn cache_aware_list_selection_matches_standard_etf_boundaries() {
        let proper_bytes = |len: usize, byte: u8| Term::List {
            elements: vec![Term::SmallInteger(byte); len],
            tail: Box::new(Term::Nil),
        };

        assert_eq!(
            encode_term_with_refs(&proper_bytes(0, 0), &[]),
            vec![106],
            "an empty proper list is NIL_EXT"
        );
        assert_eq!(
            encode_term_with_refs(
                &Term::List {
                    elements: vec![Term::SmallInteger(0), Term::SmallInteger(255)],
                    tail: Box::new(Term::Nil),
                },
                &[],
            ),
            vec![107, 0, 2, 0, 255],
            "a proper byte list is STRING_EXT"
        );

        let max_string = encode_term_with_refs(&proper_bytes(u16::MAX as usize, 7), &[]);
        let mut expected_max_string = vec![107, 255, 255];
        expected_max_string.extend(std::iter::repeat_n(7, u16::MAX as usize));
        assert_eq!(max_string, expected_max_string);

        let oversized = encode_term_with_refs(&proper_bytes(u16::MAX as usize + 1, 7), &[]);
        let mut expected_oversized = vec![108, 0, 1, 0, 0];
        for _ in 0..=u16::MAX {
            expected_oversized.extend_from_slice(&[97, 7]);
        }
        expected_oversized.push(106);
        assert_eq!(
            oversized, expected_oversized,
            "a byte list beyond the u16 STRING_EXT limit is LIST_EXT"
        );

        assert_eq!(
            encode_term_with_refs(
                &Term::List {
                    elements: vec![Term::Integer(256)],
                    tail: Box::new(Term::Nil),
                },
                &[],
            ),
            vec![108, 0, 0, 0, 1, 98, 0, 0, 1, 0, 106],
            "a proper non-byte list is LIST_EXT"
        );
        assert_eq!(
            encode_term_with_refs(
                &Term::List {
                    elements: vec![Term::SmallInteger(1)],
                    tail: Box::new(Term::SmallInteger(2)),
                },
                &[],
            ),
            vec![108, 0, 0, 0, 1, 97, 1, 97, 2],
            "an improper byte list is LIST_EXT"
        );
        assert_eq!(
            encode_term_with_refs(
                &Term::List {
                    elements: vec![],
                    tail: Box::new(Term::SmallInteger(2)),
                },
                &[],
            ),
            vec![108, 0, 0, 0, 0, 97, 2],
            "an empty improper list retains its explicit tail"
        );
    }

    #[test]
    fn nested_cached_new_funs_patch_each_size_after_its_own_environment() {
        let atom = |name: &str| Atom::from_utf8(name.as_bytes()).unwrap();
        let attab = vec![
            atom("outer_module"),
            atom("outer@host"),
            atom("inner_module"),
            atom("inner@host"),
            atom("inner_free"),
            atom("outer_trailing"),
        ];
        let inner = Term::new_fun(NewFun {
            size: 0,
            arity: 2,
            uniq: [0x22; 16],
            index: 3,
            module: attab[2].clone(),
            old_index: 4,
            old_uniq: -5,
            pid: Pid::new(attab[3].clone(), 6, 7, 8),
            free_vars: vec![Term::Atom(attab[4].clone())],
        });
        let outer = Term::new_fun(NewFun {
            size: 0,
            arity: 1,
            uniq: [0x11; 16],
            index: 1,
            module: attab[0].clone(),
            old_index: 9,
            old_uniq: 10,
            pid: Pid::new(attab[1].clone(), 1, 2, 3),
            free_vars: vec![inner, Term::Atom(attab[5].clone())],
        });

        let encoded = encode_term_with_refs(&outer, &attab);
        let mut expected = vec![112, 0, 0, 0, 108, 1];
        expected.extend_from_slice(&[0x11; 16]);
        expected.extend_from_slice(&1u32.to_be_bytes());
        expected.extend_from_slice(&2u32.to_be_bytes());
        expected.extend_from_slice(&[82, 0, 97, 9, 97, 10, 88, 82, 1]);
        expected.extend_from_slice(&1u32.to_be_bytes());
        expected.extend_from_slice(&2u32.to_be_bytes());
        expected.extend_from_slice(&3u32.to_be_bytes());
        expected.extend_from_slice(&[112, 0, 0, 0, 55, 2]);
        expected.extend_from_slice(&[0x22; 16]);
        expected.extend_from_slice(&3u32.to_be_bytes());
        expected.extend_from_slice(&1u32.to_be_bytes());
        expected.extend_from_slice(&[82, 2, 97, 4, 98]);
        expected.extend_from_slice(&(-5i32).to_be_bytes());
        expected.extend_from_slice(&[88, 82, 3]);
        expected.extend_from_slice(&6u32.to_be_bytes());
        expected.extend_from_slice(&7u32.to_be_bytes());
        expected.extend_from_slice(&8u32.to_be_bytes());
        expected.extend_from_slice(&[82, 4, 82, 5]);
        assert_eq!(encoded, expected);

        let mut prefixed = vec![0xaa, 0xbb, 0xcc, 0xdd];
        encode_term_with_refs_into(&outer, &attab, &mut prefixed);
        assert_eq!(&prefixed[..4], &[0xaa, 0xbb, 0xcc, 0xdd]);
        assert_eq!(&prefixed[4..], encoded);

        let outer_size = u32::from_be_bytes(encoded[1..5].try_into().unwrap());
        let inner_tag = encoded[1..]
            .iter()
            .position(|byte| *byte == 112)
            .map(|offset| offset + 1)
            .expect("nested NEW_FUN_EXT");
        let inner_size =
            u32::from_be_bytes(encoded[inner_tag + 1..inner_tag + 5].try_into().unwrap());
        assert_eq!(outer_size, 108);
        assert_eq!(inner_size, 55);
        assert_eq!(outer_size as usize, encoded.len() - 1);
        assert_eq!(
            inner_size as usize,
            encoded.len() - inner_tag - 1 - 2,
            "inner fun excludes the trailing outer cache ref"
        );

        let (decoded, rest) = erly_etf::decode_term_resolving_cache_refs(&encoded, &attab).unwrap();
        assert!(rest.is_empty());
        let Term::NewFun(decoded_outer) = &decoded else {
            panic!("expected outer NewFun");
        };
        assert_eq!(decoded_outer.size, 108);
        assert_eq!(decoded_outer.free_vars.len(), 2);
        let Term::NewFun(decoded_inner) = &decoded_outer.free_vars[0] else {
            panic!("expected nested NewFun");
        };
        assert_eq!(decoded_inner.size, 55);
        assert_eq!(decoded_outer.free_vars[1], Term::Atom(attab[5].clone()));
        assert_eq!(encode_term_with_refs(&decoded, &attab), encoded);
    }

    #[test]
    fn million_element_flat_tuple_uses_the_width_constant_fast_path() {
        let element_count = 1_000_000usize;
        let term = Term::Tuple(vec![Term::SmallInteger(7); element_count]);

        let mut atoms = Vec::new();
        collect_atoms(&term, &mut atoms);
        assert!(atoms.is_empty());

        let encoded = encode_term_with_refs(&term, &[]);
        assert_eq!(encoded.len(), 5 + element_count * 2);
        assert_eq!(&encoded[..5], &[105, 0, 15, 66, 64]);
        assert!(
            encoded[5..]
                .as_chunks::<2>()
                .0
                .iter()
                .all(|element| *element == [97, 7])
        );
    }

    #[test]
    fn structured_term_atoms_use_cache_refs() {
        let node = Atom::from_utf8(b"node@host").unwrap();
        let module = Atom::from_utf8(b"kernel").unwrap();
        let function = Atom::from_utf8(b"spawn").unwrap();
        let free = Atom::from_utf8(b"free_var").unwrap();
        let pid = Pid::new(node.clone(), 7, 0, 1);
        let port = Port::new(node.clone(), 11, 1);
        let reference = Ref::new(node.clone(), 1, &[13, 17]).unwrap();
        let term = Term::Tuple(vec![
            Term::Pid(pid.clone()),
            Term::Port(port),
            Term::Reference(reference),
            Term::Export(Export {
                module: module.clone(),
                function: function.clone(),
                arity: 3,
            }),
            Term::new_fun(NewFun {
                size: 55,
                arity: 1,
                uniq: [1; 16],
                index: 2,
                module: module.clone(),
                old_index: 9,
                old_uniq: -1,
                pid,
                free_vars: vec![Term::Atom(free.clone())],
            }),
        ]);

        let mut atoms = Vec::new();
        collect_atoms(&term, &mut atoms);

        assert_eq!(atoms, vec![node, module, function, free]);

        let encoded = encode_term_with_refs(&term, &atoms);
        let atom_cache_ref_tags = encoded.iter().filter(|&&byte| byte == 82u8).count();
        assert_eq!(
            atom_cache_ref_tags, 8,
            "Pid, Port, Reference, Export, and NewFun atom fields must use cache refs"
        );

        let (decoded, rest) = erly_etf::decode_term_resolving_cache_refs(&encoded, &atoms).unwrap();
        assert!(rest.is_empty());
        assert_eq!(decoded, term);
    }

    #[test]
    fn native_record_metadata_uses_atom_cache_refs() {
        let module = Atom::from_utf8(b"foo").unwrap();
        let name = Atom::from_utf8(b"point").unwrap();
        let field = Atom::from_utf8(b"x").unwrap();
        let term = Term::native_record(erly_etf::NativeRecord {
            module: module.clone(),
            name: name.clone(),
            is_exported: false,
            fields: vec![(field.clone(), Term::Atom(field.clone()))],
        });
        let attab = vec![module, name, field.clone()];

        let encoded = encode_term_with_refs(&term, &attab);
        assert_eq!(
            encoded,
            vec![
                67, // RECORD_EXT
                0, 0, 0, 1, // field count
                0, // private
                82, 0, // module
                82, 1, // name
                82, 2, // field name
                82, 2, // field value
            ]
        );

        let (decoded, rest) = erly_etf::decode_term_resolving_cache_refs(&encoded, &attab).unwrap();
        assert!(rest.is_empty());
        assert_eq!(decoded, term);
    }

    /// `SeenBitset` must address every cache slot up to and including the
    /// 11-bit max (`CACHE_SIZE - 1` = 2047); the word index lands at the last
    /// word (`2047 / 64 == 31`) and the bit position at `2047 % 64 == 63`.
    /// A regression that mis-sized the array or truncated the index would
    /// panic here.
    #[test]
    fn seen_bitset_addresses_max_cix() {
        let mut bs = SeenBitset::new();
        assert!(!bs.test_and_set(2047), "max slot must be vacant initially");
        assert!(
            bs.test_and_set(2047),
            "max slot must read as occupied on the second probe"
        );
        // Neighbouring bits stay clear (no aliasing into adjacent slots).
        let mut bs2 = SeenBitset::new();
        assert!(!bs2.test_and_set(2047));
        assert!(
            !bs2.test_and_set(2046),
            "setting slot 2047 must not pollute slot 2046"
        );
        assert!(
            !bs2.test_and_set(0),
            "setting slot 2047 must not pollute slot 0"
        );
    }

    /// End-to-end: an inbound distribution header that teaches a new atom at
    /// the maximum cache index (2047) must round-trip through
    /// `decode_dist_header`. The 11-bit `cix` is assembled as
    /// `(upper_cix << 8) | lower_cix` with `upper_cix <= 7`, so `cix = 2047`
    /// is the largest reachable value.
    #[test]
    fn decode_dist_header_round_trips_max_cix() {
        // Wire layout for one new entry at cix = 2047 = 0b111_11111111:
        //   upper_cix = 0b111 (top 3 bits) -> nibble = 0b1000 | 0b111 = 0b1111 (is_new + upper)
        //   lower_cix = 0xFF
        //   long_atoms = 0 (we use a short atom)
        // Flag bytes: floor(N/2) + 1 = 1 byte.
        //   Nibble 0 in low half = 0b1111 (0x0F); LongAtoms nibble at position
        //   1 = 0 (no long atoms).  Byte: 0x0F.
        // N = 1.
        // Body of decode_dist_header (starts AFTER the 'D' and AFTER VERSION):
        //   [N=1, flags=0x0F, lower_cix=0xFF, atom_len=2, 'h','i']
        let header_input: Vec<u8> = vec![1, 0x0F, 0xFF, 2, b'h', b'i'];
        let mut cache = AtomCache::default();
        let (attab, consumed) =
            decode_dist_header(&header_input, &mut cache).expect("decode succeeds");
        assert_eq!(consumed, header_input.len(), "consumed full header");
        assert_eq!(attab.len(), 1);
        assert_eq!(attab[0].as_str(), "hi");

        // Slot 2047 must now resolve to the taught atom.
        let resolved = cache.resolve_inbound(2047).expect("slot 2047 populated");
        assert_eq!(resolved.as_str(), "hi");
    }

    #[test]
    fn outbound_and_inbound_reusable_tables_retain_capacity_across_messages() {
        let mut sender = AtomCache::default();
        let mut receiver = AtomCache::default();

        let ctrl = Term::Tuple(vec![
            Term::SmallInteger(2),
            Term::Atom(Atom::from_static("cookie")),
            Term::Atom(Atom::from_static("rex")),
        ]);
        let payload = Term::Tuple(vec![
            Term::Atom(Atom::from_static("call")),
            Term::Atom(Atom::from_static("pg")),
            Term::Atom(Atom::from_static("which_groups")),
        ]);

        let mut wire1 = Vec::new();
        encode_outbound_message_into(&ctrl, Some(&payload), &mut sender, &mut wire1);
        sender.commit_pending_outbound();
        let out_cap = sender.out_attab.capacity();
        let scratch_cap = sender.scratch_atoms.capacity();
        let (_, consumed1) = decode_dist_header_into(&wire1[2..], &mut receiver).unwrap();
        let in_cap = receiver.in_attab.capacity();
        let (decoded_ctrl, rest1) =
            erly_etf::decode_term_resolving_cache_refs(&wire1[2 + consumed1..], &receiver.in_attab)
                .unwrap();
        let (decoded_payload, rest2) =
            erly_etf::decode_term_resolving_cache_refs(rest1, &receiver.in_attab).unwrap();
        assert!(rest2.is_empty());
        assert_eq!(decoded_ctrl, ctrl);
        assert_eq!(decoded_payload, payload);

        let mut wire2 = Vec::new();
        encode_outbound_message_into(&ctrl, Some(&payload), &mut sender, &mut wire2);
        sender.commit_pending_outbound();
        let (_, consumed2) = decode_dist_header_into(&wire2[2..], &mut receiver).unwrap();
        assert!(
            consumed2 < consumed1,
            "second message uses taught cache refs"
        );
        assert_eq!(sender.out_attab.capacity(), out_cap);
        assert_eq!(sender.scratch_atoms.capacity(), scratch_cap);
        assert_eq!(receiver.in_attab.capacity(), in_cap);
    }

    /// Encoding stages new outbound atoms instead of teaching them: the
    /// cache stays untouched until the caller commits, and a discard leaves
    /// it exactly as it was, so a rejected frame cannot advertise atoms the
    /// peer never received.
    #[test]
    fn outbound_teachings_stage_until_commit_or_discard() {
        let mut cache = AtomCache::default();
        let ctrl = Term::Tuple(vec![
            Term::SmallInteger(2),
            Term::Atom(Atom::from_static("stage_me")),
            Term::Atom(Atom::from_static("rex")),
        ]);
        let payload = Term::Atom(Atom::from_static("call"));

        let mut wire = Vec::new();
        encode_outbound_message_into(&ctrl, Some(&payload), &mut cache, &mut wire);
        assert!(
            wire.starts_with(&[131, b'D']),
            "header must be written before commit"
        );
        assert!(
            cache.out_arr.iter().all(|slot| slot.is_none()),
            "staged teachings must not touch the outbound table"
        );

        // Discarding the staged frame leaves the cache untouched.
        cache.discard_pending_outbound();
        assert!(
            cache.out_arr.iter().all(|slot| slot.is_none()),
            "discarded teachings must stay unapplied"
        );

        // Re-encode (the discard cleared the staging) and commit.
        let mut wire = Vec::new();
        encode_outbound_message_into(&ctrl, Some(&payload), &mut cache, &mut wire);
        cache.commit_pending_outbound();
        let taught = cache.out_arr.iter().filter(|slot| slot.is_some()).count();
        assert_eq!(taught, 3, "commit must apply every staged teaching");

        // A committed atom is a hit on the next encode: the header shrinks.
        let mut wire2 = Vec::new();
        encode_outbound_message_into(&ctrl, Some(&payload), &mut cache, &mut wire2);
        cache.commit_pending_outbound();
        let header_len1 = wire.len();
        let header_len2 = wire2.len();
        assert!(
            header_len2 < header_len1,
            "second encode must reuse taught slots: {header_len2} < {header_len1}"
        );
    }

    #[test]
    fn public_slot_operations_reject_out_of_range_cix() {
        let mut cache = AtomCache::default();
        let mut seen = SeenBitset::new();
        let atom = Atom::from_static("ok");

        for bad_cix in [2048u16, 4096, u16::MAX] {
            assert_eq!(
                cache.teach_outbound(bad_cix, atom.clone()),
                Err(AtomCacheError::InvalidCacheIndex { cix: bad_cix })
            );
            assert_eq!(
                cache.install_inbound(bad_cix, atom.clone(), &mut seen),
                Err(AtomCacheError::InvalidCacheIndex { cix: bad_cix })
            );
            assert_eq!(
                cache.resolve_inbound(bad_cix),
                Err(AtomCacheError::InvalidCacheIndex { cix: bad_cix })
            );
        }
    }

    #[test]
    fn truncated_slice_reports_remaining_deficit() {
        let mut cache = AtomCache::default();
        // 1 entry, new entry at slot 0, declared atom length 5, only 2 bytes present.
        let bytes = [
            1u8,    // N = 1
            0x08u8, // tix 0: is_new=1, upper_cix=0; long_atoms=0
            0x00u8, // lower_cix = 0
            5u8,    // declared length = 5
            b'a', b'b',
        ];
        let err = decode_dist_header(&bytes, &mut cache).unwrap_err();
        assert_eq!(
            err,
            AtomCacheError::Truncated {
                position: 4,
                needed: 3,
            }
        );
    }

    #[test]
    fn overlong_utf8_atom_returns_invalid_atom_text_describing_length() {
        let mut cache = AtomCache::default();
        let mut bytes = vec![
            1u8,    // N = 1
            0x18u8, // tix 0: is_new=1, upper_cix=0; long_atoms=1 (bit 4)
            0x00u8, // lower_cix = 0
            0x01u8, // declared 16-bit length = 256 (0x0100)
            0x00u8,
        ];
        bytes.extend(std::iter::repeat_n(b'a', 256));
        let err = decode_dist_header(&bytes, &mut cache).unwrap_err();
        assert_eq!(err, AtomCacheError::InvalidAtomText { cix: 0 });
        assert!(
            err.to_string().contains("255"),
            "diagnostic should explain the 255-character limit: {err}"
        );
    }
}
