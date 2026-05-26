//! Tests for `erlang:is_integer/1` and `erlang:is_atom/1`.
//!
//! Coverage:
//! - Happy path: correct term type returns `true`.
//! - Negative path: wrong term type returns `false`.
//! - Neither BIF raises.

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

fn call(function: &str, args: &[Term]) -> Term {
    let i = MockInterner::new();
    (find_bif(function, 1).func)(args, &i).unwrap()
}

// ---------------------------------------------------------------------------
// erlang:is_integer/1
// ---------------------------------------------------------------------------

#[test]
fn is_integer_of_integer_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call("is_integer", &[int(42)]), true_term(&i));
}

#[test]
fn is_integer_of_zero_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call("is_integer", &[int(0)]), true_term(&i));
}

#[test]
fn is_integer_of_negative_integer_returns_true() {
    let i = MockInterner::new();
    assert_eq!(call("is_integer", &[int(-100)]), true_term(&i));
}

#[test]
fn is_integer_of_float_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("is_integer", &[float(1.0)]), false_term(&i));
}

#[test]
fn is_integer_of_atom_returns_false() {
    let i = MockInterner::new();
    let a = Term(Repr::Atom(i.intern("hello")));
    let j = MockInterner::new();
    let result = (find_bif("is_integer", 1).func)(&[a], &j).unwrap();
    assert_eq!(result, false_term(&j));
}

#[test]
fn is_integer_of_nil_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("is_integer", &[Term(Repr::Nil)]), false_term(&i));
}

#[test]
fn is_integer_never_raises() {
    // Guard BIFs must never raise; calling with any term must return Ok.
    let i = MockInterner::new();
    let result = (find_bif("is_integer", 1).func)(&[float(3.5)], &i);
    assert!(
        result.is_ok(),
        "is_integer/1 must not raise on non-integer arg"
    );
}

#[test]
fn is_integer_cost_is_1() {
    assert_eq!(find_bif("is_integer", 1).cost, 1);
}

// ---------------------------------------------------------------------------
// erlang:is_atom/1
// ---------------------------------------------------------------------------

#[test]
fn is_atom_of_atom_returns_true() {
    let i = MockInterner::new();
    let a = Term(Repr::Atom(i.intern("ok")));
    let j = MockInterner::new();
    let result = (find_bif("is_atom", 1).func)(&[a], &j).unwrap();
    assert_eq!(result, true_term(&j));
}

#[test]
fn is_atom_of_integer_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("is_atom", &[int(1)]), false_term(&i));
}

#[test]
fn is_atom_of_float_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("is_atom", &[float(0.0)]), false_term(&i));
}

#[test]
fn is_atom_of_nil_returns_false() {
    let i = MockInterner::new();
    assert_eq!(call("is_atom", &[Term(Repr::Nil)]), false_term(&i));
}

#[test]
fn is_atom_never_raises() {
    let i = MockInterner::new();
    let result = (find_bif("is_atom", 1).func)(&[int(0)], &i);
    assert!(result.is_ok(), "is_atom/1 must not raise on non-atom arg");
}

#[test]
fn is_atom_cost_is_1() {
    assert_eq!(find_bif("is_atom", 1).cost, 1);
}
