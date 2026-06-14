//! Per-connection bidirectional atom cache for `DFLAG_DIST_HDR_ATOM_CACHE`.
//!
//! When `DFLAG_DIST_HDR_ATOM_CACHE` is negotiated, the connection maintains
//! two independent 2048-slot tables:
//!
//! - `in_arr`: atoms the peer has taught us (used for decoding).
//! - `out_arr`: atoms we have taught the peer (used for encoding).
//!
//! The cache mirrors `ERTS_ATOM_CACHE_SIZE` from
//! `erts/emulator/beam/external.h:102`.  Hash-slot assignment on the encoder
//! side uses `atom_name_bytes % 2039` (mirroring OTP's `atom2cix` at
//! `external.c:211-229`, which hashes `atom_val(atom) % ERTS_USE_ATOM_CACHE_SIZE`).
//! On the decoder side, slot assignment is fully determined by the wire bytes.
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
    /// `idx` is bounded to `CACHE_SIZE` by the decoder's `cix < CACHE_SIZE`
    /// guard before this is called; the `idx / 64` and `idx % 64` arithmetic
    /// is therefore safely in range.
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

/// Compute the initial cache slot for an atom given its UTF-8 name bytes.
///
/// This mirrors OTP's `atom2cix`:
///
/// ```text
/// atom_val % ERTS_USE_ATOM_CACHE_SIZE
/// ```
///
/// On OTP's side, `atom_val` is the atom's index into the runtime atom table.
/// We cannot replicate that value from the outside.  Instead, we use a stable
/// hash of the atom's UTF-8 name bytes modulo 2039, which produces the same
/// distribution quality.  The encoder only uses this to pick a *starting slot*;
/// the decoder always reads the slot from the wire.
///
/// Wire-format compatibility is unaffected by the divergence: each direction
/// of a connection has its own cache state, and the receiver learns slots
/// from the bytes it receives -- not from re-hashing.  An OTP peer and our
/// encoder will place the same atom at different slots, and that is fine.
pub fn prime_2039_hash(name_bytes: &[u8]) -> usize {
    // FNV-1a hash, then reduce mod 2039.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in name_bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    (h as usize) % HASH_MOD
}

/// Per-connection bidirectional atom cache.
///
/// Tracks the outbound cache (atoms we have taught the peer) and the inbound
/// cache (atoms the peer has taught us) independently, matching the
/// `erts_atom_cache`'s `out_arr` / `in_arr` layout in `external.h:102-107`.
#[derive(Debug)]
pub struct AtomCache {
    /// Inbound table: index = cache slot, value = atom the peer taught us.
    /// `None` means the slot has not been populated yet.
    in_arr: Box<[Option<Atom>; CACHE_SIZE]>,
    /// Outbound table: index = cache slot, value = atom we taught the peer.
    /// `None` means we have not populated this slot yet.
    out_arr: Box<[Option<Atom>; CACHE_SIZE]>,

    // Observability counters.
    pub(crate) inbound_hits: u64,
    pub(crate) inbound_misses: u64,
    pub(crate) outbound_hits: u64,
    pub(crate) outbound_misses: u64,
}

