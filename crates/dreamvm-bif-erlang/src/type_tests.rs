//! Type-test guard BIFs: `is_integer/1`, `is_atom/1`.
//!
//! Both BIFs return the atom `true` or `false` as a `Term`; they never raise
//! an exception. This matches OTP's contract: guard BIFs that perform type
//! tests always return a boolean and cannot raise.
//!
//! ## OTP sources
//!
//! - `erts/emulator/beam/erl_bif_op.c` lines 133-155 (`is_atom_1`,
//!   `is_integer_1`).
//! - `is_atom_1` (line 133): `if (is_atom(BIF_ARG_1)) BIF_RET(am_true); BIF_RET(am_false);`
//! - `is_integer_1` (line 149): `if (is_integer(BIF_ARG_1)) BIF_RET(am_true); BIF_RET(am_false);`

use dreamvm_error::{AtomInterner, Exception};
use dreamvm_term::{Repr, Term};

/// Reduction cost for type-test BIFs.
///
/// Matches the v0.1 hard-coded value in `docs/crates/dreamvm-bif-erlang.md`.
/// At v0.2 this becomes `#[bif(cost = 1)]`.
pub const TYPE_TEST_COST: u32 = 1;

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

/// Return the atom `true` or `false` as a `Term`.
#[inline]
fn bool_term(v: bool, interner: &dyn AtomInterner) -> Term {
    if v {
        Term(Repr::Atom(interner.intern("true")))
    } else {
        Term(Repr::Atom(interner.intern("false")))
    }
}

// ---------------------------------------------------------------------------
// erlang:is_integer/1
// ---------------------------------------------------------------------------

/// `erlang:is_integer/1` -- returns `true` for `Int` terms, `false` otherwise.
///
/// Never raises. Discriminant-match only.
///
/// OTP source: `erl_bif_op.c` line 149 (`is_integer_1`).
pub fn bif_is_integer(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    let result = matches!(&args[0].0, Repr::Int(_));
    Ok(bool_term(result, interner))
}

// ---------------------------------------------------------------------------
// erlang:is_atom/1
// ---------------------------------------------------------------------------

/// `erlang:is_atom/1` -- returns `true` for `Atom` terms, `false` otherwise.
///
/// Never raises. Discriminant-match only.
///
/// OTP source: `erl_bif_op.c` line 133 (`is_atom_1`).
pub fn bif_is_atom(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception> {
    let result = matches!(&args[0].0, Repr::Atom(_));
    Ok(bool_term(result, interner))
}
