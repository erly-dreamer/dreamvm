//! Regression for the `rebar_parallel:pool` worker shape: a worker
//! process runs `erlang:apply(Task, Args)` where `Task` is a closure
//! capturing an app-dir string. On DREAM this raised `{badfun, "<appdir>"}`:
//! the captured string leaked into the fun slot of the apply.
//!
//! `rebar_compiler_dag:populate_sources/5` builds the pool with
//! `rebar_parallel:pool(fun erlang:apply/2, [], ...)` (WorkF = the external
//! fun `fun erlang:apply/2`, WArgs = `[]`), then sends each worker a 0-arity
//! closure capturing the source app-dir string; the worker evaluates
//! `WorkF(Task, WArgs)` = `erlang:apply(Task, [])`.
//!
//! OTP 29.0.5 oracle (verified live, `erlc` + `erl -noshell`):
//!   run/0    -> {new,{deps,"/tmp/cmp-dream2",[a,b]}}
//!   apply2/0 -> {ok,"/tmp/cmp-dream2"}
//!   direct/0 -> {ok,"/tmp/cmp-dream2"}

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "parallel_pool_apply_test";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("parallel_pool_apply_test fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

/// Build the Erlang string (charlist) "/tmp/cmp-dream2".
fn appdir_charlist() -> Term {
    let mut list = Term::Nil;
    for &b in b"/tmp/cmp-dream2".iter().rev() {
        list = cons(integer(b as i64), list);
    }
    list
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

#[test]
fn pool_worker_applies_string_capturing_closure() {
    // {new, {deps, "/tmp/cmp-dream2", [a, b]}}
    let ab = cons(atom("a"), cons(atom("b"), Term::Nil));
    let deps = Term::Tuple(vec![atom("deps"), appdir_charlist(), ab]);
    let expected = Term::Tuple(vec![atom("new"), deps]);
    assert_eq!(
        run("run"),
        expected,
        "pool worker erlang:apply(Closure, []) of a string-capturing closure \
         must return the closure body, not raise {{badfun, <appdir>}}"
    );
}

/// Same pool shape as `run/0`, but the worker wraps the apply in a
/// `try ... catch C:Rsn` so a failure surfaces as `{caught, Class, Reason}`
/// instead of a parent receive timeout. Pre-fix this returned
/// `{caught, error, {badfun, fun erlang:apply/2}}` -- the captured
/// `fun erlang:apply/2`, invoked via `call_fun2`, missed the apply intercept.
#[test]
fn pool_worker_apply_does_not_raise_badfun() {
    // {ok, {new, {deps, "/tmp/cmp-dream2", [a, b]}}}
    let ab = cons(atom("a"), cons(atom("b"), Term::Nil));
    let deps = Term::Tuple(vec![atom("deps"), appdir_charlist(), ab]);
    let new = Term::Tuple(vec![atom("new"), deps]);
    let expected = Term::Tuple(vec![atom("ok"), new]);
    assert_eq!(
        run("run_catch"),
        expected,
        "fun erlang:apply/2 invoked via call_fun2 must dispatch the captured \
         closure, not raise {{badfun, fun erlang:apply/2}}"
    );
}

#[test]
fn cross_process_erlang_apply2_of_closure() {
    let expected = Term::Tuple(vec![atom("ok"), appdir_charlist()]);
    assert_eq!(run("apply2"), expected);
}

#[test]
fn cross_process_direct_closure_apply() {
    let expected = Term::Tuple(vec![atom("ok"), appdir_charlist()]);
    assert_eq!(run("direct"), expected);
}
