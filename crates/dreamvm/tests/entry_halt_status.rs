//! A node halt returns a typed result to its embedding host.

#[test]
fn scheduled_entry_returns_halt_status_across_its_execution_thread() {
    let otp =
        dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP must be installed");
    otp.require_pinned_version().expect("fixture OTP pin");
    let mut vm = dreamvm::Vm::new();
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP wrapper code path"),
    ));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "standalone_entry_status",
    ))
    .expect("load the real halt entry");
    let result = vm.run_scheduled("standalone_entry_status", "halt_nonzero", &[]);
    assert!(
        matches!(&result, Err(dreamvm::VmError::HaltRequested(17))),
        "actual entry result: {result:?}"
    );
}
