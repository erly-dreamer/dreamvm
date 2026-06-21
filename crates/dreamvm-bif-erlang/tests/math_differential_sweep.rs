//! Differential sweep of the `math:` module BIFs plus the `erlang`
//! float/arith edge BIFs against OTP 29.0.1.
//!
//! Every expected value in this file was produced by an `escript` oracle
//! run under the `mise.toml`-pinned OTP (29.0.1), captured as the
//! bit-exact IEEE-754 encoding (`<<F/float>>` -> u64) so the assertions
//! catch ULP differences, not just `==`. Domain-error cases record the
//! exact exception class OTP raises (`badarith` for math-domain errors,
//! `badarg` for type errors), so a silent NaN/Inf return -- the most
//! likely divergence -- fails loudly.
//!
//! The discipline (per CLAUDE.md): math-domain errors raise `badarith`,
//! never a silent non-finite return; `math:ceil`/`floor` return FLOAT
//! while `erlang:ceil`/`floor` return INTEGER; `erlang:round/1` rounds
//! half AWAY FROM ZERO (not banker's); `list_to_float`/`binary_to_float`
//! require an explicit decimal point.
//!
//! OTP source authority: `erts/emulator/beam/erl_math.c` (math module),
//! `erl_bif_guard.c` / `erl_bif_misc.c` (float/round/trunc/ceil/floor),
//! `bif.c` (float<->string), `big.c` (div/rem).

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::Class;
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn float(v: f64) -> Term {
    Term::from(v)
}

fn binary(bytes: &[u8]) -> Term {
    Term::binary(bytes.to_vec())
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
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

fn tuple(elems: &[Term]) -> Term {
    Term::tuple(elems.to_vec())
}

fn charlist(s: &str) -> Term {
    let cps: Vec<Term> = s.chars().map(|c| int(c as i64)).collect();
    list_of(&cps)
}

fn find_bif(module: &str, function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF {module}:{function}/{arity} not in registry"))
}

fn call(
    module: &str,
    function: &str,
    arity: u32,
    args: &[Term],
) -> Result<Term, dreamvm_error::Exception> {
    (find_bif(module, function, arity).func)(args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        other => panic!("unexpected non-Term BifReturn: {other:?}"),
    })
}

/// Pull the f64 out of a Float term, panicking on any other shape.
fn as_float(t: &Term) -> f64 {
    match t.view() {
        ReprView::Float(f) => f,
        other => panic!("expected Float, got {other:?}"),
    }
}

/// Assert a Float term equals the OTP value bit-exactly. `bits` is the
/// IEEE-754 u64 encoding captured from `<<F/float>>` in the OTP oracle.
fn assert_float_bits(t: &Term, bits: u64) {
    let got = as_float(t);
    assert_eq!(
        got.to_bits(),
        bits,
        "float bit mismatch: got {got:?} (bits={:#018x}), OTP bits={bits:#018x}",
        got.to_bits(),
    );
}

fn assert_reason(err: &dreamvm_error::Exception, class: Class, reason: &str) {
    assert_eq!(err.class, class, "wrong exception class");
    match err.value.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), reason, "wrong exception reason"),
        other => panic!("expected atom reason, got {other:?}"),
    }
}

// Convenience wrappers.
fn m1(f: &str, a: Term) -> Result<Term, dreamvm_error::Exception> {
    call("math", f, 1, &[a])
}
fn m2(f: &str, a: Term, b: Term) -> Result<Term, dreamvm_error::Exception> {
    call("math", f, 2, &[a, b])
}
fn e1(f: &str, a: Term) -> Result<Term, dreamvm_error::Exception> {
    call("erlang", f, 1, &[a])
}

// ===========================================================================
// math: constants
// ===========================================================================

#[test]
fn math_pi_tau_bit_exact() {
    // OTP: math:pi() bits=400921FB54442D18, math:tau() bits=401921FB54442D18.
    assert_float_bits(&call("math", "pi", 0, &[]).unwrap(), 0x400921FB54442D18);
    assert_float_bits(&call("math", "tau", 0, &[]).unwrap(), 0x401921FB54442D18);
}

// ===========================================================================
// math: domain errors -- the headline divergence target.
// OTP raises error:badarith (NOT a silent NaN/Inf return).
// ===========================================================================

