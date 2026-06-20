//! Byte-level differential battery: `dreamvm_etf::term_to_binary` vs OTP 29.0.1.
//!
//! The external term format is distribution-wire-critical: a single wrong tag
//! byte or length field is a silent BEAM-compat divergence that corrupts every
//! message a peer decodes. This battery pins DREAM's `term_to_binary` output
//! against golden bytes captured from the `mise.toml`-pinned OTP (29.0.1) so a
//! drift in tag selection, length encoding, or term layout fails loudly.
//!
//! How the goldens were produced
//! -----------------------------
//! Each `EXPECTED` constant is the exact `binary_to_list(term_to_binary(T))`
//! output of OTP 29.0.1, captured via `mise exec erlang -- escript` against the
//! pinned toolchain. The probe and its raw output are reproducible:
//!
//! ```erlang
//! term_to_binary(255)        %% => [131,97,255]
//! term_to_binary(256)        %% => [131,98,0,0,1,0]
//! term_to_binary(#{1=>2})    %% => [131,116,0,0,0,1,97,1,97,2]
//! ```
//!
//! OTP source for every tag: `erts/emulator/beam/external.h` (tag values) and
//! `erts/emulator/beam/external.c` `enc_term` (the encoder). Cited inline.
//!
//! Map key ordering (the prime suspect)
//! ------------------------------------
//! OTP's NON-deterministic map encoding emits keys in *internal hash order*
//! (atom-id order for atom keys, HAMT-hash order for large maps) -- NOT term
//! order and NOT insertion order. Under `term_to_binary(M, [deterministic])`
//! OTP emits keys in canonical *term order* instead (`external.c`
//! `enc_term` MAP_DEF: `if (dflags & DFLAG_DETERMINISTIC) ... sort by CMP`).
//!
//! DREAM always emits term-sorted map keys (the `dreamvm-term` map invariant),
//! which is byte-identical to OTP's `[deterministic]` output. DREAM cannot
//! byte-match OTP's non-deterministic order without replicating OTP's internal
//! atom-id and HAMT hash functions, which are runtime-dependent and not even
//! stable across OTP node restarts -- a structurally unavoidable, well-bounded
//! gap. The map cases here therefore use either single-entry maps (order is
//! degenerate) or integer-keyed maps whose hash order coincides with term order
//! in OTP 29, plus an explicit `[deterministic]` witness. See
//! `crates/dreamvm-etf/tests/term_to_binary_map_order.rs` for the deterministic
//! contract proper.

use dreamvm_etf::term_to_binary;
use dreamvm_term::Term;
use num_bigint::BigInt as NumBigInt;

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

/// Assert `term_to_binary(term)` equals the OTP-29.0.1 golden bytes exactly.
fn assert_golden(term: &Term, expected: &[u8], label: &str) {
    let got = term_to_binary(term).expect("term_to_binary must succeed");
    assert_eq!(
        got, expected,
        "{label}: DREAM term_to_binary bytes diverge from OTP 29.0.1\n  got:      {got:?}\n  expected: {expected:?}"
    );
}

// ---------------------------------------------------------------------------
// Integers: SMALL_INTEGER_EXT (97) / INTEGER_EXT (98) / SMALL_BIG_EXT (110)
//
// OTP external.c SMALL_DEF: `if ((Uint)val < 256) SMALL_INTEGER_EXT; else if
// (IS_SSMALL32(val)) INTEGER_EXT; else <bignum>`.
// ---------------------------------------------------------------------------

#[test]
fn integer_small_and_int32_and_bignum_boundaries() {
    // 0..=255 -> SMALL_INTEGER_EXT (one unsigned byte).
    assert_golden(&Term::from(0i64), &[131, 97, 0], "i_0");
    assert_golden(&Term::from(42i64), &[131, 97, 42], "i_42");
    assert_golden(&Term::from(255i64), &[131, 97, 255], "i_255");

    // 256 and the rest of sint32 -> INTEGER_EXT (i32 big-endian).
    assert_golden(&Term::from(256i64), &[131, 98, 0, 0, 1, 0], "i_256");
    assert_golden(&Term::from(-1i64), &[131, 98, 255, 255, 255, 255], "i_neg1");
    assert_golden(
        &Term::from(2147483647i64),
        &[131, 98, 127, 255, 255, 255],
        "i_i32max",
    );
    // i32 MIN is still INTEGER_EXT (it fits in sint32).
    assert_golden(
        &Term::from(-2147483648i64),
        &[131, 98, 128, 0, 0, 0],
        "i_i32min",
    );

    // i32 MAX + 1 and MIN - 1 cross into SMALL_BIG_EXT (tag 110): n-byte count,
    // sign byte (0 = positive, 1 = negative), little-endian base-256 magnitude.
    assert_golden(
        &Term::from(2147483648i64),
        &[131, 110, 4, 0, 0, 0, 0, 128],
        "i_i32max+1",
    );
    assert_golden(
        &Term::from(-2147483649i64),
        &[131, 110, 4, 1, 1, 0, 0, 128],
        "i_i32min-1",
    );
}

