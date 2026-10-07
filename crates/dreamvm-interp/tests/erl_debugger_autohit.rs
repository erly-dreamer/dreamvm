//! `erl_debugger` AUTO-HIT differential test (OTP 28+ line-breakpoint debugger).
//!
//! The companion to `erl_debugger_attach`: that test drives the hit via an
//! explicit `erts_internal:breakpoint/4` call; THIS test proves the AUTO-HIT
//! path -- a line breakpoint installed purely via `erl_debugger:breakpoint/3`
//! (with NO explicit `erts_internal:breakpoint/4` anywhere in the source) must
//! suspend a worker that RUNS the instrumented line. That is exactly what a
//! `+beam_debug_info`-compiled module's executable line does in OTP (the
//! emulator's `i_enabled_line_breakpoint` calls `erts_internal:breakpoint(M, F,
//! A, Line)` with the current function's MFA -- `beam_bp.c`
//! `erts_line_breakpoint_hit__prepare_call`). DREAM's `line`-marker hook
//! (`ProcessImpl::op_line_marker`) checks the debugger's line-breakpoint
//! registry on each `line` marker and fires the identical notify + suspend path.
//!
//! OTP 29.0.5 oracle (verified live, `erlc +beam_debug_info` + `erl +D`):
//!   erl_debugger_autohit_test:run/0 ->
//!     {true, {erl_debugger_autohit_test, target, 1}, 26, suspended, 43}
//!
//! The fixture is compiled with `+beam_debug_info` (recipe
//! fixtures/autohit_gen/gen.escript) so line 26 carries the debug_line markers
//! the OTP line debugger installs on; DREAM installs on its ordinary line-marker
//! for the same line.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "erl_debugger_autohit_test";

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

#[test]
fn debugger_autohit_line_breakpoint_suspends_and_resumes() {
    let mut harness = Harness::new();
    harness.configure_debugger(true);
    harness
        .load_fixture(FIXTURE)
        .expect("erl_debugger_autohit_test fixture must load");

    let result = harness
        .run_scheduled_etf(FIXTURE, "run", &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("run/0 raised: {e}"));

    // {true, {erl_debugger_autohit_test, target, 1}, 26, suspended, 43}
    let mfa = Term::Tuple(vec![atom(FIXTURE), atom("target"), integer(1)]);
    let expected = Term::Tuple(vec![
        atom("true"),
        mfa,
        integer(26),
        atom("suspended"),
        integer(43),
    ]);

    assert_eq!(
        result, expected,
        "an erl_debugger:breakpoint/3-installed line breakpoint must auto-fire \
         when the worker runs the line (no explicit erts_internal:breakpoint/4): \
         the debugger observes {{breakpoint, Pid, {{M,target,1}}, 26, Resume}}, \
         the worker suspends until Resume() fires, then returns target(21)=43 \
         (differential vs OTP 29.0.5 +beam_debug_info +D)"
    );
}

#[test]
fn debugger_autohit_restores_live_heap_roots_after_collection() {
    // Pinned OTP 29.0.5 +D returns all true root, trace and disable verdicts.
    // Its disassembly retains Live=3 before live_target/3 builds the tuple.
    let mut harness = Harness::new();
    harness.configure_debugger(true);
    harness
        .load_fixture(FIXTURE)
        .expect("auto-hit fixture loads");
    let result = harness
        .run_scheduled_etf(FIXTURE, "traced_live_roots", &[])
        .result
        .map(portable)
        .unwrap_or_else(|error| match error {
            dreamvm::VmError::CallError(error) => match *error {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stacktrace) = exception.into_parts();
                    panic!(
                        "traced_live_roots/0 raised {class:?}: {:?}, stacktrace: {:?}",
                        portable(reason),
                        portable(stacktrace),
                    )
                }
                error => panic!("traced_live_roots/0 failed: {error}"),
            },
            error => panic!("traced_live_roots/0 failed: {error}"),
        });
    assert_eq!(
        result,
        Term::Tuple(vec![
            Term::Tuple(vec![atom("true"); 6]),
            Term::Tuple(vec![atom("true"); 2]),
            Term::Tuple(vec![atom("true"); 2]),
        ]),
        "auto-hit preserves live roots and traces the loaded helper call and ok return"
    );
}

/// `erl_debugger:breakpoint/3` on a NOT-LOADED module returns
/// `{error, {badkey, Module}}` (the OTP taxonomy verdict supplied by the
/// interpreter's `try_intercept_erl_debugger_breakpoint_badkey`).
///
/// OTP 29.0.5 oracle (`erl +D`):
///   erl_debugger_autohit_test:badkey/0 ->
///     {error, {badkey, no_such_module_xyzzy}}
#[test]
fn debugger_breakpoint_badkey_on_unloaded_module() {
    let mut harness = Harness::new();
    harness.configure_debugger(true);
    harness
        .load_fixture(FIXTURE)
        .expect("erl_debugger_autohit_test fixture must load");

    let result = harness
        .run_scheduled_etf(FIXTURE, "badkey", &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("badkey/0 raised: {e}"));

    // {error, {badkey, no_such_module_xyzzy}}
    let expected = Term::Tuple(vec![
        atom("error"),
        Term::Tuple(vec![atom("badkey"), atom("no_such_module_xyzzy")]),
    ]);

    assert_eq!(
        result, expected,
        "erl_debugger:breakpoint/3 on an unloaded module must return \
         {{error, {{badkey, Module}}}} (differential vs OTP 29.0.5 +D)"
    );
}
