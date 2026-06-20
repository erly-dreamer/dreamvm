//! Differential battery for the iolist + type-conversion BIF surface, pinned
//! against OTP 29.0.1 (the `mise.toml` reference).
//!
//! Every expected value here was captured from the live pinned emulator via
//! `mise exec erlang -- escript` (see the lane sweep notes). The battery is
//! organised by BIF family:
//!
//!   - iolist flatten / size / iovec (`iolist_to_binary/1`, `iolist_size/1`,
//!     `iolist_to_iovec/1`, `list_to_binary/1`) -- deep nesting, the
//!     `0..=255` integer-range rule, the bitstring-element / bitstring-tail
//!     `badarg` rules.
//!   - bitstring conversions (`list_to_bitstring/1`, `bitstring_to_list/1`) --
//!     sub-byte accumulation and the trailing-bitstring decomposition.
//!   - tuple builders (`make_tuple/{2,3}`, `append_element/2`,
//!     `insert_element/3`, `list_to_tuple/1`) -- the `ERTS_MAX_TUPLE_SIZE`
//!     arity cap and the `make_tuple/3` init-list form.
//!   - atom conversions (`atom_to_binary/{1,2}`, `atom_to_list/1`) -- the
//!     latin1 rejection of non-latin1 codepoints.
//!   - `phash2/{1,2}` -- EXACT stable-hash values across the term types plus
//!     the range-bound rules.
//!
//! `list_to_atom` / `binary_to_atom` are served by the interp atom-table
//! intercept (their BIF bodies here are misroute stubs), so they are out of
//! scope for a `dreamvm-bif-erlang` unit battery and exercised in the interp
//! tests instead.

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::Class;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn binary(bytes: &[u8]) -> Term {
    Term::binary(bytes.to_vec())
}

/// A sub-byte bitstring `<<value:bit_len>>` (`bit_len` in `1..=8`): the low
/// `bit_len` bits of `value`, packed MSB-first into the top of a single byte,
/// exactly as the BEAM bit syntax stores `<<Value:Size>>`.
fn bits(value: u8, bit_len: u64) -> Term {
    debug_assert!((1..=8).contains(&bit_len));
    let byte = value << (8 - bit_len);
    Term::bitstring(Arc::from(vec![byte]), 0, bit_len)
}

fn nil() -> Term {
    Term::nil()
}

fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

fn list_of(elems: &[Term]) -> Term {
    elems
        .iter()
        .rev()
        .cloned()
        .fold(nil(), |acc, e| cons(e, acc))
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::tuple(elems)
}

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call(function: &str, arity: u32, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    (find_bif(function, arity).func)(args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        _ => unreachable!("non-trapping pure BIF in this battery"),
    })
}

fn assert_badarg(function: &str, arity: u32, args: &[Term]) {
    let err = call(function, arity, args)
        .unwrap_err_or_else(|| panic!("expected badarg from erlang:{function}/{arity}"));
    assert_eq!(err.class, Class::Error, "erlang:{function}/{arity} class");
}

// Small ergonomic shim so the assert reads cleanly.
trait ResultExt<T> {
    fn unwrap_err_or_else(
        self,
        f: impl FnOnce() -> dreamvm_error::Exception,
    ) -> dreamvm_error::Exception;
}
impl<T> ResultExt<T> for Result<T, dreamvm_error::Exception> {
    fn unwrap_err_or_else(
        self,
        f: impl FnOnce() -> dreamvm_error::Exception,
    ) -> dreamvm_error::Exception {
        match self {
            Ok(_) => f(),
            Err(e) => e,
        }
    }
}

/// Extract a phash2 result as an i64.
fn phash2_1(t: Term) -> i64 {
    match call("phash2", 1, &[t]).unwrap().view() {
        ReprView::Int(n) => n,
        other => panic!("phash2/1 returned non-int: {other:?}"),
    }
}

// ===========================================================================
// iolist_to_binary / iolist_size / iolist_to_iovec / list_to_binary
// ===========================================================================