impl Default for AtomCache {
    fn default() -> Self {
        // Atom is Clone but not Copy, so we cannot use a const array literal.
        // vec![None; CACHE_SIZE] uses Clone, into_boxed_slice + try_into
        // yields the fixed-size boxed array we want.
        let none_array = || -> Box<[Option<Atom>; CACHE_SIZE]> {
            vec![None; CACHE_SIZE]
                .into_boxed_slice()
                .try_into()
                .unwrap()
        };
        Self {
            in_arr: none_array(),
            out_arr: none_array(),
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
    pub fn teach_outbound(&mut self, cix: u16, atom: Atom) {
        self.out_arr[cix as usize] = Some(atom);
    }

    // ---- Decoder side ----

    /// Apply a new-entry record from an inbound distribution header.
    ///
    /// Returns `Err(AtomCacheError::DuplicateNewEntry)` if the same slot
    /// is marked new twice in the same message header (the header is parsed
    /// in a single pass before body decode, so we detect duplicates here).
    pub fn install_inbound(
        &mut self,
        cix: u16,
        atom: Atom,
        seen_in_this_msg: &mut SeenBitset,
    ) -> Result<(), AtomCacheError> {
        let idx = cix as usize;
        if seen_in_this_msg.test_and_set(idx) {
            return Err(AtomCacheError::DuplicateNewEntry { cix });
        }
        self.in_arr[idx] = Some(atom);
        Ok(())
    }

    /// Resolve a cache-reference from the inbound table.
    ///
    /// `cix` is the full 11-bit cache index assembled from the wire nibble +
    /// InternalSegmentIndex byte.
    pub fn resolve_inbound(&mut self, cix: u16) -> Result<Atom, AtomCacheError> {
        let idx = cix as usize;
        match &self.in_arr[idx] {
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
    /// Total inbound cache hits (body refs resolved to a known slot).
    pub inbound_hits: u64,
    /// Total inbound cache misses (body refs to an unknown slot; each
    /// surfaces as [`AtomCacheError::UnknownCacheSlot`]).
    pub inbound_misses: u64,
    /// Total outbound cache hits (atoms reused from the outbound table).
    pub outbound_hits: u64,
    /// Total outbound cache misses (atoms taught to the peer this message).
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
    /// A new-entry atom-cache ref carried a byte sequence that is not
    /// valid UTF-8.  The wire did carry text; the text was corrupt.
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
                write!(f, "new-entry atom at cache slot {cix} is not valid UTF-8")
            }
        }
    }
}

impl std::error::Error for AtomCacheError {}

// ---------------------------------------------------------------------------
// Wire-format encoder / decoder helpers
// ---------------------------------------------------------------------------

/// Output of [`encode_dist_header`]: the header bytes plus a mapping from
/// per-message internal reference index to cache slot for body encoding.
pub struct EncodedHeader {
    /// The raw distribution header bytes (including the `'D'` tag byte and
    /// everything through the last flag nibble byte and all per-ref entries).
    pub bytes: Vec<u8>,
    /// Per-message atom translation table: `attab[tix]` is the `Atom` whose
    /// body occurrences should be replaced with `ATOM_CACHE_REF tix`.
    pub attab: Vec<Atom>,
}

/// Build a distribution header for `atoms`, updating the outbound cache in
/// `cache`.
///
/// Returns the header bytes and the per-message attab (tix -> Atom).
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
pub fn encode_dist_header(atoms: Vec<Atom>, cache: &mut AtomCache) -> EncodedHeader {
    // Deduplicate while preserving the first-seen order.  OTP assigns tix by
    // insertion order, so we must be deterministic.
    let mut seen: std::collections::HashSet<Atom> = std::collections::HashSet::new();
    let mut ordered: Vec<Atom> = Vec::new();
    for atom in atoms {
        if seen.insert(atom.clone()) {
            ordered.push(atom);
            if ordered.len() == MAX_ENTRIES_PER_MSG {
                break;
            }
        }
    }

    // Classify each deduplicated atom:
    //   Hit  { cix } -- already cached; emit as cached ref (is_new = false).
    //   Miss { cix } -- slot empty; emit as new-entry ref (is_new = true) and teach.
    //   Full         -- slot occupied by a different atom; skip the cache entirely.
    //                   The atom is not in the header and not in attab; the body
    //                   encoder falls back to encoding it in full.
    // Only Hit and Miss atoms enter the header and the attab.
    //
    // Intra-batch collision: `teach_outbound` is deferred until after the loop,
    // so two distinct atoms that hash to the same vacant slot both produce
    // `Miss { cix }` from `lookup_outbound`.  The second one must NOT be pushed
    // with is_new=true -- the decoder's `install_inbound` would raise
    // `DuplicateNewEntry`.  We track which slots this batch has already claimed
    // and downgrade a second Miss on the same slot to the Full path (skip cache,
    // emit in full).  OTP's `insert_acache_map` (external.c:289) achieves the
    // same effect via its `iix >= 0` guard on the per-message `cix[]` array.
    let mut entries: Vec<(u16, bool, Atom)> = Vec::new();
    let mut attab: Vec<Atom> = Vec::new();
    let mut long_atoms = false;
    let mut claimed_cix = SeenBitset::new();

    for atom in &ordered {
        match cache.lookup_outbound(atom) {
            OutboundLookup::Hit { cix } => {
                entries.push((cix, false, atom.clone()));
                attab.push(atom.clone());
            }
            OutboundLookup::Miss { cix } => {
                if claimed_cix.test_and_set(cix as usize) {
                    // Intra-batch collision: an earlier atom in this batch already
                    // claims this slot.  Treat as Full -- skip cache; the body
                    // encoder emits this atom in full.
                    continue;
                }
                if atom.as_bytes().len() > 255 {
                    long_atoms = true;
                }
                entries.push((cix, true, atom.clone()));
                attab.push(atom.clone());
            }
            OutboundLookup::Full => {
                // Collision: encode in full, do not touch the cache.
            }
        }
    }

    let n = entries.len() as u8; // 0..=255; may be less than ordered.len()

    // Assemble the full header:
    //   [0] VERSION_MAGIC (131)
    //   [1] DIST_HEADER ('D' = 68)
    //   [2] N (number of refs)
    //   [3..3+flag_bytes] flag bytes (omitted when N = 0)
    //   per-ref data (omitted when N = 0)
    let mut header = Vec::new();
    header.push(131u8); // VERSION_MAGIC
    header.push(b'D'); // DIST_HEADER
    header.push(n);

    if n > 0 {
        // Flag-byte field size: floor(N/2) + 1 bytes per OTP's macro:
        //   ERTS_DIST_HDR_ATOM_CACHE_FLAG_BYTES(N) = ((N >> 1) & 0x7fffffff) + 1
        let flag_bytes = (n as usize / 2) + 1;

        // Build the flag-byte buffer.
        // Nibble for ref i lives at byte floor(i/2):
        //   low nibble (i even, bit_shift = 0) or high nibble (i odd, bit_shift = 4).
        //   nibble = NewCacheEntryFlag (bit 3) | upper_3_bits_of_cix (bits 0-2).
        // LongAtoms nibble lives at position N (the nibble immediately after the
        // last atom nibble), bit 0 of that nibble.
        let mut flags: Vec<u8> = vec![0u8; flag_bytes];
        for (tix, (cix, is_new, _atom)) in entries.iter().enumerate() {
            let mut nibble: u8 = (cix >> 8) as u8 & 0x07;
            if *is_new {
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

        // Build per-ref entries.  For each ref in order:
        //   InternalSegmentIndex (u8) = low 8 bits of cix
        //   [if new] AtomLength (u8 or u16 BE)
        //   [if new] AtomText (UTF-8 bytes)
        let mut ref_data: Vec<u8> = Vec::new();
        for (cix, is_new, atom) in &entries {
            ref_data.push((cix & 0xFF) as u8); // InternalSegmentIndex
            if *is_new {
                let text = atom.as_bytes();
                if long_atoms {
                    let len = text.len() as u16;
                    ref_data.extend_from_slice(&len.to_be_bytes());
                } else {
                    ref_data.push(text.len() as u8);
                }
                ref_data.extend_from_slice(text);
            }
        }

        header.extend_from_slice(&flags);
        header.extend_from_slice(&ref_data);

        // Commit new entries to the outbound cache.
        for (cix, is_new, atom) in &entries {
            if *is_new {
                cache.teach_outbound(*cix, atom.clone());
            }
        }
    }

    EncodedHeader {
        bytes: header,
        attab,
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
        if self.pos + n > self.bytes.len() {
            return Err(AtomCacheError::Truncated {
                position: self.pos,
                needed: n,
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
pub fn decode_dist_header(
    bytes: &[u8],
    cache: &mut AtomCache,
) -> Result<(Vec<Atom>, usize), AtomCacheError> {
    let mut cur = Cursor::new(bytes);

    let n = cur.read_u8()? as usize;

    // OTP wire-format invariant: N is a u8, so n > 255 is structurally
    // unreachable from valid input.  Kept to mirror OTP's defense-in-depth
    // check at external.c:993-994.
    if n > MAX_ENTRIES_PER_MSG {
        return Err(AtomCacheError::OverflowEntries { count: n as u16 });
    }

    if n == 0 {
        // Zero-entry header: no flag bytes needed beyond the N byte itself.
        // The body immediately follows.
        return Ok((Vec::new(), cur.pos));
    }

    // Flag-byte field: floor(N/2) + 1 bytes.
    let flag_bytes = n / 2 + 1;
    let flags_slice = cur.read_slice(flag_bytes)?.to_vec();

    // Read the LongAtoms flag from nibble at position N (the nibble after
    // the last ref nibble).
    let long_byte_idx = n / 2;
    let long_bit_shift = (n & 1) * 4;
    let long_atoms = (flags_slice[long_byte_idx] >> long_bit_shift) & 0x01 != 0;

    // Track which slots are newly populated in this message (for duplicate
    // detection).  Stack-allocated bitset (256 bytes); no per-message heap
    // traffic.  See `SeenBitset`.
    let mut seen_in_msg = SeenBitset::new();

    let mut attab: Vec<Atom> = Vec::with_capacity(n);

    for tix in 0..n {
        // Read nibble for ref tix.
        let byte_idx = tix / 2;
        let bit_shift = (tix & 1) * 4;
        let nibble = (flags_slice[byte_idx] >> bit_shift) & 0x0F;
        let is_new = (nibble & 0x08) != 0;
        let upper_cix = (nibble & 0x07) as u16;

        // Assemble the full 11-bit cache index.
        let lower_cix = cur.read_u8()? as u16;
        let cix = (upper_cix << 8) | lower_cix;
        // Mirrors OTP defense-in-depth at external.c:1073/1084; unreachable
        // from valid wire bytes (upper_cix <= 7, lower_cix <= 255 => max
        // 2047 < CACHE_SIZE=2048).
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

            // Install in the inbound cache, checking for duplicates.
            cache.install_inbound(cix, atom.clone(), &mut seen_in_msg)?;
            atom
        } else {
            // Cached reference: resolve from in_arr.
            cache.resolve_inbound(cix)?
        };

        attab.push(atom);
    }

    Ok((attab, cur.pos))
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
pub fn collect_atoms(term: &erly_etf::Term, out: &mut Vec<Atom>) {
    collect_atoms_inner(term, out);
}

fn collect_atoms_inner(term: &erly_etf::Term, out: &mut Vec<Atom>) {
    match term {
        erly_etf::Term::Atom(a) => {
            push_unique_atom(out, a);
        }
        erly_etf::Term::Tuple(elems) => {
            for e in elems {
                collect_atoms_inner(e, out);
            }
        }
        erly_etf::Term::List { elements, tail } => {
            for e in elements {
                collect_atoms_inner(e, out);
            }
            collect_atoms_inner(tail, out);
        }
        erly_etf::Term::Map(pairs) => {
            for (k, v) in pairs {
                collect_atoms_inner(k, out);
                collect_atoms_inner(v, out);
            }
        }
        erly_etf::Term::NativeRecord(record) => {
            for atom in std::iter::once(&record.module)
                .chain(std::iter::once(&record.name))
                .chain(record.fields.iter().map(|(field_name, _)| field_name))
            {
                push_unique_atom(out, atom);
            }
            for (_, value) in &record.fields {
                collect_atoms_inner(value, out);
            }
        }
        erly_etf::Term::Pid(pid) => {
            push_unique_atom(out, pid.node());
        }
        erly_etf::Term::Port(port) => {
            push_unique_atom(out, port.node());
        }
        erly_etf::Term::Reference(reference) => {
            push_unique_atom(out, reference.node());
        }
        erly_etf::Term::Export(export) => {
            push_unique_atom(out, &export.module);
            push_unique_atom(out, &export.function);
        }
        erly_etf::Term::NewFun(fun) => {
            push_unique_atom(out, &fun.module);
            push_unique_atom(out, fun.pid.node());
            for free_var in &fun.free_vars {
                collect_atoms_inner(free_var, out);
            }
        }
        // SmallInteger, Integer, BigInt, Float, Nil, Binary, and BitBinary
        // carry no atoms.
        _ => {}
    }
}

fn push_unique_atom(out: &mut Vec<Atom>, atom: &Atom) {
    if !out.iter().any(|existing| existing == atom) {
        out.push(atom.clone());
    }
}

// ---------------------------------------------------------------------------
// Replace atoms in an encoded term body with ATOM_CACHE_REF bytes
// ---------------------------------------------------------------------------

/// Encode a term tree, substituting atoms that appear in `attab` with
/// `ATOM_CACHE_REF` (tag 82, single payload byte = tix).
///
/// `attab[tix]` is the atom at internal reference index `tix`.
///
/// Terms not containing any atoms from `attab` are encoded normally via
/// `erly_etf::encode_term`.
pub fn encode_term_with_refs(term: &erly_etf::Term, attab: &[Atom]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_term_with_refs_inner(term, attab, &mut out);
    out
}

fn encode_term_with_refs_inner(term: &erly_etf::Term, attab: &[Atom], out: &mut Vec<u8>) {
    match term {
        erly_etf::Term::Atom(a) => {
            if let Some(tix) = attab.iter().position(|x| x == a) {
                // Replace with ATOM_CACHE_REF (tag 82).
                out.push(82u8);
                out.push(tix as u8);
            } else {
                erly_etf::encode_term(term, out);
            }
        }
        erly_etf::Term::Tuple(elems) => {
            // Emit SMALL_TUPLE_EXT (104) or LARGE_TUPLE_EXT (105) header,
            // then each element recursively.
            let arity = elems.len();
            if arity <= 255 {
                out.push(104u8); // SMALL_TUPLE_EXT
                out.push(arity as u8);
            } else {
                out.push(105u8); // LARGE_TUPLE_EXT
                out.extend_from_slice(&(arity as u32).to_be_bytes());
            }
            for e in elems {
                encode_term_with_refs_inner(e, attab, out);
            }
        }
        erly_etf::Term::List { elements, tail } => {
            // LIST_EXT (108): u32 length, elements, tail.
            out.push(108u8); // LIST_EXT
            out.extend_from_slice(&(elements.len() as u32).to_be_bytes());
            for e in elements {
                encode_term_with_refs_inner(e, attab, out);
            }
            encode_term_with_refs_inner(tail, attab, out);
        }
        erly_etf::Term::Map(pairs) => {
            out.push(116u8); // MAP_EXT
            out.extend_from_slice(&(pairs.len() as u32).to_be_bytes());
            for (k, v) in pairs {
                encode_term_with_refs_inner(k, attab, out);
                encode_term_with_refs_inner(v, attab, out);
            }
        }
        erly_etf::Term::NativeRecord(record) => {
            out.push(67u8); // RECORD_EXT
            out.extend_from_slice(&(record.fields.len() as u32).to_be_bytes());
            out.push(u8::from(record.is_exported));
            encode_atom_with_refs(&record.module, attab, out);
            encode_atom_with_refs(&record.name, attab, out);
            for (field_name, _) in &record.fields {
                encode_atom_with_refs(field_name, attab, out);
            }
            for (_, value) in &record.fields {
                encode_term_with_refs_inner(value, attab, out);
            }
        }
        erly_etf::Term::Pid(pid) => {
            out.push(88u8); // NEW_PID_EXT
            encode_atom_with_refs(pid.node(), attab, out);
            out.extend_from_slice(&pid.id().to_be_bytes());
            out.extend_from_slice(&pid.serial().to_be_bytes());
            out.extend_from_slice(&pid.creation().to_be_bytes());
        }
        erly_etf::Term::Port(port) => {
            out.push(120u8); // V4_PORT_EXT
            encode_atom_with_refs(port.node(), attab, out);
            out.extend_from_slice(&port.id().to_be_bytes());
            out.extend_from_slice(&port.creation().to_be_bytes());
        }
        erly_etf::Term::Reference(reference) => {
            let ids = reference.ids();
            out.push(90u8); // NEWER_REFERENCE_EXT
            out.extend_from_slice(&(ids.len() as u16).to_be_bytes());
            encode_atom_with_refs(reference.node(), attab, out);
            out.extend_from_slice(&reference.creation().to_be_bytes());
            for id in ids {
                out.extend_from_slice(&id.to_be_bytes());
            }
        }
        erly_etf::Term::Export(export) => {
            out.push(113u8); // EXPORT_EXT
            encode_atom_with_refs(&export.module, attab, out);
            encode_atom_with_refs(&export.function, attab, out);
            out.push(97u8); // SMALL_INTEGER_EXT
            out.push(export.arity);
        }
        erly_etf::Term::NewFun(fun) => {
            encode_new_fun_with_refs(fun, attab, out);
        }
        // All other term types: fall back to the standard encoder.
        other => {
            erly_etf::encode_term(other, out);
        }
    }
}

fn encode_new_fun_with_refs(fun: &erly_etf::NewFun, attab: &[Atom], out: &mut Vec<u8>) {
    out.push(112u8); // NEW_FUN_EXT
    let body_start = out.len();
    out.extend_from_slice(&0u32.to_be_bytes());

    out.push(fun.arity);
    out.extend_from_slice(&fun.uniq);
    out.extend_from_slice(&fun.index.to_be_bytes());
    out.extend_from_slice(&fun.num_free().to_be_bytes());
    encode_atom_with_refs(&fun.module, attab, out);
    encode_integer_field(fun.old_index, out);
    encode_integer_field(fun.old_uniq, out);
    out.push(88u8); // NEW_PID_EXT
    encode_atom_with_refs(fun.pid.node(), attab, out);
    out.extend_from_slice(&fun.pid.id().to_be_bytes());
    out.extend_from_slice(&fun.pid.serial().to_be_bytes());
    out.extend_from_slice(&fun.pid.creation().to_be_bytes());
    for var in &fun.free_vars {
        encode_term_with_refs_inner(var, attab, out);
    }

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

fn encode_atom_with_refs(atom: &Atom, attab: &[Atom], out: &mut Vec<u8>) {
    if let Some(tix) = attab.iter().position(|x| x == atom) {
        out.push(82u8);
        out.push(tix as u8);
    } else {
        erly_etf::encode_term(&erly_etf::Term::Atom(atom.clone()), out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{Export, NewFun, Term};
    use erly_symbols::{Atom, Pid, Port, Ref};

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
            Term::NewFun(NewFun {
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
        let term = Term::NativeRecord(erly_etf::NativeRecord {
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
}
