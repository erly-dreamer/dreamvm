//! A stopped VM releases its Rustler runtime and process directory: neither
//! the code server's module-load hook nor the directory's subsystems keep
//! them alive once the VM is gone.

#![cfg(feature = "beam-std")]
#![forbid(unsafe_code)]

extern crate dreamvm_rustler_shim as rustler;

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_host_runtime::core_vm::VmIsolate;
use dreamvm_host_runtime::{Vm, VmConfig};

#[rustler::nif]
fn teardown_probe() -> i64 {
    1
}

rustler::init!("rustler_vm_teardown_probe");

/// Waits briefly for `freed` to hold; teardown may finish on another thread.
fn eventually(freed: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !freed() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

#[test]
fn a_stopped_vm_isolate_frees_its_rustler_lease_and_directory() {
    let vm = VmIsolate::new();
    let lease = Arc::downgrade(&vm.rustler_lease().expect("the Rustler adapter is linked"));
    let dir = Arc::downgrade(vm.dir());
    let _ = vm.stop();
    assert!(eventually(|| lease.strong_count() == 0), "lease freed");
    assert!(eventually(|| dir.strong_count() == 0), "directory freed");
}

#[test]
fn a_dropped_vm_isolate_frees_its_rustler_lease_and_directory() {
    let vm = VmIsolate::new();
    let lease = Arc::downgrade(&vm.rustler_lease().expect("the Rustler adapter is linked"));
    let dir = Arc::downgrade(vm.dir());
    drop(vm);
    assert!(eventually(|| lease.strong_count() == 0), "lease freed");
    assert!(eventually(|| dir.strong_count() == 0), "directory freed");
}

#[test]
fn a_stopped_sdk_vm_frees_its_process_directory() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let dir =
        Arc::downgrade(dreamvm_host_runtime::internal_seams::node_core(vm.node()).directory());
    let _ = vm.stop_blocking();
    assert!(eventually(|| dir.strong_count() == 0), "directory freed");
}