#[test]
fn math_domain_errors_are_badarith() {
    assert_reason(
        &m1("sqrt", float(-1.0)).unwrap_err(),
        Class::Error,
        "badarith",
    );
    assert_reason(
        &m1("log", float(0.0)).unwrap_err(),
        Class::Error,
        "badarith",
    );
    assert_reason(
        &m1("log", float(-1.0)).unwrap_err(),
        Class::Error,
        "badarith",
    );
    assert_reason(
        &m1("log2", float(0.0)).unwrap_err(),
        Class::Error,
        "badarith",
    );
    assert_reason(
        &m1("log10", float(-1.0)).unwrap_err(),
        Class::Error,
        "badarith",
    );
    assert_reason(
        &m1("acos", float(2.0)).unwrap_err(),
        Class::Error,
        "badarith",
    );
    assert_reason(
        &m1("asin", float(2.0)).unwrap_err(),
        Class::Error,
        "badarith",
    );
    assert_reason(
        &m1("acosh", float(0.5)).unwrap_err(),
        Class::Error,
        "badarith",
    );
    assert_reason(
        &m1("atanh", float(2.0)).unwrap_err(),
        Class::Error,
        "badarith",
    );
}

#[test]
fn math_pow_domain_errors_are_badarith() {
    // pow(0, -1) = +inf -> badarith; pow(-2, 0.5) = NaN -> badarith.
    assert_reason(
        &m2("pow", int(0), int(-1)).unwrap_err(),
        Class::Error,
        "badarith",
    );
    assert_reason(
        &m2("pow", float(-2.0), float(0.5)).unwrap_err(),
        Class::Error,
        "badarith",
    );
}

#[test]
fn math_fmod_by_zero_is_badarith() {
    // fmod(5.0, 0.0) = NaN -> badarith.
    assert_reason(
        &m2("fmod", float(5.0), float(0.0)).unwrap_err(),
        Class::Error,
        "badarith",
    );
}

#[test]
fn math_non_numeric_is_badarg() {
    assert_reason(&m1("sin", atom("foo")).unwrap_err(), Class::Error, "badarg");
    assert_reason(&m1("sqrt", nil()).unwrap_err(), Class::Error, "badarg");
    assert_reason(
        &m2("pow", float(2.0), atom("x")).unwrap_err(),
        Class::Error,
        "badarg",
    );
}

// ===========================================================================
// math: pow / fmod / atan2 special cases (bit-exact).
// ===========================================================================

#[test]
fn math_pow_special_cases() {
    // pow(5, 0) = 1.0, pow(1, 1e308) = 1.0, pow(0.0, 0.0) = 1.0.
    assert_float_bits(&m2("pow", int(5), int(0)).unwrap(), 0x3FF0000000000000);
    assert_float_bits(
        &m2("pow", int(1), float(1.0e308)).unwrap(),
        0x3FF0000000000000,
    );
    assert_float_bits(
        &m2("pow", float(0.0), float(0.0)).unwrap(),
        0x3FF0000000000000,
    );
}

#[test]
fn math_fmod_sign_follows_dividend() {
    // fmod result takes the sign of the dividend (x), independent of y.
    // OTP: fmod(5.3,2)=1.2999999999999998, fmod(-5.3,2)=-1.299...,
    //      fmod(5.3,-2)=1.299...
    assert_float_bits(
        &m2("fmod", float(5.3), float(2.0)).unwrap(),
        0x3FF4CCCCCCCCCCCC,
    );
    assert_float_bits(
        &m2("fmod", float(-5.3), float(2.0)).unwrap(),
        0xBFF4CCCCCCCCCCCC,
    );
    assert_float_bits(
        &m2("fmod", float(5.3), float(-2.0)).unwrap(),
        0x3FF4CCCCCCCCCCCC,
    );
}

