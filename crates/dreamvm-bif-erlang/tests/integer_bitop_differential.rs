//! Differential sweep of integer / base-conversion and bitwise BIFs against
//! OTP 29.0.5, with emphasis on bignum correctness and error-class parity.
//!
//! Surface covered:
//!   - `integer_to_list/{1,2}`, `integer_to_binary/{1,2}` (bases 2..=36,
//!     uppercase digits, negatives, zero, bignums)
//!   - `list_to_integer/{1,2}`, `binary_to_integer/{1,2}` (sign, base digit
//!     sets, bignum promotion, badarg on empty / bare-sign / bad digit /
//!     whitespace / trailing garbage / out-of-range base, and system_limit at
//!     OTP's bignum ceiling)
//!   - `band/2`, `bor/2`, `bxor/2`, `bnot/1` -- two's-complement infinite-
//!     precision semantics on mixed-sign bignums (the prime divergence
//!     suspect; verified already-correct against OTP here)
//!   - `bsl/2`, `bsr/2` -- negative-count direction flip, arithmetic right
//!     shift of negatives, bignum promotion + demotion
//!   - `abs/1`, unary `-/1`, `div/2`, `rem/2` -- the small<->bignum boundary
//!     (`-(i64::MIN)`, `abs(i64::MIN)`), truncate-toward-zero with negative
//!     operands, badarith on division by zero
//!   - `trunc/1`, `round/1` -- huge floats promoting to bignum
//!
//! ## Oracle provenance
//!
//! Every expected value in this file was captured from OTP 29.0.5
//! (`mise exec erlang -- escript`, the `mise.toml`-pinned reference) by
//! evaluating the exact Erlang expression named in each test. The escript
//! battery and its raw output are reproduced in the lane report; the values
//! below are transcribed verbatim. Bignum results are compared by decimal
//! string so the assertion pins the VALUE, not the `Int`/`BigInt` repr
//! discriminant (OTP's "normalize-to-small" demotion is repr-invisible).
//!
//! ## Selected execution boundary
//!
//! Native arithmetic uses the current scoped BIF registry. Integer parsers
//! execute the committed OTP erlang wrappers through the selected scheduler,
//! including their internal parser protocol and public exception translation.

#[path = "support/selected_bif.rs"]
mod selected_bif;

use dreamvm_bif_traits::ExceptionSpec;
use erly_etf::Term;
use num_bigint::BigInt;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    dreamvm_test_harness::parse_term_notation(&n.to_string()).expect("fixture integer")
}

fn float(v: f64) -> Term {
    Term::Float(erly_etf::EtfFloat::try_from(v).expect("finite fixture float"))
}

/// A bignum term from a decimal string (demoted to `Int` automatically when it
/// fits, mirroring the BIF result path).
fn big(decimal: &str) -> Term {
    dreamvm_test_harness::parse_term_notation(decimal).expect("valid decimal bignum")
}

fn binary(bytes: &[u8]) -> Term {
    Term::Binary(bytes.to_vec())
}

/// Build a charlist (list of byte codepoints) from an ASCII `&str`.
fn charlist(s: &str) -> Term {
    Term::List {
        elements: s.bytes().map(Term::SmallInteger).collect(),
        tail: Box::new(Term::Nil),
    }
}

fn call(function: &str, arity: u32, args: &[Term]) -> Result<Term, ExceptionSpec> {
    assert_eq!(args.len(), arity as usize);
    if matches!(function, "list_to_integer" | "binary_to_integer") {
        let result = dreamvm_test_harness::Harness::new().call("erlang", function, args);
        if result.result.is_ok() {
            return Ok(dreamvm_etf::owned_to_etf(result.expect_ok())
                .expect("integer wrapper result projection"));
        }
        let (class, _, reason, _) = result.expect_exception().into_parts();
        assert_eq!(class, dreamvm_error::Class::Error);
        let reason = dreamvm_etf::owned_to_etf(reason).expect("integer wrapper reason projection");
        return Err(match reason {
            Term::Atom(ref name) if name.as_str() == "badarg" => ExceptionSpec::Badarg,
            Term::Atom(ref name) if name.as_str() == "system_limit" => ExceptionSpec::SystemLimit,
            other => panic!("unexpected integer wrapper reason: {other:?}"),
        });
    }
    selected_bif::call(
        &dreamvm_bif_erlang::BifTable::new(),
        "erlang",
        function,
        args,
    )
}

