//! The 2-arg `raise` instruction OTP emits at a `try ... after ... end`
//! handler (`{bif,raise,...,[Trace,Value],_}`, opcode `i_raise`) must
//! RE-RAISE THE IN-FLIGHT EXCEPTION'S CLASS, not whatever sits in X[0].
//!
//! When the `after` block does real work (a `send`, not a trivial `ok`), the
//! compiler reuses X[0] as a scratch register for the `after` body, clobbering
//! the class atom `try_case` parked there. OTP's `i_raise` recovers the class
//! from the in-flight exception via `erts_sanitize_freason`
//! (`beam_common.c:1089`), NOT from X[0]. A VM that reads the clobbered X[0]
//! mis-classifies an `exit`/`throw` re-raise as `error` -- which is exactly the
//! corruption that turned `gen_server`'s `{stop, normal, Reply, State}` exit
//! into a spurious `{normal, Stacktrace}` crash report + linked-caller kill.
//!
//! This test fails against the pre-fix interpreter: `exit_normal/0` would
//! return `{error, {normal, _}}` (or similar) instead of `{exit, normal}`.
//!
//! OTP 29.0.5 oracle (verified live, `erlc` + `escript`):
//!   exit_normal/0  -> {exit, normal}
//!   exit_reason/0  -> {exit, my_reason}
//!   throw_reason/0 -> {throw, my_thrown}
//!   error_reason/0 -> {error, my_error}

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "try_after_reraise_class";

fn run(function: &str) -> Term {
    run_with_args(function, &[])
}

fn run_with_args(function: &str, args: &[Term]) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("try_after_reraise_class fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, args)
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

fn class_reason(class: &str, reason: Term) -> Term {
    Term::Tuple(vec![atom(class), reason])
}

/// `exit:normal` re-raised through a `try ... after Side end` keeps class
/// `exit` -- the regression that broke `gen_server` `{stop, normal, ...}`.
#[test]
fn exit_normal_keeps_exit_class_through_after_block() {
    assert_eq!(
        run("exit_normal"),
        class_reason("exit", atom("normal")),
        "exit:normal re-raised after a side-effecting `after` block must stay \
         class `exit` (OTP i_raise recovers class from the in-flight \
         exception, not the clobbered X[0])"
    );
}

/// A non-normal `exit` reason is likewise preserved as class `exit`.
#[test]
fn exit_reason_keeps_exit_class_through_after_block() {
    assert_eq!(
        run("exit_reason"),
        class_reason("exit", atom("my_reason")),
        "exit:my_reason must re-raise as class exit, not error"
    );
}

/// `throw` re-raised through the same handler keeps class `throw`.
#[test]
fn throw_keeps_throw_class_through_after_block() {
    assert_eq!(
        run("throw_reason"),
        class_reason("throw", atom("my_thrown")),
        "throw:my_thrown must re-raise as class throw, not error"
    );
}

/// `error` is the control: it must stay class `error` (the pre-fix code
/// already got this right, since the fallback was always `error`).
#[test]
fn error_keeps_error_class_through_after_block() {
    assert_eq!(
        run("error_reason"),
        class_reason("error", atom("my_error")),
        "error:my_error must re-raise as class error"
    );
}

/// The real compiled try around each recursive child retains every outer catch
/// while the child runs, then returns normally through the nested continuations.
/// The one-frame call is the small control; the repeat wrapper is tail recursive.
#[test]
fn nested_try_normal_returns_cover_deep_and_shallow_controls() {
    assert_eq!(
        run_with_args("nested_try", &[integer(256)]),
        integer(256),
        "deep nested try calls return through all retained catch continuations"
    );
    assert_eq!(
        run("nested_try_shallow_control"),
        integer(1),
        "one nested catch is the shallow control"
    );
    assert_eq!(
        run_with_args("repeat_nested_try", &[integer(2), integer(128)]),
        Term::Tuple(vec![atom("done"), integer(128), integer(2)]),
        "the tail-recursive consumer repeats real nested-try calls"
    );
}
