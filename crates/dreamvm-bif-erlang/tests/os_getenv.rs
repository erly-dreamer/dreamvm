//! Behavioural tests for `os:getenv/{1,2}`.
//!
//! The tests cannot call `std::env::set_var` (forbidden by the `unsafe-code`
//! gate -- ADR 0009) and so use existing host env state instead: `PATH` for
//! the hit case (always set on Unix), and a deliberately-unset
//! `DREAMVM_TEST_GETENV_*` name for the miss case. Hit results are checked
//! via charlist flattening rather than exact-value equality (whatever PATH
//! contains).

use dreamvm_bif_erlang::BifTable;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn charlist(s: &str) -> Term {
    let mut acc = nil();
    for ch in s.chars().rev() {
        acc = Term(Repr::Cons(Box::new((Term::from(ch as i64), acc))));
    }
    acc
}

fn call_os(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("os", func, args.len() as u32)
        .unwrap_or_else(|| panic!("os:{func}/{} not registered", args.len()));
    table.dispatch(bif_ref, args).map(|br| match br {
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

fn flatten_charlist(t: &Term) -> Option<String> {
    let mut out = String::new();
    let mut cur = t.clone();
    loop {
        match cur.into_repr() {
            Repr::Nil => return Some(out),
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                let n = match head.into_repr() {
                    Repr::Int(n) => n,
                    _ => return None,
                };
                out.push(char::from_u32(n as u32)?);
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// An env var name that is essentially guaranteed never to be set in the
/// host process. Used for the miss path; if this fails it means someone is
/// running tests with a deliberately-poisoned env.
const MISS_NAME: &str = "DREAMVM_TEST_GETENV_UNSET_a8c3f0d2_PROBABLY_NEVER_SET";

/// Skip-marker for the hit-path tests when `PATH` is somehow not set. CI
/// and local dev both set it; an unset PATH means the host is not viable.
fn assume_path_is_set() -> Option<String> {
    std::env::var("PATH").ok()
}

#[test]
fn getenv_1_returns_charlist_value_for_set_var() {
    let Some(host_path) = assume_path_is_set() else {
        eprintln!("skipping: PATH not set in test environment");
        return;
    };
    let t = BifTable::new();
    let got = call_os(&t, "getenv", &[charlist("PATH")]).expect("getenv/1");
    let got_str = flatten_charlist(&got).expect("PATH must be a charlist");
    assert_eq!(
        got_str, host_path,
        "os:getenv must return the same value std::env::var sees"
    );
}

#[test]
fn getenv_1_returns_false_for_unset_var() {
    let t = BifTable::new();
    let got = call_os(&t, "getenv", &[charlist(MISS_NAME)]).expect("getenv/1");
    assert_eq!(got, atom_term("false"));
}

#[test]
fn getenv_1_accepts_binary_var_name() {
    let Some(host_path) = assume_path_is_set() else {
        eprintln!("skipping: PATH not set");
        return;
    };
    let t = BifTable::new();
    let arg = Term(Repr::Binary(b"PATH".to_vec()));
    let got = call_os(&t, "getenv", &[arg]).expect("getenv/1");
    assert_eq!(flatten_charlist(&got).as_deref(), Some(host_path.as_str()));
}

#[test]
fn getenv_1_empty_charlist_is_badarg() {
    let t = BifTable::new();
    let err = call_os(&t, "getenv", &[nil()]).expect_err("empty name must be badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn getenv_1_non_string_arg_is_badarg() {
    let t = BifTable::new();
    let err = call_os(&t, "getenv", &[Term::from(42i64)]).expect_err("integer name must be badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn getenv_2_returns_default_on_miss() {
    let default = charlist("the-default");
    let t = BifTable::new();
    let got = call_os(&t, "getenv", &[charlist(MISS_NAME), default.clone()]).expect("getenv/2");
    assert_eq!(got, default);
}

#[test]
fn getenv_2_returns_value_on_hit_ignoring_default() {
    let Some(host_path) = assume_path_is_set() else {
        eprintln!("skipping: PATH not set");
        return;
    };
    let t = BifTable::new();
    let got = call_os(
        &t,
        "getenv",
        &[charlist("PATH"), charlist("ignored-default")],
    )
    .expect("getenv/2");
    assert_eq!(flatten_charlist(&got).as_deref(), Some(host_path.as_str()));
}

// ---------------------------------------------------------------------------
// erlang:pre_loaded/0 -- separate from os:getenv but parked here because the
// same test file already wires the BifTable + atom helpers, and adding a
// dedicated tests/erlang_pre_loaded.rs for one assertion would be busywork.
// Pins iter 36's correction from `[]` to the four effectively-preloaded
// modules DREAM treats as always-present.
// ---------------------------------------------------------------------------

#[test]
fn pre_loaded_returns_dreams_effectively_preloaded_set() {
    let t = BifTable::new();
    let bif_ref = t
        .lookup("erlang", "pre_loaded", 0)
        .expect("erlang:pre_loaded/0 registered");
    let result_br = t.dispatch(bif_ref, &[]).expect("pre_loaded dispatch");
    let result = match result_br {
        dreamvm_error::BifReturn::Term(t) => t,
        _ => panic!("expected BifReturn::Term"),
    };

    // Walk the list, collect the atom names.
    let mut names: Vec<String> = Vec::new();
    let mut cur = result;
    loop {
        match cur.into_repr() {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                match head.into_repr() {
                    Repr::Atom(a) => names.push(a.atom().as_str().to_owned()),
                    other => panic!("pre_loaded entries must be atoms, got {other:?}"),
                }
                cur = tail;
            }
            other => panic!("pre_loaded must return a proper list, got {other:?}"),
        }
    }
    names.sort();
    let mut expected: Vec<String> = ["erlang", "erts_internal", "init", "erl_prim_loader"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    expected.sort();
    assert_eq!(
        names, expected,
        "pre_loaded must include DREAM's effectively-preloaded set"
    );
}
