//! Packed in-VM atom identities.
//!
//! `AtomIndex` wraps `erly_symbols::Atom` with DREAM's packed layout.
//! The packing is storage/dispatch efficiency; identity semantics delegate
//! to the wrapped atom value.
//!
//! ## Packing layout
//!
//! Stored in a `u64`:
//!
//! ```text
//! bits [23:0]  -- 24-bit process-wide atom registry index
//! bits [39:24] -- 16-bit reserved generation field (currently zero)
//! bits [63:40] -- 24-bit reserved field; currently zero
//! ```
//!
//! The process-wide immediate-atom registry assigns the packed index. VM atom
//! tables use the same value while maintaining separate admission sets and
//! limits. Equality is defined on the wrapped atom, not the packed fields.

use std::borrow::Borrow;

use erly_symbols::Atom;

/// Bit field constants for the packed layout.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
const INDEX_MASK: u64 = (1 << INDEX_BITS) - 1;
const GENERATION_SHIFT: u32 = INDEX_BITS;
const GENERATION_MASK: u64 = (1 << GENERATION_BITS) - 1;
/// High 24 bits [63:40] -- reserved and currently zero.
const RESERVED_SHIFT: u32 = INDEX_BITS + GENERATION_BITS;
const RESERVED_MASK: u64 = (1u64 << 24) - 1;

/// Packed in-VM atom identity.
///
/// Wraps `erly_symbols::Atom` for in-VM packing; carries a 24-bit process
/// registry index and a reserved 16-bit generation field.
///
/// Identity semantics delegate to the canonical `Atom` value: two
/// `AtomIndex` values are equal iff their wrapped atoms are equal,
/// regardless of the packed bits.
///
/// `Borrow<Atom>` exposes that same canonical identity for read-only lookups
/// in maps keyed by `AtomIndex`, without constructing a packed wrapper.
///
/// ## Packing layout
///
/// | bits   | field      | width |
/// |--------|------------|-------|
/// | 23:0   | index      | 24    |
/// | 39:24  | generation | 16    |
/// | 63:40  | reserved   | 24    |
///
/// The reserved field is currently zero.
#[derive(Debug, Clone)]
pub struct AtomIndex {
    /// Canonical identity; the authority for equality and ordering.
    atom: Atom,
    /// Packed storage for hot-path dispatch efficiency.
    packed: u64,
}

impl AtomIndex {
    /// Construct an `AtomIndex` from a canonical atom and packed fields.
    ///
    /// Atom registries call this at intern time.
    ///
    /// # Panics
    ///
    /// Panics if `index` does not fit in the 24-bit packed field. Silently
    /// truncating an index would make dispatch use a different atom-table
    /// slot from the one the caller supplied.
    ///
    /// The reserved field is set to zero.
    pub fn pack(atom: Atom, index: u32, generation: u16) -> Self {
        assert!(
            index <= INDEX_MASK as u32,
            "atom table index {index} overflows 24 bits"
        );
        let packed =
            u64::from(index) | ((u64::from(generation) & GENERATION_MASK) << GENERATION_SHIFT);
        Self { atom, packed }
    }

    /// The canonical atom. The authority for identity comparisons.
    pub fn atom(&self) -> &Atom {
        &self.atom
    }

    /// The 24-bit process-wide atom registry index.
    ///
    /// This is the in-VM dispatch index, not the canonical identity.
    /// Do not use this for equality; use `AtomIndex`'s `PartialEq` impl.
    pub fn index(&self) -> u32 {
        (self.packed & INDEX_MASK) as u32
    }

    /// The reserved 16-bit generation field.
    ///
    /// DREAM's append-only atom registries set this to zero. It remains part
    /// of the packed shape but is not part of canonical identity.
    pub fn generation(&self) -> u16 {
        ((self.packed >> GENERATION_SHIFT) & GENERATION_MASK) as u16
    }

    /// The 24-bit reserved field from the packed representation.
    ///
    /// Currently zero.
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
    /// an in-VM efficiency concern, not the identity.
    fn eq(&self, other: &Self) -> bool {
        self.atom == other.atom
    }
}

impl Eq for AtomIndex {}

impl Borrow<Atom> for AtomIndex {
    #[inline]
    fn borrow(&self) -> &Atom {
        &self.atom
    }
}