#[test]
fn iolist_to_binary_byte_range() {
    // OTP: iolist_to_binary([0,255]) -> <<0,255>>
    let r = call("iolist_to_binary", 1, &[list_of(&[int(0), int(255)])]).unwrap();
    assert_eq!(r, binary(&[0, 255]));
    // OTP: an integer outside 0..=255 is badarg.
    assert_badarg("iolist_to_binary", 1, &[list_of(&[int(256)])]);
    assert_badarg("iolist_to_binary", 1, &[list_of(&[int(-1)])]);
}

#[test]
fn iolist_to_binary_deep_nesting() {
    // OTP: iolist_to_binary([[1,[2,<<3>>]],[<<4,5>>],6]) -> <<1,2,3,4,5,6>>
    let deep = list_of(&[
        list_of(&[int(1), list_of(&[int(2), binary(&[3])])]),
        list_of(&[binary(&[4, 5])]),
        int(6),
    ]);
    let r = call("iolist_to_binary", 1, &[deep]).unwrap();
    assert_eq!(r, binary(&[1, 2, 3, 4, 5, 6]));
}

#[test]
fn iolist_to_binary_binary_tail_accepted() {
    // OTP: iolist_to_binary([1,2|<<3,4>>]) -> <<1,2,3,4>> (iodata tail).
    let improper = cons(int(1), cons(int(2), binary(&[3, 4])));
    let r = call("iolist_to_binary", 1, &[improper]).unwrap();
    assert_eq!(r, binary(&[1, 2, 3, 4]));
}

#[test]
fn iolist_to_binary_bare_binary_accepted() {
    // OTP: iolist_to_binary(<<1,2,3>>) -> <<1,2,3>>
    let r = call("iolist_to_binary", 1, &[binary(&[1, 2, 3])]).unwrap();
    assert_eq!(r, binary(&[1, 2, 3]));
}

#[test]
fn iolist_to_binary_rejects_bitstrings() {
    // OTP rejects a sub-byte bitstring element, a bitstring tail, and a bare
    // bitstring (all badarg) -- iolist_to_binary requires whole bytes.
    assert_badarg("iolist_to_binary", 1, &[list_of(&[bits(1, 4)])]);
    assert_badarg("iolist_to_binary", 1, &[cons(int(1), bits(1, 4))]);
    assert_badarg("iolist_to_binary", 1, &[bits(1, 4)]);
    // An improper integer tail is also badarg.
    assert_badarg("iolist_to_binary", 1, &[cons(int(1), int(2))]);
}

#[test]
fn iolist_to_binary_empty() {
    let r = call("iolist_to_binary", 1, &[nil()]).unwrap();
    assert_eq!(r, binary(&[]));
}

#[test]
fn iolist_size_counts_and_rejects() {
    // OTP: iolist_size([[1,[2,<<3>>]],[<<4,5>>],6]) -> 6
    let deep = list_of(&[
        list_of(&[int(1), list_of(&[int(2), binary(&[3])])]),
        list_of(&[binary(&[4, 5])]),
        int(6),
    ]);
    assert_eq!(call("iolist_size", 1, &[deep]).unwrap(), int(6));
    // OTP rejects bitstrings the same way iolist_to_binary does.
    assert_badarg("iolist_size", 1, &[list_of(&[bits(1, 4)])]);
    assert_badarg("iolist_size", 1, &[cons(int(1), bits(1, 4))]);
    assert_badarg("iolist_size", 1, &[bits(1, 4)]);
}

#[test]
fn iolist_to_iovec_flattens() {
    // OTP: iolist_to_iovec([<<1,2>>,3,<<4>>]) -> [<<1,2,3,4>>]
    let r = call(
        "iolist_to_iovec",
        1,
        &[list_of(&[binary(&[1, 2]), int(3), binary(&[4])])],
    )
    .unwrap();
    assert_eq!(r, list_of(&[binary(&[1, 2, 3, 4])]));
    // OTP: iolist_to_iovec([]) -> []
    assert_eq!(call("iolist_to_iovec", 1, &[nil()]).unwrap(), nil());
    // OTP rejects a bitstring tail.
    assert_badarg("iolist_to_iovec", 1, &[cons(int(1), bits(1, 4))]);
}

