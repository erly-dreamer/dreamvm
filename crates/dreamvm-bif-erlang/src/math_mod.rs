//! `math:` module BIFs.
//!
//! OTP ships `math.erl` as a NIF module: every entry resolves to
//! `erlang:nif_error(undef)` in the loaded `.beam`, and the real bodies
//! live in `erts/emulator/beam/erl_math.c`. DREAM owns the BIF surface
//! directly.
//!
//! ## Semantics
//!
//! Each math BIF accepts `Int`, `BigInt`, or `Float`; anything else raises
//! `badarg`. The argument is coerced to `f64`; BigInts that exceed the
//! `f64` range (~`|n| > 2^1023`) cannot be represented as a finite double
//! and raise `badarith` immediately, mirroring OTP's `big_to_double`
//! returning `-1` and the BIF jumping to its `badarith:` label
//! (`erl_math.c::math_call_1`). After the math function runs, a
//! non-finite result (NaN or +/-inf) raises `badarith` per
//! `ERTS_FP_ERROR_THOROUGH`. `acos`/`asin` rely on this NaN-result check
//! to surface domain errors (OTP additionally guards on `errno != 0`
//! via `math_call_errno_1`; for Rust's `f64::asin`/`acos` the
//! NaN-in-result path catches every out-of-domain input, so the
//! observable behaviour matches).
//!
//! `math:pi/0` and `math:tau/0` are not NIFs in OTP -- they have real
//! Erlang bodies returning literal constants. They are not intercepted
//! here; the loaded `math.beam` runs them directly.
//!
//! `math:erf/1` and `math:erfc/1` are deliberately NOT registered. A
//! correct implementation needs Chebyshev-rational approximations with
//! a tail-friendly form to avoid catastrophic cancellation in
//! `1 - erf(x)` at `|x| > ~4`; no v0.5 boot path consumes them, and a
//! lossy A&S 7.1.26 approximation is worse than no answer (silently
//! wrong at the tail). When a real consumer surfaces, land a
//! reference-accurate implementation (Cody 1969 / Numerical Recipes
//! `erfcc` style). Today, calling `math:erf(_)` falls through to the
//! loaded `math.beam` body's `erlang:nif_error(undef)` and raises
//! `error:undef` -- the same observable behaviour an OTP system would
//! exhibit if the math NIF were unavailable.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use num_traits::ToPrimitive;

/// Reduction cost for math BIFs.
pub const MATH_COST: u32 = 1;

/// Coerce a numeric Term to `f64`, returning `badarg` on non-numbers and
/// `badarith` on BigInts that exceed the `f64` range.
///
/// OTP's `big_to_double` (big.c) returns -1 when the converted double is
/// non-finite (BigInt of magnitude > ~2^1023), and `math_call_1` /
/// `math_call_2` (erl_math.c) jumps straight to its `badarith:` label --
/// the math function is never called on the out-of-range value. We
/// mirror that here: if `num_bigint::BigInt::to_f64` returns a
/// non-finite double, the BIF raises `badarith` before invoking the
/// math function (so e.g. `math:tanh(2^2000)` raises rather than
/// returning `1.0`, matching OTP).
#[inline]
fn coerce_f64(t: &Term) -> Result<f64, Exception> {
    match &t.0 {
        Repr::Float(f) => Ok(*f),
        Repr::Int(i) => Ok(*i as f64),
        Repr::BigInt(n) => {
            // num_bigint's to_f64 returns Some(+/-inf) on overflow
            // (never None), so the .unwrap_or is unreachable; we
            // bounce on the non-finite check below either way.
            let d = n.to_f64().unwrap_or(f64::NAN);
            if d.is_finite() {
                Ok(d)
            } else {
                Err(Exception::badarith_no_interner())
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Map a math result to a Float Term, raising `badarith` if non-finite.
///
/// OTP's `ERTS_FP_ERROR_THOROUGH` macro raises `badarith` when the result
/// is NaN or +/-inf; we mirror that with `f64::is_finite`.
#[inline]
fn finite_or_badarith(r: f64) -> Result<Term, Exception> {
    if r.is_finite() {
        Ok(Term(Repr::Float(r)))
    } else {
        Err(Exception::badarith_no_interner())
    }
}

#[inline]
fn unary(t: Term, f: fn(f64) -> f64) -> Result<Term, Exception> {
    finite_or_badarith(f(coerce_f64(&t)?))
}

#[inline]
fn binary(a: Term, b: Term, f: fn(f64, f64) -> f64) -> Result<Term, Exception> {
    finite_or_badarith(f(coerce_f64(&a)?, coerce_f64(&b)?))
}

// --- trig --------------------------------------------------------------

#[dreamvm_bif_macro::bif(module = "math", name = "sin", arity = 1, cost = 1)]
pub fn bif_math_sin_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::sin)
}

#[dreamvm_bif_macro::bif(module = "math", name = "cos", arity = 1, cost = 1)]
pub fn bif_math_cos_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::cos)
}

