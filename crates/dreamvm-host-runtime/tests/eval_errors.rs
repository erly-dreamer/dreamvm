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
