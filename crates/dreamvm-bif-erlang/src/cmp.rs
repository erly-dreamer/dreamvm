//! Comparison BIFs: `==/2`, `=:=/2`, `</2`, `>/2`, `=</2`, `>=/2`.
//!
//! BEAM has two equality operators with different type coercion rules:
//!
//! - `=:=` (exact equality): same type AND same value; `1 =:= 1.0` is `false`.
//! - `==` (structural equality): numeric coercion; `1 == 1.0` is `true`.
//!
//! `dreamvm-term`'s `Eq` and `Ord` implement `=:=` and BEAM total term
//! ordering respectively, so the ordering BIFs (`<`, `>`, `=<`, `>=`) and
//! `=:=` delegate directly to `Term`'s `PartialOrd`/`PartialEq`.
//!
//! `==` requires a separate helper that checks numeric coercion; see
//! [`beam_eq`].
//!
//! ## OTP sources
//!
//! - `erts/emulator/beam/erl_bif_op.c` lines 93-131 (`sgt_2`, `sge_2`,
//!   `slt_2`, `sle_2`, `seq_2`, `seqeq_2`).
//! - `seq_2` (line 113): calls `eq(BIF_ARG_1, BIF_ARG_2)`, which is OTP's
//!   loose equality (coerces numerics). `seqeq_2` (line 118): calls
//!   `CMP_EQ(BIF_ARG_1, BIF_ARG_2)`, which is exact equality.
//! - Ordering BIFs use `CMP_GT`, `CMP_GE`, `CMP_LT`, `CMP_LE` which
//!   delegate to `erts_cmp` -- BEAM's total term ordering.

use dreamvm_error::{AtomInterner, Exception};
use dreamvm_term::{Repr, Term};

/// Reduction cost for comparison BIFs.
///
/// Matches the v0.1 hard-coded value in `docs/crates/dreamvm-bif-erlang.md`.
/// At v0.2 this becomes `#[bif(cost = 1)]`.
pub const CMP_COST: u32 = 1;

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Returns `true` under BEAM's `==` operator (loose equality with numeric
/// coercion).
///
/// BEAM's `==` coerces integers and floats: `1 == 1.0` is `true`. For all
/// other type pairs, it delegates to exact equality (`=:=`).
///
/// Implementation note: the cast `*x as f64` is lossy for large `i64`
/// values (integers outside `[-2^53, 2^53]` cannot be represented exactly
/// in `f64`). This is the same loss OTP accepts: OTP's `eq` in
/// `erts/emulator/beam/utils.c` compares `(double)small_val == float_val`,
/// which has the same rounding. The divergence is documented in the crate
/// scope doc under "Open questions / float coercion in ==/2".
///
/// OTP source: `erts/emulator/beam/utils.c`, `eq` function (called from
/// `seq_2` in `erl_bif_op.c` line 115). The `SMALL_FLOAT` comparison
/// branch coerces small integers to `f64` before comparing.
fn beam_eq(a: &Term, b: &Term) -> bool {
    match (&a.0, &b.0) {
        // Int vs Float: coerce Int to f64 and compare numerically.
        // OTP source: utils.c, `eq` SMALL_FLOAT branch.
        (Repr::Int(x), Repr::Float(y)) => (*x as f64) == *y,
        (Repr::Float(x), Repr::Int(y)) => *x == (*y as f64),
        // All other combinations: delegate to =:= (Term's Eq).
        _ => a == b,
    }
}

/// Intern the atom `true` or `false` and return as a `Term`.
#[inline]
fn bool_term(v: bool, interner: &dyn AtomInterner) -> Term {
    if v {
        Term(Repr::Atom(interner.intern("true")))
    } else {
        Term(Repr::Atom(interner.intern("false")))
    }
}

// ---------------------------------------------------------------------------
// erlang:==/2
// ---------------------------------------------------------------------------

/// `erlang:==/2` -- structural equality with numeric coercion.
///
/// `1 == 1.0` is `true`; `a == a` is `true` for all same-type equal values.
///
/// OTP source: `erl_bif_op.c` line 113 (`seq_2` calls `eq`).
pub fn bif_eq(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Ok(bool_term(beam_eq(&args[0], &args[1]), interner))
}

// ---------------------------------------------------------------------------
// erlang:=:=/2
// ---------------------------------------------------------------------------

/// `erlang:=:=/2` -- exact equality, no type coercion.
///
/// `1 =:= 1.0` is `false`; `1 =:= 1` is `true`.
///
/// Delegates to `Term`'s `PartialEq`, which implements `=:=` semantics.
///
/// OTP source: `erl_bif_op.c` line 118 (`seqeq_2` calls `CMP_EQ`).
pub fn bif_exact_eq(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Ok(bool_term(args[0] == args[1], interner))
}

// ---------------------------------------------------------------------------
// erlang:/=/2
// ---------------------------------------------------------------------------

/// `erlang:/=/2` -- structural inequality (inverse of `==`).
///
/// `1 /= 1.0` is `false`; `1 /= 2` is `true`.
///
/// OTP source: `erl_bif_op.c` (snot_2, which calls `eq` and negates).
pub fn bif_ne(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Ok(bool_term(!beam_eq(&args[0], &args[1]), interner))
}

// ---------------------------------------------------------------------------
// erlang:=/=/2
// ---------------------------------------------------------------------------

/// `erlang:=/=/2` -- exact inequality (inverse of `=:=`).
///
/// `1 =/= 1.0` is `true`; `1 =/= 1` is `false`.
///
/// OTP source: `erl_bif_op.c` (sneqeq_2, which calls `CMP_EQ` and negates).
pub fn bif_exact_ne(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Ok(bool_term(args[0] != args[1], interner))
}

// ---------------------------------------------------------------------------
// erlang:</2
// ---------------------------------------------------------------------------

/// `erlang:</2` -- less-than under BEAM total term ordering.
///
/// OTP source: `erl_bif_op.c` line 103 (`slt_2` calls `CMP_LT`).
pub fn bif_lt(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Ok(bool_term(args[0] < args[1], interner))
}

// ---------------------------------------------------------------------------
// erlang:>/2
// ---------------------------------------------------------------------------

/// `erlang:>/2` -- greater-than under BEAM total term ordering.
///
/// OTP source: `erl_bif_op.c` line 93 (`sgt_2` calls `CMP_GT`).
pub fn bif_gt(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Ok(bool_term(args[0] > args[1], interner))
}

// ---------------------------------------------------------------------------
// erlang:=</2
// ---------------------------------------------------------------------------

/// `erlang:=</2` -- less-than-or-equal under BEAM total term ordering.
///
/// OTP source: `erl_bif_op.c` line 108 (`sle_2` calls `CMP_LE`).
pub fn bif_lte(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Ok(bool_term(args[0] <= args[1], interner))
}

// ---------------------------------------------------------------------------
// erlang:>=/2
// ---------------------------------------------------------------------------

/// `erlang:>=/2` -- greater-than-or-equal under BEAM total term ordering.
///
/// OTP source: `erl_bif_op.c` line 98 (`sge_2` calls `CMP_GE`).
pub fn bif_gte(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Ok(bool_term(args[0] >= args[1], interner))
}
