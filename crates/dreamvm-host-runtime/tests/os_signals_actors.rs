//! A Rust-only VM that owns the process's OS signals traps them for Rust.

#![cfg(all(unix, feature = "actors", not(feature = "beam-core")))]

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{OsSignal, ShutdownOutcome, Vm, VmConfig};

#[test]
fn a_rust_only_vm_that_owns_the_signals_traps_them() {
    let vm = Vm::start_blocking(VmConfig::new().os_signals(true)).expect("owning VM boots");
    let (tx, rx) = mpsc::channel();
    let trap = vm
        .node()
        .trap_signal(OsSignal::Usr1, move |signal| {
            let _ = tx.send(signal);
        })
        .expect("SIGUSR1 traps");
    let status = std::process::Command::new("kill")
        .args(["-USR1", &std::process::id().to_string()])
        .status()
        .expect("kill runs");
    assert!(status.success());
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(OsSignal::Usr1));
    drop(trap);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
