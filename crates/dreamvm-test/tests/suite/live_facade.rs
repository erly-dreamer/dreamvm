//! Message assertions and process control over a running scheduler. A
//! `Node::send` lands in the facade's native sink process; the facade reads it
//! back through the same public API an external test uses.
//!
//! The tests are synchronous (`#[test]`) because the VM runtime must not be
//! dropped inside an async context. Async `Node::send` calls are driven through
//! a local runtime's `block_on` rather than an `#[tokio::test]` body.

use std::time::{Duration, Instant};

use dreamvm_test::{LiveVm, TestVmError, Vm};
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

    // Nothing else is pending.
    vm.assert_no_message(Duration::from_millis(50));

    // A second message round-trips independently.
    rt.block_on(node.send(vm.sink(), &7_i64))
        .expect("send again");
    assert_eq!(vm.assert_received_within::<i64>(Duration::from_secs(2)), 7);
}

#[test]
fn receive_reports_timeout_and_decode_failures_without_panicking() {
    let vm = LiveVm::new();

    let timeout = vm
        .receive::<i64>(Duration::from_millis(10))
        .expect_err("an idle sink should time out");
    assert!(matches!(
        timeout,
        TestVmError::ReceiveTimeout { timeout }
            if timeout == Duration::from_millis(10)
    ));

    let rt = rt();
    rt.block_on(vm.node().send(vm.sink(), "not an integer".to_owned()))
        .expect("send mismatched value");
    assert!(matches!(
        vm.receive::<i64>(Duration::from_secs(1)),
        Err(TestVmError::Decode(_))
    ));
}

#[test]
fn try_receive_reports_an_empty_sink_without_an_error() {
    let vm = LiveVm::new();

    assert!(matches!(vm.try_receive::<i64>(), Ok(None)));
}

#[test]
fn loaded_modules_survive_the_transition_to_a_live_vm() {
    let mut configured = Vm::new();
    configured
        .load_beam(dreamvm_test_support::fixtures::fixture_bytes("factorial"))
        .expect("factorial fixture loads");

    let vm = LiveVm::start(configured).expect("configured live VM starts");
    let result: i64 = vm
        .node()
        .eval_blocking("factorial", "fact", &[5_i64], Duration::from_secs(1))
        .expect("loaded module remains available to the live runtime");

    assert_eq!(result, 120);
}

#[test]
fn kill_removes_a_process_so_messages_no_longer_reach_it() {
    let vm = LiveVm::start(Vm::new()).expect("empty live VM starts");
    let node = vm.node().clone();
    let rt = rt();

    // Alive: a message reaches the sink.
    rt.block_on(node.send(vm.sink(), &1_i64)).expect("send");
    assert_eq!(vm.assert_received::<i64>(), 1);

    // Kill the sink process. Its registered name is freed on exit and its
    // native endpoint closes, so the facade reports a stopped sink rather than
    // confusing process death with an empty live mailbox. The exit signal is
    // asynchronous, so wait for the endpoint to close.
    vm.kill(&vm.sink_pid()).expect("request sink termination");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match vm.try_receive::<i64>() {
            Err(TestVmError::SinkStopped) => break,
            Ok(None) if Instant::now() < deadline => std::thread::yield_now(),
            other => panic!("the killed sink must report SinkStopped, got {other:?}"),
        }
    }

    // The registered name is gone, so a later send cannot revive or deliver to
    // the dead sink.
    let _ = rt.block_on(node.send(vm.sink(), &2_i64));
    assert!(
        matches!(vm.try_receive::<i64>(), Err(TestVmError::SinkStopped)),
        "a send to a killed process must not revive its native endpoint"
    );
    assert!(
        node.whereis("dreamvm_test_sink").is_none(),
        "the killed sink's registered name is released"
    );
}