#[test]
fn math_atan2_signed_zero_quadrants() {
    // OTP signed-zero quadrant behaviour:
    //   atan2(0.0, 0.0)   = 0.0   (bits=0)
    //   atan2(-0.0, 0.0)  = -0.0  (bits=8000000000000000)
    //   atan2(0.0, -0.0)  = pi    (bits=400921FB54442D18)
    //   atan2(-0.0, -0.0) = -pi   (bits=C00921FB54442D18)
    assert_float_bits(&m2("atan2", float(0.0), float(0.0)).unwrap(), 0x0);
    assert_float_bits(
        &m2("atan2", float(-0.0), float(0.0)).unwrap(),
        0x8000000000000000,
    );
    assert_float_bits(
        &m2("atan2", float(0.0), float(-0.0)).unwrap(),
        0x400921FB54442D18,
    );
    assert_float_bits(
        &m2("atan2", float(-0.0), float(-0.0)).unwrap(),
        0xC00921FB54442D18,
    );
}

// ===========================================================================
// math: rounding -- math:ceil/floor return FLOAT (contrast erlang:* below).
// ===========================================================================

#[test]
fn math_ceil_floor_return_float() {
    // OTP: math:ceil(7.5) = 8.0 (a Float), math:floor(7.5) = 7.0 (a Float).
    let c = m1("ceil", float(7.5)).unwrap();
    let f = m1("floor", float(7.5)).unwrap();
    assert!(
        matches!(c.view(), ReprView::Float(_)),
        "math:ceil must return Float"
    );
    assert!(
        matches!(f.view(), ReprView::Float(_)),
        "math:floor must return Float"
    );
    assert_float_bits(&c, 0x4020000000000000); // 8.0
    assert_float_bits(&f, 0x401C000000000000); // 7.0
}

// ===========================================================================
// math: bit-exact sample of the transcendental surface.
// ===========================================================================

#[test]
fn math_transcendental_bit_exact() {
    // OTP-pinned bit encodings.
    assert_float_bits(&m1("sin", float(1.0)).unwrap(), 0x3FEAED548F090CEE);
    assert_float_bits(&m1("cos", float(1.0)).unwrap(), 0x3FE14A280FB5068C);
    assert_float_bits(&m1("tan", float(1.0)).unwrap(), 0x3FF8EB245CBEE3A6);
    assert_float_bits(&m1("exp", float(1.0)).unwrap(), 0x4005BF0A8B145769);
    assert_float_bits(&m1("log", float(2.0)).unwrap(), 0x3FE62E42FEFA39EF);
    assert_float_bits(&m1("log2", float(8.0)).unwrap(), 0x4008000000000000);
    assert_float_bits(&m1("log10", float(1000.0)).unwrap(), 0x4008000000000000);
    assert_float_bits(&m1("sqrt", float(2.0)).unwrap(), 0x3FF6A09E667F3BCD);
    assert_float_bits(&m1("atan", float(1.0)).unwrap(), 0x3FE921FB54442D18);
    assert_float_bits(&m1("sinh", float(1.0)).unwrap(), 0x3FF2CD9FC44EB982);
    assert_float_bits(&m1("tanh", float(1.0)).unwrap(), 0x3FE85EFAB514F394);
}

// ===========================================================================
// math: erf / erfc.
//
// DREAM delegates to the `libm` crate (FreeBSD/Sun s_erf.c port). OTP links
// the host glibc libm. The two agree bit-exactly across the well-conditioned
// region; in the deep tail they differ by at most 1 ULP (host-glibc rounding
// vs the Sun reference). We pin the well-conditioned points bit-exactly and
// assert the deep tail to within 1 ULP, documenting the bounded gap.
// ===========================================================================

#[test]
fn math_erf_bit_exact_matches_otp() {
    // OTP-pinned bit encodings -- libm::erf matches at every sampled point.
    assert_float_bits(&m1("erf", float(0.0)).unwrap(), 0x0);
    assert_float_bits(&m1("erf", float(0.5)).unwrap(), 0x3FE0A7EF5C18EDD2);
    assert_float_bits(&m1("erf", float(1.0)).unwrap(), 0x3FEAF767A741088B);
    assert_float_bits(&m1("erf", float(1.5)).unwrap(), 0x3FEEEA5557137AE0);
    assert_float_bits(&m1("erf", float(2.0)).unwrap(), 0x3FEFD9AE142795E3);
    assert_float_bits(&m1("erf", float(3.0)).unwrap(), 0x3FEFFFD1AC4135F9);
    // Odd symmetry, bit-exact negation.
    assert_float_bits(&m1("erf", float(-1.0)).unwrap(), 0xBFEAF767A741088B);
}

