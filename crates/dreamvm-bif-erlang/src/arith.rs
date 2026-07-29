//! Arithmetic BIFs: `+/2`, `-/2`, `*/2`, `/2`, `div/2`, `rem/2`.
//!
//! All six raise `error:badarith` on non-number arguments (float args are
//! accepted for the floating arithmetic operators but not for `div/2` and
//! `rem/2`, which are integer-only). `/2`, `div/2`, and `rem/2` additionally
//! raise `error:badarith` on division by zero.
//!
//! ## Overflow and BigInt promotion
//!
//! When two `Int(i64)` operands overflow, the BIF promotes both to `BigInt`
//! and re-does the operation, matching OTP's transparent bignum promotion.
//! After any BigInt operation the result is demoted back to `Int` when it
//! fits in `i64` (OTP's "normalize-to-small" behaviour).
//!
//! Mixed-arity rules:
//! - `Int + BigInt`, `BigInt + Int`, `BigInt + BigInt`: operate in BigInt space.
//! - `Float + Int/BigInt` or `Int/BigInt + Float`: convert integer to `f64`,
//!   return Float.
//!
//! `intdiv/2` truncates toward zero (same as Rust `i64 /` and `BigInt /`).
//! `rem/2`'s result sign follows the dividend (same as Rust `i64 %` and
//! `BigInt %`).

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term, bigint_to_f64};
use num_bigint::BigInt as NumBigInt;

use crate::numeric::as_bigint;

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Integer to f64 for mixed Float+Integer arithmetic.
///
/// Returns `f64::INFINITY` / `f64::NEG_INFINITY` for BigInts that exceed
/// the `f64` range. Matches OTP's `big_to_double` behaviour.
#[inline]
fn int_to_f64(n: &NumBigInt) -> f64 {
    bigint_to_f64(n).unwrap_or_else(|| {
        if *n < NumBigInt::ZERO {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        }
    })
}

/// Wrap a float arithmetic result, raising `badarith` if it is non-finite.
///
/// OTP runs `ERTS_FP_ERROR` after every float `+`/`-`/`*` in `erts_mixed_*`
/// (`erl_arith.c` `do_float` label, e.g. line 442) and jumps to `badarith`
/// when the IEEE result is `inf`/`-inf`/`NaN`. DREAM matches: a non-finite
/// product never becomes an observable float term -- the operation exits with
/// `error:badarith` instead, so `term_to_binary` and friends never see one.
#[inline]
fn finite_float(v: f64) -> Result<Term, Exception> {
    if v.is_finite() {
        Ok(Term::from(v))
    } else {
        Err(Exception::badarith_no_interner())
    }
}

#[inline]
fn finite_number_to_f64(t: &Term) -> Result<f64, Exception> {
    let value = match t.view() {
        ReprView::Float(f) => f,
        ReprView::Int(i) => i as f64,
        ReprView::BigInt(n) => int_to_f64(n),
        _ => return Err(Exception::badarith_no_interner()),
    };
    if value.is_finite() {
        Ok(value)
    } else {
        Err(Exception::badarith_no_interner())
    }
}

// ---------------------------------------------------------------------------
// erlang:+/2
// ---------------------------------------------------------------------------

