//! Type-test guard BIFs: `is_integer/1`, `is_atom/1`.
//!
//! Both BIFs return the atom `true` or `false` as a `Term`; they never raise
//! an exception. This matches OTP's contract: guard BIFs that perform type
//! tests always return a boolean and cannot raise.
//!
//! ## Single source of truth
//!
//! The predicate logic lives in `Term::is_*` helpers on `dreamvm-term`.
//! These BIF bodies delegate to those helpers so the ETS match-spec evaluator
//! (`eval_guard`) and these BIFs always agree. Adding a new `Repr` variant
//! requires updating only the `Term::is_*` helper, not both sites.
//!
//! ## OTP sources
//!
//! - `erts/emulator/beam/erl_bif_op.c` lines 133-155 (`is_atom_1`,
//!   `is_integer_1`).
//! - `is_atom_1` (line 133): `if (is_atom(BIF_ARG_1)) BIF_RET(am_true); BIF_RET(am_false);`
//! - `is_integer_1` (line 149): `if (is_integer(BIF_ARG_1)) BIF_RET(am_true); BIF_RET(am_false);`

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::Term;

/// Reduction cost for type-test BIFs.
///
/// At v0.2 this is supplied via `#[bif(cost = 1)]`.
pub const TYPE_TEST_COST: u32 = 1;

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

/// Return the atom `true` or `false` as a `Term`, without an interner.
///
/// Uses OnceLock-cached atoms. See `cmp::bool_term` for the same pattern and
/// caveats about the `Term::atom` index-0 foot-gun.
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
// erlang:is_integer/1
// ---------------------------------------------------------------------------

/// `erlang:is_integer/1` -- returns `true` for `Int` and `BigInt` terms,
/// `false` otherwise.
///
/// Never raises. BEAM's `is_integer/1` covers both small integers (`Int`)
/// and bignums (`BigInt`).
///
/// OTP source: `erl_bif_op.c` line 149 (`is_integer_1`):
/// `if (is_integer(BIF_ARG_1)) BIF_RET(am_true);` where `is_integer` macro
/// covers both `is_small` and `is_big` (bignum header check).
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_integer", arity = 1, cost = 1)]
pub fn bif_is_integer(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_integer()))
}

// ---------------------------------------------------------------------------
// erlang:is_atom/1
// ---------------------------------------------------------------------------

/// `erlang:is_atom/1` -- returns `true` for `Atom` terms, `false` otherwise.
///
/// Never raises. Discriminant-match only.
///
/// OTP source: `erl_bif_op.c` line 133 (`is_atom_1`).
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_atom", arity = 1, cost = 1)]
pub fn bif_is_atom(term: Term) -> Result<Term, Exception> {
    Ok(bool_term(term.is_atom()))
}
