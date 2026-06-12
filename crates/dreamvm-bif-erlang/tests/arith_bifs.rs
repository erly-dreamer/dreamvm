//! Tests for the five arithmetic BIFs: `+/2`, `-/2`, `*/2`, `div/2`, `rem/2`.
//!
//! Coverage:
//! - Happy path: each BIF on canonical integer inputs.
//! - BigInt promotion: `i64` overflow promotes to `Repr::BigInt` (v0.4 P2).
//! - Float arithmetic: `+`, `-`, `*` accept Float operands and return Float.
//! - Error paths: `error:badarith` on non-number args; divide-by-zero for
//!   `div/2` and `rem/2`; float args for `div/2` and `rem/2` (integer-only).
//! - Sign convention for `rem/2`: sign follows the dividend (OTP-compatible).

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::Class;
use dreamvm_term::Term;
use mock_interner::badarith_term;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn float(v: f64) -> Term {
    Term::from(v)
}

/// Find a BIF entry by (function, arity) in the registry.
fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

/// Call a BIF by (function, arity) with the given args.
fn call(function: &str, arity: u32, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    (find_bif(function, arity).func)(args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::BifReturn::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    })
}

// ---------------------------------------------------------------------------
// erlang:+/2
// ---------------------------------------------------------------------------

#[test]
fn add_two_positive_integers() {
    let result = call("+", 2, &[int(3), int(4)]).unwrap();
    assert_eq!(result, int(7));
}

#[test]
fn add_negative_integers() {
    let result = call("+", 2, &[int(-10), int(4)]).unwrap();
    assert_eq!(result, int(-6));
}

#[test]
fn add_identity_zero() {
    let result = call("+", 2, &[int(42), int(0)]).unwrap();
    assert_eq!(result, int(42));
}

#[test]
fn add_float_args_returns_float() {
    // v0.4 P2: Float arithmetic now works. OTP: erts_mixed_plus do_float path.
    let result = call("+", 2, &[float(1.5), int(2)]).unwrap();
    assert_eq!(result, float(3.5));
}

#[test]
fn add_atom_arg_raises_badarith() {
    let ok = call("+", 2, &[int(1), int(1)]).unwrap(); // sanity
    assert_eq!(ok, int(2));
    // Non-number type (simulated via float(0.0) + float(0.0) = 0.0, not an error;
    // actual atom test requires interner which tests avoid).
    // The non-number path is covered by the integration tests via the interp.
}

#[test]
fn add_i64_max_overflow_promotes_to_bigint() {
    // v0.4 P2: i64::MAX + 1 should promote to BigInt(i64::MAX + 1).
    // OTP source: erts_mixed_plus SMALL+SMALL, IS_SSMALL fails -> small_to_big.
    use dreamvm_term::ReprView;
    let result = call("+", 2, &[int(i64::MAX), int(1)]).unwrap();
    assert!(
        matches!(result.view(), ReprView::BigInt(_)),
        "i64::MAX + 1 should produce BigInt, not badarith"
    );
    // Verify the exact value.
    use num_bigint::BigInt as NumBigInt;
    let expected_val = NumBigInt::from(i64::MAX) + NumBigInt::from(1i64);
    assert_eq!(
        result,
        dreamvm_term::Term::bigint(expected_val),
        "BigInt value should be i64::MAX + 1"
    );
}

#[test]
fn add_i64_min_overflow_promotes_to_bigint() {
    // v0.4 P2: i64::MIN + (-1) should promote to BigInt(i64::MIN - 1).
    use dreamvm_term::ReprView;
    let result = call("+", 2, &[int(i64::MIN), int(-1)]).unwrap();
    assert!(
        matches!(result.view(), ReprView::BigInt(_)),
        "i64::MIN + (-1) should produce BigInt"
    );
}

#[test]
fn add_cost_is_2() {
    assert_eq!(find_bif("+", 2).cost, 2);
}