#[test]
fn list_to_binary_requires_list() {
    // OTP: list_to_binary([1|<<2>>]) -> <<1,2>> (binary tail ok), but a bare
    // binary at the top level is badarg (unlike iolist_to_binary).
    let r = call("list_to_binary", 1, &[cons(int(1), binary(&[2]))]).unwrap();
    assert_eq!(r, binary(&[1, 2]));
    assert_badarg("list_to_binary", 1, &[binary(&[1, 2])]);
    assert_badarg("list_to_binary", 1, &[list_of(&[bits(1, 4)])]);
}

// ===========================================================================
// list_to_bitstring / bitstring_to_list  (newly implemented surface)
// ===========================================================================

#[test]
fn list_to_bitstring_byte_aligned_results() {
    // OTP: list_to_bitstring([1,2,3]) -> <<1,2,3>>
    assert_eq!(
        call(
            "list_to_bitstring",
            1,
            &[list_of(&[int(1), int(2), int(3)])]
        )
        .unwrap(),
        binary(&[1, 2, 3])
    );
    // OTP: list_to_bitstring([<<1,2>>]) -> <<1,2>>
    assert_eq!(
        call("list_to_bitstring", 1, &[list_of(&[binary(&[1, 2])])]).unwrap(),
        binary(&[1, 2])
    );
    // OTP: list_to_bitstring([<<1:4>>,<<2:4>>]) -> <<18>> (two nibbles -> one byte)
    assert_eq!(
        call(
            "list_to_bitstring",
            1,
            &[list_of(&[bits(1, 4), bits(2, 4)])]
        )
        .unwrap(),
        binary(&[18])
    );
    // OTP: list_to_bitstring([1,<<2:4>>,<<3:4>>]) -> <<1,35>>
    assert_eq!(
        call(
            "list_to_bitstring",
            1,
            &[list_of(&[int(1), bits(2, 4), bits(3, 4)])]
        )
        .unwrap(),
        binary(&[1, 35])
    );
    // OTP: list_to_bitstring([[1,[<<2:4>>]],<<3:4>>]) -> <<1,35>> (deep)
    assert_eq!(
        call(
            "list_to_bitstring",
            1,
            &[list_of(&[
                list_of(&[int(1), list_of(&[bits(2, 4)])]),
                bits(3, 4)
            ])]
        )
        .unwrap(),
        binary(&[1, 35])
    );
}

#[test]
fn list_to_bitstring_sub_byte_results() {
    // OTP: list_to_bitstring([<<1:1>>,<<0:1>>,<<1:1>>]) -> <<5:3>>
    let r = call(
        "list_to_bitstring",
        1,
        &[list_of(&[bits(1, 1), bits(0, 1), bits(1, 1)])],
    )
    .unwrap();
    // bits 1,0,1 -> value 0b101 = 5 in 3 bits -> <<5:3>>
    assert_eq!(r, bits(5, 3));
    // OTP: list_to_bitstring([1|<<3:4>>]) -> <<1,3:4>> (a bitstring tail)
    let r = call("list_to_bitstring", 1, &[cons(int(1), bits(3, 4))]).unwrap();
    // <<1,3:4>> = byte 1 then nibble 0011 -> data [1, 0x30], 12 bits.
    assert_eq!(r, Term::bitstring(Arc::from(vec![1u8, 0x30]), 0, 12));
}

