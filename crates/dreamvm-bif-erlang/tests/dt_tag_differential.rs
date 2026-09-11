//! Default-runtime differential evidence for OTP's no-probe dynamic-trace tags.
//!
//! The expected values are pinned to OTP 29.0.5 and
//! `erts/emulator/beam/bif.c`: without `USE_VM_PROBES`, `dt_spread_tag/1`
//! accepts either boolean and returns `true`, while `dt_restore_tag/1` accepts
//! only that `true` token. Invalid arguments raise `error:badarg`.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::Class;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid test atom"))
}

fn call(function: &str, argument: Term) -> Result<Term, dreamvm_error::Exception> {
    let entry = BIF_REGISTRY
        .iter()
        .find(|entry| entry.module == "erlang" && entry.function == function && entry.arity == 1)
        .unwrap_or_else(|| panic!("missing erlang:{function}/1"));
    (entry.func)(&[argument]).into_sync_result()
}

fn assert_true(result: Result<Term, dreamvm_error::Exception>) {
    let value = result.expect("OTP-valid tracing tag must return");
    assert!(
        matches!(value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "true"),
        "no-probe tracing tag result must be true"
    );
}

fn assert_badarg(result: Result<Term, dreamvm_error::Exception>) {
    let exception = result.expect_err("invalid tracing tag must raise");
    assert_eq!(exception.class, Class::Error);
    assert!(
        matches!(exception.value.view(), ReprView::Atom(atom) if atom.atom().as_str() == "badarg"),
        "invalid tracing tag must raise error:badarg"
    );
}

#[test]
fn no_probe_spread_accepts_both_booleans_and_returns_true() {
    assert_true(call("dt_spread_tag", atom("true")));
    assert_true(call("dt_spread_tag", atom("false")));
    assert_badarg(call("dt_spread_tag", atom("undefined")));
    assert_badarg(call("dt_spread_tag", Term::from(1_i64)));
}

#[test]
fn no_probe_restore_accepts_only_the_spread_token() {
    assert_true(call("dt_restore_tag", atom("true")));
    assert_badarg(call("dt_restore_tag", atom("false")));
    assert_badarg(call("dt_restore_tag", atom("undefined")));
    assert_badarg(call("dt_restore_tag", Term::from(1_i64)));
}
