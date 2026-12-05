//! `erlang:port_info/1,2` reports a port's registered name, as OTP does.

#![cfg(feature = "ports")]

use std::time::Duration;

use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

#[test]
fn a_registered_port_reports_its_name_through_port_info() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(include_bytes!("../../fixtures/port_name_probe.beam").to_vec()),
    )
    .expect("VM boots");
    let observed = vm
        .node()
        .eval_blocking::<OwnedTerm, OwnedTerm>(
            "port_name_probe",
            "registered_name",
            &[],
            Duration::from_secs(10),
        )
        .expect("probe runs");
    // OTP 29.1.2 prints
    // {{registered_name,port_name_probe_port},{registered_name,port_name_probe_port},[],false}.
    let named = (atom("registered_name"), atom("port_name_probe_port"));
    assert_eq!(
        observed
            .decode::<((Atom, Atom), (Atom, Atom), Vec<Atom>, bool)>()
            .expect("probe shape"),
        (named.clone(), named, Vec::new(), false)
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