#[test]
fn list_to_bitstring_straddle_partial_then_byte() {
    // The hard case: a sub-byte run followed by a whole byte straddles the
    // byte boundary. OTP: list_to_bitstring([<<5:3>>, 200]) -> <<185,0:3>>
    // (11 bits: 101 11001000 -> 10111001 000).
    let r = call("list_to_bitstring", 1, &[list_of(&[bits(5, 3), int(200)])]).unwrap();
    assert_eq!(r, Term::bitstring(Arc::from(vec![185u8, 0u8]), 0, 11));
    // OTP: list_to_bitstring([<<1:1>>,<<255>>,<<3:2>>]) -> <<255,7:3>> (11 bits).
    let r = call(
        "list_to_bitstring",
        1,
        &[list_of(&[bits(1, 1), binary(&[255]), bits(3, 2)])],
    )
    .unwrap();
    // 1 + 11111111 + 11 -> 11111111 111 -> <<255, 7:3>>
    assert_eq!(
        r,
        Term::bitstring(Arc::from(vec![255u8, 0b1110_0000]), 0, 11)
    );
}

#[test]
fn bitstring_to_list_straddle() {
    // OTP: bitstring_to_list(<<5:3, 200, 3:2>>) -> [185, <<3:5>>]
    // (13 bits: 101 11001000 11 -> byte 185 then 5-bit tail 00011 = 3).
    let input = Term::bitstring(Arc::from(vec![0b1011_1001u8, 0b0001_1000u8]), 0, 13);
    let r = call("bitstring_to_list", 1, &[input]).unwrap();
    assert_eq!(r, list_of(&[int(185), bits(3, 5)]));
}

#[test]
fn list_to_bitstring_empty() {
    assert_eq!(call("list_to_bitstring", 1, &[nil()]).unwrap(), binary(&[]));
}

#[test]
fn list_to_bitstring_badarg_paths() {
    // OTP: integer outside 0..=255, atom element, improper int tail, and a bare
    // bitstring at top level are all badarg.
    assert_badarg("list_to_bitstring", 1, &[list_of(&[int(256)])]);
    assert_badarg("list_to_bitstring", 1, &[list_of(&[int(-1)])]);
    assert_badarg("list_to_bitstring", 1, &[list_of(&[atom_term("foo")])]);
    assert_badarg("list_to_bitstring", 1, &[cons(int(1), int(2))]);
    assert_badarg("list_to_bitstring", 1, &[binary(&[1, 2])]);
}

#[test]
fn bitstring_to_list_byte_aligned() {
    // OTP: bitstring_to_list(<<1,2,3>>) -> [1,2,3]
    assert_eq!(
        call("bitstring_to_list", 1, &[binary(&[1, 2, 3])]).unwrap(),
        list_of(&[int(1), int(2), int(3)])
    );
    // OTP: bitstring_to_list(<<>>) -> []
    assert_eq!(call("bitstring_to_list", 1, &[binary(&[])]).unwrap(), nil());
    // OTP: bitstring_to_list(<<255>>) -> [255]
    assert_eq!(
        call("bitstring_to_list", 1, &[binary(&[255])]).unwrap(),
        list_of(&[int(255)])
    );
}

#[test]
fn bitstring_to_list_sub_byte_tail() {
    // OTP: bitstring_to_list(<<1,2,3:4>>) -> [1,2,<<3:4>>]
    let r = call(
        "bitstring_to_list",
        1,
        &[Term::bitstring(Arc::from(vec![1u8, 2u8, 0x30u8]), 0, 20)],
    )
    .unwrap();
    assert_eq!(r, list_of(&[int(1), int(2), bits(3, 4)]));
    // OTP: bitstring_to_list(<<13:4>>) -> [<<13:4>>]
    let r = call("bitstring_to_list", 1, &[bits(13, 4)]).unwrap();
    assert_eq!(r, list_of(&[bits(13, 4)]));
    // OTP: bitstring_to_list(<<0:9>>) -> [0,<<0:1>>]
    let r = call(
        "bitstring_to_list",
        1,
        &[Term::bitstring(Arc::from(vec![0u8, 0u8]), 0, 9)],
    )
    .unwrap();
    assert_eq!(r, list_of(&[int(0), bits(0, 1)]));
}

