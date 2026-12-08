//! An autoloaded module whose `on_load` fails answers `ensure_loaded` with the
//! refusal and leaves later calls undefined.

use std::time::Duration;

use dreamvm_host_runtime::{EvalError, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn failed_on_load_answers_ensure_loaded_and_leaves_calls_undef() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let apps = tempfile::tempdir().expect("application directory");
    let ebin = apps.path().join("on_load_refused-0/ebin");
    std::fs::create_dir_all(&ebin).expect("create code path");
    std::fs::write(
        ebin.join("on_load_refused.beam"),
        include_bytes!("../../fixtures/on_load_refused.beam"),
    )
    .expect("stage the module");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .library_dir(apps.path()),
    )
    .expect("VM boots");
    let node = vm.node();

    let loaded = node
        .eval_blocking::<_, OwnedTerm>("code", "ensure_loaded", &[atom("on_load_refused")], TIMEOUT)
        .expect("ensure_loaded answers instead of retrying the load");
    assert_eq!(
        loaded.decode::<(Atom, Atom)>().unwrap(),
        (atom("error"), atom("on_load_failure"))
    );

    let called =
        node.eval_blocking::<OwnedTerm, OwnedTerm>("on_load_refused", "hello", &[], TIMEOUT);
    assert!(matches!(called, Err(EvalError::Undef { .. })), "{called:?}");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn host_load_reports_a_refused_on_load() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm =
        Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib"))).expect("VM boots");
    let node = vm.node();

    let loaded =
        node.load_beam_bytes_blocking(include_bytes!("../../fixtures/on_load_refused.beam"));
    assert!(
        matches!(
            &loaded,
            Err(EvalError::Raised { reason, .. }) if reason.as_atom() == Some(atom("on_load_failure"))
        ),
        "{loaded:?}"
    );
    let called =
        node.eval_blocking::<OwnedTerm, OwnedTerm>("on_load_refused", "hello", &[], TIMEOUT);
    assert!(matches!(called, Err(EvalError::Undef { .. })), "{called:?}");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn host_load_reports_a_load_that_meets_a_running_on_load() {
    const SLOW: &[u8] = include_bytes!("../../fixtures/on_load_slow.beam");
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm =
        Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib"))).expect("VM boots");
    let node = vm.node().clone();

    // The first load waits about a second for its `on_load` to accept it.
    let first = std::thread::spawn(move || node.load_beam_bytes_blocking(SLOW));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while vm.node().whereis("on_load_slow_running").is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the first image's on_load starts"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let started = std::time::Instant::now();
    let second = vm.node().load_beam_bytes_blocking(SLOW);
    assert!(
        matches!(
            &second,
            Err(EvalError::Raised { reason, .. }) if reason.as_atom() == Some(atom("pending_on_load"))
        ),
        "{second:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the rejection comes back at once"
    );
    let first = first.join().expect("first load thread");
    assert_eq!(
        first.expect("the first load completes"),
        atom("on_load_slow")
    );
    let hello = vm
        .node()
        .eval_blocking::<OwnedTerm, Atom>("on_load_slow", "hello", &[], TIMEOUT)
        .expect("the loaded module answers");
    assert_eq!(hello, atom("world"));

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