fn as_decimal(term: &Term) -> String {
    match term {
        Term::SmallInteger(value) => value.to_string(),
        Term::Integer(value) => value.to_string(),
        Term::BigInt(value) => BigInt::from_bytes_le(
            if value.sign == erly_etf::Sign::Negative {
                num_bigint::Sign::Minus
            } else {
                num_bigint::Sign::Plus
            },
            &value.digits,
        )
        .to_string(),
        other => panic!("expected integer, got {other:?}"),
    }
}

fn assert_int(got: Result<Term, ExceptionSpec>, expected: &str) {
    assert_eq!(as_decimal(&got.expect("must not raise")), expected);
}

fn assert_error(got: Result<Term, ExceptionSpec>, expected_reason: &str) {
    let expected = match expected_reason {
        "badarg" => ExceptionSpec::Badarg,
        "badarith" => ExceptionSpec::Badarith,
        "system_limit" => ExceptionSpec::SystemLimit,
        other => panic!("unexpected fixture reason {other}"),
    };
    assert_eq!(got.expect_err("must raise"), expected, "error-class reason");
}

// Common bignum operands, captured once for readability.
// 2^100 = 1267650600228229401496703205376
const P100: &str = "1267650600228229401496703205376";
// 2^200 = 1606938044258990275541962092341162602522202993782792835301376
const P200: &str = "1606938044258990275541962092341162602522202993782792835301376";

// ===========================================================================
// integer_to_list / integer_to_binary  (base + bignum)
// ===========================================================================

#[test]
fn integer_to_list_base16_small() {
    // OTP: integer_to_list(255, 16) -> "FF"
    assert_eq!(
        call("integer_to_list", 2, &[int(255), int(16)]).unwrap(),
        charlist("FF")
    );
    // integer_to_list(-255, 16) -> "-FF" (leading minus, uppercase digits)
    assert_eq!(
        call("integer_to_list", 2, &[int(-255), int(16)]).unwrap(),
        charlist("-FF")
    );
    // integer_to_list(0, 16) -> "0"
    assert_eq!(
        call("integer_to_list", 2, &[int(0), int(16)]).unwrap(),
        charlist("0")
    );
    // integer_to_list(255, 2) -> "11111111"
    assert_eq!(
        call("integer_to_list", 2, &[int(255), int(2)]).unwrap(),
        charlist("11111111")
    );
}

#[test]
fn integer_to_list_base16_bignum() {
    // OTP: integer_to_list(1 bsl 200, 16) -> "1" followed by 50 zeros.
    let expected = "100000000000000000000000000000000000000000000000000";
    assert_eq!(
        call("integer_to_list", 2, &[big(P200), int(16)]).unwrap(),
        charlist(expected)
    );
    // Negative bignum carries the leading minus.
    let neg_expected = format!("-{expected}");
    assert_eq!(
        call("integer_to_list", 2, &[big(&format!("-{P200}")), int(16)]).unwrap(),
        charlist(&neg_expected)
    );
}

#[test]
fn integer_to_list_base36_bignum_uppercase() {
    // OTP: integer_to_list(1 bsl 200, 36) -> uppercase base-36 digits.
    let expected = "BNKLG118COMHA6GQURY14067GUR54N8WON6GUF4";
    assert_eq!(
        call("integer_to_list", 2, &[big(P200), int(36)]).unwrap(),
        charlist(expected)
    );
}

#[test]
fn integer_to_binary_base16() {
    // OTP: integer_to_binary(255, 16) -> <<"FF">>
    assert_eq!(
        call("integer_to_binary", 2, &[int(255), int(16)]).unwrap(),
        binary(b"FF")
    );
    // integer_to_binary(1 bsl 200, 16) -> the 51-char hex binary.
    let expected = b"100000000000000000000000000000000000000000000000000";
    assert_eq!(
        call("integer_to_binary", 2, &[big(P200), int(16)]).unwrap(),
        binary(expected)
    );
}

