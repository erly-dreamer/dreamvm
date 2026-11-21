//! Eval failures keep the exact exception and name the right cause.

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_host_runtime::{EvalError, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn eval_errors_follow_the_raised_exception() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm =
        Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib"))).expect("VM boots");
    let node = vm.node();

    // A raised reason arrives as the exact term.
    let reason = OwnedTerm::encode(&(atom("bad"), 1_i64)).expect("reason");
    let raised = node.eval_blocking::<_, OwnedTerm>("erlang", "error", &[reason], TIMEOUT);
    let Err(EvalError::Raised { class, reason }) = raised else {
        panic!("expected a raise, got {raised:?}");
    };
    assert_eq!(class.as_str(), "error");
    assert_eq!(reason.decode::<(Atom, i64)>().unwrap(), (atom("bad"), 1));

    // exit(timeout) from the callee is a raise, not an eval deadline.
    let exited = node.eval_blocking::<_, OwnedTerm>("erlang", "exit", &[atom("timeout")], TIMEOUT);
    assert!(
        matches!(&exited, Err(EvalError::Raised { class, reason })
            if class.as_str() == "exit" && reason.as_atom() == Some(atom("timeout"))),
        "{exited:?}"
    );

    // Only a missing evaluated function is Undef; an undef deeper down is a raise.
    let missing = node.eval_blocking::<OwnedTerm, OwnedTerm>("no_such_mod", "f", &[], TIMEOUT);
    assert!(
        matches!(missing, Err(EvalError::Undef { .. })),
        "{missing:?}"
    );
    let nested = node.eval_blocking::<_, OwnedTerm>(
        "erlang",
        "apply",
        &[
            OwnedTerm::from_atom(atom("no_such_mod")),
            OwnedTerm::from_atom(atom("f")),
            OwnedTerm::encode(&Vec::<i64>::new()).expect("[]"),
        ],
        TIMEOUT,
    );
    assert!(
        matches!(&nested, Err(EvalError::Raised { reason, .. })
            if reason.as_atom() == Some(atom("undef"))),
        "{nested:?}"
    );

    // The eval deadline itself is Timeout.
    let slow = node.eval_blocking::<_, OwnedTerm>(
        "timer",
        "sleep",
        &[5_000_i64],
        Duration::from_millis(50),
    );
    assert!(matches!(slow, Err(EvalError::Timeout)), "{slow:?}");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn an_undef_inside_an_autoloaded_module_is_a_raise() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let apps = tempfile::tempdir().expect("application directory");
    let ebin = apps.path().join("undef_inside-0/ebin");
    std::fs::create_dir_all(&ebin).expect("create code path");
    std::fs::write(
        ebin.join("undef_inside.beam"),
        include_bytes!("../fixtures/undef_inside.beam"),
    )
    .expect("stage the module");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .library_dir(apps.path()),
    )
    .expect("VM boots");

    // The evaluated function exists once autoloaded; its own call is what fails.
    let raised =
        vm.node()
            .eval_blocking::<OwnedTerm, OwnedTerm>("undef_inside", "call", &[], TIMEOUT);
    assert!(
        matches!(&raised, Err(EvalError::Raised { reason, .. })
            if reason.as_atom() == Some(atom("undef"))),
        "{raised:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn safe_binary_to_term_requires_an_active_export() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(include_bytes!("../fixtures/safe_export_probe.beam").to_vec()),
    )
    .expect("VM boots");
    let result = vm
        .node()
        .eval_blocking::<OwnedTerm, OwnedTerm>("safe_export_probe", "run", &[], TIMEOUT)
        .expect("probe runs");
    assert_eq!(
        result.decode::<(Atom, bool, bool)>().unwrap(),
        (atom("badarg"), true, true)
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
