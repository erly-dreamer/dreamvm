//! Tests for the six comparison BIFs:
//! `==/2`, `=:=/2`, `</2`, `>/2`, `=</2`, `>=/2`.
//!
//! Coverage:
//! - Happy path: each BIF on canonical inputs.
//! - `==/2` vs `=:=/2`: numeric coercion difference (1 == 1.0 vs 1 =:= 1.0).
//! - Cross-type ordering per BEAM total term order.
//! - Boundary: equal integers.

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_term::{Repr, Term};
use mock_interner::{AtomInterner, MockInterner, false_term, true_term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn float(v: f64) -> Term {
    Term::from(v)
}

fn find_bif(function: &str, arity: u32) -> &'static dreamvm_bif_erlang::BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call(function: &str, arity: u32, args: &[Term]) -> Term {
    let i = MockInterner::new();
    (find_bif(function, arity).func)(args, &i).unwrap()
}

fn atom(i: &MockInterner, name: &str) -> Term {
    Term(Repr::Atom(i.intern(name)))
}

// ---------------------------------------------------------------------------
// erlang:==/2
// ---------------------------------------------------------------------------

#[test]
fn eq_two_equal_integers_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call("==", 2, &[int(5), int(5)]), true_term(&i));
}

#[test]
fn eq_two_different_integers_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("==", 2, &[int(3), int(4)]), false_term(&i));
}

#[test]
fn eq_int_and_float_same_value_returns_true() {
    // BEAM `==` coerces: 1 == 1.0 is true.
    // OTP source: erl_bif_op.c line 113 (seq_2 calls eq which handles SMALL_FLOAT).
    let i = MockInterner::new();
    assert_eq!(call("==", 2, &[int(1), float(1.0)]), true_term(&i));
}

#[test]
fn eq_int_and_float_different_value_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("==", 2, &[int(1), float(2.0)]), false_term(&i));
}

#[test]
fn eq_cost_is_1() {
    assert_eq!(find_bif("==", 2).cost, 1);
}

// ---------------------------------------------------------------------------
// erlang:=:=/2
// ---------------------------------------------------------------------------

#[test]
fn exact_eq_two_equal_integers_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call("=:=", 2, &[int(5), int(5)]), true_term(&i));
}

#[test]
fn exact_eq_two_different_integers_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("=:=", 2, &[int(3), int(4)]), false_term(&i));
}

#[test]
fn exact_eq_int_and_float_same_numeric_value_returns_false() {
    // BEAM `=:=` does NOT coerce: 1 =:= 1.0 is false.
    // OTP source: erl_bif_op.c line 118 (seqeq_2 calls CMP_EQ, no coercion).
    let i = MockInterner::new();
    assert_eq!(call("=:=", 2, &[int(1), float(1.0)]), false_term(&i));
}

#[test]
fn exact_eq_atoms_equal() {
    let i = MockInterner::new();
    let a = atom(&i, "ok");
    let b = atom(&i, "ok");
    // Use a fresh interner for the expected result to get a consistent bool_term.
    let j = MockInterner::new();
    let result = (find_bif("=:=", 2).func)(&[a, b], &j).unwrap();
    assert_eq!(result, true_term(&j));
}

#[test]
fn exact_eq_atoms_different() {
    let i = MockInterner::new();
    let a = atom(&i, "ok");
    let b = atom(&i, "error");
    let j = MockInterner::new();
    let result = (find_bif("=:=", 2).func)(&[a, b], &j).unwrap();
    assert_eq!(result, false_term(&j));
}

#[test]
fn exact_eq_cost_is_1() {
    assert_eq!(find_bif("=:=", 2).cost, 1);
}

// ---------------------------------------------------------------------------
// erlang:</2
// ---------------------------------------------------------------------------

#[test]
fn lt_smaller_than_larger_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call("<", 2, &[int(1), int(2)]), true_term(&i));
}

#[test]
fn lt_equal_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("<", 2, &[int(2), int(2)]), false_term(&i));
}

#[test]
fn lt_larger_than_smaller_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("<", 2, &[int(3), int(2)]), false_term(&i));
}

#[test]
fn lt_number_lt_atom_per_beam_ordering() {
    // BEAM total order: number < atom.
    let i = MockInterner::new();
    let num = int(999);
    let at = atom(&i, "a");
    let j = MockInterner::new();
    let result = (find_bif("<", 2).func)(&[num, at], &j).unwrap();
    assert_eq!(result, true_term(&j));
}

#[test]
fn lt_cost_is_1() {
    assert_eq!(find_bif("<", 2).cost, 1);
}

// ---------------------------------------------------------------------------
// erlang:>/2
// ---------------------------------------------------------------------------

#[test]
fn gt_larger_than_smaller_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call(">", 2, &[int(3), int(1)]), true_term(&i));
}

#[test]
fn gt_equal_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call(">", 2, &[int(2), int(2)]), false_term(&i));
}

#[test]
fn gt_smaller_than_larger_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call(">", 2, &[int(1), int(2)]), false_term(&i));
}

#[test]
fn gt_cost_is_1() {
    assert_eq!(find_bif(">", 2).cost, 1);
}

// ---------------------------------------------------------------------------
// erlang:=</2
// ---------------------------------------------------------------------------

#[test]
fn lte_smaller_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call("=<", 2, &[int(1), int(2)]), true_term(&i));
}

#[test]
fn lte_equal_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call("=<", 2, &[int(2), int(2)]), true_term(&i));
}

#[test]
fn lte_larger_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("=<", 2, &[int(3), int(2)]), false_term(&i));
}

#[test]
fn lte_cost_is_1() {
    assert_eq!(find_bif("=<", 2).cost, 1);
}

// ---------------------------------------------------------------------------
// erlang:>=/2
// ---------------------------------------------------------------------------

#[test]
fn gte_larger_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call(">=", 2, &[int(3), int(2)]), true_term(&i));
}

#[test]
fn gte_equal_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call(">=", 2, &[int(2), int(2)]), true_term(&i));
}

#[test]
fn gte_smaller_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call(">=", 2, &[int(1), int(2)]), false_term(&i));
}

#[test]
fn gte_cost_is_1() {
    assert_eq!(find_bif(">=", 2).cost, 1);
}
