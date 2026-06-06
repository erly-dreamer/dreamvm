//! Tests for `erlang:monitor_node/{2,3}`.
//!
//! `monitor_node/2` and `monitor_node/3` register or cancel node-down
//! monitoring for the calling process. DREAM single-node: the subscription
//! is accepted as a no-op (no distribution connections to drop). Both arities
//! always return `true`.
//!
//! The `/3` variant validates its `Options` list: `allow_passive_connect` is
//! the only recognised option; anything else is `badarg`.

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::Class;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::atom(a)
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn cons(head: Term, tail: Term) -> Term {
    Term(Repr::Cons(Box::new((head, tail))))
}

fn list_of(elems: &[Term]) -> Term {
    elems
        .iter()
        .rev()
        .cloned()
        .fold(nil(), |acc, e| cons(e, acc))
}

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call(function: &str, arity: u32, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    (find_bif(function, arity).func)(args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::BifReturn::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    })
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/2
// ---------------------------------------------------------------------------

#[test]
fn monitor_node_2_true_returns_true() {
    let r = call(
        "monitor_node",
        2,
        &[atom_term("node@host"), atom_term("true")],
    )
    .unwrap();
    assert_eq!(r, atom_term("true"));
}

#[test]
fn monitor_node_2_false_returns_true() {
    // Cancelling a subscription also returns true.
    let r = call(
        "monitor_node",
        2,
        &[atom_term("node@host"), atom_term("false")],
    )
    .unwrap();
    assert_eq!(r, atom_term("true"));
}

#[test]
fn monitor_node_2_non_atom_node_is_badarg() {
    let err = call("monitor_node", 2, &[Term::from(42i64), atom_term("true")]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn monitor_node_2_non_boolean_flag_is_badarg() {
    let err = call(
        "monitor_node",
        2,
        &[atom_term("node@host"), atom_term("yes")],
    )
    .unwrap_err();
    assert_eq!(err.class, Class::Error);
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/3
// ---------------------------------------------------------------------------

#[test]
fn monitor_node_3_with_allow_passive_connect_returns_true() {
    let opts = list_of(&[atom_term("allow_passive_connect")]);
    let r = call(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("true"), opts],
    )
    .unwrap();
    assert_eq!(r, atom_term("true"));
}

#[test]
fn monitor_node_3_empty_options_returns_true() {
    let r = call(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("false"), nil()],
    )
    .unwrap();
    assert_eq!(r, atom_term("true"));
}

#[test]
fn monitor_node_3_unknown_option_is_badarg() {
    let opts = list_of(&[atom_term("unknown_opt")]);
    let err = call(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("true"), opts],
    )
    .unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn monitor_node_3_non_atom_option_is_badarg() {
    let opts = cons(Term::from(99i64), nil());
    let err = call(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("true"), opts],
    )
    .unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn monitor_node_3_improper_list_options_is_badarg() {
    // Improper list: [allow_passive_connect | not_nil]
    let opts = Term(Repr::Cons(Box::new((
        atom_term("allow_passive_connect"),
        Term::from(0i64),
    ))));
    let err = call(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("true"), opts],
    )
    .unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn monitor_node_3_non_atom_node_is_badarg() {
    let err = call(
        "monitor_node",
        3,
        &[Term::from(1i64), atom_term("true"), nil()],
    )
    .unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn monitor_node_3_non_boolean_flag_is_badarg() {
    let err = call(
        "monitor_node",
        3,
        &[atom_term("node@host"), atom_term("maybe"), nil()],
    )
    .unwrap_err();
    assert_eq!(err.class, Class::Error);
}
