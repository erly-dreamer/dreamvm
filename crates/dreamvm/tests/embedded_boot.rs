//! The persistent embedded boot (v0.8 C3): `Vm::build_persistent_scheduler`
//! (the boot wiring, layer 7) composed with `SchedulerRuntime::spawn` (the persistent
//! wrapper + `Node`, layer 8).
//!
//! Proves the whole path an off-VM embedder takes: load modules into a `Vm`,
//! build a persistent scheduler from it, keep it alive on its own thread, and
//! `eval` real MFAs through the `Node` -- getting typed Rust values back. Uses a
//! committed `.beam` fixture (deterministic, no erlc), and drives TWO evals to
//! prove the scheduler PERSISTS across calls (the first runner exits; the
//! scheduler stays alive for the next).

use dreamvm::Vm;
use dreamvm_host_runtime::{SchedulerRuntime, ShutdownOutcome};
use dreamvm_test_fixtures::fixture_bytes;
use std::time::Duration;

#[test]
fn runtime_boot_evals_real_mfas_through_the_node_and_persists() {
    let mut vm = Vm::new();
    vm.load_bytes(fixture_bytes("arith")).expect("load arith");

    let scheduler = vm
        .build_persistent_scheduler()
        .expect("scheduler seed activation");
    let runtime = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");

    // arith:add(20, 22) == 42, evaluated off-VM and decoded into an i64.
    let sum: i64 = runtime
        .node()
        .eval_blocking("arith", "add", &[20_i64, 22], Duration::from_secs(1))
        .expect("eval add/2");
    assert_eq!(sum, 42);

    // A SECOND eval on the SAME running VM: the scheduler persisted across the
    // first runner's exit.
    let diff: i64 = runtime
        .node()
        .eval_blocking("arith", "sub", &[50_i64, 8], Duration::from_secs(1))
        .expect("eval sub/2");
    assert_eq!(diff, 42);

    assert_eq!(runtime.shutdown(), ShutdownOutcome::Drained);
}