#[test]
fn math_erfc_inner_region_bit_exact_matches_otp() {
    // libm::erfc is bit-exact with OTP in the well-conditioned region.
    assert_float_bits(&m1("erfc", float(0.0)).unwrap(), 0x3FF0000000000000);
    assert_float_bits(&m1("erfc", float(0.5)).unwrap(), 0x3FDEB02147CE245C);
    assert_float_bits(&m1("erfc", float(1.0)).unwrap(), 0x3FC4226162FBDDD5);
    assert_float_bits(&m1("erfc", float(2.0)).unwrap(), 0x3F7328F5EC350E67);
}

#[test]
fn math_erfc_deep_tail_within_one_ulp_of_otp() {
    // Bounded gap: OTP's glibc libm and the Rust `libm` crate diverge by at
    // most 1 ULP in the deep tail. OTP bits recorded for the record; we
    // assert agreement to 1 ULP (the smallest tolerance that is honest about
    // the host-libm difference, while still catching any larger regression).
    fn assert_within_1_ulp(got: f64, otp_bits: u64) {
        let otp = f64::from_bits(otp_bits);
        let diff = (got.to_bits() as i64 - otp_bits as i64).unsigned_abs();
        assert!(
            diff <= 1,
            "erfc tail off by {diff} ULP: got {got:e} (bits={:#018x}), OTP {otp:e} (bits={otp_bits:#018x})",
            got.to_bits(),
        );
    }
    // OTP 29.0.1 / glibc reference bits.
    assert_within_1_ulp(
        as_float(&m1("erfc", float(3.0)).unwrap()),
        0x3EF729DF6503422A,
    );
    assert_within_1_ulp(
        as_float(&m1("erfc", float(5.0)).unwrap()),
        0x3D7B0C1A759F7739,
    );
    // Far tail underflows to 0.0 in both (OTP erfc(100.0) = 0.0).
    assert_eq!(as_float(&m1("erfc", float(100.0)).unwrap()), 0.0);
}

// ===========================================================================
// erlang: float coercion + integer division.
// ===========================================================================

#[test]
fn erlang_float_of_integer() {
    // float(5) = 5.0.
    assert_float_bits(&e1("float", int(5)).unwrap(), 0x4014000000000000);
    // float of a float is identity.
    assert_float_bits(&e1("float", float(2.5)).unwrap(), 0x4004000000000000);
    // non-number -> badarg.
    assert_reason(&e1("float", atom("x")).unwrap_err(), Class::Error, "badarg");
}

#[test]
fn erlang_float_div_produces_float() {
    // 5 / 2 = 2.5 (always a float in Erlang).
    let r = call("erlang", "/", 2, &[int(5), int(2)]).unwrap();
    assert!(matches!(r.view(), ReprView::Float(_)), "/ must yield Float");
    assert_float_bits(&r, 0x4004000000000000);
    // division by zero -> badarith.
    assert_reason(
        &call("erlang", "/", 2, &[int(5), int(0)]).unwrap_err(),
        Class::Error,
        "badarith",
    );
}

#[test]
fn erlang_div_rem_with_negatives() {
    // OTP: -7 rem 3 = -1, 7 rem -3 = 1 (sign follows dividend);
    //      -7 div 3 = -2, 7 div -3 = -2 (truncated toward zero).
    assert_eq!(
        call("erlang", "rem", 2, &[int(-7), int(3)]).unwrap(),
        int(-1)
    );
    assert_eq!(
        call("erlang", "rem", 2, &[int(7), int(-3)]).unwrap(),
        int(1)
    );
    assert_eq!(
        call("erlang", "div", 2, &[int(-7), int(3)]).unwrap(),
        int(-2)
    );
    assert_eq!(
        call("erlang", "div", 2, &[int(7), int(-3)]).unwrap(),
        int(-2)
    );
}

// ===========================================================================
// erlang: ceil/floor return INTEGER (contrast math:ceil/floor above).
// ===========================================================================

#[test]
fn erlang_ceil_floor_return_integer() {
    let c = e1("ceil", float(7.5)).unwrap();
    let f = e1("floor", float(7.5)).unwrap();
    assert_eq!(c, int(8), "erlang:ceil(7.5) must be the integer 8");
    assert_eq!(f, int(7), "erlang:floor(7.5) must be the integer 7");
    assert!(matches!(c.view(), ReprView::Int(_)));
    assert!(matches!(f.view(), ReprView::Int(_)));
    // Negative inputs round in the right direction.
    assert_eq!(e1("ceil", float(-7.5)).unwrap(), int(-7));
    assert_eq!(e1("floor", float(-7.5)).unwrap(), int(-8));
}