#[dreamvm_bif_macro::bif(module = "math", name = "tan", arity = 1, cost = 1)]
pub fn bif_math_tan_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::tan)
}

#[dreamvm_bif_macro::bif(module = "math", name = "asin", arity = 1, cost = 1)]
pub fn bif_math_asin_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::asin)
}

#[dreamvm_bif_macro::bif(module = "math", name = "acos", arity = 1, cost = 1)]
pub fn bif_math_acos_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::acos)
}

#[dreamvm_bif_macro::bif(module = "math", name = "atan", arity = 1, cost = 1)]
pub fn bif_math_atan_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::atan)
}

#[dreamvm_bif_macro::bif(module = "math", name = "atan2", arity = 2, cost = 1)]
pub fn bif_math_atan2_2(y: Term, x: Term) -> Result<Term, Exception> {
    binary(y, x, f64::atan2)
}

// --- hyperbolic --------------------------------------------------------

#[dreamvm_bif_macro::bif(module = "math", name = "sinh", arity = 1, cost = 1)]
pub fn bif_math_sinh_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::sinh)
}

#[dreamvm_bif_macro::bif(module = "math", name = "cosh", arity = 1, cost = 1)]
pub fn bif_math_cosh_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::cosh)
}

#[dreamvm_bif_macro::bif(module = "math", name = "tanh", arity = 1, cost = 1)]
pub fn bif_math_tanh_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::tanh)
}

#[dreamvm_bif_macro::bif(module = "math", name = "asinh", arity = 1, cost = 1)]
pub fn bif_math_asinh_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::asinh)
}

#[dreamvm_bif_macro::bif(module = "math", name = "acosh", arity = 1, cost = 1)]
pub fn bif_math_acosh_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::acosh)
}

#[dreamvm_bif_macro::bif(module = "math", name = "atanh", arity = 1, cost = 1)]
pub fn bif_math_atanh_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::atanh)
}

// --- exp / log ---------------------------------------------------------

#[dreamvm_bif_macro::bif(module = "math", name = "exp", arity = 1, cost = 1)]
pub fn bif_math_exp_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::exp)
}

#[dreamvm_bif_macro::bif(module = "math", name = "log", arity = 1, cost = 1)]
pub fn bif_math_log_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::ln)
}

#[dreamvm_bif_macro::bif(module = "math", name = "log2", arity = 1, cost = 1)]
pub fn bif_math_log2_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::log2)
}

#[dreamvm_bif_macro::bif(module = "math", name = "log10", arity = 1, cost = 1)]
pub fn bif_math_log10_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::log10)
}

// --- power / root ------------------------------------------------------

#[dreamvm_bif_macro::bif(module = "math", name = "pow", arity = 2, cost = 1)]
pub fn bif_math_pow_2(x: Term, n: Term) -> Result<Term, Exception> {
    binary(x, n, f64::powf)
}

#[dreamvm_bif_macro::bif(module = "math", name = "sqrt", arity = 1, cost = 1)]
pub fn bif_math_sqrt_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::sqrt)
}

// `math:erf/1` and `math:erfc/1` intentionally not registered -- see the
// module doc-comment. The loaded `math.beam` body's
// `erlang:nif_error(undef)` raises `error:undef`, which is the right
// observable answer until a real consumer surfaces and a
// reference-accurate implementation lands.

// --- rounding ----------------------------------------------------------

#[dreamvm_bif_macro::bif(module = "math", name = "ceil", arity = 1, cost = 1)]
pub fn bif_math_ceil_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::ceil)
}

#[dreamvm_bif_macro::bif(module = "math", name = "floor", arity = 1, cost = 1)]
pub fn bif_math_floor_1(x: Term) -> Result<Term, Exception> {
    unary(x, f64::floor)
}

