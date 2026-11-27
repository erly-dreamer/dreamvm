//! A process loading a module waits for the load's answer even when mail
//! arrives meanwhile.
//!
//! The embedded runtime runs `code:load_binary/3` in the calling process, which
//! parks until the code coordinator answers. The loaded module's `on_load`
//! function mails the caller while it is parked, fails, and a second load
//! succeeds. The mail must not resume the call early: re-run before its answer
//! existed, it staged the load again, and that duplicate's answer was then
//! taken as the second load's. Before the second load's `on_load` succeeds,
//! another process calls into the module and gets mail while it waits: it
//! resumes once, after `on_load` succeeds, with its mail still queued.
//! `dream_code_load_caller_mail_diff` checks the expected answers against
//! pinned OTP.

use std::time::Duration;

use dreamvm_test::{LiveVm, TestVmError, Vm};

#[test]
fn mail_from_on_load_leaves_the_loading_call_waiting_for_its_answer() {
    let mut vm = match Vm::with_otp() {
        Ok(vm) => vm,
        Err(TestVmError::NoOtpRoot) => {
            eprintln!("SKIP: no OTP toolchain (set DREAMVM_OTP_ROOT or put `erl` on PATH)");
            return;
        }
        Err(e) => panic!("unexpected error resolving OTP: {e}"),
    };
    vm.load_beam(dreamvm_test_support::fixtures::fixture_bytes(
        "code_load_caller_mail",
    ))
    .expect("load the loading probe");
    let live = LiveVm::start(vm).expect("start the runtime");
    let target = dreamvm_test_support::fixtures::fixture_bytes("code_load_caller_mail_target");
    let agrees: bool = live
        .node()
        .eval_blocking(
            "code_load_caller_mail",
            "agrees",
            &[target.to_vec()],
            Duration::from_secs(10),
        )
        .expect("both loads answer");
    assert!(
        agrees,
        "each load runs on_load once and gets its own answer"
    );
}