// ===========================================================================
// erlang: round/1 -- half AWAY FROM ZERO (not banker's rounding).
// ===========================================================================

#[test]
fn erlang_round_half_away_from_zero() {
    // OTP: round(0.5)=1, round(-0.5)=-1, round(1.5)=2, round(2.5)=3,
    //      round(-2.5)=-3. Banker's would give round(2.5)=2 -- it does NOT.
    assert_eq!(e1("round", float(0.5)).unwrap(), int(1));
    assert_eq!(e1("round", float(-0.5)).unwrap(), int(-1));
    assert_eq!(e1("round", float(1.5)).unwrap(), int(2));
    assert_eq!(e1("round", float(2.5)).unwrap(), int(3));
    assert_eq!(e1("round", float(-2.5)).unwrap(), int(-3));
    // The pre-rounding-error tie: 0.49999999999999994 is the largest
    // double < 0.5; OTP rounds it to 0 (NOT 1).
    assert_eq!(
        e1("round", float(0.499_999_999_999_999_94)).unwrap(),
        int(0)
    );
}

#[test]
fn erlang_round_trunc_beyond_i64_promote_to_bignum() {
    use num_bigint::BigInt;
    // 2^63 as f64 (i64::MAX is not representable; nearest is 2^63).
    // round/trunc must promote to the bignum 9223372036854775808.
    let two_pow_63 = float(9_223_372_036_854_775_808.0);
    let expected = Term::bigint_or_int(BigInt::parse_bytes(b"9223372036854775808", 10).unwrap());
    assert_eq!(e1("round", two_pow_63.clone()).unwrap(), expected);
    assert_eq!(e1("trunc", two_pow_63).unwrap(), expected);
}

#[test]
fn erlang_trunc_toward_zero() {
    assert_eq!(e1("trunc", float(-2.7)).unwrap(), int(-2));
    assert_eq!(e1("trunc", float(2.7)).unwrap(), int(2));
}

#[test]
fn erlang_round_ceil_floor_non_finite_is_badarg() {
    // erlang:ceil/floor/round/trunc on +inf -> badarg (OTP asserts finite).
    let inf = float(f64::INFINITY);
    assert_reason(
        &e1("ceil", inf.clone()).unwrap_err(),
        Class::Error,
        "badarg",
    );
    assert_reason(
        &e1("floor", inf.clone()).unwrap_err(),
        Class::Error,
        "badarg",
    );
    assert_reason(
        &e1("round", inf.clone()).unwrap_err(),
        Class::Error,
        "badarg",
    );
    assert_reason(&e1("trunc", inf).unwrap_err(), Class::Error, "badarg");
}

// ===========================================================================
// erlang: float_to_list / float_to_binary.
// ===========================================================================

#[test]
fn float_to_list_default_is_legacy_20_digit_scientific() {
    // OTP default (no opts) == [{scientific, 20}]:
    //   float_to_list(0.1) -> "1.00000000000000005551e-01"
    let r = call("erlang", "float_to_list", 1, &[float(0.1)]).unwrap();
    assert_eq!(r, charlist("1.00000000000000005551e-01"));
    let rb = call("erlang", "float_to_binary", 1, &[float(0.1)]).unwrap();
    assert_eq!(rb, binary(b"1.00000000000000005551e-01"));
}

#[test]
fn float_to_list_option_forms() {
    // OTP: float_to_list(0.1, [{decimals,2}]) -> "0.10"
    assert_eq!(
        call(
            "erlang",
            "float_to_list",
            2,
            &[float(0.1), list_of(&[tuple(&[atom("decimals"), int(2)])])]
        )
        .unwrap(),
        charlist("0.10"),
    );
    // OTP: float_to_list(123.456, [{scientific,3}]) -> "1.235e+02"
    assert_eq!(
        call(
            "erlang",
            "float_to_list",
            2,
            &[
                float(123.456),
                list_of(&[tuple(&[atom("scientific"), int(3)])])
            ]
        )
        .unwrap(),
        charlist("1.235e+02"),
    );
    // OTP: float_to_list(100.0, [{decimals,2},compact]) -> "100.0"
    assert_eq!(
        call(
            "erlang",
            "float_to_list",
            2,
            &[
                float(100.0),
                list_of(&[tuple(&[atom("decimals"), int(2)]), atom("compact")])
            ]
        )
        .unwrap(),
        charlist("100.0"),
    );
}

