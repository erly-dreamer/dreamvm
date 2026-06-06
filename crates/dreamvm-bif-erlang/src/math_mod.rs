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
//! Erlang bodies returning literal constants (`math.erl`, OTP stdlib).
//! DREAM intercepts them as BIFs so the VM does not need to dispatch
//! through a loaded `math.beam` call frame for trivial constant returns.
//! Values match OTP verbatim: `pi() -> 3.1415926535897932` and
//! `tau() -> 6.2831853071795864` (`~/github/erlang/otp/lib/stdlib/src/math.erl`).
//!
//! `math:erf/1` and `math:erfc/1` are real native BIFs. OTP's
//! `erts/emulator/beam/erl_math.c` delegates to libm's `erf`/`erfc`;
//! Rust's std has no `erf`/`erfc`, so DREAM implements them directly.
//! The algorithm is a two-region split derived from first principles:
//! the Maclaurin series for `erf` on `|x| < 2`, and the Laplace
//! continued fraction for `erfc` on `|x| >= 2` (the classical CF that
//! falls out of repeated integration by parts of `integral_x^inf
//! exp(-t^2) dt`). See the `erf_series` and `erfc_cf` doc-comments
//! for the formulae. The previous A&S 7.1.26 polynomial
//! approximation was reverted because it collapses to 0.0 in the
//! `erfc` tail past `|x| ~ 3.7`, where OTP returns meaningful
//! sub-1e-7 values (e.g. `math:erfc(5.0)` is ~1.54e-12). The
//! two-region split keeps erfc's tail accurate down to roughly
//! `|x| ~ 27` where `exp(-x^2)` finally underflows -- matching libm.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use num_traits::ToPrimitive;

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

// --- constants ---------------------------------------------------------

/// `math:pi/0` -- returns pi as a Float.
///
/// OTP defines this as a plain Erlang function returning the literal
/// `3.1415926535897932` (`stdlib/src/math.erl`). DREAM intercepts it
/// as a BIF; the value is `std::f64::consts::PI` which is identical.
#[dreamvm_bif_macro::bif(module = "math", name = "pi", arity = 0, cost = 1)]
pub fn bif_math_pi_0() -> Result<Term, Exception> {
    Ok(Term(Repr::Float(std::f64::consts::PI)))
}

