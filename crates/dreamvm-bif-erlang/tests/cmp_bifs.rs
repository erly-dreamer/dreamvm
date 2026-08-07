//! Tests for the comparison BIFs:
//! `==/2`, `=:=/2`, `</2`, `>/2`, `=</2`, `>=/2`, `/=/2`, `=/=/2`.
//!
//! Coverage:
//! - Happy path: each BIF on canonical inputs.
//! - `==/2` vs `=:=/2`: numeric coercion difference (1 == 1.0 vs 1 =:= 1.0).
//! - Cross-type ordering per BEAM total term order.
//! - Boundary: equal integers.

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_term::Term;
use erly_symbols::Atom;
use mock_interner::{false_term, true_term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn float(v: f64) -> Term {
    Term::from(v)
}

/// Construct an atom term the same way the BIFs do (no interner needed).
fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::atom(a)
}

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call(function: &str, arity: u32, args: &[Term]) -> Term {
    match (find_bif(function, arity).func)(args) {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(e) => panic!("unexpected raise: {e:?}"),
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("comparison BIFs do not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:==/2
// ---------------------------------------------------------------------------

#[test]
fn eq_two_equal_integers_returns_true() {
    assert_eq!(call("==", 2, &[int(5), int(5)]), true_term());
}

#[test]
fn eq_two_different_integers_returns_false() {
    assert_eq!(call("==", 2, &[int(3), int(4)]), false_term());
}

#[test]
fn eq_int_and_float_same_value_returns_true() {
    // BEAM `==` coerces: 1 == 1.0 is true.
    // OTP source: erl_bif_op.c line 113 (seq_2 calls eq which handles SMALL_FLOAT).
    assert_eq!(call("==", 2, &[int(1), float(1.0)]), true_term());
}

#[test]
fn eq_int_and_float_different_value_returns_false() {
    assert_eq!(call("==", 2, &[int(1), float(2.0)]), false_term());
}

#[test]
fn eq_large_int_vs_near_float_is_exact_not_lossy() {
    // Regression: `9007199254740993 == 9007199254740992.0` must be `false`.
    // 9007199254740993 == 2^53 + 1 is representable as i64 but NOT as f64;
    // the nearest f64 is 9007199254740992.0 (2^53). A lossy `(x as f64) == y`
    // comparison rounds the integer down to 2^53 and wrongly returns `true`.
    // OTP 29.0.5 compares exactly (float -> bignum, big_comp) and returns
    // `false`. Verified live: `9007199254740993 == 9007199254740992.0` is
    // `false`. OTP source: utils.c `eq` SMALL_FLOAT path.
    assert_eq!(
        call(
            "==",
            2,
            &[int(9_007_199_254_740_993), float(9_007_199_254_740_992.0)]
        ),
        false_term()
    );
}

#[test]
fn ne_large_int_vs_near_float_is_exact_not_lossy() {
    // Inverse of the above: `9007199254740993 /= 9007199254740992.0` is
    // `true` in OTP 29.0.5 (verified live). A lossy `==` would make `/=`
    // wrongly return `false`.
    assert_eq!(
        call(
            "/=",
            2,
            &[int(9_007_199_254_740_993), float(9_007_199_254_740_992.0)]
        ),
        true_term()
    );
}

#[test]
fn eq_cost_is_1() {
    assert_eq!(find_bif("==", 2).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:=:=/2
// ---------------------------------------------------------------------------

#[test]
fn exact_eq_two_equal_integers_returns_true() {
    assert_eq!(call("=:=", 2, &[int(5), int(5)]), true_term());
}

#[test]
fn exact_eq_two_different_integers_returns_false() {
    assert_eq!(call("=:=", 2, &[int(3), int(4)]), false_term());
}

#[test]
fn exact_eq_int_and_float_same_numeric_value_returns_false() {
    // BEAM `=:=` does NOT coerce: 1 =:= 1.0 is false.
    // OTP source: erl_bif_op.c line 118 (seqeq_2 calls CMP_EQ, no coercion).
    assert_eq!(call("=:=", 2, &[int(1), float(1.0)]), false_term());
}

#[test]
fn exact_eq_atoms_equal() {
    let a = atom_term("ok");
    let b = atom_term("ok");
    assert_eq!(call("=:=", 2, &[a, b]), true_term());
}

#[test]
fn exact_eq_atoms_different() {
    let a = atom_term("ok");
    let b = atom_term("error");
    assert_eq!(call("=:=", 2, &[a, b]), false_term());
}

#[test]
fn exact_eq_cost_is_1() {
    assert_eq!(find_bif("=:=", 2).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:</2
// ---------------------------------------------------------------------------

#[test]
fn lt_smaller_than_larger_returns_true() {
    assert_eq!(call("<", 2, &[int(1), int(2)]), true_term());
}

#[test]
fn lt_equal_returns_false() {
    assert_eq!(call("<", 2, &[int(2), int(2)]), false_term());
}

#[test]
fn lt_larger_than_smaller_returns_false() {
    assert_eq!(call("<", 2, &[int(3), int(2)]), false_term());
}

#[test]
fn lt_number_lt_atom_per_beam_ordering() {
    // BEAM total order: number < atom.
    let num = int(999);
    let at = atom_term("a");
    assert_eq!(call("<", 2, &[num, at]), true_term());
}

#[test]
fn lt_cost_is_1() {
    assert_eq!(find_bif("<", 2).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:>/2
// ---------------------------------------------------------------------------

#[test]
fn gt_larger_than_smaller_returns_true() {
    assert_eq!(call(">", 2, &[int(3), int(1)]), true_term());
}

#[test]
fn gt_equal_returns_false() {
    assert_eq!(call(">", 2, &[int(2), int(2)]), false_term());
}

#[test]
fn gt_smaller_than_larger_returns_false() {
    assert_eq!(call(">", 2, &[int(1), int(2)]), false_term());
}

#[test]
fn gt_cost_is_1() {
    assert_eq!(find_bif(">", 2).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:=</2
// ---------------------------------------------------------------------------

#[test]
fn lte_smaller_returns_true() {
    assert_eq!(call("=<", 2, &[int(1), int(2)]), true_term());
}

#[test]
fn lte_equal_returns_true() {
    assert_eq!(call("=<", 2, &[int(2), int(2)]), true_term());
}

#[test]
fn lte_larger_returns_false() {
    assert_eq!(call("=<", 2, &[int(3), int(2)]), false_term());
}

#[test]
fn lte_cost_is_1() {
    assert_eq!(find_bif("=<", 2).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:>=/2
// ---------------------------------------------------------------------------

#[test]
fn gte_larger_returns_true() {
    assert_eq!(call(">=", 2, &[int(3), int(2)]), true_term());
}

#[test]
fn gte_equal_returns_true() {
    assert_eq!(call(">=", 2, &[int(2), int(2)]), true_term());
}

#[test]
fn gte_smaller_returns_false() {
    assert_eq!(call(">=", 2, &[int(1), int(2)]), false_term());
}

#[test]
fn gte_cost_is_1() {
    assert_eq!(find_bif(">=", 2).cost_model.constant(), Some(1));
}