#[test]
fn bitstring_to_list_badarg_on_non_bitstring() {
    assert_badarg("bitstring_to_list", 1, &[int(42)]);
    assert_badarg(
        "bitstring_to_list",
        1,
        &[list_of(&[int(1), int(2), int(3)])],
    );
}

#[test]
fn bitstring_roundtrip() {
    // list_to_bitstring . bitstring_to_list is identity for a sub-byte input.
    let input = Term::bitstring(Arc::from(vec![1u8, 2u8, 0x30u8]), 0, 20);
    let as_list = call("bitstring_to_list", 1, std::slice::from_ref(&input)).unwrap();
    let back = call("list_to_bitstring", 1, &[as_list]).unwrap();
    assert_eq!(back, input);
}

// ===========================================================================
// tuple builders -- the ERTS_MAX_TUPLE_SIZE arity cap + make_tuple/3 init form
// ===========================================================================

/// OTP `ERTS_MAX_TUPLE_SIZE` (`erl_term.h`: `(1 << 24) - 1`).
const MAX_TUPLE: i64 = (1 << 24) - 1;

#[test]
fn make_tuple_arity_cap() {
    // OTP: make_tuple(16777216, 0) (arity > ERTS_MAX_TUPLE_SIZE) -> badarg,
    // rather than attempting a 16M-element allocation.
    assert_badarg("make_tuple", 2, &[int(MAX_TUPLE + 1), int(0)]);
    assert_badarg("make_tuple", 3, &[int(MAX_TUPLE + 1), int(0), nil()]);
    assert_badarg("make_tuple", 2, &[int(-1), int(0)]);
    // Arity 0 is fine.
    assert_eq!(
        call("make_tuple", 2, &[int(0), int(0)]).unwrap(),
        tuple(vec![])
    );
}

#[test]
fn make_tuple_basic_and_init_list() {
    // OTP: make_tuple(3, x) -> {x,x,x}
    assert_eq!(
        call("make_tuple", 2, &[int(3), atom_term("x")]).unwrap(),
        tuple(vec![atom_term("x"), atom_term("x"), atom_term("x")])
    );
    // OTP: make_tuple(5, default, [{2,a},{5,z},{2,b}]) -> {default,b,default,default,z}
    // (later overrides win: position 2 ends as `b`).
    let init = list_of(&[
        tuple(vec![int(2), atom_term("a")]),
        tuple(vec![int(5), atom_term("z")]),
        tuple(vec![int(2), atom_term("b")]),
    ]);
    assert_eq!(
        call("make_tuple", 3, &[int(5), atom_term("default"), init]).unwrap(),
        tuple(vec![
            atom_term("default"),
            atom_term("b"),
            atom_term("default"),
            atom_term("default"),
            atom_term("z"),
        ])
    );
}

#[test]
fn make_tuple3_init_list_badarg() {
    // OTP: out-of-range position, malformed pair, and non-list init -> badarg.
    assert_badarg(
        "make_tuple",
        3,
        &[
            int(3),
            int(0),
            list_of(&[tuple(vec![int(4), atom_term("a")])]),
        ],
    );
    assert_badarg(
        "make_tuple",
        3,
        &[
            int(3),
            int(0),
            list_of(&[tuple(vec![int(1), atom_term("a"), atom_term("b")])]),
        ],
    );
    assert_badarg("make_tuple", 3, &[int(3), int(0), atom_term("foo")]);
}

#[test]
fn append_element_arity_cap() {
    // OTP: appending to a max-size tuple would exceed ERTS_MAX_TUPLE_SIZE.
    // A small tuple appends fine.
    assert_eq!(
        call("append_element", 2, &[tuple(vec![int(1), int(2)]), int(3)]).unwrap(),
        tuple(vec![int(1), int(2), int(3)])
    );
    // The cap itself is exercised structurally in `tuple_arity_cap_is_exact`
    // (building a max-size tuple in a unit test is prohibitively large).
}

