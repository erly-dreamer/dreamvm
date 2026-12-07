//! Callbacks of a view linked into the host that call BEAM code and services.
#![forbid(unsafe_code)]

#[path = "lifecycle/driver.rs"]
mod driver;
#[path = "lifecycle/protocol.rs"]
mod protocol;
#[path = "lifecycle/view.rs"]
mod view;

use dreamvm::prelude::*;

#[test]
fn linked_callbacks_await_on_the_phoenix_process_in_separate_vms() {
    let scratch = tempfile::tempdir().unwrap();
    let first = Vm::start_blocking(VmConfig::new()).unwrap();
    let second = Vm::start_blocking(VmConfig::new()).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| driver::assert_lifecycle(&first, "first", scratch.path()));
        scope.spawn(|| driver::assert_lifecycle(&second, "second", scratch.path()));
    });
    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
}
