//! An autoloaded module whose `on_load` fails answers its waiting calls once.

#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_host_runtime::{EvalError, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn failed_on_load_answers_ensure_loaded_and_calls_once() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let apps = tempfile::tempdir().expect("application directory");
    let ebin = apps.path().join("on_load_refused-0/ebin");
    std::fs::create_dir_all(&ebin).expect("create code path");
    std::fs::write(
        ebin.join("on_load_refused.beam"),
        include_bytes!("../fixtures/on_load_refused.beam"),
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
