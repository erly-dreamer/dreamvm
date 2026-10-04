//! Password-NIF compatibility runs expensive work away from scheduler slots.
//!
//! The fixture is ordinary OTP-compiled bytecode. It calls the exact dirty-CPU
//! MFAs from bcrypt_elixir 3.3.2 and argon2_elixir 4.1.3, while a second BEAM
//! process remains runnable on the same scheduler.

use std::time::Duration;

use dreamvm::Vm;
use dreamvm_host_runtime::{SchedulerRuntime, ShutdownOutcome};
use dreamvm_test_fixtures::fixture_bytes;
use erly_symbols::Atom;

const CALL_TIMEOUT: Duration = Duration::from_secs(20);

fn boot() -> SchedulerRuntime {
    let mut vm = Vm::new();
    // Captured-function spawn and library calls execute their genuine OTP wrappers.
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    vm.configure_code_path(dreamvm::CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code path"),
    ));
    vm.load_bytes(fixture_bytes("password_bcrypt_stub"))
        .expect("load bcrypt NIF wrapper stub");
    vm.load_bytes(fixture_bytes("password_argon2_stub"))
        .expect("load Argon2 NIF wrapper stub");
    vm.load_bytes(fixture_bytes("password_fairness_probe"))
        .expect("load password fairness probe");
    SchedulerRuntime::spawn(
        vm.build_persistent_scheduler()
            .expect("scheduler seed activation"),
    )
    .expect("scheduler runtime starts")
}

#[test]
fn password_nif_bytes_outputs_and_errors_match_the_pinned_packages() {
    let vm = boot();

    let result: Atom = vm
        .node()
        .eval_blocking(
            "password_fairness_probe",
            "parity",
            &[] as &[String],
            CALL_TIMEOUT,
        )
        .expect("run deterministic package oracle");
    assert_eq!(result.as_str(), "ok");

    assert_eq!(vm.shutdown(), ShutdownOutcome::Drained);
}

#[test]
fn bcrypt_and_argon2_hash_and_verify_let_other_processes_run() {
    let vm = boot();

    for function in [
        "bcrypt_hash_with_progress",
        "bcrypt_verify_with_progress",
        "argon2_hash_with_progress",
        "argon2_verify_with_progress",
    ] {
        let (result, ticks): (Atom, i64) = vm
            .node()
            .eval_blocking(
                "password_fairness_probe",
                function,
                &[] as &[String],
                CALL_TIMEOUT,
            )
            .unwrap_or_else(|error| panic!("{function} failed: {error}"));
        assert_eq!(result.as_str(), "ok", "{function} returned unexpectedly");
        assert!(
            ticks > 0,
            "{function} must park while its password work runs"
        );
    }

    assert_eq!(vm.shutdown(), ShutdownOutcome::Drained);
}

#[test]
fn killing_a_password_caller_does_not_resume_it_with_worker_output() {
    let vm = boot();

    let result: Atom = vm
        .node()
        .eval_blocking(
            "password_fairness_probe",
            "cancelled_bcrypt_discards_output",
            &[] as &[String],
            CALL_TIMEOUT,
        )
        .expect("kill a parked bcrypt caller");
    assert_eq!(result.as_str(), "ok");

    assert_eq!(vm.shutdown(), ShutdownOutcome::Drained);
}
