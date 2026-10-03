//! Real selected `erlang:raise/3` stacktrace validation.
//!
//! Coverage:
//! - `raise/3` validates supplied stacktraces.

use dreamvm_error::Class;
use dreamvm_test_harness::{CallResult, Harness};
use erly_etf::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    if let Ok(n) = u8::try_from(n) {
        Term::SmallInteger(n)
    } else {
        Term::Integer(i32::try_from(n).expect("fixture integer"))
    }
}

fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::Atom(a)
}

// The existing committed apply wrapper enters the production raise/3 intercept.
fn call_raise_3(class: Term, reason: Term, stacktrace: Term) -> CallResult {
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("real selected apply wrapper");
    harness.call(
        "fun_call_test",
        "apply_local",
        &[
            Term::Export(erly_etf::Export {
                module: "erlang".parse().unwrap(),
                function: "raise".parse().unwrap(),
                arity: 3,
            }),
            list(vec![class, reason, stacktrace]),
        ],
    )
}

fn exception(call: CallResult) -> (Class, Term) {
    let (class, _, reason, _) = call.expect_exception().into_parts();
    (
        class,
        dreamvm_etf::owned_to_etf(reason).expect("portable exception reason"),
    )
}

fn assert_badarg(call: CallResult) {
    // OTP bif.c::raise_3 returns am_badarg for malformed stack syntax.
    assert_eq!(
        dreamvm_etf::owned_to_etf(call.expect_ok()).expect("portable result"),
        atom_term("badarg")
    );
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

fn cons(head: Term, tail: Term) -> Term {
    Term::List {
        elements: vec![head],
        tail: Box::new(tail),
    }
}

fn nil() -> Term {
    Term::Nil
}

fn list(elems: Vec<Term>) -> Term {
    Term::List {
        elements: elems,
        tail: Box::new(Term::Nil),
    }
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
    let ex = exception(call_raise_3(atom_term("error"), atom_term("oops"), st));
    assert_eq!(ex.0, Class::Error, "valid stacktrace re-raises the class");
    assert_eq!(ex.1, atom_term("oops"));
}

// An empty stacktrace `[]` is a valid proper list and must be accepted.
#[test]
fn raise_3_accepts_empty_stacktrace() {
    let ex = exception(call_raise_3(atom_term("throw"), int(7), nil()));
    assert_eq!(ex.0, Class::Throw);
    assert_eq!(ex.1, int(7));
}

// A stacktrace element that is not a tuple must return badarg.
// OTP ref: bif.c:1576 (is_not_tuple(t) goto error).
#[test]
fn raise_3_rejects_non_tuple_entry() {
    let st = list(vec![int(42)]);
    assert_badarg(call_raise_3(atom_term("error"), atom_term("oops"), st));
}

// A 3-tuple whose first two elements are not atoms (and first is not a fun)
// must return badarg. OTP ref: bif.c:1593-1599.
#[test]
fn raise_3_rejects_mfa_with_non_atom_module() {
    let st = list(vec![tuple(vec![int(1), int(2), int(3)])]);
    assert_badarg(call_raise_3(atom_term("error"), atom_term("oops"), st));
}

// A 5-tuple is not an accepted arity and must return badarg.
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
    assert_badarg(call_raise_3(atom_term("error"), atom_term("oops"), st));
}

// An improper list (tail is not []) must return badarg.
// OTP ref: bif.c:1614 (is_not_nil(l) goto error).
#[test]
fn raise_3_rejects_improper_list() {
    let st = cons(
        tuple(vec![atom_term("m"), atom_term("f"), int(0)]),
        int(99), // improper tail
    );
    assert_badarg(call_raise_3(atom_term("error"), atom_term("oops"), st));
}

// A fun-form {Fun, Args} entry must be accepted.
// OTP ref: bif.c:1579-1586 (case 2, fun first element).
#[test]
fn raise_3_accepts_fun_args_entry() {
    let fun = Term::Export(erly_etf::Export {
        module: "erlang".parse().unwrap(),
        function: "length".parse().unwrap(),
        arity: 1,
    });
    let st = list(vec![tuple(vec![fun, nil()])]);
    let ex = exception(call_raise_3(atom_term("error"), atom_term("oops"), st));
    assert_eq!(ex.0, Class::Error);
    assert_eq!(ex.1, atom_term("oops"));
}
