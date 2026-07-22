//! MAP_EXT key-ordering contract and `minor_version` legacy-tag differential.
//!
//! Map key ordering is the highest-risk corner of the external term format: a
//! wrong order is not a decode failure (any decoder accepts any key order), so
//! it is a *silent* byte divergence that only surfaces when two nodes hash the
//! same logical map to different bytes.
//!
//! What OTP 29.0.1 actually does (captured via `mise exec erlang -- escript`):
//!
//!   - `term_to_binary(#{a=>1, c=>3, b=>2})` emits keys in *internal hash
//!     order* (atom-id order), NOT term order and NOT insertion order. For
//!     these three atoms OTP 29 emits `c, a, b` regardless of how the map was
//!     built. Large (>32-entry) maps use HAMT-hash order. Both are
//!     runtime-dependent (atom ids are assigned in first-seen order and are not
//!     stable across node restarts).
//!
//!   - `term_to_binary(M, [deterministic])` emits keys in canonical *term
//!     order* instead. OTP source: `erts/emulator/beam/external.c` `enc_term`
//!     MAP_DEF -- under `DFLAG_DETERMINISTIC` it sorts the key/value array with
//!     `erts_cmp_compound_term` before emitting.
//!
//! DREAM's contract: `term_to_binary` ALWAYS emits term-sorted map keys (the
//! `dreamvm-term` map invariant in `Term::map_from_pairs`). That output is
//! byte-identical to OTP's `[deterministic]` form for every map, and DREAM's
//! `deterministic` option is therefore a validated no-op (the output is already
//! canonical). DREAM does NOT replicate OTP's non-deterministic hash order: it
//! is unspecified, runtime-dependent, and not reproducible across OTP restarts,
//! so byte-matching it is structurally impossible and undesirable. This test
//! pins DREAM's term-sorted output against OTP's `[deterministic]` goldens.

use dreamvm_etf::{MinorVersion, term_to_binary, term_to_binary_opts};
use dreamvm_term::Term;

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

/// DREAM's always-sorted map output matches OTP's `[deterministic]` bytes for an
/// atom-keyed map.
///
/// OTP 29.0.1:
///   `term_to_binary(#{c=>3, a=>1, b=>2}, [deterministic])`
///     => [131,116,0,0,0,3, 119,1,97,97,1, 119,1,98,97,2, 119,1,99,97,3]
///   (keys a, b, c -- term order).
///
/// The same map WITHOUT [deterministic] emits c, a, b in OTP -- DREAM does not
/// reproduce that and is not expected to (see the module doc).
#[test]
fn atom_keyed_map_matches_otp_deterministic() {
    // Build in scrambled insertion order; DREAM term-sorts regardless.
    let m = Term::map_from_pairs(vec![
        (atom("c"), Term::from(3i64)),
        (atom("a"), Term::from(1i64)),
        (atom("b"), Term::from(2i64)),
    ]);
    let expected = &[
        131, 116, 0, 0, 0, 3, // MAP_EXT, arity 3
        119, 1, 97, 97, 1, // a => 1
        119, 1, 98, 97, 2, // b => 2
        119, 1, 99, 97, 3, // c => 3
    ];
    assert_eq!(
        term_to_binary(&m).unwrap(),
        expected,
        "atom-keyed map must emit term-sorted keys (a,b,c) = OTP [deterministic]"
    );
}

/// Insertion order never changes DREAM's bytes: the map is canonicalised to
/// term-sorted key order on construction, so all permutations encode identically.
#[test]
fn map_encoding_is_insertion_order_independent() {
    let pairs = [
        (atom("zzz"), Term::from(1i64)),
        (atom("yyy"), Term::from(2i64)),
        (atom("xxx"), Term::from(3i64)),
    ];
    let forward = Term::map_from_pairs(pairs.to_vec());
    let reversed = Term::map_from_pairs(pairs.iter().rev().cloned().collect());
    assert_eq!(
        term_to_binary(&forward).unwrap(),
        term_to_binary(&reversed).unwrap(),
        "map ETF bytes must be independent of insertion order (term-sorted invariant)"
    );
}

