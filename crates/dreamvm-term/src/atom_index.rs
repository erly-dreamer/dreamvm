//! In-VM atom identity: `AtomIndex`.
//!
//! `AtomIndex` wraps `erly_symbols::Atom` with DREAM's packed layout.
//! The packing is storage/dispatch efficiency; identity semantics delegate
//! to the wrapped `Atom` value (per ADR 0004).
//!
//! ## Packing layout (v0.1)
//!
//! Stored in a `u64`:
//!
//! ```text
//! bits [23:0]  -- 24-bit atom table index (assigned at intern time)
//! bits [39:24] -- 16-bit generation counter (ABA detection for atom GC)
//! bits [63:40] -- 24-bit reserved field; always zero in v0.1
//! ```
//!
//! The `dreamvm-atom-table` crate constructs `AtomIndex` values and is
//! the only caller of `AtomIndex::pack`. Equality is defined on the
//! wrapped `Atom`, not the packed bits, so two `AtomIndex` values for
//! the same atom (potentially across table generations) compare equal
//! if and only if their canonical `erly_symbols::Atom` values are equal.

use erly_symbols::Atom;

/// Bit field constants for the packed layout.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
const INDEX_MASK: u64 = (1 << INDEX_BITS) - 1;
const GENERATION_SHIFT: u32 = INDEX_BITS;
const GENERATION_MASK: u64 = (1 << GENERATION_BITS) - 1;
/// High 24 bits [63:40] -- reserved, always zero in v0.1.
const RESERVED_SHIFT: u32 = INDEX_BITS + GENERATION_BITS;
const RESERVED_MASK: u64 = (1u64 << 24) - 1;

/// Packed in-VM atom identity.
///
/// Wraps `erly_symbols::Atom` for in-VM packing; carries a 24-bit
/// table index and a 16-bit generation counter assigned by
/// `dreamvm-atom-table` at intern time.
///
/// Identity semantics delegate to the canonical `Atom` value: two
/// `AtomIndex` values are equal iff their wrapped atoms are equal,
/// regardless of the packed bits.
///
/// ## Packing layout
///
/// | bits   | field      | width |
/// |--------|------------|-------|
/// | 23:0   | index      | 24    |
/// | 39:24  | generation | 16    |
/// | 63:40  | reserved   | 24    |
///
/// The reserved field is always zero in v0.1. Future versions may use
/// it for the phantom-typed multi-tenant partitioning described in ADR
/// 0004.
#[derive(Debug, Clone)]
pub struct AtomIndex {
    /// Canonical identity; the authority for equality and ordering.
    atom: Atom,
    /// Packed storage for hot-path dispatch efficiency.
    packed: u64,
}

impl AtomIndex {
    /// Construct an `AtomIndex` from a canonical atom, a 24-bit table
    /// index, and a 16-bit generation counter.
    ///
    /// Called by `dreamvm-atom-table` at intern time. Panics in debug
    /// builds if `index` exceeds 24 bits, reflecting an invariant
    /// violation in the atom-table allocator. (`generation` is typed
    /// `u16` and cannot exceed 16 bits by construction.)
    ///
    /// The reserved field is set to zero.
    pub fn pack(atom: Atom, index: u32, generation: u16) -> Self {
        debug_assert!(
            index <= INDEX_MASK as u32,
            "atom table index {index} overflows 24 bits"
        );
        let packed = (u64::from(index) & INDEX_MASK)
            | ((u64::from(generation) & GENERATION_MASK) << GENERATION_SHIFT);
        Self { atom, packed }
    }

    /// The canonical atom. The authority for identity comparisons.
    pub fn atom(&self) -> &Atom {
        &self.atom
    }

    /// The 24-bit atom table index from the packed representation.
    ///
    /// This is the in-VM dispatch index, not the canonical identity.
    /// Do not use this for equality; use `AtomIndex`'s `PartialEq` impl.
    pub fn index(&self) -> u32 {
        (self.packed & INDEX_MASK) as u32
    }

    /// The 16-bit generation counter from the packed representation.
    ///
    /// Used by `dreamvm-atom-table` for ABA detection in the atom GC.
    /// Not part of the canonical identity.
    pub fn generation(&self) -> u16 {
        ((self.packed >> GENERATION_SHIFT) & GENERATION_MASK) as u16
    }

    /// The 24-bit reserved field from the packed representation.
    ///
    /// Always zero in v0.1. Reserved for future use.
    pub fn reserved(&self) -> u32 {
        ((self.packed >> RESERVED_SHIFT) & RESERVED_MASK) as u32
    }

