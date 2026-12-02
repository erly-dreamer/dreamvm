//! Leak bound for cold handles: `atomics` and `counters` arrays live only while a
//! term names them, so a churn of short-lived processes that each allocate and
//! exit returns the VM resource table to where it started. Runs the committed
//! `cold_handle_churn.beam` fixture against installed OTP (ADR 0008).

use std::time::{Duration, Instant};

use dreamvm_test::{Atom, LiveVm, Vm};

const PROCESSES: i64 = 200;

#[test]
fn spawned_processes_release_their_atomics_and_counters() {
    let Ok(mut vm) = Vm::with_otp() else {
        eprintln!("skipping: installed OTP not found");
        return;
    };
    vm.load_beam(dreamvm_test_support::fixtures::fixture_bytes(
        "cold_handle_churn",
    ))
    .expect("cold_handle_churn.beam must load");
    let live = LiveVm::start(vm).expect("start the churn VM");
    let table = dreamvm_host_runtime::internal_seams::node_core(live.node()).resource_table();
    let _ = live.drain_resource_finalizers();
    let start = table.live_count();

    let done: Atom = live
        .node()
        .eval_blocking(
            "cold_handle_churn",
            "run",
            (PROCESSES,),
            Duration::from_secs(60),
        )
        .expect("every churn process allocates and exits");
    assert_eq!(done.as_str(), "ok");

    // Exited heaps release their custody; finalizers drain on the schedulers.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let _ = live.drain_resource_finalizers();
        let live_count = table.live_count();
        if live_count == start {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{} cold handles outlived {PROCESSES} exited processes (started at {start})",
            live_count - start
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(table.pending_count(), 0);
}
