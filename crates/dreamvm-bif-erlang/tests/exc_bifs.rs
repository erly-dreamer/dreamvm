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
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::atom(a)
}

fn find_bif(function: &str, arity: u32) -> &'static dreamvm_bif_erlang::BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call_err(function: &str, args: &[Term]) -> dreamvm_error::Exception {
    (find_bif(function, 1).func)(args).unwrap_err()
}

// ---------------------------------------------------------------------------
// erlang:error/1
// ---------------------------------------------------------------------------

#[test]
fn error_1_always_raises() {
    let result = (find_bif("error", 1).func)(&[int(42)]);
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
    let reason = atom_term("my_error");
    let ex = (find_bif("error", 1).func)(std::slice::from_ref(&reason)).unwrap_err();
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
    let result = (find_bif("throw", 1).func)(&[int(42)]);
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
    let result = (find_bif("exit", 1).func)(&[int(42)]);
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

// ---------------------------------------------------------------------------
// erlang:raise/3 stacktrace validation
// ---------------------------------------------------------------------------

fn call_raise_3(class: Term, reason: Term, stacktrace: Term) -> dreamvm_error::Exception {
    let entry = find_bif("raise", 3);
    (entry.func)(&[class, reason, stacktrace]).unwrap_err()
}

fn tuple(elems: Vec<Term>) -> Term {
    Term(Repr::Tuple(elems))
}

fn cons(head: Term, tail: Term) -> Term {
    Term(Repr::Cons(Box::new((head, tail))))
}

fn nil() -> Term {
    Term::nil()
}

fn list(elems: Vec<Term>) -> Term {
    elems.into_iter().rev().fold(nil(), |acc, e| cons(e, acc))
}

fn mfa_atom_idx(name: &str) -> dreamvm_term::AtomIndex {
    dreamvm_term::AtomIndex::pack(
        Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"),
        0,
        0,
    )
}

// A valid `{M, F, A}` stacktrace entry must be accepted: raise re-raises the
// given class/reason, NOT badarg. OTP ref: bif.c:1587-1600 (case 3, M/F/A).
#[test]
fn raise_3_accepts_valid_mfa_stacktrace() {
    let st = list(vec![tuple(vec![
        atom_term("mymod"),
        atom_term("myfun"),
        int(2),
    ])]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(
        ex.class,
        Class::Error,
        "valid stacktrace re-raises the class"
    );
    assert_eq!(ex.value, atom_term("oops"));
}

// An empty stacktrace `[]` is a valid proper list and must be accepted.
#[test]
fn raise_3_accepts_empty_stacktrace() {
    let ex = call_raise_3(atom_term("throw"), int(7), nil());
    assert_eq!(ex.class, Class::Throw);
    assert_eq!(ex.value, int(7));
}

// A stacktrace element that is not a tuple must yield badarg.
// OTP ref: bif.c:1576 (is_not_tuple(t) goto error).
#[test]
fn raise_3_rejects_non_tuple_entry() {
    let st = list(vec![int(42)]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.class, Class::Error);
    assert_eq!(
        ex.value,
        atom_term("badarg"),
        "non-tuple stacktrace entry must raise badarg"
    );
}

// A 3-tuple whose first two elements are not atoms (and first is not a fun)
// must yield badarg. OTP ref: bif.c:1593-1599.
#[test]
fn raise_3_rejects_mfa_with_non_atom_module() {
    let st = list(vec![tuple(vec![int(1), int(2), int(3)])]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.value, atom_term("badarg"));
}

// A 5-tuple is not an accepted arity and must yield badarg.
// OTP ref: bif.c:1607 (default: goto error).
#[test]
fn raise_3_rejects_wrong_arity_tuple() {
    let st = list(vec![tuple(vec![
        atom_term("m"),
        atom_term("f"),
        int(0),
        nil(),
        nil(),
    ])]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.value, atom_term("badarg"));
}

// An improper list (tail is not []) must yield badarg.
// OTP ref: bif.c:1614 (is_not_nil(l) goto error).
#[test]
fn raise_3_rejects_improper_list() {
    let st = cons(
        tuple(vec![atom_term("m"), atom_term("f"), int(0)]),
        int(99), // improper tail
    );
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.value, atom_term("badarg"));
}

// A fun-form {Fun, Args} entry must be accepted.
// OTP ref: bif.c:1579-1586 (case 2, fun first element).
#[test]
fn raise_3_accepts_fun_args_entry() {
    let fun = Term::fun(dreamvm_term::FunClosure {
        module: mfa_atom_idx("m"),
        function: mfa_atom_idx("f"),
        arity: 0,
        fun_label: 0,
        env: vec![],
        index: 0,
        old_uniq: 0,
    });
    let st = list(vec![tuple(vec![fun, nil()])]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.class, Class::Error);
    assert_eq!(ex.value, atom_term("oops"));
}

#[test]
fn exit_1_cost_is_1() {
    assert_eq!(find_bif("exit", 1).cost, 1);
}