/// Exact signed-zero ordering is visible in deterministic MAP_EXT bytes:
/// `-0.0` precedes `+0.0` while the two keys remain distinct.
///
/// Captured from pinned OTP 29.0.1:
/// `term_to_binary(#{-0.0=>neg,0.0=>pos}, [deterministic])`.
#[test]
fn signed_zero_map_matches_otp_deterministic() {
    let map = Term::map_from_pairs(vec![
        (Term::float(0.0), atom("pos")),
        (Term::float(-0.0), atom("neg")),
    ]);
    let expected = &[
        131, 116, 0, 0, 0, 2, // MAP_EXT, arity 2
        70, 128, 0, 0, 0, 0, 0, 0, 0, // -0.0
        119, 3, 110, 101, 103, // neg
        70, 0, 0, 0, 0, 0, 0, 0, 0, // +0.0
        119, 3, 112, 111, 115, // pos
    ];
    assert_eq!(term_to_binary(&map).unwrap(), expected);
}

/// A large (>32-entry) map -- a HAMT in both OTP and DREAM -- still encodes in
/// term-sorted order in DREAM, matching OTP's `[deterministic]` output.
///
/// OTP 29.0.1: a 50-entry integer-keyed map under `[deterministic]` emits keys
/// 1..50 in order; the same map without `[deterministic]` emits HAMT-hash order
/// (e.g. 39,45,50,22,...). DREAM emits 1..50 either way.
#[test]
fn large_map_term_sorted() {
    let pairs: Vec<(Term, Term)> = (1..=50i64)
        .map(|n| (Term::from(n), Term::from(n)))
        .collect();
    // Build in reverse to prove order-independence.
    let m = Term::map_from_pairs(pairs.iter().rev().cloned().collect());
    let bytes = term_to_binary(&m).unwrap();

    // Header: VERSION_MAGIC, MAP_EXT, arity 50.
    assert_eq!(&bytes[..6], &[131, 116, 0, 0, 0, 50]);

    // Walk the pairs and assert the keys are 1..50 ascending. Each pair here is
    // (key, value) where both are SMALL_INTEGER_EXT (97) for 1..=50.
    let mut pos = 6usize;
    for expected_key in 1..=50u8 {
        assert_eq!(bytes[pos], 97, "key tag must be SMALL_INTEGER_EXT");
        assert_eq!(
            bytes[pos + 1],
            expected_key,
            "keys must be term-sorted 1..50"
        );
        // value: SMALL_INTEGER_EXT + 1 byte.
        assert_eq!(bytes[pos + 2], 97, "value tag must be SMALL_INTEGER_EXT");
        pos += 4;
    }
    assert_eq!(pos, bytes.len(), "no trailing bytes after the 50 pairs");
}

/// The exact atom term-ordering rule: erts orders atoms by their UTF-8 name
/// bytes lexicographically with a shorter-prefix-first tie-break
/// (`erts_cmp_atoms`, `erl_utils.h:193` -- `ord0` packs the first 3 bytes + 7
/// bits of the 4th, then `memcmp` from index 3, then `len_a - len_b`). That is
/// byte-for-byte the same ordering Rust's `str: Ord` produces, so DREAM's
/// `AtomIndex::cmp` (delegating to `Atom`'s `Arc<str>` order) reproduces it.
///
/// This case is the discriminating one: `a`, `ab`, `abc`, `b`. A naive
/// "compare-then-length" or "length-then-compare" rule would mis-order these;
/// only true lexicographic-with-prefix-first yields `a < ab < abc < b`.
///
/// OTP 29.0.1:
///   `term_to_binary(#{ab=>1,a=>2,abc=>3,b=>4}, [deterministic])`
///     => [131,116,0,0,0,4,
///         119,1,97,       97,2,      % a   => 2
///         119,2,97,98,    97,1,      % ab  => 1
///         119,3,97,98,99, 97,3,      % abc => 3
///         119,1,98,       97,4]      % b   => 4
#[test]
fn atom_ordering_prefix_and_length_matches_otp_deterministic() {
    let m = Term::map_from_pairs(vec![
        (atom("ab"), Term::from(1i64)),
        (atom("a"), Term::from(2i64)),
        (atom("abc"), Term::from(3i64)),
        (atom("b"), Term::from(4i64)),
    ]);
    let expected = &[
        131, 116, 0, 0, 0, 4, // MAP_EXT, arity 4
        119, 1, 97, 97, 2, // a   => 2
        119, 2, 97, 98, 97, 1, // ab  => 1
        119, 3, 97, 98, 99, 97, 3, // abc => 3
        119, 1, 98, 97, 4, // b   => 4
    ];
    assert_eq!(
        term_to_binary(&m).unwrap(),
        expected,
        "atom keys must sort lexicographically with prefix-first (a, ab, abc, b) = OTP \
         [deterministic]; erts_cmp_atoms == str::Ord"
    );
}

