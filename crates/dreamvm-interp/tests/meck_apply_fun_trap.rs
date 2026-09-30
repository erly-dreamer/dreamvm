//! meck/proper apply_fun trap+resume (#183/#132).
//!
//! meck and property-test frameworks build FUNs dynamically and apply them via
//! `apply/2`, `erlang:apply/3`, or a direct `Fun(Args)`. A mocked fun (or the
//! gen_server it delegates to) frequently BLOCKS in a `receive`. The applied
//! fun must SUSPEND on the empty mailbox and RESUME with its captured env +
//! X-registers intact when the message arrives -- identical to a direct-call
//! trap+resume. A fun-apply is just a call shape; a trap inside it is a plain
//! call-frame suspend, not a special case.
//!
//! Mechanism check (why "already satisfied"): the bytecode `call_fun` /
//! `call_fun2` regular-closure arm and the `apply/2` intercept both push a
//! NORMAL `ReturnFrame` (return_ip = caller ip+1) and jump to the closure
//! label -- byte-for-byte the direct-call shape. When the closure body parks on
//! `receive` (`DispatchStep::Wait` -> `WaitingForMessage`), the whole process
//! state (call_stack, x_regs, y_stack) is saved and resumed at the LoopRec
//! label with that normal frame intact; on `Return` the frame pops back to the
//! caller. There is no separate apply-fun trap path for the meck shape: the
//! sentinel / `pending_apply_fun` machinery is only for NATIVE HO BIFs that
//! re-enter `dispatch_loop` on the Rust stack (ssl:filter_cipher_suites,
//! ets:foldl, maps:update_with), which meck does not use. These tests pin that
//! the bytecode fun-apply trap+resume matches OTP 29.0.5.
//!
//! OTP 29.0.5 oracle (verified live, `erlc +deterministic` + `erl -noshell`):
//!   apply2_receive/0        -> 108
//!   direct_receive/0        -> 108
//!   apply3_to_fun_receive/0 -> 108
//!   nested_apply_receive/0  -> 108
//!   meck_style_dynamic/0    -> 42
//!   multi_resume/0          -> 15

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "meck_apply_fun_trap_test";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("meck_apply_fun_trap_test fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

#[test]
fn apply2_of_trapping_fun_suspends_and_resumes() {
    // apply(Fun, []) of a receive-blocking fun capturing Base=100; the worker
    // parks inside the applied fun, the parent delivers {go, 8}, the fun
    // resumes and returns Base + 8. A correct 108 proves both the resume
    // re-enters the applied fun AND the captured env (Base) survived the trap.
    assert_eq!(
        run("apply2_receive"),
        integer(108i64),
        "apply/2 of a trapping fun must suspend on the empty mailbox and resume \
         with its captured env intact (OTP 29.0.5: 108)"
    );
}

#[test]
fn direct_fun_apply_trap_is_the_oracle() {
    // Control: the direct `Fun()` (call_fun2) trap+resume path. apply/2 above
    // must match this exactly.
    assert_eq!(
        run("direct_receive"),
        integer(108i64),
        "direct Fun() of a trapping fun must suspend + resume (OTP 29.0.5: 108)"
    );
}

#[test]
fn apply3_reaching_a_fun_apply_traps_and_resumes() {
    // erlang:apply(?MODULE, run, [TrapFun]) -- an MFA apply/3 that dispatches
    // into run/1, which fun-applies the trapping fun. The apply/3 -> call_fun
    // chain must suspend + resume like a direct call.
    assert_eq!(
        run("apply3_to_fun_receive"),
        integer(108i64),
        "apply/3 reaching a fun-apply that traps must suspend + resume \
         (OTP 29.0.5: 108)"
    );
}

#[test]
fn nested_fun_apply_frames_survive_the_trap() {
    // apply/2 of a fun that itself apply/2's the inner trapping fun: TWO normal
    // call frames sit on the stack across the suspend. Both must survive and
    // unwind correctly on resume.
    assert_eq!(
        run("nested_apply_receive"),
        integer(108i64),
        "nested fun-apply frames must survive the trap and unwind on resume \
         (OTP 29.0.5: 108)"
    );
}

#[test]
fn meck_style_dynamic_dispatch_traps_and_resumes() {
    // The exact meck mock shape: a runtime list of {Key, Fun} expectations,
    // matched by a runtime key, then applied; the matched fun traps in receive
    // and computes from the delivered arg (6 * 7 = 42).
    assert_eq!(
        run("meck_style_dynamic"),
        integer(42i64),
        "a dynamically-dispatched meck-style mock fun must trap + resume \
         (OTP 29.0.5: 42)"
    );
}

#[test]
fn applied_fun_resumes_across_two_sequential_traps() {
    // The applied fun traps TWICE (two sequential receives), accumulating
    // across both suspend/resume cycles through the same applied-fun frame
    // (10 + 5 = 15). Proves repeated resume, not just a single wake.
    assert_eq!(
        run("multi_resume"),
        integer(15i64),
        "an applied fun that traps twice must resume across both cycles \
         (OTP 29.0.5: 15)"
    );
}
