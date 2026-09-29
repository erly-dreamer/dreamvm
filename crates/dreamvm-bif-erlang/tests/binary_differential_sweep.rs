//! Direct BifTable regression cases for the remaining raw `binary:` helpers.
//! Expected values were probed against the `mise.toml`-pinned OTP. Selected
//! match, matches, and split behavior is covered by real BEAM differentials.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("atom"))
}
fn bin(s: &str) -> Term {
    Term::binary(s.as_bytes().to_vec())
}
fn binb(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}
fn int(n: i64) -> Term {
    Term::int(n)
}

// ---------------------------------------------------------------------------
// Dispatch + decode
// ---------------------------------------------------------------------------

enum Outcome {
    Term(Term),
    Badarg,
}

fn call(t: &BifTable, m: &str, f: &str, ar: u32, args: &[Term]) -> Outcome {
    let r = t
        .lookup(m, f, ar)
        .unwrap_or_else(|| panic!("{m}:{f}/{ar} in BifTable"));
    match t.dispatch(r, args) {
        NativeOutcome::Return(term) => Outcome::Term(term),
        NativeOutcome::Except(e) => {
            assert_eq!(
                e.class.as_str(),
                "error",
                "{m}:{f}/{ar}: expected error-class exception"
            );
            assert!(
                matches!(e.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
                "{m}:{f}/{ar}: expected badarg, got {:?}",
                e.value
            );
            Outcome::Badarg
        }
        other => panic!("{m}:{f}/{ar} is synchronous; unexpected: {other:?}"),
    }
}

fn term_of(o: Outcome, label: &str) -> Term {
    match o {
        Outcome::Term(t) => t,
        Outcome::Badarg => panic!("{label}: expected a term, got badarg exception"),
    }
}

#[track_caller]
fn assert_term(t: &BifTable, m: &str, f: &str, ar: u32, args: &[Term], expected: Term) {
    let got = term_of(call(t, m, f, ar, args), &format!("{m}:{f}/{ar}"));
    assert_eq!(got, expected, "{m}:{f}/{ar} mismatch vs OTP");
}

#[track_caller]
fn assert_badarg(t: &BifTable, m: &str, f: &str, ar: u32, args: &[Term]) {
    match call(t, m, f, ar, args) {
        Outcome::Badarg => {}
        Outcome::Term(got) => panic!("{m}:{f}/{ar}: expected badarg, got {got:?}"),
    }
}

// ===========================================================================
// erlang:binary_part -- negative length & out-of-range
// ===========================================================================

/// `erlang:binary_part/3` shares the same semantics.
///
/// OTP: binary_part(<<"hello">>, 5, -2) -> <<"lo">>
#[test]
fn erlang_binary_part_negative() {
    let t = BifTable::new();
    assert_term(
        &t,
        "erlang",
        "binary_part",
        3,
        &[bin("hello"), int(5), int(-2)],
        bin("lo"),
    );
}

// ===========================================================================
// encode_hex / decode_hex (newly native)
// ===========================================================================

/// `encode_hex/1` defaults to UPPERCASE.
///
/// OTP:
///   binary:encode_hex(<<"foo">>) -> <<"666F6F">>
///   binary:encode_hex(<<"foo">>, uppercase) -> <<"666F6F">>
///   binary:encode_hex(<<"foo">>, lowercase) -> <<"666f6f">>
///   binary:encode_hex(<<255>>, lowercase) -> <<"ff">>
///   binary:encode_hex(<<>>) -> <<>>
#[test]
fn encode_hex_cases() {
    let t = BifTable::new();
    assert_term(&t, "binary", "encode_hex", 1, &[bin("foo")], bin("666F6F"));
    assert_term(
        &t,
        "binary",
        "encode_hex",
        2,
        &[bin("foo"), atom("uppercase")],
        bin("666F6F"),
    );
    assert_term(
        &t,
        "binary",
        "encode_hex",
        2,
        &[bin("foo"), atom("lowercase")],
        bin("666f6f"),
    );
    assert_term(
        &t,
        "binary",
        "encode_hex",
        2,
        &[binb(&[255]), atom("lowercase")],
        bin("ff"),
    );
    assert_term(&t, "binary", "encode_hex", 1, &[bin("")], bin(""));
}

/// Bad case atom and non-binary subject are badarg.
///
/// OTP:
///   binary:encode_hex(<<"x">>, mixed) -> badarg
///   binary:encode_hex(foo) -> badarg
#[test]
fn encode_hex_badarg() {
    let t = BifTable::new();
    assert_badarg(&t, "binary", "encode_hex", 2, &[bin("x"), atom("mixed")]);
    assert_badarg(&t, "binary", "encode_hex", 1, &[atom("foo")]);
}

/// `decode_hex` accepts upper, lower, and mixed case.
///
/// OTP:
///   binary:decode_hex(<<"666f6f">>) -> <<"foo">>
///   binary:decode_hex(<<"666F6F">>) -> <<"foo">>
///   binary:decode_hex(<<"6A6f">>) -> <<"jo">>
///   binary:decode_hex(<<>>) -> <<>>
#[test]
fn decode_hex_cases() {
    let t = BifTable::new();
    assert_term(&t, "binary", "decode_hex", 1, &[bin("666f6f")], bin("foo"));
    assert_term(&t, "binary", "decode_hex", 1, &[bin("666F6F")], bin("foo"));
    assert_term(&t, "binary", "decode_hex", 1, &[bin("6A6f")], bin("jo"));
    assert_term(&t, "binary", "decode_hex", 1, &[bin("")], bin(""));
}

/// Odd length and non-hex characters are badarg.
///
/// OTP:
///   binary:decode_hex(<<"A">>) -> badarg
///   binary:decode_hex(<<"abc">>) -> badarg
///   binary:decode_hex(<<"zz">>) -> badarg
///   binary:decode_hex(<<"6g">>) -> badarg
#[test]
fn decode_hex_badarg() {
    let t = BifTable::new();
    assert_badarg(&t, "binary", "decode_hex", 1, &[bin("A")]);
    assert_badarg(&t, "binary", "decode_hex", 1, &[bin("abc")]);
    assert_badarg(&t, "binary", "decode_hex", 1, &[bin("zz")]);
    assert_badarg(&t, "binary", "decode_hex", 1, &[bin("6g")]);
}

/// Round-trip: `decode_hex(encode_hex(X)) == X` for both cases.
///
/// OTP: binary:decode_hex(binary:encode_hex(<<"hello">>)) -> <<"hello">>
#[test]
fn hex_round_trip() {
    let t = BifTable::new();
    let upper = term_of(
        call(&t, "binary", "encode_hex", 1, &[bin("hello")]),
        "encode_hex/1",
    );
    assert_term(&t, "binary", "decode_hex", 1, &[upper], bin("hello"));
    let lower = term_of(
        call(
            &t,
            "binary",
            "encode_hex",
            2,
            &[bin("hello"), atom("lowercase")],
        ),
        "encode_hex/2",
    );
    assert_term(&t, "binary", "decode_hex", 1, &[lower], bin("hello"));
}

// ===========================================================================
// encode_unsigned / decode_unsigned -- endianness + zero
// ===========================================================================

/// OTP:
///   binary:encode_unsigned(0) -> <<0>>
///   binary:encode_unsigned(256, little) -> <<0,1>>
///   binary:decode_unsigned(<<0,1>>, little) -> 256
///   binary:decode_unsigned(<<>>) -> 0
#[test]
fn unsigned_codec() {
    let t = BifTable::new();
    assert_term(&t, "binary", "encode_unsigned", 1, &[int(0)], binb(&[0]));
    assert_term(
        &t,
        "binary",
        "encode_unsigned",
        2,
        &[int(256), atom("little")],
        binb(&[0, 1]),
    );
    assert_term(
        &t,
        "binary",
        "decode_unsigned",
        2,
        &[binb(&[0, 1]), atom("little")],
        int(256),
    );
    assert_term(&t, "binary", "decode_unsigned", 1, &[bin("")], int(0));
}