impl PartialOrd for AtomIndex {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AtomIndex {
    /// Ordered lexicographically on the canonical atom string.
    ///
    /// This is the correct OTP-compatible ordering for general BEAM term
    /// comparison. OTP's `erts_cmp_atoms` (`erts/emulator/beam/erl_utils.h:193`)
    /// compares atoms via `ord0` (first 4 bytes of the atom name packed as a
    /// big-endian integer: `(c[0]<<23)+(c[1]<<15)+(c[2]<<7)+(c[3]>>1)`) then
    /// byte-by-byte for the remainder -- this is lexicographic on UTF-8 bytes.
    /// Since `erly_symbols::Atom` stores UTF-8 and derives `Ord` via `Arc<str>`,
    /// delegating to `Atom::cmp` produces identical ordering.
    ///
    /// OTP's general `compare_terms` (`utils.c:1737`) uses `erts_cmp_atoms` for
    /// atom-vs-atom, so this impl is correct for `<`, `>`, and `compare/2`.
    ///
    /// ## Map atom keys use this impl too
    ///
    /// OTP's flat map physically stores its atom keys sorted by atom-table
    /// index rather than by name -- see `utils.c:1999`: "All keys are sorted in
    /// term order except atoms which are sorted by atom index." That is a
    /// layout detail, not a second atom ordering: `compare_flatmap_atom_keys`
    /// (`utils.c:1536`) walks the two index-sorted runs in parallel only to
    /// find the atoms unique to one map, then decides the verdict with
    /// `erts_cmp_atoms` on the *smallest such atom by name*. The value phase
    /// (`FLATMAP_ATOM_VALUES`) likewise keeps the verdict belonging to the
    /// name-smallest key. An atom-table index is also a per-VM intern artifact
    /// that no other implementation could reproduce.
    ///
    /// DREAM therefore stores and compares map atom keys through this `Ord`
    /// impl, which is what makes map comparison BEAM-compatible.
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
    /// `AtomIndex`.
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

    #[test]
    #[should_panic(expected = "atom table index 16777216 overflows 24 bits")]
    fn pack_rejects_an_index_that_would_be_truncated() {
        let _ = AtomIndex::pack(make_atom("x"), 1 << 24, 0);
    }

    // ------------------------------------------------------------------
    // Ordering tests: AtomIndex::Ord uses string (lexicographic) order,
    // matching OTP's erts_cmp_atoms (erl_utils.h:193).
    //
    // OTP's general compare_terms (utils.c:1737) calls erts_cmp_atoms for
    // atom-vs-atom, which compares via ord0 (first 4 bytes packed) then
    // byte-by-byte -- i.e., lexicographic on UTF-8 bytes.
    //
    // The flatmap atom-key path (compare_flatmap_atom_keys, utils.c:1536)
    // uses atom-table-index order, but that is handled separately in
    // dreamvm-term::otp_map_key_cmp and does NOT go through this Ord impl.
    // ------------------------------------------------------------------

    #[test]
    fn ord_is_lexicographic_apple_before_zebra() {
        // "apple" < "zebra" in string order.
        // These atoms happen to have the SAME packed index (42) to confirm
        // that index does NOT drive the ordering here.
        let apple = AtomIndex::pack(make_atom("apple"), 42, 0);
        let zebra = AtomIndex::pack(make_atom("zebra"), 42, 0);
        assert!(
            apple < zebra,
            "apple < zebra: string order (matching OTP erts_cmp_atoms)"
        );
    }

    #[test]
    fn ord_is_not_driven_by_atom_table_index() {
        // If ordering were by index, zebra(idx=1) < apple(idx=2).
        // Correct OTP string order: apple < zebra regardless of index.
        let zebra = AtomIndex::pack(make_atom("zebra"), 1, 0);
        let apple = AtomIndex::pack(make_atom("apple"), 2, 0);
        assert!(
            apple < zebra,
            "apple(idx=2) < zebra(idx=1): ordering is by string, not index"
        );
        assert!(
            zebra > apple,
            "zebra(idx=1) > apple(idx=2): consistent with string order"
        );
    }

    #[test]
    fn ord_equal_atoms_compare_equal_regardless_of_index() {
        // Two AtomIndex values for the same atom but different indices
        // must compare Equal (identity is by canonical string, ADR 0004).
        let a1 = AtomIndex::pack(make_atom("foo"), 1, 0);
        let a2 = AtomIndex::pack(make_atom("foo"), 99, 15);
        assert_eq!(
            a1.cmp(&a2),
            std::cmp::Ordering::Equal,
            "same atom string compares Equal regardless of index or generation"
        );
    }

    #[test]
    fn ord_empty_atom_sorts_before_nonempty() {
        // Empty atom "" < any non-empty atom: consistent with byte comparison.
        // OTP allows empty atoms (they appear in the atom table at a low index).
        let empty = AtomIndex::pack(make_atom(""), 0, 0);
        let nonempty = AtomIndex::pack(make_atom("a"), 0, 0);
        assert!(
            empty < nonempty,
            "empty atom sorts before non-empty: string order"
        );
    }
}