#[dreamvm_bif_macro::bif(module = "math", name = "fmod", arity = 2, cost = 1)]
pub fn bif_math_fmod_2(x: Term, y: Term) -> Result<Term, Exception> {
    // Rust's `%` on f64 is fmod-equivalent (truncated division remainder).
    binary(x, y, |a, b| a % b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(x: f64) -> Term {
        Term(Repr::Float(x))
    }
    fn i(x: i64) -> Term {
        Term(Repr::Int(x))
    }

    fn unwrap_float(t: Term) -> f64 {
        match t.into_repr() {
            Repr::Float(f) => f,
            other => panic!("expected Float, got {other:?}"),
        }
    }

    fn assert_reason(exc: &Exception, expected: &str) {
        match &exc.value.0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), expected, "wrong exception reason atom"),
            other => panic!("expected atom reason, got {other:?}"),
        }
    }

    #[test]
    fn sin_cos_tan_basic() {
        assert_eq!(unwrap_float(bif_math_sin_1_inner(f(0.0)).unwrap()), 0.0);
        assert_eq!(unwrap_float(bif_math_cos_1_inner(f(0.0)).unwrap()), 1.0);
        assert_eq!(unwrap_float(bif_math_tan_1_inner(f(0.0)).unwrap()), 0.0);
    }

    #[test]
    fn sqrt_pow_log() {
        assert_eq!(unwrap_float(bif_math_sqrt_1_inner(i(4)).unwrap()), 2.0);
        assert_eq!(
            unwrap_float(bif_math_pow_2_inner(i(2), i(8)).unwrap()),
            256.0
        );
        assert_eq!(
            unwrap_float(bif_math_log_1_inner(f(std::f64::consts::E)).unwrap()),
            1.0
        );
    }

    #[test]
    fn log2_log10() {
        assert_eq!(unwrap_float(bif_math_log2_1_inner(f(8.0)).unwrap()), 3.0);
        assert_eq!(
            unwrap_float(bif_math_log10_1_inner(f(1000.0)).unwrap()),
            3.0
        );
    }

    #[test]
    fn ceil_floor_fmod() {
        assert_eq!(unwrap_float(bif_math_ceil_1_inner(f(7.5)).unwrap()), 8.0);
        assert_eq!(unwrap_float(bif_math_floor_1_inner(f(9.1)).unwrap()), 9.0);
        assert_eq!(
            unwrap_float(bif_math_fmod_2_inner(f(10.5), f(8.0)).unwrap()),
            2.5
        );
    }

    #[test]
    fn atan2_quadrants() {
        let r = unwrap_float(bif_math_atan2_2_inner(f(0.0), f(-10.0)).unwrap());
        assert!((r - std::f64::consts::PI).abs() < 1e-12);
    }

    #[test]
    fn hyperbolic_round_trip() {
        let v = 0.5;
        let asinh = unwrap_float(bif_math_asinh_1_inner(f(v)).unwrap());
        let back = unwrap_float(bif_math_sinh_1_inner(f(asinh)).unwrap());
        assert!((back - v).abs() < 1e-12);
    }

    #[test]
    fn acos_out_of_domain_is_badarith() {
        // acos(2.0) is NaN -- maps to badarith per OTP.
        let err = bif_math_acos_1_inner(f(2.0)).unwrap_err();
        assert_reason(&err, "badarith");
    }

    #[test]
    fn log_zero_is_badarith() {
        let err = bif_math_log_1_inner(f(0.0)).unwrap_err();
        assert_reason(&err, "badarith");
    }

    #[test]
    fn log_negative_is_badarith() {
        let err = bif_math_log_1_inner(f(-1.0)).unwrap_err();
        assert_reason(&err, "badarith");
    }

    #[test]
    fn sqrt_negative_is_badarith() {
        let err = bif_math_sqrt_1_inner(f(-4.0)).unwrap_err();
        assert_reason(&err, "badarith");
    }

    #[test]
    fn non_numeric_is_badarg() {
        let atom = Term::atom(erly_symbols::Atom::from_utf8(b"foo").unwrap());
        let err = bif_math_sin_1_inner(atom).unwrap_err();
        assert_reason(&err, "badarg");
    }

    #[test]
    fn bigint_in_range_works() {
        // 2^60 fits comfortably in f64. log(2^60) ~= 41.589.
        use num_bigint::BigInt as NumBigInt;
        let big = Term(Repr::BigInt(NumBigInt::from(1u64) << 60));
        let r = unwrap_float(bif_math_log_1_inner(big).unwrap());
        assert!((r - 60.0 * std::f64::consts::LN_2).abs() < 1e-10);
    }

    #[test]
    fn bigint_out_of_range_is_badarith() {
        // 2^2000 exceeds f64 range (max ~2^1023). Should badarith before
        // the math function is invoked, mirroring OTP's big_to_double
        // returning -1.
        use num_bigint::BigInt as NumBigInt;
        let huge = Term(Repr::BigInt(NumBigInt::from(1u64) << 2000));
        let err = bif_math_tanh_1_inner(huge).unwrap_err();
        assert_reason(&err, "badarith");
    }

    #[test]
    fn atan2_zero_zero_is_zero() {
        // OTP's atan2(0.0, 0.0) returns 0.0 (finite, no exception).
        let r = unwrap_float(bif_math_atan2_2_inner(f(0.0), f(0.0)).unwrap());
        assert_eq!(r, 0.0);
    }
}