#[test]
fn bignum_across_the_64bit_boundary() {
    // 2^64 -> SMALL_BIG_EXT: 9 magnitude bytes (LE), positive sign.
    let two_p64: NumBigInt = NumBigInt::from(1u64) << 64;
    assert_golden(
        &Term::bigint_or_int(two_p64.clone()),
        &[131, 110, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        "big_2p64",
    );
    // -2^64 -> same magnitude, negative sign byte (1).
    assert_golden(
        &Term::bigint_or_int(-two_p64),
        &[131, 110, 9, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        "big_neg2p64",
    );
}

// ---------------------------------------------------------------------------
// Floats: NEW_FLOAT_EXT (70) -- IEEE-754 double, 8 bytes big-endian.
// OTP external.c FLOAT_DEF under DFLAG_NEW_FLOATS (the modern default).
// ---------------------------------------------------------------------------

#[test]
fn float_new_float_ext() {
    assert_golden(
        &Term::float(1.5),
        &[131, 70, 63, 248, 0, 0, 0, 0, 0, 0],
        "float_1.5",
    );
    assert_golden(
        &Term::float(-1.5),
        &[131, 70, 191, 248, 0, 0, 0, 0, 0, 0],
        "float_-1.5",
    );
}

// ---------------------------------------------------------------------------
// Atoms: SMALL_ATOM_UTF8_EXT (119) for UTF-8 names <= 255 bytes.
// OTP external.c enc_atom under DFLAG_UTF8_ATOMS (the modern default).
// ---------------------------------------------------------------------------

#[test]
fn atom_small_utf8() {
    // ASCII atom: tag 119, 1-byte length, raw bytes.
    assert_golden(
        &atom("hello"),
        &[131, 119, 5, 104, 101, 108, 108, 111],
        "atom_hello",
    );
    // Non-ASCII atom: 'h\x{e9}llo' -- the e-acute is 2 UTF-8 bytes (195, 169),
    // so the byte length is 6 even though the atom has 5 code points.
    assert_golden(
        &atom("h\u{e9}llo"),
        &[131, 119, 6, 104, 195, 169, 108, 108, 111],
        "atom_unicode",
    );
}

// ---------------------------------------------------------------------------
// Lists and strings: NIL_EXT (106), STRING_EXT (107), LIST_EXT (108).
//
// OTP uses STRING_EXT only for a proper list of byte-valued (0..=255) integers
// whose length fits in u16; anything else (a non-byte element, an improper
// tail, length > 65535) falls back to LIST_EXT.
// ---------------------------------------------------------------------------

#[test]
fn nil_string_list_and_improper() {
    // [] -> NIL_EXT.
    assert_golden(&Term::nil(), &[131, 106], "nil");

    // [1,2,3] -> STRING_EXT: tag 107, u16 length, raw bytes.
    let s = Term::cons(
        Term::from(1i64),
        Term::cons(Term::from(2i64), Term::cons(Term::from(3i64), Term::nil())),
    );
    assert_golden(&s, &[131, 107, 0, 3, 1, 2, 3], "string_123");

    // [1,256,3] -> LIST_EXT (256 is not a byte): tag 108, u32 count, elements,
    // then the NIL_EXT tail.
    let mixed = Term::cons(
        Term::from(1i64),
        Term::cons(
            Term::from(256i64),
            Term::cons(Term::from(3i64), Term::nil()),
        ),
    );
    assert_golden(
        &mixed,
        &[131, 108, 0, 0, 0, 3, 97, 1, 98, 0, 0, 1, 0, 97, 3, 106],
        "list_mixed",
    );

    // [1|2] (improper) -> LIST_EXT with the non-NIL tail term last.
    let improper = Term::cons(Term::from(1i64), Term::from(2i64));
    assert_golden(
        &improper,
        &[131, 108, 0, 0, 0, 1, 97, 1, 97, 2],
        "improper_12",
    );
}

// ---------------------------------------------------------------------------
// Tuples: SMALL_TUPLE_EXT (104) for arity < 256.
// OTP external.c TUPLE_DEF: `if (arity <= 0xff) SMALL_TUPLE_EXT else
// LARGE_TUPLE_EXT`.
// ---------------------------------------------------------------------------

#[test]
fn tuple_small() {
    // {} -> SMALL_TUPLE_EXT arity 0.
    assert_golden(&Term::tuple(vec![]), &[131, 104, 0], "tuple0");
    // {ok, 1} -> arity 2, atom 'ok' then SMALL_INTEGER_EXT 1.
    assert_golden(
        &Term::tuple(vec![atom("ok"), Term::from(1i64)]),
        &[131, 104, 2, 119, 2, 111, 107, 97, 1],
        "tuple_ok1",
    );
}

// ---------------------------------------------------------------------------
// Binaries and bitstrings: BINARY_EXT (109), BIT_BINARY_EXT (77).
// OTP external.c enc_term binary/sub-bits path.
// ---------------------------------------------------------------------------

#[test]
fn binary_and_bitstring() {
    // <<>> -> BINARY_EXT, u32 length 0.
    assert_golden(
        &Term::binary(vec![]),
        &[131, 109, 0, 0, 0, 0],
        "binary_empty",
    );
    // <<"abc">> -> BINARY_EXT, length 3, the bytes.
    assert_golden(
        &Term::binary(b"abc".to_vec()),
        &[131, 109, 0, 0, 0, 3, 97, 98, 99],
        "binary_abc",
    );
    // <<5:3>> -> BIT_BINARY_EXT: u32 len 1, bits_in_last_byte 3, MSB-first byte
    // 160 (0b1010_0000 = bits 101 left-aligned).
    let bits = Term::bitstring(std::sync::Arc::from([0b1010_0000u8].as_slice()), 0, 3);
    assert_golden(&bits, &[131, 77, 0, 0, 0, 1, 3, 160], "bitstring_5_3");
}

// ---------------------------------------------------------------------------
// Maps: MAP_EXT (116). DREAM emits term-sorted key order, byte-identical to
// OTP's [deterministic] output. See the map-order test for the full contract.
// ---------------------------------------------------------------------------

#[test]
fn map_single_and_integer_keyed() {
    // #{1 => 2} -> MAP_EXT arity 1, key 1, value 2 (order is degenerate).
    let m1 = Term::map_from_pairs(vec![(Term::from(1i64), Term::from(2i64))]);
    assert_golden(&m1, &[131, 116, 0, 0, 0, 1, 97, 1, 97, 2], "map_1_2");

    // #{1=>a, 2=>b, 3=>c}: integer keys, OTP-29 hash order coincides with term
    // order (1,2,3); DREAM term-sorts to the same sequence.
    let m3 = Term::map_from_pairs(vec![
        (Term::from(1i64), atom("a")),
        (Term::from(2i64), atom("b")),
        (Term::from(3i64), atom("c")),
    ]);
    assert_golden(
        &m3,
        &[
            131, 116, 0, 0, 0, 3, 97, 1, 119, 1, 97, 97, 2, 119, 1, 98, 97, 3, 119, 1, 99,
        ],
        "flatmap_int",
    );
}

// ---------------------------------------------------------------------------
// Nested structure: a tuple of a list and a map, exercising the recursive
// encoder end-to-end.
// ---------------------------------------------------------------------------

#[test]
fn nested_tuple_list_map() {
    // {a, [1,2], #{1=>2}}.
    let term = Term::tuple(vec![
        atom("a"),
        Term::cons(Term::from(1i64), Term::cons(Term::from(2i64), Term::nil())),
        Term::map_from_pairs(vec![(Term::from(1i64), Term::from(2i64))]),
    ]);
    assert_golden(
        &term,
        &[
            131, 104, 3, 119, 1, 97, 107, 0, 2, 1, 2, 116, 0, 0, 0, 1, 97, 1, 97, 2,
        ],
        "nested",
    );
}