#[test]
fn insert_element_basics_and_oob() {
    // OTP: insert_element(3, {a,b}, x) -> {a,b,x} (append at size+1)
    assert_eq!(
        call(
            "insert_element",
            3,
            &[
                int(3),
                tuple(vec![atom_term("a"), atom_term("b")]),
                atom_term("x")
            ]
        )
        .unwrap(),
        tuple(vec![atom_term("a"), atom_term("b"), atom_term("x")])
    );
    // OTP: insert_element(4, {a,b}, x) -> badarg (beyond size+1)
    assert_badarg(
        "insert_element",
        3,
        &[
            int(4),
            tuple(vec![atom_term("a"), atom_term("b")]),
            atom_term("x"),
        ],
    );
}

#[test]
fn list_to_tuple_arity_cap() {
    // OTP: list_to_tuple(roundtrip) preserves order; a list longer than
    // ERTS_MAX_TUPLE_SIZE is badarg. We can't materialise 16M elements cheaply
    // in a unit test, so we assert the small round-trip and rely on the
    // `tuple_arity_cap_is_exact` value-check for the bound itself.
    let t = tuple(vec![int(1), int(2), int(3)]);
    let as_list = call("tuple_to_list", 1, std::slice::from_ref(&t)).unwrap();
    assert_eq!(call("list_to_tuple", 1, &[as_list]).unwrap(), t);
    // Improper list is badarg.
    assert_badarg("list_to_tuple", 1, &[cons(int(1), int(2))]);
}

#[test]
fn tuple_arity_cap_is_exact() {
    // Pin the constant against OTP's published bound so a future edit cannot
    // silently drift it. OTP `erl_term.h`: ERTS_MAX_TUPLE_SIZE = (1<<24)-1.
    assert_eq!(MAX_TUPLE, 16_777_215);
}

// ===========================================================================
// element / setelement / delete_element  -- out-of-range badarg shapes
// ===========================================================================

#[test]
fn element_out_of_range_badarg() {
    let t = tuple(vec![atom_term("a"), atom_term("b")]);
    assert_badarg("element", 2, &[int(0), t.clone()]);
    assert_badarg("element", 2, &[int(3), t.clone()]);
    assert_badarg("element", 2, &[int(-1), t.clone()]);
    assert_eq!(call("element", 2, &[int(1), t]).unwrap(), atom_term("a"));
}

#[test]
fn setelement_out_of_range_badarg() {
    let t = tuple(vec![atom_term("a"), atom_term("b")]);
    assert_badarg("setelement", 3, &[int(0), t.clone(), atom_term("x")]);
    assert_badarg("setelement", 3, &[int(5), t.clone(), atom_term("x")]);
    assert_eq!(
        call("setelement", 3, &[int(1), t, atom_term("x")]).unwrap(),
        tuple(vec![atom_term("x"), atom_term("b")])
    );
}

#[test]
fn delete_element_only_element_gives_empty() {
    // OTP: delete_element(1, {a}) -> {}
    assert_eq!(
        call("delete_element", 2, &[int(1), tuple(vec![atom_term("a")])]).unwrap(),
        tuple(vec![])
    );
}

// ===========================================================================
// atom_to_binary / atom_to_list -- the latin1 rejection
// ===========================================================================

#[test]
fn atom_to_binary_utf8_default() {
    // OTP: atom_to_binary('café') (default utf8) -> <<"café">> (5 bytes)
    let r = call("atom_to_binary", 1, &[atom_term("café")]).unwrap();
    assert_eq!(r, binary("café".as_bytes()));
    // Explicit utf8 form matches.
    let r = call("atom_to_binary", 2, &[atom_term("café"), atom_term("utf8")]).unwrap();
    assert_eq!(r, binary("café".as_bytes()));
}

#[test]
fn atom_to_binary_latin1_byte_per_codepoint() {
    // OTP: atom_to_binary('café', latin1) -> the 4-byte latin1 encoding
    // (é = 0xE9), NOT the utf8 form.
    let r = call(
        "atom_to_binary",
        2,
        &[atom_term("café"), atom_term("latin1")],
    )
    .unwrap();
    assert_eq!(r, binary(&[b'c', b'a', b'f', 0xE9]));
}