/// A large (>32-entry) *atom*-keyed map -- a HAMT in both OTP and DREAM. The
/// v0.6 480-probe sweep covered neither atom-keyed nor >32-entry maps; this
/// closes the atom+HAMT corner. DREAM encodes the HAMT in term-sorted key order
/// (`ReprView::HamtMap` sort in `dreamvm-etf/src/conv.rs`), which for atom keys
/// is lexicographic name order -- byte-identical to OTP's `[deterministic]`.
///
/// OTP 29.0.1 golden (`maps:from_list([{list_to_atom("k"++integer_to_list(N)),N}
/// || N <- lists:seq(1,40)])` under `[deterministic]`): keys sort as strings, so
/// k1 < k10 < k11 < ... < k19 < k2 < k20 < ... < k9. The same map WITHOUT
/// `[deterministic]` emits HAMT-hash order in OTP, which DREAM does not (and
/// cannot portably) reproduce.
#[test]
fn atom_keyed_large_map_matches_otp_deterministic() {
    let m = Term::map_from_pairs(
        (1..=40i64)
            .map(|n| (atom(&format!("k{n}")), Term::from(n)))
            .collect(),
    );
    // Captured from OTP 29.0.1:
    //   escript -e 'term_to_binary(<the 40-entry atom map>, [deterministic])'
    let expected: &[u8] = &[
        131, 116, 0, 0, 0, 40, 119, 2, 107, 49, 97, 1, 119, 3, 107, 49, 48, 97, 10, 119, 3, 107,
        49, 49, 97, 11, 119, 3, 107, 49, 50, 97, 12, 119, 3, 107, 49, 51, 97, 13, 119, 3, 107, 49,
        52, 97, 14, 119, 3, 107, 49, 53, 97, 15, 119, 3, 107, 49, 54, 97, 16, 119, 3, 107, 49, 55,
        97, 17, 119, 3, 107, 49, 56, 97, 18, 119, 3, 107, 49, 57, 97, 19, 119, 2, 107, 50, 97, 2,
        119, 3, 107, 50, 48, 97, 20, 119, 3, 107, 50, 49, 97, 21, 119, 3, 107, 50, 50, 97, 22, 119,
        3, 107, 50, 51, 97, 23, 119, 3, 107, 50, 52, 97, 24, 119, 3, 107, 50, 53, 97, 25, 119, 3,
        107, 50, 54, 97, 26, 119, 3, 107, 50, 55, 97, 27, 119, 3, 107, 50, 56, 97, 28, 119, 3, 107,
        50, 57, 97, 29, 119, 2, 107, 51, 97, 3, 119, 3, 107, 51, 48, 97, 30, 119, 3, 107, 51, 49,
        97, 31, 119, 3, 107, 51, 50, 97, 32, 119, 3, 107, 51, 51, 97, 33, 119, 3, 107, 51, 52, 97,
        34, 119, 3, 107, 51, 53, 97, 35, 119, 3, 107, 51, 54, 97, 36, 119, 3, 107, 51, 55, 97, 37,
        119, 3, 107, 51, 56, 97, 38, 119, 3, 107, 51, 57, 97, 39, 119, 2, 107, 52, 97, 4, 119, 3,
        107, 52, 48, 97, 40, 119, 2, 107, 53, 97, 5, 119, 2, 107, 54, 97, 6, 119, 2, 107, 55, 97,
        7, 119, 2, 107, 56, 97, 8, 119, 2, 107, 57, 97, 9,
    ];
    assert_eq!(
        term_to_binary(&m).unwrap(),
        expected,
        "large atom-keyed HAMT must emit lexicographic-string key order = OTP [deterministic]"
    );
}