    /// The raw packed `u64` representation.
    ///
    /// The packing layout is documented on this type. Do not use this
    /// for equality; use `AtomIndex`'s `PartialEq` impl.
    pub fn as_packed(&self) -> u64 {
        self.packed
    }
}

impl PartialEq for AtomIndex {
    /// Two `AtomIndex` values are equal iff their canonical atoms are equal.
    ///
    /// The packed bits (index, generation) are not compared; they are
    /// an in-VM efficiency concern, not the identity (ADR 0004).
    fn eq(&self, other: &Self) -> bool {
        self.atom == other.atom
    }
}

impl Eq for AtomIndex {}

impl PartialOrd for AtomIndex {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AtomIndex {
    /// Ordered lexicographically on the canonical atom string.
    ///
    /// Matches OTP's general atom comparison: `erts_cmp_atoms`
    /// (`erts/emulator/beam/erl_utils.h:193`) compares atoms via `ord0`
    /// (first 4 bytes packed) then byte-by-byte -- lexicographic on
    /// UTF-8 bytes. Since `erly_symbols::Atom` stores UTF-8, delegating
    /// to `Atom`'s `Ord` is correct for standalone `<`/`>` comparisons.
    ///
    /// ## Map atom-key comparison is separate
    ///
    /// OTP's flatmap atom-KEY comparison (`compare_flatmap_atom_keys`,
    /// `utils.c:1536`) uses atom-TABLE-INDEX order (not string order).
    /// That path is handled in `dreamvm-term::compare_maps_sorted` via
    /// `otp_map_key_cmp`, which reads `AtomIndex::index()` directly
    /// instead of delegating to this `Ord` impl.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.atom.cmp(&other.atom)
    }
}

impl std::hash::Hash for AtomIndex {
    /// Hashes the canonical atom; ignores the packed bits.
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.atom.hash(state);
    }
}

impl From<AtomIndex> for Atom {
    /// Extract the canonical atom from a packed `AtomIndex`.
    ///
    /// Lossless direction: the `Atom` is always recoverable from an
    /// `AtomIndex` (ADR 0004).
    fn from(a: AtomIndex) -> Self {
        a.atom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_atom(s: &str) -> Atom {
        s.parse().expect("valid atom string")
    }

    #[test]
    fn pack_and_unpack_roundtrip() {
        let a = make_atom("hello");
        let idx = AtomIndex::pack(a.clone(), 42, 7);
        assert_eq!(idx.index(), 42);
        assert_eq!(idx.generation(), 7);
        assert_eq!(idx.reserved(), 0);
        assert_eq!(idx.atom(), &a);
    }

    #[test]
    fn equality_is_on_canonical_atom_not_packed_bits() {
        let a = make_atom("foo");
        let idx1 = AtomIndex::pack(a.clone(), 1, 0);
        let idx2 = AtomIndex::pack(a.clone(), 99, 15);
        // Same atom, different packed bits: must be equal.
        assert_eq!(idx1, idx2);
    }

    #[test]
    fn different_atoms_are_not_equal() {
        let idx1 = AtomIndex::pack(make_atom("foo"), 1, 0);
        let idx2 = AtomIndex::pack(make_atom("bar"), 1, 0);
        assert_ne!(idx1, idx2);
    }

    #[test]
    fn packing_layout_index_low_24_bits() {
        let max_index = (1u32 << 24) - 1;
        let idx = AtomIndex::pack(make_atom("x"), max_index, 0);
        assert_eq!(idx.index(), max_index);
        assert_eq!(idx.generation(), 0);
        assert_eq!(idx.reserved(), 0);
        // Low 24 bits of packed should equal max_index.
        assert_eq!(idx.as_packed() & INDEX_MASK, u64::from(max_index));
    }

    #[test]
    fn packing_layout_generation_mid_16_bits() {
        let max_gen = u16::MAX;
        let idx = AtomIndex::pack(make_atom("x"), 0, max_gen);
        assert_eq!(idx.index(), 0);
        assert_eq!(idx.generation(), max_gen);
        assert_eq!(idx.reserved(), 0);
        // Generation sits in bits [39:24].
        let expected = (u64::from(max_gen)) << GENERATION_SHIFT;
        assert_eq!(idx.as_packed(), expected);
    }

    #[test]
    fn packing_layout_reserved_bits_are_zero() {
        let idx = AtomIndex::pack(make_atom("x"), 100, 50);
        assert_eq!(idx.reserved(), 0);
        // High 24 bits should be zero.
        assert_eq!(idx.as_packed() >> RESERVED_SHIFT, 0);
    }
}
