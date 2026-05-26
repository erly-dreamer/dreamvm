//! Tests for `erlang:error/1`, `erlang:throw/1`, `erlang:exit/1`.
//!
//! Coverage:
//! - Each BIF always returns `Err`.
//! - `error/1`: class is Error, value matches the argument.
//! - `throw/1`: class is Throw, value matches the argument.
//! - `exit/1`: class is Exit, value matches the argument.
//! - Exception flag shapes match OTP's `EXC_ERROR`, `EXC_THROWN`, `EXC_EXIT`.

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

fn atom_term(i: &MockInterner, name: &str) -> Term {
    Term(Repr::Atom(i.intern(name)))
}

fn find_bif(function: &str, arity: u32) -> &'static dreamvm_bif_erlang::BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call_err(function: &str, args: &[Term]) -> dreamvm_error::Exception {
    let i = MockInterner::new();
    (find_bif(function, 1).func)(args, &i).unwrap_err()
}

// ---------------------------------------------------------------------------
// erlang:error/1
// ---------------------------------------------------------------------------

#[test]
fn error_1_always_raises() {
    let result = {
        let i = MockInterner::new();
        (find_bif("error", 1).func)(&[int(42)], &i)
    };
    assert!(result.is_err(), "erlang:error/1 must always return Err");
}

#[test]
fn error_1_class_is_error() {
    let ex = call_err("error", &[int(42)]);
    assert_eq!(ex.class, Class::Error);
}

#[test]
fn error_1_value_is_the_reason_term() {
    let ex = call_err("error", &[int(99)]);
    assert_eq!(ex.value, int(99));
}

#[test]
fn error_1_value_is_atom_reason() {
    let i = MockInterner::new();
    let reason = atom_term(&i, "my_error");
    let j = MockInterner::new();
    let ex = (find_bif("error", 1).func)(std::slice::from_ref(&reason), &j).unwrap_err();
    assert_eq!(ex.class, Class::Error);
    assert_eq!(ex.value, reason);
}

#[test]
fn error_1_has_savetrace_and_log_flags() {
    // Matches OTP's EXC_ERROR: EXF_SAVETRACE | EXF_LOG.
    // OTP source: bif.c line 1429: BIF_ERROR(BIF_P, EXC_ERROR).
    let ex = call_err("error", &[int(0)]);
    assert!(ex.flags.is_savetrace(), "error/1 must have SAVETRACE flag");
    assert!(ex.flags.is_log(), "error/1 must have LOG flag");
}

#[test]
fn error_1_cost_is_1() {
    assert_eq!(find_bif("error", 1).cost, 1);
}

// ---------------------------------------------------------------------------
// erlang:throw/1
// ---------------------------------------------------------------------------

#[test]
fn throw_1_always_raises() {
    let result = {
        let i = MockInterner::new();
        (find_bif("throw", 1).func)(&[int(42)], &i)
    };
    assert!(result.is_err(), "erlang:throw/1 must always return Err");
}

#[test]
fn throw_1_class_is_throw() {
    let ex = call_err("throw", &[int(7)]);
    assert_eq!(ex.class, Class::Throw);
}

#[test]
fn throw_1_value_is_the_thrown_value() {
    let ex = call_err("throw", &[int(42)]);
    assert_eq!(ex.value, int(42));
}

#[test]
fn throw_1_has_savetrace_and_thrown_flags() {
    // Matches OTP's EXC_THROWN: EXF_SAVETRACE | EXF_THROWN.
    // OTP source: bif.c line 4125: BIF_ERROR(BIF_P, EXC_THROWN).
    let ex = call_err("throw", &[int(0)]);
    assert!(ex.flags.is_savetrace(), "throw/1 must have SAVETRACE flag");
    assert!(ex.flags.is_thrown(), "throw/1 must have THROWN flag");
    assert!(!ex.flags.is_log(), "throw/1 must NOT have LOG flag");
}

#[test]
fn throw_1_cost_is_1() {
    assert_eq!(find_bif("throw", 1).cost, 1);
}

// ---------------------------------------------------------------------------
// erlang:exit/1
// ---------------------------------------------------------------------------

#[test]
fn exit_1_always_raises() {
    let result = {
        let i = MockInterner::new();
        (find_bif("exit", 1).func)(&[int(42)], &i)
    };
    assert!(result.is_err(), "erlang:exit/1 must always return Err");
}

#[test]
fn exit_1_class_is_exit() {
    let ex = call_err("exit", &[int(7)]);
    assert_eq!(ex.class, Class::Exit);
}

#[test]
fn exit_1_value_is_the_exit_reason() {
    let ex = call_err("exit", &[int(42)]);
    assert_eq!(ex.value, int(42));
}

#[test]
fn exit_1_has_savetrace_no_log_flag() {
    // Matches OTP's EXC_EXIT: EXF_SAVETRACE but NOT EXF_LOG.
    // OTP source: bif.c line 1529: BIF_ERROR(BIF_P, EXC_EXIT).
    let ex = call_err("exit", &[int(0)]);
    assert!(ex.flags.is_savetrace(), "exit/1 must have SAVETRACE flag");
    assert!(!ex.flags.is_log(), "exit/1 must NOT have LOG flag");
}

#[test]
fn exit_1_cost_is_1() {
    assert_eq!(find_bif("exit", 1).cost, 1);
}
