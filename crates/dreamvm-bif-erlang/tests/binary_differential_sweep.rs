//! Direct BifTable regression cases for the remaining raw `binary:` helpers.
//! Expected values were probed against the `mise.toml`-pinned OTP. Selected
//! match, matches, and split behavior is covered by real BEAM differentials.

use dreamvm_bif_erlang::BifTable;
use erly_etf::Term;
#[path = "support/selected_bif.rs"]
mod selected_bif;

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    selected_bif::atom(s)
}
fn bin(s: &str) -> Term {
    Term::Binary(s.as_bytes().to_vec().into())
}
fn binb(b: &[u8]) -> Term {
    Term::Binary(b.to_vec().into())
}
fn int(n: i64) -> Term {
    dreamvm_test_harness::parse_term_notation(&n.to_string()).expect("fixture integer")
}

// ---------------------------------------------------------------------------
// Dispatch + decode
// ---------------------------------------------------------------------------

enum Outcome {
    Term(Term),
    Badarg,
}

fn call(t: &BifTable, m: &str, f: &str, ar: u32, args: &[Term]) -> Outcome {
    assert_eq!(args.len(), ar as usize);
    if m == "binary" && matches!(f, "encode_hex" | "decode_hex") {
        let mut harness = dreamvm_test_harness::Harness::new();
        harness
            .load_fixture("otp/binary")
            .expect("committed OTP binary wrapper");
        let result = harness.call(m, f, args);
        if result.result.is_ok() {
            return Outcome::Term(
                dreamvm_etf::owned_to_etf(result.expect_ok())
                    .expect("hex wrapper result projection"),
            );
        }
        let (class, _, reason, _) = result.expect_exception().into_parts();
        assert_eq!(class, dreamvm_error::Class::Error);
        assert_eq!(
            dreamvm_etf::owned_to_etf(reason).expect("hex wrapper reason projection"),
            selected_bif::atom("badarg"),
            "{m}:{f}/{ar}: expected error:badarg"
        );
        return Outcome::Badarg;
    }
    match selected_bif::call(t, m, f, args) {
        Ok(term) => Outcome::Term(term),
        Err(exception) => {
            assert_eq!(
                exception,
                dreamvm_bif_traits::ExceptionSpec::Badarg,
                "{m}:{f}/{ar}: expected error:badarg"
            );
            Outcome::Badarg
        }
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
// encode_hex / decode_hex (committed OTP wrappers)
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