#[test]
fn integer_to_list_rejects_bad_base_and_non_integer() {
    // OTP: base outside 2..=36 -> badarg; non-integer N -> badarg.
    assert_error(call("integer_to_list", 2, &[int(255), int(1)]), "badarg");
    assert_error(call("integer_to_list", 2, &[int(255), int(37)]), "badarg");
    assert_error(call("integer_to_list", 2, &[float(1.5), int(16)]), "badarg");
}

// ===========================================================================
// list_to_integer / binary_to_integer  (base, sign, bignum, error class)
// ===========================================================================

#[test]
fn list_to_integer_base16_case_insensitive() {
    // OTP: list_to_integer("FF", 16) -> 255; lowercase accepted too.
    assert_int(
        call("list_to_integer", 2, &[charlist("FF"), int(16)]),
        "255",
    );
    assert_int(
        call("list_to_integer", 2, &[charlist("ff"), int(16)]),
        "255",
    );
}

#[test]
fn list_to_integer_base36_negative() {
    // OTP: list_to_integer("-z", 36) -> -35.
    assert_int(
        call("list_to_integer", 2, &[charlist("-z"), int(36)]),
        "-35",
    );
}

#[test]
fn list_to_integer_leading_plus() {
    // OTP: list_to_integer("+7") -> 7.
    assert_int(call("list_to_integer", 1, &[charlist("+7")]), "7");
}

#[test]
fn list_to_integer_bignum_promotion() {
    // 50 hex F's overflows i64 and must promote to a bignum.
    // OTP: list_to_integer(lists:duplicate(50, $F), 16) -> 2^200 - 1.
    let f50 = "F".repeat(50);
    let expected = "1606938044258990275541962092341162602522202993782792835301375";
    assert_int(
        call("list_to_integer", 2, &[charlist(&f50), int(16)]),
        expected,
    );
}

#[test]
fn list_to_integer_badarg_cases() {
    // OTP: every one of these raises error:badarg.
    assert_error(
        call("list_to_integer", 2, &[charlist("G"), int(16)]),
        "badarg",
    ); // bad digit
    assert_error(call("list_to_integer", 1, &[charlist("")]), "badarg"); // empty
    assert_error(call("list_to_integer", 1, &[charlist("-")]), "badarg"); // bare sign
    assert_error(
        call("list_to_integer", 2, &[charlist("-"), int(16)]),
        "badarg",
    );
    assert_error(call("list_to_integer", 1, &[charlist(" 12")]), "badarg"); // leading space
    assert_error(call("list_to_integer", 1, &[charlist("12 ")]), "badarg"); // trailing space
    assert_error(call("list_to_integer", 1, &[charlist("12abc")]), "badarg"); // trailing garbage
    assert_error(
        call("list_to_integer", 2, &[charlist("1"), int(1)]),
        "badarg",
    ); // base too low
    assert_error(
        call("list_to_integer", 2, &[charlist("1"), int(37)]),
        "badarg",
    ); // base too high
}

#[test]
fn binary_to_integer_base16_and_sign() {
    // OTP: binary_to_integer(<<"FF">>, 16) -> 255; <<"+5">> -> 5.
    assert_int(
        call("binary_to_integer", 2, &[binary(b"FF"), int(16)]),
        "255",
    );
    assert_int(call("binary_to_integer", 1, &[binary(b"+5")]), "5");
}

#[test]
fn binary_to_integer_empty_is_badarg() {
    // OTP: binary_to_integer(<<>>) -> badarg.
    assert_error(call("binary_to_integer", 1, &[binary(b"")]), "badarg");
}

#[test]
fn binary_to_integer_oversized_decimal_is_system_limit() {
    // Pinned OTP 29.0.5 checks this exact first-impossible decimal text size
    // before constructing a bignum.
    let oversized = vec![b'9'; 1_262_612];
    assert_error(
        call("binary_to_integer", 1, &[binary(&oversized)]),
        "system_limit",
    );
}

