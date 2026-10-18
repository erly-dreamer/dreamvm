//! A node halt returns a typed result to its embedding host.

#[test]
fn scheduled_entry_returns_halt_status_across_its_execution_thread() {
    let mut vm = dreamvm::Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "standalone_entry_status",
    ))
    .expect("load the real halt entry");
    let host_pid = std::process::id();
    let result = vm.run_scheduled("standalone_entry_status", "halt_nonzero", &[]);
    assert!(matches!(result, Err(dreamvm::VmError::HaltRequested(17))));
    // Reaching this assertion proves that the library did not exit its host.
    assert_eq!(std::process::id(), host_pid);
}
