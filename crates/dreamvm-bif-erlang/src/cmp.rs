//! Comparison BIFs: `==/2`, `=:=/2`, `</2`, `>/2`, `=</2`, `>=/2`, `/=/2`, `=/=/2`.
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

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// Reduction cost for comparison BIFs.
///
/// At v0.2 this is supplied via `#[bif(cost = 1)]`.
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
/// which has the same rounding.
///
/// OTP source: `erts/emulator/beam/utils.c`, `eq` function.
#[inline]
fn beam_eq(a: &Term, b: &Term) -> bool {
    match (&a.0, &b.0) {
        (Repr::Int(x), Repr::Float(y)) => (*x as f64) == *y,
        (Repr::Float(x), Repr::Int(y)) => *x == (*y as f64),
        _ => a == b,
    }
}

/// Return the atom `true` or `false` as a `Term`, without an interner.
///
/// Uses OnceLock-cached atoms. The `Term::atom` constructor packs the atom
/// at index 0 (documented foot-gun; see `dreamvm-term` scope doc), which is
/// safe for BIF-internal exception reason atoms that are never indexed.
#[inline]
fn bool_term(v: bool) -> Term {
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    if v {
        let atom = TRUE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"true").expect("true is a valid ASCII atom")
            })
            .clone();
        Term::atom(atom)
    } else {
        let atom = FALSE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"false").expect("false is a valid ASCII atom")
            })
            .clone();
        Term::atom(atom)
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
#[dreamvm_bif_macro::bif(module = "erlang", name = "==", arity = 2, cost = 1)]
pub fn bif_eq(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(beam_eq(&a, &b)))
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
#[dreamvm_bif_macro::bif(module = "erlang", name = "=:=", arity = 2, cost = 1)]
pub fn bif_exact_eq(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a == b))
}

// ---------------------------------------------------------------------------
// erlang:/=/2
// ---------------------------------------------------------------------------

/// `erlang:/=/2` -- structural inequality (inverse of `==`).
///
/// `1 /= 1.0` is `false`; `1 /= 2` is `true`.
///
/// OTP source: `erl_bif_op.c` (snot_2, which calls `eq` and negates).
#[dreamvm_bif_macro::bif(module = "erlang", name = "/=", arity = 2, cost = 1)]
pub fn bif_ne(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(!beam_eq(&a, &b)))
}

// ---------------------------------------------------------------------------
// erlang:=/=/2
// ---------------------------------------------------------------------------

/// `erlang:=/=/2` -- exact inequality (inverse of `=:=`).
///
/// `1 =/= 1.0` is `true`; `1 =/= 1` is `false`.
///
/// OTP source: `erl_bif_op.c` (sneqeq_2, which calls `CMP_EQ` and negates).
#[dreamvm_bif_macro::bif(module = "erlang", name = "=/=", arity = 2, cost = 1)]
pub fn bif_exact_ne(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a != b))
}

// ---------------------------------------------------------------------------
// erlang:</2
// ---------------------------------------------------------------------------

/// `erlang:</2` -- less-than under BEAM total term ordering.
///
/// OTP source: `erl_bif_op.c` line 103 (`slt_2` calls `CMP_LT`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "<", arity = 2, cost = 1)]
pub fn bif_lt(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a < b))
}

// ---------------------------------------------------------------------------
// erlang:>/2
// ---------------------------------------------------------------------------

/// `erlang:>/2` -- greater-than under BEAM total term ordering.
///
/// OTP source: `erl_bif_op.c` line 93 (`sgt_2` calls `CMP_GT`).
#[dreamvm_bif_macro::bif(module = "erlang", name = ">", arity = 2, cost = 1)]
pub fn bif_gt(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a > b))
}

// ---------------------------------------------------------------------------
// erlang:=</2
// ---------------------------------------------------------------------------

/// `erlang:=</2` -- less-than-or-equal under BEAM total term ordering.
///
/// OTP source: `erl_bif_op.c` line 108 (`sle_2` calls `CMP_LE`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "=<", arity = 2, cost = 1)]
pub fn bif_lte(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a <= b))
}

// ---------------------------------------------------------------------------
// erlang:>=/2
// ---------------------------------------------------------------------------

/// `erlang:>=/2` -- greater-than-or-equal under BEAM total term ordering.
///
/// OTP source: `erl_bif_op.c` line 98 (`sge_2` calls `CMP_GE`).
#[dreamvm_bif_macro::bif(module = "erlang", name = ">=", arity = 2, cost = 1)]
pub fn bif_gte(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a >= b))
}