// ===========================================================================
// band / bor / bxor / bnot -- two's-complement on bignums (prime suspect)
// ===========================================================================

#[test]
fn bnot_two_complement_small_and_big() {
    // OTP: bnot N == -N - 1.
    assert_int(call("bnot", 1, &[int(5)]), "-6");
    assert_int(call("bnot", 1, &[int(-5)]), "4");
    assert_int(call("bnot", 1, &[int(0)]), "-1");
    // OTP: bnot (1 bsl 100) -> -(2^100) - 1.
    assert_int(
        call("bnot", 1, &[big(P100)]),
        "-1267650600228229401496703205377",
    );
    // OTP: bnot (-(1 bsl 100)) -> 2^100 - 1.
    assert_int(
        call("bnot", 1, &[big(&format!("-{P100}"))]),
        "1267650600228229401496703205375",
    );
}

#[test]
fn band_mixed_sign_bignum_is_two_complement() {
    // The headline case: OTP treats negatives as infinite-precision two's
    // complement. num_bigint matches; these values are transcribed from
    // OTP 29.0.5 directly.
    //   (-(1 bsl 100)) band ((1 bsl 100) + 255) -> 1267650600228229401496703205376
    assert_int(
        call(
            "band",
            2,
            &[
                big(&format!("-{P100}")),
                big("1267650600228229401496703205631"),
            ],
        ),
        P100,
    );
    //   (-(1 bsl 100)) band (-(1 bsl 50)) -> -(2^100)
    assert_int(
        call(
            "band",
            2,
            &[big(&format!("-{P100}")), big("-1125899906842624")],
        ),
        &format!("-{P100}"),
    );
    //   (1 bsl 200) band -2 -> 2^200 (clears the low bit, which is already 0)
    assert_int(call("band", 2, &[big(P200), int(-2)]), P200);
    // Immediate byte masks and mixed signs use the same signed AND law.
    assert_int(call("band", 2, &[int(0xab), int(0x0f)]), "11");
    assert_int(call("band", 2, &[int(-7), int(3)]), "1");
    //   small negatives: (-7) band (-3) -> -7
    assert_int(call("band", 2, &[int(-7), int(-3)]), "-7");
    //   (-9223372036854775808) band 1 -> 0  (i64::MIN low bit clear)
    assert_int(call("band", 2, &[int(i64::MIN), int(1)]), "0");
}

#[test]
fn bor_mixed_sign_bignum_is_two_complement() {
    // OTP: (-(1 bsl 100)) bor 255 -> -1267650600228229401496703205121
    assert_int(
        call("bor", 2, &[big(&format!("-{P100}")), int(255)]),
        "-1267650600228229401496703205121",
    );
    // small: (-7) bor 3 -> -5
    assert_int(call("bor", 2, &[int(-7), int(3)]), "-5");
}

#[test]
fn bxor_mixed_sign_bignum_is_two_complement() {
    // OTP: (-(1 bsl 100)) bxor (1 bsl 100) -> -(2^101) == -2535301200456458802993406410752
    assert_int(
        call("bxor", 2, &[big(&format!("-{P100}")), big(P100)]),
        "-2535301200456458802993406410752",
    );
    // small: (-7) bxor (-3) -> 4
    assert_int(call("bxor", 2, &[int(-7), int(-3)]), "4");
}

#[test]
fn band_huge_with_minus_one_is_identity() {
    // OTP: (1 bsl 10000) band -1 == 1 bsl 10000 (all-ones mask preserves bits).
    let p10000 = BigInt::from(2).pow(10000).to_string();
    assert_int(call("band", 2, &[big(&p10000), int(-1)]), &p10000);
}

#[test]
fn bitwise_non_integer_is_badarith() {
    // OTP: band/bor/bxor/bnot on a non-integer raise error:badarith.
    let atom = selected_bif::atom("oops");
    assert_error(call("band", 2, &[int(1), atom.clone()]), "badarith");
    assert_error(call("bor", 2, &[int(1), atom.clone()]), "badarith");
    assert_error(call("bxor", 2, &[int(1), atom.clone()]), "badarith");
    assert_error(call("bnot", 1, &[atom]), "badarith");
}

