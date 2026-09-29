//! Tests for inverse raw `erlang:raise/3`.
//!
//! Coverage:
//! - `raise/3` validates supplied stacktraces.

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::Class;
use dreamvm_term::{ReprView, Term};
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

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

// ---------------------------------------------------------------------------
// erlang:raise/3 stacktrace validation
// ---------------------------------------------------------------------------

fn call_raise_3(class: Term, reason: Term, stacktrace: Term) -> dreamvm_error::Exception {
    let entry = find_bif("raise", 3);
    (entry.func)(&[class, reason, stacktrace])
        .into_sync_result()
        .unwrap_err()
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::tuple(elems)
}

fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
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
        old_index: 0,
        old_uniq: 0,
        new_uniq: None,
        kind: dreamvm_term::FunKind::Local,
        creator: None,
    });
    let st = list(vec![tuple(vec![fun, nil()])]);
    let ex = call_raise_3(atom_term("error"), atom_term("oops"), st);
    assert_eq!(ex.class, Class::Error);
    assert_eq!(ex.value, atom_term("oops"));
}
