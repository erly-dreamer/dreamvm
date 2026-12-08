//! Message assertions and process control over a running scheduler. A
//! `Node::send` lands in the facade's native sink process; the facade reads it
//! back through the same public API an external test uses.
//!
//! The tests are synchronous (`#[test]`) because the VM runtime must not be
//! dropped inside an async context. Async `Node::send` calls are driven through
//! a local runtime's `block_on` rather than an `#[tokio::test]` body.

use std::time::{Duration, Instant};

use dreamvm_test::{DecodeError, LiveVm, TestVmError, Vm};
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

    // Nothing else is pending. A window this short only checks the idle path;
    // a delivery inside the window is covered by its own test below.
    vm.assert_no_message(Duration::from_millis(50));

    // A second message round-trips independently.
    rt.block_on(node.send(vm.sink(), &7_i64))
        .expect("send again");
    assert_eq!(vm.assert_received_within::<i64>(Duration::from_secs(2)), 7);
}

#[test]
fn assert_no_message_fails_when_a_message_lands_during_the_window() {
    let vm = LiveVm::default();
    let node = vm.node().clone();
    let sink = vm.sink();

    // Deliver 100 ms into a 400 ms window. The quiet assertion must still be
    // listening when the message lands -- an early return would let the
    // delivery pass unnoticed and the panic below would never fire.
    let sender = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        node.send_blocking(sink, 99_i64)
            .expect("delivery during the quiet window");
    });
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        vm.assert_no_message(Duration::from_millis(400));
    }));
    sender.join().expect("background sender finishes");

    assert!(
        outcome.is_err(),
        "a delivery during the quiet window must fail assert_no_message"
    );
    // The rejected delivery was consumed by the window; the sink is alive and
    // quiet again.
    assert!(matches!(vm.try_receive::<i64>(), Ok(None)));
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
    let decode_failure = vm
        .receive::<i64>(Duration::from_secs(1))
        .expect_err("a mismatched value must decode-fail, not panic");
    let TestVmError::ReceiveMismatch {
        term,
        source: error,
    } = &decode_failure
    else {
        panic!("expected TestVmError::ReceiveMismatch, got {decode_failure:?}");
    };
    assert_eq!(
        term.decode::<String>().expect("original term"),
        "not an integer"
    );
    assert!(
        matches!(error, DecodeError::WrongType { expected, actual }
            if *expected == "i64" && *actual == "binary"),
        "the decoder must name the expected integer kind and the delivered \
         term kind, got {error}"
    );

    // A decode failure consumes the delivered message, and the sink stays
    // usable for a correctly typed one.
    rt.block_on(vm.node().send(vm.sink(), &7_i64))
        .expect("send valid value after the rejected decode");
    assert_eq!(
        vm.receive::<i64>(Duration::from_secs(1))
            .expect("receive after a rejected decode"),
        7
    );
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
        .eval_blocking("factorial", "fact", [5_i64], Duration::from_secs(1))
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

    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        vm.assert_no_message(Duration::from_secs(1));
    }))
    .expect_err("a stopped sink must fail the quiet assertion");
    assert_eq!(
        stopped.downcast_ref::<String>(),
        Some(&TestVmError::SinkStopped.to_string())
    );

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

    // Killing an already-dead local process on a still-running VM is an OTP no-op,
    // never a false SchedulerStopped error.
    vm.kill(&vm.sink_pid())
        .expect("killing an already-dead local PID must succeed as a no-op");
}

#[test]
fn kill_rejects_mismatched_creation_even_on_same_node_name() {
    let vm = LiveVm::new();
    let sink = vm.sink_pid();
    let stale_creation = sink.creation().wrapping_add(1);
    let foreign_incarnation = dreamvm_test::Pid::new(
        sink.node().clone(),
        sink.id(),
        sink.serial(),
        stale_creation,
    );
    let err = vm
        .kill(&foreign_incarnation)
        .expect_err("PID with mismatched creation must be rejected");
    assert!(
        matches!(err, TestVmError::NotLocalPid(ref pid) if pid == &foreign_incarnation),
        "expected NotLocalPid for mismatched creation, got {err:?}"
    );
}

#[test]
fn live_vm_untyped_call_load_and_checked_deadlines_work() {
    let vm = LiveVm::new();
    let dir = tempfile::tempdir().expect("tempdir");
    let beam_path = dir.path().join("arith.beam");
    std::fs::write(
        &beam_path,
        dreamvm_test_support::fixtures::fixture_bytes("arith"),
    )
    .expect("write arith.beam");

    let loaded = vm.load(&beam_path).expect("LiveVm::load from file");
    assert_eq!(loaded.as_str(), "arith");

    let sum = vm
        .call(
            "arith",
            "add",
            &[
                dreamvm_test::OwnedTerm::from_i64(20),
                dreamvm_test::OwnedTerm::from_i64(22),
            ],
        )
        .expect("LiveVm::call");
    assert_eq!(sum.decode::<i64>().unwrap(), 42);

    let max_sum: i64 = vm
        .call_typed_with_timeout("arith", "add", (19_i32, 23_i64), Duration::MAX)
        .expect("Duration::MAX must not panic");
    assert_eq!(max_sum, 42);

    let zero_timeout = vm
        .call_with_timeout("arith", "add", &[], Duration::ZERO)
        .expect_err("Duration::ZERO must time out");
    assert!(matches!(
        zero_timeout,
        TestVmError::CallTimeout { timeout } if timeout == Duration::ZERO
    ));
}
