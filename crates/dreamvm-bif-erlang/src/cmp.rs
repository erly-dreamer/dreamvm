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
//!   delegate to `erts_cmp(a, b, 0, 0)` -- ARITHMETIC comparison
//!   (`exact == 0`), NOT the exact total term order. The difference is
//!   observable only on numerically-equal integer/float pairs: `1 < 1.0`
//!   is `false` because they compare equal arithmetically, whereas the
//!   exact order (`erts_cmp_compound(.., 1, ..)`, used by maps /
//!   `term_to_binary` / sort keys) applies an integer-before-float
//!   tie-break. DREAM routes these BIFs through `Term::cmp_arith`.

use std::cmp::Ordering;
use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Returns `true` under BEAM's `==` operator (loose equality with numeric
/// coercion).
///
/// BEAM's `==` coerces integers and floats: `1 == 1.0` is `true`.
/// It also coerces `BigInt == Int` numerically: `BigInt(10) == Int(10)` is
/// `true` under `==`, even though `BigInt(10) =:= Int(10)` is `false`.
/// For all other type pairs it delegates to exact equality (`=:=`).
///
/// Delegates to [`Term::cmp_equiv_eq`], the canonical OTP `==` helper in
/// `dreamvm-term`. That helper does EXACT integer-vs-float comparison via
/// `compare_i64_to_float` / `compare_bigint_to_float` -- no `as f64`
/// precision loss. A prior hand-rolled version here used lossy `(*x as f64)`
/// for the `Int`/`Float` arm, which made
/// `9007199254740993 == 9007199254740992.0` return `true` (DREAM) where OTP
/// 28.3 returns `false`. Routing through `cmp_equiv_eq` keeps `erlang:==/2`,
/// `erlang:/=/2`, and the ETS `==` match-spec guard on a single OTP-exact
/// comparator.
///
/// OTP source: `erts/emulator/beam/utils.c`, `eq` -> `cmp_eq` -> `erts_cmp`,
/// which converts the float to a bignum (`double_to_big` / `big_comp`) for
/// the integer-vs-float cases rather than truncating the integer to a double.
#[inline]
fn beam_eq(a: &Term, b: &Term) -> bool {
    a.cmp_equiv_eq(b)
}

/// Return the atom `true` or `false` as a `Term`, without an interner.
///
/// Uses OnceLock-cached atoms. The `Term::atom` constructor packs the atom
/// at index 0 (documented foot-gun; see `dreamvm-term` scope doc), which is
/// safe for BIF-internal exception reason atoms that are never indexed.
#[inline]
pub(crate) fn bool_term(v: bool) -> Term {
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

/// `erlang:</2` -- less-than under arithmetic comparison (`exact == 0`).
///
/// `1 < 1.0` is `false` (numerically equal). OTP source: `erl_bif_op.c`
/// `slt_2` calls `CMP_LT` -> `erts_cmp(a, b, 0, 0)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "<", arity = 2, cost = 1)]
pub fn bif_lt(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a.cmp_arith(&b) == Ordering::Less))
}

// ---------------------------------------------------------------------------
// erlang:>/2
// ---------------------------------------------------------------------------

/// `erlang:>/2` -- greater-than under arithmetic comparison (`exact == 0`).
///
/// `1 > 1.0` is `false` (numerically equal). OTP source: `erl_bif_op.c`
/// `sgt_2` calls `CMP_GT` -> `erts_cmp(a, b, 0, 0)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = ">", arity = 2, cost = 1)]
pub fn bif_gt(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a.cmp_arith(&b) == Ordering::Greater))
}

// ---------------------------------------------------------------------------
// erlang:=</2
// ---------------------------------------------------------------------------

/// `erlang:=</2` -- less-than-or-equal under arithmetic comparison
/// (`exact == 0`).
///
/// `1 =< 1.0` and `1.0 =< 1` are both `true` (numerically equal). OTP
/// source: `erl_bif_op.c` `sle_2` calls `CMP_LE` -> `erts_cmp(a, b, 0, 0)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "=<", arity = 2, cost = 1)]
pub fn bif_lte(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a.cmp_arith(&b) != Ordering::Greater))
}

// ---------------------------------------------------------------------------
// erlang:>=/2
// ---------------------------------------------------------------------------

/// `erlang:>=/2` -- greater-than-or-equal under arithmetic comparison
/// (`exact == 0`).
///
/// `1 >= 1.0` is `true` (numerically equal). OTP source: `erl_bif_op.c`
/// `sge_2` calls `CMP_GE` -> `erts_cmp(a, b, 0, 0)`.
#[dreamvm_bif_macro::bif(module = "erlang", name = ">=", arity = 2, cost = 1)]
pub fn bif_gte(a: Term, b: Term) -> Result<Term, Exception> {
    Ok(bool_term(a.cmp_arith(&b) != Ordering::Less))
}
