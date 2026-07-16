//! The `public_key` OS CA cache belongs to one VM.
//!
//! Two persistent schedulers remain live while calls are interleaved. This
//! catches a process-wide cache: clearing VM B after VM A loads would return
//! `true`, and VM A's subsequent clear would return `false`.

use dreamvm::Vm;
use dreamvm_host_runtime::{SchedulerRuntime, ShutdownOutcome};
use dreamvm_test_fixtures::fixture_bytes;
use erly_symbols::Atom;
use std::time::Duration;

fn boot() -> SchedulerRuntime {
    let mut vm = Vm::new();
    vm.load_bytes(fixture_bytes("cacerts_vm_isolation_probe"))
        .expect("load CA-cache probe");
    SchedulerRuntime::spawn(vm.build_persistent_scheduler()).expect("scheduler runtime starts")
}

fn fixture_path() -> String {
    format!(
        "{}/../dreamvm-bif-crypto/tests/fixtures/cacerts_bundle.pem",
        env!("CARGO_MANIFEST_DIR")
    )
}

#[test]
fn sibling_vms_do_not_share_the_public_key_ca_cache() {
    let vm_a = boot();
    let vm_b = boot();

    let loaded: Atom = vm_a
        .node()
        .eval_blocking(
            "cacerts_vm_isolation_probe",
            "load",
            &[fixture_path()],
            Duration::from_secs(2),
        )
        .expect("load VM A's CA cache");
    assert_eq!(loaded.as_str(), "ok");

    let b_was_loaded: Atom = vm_b
        .node()
        .eval_blocking(
            "cacerts_vm_isolation_probe",
            "clear",
            &[] as &[String],
            Duration::from_secs(2),
        )
        .expect("clear VM B's CA cache");
    assert_eq!(
        b_was_loaded.as_str(),
        "false",
        "VM B must start with its own empty CA cache"
    );

    let a_was_loaded: Atom = vm_a
        .node()
        .eval_blocking(
            "cacerts_vm_isolation_probe",
            "clear",
            &[] as &[String],
            Duration::from_secs(2),
        )
        .expect("clear VM A's CA cache");
    assert_eq!(
        a_was_loaded.as_str(),
        "true",
        "clearing VM B must not clear VM A's CA cache"
    );

    assert_eq!(vm_a.shutdown(), ShutdownOutcome::Drained);
    assert_eq!(vm_b.shutdown(), ShutdownOutcome::Drained);
}
