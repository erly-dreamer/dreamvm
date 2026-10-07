//! `erl_debugger` attach / breakpoint-hit / suspend / resume differential test
//! (OTP 28+ process debugger, gaps #272-273).
//!
//! A debugger process registers itself, a worker hits a breakpoint (by calling
//! `erts_internal:breakpoint/4` -- exactly what a compiler-instrumented
//! executable line emits), the worker SUSPENDS in the pure-Erlang
//! `breakpoint/4` resume-receive while the debugger is notified via
//! `erts_internal:notify_breakpoint_hit/3`, and the debugger resumes it by
//! firing the `Resume()` closure. The worker then completes.
//!
//! OTP 29.0.5 oracle (verified live, `erlc` + `erl +D -noshell`):
//!   erl_debugger_attach_test:run/0 ->
//!     {true, {erl_debugger_attach_test, target, 1}, 42, suspended, completed}
//!
//! The `+D` flag (debugger support) is required on OTP for
//! `erl_debugger:register/1`; DREAM explicitly enables debugger support for
//! this oracle.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "erl_debugger_attach_test";

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

#[test]
fn debugger_attach_hit_suspend_resume() {
    let mut harness = Harness::new();
    harness.configure_debugger(true);
    harness
        .load_fixture(FIXTURE)
        .expect("erl_debugger_attach_test fixture must load");

    let result = harness
        .run_scheduled_etf(FIXTURE, "run", &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("run/0 raised: {e}"));

    // {true, {erl_debugger_attach_test, target, 1}, 42, suspended, completed}
    let mfa = Term::Tuple(vec![atom(FIXTURE), atom("target"), integer(1)]);
    let expected = Term::Tuple(vec![
        atom("true"),
        mfa,
        integer(42),
        atom("suspended"),
        atom("completed"),
    ]);

    assert_eq!(
        result, expected,
        "debugger must observe the {{breakpoint, Pid, {{M,F,A}}, Line, Resume}} \
         event, the worker must suspend until Resume() fires, then complete \
         (differential vs OTP 29.0.5 +D)"
    );
}

#[test]
fn debugger_registration_session_and_stale_target_match_otp() {
    let mut harness = Harness::new();
    harness.configure_debugger(true);
    harness
        .load_fixture(FIXTURE)
        .expect("erl_debugger_attach_test fixture must load");
    let result = harness
        .run_scheduled_etf(FIXTURE, "registration_probe", &[])
        .result
        .map(portable)
        .unwrap_or_else(|error| panic!("registration_probe/0 raised: {error}"));
    // Captured from these committed bytes on OTP 29.0.5 with +D:
    // erl_debugger_attach_test:registration_probe() returns eight true values.
    let expected = Term::Tuple(vec![atom("true"); 8]);
    assert_eq!(
        result, expected,
        "debugger registration must match OTP 29.0.5 +D"
    );
}

#[test]
fn debugger_breakpoint_narrowed_line_preserves_original_error_term() {
    let mut harness = Harness::new();
    harness.configure_debugger(true);
    harness
        .load_fixture(FIXTURE)
        .expect("attach fixture must load");
    harness
        .load_fixture("erl_debugger_breakpoints_test")
        .expect("instrumented breakpoint fixture must load");
    let result = harness
        .run_scheduled_etf(
            FIXTURE,
            "breakpoint_probe",
            &[atom("erl_debugger_breakpoints_test"), integer(36)],
        )
        .result
        .map(portable)
        .unwrap_or_else(|error| panic!("breakpoint_probe/2 raised: {error}"));
    // Captured from these committed bytes on OTP 29.0.5 with +D:
    // breakpoint_probe(erl_debugger_breakpoints_test, 36) returns five true values.
    assert_eq!(result, Term::Tuple(vec![atom("true"); 5]));
}