// ===========================================================================
// erlang: list_to_float / binary_to_float -- explicit decimal point required.
// ===========================================================================

#[test]
fn list_to_float_accepts_scientific_and_leading_plus() {
    // OTP: list_to_float("1.0e10") -> 1.0e10 (bits=4202A05F20000000).
    assert_float_bits(
        &call("erlang", "list_to_float", 1, &[charlist("1.0e10")]).unwrap(),
        0x4202A05F20000000,
    );
    // OTP: list_to_float("+1.5") -> 1.5 (leading + accepted at runtime).
    assert_float_bits(
        &call("erlang", "list_to_float", 1, &[charlist("+1.5")]).unwrap(),
        0x3FF8000000000000,
    );
}

#[test]
fn list_to_float_requires_decimal_point() {
    // OTP: each of these is badarg -- no decimal point, or empty int/frac.
    for s in ["1", ".5", "1.", "", "1.0e"] {
        assert_reason(
            &call("erlang", "list_to_float", 1, &[charlist(s)]).unwrap_err(),
            Class::Error,
            "badarg",
        );
    }
}

#[test]
fn binary_to_float_grammar() {
    // OTP: binary_to_float(<<"1.5">>) -> 1.5; <<"1">> -> badarg.
    assert_float_bits(
        &call("erlang", "binary_to_float", 1, &[binary(b"1.5")]).unwrap(),
        0x3FF8000000000000,
    );
    assert_reason(
        &call("erlang", "binary_to_float", 1, &[binary(b"1")]).unwrap_err(),
        Class::Error,
        "badarg",
    );
}

// ===========================================================================
// erlang: int/float ordering -- arithmetic comparison (not total term order).
//
// OTP's `<`, `>`, `=<`, `>=` use ARITHMETIC comparison (`erts_cmp(a,b,0,0)`).
// For numerically equal integer/float pairs the arithmetic result is EQUAL
// (not less-than or greater-than), so `1 < 1.0` and `1 > 1.0` are both false.
//
// This is the observable BIF contract. The total term order (used by
// `lists:sort`, `term_to_binary`, and `=:=` comparisons) additionally applies
// an integer-before-float tie-break, but that is a different surface.
//
// OTP source: `erts/emulator/beam/erl_bif_op.c` `slt_2`/`sgt_2` call
// `erts_cmp(a, b, /*exact=*/0, /*eq_only=*/0)`; exact=0 means arithmetic
// comparison, not total-order comparison. Verified live on OTP 29.0.1:
//   `1 < 1.0` -> false, `1 > 1.0` -> false, `1 =< 1.0` -> true.
// ===========================================================================

fn true_term_cmp() -> Term {
    atom("true")
}

fn false_term_cmp() -> Term {
    atom("false")
}