/// `erlang:+/2` -- addition.
///
/// - Both integers: `i64` fast path with overflow -> BigInt promotion.
/// - Mixed float + integer: convert integer to `f64`, return Float.
/// - Any Float operand: Float result.
/// - Non-number operand: `error:badarith`.
///
/// OTP source: `erl_arith.c` line 70 (`splus_2` calls `erts_mixed_plus`).
/// SMALL+SMALL path (line 336): `IS_SSMALL(ires)` gates demotion.
/// BigInt+anything path: `big_plus` (line 394); result demoted if small.
/// Float path (line 439): `do_float` label, `f1.fd + f2.fd`.
/// `erlang:+/1` -- unary plus. Identity on numbers; `badarith` otherwise.
///
/// OTP source: `bif.c::erts_unary_plus` -- numeric identity.
#[dreamvm_bif_macro::bif(module = "erlang", name = "+", arity = 1, cost = 1)]
pub fn bif_unary_plus(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) | ReprView::Float(_) => Ok(a),
        _ => Err(Exception::badarith_no_interner()),
    }
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "+", arity = 2, cost = 2)]
pub fn bif_add(a: Term, b: Term) -> Result<Term, Exception> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            // i64 fast path: return Int if no overflow.
            // OTP: IS_SSMALL(ires) check in erts_mixed_plus line 336.
            if let Some(result) = x.checked_add(y) {
                return Ok(Term::from(result));
            }
            // Overflow: promote to BigInt, then maybe demote.
            let result = NumBigInt::from(x) + NumBigInt::from(y);
            Ok(Term::bigint_or_int(result))
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => finite_float(fa + fb),
        (ReprView::Float(fa), _) => {
            // Float + Int/BigInt: convert integer side to f64.
            // OTP: erts_mixed_plus do_float path (line ~420).
            if let Some(bi) = as_bigint(&b) {
                finite_float(fa + int_to_f64(&bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        (_, ReprView::Float(fb)) => {
            if let Some(ai) = as_bigint(&a) {
                finite_float(int_to_f64(&ai) + fb)
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        _ => {
            // BigInt + Int, Int + BigInt, BigInt + BigInt.
            if let (Some(ai), Some(bi)) = (as_bigint(&a), as_bigint(&b)) {
                Ok(Term::bigint_or_int(ai + bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:-/1
// ---------------------------------------------------------------------------

/// `erlang:-/1` -- numeric negation.
///
/// Integers stay integers (small/big), floats stay floats, anything else
/// raises `error:badarith`. `i64::MIN` negation overflows the i64 range
/// and promotes to BigInt -- same shape as `bif_sub`'s `0 - i64::MIN`
/// path, just one operand.
///
/// OTP source: `erts/emulator/beam/bif.c::minus_1` -- routes to
/// `erts_mixed_minus(p, SMALL_ZERO, arg)` for the integer case, which
/// is exactly the `0 - arg` shape; for floats it negates the IEEE
/// double; non-numbers BADARITH.
#[dreamvm_bif_macro::bif(module = "erlang", name = "-", arity = 1, cost = 2)]
pub fn bif_neg(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(x) => {
            if let Some(result) = x.checked_neg() {
                Ok(Term::from(result))
            } else {
                // -i64::MIN overflows: promote to BigInt.
                Ok(Term::bigint_or_int(-NumBigInt::from(x)))
            }
        }
        ReprView::BigInt(n) => Ok(Term::bigint_or_int(-(*n).clone())),
        ReprView::Float(f) => Ok(Term::from(-f)),
        _ => Err(Exception::badarith_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:-/2
// ---------------------------------------------------------------------------

/// `erlang:-/2` -- subtraction.
///
/// OTP source: `erl_arith.c` line 80 (`sminus_2` calls `erts_mixed_minus`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "-", arity = 2, cost = 2)]
pub fn bif_sub(a: Term, b: Term) -> Result<Term, Exception> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            if let Some(result) = x.checked_sub(y) {
                return Ok(Term::from(result));
            }
            let result = NumBigInt::from(x) - NumBigInt::from(y);
            Ok(Term::bigint_or_int(result))
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => finite_float(fa - fb),
        (ReprView::Float(fa), _) => {
            if let Some(bi) = as_bigint(&b) {
                finite_float(fa - int_to_f64(&bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        (_, ReprView::Float(fb)) => {
            if let Some(ai) = as_bigint(&a) {
                finite_float(int_to_f64(&ai) - fb)
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        _ => {
            if let (Some(ai), Some(bi)) = (as_bigint(&a), as_bigint(&b)) {
                Ok(Term::bigint_or_int(ai - bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:*/2
// ---------------------------------------------------------------------------

/// `erlang:*/2` -- multiplication.
///
/// OTP source: `erl_arith.c` line 85 (`stimes_2` calls `erts_mixed_times`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "*", arity = 2, cost = 2)]
pub fn bif_mul(a: Term, b: Term) -> Result<Term, Exception> {
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => {
            if let Some(result) = x.checked_mul(y) {
                return Ok(Term::from(result));
            }
            let result = NumBigInt::from(x) * NumBigInt::from(y);
            Ok(Term::bigint_or_int(result))
        }
        (ReprView::Float(fa), ReprView::Float(fb)) => finite_float(fa * fb),
        (ReprView::Float(fa), _) => {
            if let Some(bi) = as_bigint(&b) {
                finite_float(fa * int_to_f64(&bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        (_, ReprView::Float(fb)) => {
            if let Some(ai) = as_bigint(&a) {
                finite_float(int_to_f64(&ai) * fb)
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        _ => {
            if let (Some(ai), Some(bi)) = (as_bigint(&a), as_bigint(&b)) {
                Ok(Term::bigint_or_int(ai * bi))
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
    }
}

/// `erlang:'/2` as exported under the atom `'/'`.
///
/// Floating division always returns a Float. Integer operands are converted to
/// finite `f64` values before the operation, matching OTP's `big_to_double`
/// failure path for out-of-range bignums. Division by zero and non-finite
/// results raise `badarith`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "/", arity = 2, cost = 2)]
pub fn bif_float_div(a: Term, b: Term) -> Result<Term, Exception> {
    let av = finite_number_to_f64(&a)?;
    let bv = finite_number_to_f64(&b)?;
    finite_float(av / bv)
}

/// `erlang:div/2` -- integer division, truncates toward zero.
///
/// Raises `error:badarith` on: non-integer arguments, or division by zero.
/// Float operands also raise `error:badarith` (div is integer-only in OTP).
///
/// Truncation-toward-zero: Rust's `/` on `i64` matches OTP's
/// `signed_val(a) / signed_val(b)` in `intdiv_2`, and num_bigint's `/`
/// also truncates toward zero (matches `quotient` semantics).
///
/// OTP source: `erl_arith.c` lines 95-106 (`intdiv_2`):
/// - Line 97: `if (BIF_ARG_2 == SMALL_ZERO) BIF_ERROR(BIF_P, BADARITH);`
/// - Line 100: `Sint ires = signed_val(BIF_ARG_1) / signed_val(BIF_ARG_2);`
#[dreamvm_bif_macro::bif(module = "erlang", name = "div", arity = 2, cost = 2)]
pub fn bif_div(a: Term, b: Term) -> Result<Term, Exception> {
    // div is integer-only; Float operands raise badarith.
    if !a.is_integer() || !b.is_integer() {
        return Err(Exception::badarith_no_interner());
    }
    // Division by zero check.
    let b_is_zero = matches!(b.view(), ReprView::Int(0))
        || matches!(b.view(), ReprView::BigInt(n) if *n == NumBigInt::ZERO);
    if b_is_zero {
        return Err(Exception::badarith_no_interner());
    }
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => match x.checked_div(y) {
            Some(q) => Ok(Term::from(q)),
            // i64::MIN / -1 overflows the i64 range; promote to BigInt.
            // BEAM does the same (erl_arith.c intdiv_2 promotes via mixed_div).
            None => Ok(Term::bigint(NumBigInt::from(x) / NumBigInt::from(y))),
        },
        _ => {
            let ai = as_bigint(&a).expect("is_integer checked above");
            let bi = as_bigint(&b).expect("is_integer checked above");
            Ok(Term::bigint(ai / bi))
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:rem/2
// ---------------------------------------------------------------------------

/// `erlang:rem/2` -- integer remainder; sign follows the dividend.
///
/// Raises `error:badarith` on: non-integer arguments, or B = 0.
/// Float operands raise `error:badarith` (rem is integer-only in OTP).
///
/// Sign-follows-dividend matches C's `%` operator (OTP's `signed_val(a) %
/// signed_val(b)` in `rem_2`) and Rust's `i64 %` and num_bigint `%`.
///
/// OTP source: `erl_arith.c` lines 108-120 (`rem_2`):
/// - Line 110: `if (BIF_ARG_2 == SMALL_ZERO) BIF_ERROR(BIF_P, BADARITH);`
/// - Line 117: `BIF_RET(make_small(signed_val(BIF_ARG_1) % signed_val(BIF_ARG_2)));`
#[dreamvm_bif_macro::bif(module = "erlang", name = "rem", arity = 2, cost = 2)]
pub fn bif_rem(a: Term, b: Term) -> Result<Term, Exception> {
    if !a.is_integer() || !b.is_integer() {
        return Err(Exception::badarith_no_interner());
    }
    let b_is_zero = matches!(b.view(), ReprView::Int(0))
        || matches!(b.view(), ReprView::BigInt(n) if *n == NumBigInt::ZERO);
    if b_is_zero {
        return Err(Exception::badarith_no_interner());
    }
    match (a.view(), b.view()) {
        (ReprView::Int(x), ReprView::Int(y)) => match x.checked_rem(y) {
            Some(r) => Ok(Term::from(r)),
            // i64::MIN % -1 overflows i64 internally even though the
            // mathematical result is 0. Promote to BigInt for the safe op.
            None => Ok(Term::bigint(NumBigInt::from(x) % NumBigInt::from(y))),
        },
        _ => {
            let ai = as_bigint(&a).expect("is_integer checked above");
            let bi = as_bigint(&b).expect("is_integer checked above");
            Ok(Term::bigint(ai % bi))
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:trunc/1
// ---------------------------------------------------------------------------

/// `erlang:trunc/1` -- truncate a number toward zero, returning an integer.
///
/// Integers (both small and big) pass through unchanged. Floats are
/// truncated: the fractional part is discarded, and the result is the
/// integer representation of the remaining magnitude with the sign of
/// the input. `trunc(3.7) -> 3`; `trunc(-3.7) -> -3`. Non-finite floats
/// (`infinity`, `NaN`) -- which DREAM does not currently produce since
/// the float arithmetic family raises `badarith` on non-finite results
/// -- and any non-number argument raise `error:badarg`.
///
/// `trunc/1` is allowed in guard tests; the BEAM compiler emits it via
/// `gc_bif1` (opcode 124) when used in a guard context, and as an
/// external call (opcode 70 / 124) at the body level. Both surfaces
/// reach the same `_inner` body through the BIF table.
///
/// OTP source: `erts/emulator/beam/erl_bif_misc.c` `trunc_1` -- small int
/// returns the arg, big int returns the arg, float is converted via
/// `double_to_integer` (which itself truncates toward zero by feeding
/// `f.fd` through `dsave_qd` then keeping the integer part), and any
/// other type raises `BADARG`. The C path also folds in a bignum-overflow
/// check; DREAM's `Term::bigint_or_int` plus `f64::trunc`-via-`as i64`
/// avoids the explicit check by routing values past `i64::MAX` through
/// the BigInt construction path.
/// `erlang:abs/1` -- absolute value.
///
/// Accepts integer (small or big) and float. Negative integers flip sign
/// (with bignum promotion so `abs(i64::MIN)` doesn't overflow); positive
/// integers pass through. Floats use `f64::abs`. Any other type is badarg.
///
/// OTP source: `erts/emulator/beam/erl_bif_misc.c::abs_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "abs", arity = 1, cost = 1)]
pub fn bif_abs(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(n) => {
            // Promote to BigInt on i64::MIN so `-i64::MIN` doesn't overflow.
            if n == i64::MIN {
                let big = num_bigint::BigInt::from(n);
                Ok(Term::bigint_or_int(-big))
            } else {
                Ok(Term::from(n.abs()))
            }
        }
        ReprView::BigInt(n) => {
            use num_traits::Signed;
            Ok(Term::bigint_or_int(n.abs()))
        }
        ReprView::Float(f) => Ok(Term::float(f.abs())),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erlang:ceil/1` -- round toward +infinity.
///
/// Integers pass through; floats use `f64::ceil` with the same
/// overflow-to-bignum promotion `trunc` uses; non-finite floats and
/// non-numbers raise badarg.
///
/// OTP source: `erts/emulator/beam/erl_bif_misc.c::ceil_1`.
/// Convert an already-rounded finite float to an integer `Term`, promoting to
/// a bignum when the value does not fit in an `i64`.
///
/// The upper-bound test is STRICT against 2^63: `i64::MAX` (2^63 - 1) is not
/// representable as `f64`, so `i64::MAX as f64` rounds UP to 2^63. A `v <=
/// i64::MAX as f64` check therefore wrongly accepts the float 2^63 and then
/// saturates `2^63 as i64` back to i64::MAX (2^63 - 1) -- the exact value
/// `round(9223372036854775807.0)` returned before this helper. `i64::MIN`
/// (-2^63) IS exactly representable, so the lower bound is a non-strict `>=`.
/// Within `[i64::MIN as f64, 2^63)` the `v as i64` cast is exact.
///
/// Shared by `ceil/1`, `floor/1`, `trunc/1`, and `round/1`; callers compute
/// the rounded value and must rule out non-finite floats first.
fn float_to_integer_term(v: f64) -> Result<Term, Exception> {
    // 2^63, exactly representable as f64; equals -(i64::MIN as f64).
    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
    if v >= i64::MIN as f64 && v < TWO_POW_63 {
        Ok(Term::from(v as i64))
    } else {
        let big = <num_bigint::BigInt as num_traits::FromPrimitive>::from_f64(v)
            .ok_or_else(Exception::badarg_no_interner)?;
        Ok(Term::bigint_or_int(big))
    }
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "ceil", arity = 1, cost = 2)]
pub fn bif_ceil(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Ok(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return Err(Exception::badarg_no_interner());
            }
            float_to_integer_term(f.ceil())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erlang:floor/1` -- round toward -infinity.
///
/// Integers pass through; floats use `f64::floor`; non-finite floats and
/// non-numbers raise badarg.
///
/// OTP source: `erts/emulator/beam/erl_bif_misc.c::floor_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "floor", arity = 1, cost = 2)]
pub fn bif_floor(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Ok(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return Err(Exception::badarg_no_interner());
            }
            float_to_integer_term(f.floor())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `erlang:float/1` -- numeric coercion to float.
///
/// Integers (small and big) promote to `f64`; floats pass through; anything
/// else raises `badarg`. A bignum that exceeds the finite `f64` range also
/// raises `badarg`; non-finite values never become observable terms.
///
/// OTP source: `erts/emulator/beam/erl_bif_guard.c::float_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "float", arity = 1, cost = 1)]
pub fn bif_float(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Float(_) => Ok(a),
        ReprView::Int(n) => Ok(Term::from(n as f64)),
        ReprView::BigInt(b) => {
            let f = bigint_to_f64(b).ok_or_else(Exception::badarg_no_interner)?;
            Ok(Term::from(f))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[dreamvm_bif_macro::bif(module = "erlang", name = "trunc", arity = 1, cost = 2)]
pub fn bif_trunc(a: Term) -> Result<Term, Exception> {
    match a.view() {
        // Integers (small and big) pass through.
        ReprView::Int(_) | ReprView::BigInt(_) => Ok(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                // OTP's double_to_integer asserts finite; the caller must
                // never reach here with a non-finite float because the
                // float-arith family raises badarith first. Mirror that
                // contract: a non-finite arg is a badarg, not a silent
                // overflow.
                return Err(Exception::badarg_no_interner());
            }
            // Stay in i64 if it fits; otherwise promote via BigInt so we
            // never silently saturate on an `as i64` cast of an out-of-range
            // float. See `float_to_integer_term` for the strict 2^63 bound.
            float_to_integer_term(f.trunc())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:round/1
// ---------------------------------------------------------------------------

/// `erlang:round/1` -- round to the nearest integer, ties away from zero.
///
/// Same surface as `bif_trunc` but with rounding instead of truncation.
/// Integers pass through; floats round via `f64::round` (which is
/// round-half-away-from-zero -- matches OTP's `erts_double_to_integer`
/// when called from `round_1` after the `rint` mode is set to "to
/// nearest, ties away from zero" by `fd_rint`). Non-finite floats and
/// non-numbers raise `badarg`.
///
/// Tie-breaking: `round(0.5) = 1`, `round(-0.5) = -1`, `round(1.5) = 2`
/// (away from zero, NOT banker's rounding which would give 0/0/2).
/// Rust's `f64::round` matches this convention (verified against
/// `f64::round` IEEE 754 specification and the OTP test suite).
///
/// OTP source: `erts/emulator/beam/erl_bif_misc.c::round_1` -- routes
/// to `double_to_integer(p, fd_rint(fp.fd))` where `fd_rint` sets the
/// hardware rounding mode to FE_TOWARDZERO + the half-away adjustment.
#[dreamvm_bif_macro::bif(module = "erlang", name = "round", arity = 1, cost = 2)]
pub fn bif_round(a: Term) -> Result<Term, Exception> {
    match a.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => Ok(a),
        ReprView::Float(f) => {
            if !f.is_finite() {
                return Err(Exception::badarg_no_interner());
            }
            float_to_integer_term(f.round())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn float_value(term: Term) -> f64 {
        match term.view() {
            ReprView::Float(value) => value,
            other => panic!("expected float, got {other:?}"),
        }
    }

    fn assert_badarith(result: Result<Term, Exception>) {
        let err = result.expect_err("operation must raise");
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarith"),
            "expected badarith, got {:?}",
            err.value
        );
    }

    #[test]
    fn round_at_two_pow_63_promotes_to_bignum() {
        // 9223372036854775807.0 parses to the f64 2^63 (i64::MAX is not
        // representable as f64; nearest is 2^63). round/trunc/ceil/floor must
        // promote to the bignum 9223372036854775808, NOT saturate to i64::MAX.
        // OTP 29.0.1: round(9223372036854775807.0) -> 9223372036854775808.
        let two_pow_63 = Term::from(9_223_372_036_854_775_808.0_f64);
        let expected = "9223372036854775808";
        for f in [
            bif_round_inner(two_pow_63.clone()),
            bif_trunc_inner(two_pow_63.clone()),
            bif_ceil_inner(two_pow_63.clone()),
            bif_floor_inner(two_pow_63.clone()),
        ] {
            let got = f.expect("must not raise");
            assert!(
                matches!(got.view(), ReprView::BigInt(b) if b.to_string() == expected),
                "expected bignum {expected}, got {:?}",
                got.view()
            );
        }
    }

    #[test]
    fn round_within_i64_range_stays_small() {
        // A mid-range value rounds half-away-from-zero and stays a small int.
        let got = bif_round_inner(Term::from(2.5_f64)).expect("must not raise");
        assert!(matches!(got.view(), ReprView::Int(3)));
        // A large-but-in-range value (< 2^63) is exact via the i64 path -- no
        // saturation. (Representation may be Int or BigInt depending on the
        // immediate-int width; assert the VALUE, not the repr.)
        let big_in_range = 9_000_000_000_000_000_000.0_f64; // < 2^63
        let got = bif_round_inner(Term::from(big_in_range)).expect("must not raise");
        assert_eq!(got, Term::from(9_000_000_000_000_000_000_i64));
    }

    #[test]
    fn float_division_returns_float_for_integer_inputs() {
        let result = bif_float_div_inner(Term::from(7i64), Term::from(2i64)).unwrap();
        assert_eq!(float_value(result), 3.5);

        let result = bif_float_div_inner(Term::from(6i64), Term::from(3i64)).unwrap();
        assert_eq!(float_value(result), 2.0);
    }

    #[test]
    fn float_division_raises_badarith_on_zero_and_non_numbers() {
        assert_badarith(bif_float_div_inner(Term::from(1i64), Term::from(0i64)));
        assert_badarith(bif_float_div_inner(Term::from(1.0f64), Term::from(0.0f64)));
        assert_badarith(bif_float_div_inner(Term::nil(), Term::from(1i64)));
    }

    #[test]
    fn float_division_rejects_out_of_range_bignums_before_dividing() {
        let huge = Term::bigint(num_bigint::BigInt::from(1u64) << 2000u32);
        assert_badarith(bif_float_div_inner(huge.clone(), Term::from(2i64)));
        assert_badarith(bif_float_div_inner(Term::from(1i64), huge));
    }

    #[test]
    fn float_rejects_bignums_outside_the_finite_range() {
        let huge = num_bigint::BigInt::from(1u64) << 2000u32;
        for value in [huge.clone(), -huge] {
            let err = bif_float_inner(Term::bigint(value)).expect_err("overflow must raise badarg");
            assert!(
                matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
                "expected badarg, got {:?}",
                err.value,
            );
        }
    }

    #[test]
    fn float_bignum_matches_otp_limb_rounding_bits() {
        // OTP 29's target-word limb walk rounds this one ULP below a direct,
        // correctly-rounded conversion of the complete mathematical integer.
        let one = num_bigint::BigInt::from(1u8);
        let value = (&one << 116) + (&one << 63) + &one;
        let converted = bif_float_inner(Term::bigint(value)).expect("value is finite");
        assert_eq!(float_value(converted).to_bits(), 0x4730_0000_0000_0000);
    }
}