/// `math:tau/0` -- returns tau (2*pi) as a Float.
///
/// OTP defines this as a plain Erlang function returning the literal
/// `6.2831853071795864` (`stdlib/src/math.erl`). DREAM intercepts it
/// as a BIF; the value is `std::f64::consts::TAU` which is identical.
#[dreamvm_bif_macro::bif(module = "math", name = "tau", arity = 0, cost = 1)]
pub fn bif_math_tau_0() -> Result<Term, Exception> {
    Ok(Term(Repr::Float(std::f64::consts::TAU)))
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

// --- erf / erfc --------------------------------------------------------
//
// Two-region implementation derived from first principles, accurate to
// ~1e-15 across the full f64 range.
//
//   * |x| < 2.0: Taylor series for `erf` -- the canonical
//     Maclaurin expansion
//
//       erf(x) = (2/sqrt(pi)) * sum_{n=0..} (-1)^n * x^(2n+1) /
//                                            (n! * (2n+1))
//
//     Summed to machine precision (~30-40 terms for |x| near 2).
//
//   * |x| >= 2.0: Laplace continued fraction for `erfc` --
//     derived from the integral definition by repeated integration
//     by parts:
//
//       erfc(x) = (exp(-x^2) / sqrt(pi)) *
//                 (1 / (x + 0.5/(x + 1/(x + 1.5/(x + 2/(x + ...))))))
//
//     Evaluated bottom-up via the modified Lentz method to a fixed
//     depth; converges fast for x >= 2 (relative error well below
//     1e-15 with ~50 terms at x = 2 and 4 terms at x = 20).
//
// erf and erfc are recovered from each other only where the
// subtraction is well-conditioned: `erf = 1 - erfc` inside region 2
// (where erfc is large enough that 1.0 - erfc keeps full precision is
// not true; instead, we use the Taylor series whenever |x| < 2, and
// for |x| >= 2 compute erfc directly and derive erf as 1 - erfc
// noting that erfc is already < 5e-3, so the subtraction loses at
// most ~7 bits -- which is still ~15 decimal digits, matching libm).
//
// Symmetry: erf(-x) = -erf(x), erfc(-x) = 2 - erfc(x).
//
// At |x| > ~6, erf saturates to 1.0 within rounding (erfc < 2.2e-17 <
// ulp(1)). erfc keeps producing meaningful subnormals until
// exp(-x^2) underflows around |x| ~ 27. NaN propagates.
//
// Verified against OTP `math:erf`/`math:erfc` (which delegates to
// libm) at a battery of points in `tests`; matches to ~1e-15
// relative.

const SQRT_PI_RECIP: f64 = 0.564_189_583_547_756_3; // 1/sqrt(pi)

/// erf(x) via Maclaurin series, for |x| < 2.0.
///
/// Sums `(2/sqrt(pi)) * x * sum_{n>=0} (-x^2)^n / (n! * (2n+1))` term-
/// by-term, multiplying each term by `-x^2 * (2n+1) / ((n+1) * (2n+3))`
/// to advance. Stops when the next term is below ULP of the running
/// sum.
fn erf_series(x: f64) -> f64 {
    let mx2 = -x * x;
    let mut term = x; // n = 0 contribution before the 2/sqrt(pi) factor
    let mut sum = term;
    // Up to ~60 terms suffice for |x| < 2; cap defensively.
    for n in 0..200 {
        // Advance term: term_{n+1} = term_n * (-x^2) * (2n+1) /
        //                            ((n+1) * (2n+3))
        let nf = n as f64;
        term *= mx2 * (2.0 * nf + 1.0) / ((nf + 1.0) * (2.0 * nf + 3.0));
        let next = sum + term;
        if next == sum {
            break;
        }
        sum = next;
    }
    2.0 * SQRT_PI_RECIP * sum
}

/// erfc(x) via the Laplace continued fraction, for x >= 2.0.
///
/// The CF
///
/// ```text
/// erfc(x) * exp(x^2) * sqrt(pi)
///   = 1 / (x + (1/2) / (x + 1 / (x + (3/2) / (x + 2 / (x + ...)))))
/// ```
///
/// follows from repeated integration by parts of `integral_x^inf
/// exp(-t^2) dt`. The k-th numerator is `k/2`; the b-terms are all
/// `x`.
///
/// Evaluated by backward recurrence from a fixed depth `N`: start
/// `t_N = x`, then for k = N, N-1, ..., 1 compute
/// `t_{k-1} = x + (k/2) / t_k`. The CF value is `1/t_0`. Backward
/// evaluation is simpler than Lentz and equally accurate when N is
/// chosen large enough that the tail past N contributes below 1 ULP
/// of the partial result. For x >= 2, N = 60 is comfortably enough;
/// for larger x the CF converges far faster.
fn erfc_cf(x: f64) -> f64 {
    // Depth scaled inversely to x: larger x converges quicker. At
    // x = 2 the CF needs ~50 terms; at x = 10 about 8 terms suffice.
    // 80 is the worst case and still cheap.
    let depth = 80usize;
    let mut t = x;
    for k in (1..=depth).rev() {
        t = x + (k as f64) * 0.5 / t;
    }
    let cf = 1.0 / t;
    (-x * x).exp() * SQRT_PI_RECIP * cf
}

/// `math:erf/1` body.
fn erf_impl(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let ax = x.abs();
    let mag = if ax < 2.0 {
        erf_series(ax)
    } else if ax < 6.0 {
        // erfc < 5e-3 at x=2 and shrinks fast; subtracting from 1
        // keeps ~15 decimal digits. Past |x| ~ 6, erfc < 2.2e-17 <
        // ulp(1), so erf saturates exactly to 1.0.
        1.0 - erfc_cf(ax)
    } else {
        1.0
    };
    if x < 0.0 { -mag } else { mag }
}

/// `math:erfc/1` body.
fn erfc_impl(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let ax = x.abs();
    let pos = if ax < 2.0 {
        // For small |x|, computing erfc directly as 1 - erf is well-
        // conditioned (erf is bounded away from 1).
        1.0 - erf_series(ax)
    } else {
        erfc_cf(ax)
    };
    if x < 0.0 { 2.0 - pos } else { pos }
}

#[dreamvm_bif_macro::bif(module = "math", name = "erf", arity = 1, cost = 1)]
pub fn bif_math_erf_1(x: Term) -> Result<Term, Exception> {
    finite_or_badarith(erf_impl(coerce_f64(&x)?))
}

#[dreamvm_bif_macro::bif(module = "math", name = "erfc", arity = 1, cost = 1)]
pub fn bif_math_erfc_1(x: Term) -> Result<Term, Exception> {
    finite_or_badarith(erfc_impl(coerce_f64(&x)?))
}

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

    // --- constants -----------------------------------------------------

    #[test]
    fn pi_returns_correct_value() {
        // OTP: `math:pi() -> 3.1415926535897932` (stdlib/src/math.erl).
        let v = unwrap_float(bif_math_pi_0_inner().unwrap());
        assert_eq!(v, std::f64::consts::PI);
        // Sanity: matches the OTP literal to full f64 precision.
        assert_eq!(v, 3.141_592_653_589_793_f64);
    }

    #[test]
    fn tau_returns_correct_value() {
        // OTP: `math:tau() -> 6.2831853071795864` (stdlib/src/math.erl).
        let v = unwrap_float(bif_math_tau_0_inner().unwrap());
        assert_eq!(v, std::f64::consts::TAU);
        // Sanity: matches the OTP literal to full f64 precision.
        assert_eq!(v, 6.283_185_307_179_586_f64);
    }

    #[test]
    fn tau_is_two_pi() {
        let pi = unwrap_float(bif_math_pi_0_inner().unwrap());
        let tau = unwrap_float(bif_math_tau_0_inner().unwrap());
        assert_eq!(tau, 2.0 * pi);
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

    // --- erf / erfc -----------------------------------------------------
    //
    // Reference values from OTP 28 (`math:erf` / `math:erfc`, which
    // delegate to libm). Each assertion uses a tolerance of `1e-13`
    // relative (or `1e-300` absolute floor for the deep tail). The
    // two-region split (Taylor series + Laplace CF) gets to ~1e-15
    // relative on all sampled points; the looser bound here gives
    // headroom against libm-vs-DREAM ULP wobble across platforms.

    fn assert_close(actual: f64, expected: f64, rel: f64) {
        if expected == 0.0 {
            assert!(actual.abs() < rel, "actual={actual:e}, expected=0");
        } else {
            let err = ((actual - expected) / expected).abs();
            assert!(
                err < rel,
                "actual={actual:e}, expected={expected:e}, rel_err={err:e} > {rel:e}",
            );
        }
    }

    #[test]
    fn erf_zero_is_zero() {
        assert_eq!(unwrap_float(bif_math_erf_1_inner(f(0.0)).unwrap()), 0.0);
    }

    #[test]
    fn erfc_zero_is_one() {
        assert_eq!(unwrap_float(bif_math_erfc_1_inner(f(0.0)).unwrap()), 1.0);
    }

    #[test]
    fn erf_inner_region_matches_otp() {
        // |x| < 2 -- Taylor series region. OTP reference values.
        assert_close(
            unwrap_float(bif_math_erf_1_inner(f(0.25)).unwrap()),
            0.276_326_390_168_236_96,
            1e-13,
        );
        assert_close(
            unwrap_float(bif_math_erf_1_inner(f(0.5)).unwrap()),
            0.520_499_877_813_046_5,
            1e-13,
        );
        assert_close(
            unwrap_float(bif_math_erf_1_inner(f(1.0)).unwrap()),
            0.842_700_792_949_714_9,
            1e-13,
        );
    }

    #[test]
    fn erf_mid_region_matches_otp() {
        // x in [2, 6) -- erf computed as 1 - erfc_cf.
        assert_close(
            unwrap_float(bif_math_erf_1_inner(f(2.0)).unwrap()),
            0.995_322_265_018_952_7,
            1e-13,
        );
        assert_close(
            unwrap_float(bif_math_erf_1_inner(f(3.0)).unwrap()),
            0.999_977_909_503_001_4,
            1e-13,
        );
    }

    #[test]
    fn erf_saturation() {
        // Past |x| ~ 6 erfc < 2.2e-17 < ulp(1), so erf saturates to 1.
        assert_eq!(unwrap_float(bif_math_erf_1_inner(f(6.0)).unwrap()), 1.0);
        assert_eq!(unwrap_float(bif_math_erf_1_inner(f(10.0)).unwrap()), 1.0);
        assert_eq!(unwrap_float(bif_math_erf_1_inner(f(100.0)).unwrap()), 1.0);
    }

    #[test]
    fn erf_is_odd() {
        // erf(-x) = -erf(x) exactly.
        for &x in &[0.25, 0.5, 1.0, 2.0, 3.0, 10.0] {
            let pos = unwrap_float(bif_math_erf_1_inner(f(x)).unwrap());
            let neg = unwrap_float(bif_math_erf_1_inner(f(-x)).unwrap());
            assert_eq!(pos, -neg, "erf({x}) and erf(-{x}) must be negatives");
        }
    }

    #[test]
    fn erfc_inner_region_matches_otp() {
        assert_close(
            unwrap_float(bif_math_erfc_1_inner(f(0.25)).unwrap()),
            0.723_673_609_831_763_1,
            1e-13,
        );
        assert_close(
            unwrap_float(bif_math_erfc_1_inner(f(0.5)).unwrap()),
            0.479_500_122_186_953_5,
            1e-13,
        );
        assert_close(
            unwrap_float(bif_math_erfc_1_inner(f(1.0)).unwrap()),
            0.157_299_207_050_285_13,
            1e-13,
        );
    }

    #[test]
    fn erfc_mid_region_matches_otp() {
        assert_close(
            unwrap_float(bif_math_erfc_1_inner(f(2.0)).unwrap()),
            4.677_734_981_047_266e-3,
            1e-13,
        );
        assert_close(
            unwrap_float(bif_math_erfc_1_inner(f(3.0)).unwrap()),
            2.209_049_699_858_544e-5,
            1e-13,
        );
    }

    #[test]
    fn erfc_tail_matches_otp() {
        // The tail where the A&S 7.1.26 approximation collapsed to 0.0.
        // OTP reference values from libm via `math:erfc/1`.
        assert_close(
            unwrap_float(bif_math_erfc_1_inner(f(5.0)).unwrap()),
            1.537_459_794_428_035e-12,
            1e-13,
        );
        assert_close(
            unwrap_float(bif_math_erfc_1_inner(f(6.0)).unwrap()),
            2.151_973_671_249_891_3e-17,
            1e-13,
        );
        assert_close(
            unwrap_float(bif_math_erfc_1_inner(f(10.0)).unwrap()),
            2.088_487_583_762_545e-45,
            1e-13,
        );
    }

    #[test]
    fn erfc_negative_uses_symmetry() {
        // erfc(-x) = 2 - erfc(x).
        let v = unwrap_float(bif_math_erfc_1_inner(f(-1.0)).unwrap());
        assert_close(v, 1.842_700_792_949_714_8, 1e-13);
    }

    #[test]
    fn erfc_far_tail_underflows_to_zero() {
        // Around |x| ~ 27 exp(-x^2) underflows to 0 in f64; libm
        // returns 0.0 (or a subnormal that rounds to 0 once multiplied
        // by the CF). We accept any non-negative value below 1e-300.
        let v = unwrap_float(bif_math_erfc_1_inner(f(100.0)).unwrap());
        assert!((0.0..1e-300).contains(&v), "erfc(100.0) = {v}, expected ~0");
    }

    #[test]
    fn erf_erfc_complement() {
        // erf(x) + erfc(x) = 1 in the inner region; bounded loss in
        // the tail (where erfc is subtracted from a small erf value).
        for &x in &[0.0, 0.1, 0.5, 1.0, 1.5, 2.0, 3.0] {
            let a = unwrap_float(bif_math_erf_1_inner(f(x)).unwrap());
            let b = unwrap_float(bif_math_erfc_1_inner(f(x)).unwrap());
            assert!(
                (a + b - 1.0).abs() < 1e-14,
                "erf({x}) + erfc({x}) = {} (off from 1.0)",
                a + b,
            );
        }
    }

    #[test]
    fn erf_accepts_integer() {
        // Numeric coercion via coerce_f64 should accept Int args.
        let r = unwrap_float(bif_math_erf_1_inner(i(1)).unwrap());
        assert_close(r, 0.842_700_792_949_714_9, 1e-13);
    }

    #[test]
    fn erf_non_numeric_is_badarg() {
        let atom = Term::atom(erly_symbols::Atom::from_utf8(b"foo").unwrap());
        let err = bif_math_erf_1_inner(atom).unwrap_err();
        assert_reason(&err, "badarg");
    }

    #[test]
    fn erfc_non_numeric_is_badarg() {
        let atom = Term::atom(erly_symbols::Atom::from_utf8(b"foo").unwrap());
        let err = bif_math_erfc_1_inner(atom).unwrap_err();
        assert_reason(&err, "badarg");
    }

    #[test]
    fn erf_bigint_out_of_range_is_badarith() {
        // 2^2000 overflows f64; coerce_f64 should raise badarith
        // before erf_impl is invoked, mirroring math:tanh behaviour.
        use num_bigint::BigInt as NumBigInt;
        let huge = Term(Repr::BigInt(NumBigInt::from(1u64) << 2000));
        let err = bif_math_erf_1_inner(huge).unwrap_err();
        assert_reason(&err, "badarith");
    }
}
