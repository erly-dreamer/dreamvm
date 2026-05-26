//! Integer arithmetic BIFs: `+/2`, `-/2`, `*/2`, `div/2`, `rem/2`.
//!
//! All five raise `error:badarith` on non-integer arguments. `div/2` and
//! `rem/2` additionally raise `error:badarith` on division by zero, matching
//! OTP's `BADARITH` path in `erts/emulator/beam/erl_arith.c`.
//!
//! ## Overflow handling (v0.1)
//!
//! v0.1 ships `Int(i64)` only. On `i64` overflow, arithmetic BIFs raise
//! `error:badarith`. OTP silently promotes to bigint; the OTP-compatible
//! overflow semantics land when `dreamvm-term` adds `BigInt` at v0.2.
//!
//! ## Float handling (v0.1)
//!
//! `+/2` et al. raise `error:badarith` on float args. OTP promotes floats
//! through mixed arithmetic. The divergence is documented in the crate scope
//! doc; full float arithmetic lands at v0.2.
//!
//! ## OTP sources
//!
//! - `erts/emulator/beam/erl_arith.c`, lines 70-120 (`splus_2`, `sminus_2`,
//!   `stimes_2`, `intdiv_2`, `rem_2`).
//! - `intdiv_2` (line 95): checks `BIF_ARG_2 == SMALL_ZERO` before calling
//!   `erts_int_div`; raises `BADARITH` on zero denominator.
//! - `rem_2` (line 108): same zero-check pattern.
//! - Both `intdiv_2` and `rem_2` use `signed_val / signed_val` for small
//!   integers, which in C truncates toward zero -- matching Erlang's `div`
//!   semantics and Rust's `i64::checked_div`.

use dreamvm_error::{AtomInterner, Exception};
use dreamvm_term::{Repr, Term};

use crate::interner::DynInterner;

/// Reduction cost for arithmetic BIFs.
///
/// Matches the v0.1 hard-coded value in `docs/crates/dreamvm-bif-erlang.md`.
/// At v0.2 this becomes `#[bif(cost = 2)]`.
pub const ARITH_COST: u32 = 2;

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Extract the `i64` value from a `Term::Int`, or return `None`.
///
/// Added here rather than on `Term` because the scope doc chose to expose
/// `Term(pub Repr)`, making pattern matching the canonical access path.
/// This helper centralises the pattern to avoid duplication across BIF bodies.
#[inline]
fn as_int(t: &Term) -> Option<i64> {
    match &t.0 {
        Repr::Int(n) => Some(*n),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// erlang:+/2
// ---------------------------------------------------------------------------

/// `erlang:+/2` -- integer addition.
///
/// Returns `Term::Int(a + b)` for two integer operands. Raises
/// `error:badarith` on type mismatch or `i64` overflow.
///
/// OTP source: `erl_arith.c` line 70 (`splus_2` calls `erts_mixed_plus`).
/// v0.1 integer-only path: `is_both_small` branch in `erts_mixed_plus`.
/// Overflow: OTP promotes to bigint; v0.1 raises `error:badarith`.
pub fn bif_add(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    match (as_int(&args[0]), as_int(&args[1])) {
        (Some(a), Some(b)) => match a.checked_add(b) {
            Some(result) => Ok(Term::from(result)),
            None => Err(Exception::badarith(&DynInterner(interner))),
        },
        _ => Err(Exception::badarith(&DynInterner(interner))),
    }
}

// ---------------------------------------------------------------------------
// erlang:-/2
// ---------------------------------------------------------------------------

/// `erlang:-/2` -- integer subtraction.
///
/// Returns `Term::Int(a - b)` for two integer operands. Raises
/// `error:badarith` on type mismatch or `i64` overflow.
///
/// OTP source: `erl_arith.c` line 80 (`sminus_2` calls `erts_mixed_minus`).
/// Overflow: OTP promotes to bigint; v0.1 raises `error:badarith`.
pub fn bif_sub(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    match (as_int(&args[0]), as_int(&args[1])) {
        (Some(a), Some(b)) => match a.checked_sub(b) {
            Some(result) => Ok(Term::from(result)),
            None => Err(Exception::badarith(&DynInterner(interner))),
        },
        _ => Err(Exception::badarith(&DynInterner(interner))),
    }
}

// ---------------------------------------------------------------------------
// erlang:*/2
// ---------------------------------------------------------------------------

/// `erlang:*/2` -- integer multiplication.
///
/// Returns `Term::Int(a * b)` for two integer operands. Raises
/// `error:badarith` on type mismatch or `i64` overflow.
///
/// OTP source: `erl_arith.c` line 85 (`stimes_2` calls `erts_mixed_times`).
/// Overflow: OTP promotes to bigint; v0.1 raises `error:badarith`.
pub fn bif_mul(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    match (as_int(&args[0]), as_int(&args[1])) {
        (Some(a), Some(b)) => match a.checked_mul(b) {
            Some(result) => Ok(Term::from(result)),
            None => Err(Exception::badarith(&DynInterner(interner))),
        },
        _ => Err(Exception::badarith(&DynInterner(interner))),
    }
}

// ---------------------------------------------------------------------------
// erlang:div/2
// ---------------------------------------------------------------------------

/// `erlang:div/2` -- integer division, truncates toward zero.
///
/// Raises `error:badarith` on: non-integer arguments, or division by zero.
/// Truncation-toward-zero matches both C's integer division (used by OTP's
/// `signed_val(BIF_ARG_1) / signed_val(BIF_ARG_2)` in `intdiv_2`) and
/// Rust's `i64::checked_div`.
///
/// OTP source: `erl_arith.c` lines 95-106 (`intdiv_2`):
/// - Line 97: `if (BIF_ARG_2 == SMALL_ZERO) BIF_ERROR(BIF_P, BADARITH);`
/// - Line 100: `Sint ires = signed_val(BIF_ARG_1) / signed_val(BIF_ARG_2);`
pub fn bif_div(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    match (as_int(&args[0]), as_int(&args[1])) {
        (Some(_), Some(0)) => Err(Exception::badarith(&DynInterner(interner))),
        (Some(a), Some(b)) => Ok(Term::from(a / b)),
        _ => Err(Exception::badarith(&DynInterner(interner))),
    }
}

// ---------------------------------------------------------------------------
// erlang:rem/2
// ---------------------------------------------------------------------------

/// `erlang:rem/2` -- integer remainder; sign follows the dividend.
///
/// Raises `error:badarith` on: non-integer arguments, or B = 0.
/// Sign-follows-dividend matches C's `%` operator (used by OTP's
/// `signed_val(BIF_ARG_1) % signed_val(BIF_ARG_2)` in `rem_2`) and
/// Rust's `i64 %`.
///
/// OTP source: `erl_arith.c` lines 108-120 (`rem_2`):
/// - Line 110: `if (BIF_ARG_2 == SMALL_ZERO) BIF_ERROR(BIF_P, BADARITH);`
/// - Line 117: `BIF_RET(make_small(signed_val(BIF_ARG_1) % signed_val(BIF_ARG_2)));`
///
/// OTP comment (line 114-116): "Is this really correct? Isn't there a
/// difference between remainder and modulo that is not defined in C?"
/// In Erlang `rem` is defined as sign-follows-dividend (C/Rust `%`).
pub fn bif_rem(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    match (as_int(&args[0]), as_int(&args[1])) {
        (Some(_), Some(0)) => Err(Exception::badarith(&DynInterner(interner))),
        (Some(a), Some(b)) => Ok(Term::from(a % b)),
        _ => Err(Exception::badarith(&DynInterner(interner))),
    }
}