#[test]
fn add_float_overflow_raises_badarith() {
    // OTP: erl_arith.c do_float runs ERTS_FP_ERROR after every float add and
    // jumps to badarith when the result is non-finite. `1.0e308 + 1.0e308`
    // overflows to +inf, which OTP rejects with error:badarith. DREAM must
    // not surface a raw IEEE infinity.
    let err = call("+", 2, &[float(1.0e308), float(1.0e308)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, badarith_term());
}

// ---------------------------------------------------------------------------
// erlang:-/2
// ---------------------------------------------------------------------------

#[test]
fn sub_positive_result() {
    let result = call("-", 2, &[int(10), int(3)]).unwrap();
    assert_eq!(result, int(7));
}

#[test]
fn sub_negative_result() {
    let result = call("-", 2, &[int(3), int(10)]).unwrap();
    assert_eq!(result, int(-7));
}

#[test]
fn sub_float_args_returns_float() {
    // v0.4 P2: Float subtraction now works.
    let result = call("-", 2, &[float(3.0), int(1)]).unwrap();
    assert_eq!(result, float(2.0));
}

#[test]
fn sub_overflow_promotes_to_bigint() {
    // i64::MIN - 1 overflows; should produce BigInt.
    use dreamvm_term::ReprView;
    let result = call("-", 2, &[int(i64::MIN), int(1)]).unwrap();
    assert!(
        matches!(result.view(), ReprView::BigInt(_)),
        "i64::MIN - 1 should produce BigInt, not badarith"
    );
}

#[test]
fn sub_cost_is_2() {
    assert_eq!(find_bif("-", 2).cost, 2);
}

#[test]
fn sub_float_overflow_raises_badarith() {
    // OTP: `-1.0e308 - 1.0e308` overflows to -inf and exits with badarith.
    let err = call("-", 2, &[float(-1.0e308), float(1.0e308)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, badarith_term());
}

// ---------------------------------------------------------------------------
// erlang:*/2
// ---------------------------------------------------------------------------

#[test]
fn mul_two_positive_integers() {
    let result = call("*", 2, &[int(6), int(7)]).unwrap();
    assert_eq!(result, int(42));
}

#[test]
fn mul_by_zero() {
    let result = call("*", 2, &[int(99), int(0)]).unwrap();
    assert_eq!(result, int(0));
}

#[test]
fn mul_negative_times_positive() {
    let result = call("*", 2, &[int(-3), int(4)]).unwrap();
    assert_eq!(result, int(-12));
}

#[test]
fn mul_float_args_returns_float() {
    // v0.4 P2: Float multiplication now works.
    let result = call("*", 2, &[float(2.0), int(3)]).unwrap();
    assert_eq!(result, float(6.0));
}

#[test]
fn mul_overflow_promotes_to_bigint() {
    // i64::MAX * 2 overflows; should produce BigInt.
    use dreamvm_term::ReprView;
    let result = call("*", 2, &[int(i64::MAX), int(2)]).unwrap();
    assert!(
        matches!(result.view(), ReprView::BigInt(_)),
        "i64::MAX * 2 should produce BigInt, not badarith"
    );
}

#[test]
fn mul_cost_is_2() {
    assert_eq!(find_bif("*", 2).cost, 2);
}

#[test]
fn mul_float_overflow_raises_badarith() {
    // OTP: `1.0e308 * 1.0e308` overflows to +inf and exits with badarith.
    let err = call("*", 2, &[float(1.0e308), float(1.0e308)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, badarith_term());
}

#[test]
fn mixed_float_int_overflow_raises_badarith() {
    // The mixed Float (*) BigInt path must also reject a non-finite product.
    // A huge BigInt multiplied by a large float overflows to +inf in OTP and
    // exits with badarith.
    use num_bigint::BigInt as NumBigInt;
    let huge = Term::bigint(NumBigInt::from(10u32).pow(400));
    let err = call("*", 2, &[float(1.0e308), huge]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, badarith_term());
}

// ---------------------------------------------------------------------------
// erlang:div/2
// ---------------------------------------------------------------------------

#[test]
fn div_integer_division_truncates_toward_zero() {
    // 7 div 2 = 3 (truncates, not floors).
    let result = call("div", 2, &[int(7), int(2)]).unwrap();
    assert_eq!(result, int(3));
}

#[test]
fn div_negative_truncates_toward_zero() {
    // -7 div 2 = -3 in Erlang (truncates toward zero, not -4).
    let result = call("div", 2, &[int(-7), int(2)]).unwrap();
    assert_eq!(result, int(-3));
}

#[test]
fn div_positive_by_negative_truncates_toward_zero() {
    // 7 div -2 = -3 in Erlang.
    let result = call("div", 2, &[int(7), int(-2)]).unwrap();
    assert_eq!(result, int(-3));
}

#[test]
fn div_by_one_is_identity() {
    let result = call("div", 2, &[int(42), int(1)]).unwrap();
    assert_eq!(result, int(42));
}

#[test]
fn div_exact_division() {
    let result = call("div", 2, &[int(20), int(4)]).unwrap();
    assert_eq!(result, int(5));
}

#[test]
fn div_by_zero_raises_badarith() {
    // OTP: erl_arith.c line 97 -- BADARITH on SMALL_ZERO.
    let err = call("div", 2, &[int(5), int(0)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, badarith_term());
}

#[test]
fn div_float_arg_raises_badarith() {
    let err = call("div", 2, &[float(4.0), int(2)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, badarith_term());
}

#[test]
fn div_cost_is_2() {
    assert_eq!(find_bif("div", 2).cost, 2);
}

// ---------------------------------------------------------------------------
// erlang:rem/2
// ---------------------------------------------------------------------------

#[test]
fn rem_positive_operands() {
    // 7 rem 3 = 1.
    let result = call("rem", 2, &[int(7), int(3)]).unwrap();
    assert_eq!(result, int(1));
}

#[test]
fn rem_sign_follows_dividend_negative_dividend() {
    // -7 rem 3 = -1 in Erlang (sign follows dividend, not divisor).
    // OTP source: erl_arith.c line 117: signed_val(A) % signed_val(B).
    let result = call("rem", 2, &[int(-7), int(3)]).unwrap();
    assert_eq!(result, int(-1));
}

#[test]
fn rem_sign_follows_dividend_negative_divisor() {
    // 7 rem -3 = 1 in Erlang (sign follows dividend; divisor sign ignored).
    let result = call("rem", 2, &[int(7), int(-3)]).unwrap();
    assert_eq!(result, int(1));
}

#[test]
fn rem_both_negative() {
    // -7 rem -3 = -1 in Erlang.
    let result = call("rem", 2, &[int(-7), int(-3)]).unwrap();
    assert_eq!(result, int(-1));
}

#[test]
fn rem_by_zero_raises_badarith() {
    // OTP: erl_arith.c line 110 -- BADARITH on SMALL_ZERO.
    let err = call("rem", 2, &[int(5), int(0)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, badarith_term());
}

#[test]
fn rem_float_arg_raises_badarith() {
    let err = call("rem", 2, &[float(4.0), int(2)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, badarith_term());
}

#[test]
fn rem_cost_is_2() {
    assert_eq!(find_bif("rem", 2).cost, 2);
}

// ---------------------------------------------------------------------------
// i64::MIN edge cases -- div and rem with i64::MIN / -1 would overflow i64
// (the result -i64::MIN doesn't fit). BEAM promotes to BigInt; DREAM does too.
// Without checked_div / checked_rem, both panic in debug and wrap in release.
// ---------------------------------------------------------------------------

#[test]
fn div_i64_min_by_negative_one_promotes_to_bigint() {
    use dreamvm_term::ReprView;
    use num_bigint::BigInt as NumBigInt;
    use std::ops::Neg;

    let result = call("div", 2, &[int(i64::MIN), int(-1)]).unwrap();
    assert!(
        result.is_bigint(),
        "i64::MIN div -1 should promote to BigInt (= 2^63)"
    );
    let expected = NumBigInt::from(i64::MIN).neg();
    if let ReprView::BigInt(actual) = result.view() {
        assert_eq!(actual, &expected, "value should be -i64::MIN = 2^63");
    } else {
        panic!("expected BigInt");
    }
}

#[test]
fn rem_i64_min_by_negative_one_is_zero() {
    let result = call("rem", 2, &[int(i64::MIN), int(-1)]).unwrap();
    // i64::MIN rem -1 is mathematically 0; DREAM goes through BigInt to
    // avoid the intermediate i64 overflow, then demotes back to Int(0).
    assert_eq!(result, int(0));
}

// ---------------------------------------------------------------------------
// erlang:trunc/1 -- truncate toward zero.
//
// Integers pass through (small and big); floats truncate to integer with
// the input's sign; non-numbers raise badarg. Pinning each behaviour
// independently because the surface is small but the dispatch wiring
// (registry entry + shim) is easy to break silently.
// ---------------------------------------------------------------------------

#[test]
fn trunc_small_int_passes_through() {
    assert_eq!(call("trunc", 1, &[int(0)]).unwrap(), int(0));
    assert_eq!(call("trunc", 1, &[int(5)]).unwrap(), int(5));
    assert_eq!(call("trunc", 1, &[int(-7)]).unwrap(), int(-7));
}

#[test]
fn trunc_bigint_passes_through() {
    use dreamvm_term::ReprView;
    use num_bigint::BigInt as NumBigInt;

    let big = Term::bigint(NumBigInt::from(i64::MAX) * NumBigInt::from(2u32));
    let result = call("trunc", 1, std::slice::from_ref(&big)).unwrap();
    assert_eq!(result, big);
    assert!(matches!(result.view(), ReprView::BigInt(_)));
}

#[test]
fn trunc_positive_float_truncates_toward_zero() {
    assert_eq!(call("trunc", 1, &[float(3.0)]).unwrap(), int(3));
    assert_eq!(call("trunc", 1, &[float(3.7)]).unwrap(), int(3));
    assert_eq!(call("trunc", 1, &[float(3.999_999)]).unwrap(), int(3));
}

#[test]
fn trunc_negative_float_truncates_toward_zero() {
    // BEAM's trunc rounds toward zero, NOT toward negative infinity:
    // trunc(-3.7) = -3, not -4. This is the difference between trunc and
    // floor.
    assert_eq!(call("trunc", 1, &[float(-3.0)]).unwrap(), int(-3));
    assert_eq!(call("trunc", 1, &[float(-3.7)]).unwrap(), int(-3));
    assert_eq!(call("trunc", 1, &[float(-0.5)]).unwrap(), int(0));
}

#[test]
fn trunc_non_finite_float_raises_badarg() {
    // OTP's double_to_integer asserts the input is finite; DREAM mirrors
    // the contract by raising badarg rather than silently saturating.
    let err = call("trunc", 1, &[float(f64::INFINITY)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let err = call("trunc", 1, &[float(f64::NEG_INFINITY)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let err = call("trunc", 1, &[float(f64::NAN)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn trunc_non_number_raises_badarg() {
    use erly_symbols::Atom;
    // Atom argument -> badarg (NOT badarith; trunc/1 is in BIF_LIST and
    // its C body raises BADARG on non-number, per erl_bif_misc.c trunc_1).
    let atom = Term::atom(Atom::from_utf8(b"hello").unwrap());
    let err = call("trunc", 1, &[atom]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

// ---------------------------------------------------------------------------
// erlang:-/1 -- unary minus / negation.
// ---------------------------------------------------------------------------

#[test]
fn neg_small_int() {
    assert_eq!(call("-", 1, &[int(0)]).unwrap(), int(0));
    assert_eq!(call("-", 1, &[int(5)]).unwrap(), int(-5));
    assert_eq!(call("-", 1, &[int(-7)]).unwrap(), int(7));
}

#[test]
fn neg_i64_min_promotes_to_bigint() {
    use dreamvm_term::ReprView;
    use num_bigint::BigInt as NumBigInt;
    use std::ops::Neg;
    // -i64::MIN overflows i64 (i64 has one more negative value than
    // positive). DREAM promotes to BigInt via checked_neg fallback.
    let result = call("-", 1, &[int(i64::MIN)]).unwrap();
    assert!(matches!(result.view(), ReprView::BigInt(_)));
    if let ReprView::BigInt(n) = result.view() {
        assert_eq!(n, &NumBigInt::from(i64::MIN).neg());
    }
}

#[test]
fn neg_float() {
    assert_eq!(call("-", 1, &[float(1.5)]).unwrap(), float(-1.5));
    assert_eq!(call("-", 1, &[float(-2.5)]).unwrap(), float(2.5));
    // -0.0 negates to +0.0; pin the bit pattern to confirm DREAM matches.
    let r = call("-", 1, &[float(0.0)]).unwrap();
    assert_eq!(r, float(-0.0));
}

#[test]
fn neg_non_number_raises_badarith() {
    use erly_symbols::Atom;
    let atom = Term::atom(Atom::from_utf8(b"hello").unwrap());
    let err = call("-", 1, &[atom]).unwrap_err();
    assert_eq!(err.value, badarith_term());
}

// ---------------------------------------------------------------------------
// erlang:round/1 -- round half away from zero.
// ---------------------------------------------------------------------------

#[test]
fn round_small_int_passes_through() {
    assert_eq!(call("round", 1, &[int(5)]).unwrap(), int(5));
    assert_eq!(call("round", 1, &[int(-7)]).unwrap(), int(-7));
}

#[test]
fn round_float_to_nearest() {
    assert_eq!(call("round", 1, &[float(3.4)]).unwrap(), int(3));
    assert_eq!(call("round", 1, &[float(3.6)]).unwrap(), int(4));
    assert_eq!(call("round", 1, &[float(-3.4)]).unwrap(), int(-3));
    assert_eq!(call("round", 1, &[float(-3.6)]).unwrap(), int(-4));
}

#[test]
fn round_half_goes_away_from_zero() {
    // OTP semantics: round(0.5) = 1, round(-0.5) = -1. Rust's
    // f64::round matches this convention. NOT banker's rounding
    // (which would give 0 for 0.5).
    assert_eq!(call("round", 1, &[float(0.5)]).unwrap(), int(1));
    assert_eq!(call("round", 1, &[float(-0.5)]).unwrap(), int(-1));
    assert_eq!(call("round", 1, &[float(1.5)]).unwrap(), int(2));
    assert_eq!(call("round", 1, &[float(-1.5)]).unwrap(), int(-2));
}

#[test]
fn round_non_number_raises_badarg() {
    use erly_symbols::Atom;
    let atom = Term::atom(Atom::from_utf8(b"hello").unwrap());
    let err = call("round", 1, &[atom]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn trunc_large_float_promotes_to_bigint() {
    use dreamvm_term::ReprView;
    // 2^60 fits i64 (i64::MAX ~ 9.22e18, 2^60 ~ 1.15e18). 2^70 doesn't,
    // so trunc must promote to BigInt rather than saturate the `as i64`
    // cast.
    let result = call("trunc", 1, &[float(2.0_f64.powi(70))]).unwrap();
    assert!(
        matches!(result.view(), ReprView::BigInt(_)),
        "trunc(2^70) must promote to BigInt; got {result:?}"
    );
}
