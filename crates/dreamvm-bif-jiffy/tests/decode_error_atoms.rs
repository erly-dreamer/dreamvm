//! Differential pins for jiffy's decode-error taxonomy.
//!
//! Real jiffy (`c_src/decoder.c`) reports a malformed JSON decode as
//! `error({Pos, Atom})` where `Atom` distinguishes the fault class
//! (`invalid_literal` / `invalid_string` / `invalid_number` / `invalid_json` /
//! `truncated_json` / `invalid_trailing_data`) and `Pos` is a 1-based byte
//! offset. DREAM's resumable decoder carries the same token and container state
//! across scheduler turns and reports that reason at the point of failure.
//!
//! # Provenance
//!
//! Every `(input, position, atom)` row below was produced by driving the real
//! jiffy 2.0.1 NIF (built from source with rebar3, driven by escript) on the
//! exact input bytes. This test asserts DREAM's `jiffy:decode/1` returns the
//! byte-identical reason term. It is a regression fence against the pre-fix
//! behaviour, which returned `{Pos, invalid_json}` for every parse fault.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_jiffy::bif_decode_inner;
use dreamvm_term::{ReprOwned, Term};

fn atom(s: &str) -> Term {
    let a: erly_symbols::Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

/// Decode `bytes`, expecting an `error`-class exception whose reason is the
/// 2-tuple `{position, atom_name}` -- byte-identical to jiffy 2.0.1.
fn assert_reason(bytes: &[u8], position: i64, atom_name: &str) {
    let result = bif_decode_inner(Term::binary(bytes.to_vec()));
    let exc = result.expect_err(&format!(
        "jiffy:decode({:?}) expected error {{{position}, {atom_name}}}, got Ok",
        String::from_utf8_lossy(bytes)
    ));
    assert_eq!(
        exc.class.as_str(),
        "error",
        "jiffy decode faults are class `error` ({:?})",
        String::from_utf8_lossy(bytes)
    );
    let want = Term::tuple(vec![Term::from(position), atom(atom_name)]);
    assert_eq!(
        exc.value,
        want,
        "jiffy:decode({:?}) -- expected reason {{{position}, {atom_name}}}, got {:?}",
        String::from_utf8_lossy(bytes),
        exc.value
    );
    // Guard the tuple shape explicitly so a future term-repr change cannot make
    // the equality pass on a non-tuple.
    match exc.value.into_repr_owned() {
        ReprOwned::Tuple(elems) => assert_eq!(elems.len(), 2, "reason is a 2-tuple"),
        other => panic!("expected {{Pos, Atom}} tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// invalid_literal: a bare word starting t / f / n that does not complete a
// literal. Position is the first byte of the literal.
// ---------------------------------------------------------------------------

#[test]
fn invalid_literal_cases() {
    assert_reason(b"tru", 1, "invalid_literal");
    assert_reason(b"trux", 1, "invalid_literal");
    assert_reason(b"tru e", 1, "invalid_literal");
    assert_reason(b"n", 1, "invalid_literal");
    assert_reason(b"nul", 1, "invalid_literal");
    assert_reason(b"nulx", 1, "invalid_literal");
    assert_reason(b"nan", 1, "invalid_literal");
    assert_reason(b"f", 1, "invalid_literal");
    assert_reason(b"fals", 1, "invalid_literal");
    assert_reason(b"falze", 1, "invalid_literal");
    // Nested: the literal's own byte offset, not the container's.
    assert_reason(b"[tru]", 2, "invalid_literal");
    assert_reason(b"[ tru ]", 3, "invalid_literal");
    assert_reason(br#"{"a":[1,tru]}"#, 9, "invalid_literal");
}

// ---------------------------------------------------------------------------
// invalid_number: a malformed numeric token. Position is jiffy's ffc stop
// point -- notably the *leading zero* for `0`-then-digit.
// ---------------------------------------------------------------------------

#[test]
fn invalid_number_cases() {
    assert_reason(b"00", 1, "invalid_number");
    assert_reason(b"01", 1, "invalid_number");
    assert_reason(b"00.5", 1, "invalid_number");
    assert_reason(b"-", 2, "invalid_number");
    assert_reason(b"-a", 2, "invalid_number");
    assert_reason(b"-e", 2, "invalid_number");
    assert_reason(b"--1", 2, "invalid_number");
    assert_reason(b"-00", 2, "invalid_number");
    assert_reason(b"-.5", 2, "invalid_number");
    assert_reason(b"0.", 3, "invalid_number");
    assert_reason(b"0e", 3, "invalid_number");
    assert_reason(b"0.e1", 3, "invalid_number");
    assert_reason(b"1.", 3, "invalid_number");
    assert_reason(b"1e", 3, "invalid_number");
    assert_reason(b"1E", 3, "invalid_number");
    assert_reason(b"1..2", 3, "invalid_number");
    assert_reason(b"1.e5", 3, "invalid_number");
    assert_reason(b"1e-", 4, "invalid_number");
    assert_reason(b"1.0e", 5, "invalid_number");
    assert_reason(b"1.0e+", 6, "invalid_number");
    // Nested.
    assert_reason(b"[01]", 2, "invalid_number");
    assert_reason(b"[-]", 3, "invalid_number");
    assert_reason(b"[1.]", 4, "invalid_number");
}

// ---------------------------------------------------------------------------
// invalid_string: a malformed string literal. Position is jiffy's dec_string
// stop point (inside the string, at / past the offending byte).
// ---------------------------------------------------------------------------

#[test]
fn invalid_string_cases() {
    assert_reason(b"\"abc", 5, "invalid_string"); // unterminated
    assert_reason(b"\"ab\\", 4, "invalid_string"); // lone trailing backslash
    assert_reason(b"\"a\\x\"", 4, "invalid_string"); // unknown escape
    assert_reason(b"\"\\uZZZZ\"", 4, "invalid_string"); // non-hex \u
    assert_reason(b"\"\\u12\"", 4, "invalid_string"); // truncated \u
    assert_reason(b"\"\\ud800\"", 8, "invalid_string"); // lone high surrogate
    assert_reason(b"\"\\ud800\\u0041\"", 10, "invalid_string"); // bad low surrogate
    assert_reason(b"[\"ab]", 6, "invalid_string"); // unterminated in array
    assert_reason(&[b'"', 0x01, b'"'], 2, "invalid_string"); // raw control byte
    assert_reason(&[b'"', b'a', 0x01, b'b', b'"'], 3, "invalid_string");
    assert_reason(&[b'"', 0x09, b'"'], 2, "invalid_string"); // raw tab
    assert_reason(&[b'"', 0xFF, 0xFE, b'"'], 2, "invalid_string"); // invalid UTF-8
}

// ---------------------------------------------------------------------------
// invalid_json: a structural fault (unexpected value byte, bad key, missing
// colon, stray / trailing comma, lone punctuation). Position is the offending
// byte.
// ---------------------------------------------------------------------------

#[test]
fn invalid_json_cases() {
    assert_reason(b"xyz", 1, "invalid_json");
    assert_reason(b"True", 1, "invalid_json");
    assert_reason(b"Infinity", 1, "invalid_json");
    assert_reason(b"+5", 1, "invalid_json");
    assert_reason(b".5", 1, "invalid_json");
    assert_reason(b".", 1, "invalid_json");
    assert_reason(b",", 1, "invalid_json");
    assert_reason(b":", 1, "invalid_json");
    assert_reason(b"}", 1, "invalid_json");
    assert_reason(b"]", 1, "invalid_json");
    assert_reason(b"{1:2}", 2, "invalid_json"); // non-string key
    assert_reason(b"{,}", 2, "invalid_json");
    assert_reason(b"[,]", 2, "invalid_json");
    assert_reason(b"[1 2]", 4, "invalid_json"); // missing comma
    assert_reason(b"[1,,2]", 4, "invalid_json"); // double comma
    assert_reason(b"[1,]", 4, "invalid_json"); // trailing comma
    assert_reason(br#"{"a" 1}"#, 6, "invalid_json"); // missing colon
    assert_reason(br#"{"a":1,}"#, 8, "invalid_json"); // trailing comma
    assert_reason(br#"{ "a" : x }"#, 9, "invalid_json"); // bad value byte
}

// ---------------------------------------------------------------------------
// truncated_json: the input ended before a complete term. Position is one past
// the last byte consumed (past trailing whitespace).
// ---------------------------------------------------------------------------

#[test]
fn truncated_json_cases() {
    assert_reason(b"", 1, "truncated_json");
    assert_reason(b"   ", 4, "truncated_json"); // whitespace only
    assert_reason(b"[", 2, "truncated_json");
    assert_reason(b"{", 2, "truncated_json");
    assert_reason(b"[1", 3, "truncated_json");
    assert_reason(b"[1,", 4, "truncated_json");
    assert_reason(b"[1,2,", 6, "truncated_json");
    assert_reason(b"[1,2 ", 6, "truncated_json");
    assert_reason(br#"{"k""#, 5, "truncated_json");
    assert_reason(br#"{"k":"#, 6, "truncated_json");
    assert_reason(br#"{"k":1"#, 7, "truncated_json");
    assert_reason(br#"{"a":"#, 6, "truncated_json");
}

// ---------------------------------------------------------------------------
// invalid_trailing_data: a complete value followed by non-whitespace junk.
// Position is the first trailing non-whitespace byte.
// ---------------------------------------------------------------------------

#[test]
fn invalid_trailing_data_cases() {
    assert_reason(b"1 2", 3, "invalid_trailing_data");
    assert_reason(b"1x", 2, "invalid_trailing_data");
    assert_reason(b"1-", 2, "invalid_trailing_data");
    assert_reason(b"12x", 3, "invalid_trailing_data");
    assert_reason(b"0x1", 2, "invalid_trailing_data");
    assert_reason(b"1_000", 2, "invalid_trailing_data");
    assert_reason(b"1.2.3", 4, "invalid_trailing_data");
    assert_reason(b"5.5.", 4, "invalid_trailing_data");
    assert_reason(b"0.0.0", 4, "invalid_trailing_data");
    assert_reason(b"1e5e5", 4, "invalid_trailing_data");
    assert_reason(b"truex", 5, "invalid_trailing_data");
    assert_reason(b"truefoo", 5, "invalid_trailing_data");
    assert_reason(b"nullx", 5, "invalid_trailing_data");
    assert_reason(b"falsex", 6, "invalid_trailing_data");
    assert_reason(b"true false", 6, "invalid_trailing_data");
    assert_reason(b"[]x", 3, "invalid_trailing_data");
    assert_reason(b"{}x", 3, "invalid_trailing_data");
    assert_reason(br#""ab"cd"#, 5, "invalid_trailing_data");
}

// These faults sit immediately after jiffy's 4,000-reduction iteration
// boundary. The expected rows were driven through the real 2.0.1 NIF just like
// the compact cases above; they also guard DREAM's resumable parser state.
#[test]
fn slice_boundary_cases() {
    let invalid_string = [vec![b'"'], vec![b'a'; 3_998], br#"\x""#.to_vec()].concat();
    assert_reason(&invalid_string, 4_001, "invalid_string");

    let invalid_number = [vec![b' '; 3_998], b"1.".to_vec()].concat();
    assert_reason(&invalid_number, 4_001, "invalid_number");

    let invalid_literal = [vec![b' '; 3_999], b"t".to_vec()].concat();
    assert_reason(&invalid_literal, 4_000, "invalid_literal");

    assert_reason(br#""\udc00""#, 8, "invalid_string");
}
