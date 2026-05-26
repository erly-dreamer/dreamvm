//! Tests for the five arithmetic BIFs: `+/2`, `-/2`, `*/2`, `div/2`, `rem/2`.
//!
//! Coverage:
//! - Happy path: each BIF on canonical integer inputs.
//! - Error paths: `error:badarith` on non-integer args; divide-by-zero for
//!   `div/2` and `rem/2`.
//! - Boundary: `i64::MAX` overflow raises `error:badarith`.
//! - Sign convention for `rem/2`: sign follows the dividend (OTP-compatible).

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::Class;
use dreamvm_term::{Repr, Term};
use mock_interner::{AtomInterner, MockInterner};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn float(v: f64) -> Term {
    Term::from(v)
}

fn atom_term(i: &MockInterner, name: &str) -> Term {
    Term(Repr::Atom(i.intern(name)))
}

/// Find a BIF entry by (function, arity) in the registry.
fn find_bif(function: &str, arity: u32) -> &'static dreamvm_bif_erlang::BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

/// Call a BIF by (function, arity) with the given args.
fn call(function: &str, arity: u32, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let i = MockInterner::new();
    (find_bif(function, arity).func)(args, &i)
}

/// Call a BIF using a MockInterner reference (for assertions on the result atom).
fn call_with(
    function: &str,
    arity: u32,
    args: &[Term],
    i: &MockInterner,
) -> Result<Term, dreamvm_error::Exception> {
    (find_bif(function, arity).func)(args, i)
}

// ---------------------------------------------------------------------------
// erlang:+/2
// ---------------------------------------------------------------------------

#[test]
fn add_two_positive_integers() {
    let result = call("+", 2, &[int(3), int(4)]).unwrap();
    assert_eq!(result, int(7));
}

#[test]
fn add_negative_integers() {
    let result = call("+", 2, &[int(-10), int(4)]).unwrap();
    assert_eq!(result, int(-6));
}

#[test]
fn add_identity_zero() {
    let result = call("+", 2, &[int(42), int(0)]).unwrap();
    assert_eq!(result, int(42));
}

