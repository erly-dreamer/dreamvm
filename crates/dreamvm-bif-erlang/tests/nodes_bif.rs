//! Tests for `erlang:nodes/{0,1,2}`.
//!
//! Post-Phase-3 hardening sweep: iter 46 implemented these as
//! "always returns `[]`" stubs, but BEAM-compat dictates that
//! `nodes(this)` and `nodes(known)` return `[node()]` even on a
//! non-distributed VM. The hardening commit (`3d44613`) corrected
//! the variants; this regression net pins the BEAM-compat shape
//! so a future single-node simplification cannot quietly re-empty
//! the `this` / `known` results.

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

/// `[nonode@nohost]` -- the single-element list the `this` / `known`
/// variants must return on a non-distributed VM.
fn just_self() -> Term {
    list_of(&[atom_term("nonode@nohost")])
}

// ---------------------------------------------------------------------------
// erlang:nodes/0
// ---------------------------------------------------------------------------

#[test]
fn nodes_0_returns_empty_list() {
    // nodes() == nodes(visible). DREAM single-node has no peers.
    let r = call("nodes", 0, &[]).unwrap();
    assert_eq!(r, nil());
}

// ---------------------------------------------------------------------------
// erlang:nodes/1
// ---------------------------------------------------------------------------

#[test]
fn nodes_1_visible_is_empty() {
    let r = call("nodes", 1, &[atom_term("visible")]).unwrap();
    assert_eq!(r, nil());
}

#[test]
fn nodes_1_connected_is_empty() {
    let r = call("nodes", 1, &[atom_term("connected")]).unwrap();
    assert_eq!(r, nil());
}

#[test]
fn nodes_1_hidden_is_empty() {
    let r = call("nodes", 1, &[atom_term("hidden")]).unwrap();
    assert_eq!(r, nil());
}

#[test]
fn nodes_1_this_includes_self() {
    // BEAM-compat: nodes(this) returns [node()] -- the local node.
    let r = call("nodes", 1, &[atom_term("this")]).unwrap();
    assert_eq!(r, just_self());
}

#[test]
fn nodes_1_known_includes_self() {
    // BEAM-compat: nodes(known) returns the union of `this` (just the
    // local node) and any nodes we've ever seen (zero in single-node).
    let r = call("nodes", 1, &[atom_term("known")]).unwrap();
    assert_eq!(r, just_self());
}

#[test]
fn nodes_1_unknown_atom_is_badarg() {
    let err = call("nodes", 1, &[atom_term("bogus")]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn nodes_1_non_atom_non_list_is_badarg() {
    let err = call("nodes", 1, &[Term::from(42i64)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn nodes_1_empty_list_returns_empty() {
    let r = call("nodes", 1, &[nil()]).unwrap();
    assert_eq!(r, nil());
}

#[test]
fn nodes_1_list_of_non_self_types_is_empty() {
    let arg = list_of(&[atom_term("visible"), atom_term("hidden")]);
    let r = call("nodes", 1, &[arg]).unwrap();
    assert_eq!(r, nil());
}

#[test]
fn nodes_1_list_including_self_type_includes_self_once() {
    // `[this, visible]` should include self once (not duplicated).
    let arg = list_of(&[atom_term("this"), atom_term("visible")]);
    let r = call("nodes", 1, &[arg]).unwrap();
    assert_eq!(r, just_self());
}

#[test]
fn nodes_1_list_known_and_this_includes_self_once() {
    // Two self-including types still produce a single-element list.
    let arg = list_of(&[atom_term("known"), atom_term("this")]);
    let r = call("nodes", 1, &[arg]).unwrap();
    assert_eq!(r, just_self());
}

#[test]
fn nodes_1_list_with_unknown_atom_is_badarg() {
    let arg = list_of(&[atom_term("visible"), atom_term("bogus")]);
    let err = call("nodes", 1, &[arg]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn nodes_1_list_with_non_atom_element_is_badarg() {
    let arg = cons(Term::from(42i64), nil());
    let err = call("nodes", 1, &[arg]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

// ---------------------------------------------------------------------------
// erlang:nodes/2
// ---------------------------------------------------------------------------

fn empty_map() -> Term {
    Term::map_from_pairs(vec![])
}

#[test]
fn nodes_2_visible_with_empty_opts_is_empty() {
    let r = call("nodes", 2, &[atom_term("visible"), empty_map()]).unwrap();
    assert_eq!(r, nil());
}

#[test]
fn nodes_2_this_wraps_self_with_empty_info_map() {
    let r = call("nodes", 2, &[atom_term("this"), empty_map()]).unwrap();
    // Expected: [{nonode@nohost, #{}}].
    let entry = Term(Repr::Tuple(Box::new(vec![
        atom_term("nonode@nohost"),
        empty_map(),
    ])));
    assert_eq!(r, list_of(&[entry]));
}

#[test]
fn nodes_2_known_wraps_self_with_empty_info_map() {
    let r = call("nodes", 2, &[atom_term("known"), empty_map()]).unwrap();
    let entry = Term(Repr::Tuple(Box::new(vec![
        atom_term("nonode@nohost"),
        empty_map(),
    ])));
    assert_eq!(r, list_of(&[entry]));
}

#[test]
fn nodes_2_non_map_opts_is_badarg() {
    // Opts must be a map; nil() is a list, not a map.
    let err = call("nodes", 2, &[atom_term("visible"), nil()]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}