// ---------------------------------------------------------------------------
// minor_version legacy-tag selection (term_to_binary_opts).
//
// OTP maps `{minor_version, V}` to the encode dflags: V0 clears both
// DFLAG_NEW_FLOATS and DFLAG_UTF8_ATOMS (legacy FLOAT_EXT + latin-1 ATOM_EXT);
// V1 clears only DFLAG_UTF8_ATOMS (NEW_FLOAT_EXT but latin-1 ATOM_EXT); V2 (the
// modern default) keeps both. OTP source: external.c term_to_binary_2.
// ---------------------------------------------------------------------------

#[test]
fn minor_version_0_emits_legacy_float_and_latin1_atom() {
    // V0 float 1.5 -> FLOAT_EXT (tag 99): 31-byte ASCII "1.5000000000000000e+00"
    // zero-padded. OTP 29.0.1 golden.
    let float_v0 = term_to_binary_opts(&Term::float(1.5), MinorVersion::V0).unwrap();
    assert_eq!(
        float_v0,
        &[
            131, 99, 49, 46, 53, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48,
            48, 48, 48, 101, 43, 48, 48, 0, 0, 0, 0, 0,
        ],
        "minor_version 0 float must emit legacy FLOAT_EXT (tag 99)"
    );

    // V0 atom 'hello' -> ATOM_EXT (tag 100): u16 length + latin-1 bytes.
    let atom_v0 = term_to_binary_opts(&atom("hello"), MinorVersion::V0).unwrap();
    assert_eq!(
        atom_v0,
        &[131, 100, 0, 5, 104, 101, 108, 108, 111],
        "minor_version 0 atom must emit latin-1 ATOM_EXT (tag 100)"
    );

    // V0 non-ASCII atom 'h\x{e9}llo' -> ATOM_EXT with the e-acute as a SINGLE
    // latin-1 byte (233), not the 2-byte UTF-8 form. OTP 29.0.1 golden.
    let atom_unicode_v0 = term_to_binary_opts(&atom("h\u{e9}llo"), MinorVersion::V0).unwrap();
    assert_eq!(
        atom_unicode_v0,
        &[131, 100, 0, 5, 104, 233, 108, 108, 111],
        "minor_version 0 atom must latin-1-encode the e-acute as one byte (233)"
    );
}

#[test]
fn minor_version_1_keeps_new_float_but_latin1_atom() {
    // V1 float -> NEW_FLOAT_EXT (tag 70), same as the modern default.
    let float_v1 = term_to_binary_opts(&Term::float(1.5), MinorVersion::V1).unwrap();
    assert_eq!(
        float_v1,
        &[131, 70, 63, 248, 0, 0, 0, 0, 0, 0],
        "minor_version 1 float must stay NEW_FLOAT_EXT (tag 70)"
    );
    // V1 atom -> latin-1 ATOM_EXT (tag 100), same as V0.
    let atom_v1 = term_to_binary_opts(&atom("hello"), MinorVersion::V1).unwrap();
    assert_eq!(
        atom_v1,
        &[131, 100, 0, 5, 104, 101, 108, 108, 111],
        "minor_version 1 atom must emit latin-1 ATOM_EXT (tag 100)"
    );
}

#[test]
fn minor_version_2_is_the_modern_default() {
    // V2 must match the no-options default exactly.
    for term in [Term::float(1.5), atom("hello"), atom("h\u{e9}llo")] {
        assert_eq!(
            term_to_binary_opts(&term, MinorVersion::V2).unwrap(),
            term_to_binary(&term).unwrap(),
            "minor_version 2 must equal the default encoding"
        );
    }
}
