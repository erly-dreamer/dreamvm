//! The persistent-VM facade cluster (v0.8 C3): assert_received / assert_no_message
//! / drain / kill over a REAL running scheduler, nothing mocked. A `Node::send`
//! lands in the facade's sink process; the facade reads it back and asserts.
//!
//! The tests are synchronous (`#[test]`) because the VM runtime must not be
//! dropped inside an async context. Async `Node::send` calls are driven through
//! a local runtime's `block_on` rather than an `#[tokio::test]` body.

use dreamvm_test::{LiveVm, Vm};
use tokio::runtime::Runtime;

fn rt() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

#[test]
fn assert_received_reads_a_message_and_assert_no_message_confirms_quiet() {
    let vm = LiveVm::default();
    let node = vm.node().clone();
    let rt = rt();

    // Send a message to the sink; the facade reads it back typed.
    rt.block_on(node.send(vm.sink(), &42_i64))
        .expect("send to sink");
    let got: i64 = vm.assert_received();
    assert_eq!(got, 42);

    // After the drain quiesces, nothing else is pending.
    vm.drain();
    vm.assert_no_message();

    // A second message round-trips independently.
    rt.block_on(node.send(vm.sink(), &7_i64))
        .expect("send again");
    assert_eq!(vm.assert_received::<i64>(), 7);
}

#[test]
fn loaded_modules_survive_the_transition_to_a_live_vm() {
    let mut configured = Vm::new();
    configured
        .load_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
        .expect("factorial fixture loads");

    let vm = LiveVm::start(configured);
    let result: i64 = vm
        .node()
        .eval_blocking("factorial", "fact", &[5_i64])
        .expect("loaded module remains available to the live runtime");

    assert_eq!(result, 120);
}

#[test]
fn kill_removes_a_process_so_messages_no_longer_reach_it() {
    let vm = LiveVm::start(Vm::new());
    let node = vm.node().clone();
    let rt = rt();

    // Alive: a message reaches the sink.
    rt.block_on(node.send(vm.sink(), &1_i64)).expect("send");
    assert_eq!(vm.assert_received::<i64>(), 1);

    // Kill the sink process. Its registered name is freed on exit, so a
    // subsequent send by name resolves to nothing and drops.
    vm.kill(vm.sink_pid());
    vm.drain();
    rt.block_on(node.send(vm.sink(), &2_i64))
        .expect("send to dead");
    vm.drain();
    assert!(
        vm.try_received::<i64>().is_none(),
        "a message to a killed process must not be delivered"
    );
}