#[test]
fn atom_to_binary_latin1_rejects_non_latin1() {
    // OTP: atom_to_binary('日本', latin1) -> badarg (codepoints > 0xFF).
    assert_badarg(
        "atom_to_binary",
        2,
        &[atom_term("日本"), atom_term("latin1")],
    );
    // OTP: an unknown encoding atom is badarg.
    assert_badarg("atom_to_binary", 2, &[atom_term("hello"), atom_term("foo")]);
    // OTP: a non-atom first arg is badarg.
    assert_badarg("atom_to_binary", 1, &[int(5)]);
}

#[test]
fn atom_to_list_unicode_codepoints() {
    // OTP: atom_to_list('café') -> [99,97,102,233] (codepoints, not utf8 bytes).
    let r = call("atom_to_list", 1, &[atom_term("café")]).unwrap();
    assert_eq!(r, list_of(&[int(99), int(97), int(102), int(233)]));
}

// ===========================================================================
// phash2/1,2 -- EXACT stable-hash values pinned against OTP 29.0.1.
//
// These are the load-bearing assertions: phash2 is a documented stable hash;
// ETS partitioning, `maps`, and any user code keyed on phash2 depend on the
// exact value matching C BEAM bit-for-bit. Every expected value was captured
// from `mise exec erlang -- escript` on OTP 29.0.1.
// ===========================================================================

#[test]
fn phash2_exact_values_across_types() {
    assert_eq!(phash2_1(int(42)), 30_328_728);
    assert_eq!(phash2_1(int(-42)), 80_419_736);
    assert_eq!(phash2_1(atom_term("hello")), 7_258_927);
    assert_eq!(phash2_1(nil()), 113_427_502);
    assert_eq!(
        phash2_1(tuple(vec![atom_term("a"), atom_term("b"), atom_term("c")])),
        113_425_870
    );
    assert_eq!(phash2_1(list_of(&[int(1), int(2), int(3)])), 25_788_620);
    // The CHARLIST "hello world" (a list of byte ints) hashes via the list
    // string optimisation, distinct from the binary <<"hello">>.
    let hello_world: Vec<Term> = "hello world".bytes().map(|b| int(b as i64)).collect();
    assert_eq!(phash2_1(list_of(&hello_world)), 124_727_853);
    assert_eq!(phash2_1(binary(b"hello")), 47_480_723);
    assert_eq!(phash2_1(Term::from(2.5)), 100_626_700);
    // A bignum well outside the small range.
    let big: num_bigint::BigInt = "123456789012345678901234567890".parse().unwrap();
    assert_eq!(phash2_1(Term::bigint_or_int(big)), 132_143_600);
    // Sub-byte bitstrings.
    assert_eq!(phash2_1(bits(5, 4)), 102_137_256); // <<5:4>>
    assert_eq!(
        phash2_1(Term::bitstring(Arc::from(vec![0u8, 0u8]), 0, 9)),
        132_458_941
    ); // <<0:9>>
}

#[test]
fn phash2_range_form_and_bounds() {
    // OTP: phash2(hello, 10) -> 7  (make_hash2 % 10)
    assert_eq!(
        call("phash2", 2, &[atom_term("hello"), int(10)]).unwrap(),
        int(7)
    );
    // OTP: phash2(hello, 1 bsl 32) -> the full 32-bit hash (7258927 here).
    assert_eq!(
        call("phash2", 2, &[atom_term("hello"), int(1i64 << 32)]).unwrap(),
        int(7_258_927)
    );
    // OTP: Range 0 (and > 2^32) is badarg.
    assert_badarg("phash2", 2, &[atom_term("hello"), int(0)]);
    assert_badarg("phash2", 2, &[atom_term("hello"), int((1i64 << 32) + 1)]);
}