#[test]
fn int_float_equal_value_arithmetic_comparison() {
    // OTP 29.0.1: 1 < 1.0 -> false, 1 > 1.0 -> false, 1 =< 1.0 -> true, 1 >= 1.0 -> true.
    // Arithmetic comparison treats equal-value int and float as equal, not ordered.
    let one_int = int(1);
    let one_float = float(1.0);

    assert_eq!(
        call("erlang", "<", 2, &[one_int.clone(), one_float.clone()]).unwrap(),
        false_term_cmp(),
        "1 < 1.0 must be false (arithmetic comparison)"
    );
    assert_eq!(
        call("erlang", ">", 2, &[one_int.clone(), one_float.clone()]).unwrap(),
        false_term_cmp(),
        "1 > 1.0 must be false (arithmetic comparison)"
    );
    assert_eq!(
        call("erlang", "=<", 2, &[one_int.clone(), one_float.clone()]).unwrap(),
        true_term_cmp(),
        "1 =< 1.0 must be true (arithmetic comparison)"
    );
    assert_eq!(
        call("erlang", ">=", 2, &[one_int.clone(), one_float.clone()]).unwrap(),
        true_term_cmp(),
        "1 >= 1.0 must be true (arithmetic comparison)"
    );

    // Symmetric: 1.0 < 1 also false.
    assert_eq!(
        call("erlang", "<", 2, &[one_float.clone(), one_int.clone()]).unwrap(),
        false_term_cmp(),
        "1.0 < 1 must be false (arithmetic comparison)"
    );
    assert_eq!(
        call("erlang", ">", 2, &[one_float.clone(), one_int.clone()]).unwrap(),
        false_term_cmp(),
        "1.0 > 1 must be false (arithmetic comparison)"
    );

    // Zero: 0 < 0.0 -> false.
    assert_eq!(
        call("erlang", "<", 2, &[int(0), float(0.0)]).unwrap(),
        false_term_cmp(),
        "0 < 0.0 must be false"
    );
    assert_eq!(
        call("erlang", ">", 2, &[int(0), float(0.0)]).unwrap(),
        false_term_cmp(),
        "0 > 0.0 must be false"
    );

    // Negative: -1 == -1.0 arithmetically.
    assert_eq!(
        call("erlang", "<", 2, &[int(-1), float(-1.0)]).unwrap(),
        false_term_cmp(),
        "-1 < -1.0 must be false"
    );
    assert_eq!(
        call("erlang", ">", 2, &[int(-1), float(-1.0)]).unwrap(),
        false_term_cmp(),
        "-1 > -1.0 must be false"
    );
}

#[test]
fn int_float_distinct_value_comparison() {
    // OTP: 1 < 2.0 -> true, 2.0 < 1 -> false; confirms the arithmetic path
    // does distinguish values, only equal-value pairs are tricky.
    assert_eq!(
        call("erlang", "<", 2, &[int(1), float(2.0)]).unwrap(),
        true_term_cmp(),
        "1 < 2.0 must be true"
    );
    assert_eq!(
        call("erlang", ">", 2, &[int(2), float(1.0)]).unwrap(),
        true_term_cmp(),
        "2 > 1.0 must be true"
    );
}

// ===========================================================================
// erlang: is_number/1, is_float/1  --  confirm against OTP contract.
// ===========================================================================

#[test]
fn is_number_accepts_int_float_bignum_rejects_others() {
    use num_bigint::BigInt as NumBigInt;
    // OTP: is_number(1) -> true, is_number(1.0) -> true, is_number(foo) -> false.
    assert_eq!(
        call("erlang", "is_number", 1, &[int(42)]).unwrap(),
        true_term_cmp(),
        "is_number(42) must be true"
    );
    assert_eq!(
        call("erlang", "is_number", 1, &[float(2.5)]).unwrap(),
        true_term_cmp(),
        "is_number(2.5) must be true"
    );
    // BigInt is also a number.
    let big = Term::bigint_or_int(NumBigInt::from(1u64) << 100u32);
    assert_eq!(
        call("erlang", "is_number", 1, &[big]).unwrap(),
        true_term_cmp(),
        "is_number(2^100) must be true"
    );
    // Non-numbers.
    let foo = atom("foo");
    assert_eq!(
        call("erlang", "is_number", 1, &[foo]).unwrap(),
        false_term_cmp(),
        "is_number(foo) must be false"
    );
    assert_eq!(
        call("erlang", "is_number", 1, &[nil()]).unwrap(),
        false_term_cmp(),
        "is_number([]) must be false"
    );
}

#[test]
fn is_float_accepts_float_rejects_int() {
    // OTP: is_float(1.0) -> true, is_float(1) -> false.
    assert_eq!(
        call("erlang", "is_float", 1, &[float(1.0)]).unwrap(),
        true_term_cmp(),
        "is_float(1.0) must be true"
    );
    assert_eq!(
        call("erlang", "is_float", 1, &[float(-0.0)]).unwrap(),
        true_term_cmp(),
        "is_float(-0.0) must be true"
    );
    assert_eq!(
        call("erlang", "is_float", 1, &[int(1)]).unwrap(),
        false_term_cmp(),
        "is_float(1) must be false"
    );
    assert_eq!(
        call("erlang", "is_float", 1, &[atom("ok")]).unwrap(),
        false_term_cmp(),
        "is_float(ok) must be false"
    );
}