#[test]
fn add_float_arg_raises_badarith() {
    let err = call("+", 2, &[float(1.5), int(2)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn add_atom_arg_raises_badarith() {
    let i = MockInterner::new();
    let a = atom_term(&i, "foo");
    let err = call_with("+", 2, &[a, int(1)], &i).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let j = MockInterner::new();
    assert_eq!(err.value, atom_term(&j, "badarith"));
}

#[test]
fn add_i64_max_overflow_raises_badarith() {
    let err = call("+", 2, &[int(i64::MAX), int(1)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn add_i64_min_overflow_raises_badarith() {
    let err = call("+", 2, &[int(i64::MIN), int(-1)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn add_cost_is_2() {
    assert_eq!(find_bif("+", 2).cost, 2);
}

// ---------------------------------------------------------------------------
// erlang:-/2
// ---------------------------------------------------------------------------

#[test]
fn sub_positive_result() {
    let result = call("-", 2, &[int(10), int(3)]).unwrap();
    assert_eq!(result, int(7));
}

#[test]
fn sub_negative_result() {
    let result = call("-", 2, &[int(3), int(10)]).unwrap();
    assert_eq!(result, int(-7));
}

#[test]
fn sub_float_arg_raises_badarith() {
    let err = call("-", 2, &[float(1.0), int(1)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn sub_overflow_raises_badarith() {
    // i64::MIN - 1 overflows.
    let err = call("-", 2, &[int(i64::MIN), int(1)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn sub_cost_is_2() {
    assert_eq!(find_bif("-", 2).cost, 2);
}

// ---------------------------------------------------------------------------
// erlang:*/2
// ---------------------------------------------------------------------------

#[test]
fn mul_two_positive_integers() {
    let result = call("*", 2, &[int(6), int(7)]).unwrap();
    assert_eq!(result, int(42));
}

#[test]
fn mul_by_zero() {
    let result = call("*", 2, &[int(99), int(0)]).unwrap();
    assert_eq!(result, int(0));
}

#[test]
fn mul_negative_times_positive() {
    let result = call("*", 2, &[int(-3), int(4)]).unwrap();
    assert_eq!(result, int(-12));
}

#[test]
fn mul_float_arg_raises_badarith() {
    let err = call("*", 2, &[float(2.0), int(3)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn mul_overflow_raises_badarith() {
    let err = call("*", 2, &[int(i64::MAX), int(2)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn mul_cost_is_2() {
    assert_eq!(find_bif("*", 2).cost, 2);
}

// ---------------------------------------------------------------------------
// erlang:div/2
// ---------------------------------------------------------------------------

#[test]
fn div_integer_division_truncates_toward_zero() {
    // 7 div 2 = 3 (truncates, not floors).
    let result = call("div", 2, &[int(7), int(2)]).unwrap();
    assert_eq!(result, int(3));
}

#[test]
fn div_negative_truncates_toward_zero() {
    // -7 div 2 = -3 in Erlang (truncates toward zero, not -4).
    let result = call("div", 2, &[int(-7), int(2)]).unwrap();
    assert_eq!(result, int(-3));
}

#[test]
fn div_positive_by_negative_truncates_toward_zero() {
    // 7 div -2 = -3 in Erlang.
    let result = call("div", 2, &[int(7), int(-2)]).unwrap();
    assert_eq!(result, int(-3));
}

#[test]
fn div_by_one_is_identity() {
    let result = call("div", 2, &[int(42), int(1)]).unwrap();
    assert_eq!(result, int(42));
}

#[test]
fn div_exact_division() {
    let result = call("div", 2, &[int(20), int(4)]).unwrap();
    assert_eq!(result, int(5));
}

#[test]
fn div_by_zero_raises_badarith() {
    // OTP: erl_arith.c line 97 -- BADARITH on SMALL_ZERO.
    let err = call("div", 2, &[int(5), int(0)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn div_float_arg_raises_badarith() {
    let err = call("div", 2, &[float(4.0), int(2)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn div_cost_is_2() {
    assert_eq!(find_bif("div", 2).cost, 2);
}

// ---------------------------------------------------------------------------
// erlang:rem/2
// ---------------------------------------------------------------------------

#[test]
fn rem_positive_operands() {
    // 7 rem 3 = 1.
    let result = call("rem", 2, &[int(7), int(3)]).unwrap();
    assert_eq!(result, int(1));
}

#[test]
fn rem_sign_follows_dividend_negative_dividend() {
    // -7 rem 3 = -1 in Erlang (sign follows dividend, not divisor).
    // OTP source: erl_arith.c line 117: signed_val(A) % signed_val(B).
    let result = call("rem", 2, &[int(-7), int(3)]).unwrap();
    assert_eq!(result, int(-1));
}

#[test]
fn rem_sign_follows_dividend_negative_divisor() {
    // 7 rem -3 = 1 in Erlang (sign follows dividend; divisor sign ignored).
    let result = call("rem", 2, &[int(7), int(-3)]).unwrap();
    assert_eq!(result, int(1));
}

#[test]
fn rem_both_negative() {
    // -7 rem -3 = -1 in Erlang.
    let result = call("rem", 2, &[int(-7), int(-3)]).unwrap();
    assert_eq!(result, int(-1));
}

#[test]
fn rem_by_zero_raises_badarith() {
    // OTP: erl_arith.c line 110 -- BADARITH on SMALL_ZERO.
    let err = call("rem", 2, &[int(5), int(0)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn rem_float_arg_raises_badarith() {
    let err = call("rem", 2, &[float(4.0), int(2)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    let i = MockInterner::new();
    assert_eq!(err.value, atom_term(&i, "badarith"));
}

#[test]
fn rem_cost_is_2() {
    assert_eq!(find_bif("rem", 2).cost, 2);
}