// ===========================================================================
// bsl / bsr -- shift direction, arithmetic right shift, promotion/demotion
// ===========================================================================

#[test]
fn bsl_promotes_to_bignum() {
    // OTP: 1 bsl 200 -> 2^200.
    assert_int(call("bsl", 2, &[int(1), int(200)]), P200);
}

#[test]
fn bsl_negative_count_flips_to_bsr() {
    // OTP: 256 bsl -4 -> 16.
    assert_int(call("bsl", 2, &[int(256), int(-4)]), "16");
}

#[test]
fn bsr_of_negative_is_arithmetic() {
    // OTP: (-8) bsr 2 -> -2 (sign-preserving arithmetic shift).
    assert_int(call("bsr", 2, &[int(-8), int(2)]), "-2");
    // OTP: (-(1 bsl 100)) bsr 10 -> -1237940039285380274899124224
    // (two's-complement arithmetic right shift of a negative bignum).
    assert_int(
        call("bsr", 2, &[big(&format!("-{P100}")), int(10)]),
        "-1237940039285380274899124224",
    );
}

#[test]
fn bsl_then_bsr_demotes_back_to_small() {
    // OTP: (1 bsl 100) bsr 100 -> 1 (the result fits i64; must demote).
    let result = call("bsr", 2, &[big(P100), int(100)]).unwrap();
    assert!(matches!(result, Term::SmallInteger(1) | Term::Integer(1)));
}

// ===========================================================================
// abs / unary minus / div / rem -- small<->bignum boundary + sign rounding
// ===========================================================================

#[test]
fn negate_i64_min_promotes_to_bignum() {
    // OTP: -(-9223372036854775808) -> 9223372036854775808 (one past i64::MAX).
    let result = call("-", 1, &[int(i64::MIN)]).unwrap();
    assert_eq!(as_decimal(&result), "9223372036854775808");
    assert!(matches!(result, Term::BigInt(_)));
}

#[test]
fn abs_i64_min_promotes_to_bignum() {
    // OTP: abs(-9223372036854775808) -> 9223372036854775808.
    let result = call("abs", 1, &[int(i64::MIN)]).unwrap();
    assert_eq!(as_decimal(&result), "9223372036854775808");
    assert!(matches!(result, Term::BigInt(_)));
}

#[test]
fn div_rem_truncate_toward_zero_with_negatives() {
    // OTP: -7 div 2 -> -3, -7 rem 2 -> -1, 7 div -2 -> -3, 7 rem -2 -> 1.
    assert_int(call("div", 2, &[int(-7), int(2)]), "-3");
    assert_int(call("rem", 2, &[int(-7), int(2)]), "-1");
    assert_int(call("div", 2, &[int(7), int(-2)]), "-3");
    assert_int(call("rem", 2, &[int(7), int(-2)]), "1");
}

#[test]
fn div_rem_by_zero_is_badarith() {
    // OTP: 1 div 0 / 1 rem 0 -> error:badarith.
    assert_error(call("div", 2, &[int(1), int(0)]), "badarith");
    assert_error(call("rem", 2, &[int(1), int(0)]), "badarith");
}

// ===========================================================================
// trunc / round of huge floats -> bignum
// ===========================================================================

#[test]
fn trunc_round_huge_float_promotes_to_bignum() {
    // OTP: trunc(1.0e30) == round(1.0e30) == 1000000000000000019884624838656
    // (the exact f64 nearest 1e30).
    let expected = "1000000000000000019884624838656";
    assert_int(call("trunc", 1, &[float(1.0e30)]), expected);
    assert_int(call("round", 1, &[float(1.0e30)]), expected);
}

#[test]
fn trunc_at_two_pow_63_promotes_not_saturates() {
    // OTP: trunc(9223372036854775807.0) -> 9223372036854775808.
    // The literal parses to the f64 2^63 (i64::MAX is not representable);
    // truncation must promote to the bignum, never saturate to i64::MAX.
    assert_int(
        call("trunc", 1, &[float(9_223_372_036_854_775_807.0)]),
        "9223372036854775808",
    );
}
