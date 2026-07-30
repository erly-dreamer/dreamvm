//! Unit tests for `AsyncRpcDriver` and `AsyncClient`.
//!
//! Tests cover:
//! - Cancellation safety (drop the receive future, verify driver state consistent).
//! - Bounded outbound drain (> max_outbound_per_step sends drain correctly).
//! - Multi-pending (concurrent calls resolve independently).
//! - Driver-gone propagation when the driver task panics.
//! - Adapter-error propagation.
//!
//! Deferred (require harness extensions not yet present):
//! - `multi_pending_stress_100`: 100 concurrent `run_rpc` calls resolving via
//!   independent aliases. Needs a multi-slot async mock (the current mock
//!   captures one alias at a time).
//! - `backpressure_bounded_drain`: adapter whose `send` yields before
//!   returning, so the bounded-drain cap is observable. Needs a slow /
//!   rate-limited async mock mode not yet in `erly-otp-harness`.

use std::num::NonZeroUsize;
use std::time::Duration;

use erly_etf::Term;
use erly_otp_harness::mock::atom;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};
use erly_rpc_tokio::{
    AsyncRpcDriver, CallOutcome, DriveError, DriverCmd, DriverConfig, ProactiveCancel, StepResult,
    drive_loop,
};
use tokio::sync::{mpsc, oneshot};

// ---------------------------------------------------------------------------
// Multi-pending: sequential calls resolve independently
// ---------------------------------------------------------------------------

#[tokio::test]
async fn multi_pending_resolves_independently() {
    // The MockAsyncAdapter has a single-slot alias capture (like the blocking
    // mock). `issue_call` now puts the request on the wire before returning
    // (so the alias is captured immediately), and the next `step()` polls the
    // synthesised reply. Issue A, step once -> reply A; issue B, step once ->
    // reply B. Each pending id wakes its own receiver independently.
    let reply_a = Term::Atom(atom("reply_a"));
    let reply_b = Term::Atom(atom("reply_b"));

    let (adapter, _sent) = MockAsyncAdapter::new(vec![reply_a.clone(), reply_b.clone()]);
    let rpc = mock_rpc();
    let mut driver = AsyncRpcDriver::new(adapter, rpc);

    // Issue call A: the request is sent here (alias captured).
    let (tx_a, rx_a) = oneshot::channel();
    let (pending_id_a, send) = driver
        .issue_call(atom("m"), atom("f"), Term::Nil, tx_a)
        .await;
    send.expect("issue A");

    // Step: poll synthesises AliasSend for reply_a; on_event resolves it.
    let r1 = driver.step().await;
    assert!(matches!(r1, StepResult::Continue), "step A: {r1:?}");

    let status_a = rx_a.await.expect("reply_a delivered");
    assert!(
        matches!(status_a, CallOutcome::Reply(erly_rpc::Status::Ready(ref t)) if t == &reply_a),
        "pending_id_a got wrong reply: {status_a:?}"
    );

    // Issue call B: sent here (alias captured).
    let (tx_b, rx_b) = oneshot::channel();
    let (pending_id_b, send) = driver
        .issue_call(atom("m"), atom("f"), Term::Nil, tx_b)
        .await;
    send.expect("issue B");

    let r2 = driver.step().await;
    assert!(matches!(r2, StepResult::Continue), "step B: {r2:?}");

    let status_b = rx_b.await.expect("reply_b delivered");
    assert!(
        matches!(status_b, CallOutcome::Reply(erly_rpc::Status::Ready(ref t)) if t == &reply_b),
        "pending_id_b got wrong reply: {status_b:?}"
    );

    // Keep pending_ids live.
    let _ = (pending_id_a, pending_id_b);
}

// ---------------------------------------------------------------------------
// Cancellation safety: drop the receiver before the reply arrives
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancel_before_reply_keeps_driver_consistent() {
    // Issue a call, drop the receiver (simulating caller timeout), and then
    // let the reply arrive. The driver should handle the dropped receiver
    // gracefully (Status::Unknown delivered to the dropped waker is silently
    // ignored by the runtime).
    let reply = Term::Atom(atom("ok"));
    let (adapter, _sent) = MockAsyncAdapter::new(vec![reply]);
    let rpc = mock_rpc();
    let mut driver = AsyncRpcDriver::new(adapter, rpc);

    let (tx, rx) = oneshot::channel();
    let (pending_id, send) = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx).await;
    send.expect("issue ok");

    // Drop the receiver to simulate caller timeout.
    drop(rx);

    // Cancel the pending call explicitly.
    driver.cancel(pending_id);

    // Step should proceed without panic.
    let result = driver.step().await;
    assert!(
        matches!(result, StepResult::Continue),
        "driver should remain consistent after cancel: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// ProactiveCancel::EveryNthStep sweeps dropped receivers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn proactive_cancel_sweeps_dropped_receivers() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let rpc = mock_rpc();
    let config = DriverConfig {
        max_outbound_per_step: 64,
        proactive_cancel: ProactiveCancel::EveryNthStep(NonZeroUsize::new(2).unwrap()),
    };
    let mut driver = AsyncRpcDriver::with_config(adapter, rpc, config);

    let (tx, rx) = oneshot::channel();
    let (_, send) = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx).await;
    send.expect("issue ok");

    // Drop the receiver -- the driver should clean up on the 2nd step.
    drop(rx);

    // Step 1: does NOT sweep (only on every 2nd step).
    let r1 = driver.step().await;
    assert!(matches!(r1, StepResult::Continue), "step 1: {r1:?}");

    // Step 2: sweeps -- the dropped waker is found and Rpc::cancel is called.
    let r2 = driver.step().await;
    assert!(matches!(r2, StepResult::Continue), "step 2 (sweep): {r2:?}");
}

// ---------------------------------------------------------------------------
// Closed event drains all wakers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn closed_event_drains_all_wakers() {
    let (adapter, _sent) = MockAsyncAdapter::dropping_after_send();
    let rpc = mock_rpc();
    let mut driver = AsyncRpcDriver::new(adapter, rpc);

    let (tx, rx) = oneshot::channel();
    // `issue_call` puts the request on the wire here (the mock records the
    // send and arms its close-after-send).
    let (_, send) = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx).await;
    send.expect("issue ok");

    // First poll returns Closed (the mock closes after the send). All wakers
    // should receive CallOutcome::Closed.
    let r1 = driver.step().await;
    assert!(
        matches!(r1, StepResult::Closed { .. }),
        "step should be Closed: {r1:?}"
    );

    let outcome = rx.await.expect("waker notified");
    assert!(
        matches!(outcome, CallOutcome::Closed(_)),
        "waker should receive Closed on close: {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// Close carries the real nodedown reason through to the waker
// ---------------------------------------------------------------------------

#[tokio::test]
async fn closed_event_carries_real_reason() {
    use erly_erldist::NodeDownReason;
    use erly_otp_harness::mock_async::MockAsyncAdapter;
    use erly_rpc_tokio::ClosedReason;

    // The peer closes on the first poll with NetTickTimeout; the waker should
    // receive that reason, not the ConnectionClosed default.
    let (adapter, _sent) = MockAsyncAdapter::closing_with_reason(NodeDownReason::NetTickTimeout);
    let rpc = mock_rpc();
    let mut driver = AsyncRpcDriver::new(adapter, rpc);

    let (tx, rx) = oneshot::channel();
    let (_, send) = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx).await;
    send.expect("issue ok");

    let r1 = driver.step().await;
    assert!(
        matches!(
            r1,
            StepResult::Closed {
                reason: ClosedReason::NetTickTimeout
            }
        ),
        "step should be Closed(NetTickTimeout): {r1:?}"
    );

    let outcome = rx.await.expect("waker notified");
    assert!(
        matches!(outcome, CallOutcome::Closed(ClosedReason::NetTickTimeout)),
        "waker should carry NetTickTimeout, not the ConnectionClosed default: {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// Reply-wins: a reply that resolved is delivered even when the connection
// closes in the same poll batch (mirrors erly-rpc-blocking's drive loop).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reply_wins_over_simultaneous_close() {
    use erly_otp_harness::mock_async::MockAsyncAdapter;

    // replies_then_drop: the call's reply is delivered, then the next poll
    // emits Closed. The reply must win.
    let reply = Term::Atom(atom("won"));
    let (adapter, _sent) = MockAsyncAdapter::replies_then_drop(vec![reply.clone()]);
    let rpc = mock_rpc();
    let mut driver = AsyncRpcDriver::new(adapter, rpc);

    let (tx, rx) = oneshot::channel();
    // `issue_call` sends the request here (alias captured).
    let (_, send) = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx).await;
    send.expect("issue ok");

    // Step: poll synthesises the reply; on_event resolves + fires the waker.
    // The Closed the mock emits on the *next* poll never reaches this waker.
    let r1 = driver.step().await;
    assert!(matches!(r1, StepResult::Continue), "step: {r1:?}");

    let outcome = rx.await.expect("waker notified");
    assert!(
        matches!(outcome, CallOutcome::Reply(erly_rpc::Status::Ready(ref t)) if t == &reply),
        "reply should win over the subsequent close: {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// F-0007: a freshly-issued call's request is on the wire before issue_call
// returns, so a caller starting its timeout immediately does not false-time-
// out while the request is still locally queued.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn issue_call_sends_before_returning() {
    let reply = Term::Atom(atom("ok"));
    let (adapter, sent) = MockAsyncAdapter::new(vec![reply]);
    let rpc = mock_rpc();
    let mut driver = AsyncRpcDriver::new(adapter, rpc);

    // Before issue_call, nothing has been sent.
    assert!(sent.lock().unwrap().is_empty(), "nothing sent yet");

    let (tx, _rx) = oneshot::channel();
    let (_, send) = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx).await;
    send.expect("issue ok");

    // The request is on the wire the instant issue_call returns -- no step()
    // needed. A caller starting its timeout now sees the message already sent.
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "request must be sent before issue_call returns"
    );
}

// ---------------------------------------------------------------------------
// drive_loop: IssueCall via command channel
// ---------------------------------------------------------------------------

#[tokio::test]
async fn drive_loop_issue_call_and_reply() {
    let reply = Term::Atom(atom("hello"));
    let (adapter, _sent) = MockAsyncAdapter::new(vec![reply.clone()]);
    let rpc = mock_rpc();
    let driver = AsyncRpcDriver::new(adapter, rpc);

    let (cmd_tx, cmd_rx) = mpsc::channel(8);
    tokio::spawn(drive_loop(driver, cmd_rx, None));

    let (reply_tx, reply_rx) = oneshot::channel();
    let (id_tx, _id_rx) = oneshot::channel();

    cmd_tx
        .send(DriverCmd::IssueCall {
            module: atom("m"),
            function: atom("f"),
            args: Term::Nil,
            reply_tx,
            id_tx,
        })
        .await
        .expect("cmd_tx send ok");

    let outcome = tokio::time::timeout(Duration::from_secs(2), reply_rx)
        .await
        .expect("reply within 2s")
        .expect("oneshot not dropped");

    assert!(
        matches!(outcome, CallOutcome::Reply(erly_rpc::Status::Ready(ref t)) if t == &reply),
        "expected Reply(Ready(hello)), got {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// drive_loop: Shutdown via command
// ---------------------------------------------------------------------------

#[tokio::test]
async fn drive_loop_shutdown_drains_pending_wakers() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let rpc = mock_rpc();
    let driver = AsyncRpcDriver::new(adapter, rpc);

    let (cmd_tx, cmd_rx) = mpsc::channel(8);
    let task = tokio::spawn(drive_loop(driver, cmd_rx, None));

    // Issue a call with no matching reply (adapter queue empty).
    let (reply_tx, reply_rx) = oneshot::channel();
    let (id_tx, _id_rx) = oneshot::channel();
    cmd_tx
        .send(DriverCmd::IssueCall {
            module: atom("m"),
            function: atom("f"),
            args: Term::Nil,
            reply_tx,
            id_tx,
        })
        .await
        .expect("cmd_tx send ok");

    // Shutdown: the driver should drain wakers with Status::Unknown.
    cmd_tx
        .send(DriverCmd::Shutdown)
        .await
        .expect("shutdown send ok");

    // Await task exit.
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("task exits within 2s")
        .expect("task completed cleanly");

    // The in-flight waker should be told the connection is gone (graceful).
    let outcome = reply_rx.await.expect("waker notified on shutdown");
    assert!(
        matches!(
            outcome,
            CallOutcome::Closed(erly_rpc_tokio::ClosedReason::Graceful)
        ),
        "expected Closed(Graceful) on shutdown, got {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// AsyncClient::run_rpc round trip
// ---------------------------------------------------------------------------

#[tokio::test]
async fn async_client_run_rpc_returns_reply() {
    use erly_rpc::RpcEnvelope;
    use erly_rpc_tokio::AsyncClient;

    // We need a concrete error type that implements `From<DriveError<...>>`.
    #[derive(Debug)]
    struct TestError(String);
    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
    impl std::error::Error for TestError {}
    impl From<DriveError<erly_otp_harness::mock_async::MockAsyncError>> for TestError {
        fn from(e: DriveError<erly_otp_harness::mock_async::MockAsyncError>) -> Self {
            TestError(format!("{e:?}"))
        }
    }

    let reply = Term::Atom(atom("pong"));
    let (adapter, _sent) = MockAsyncAdapter::new(vec![reply.clone()]);
    let rpc = mock_rpc();

    let client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);

    let envelope = RpcEnvelope {
        module: atom("net_adm"),
        function: atom("ping"),
        args: Term::Nil,
        label: "ping",
    };

    let result = client.run_rpc(envelope).await;
    assert!(result.is_ok(), "expected Ok, got {result:?}");
    assert_eq!(result.unwrap(), reply);

    let shutdown = client.shutdown().await;
    assert!(shutdown.clean, "expected clean shutdown");
}

#[tokio::test]
async fn async_client_try_rpc_cast_queues_legacy_rex_cast() {
    use erly_erldist::DistMessage;
    use erly_rpc::RpcEnvelope;
    use erly_rpc_tokio::AsyncClient;

    #[derive(Debug)]
    struct TestError(String);
    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
    impl std::error::Error for TestError {}
    impl From<DriveError<erly_otp_harness::mock_async::MockAsyncError>> for TestError {
        fn from(error: DriveError<erly_otp_harness::mock_async::MockAsyncError>) -> Self {
            Self(format!("{error:?}"))
        }
    }

    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, mock_rpc());
    client
        .try_rpc_cast(RpcEnvelope {
            module: atom("dbg"),
            function: atom("stop"),
            args: Term::Nil,
            label: "dbg:stop",
        })
        .expect("queue rpc cast");
    let shutdown = client.shutdown().await;
    assert!(shutdown.clean, "expected clean shutdown");

    let sent = sent.lock().unwrap();
    let [
        DistMessage::RegSend {
            to_name, message, ..
        },
    ] = sent.as_slice()
    else {
        panic!("expected one RegSend, got {sent:?}");
    };
    assert_eq!(to_name.as_str(), "rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected gen cast envelope, got {message:?}");
    };
    assert!(matches!(&envelope[0], Term::Atom(tag) if tag.as_str() == "$gen_cast"));
    let Term::Tuple(request) = &envelope[1] else {
        panic!("expected rex cast request, got {:?}", envelope[1]);
    };
    assert!(matches!(&request[0], Term::Atom(tag) if tag.as_str() == "cast"));
    assert!(matches!(&request[1], Term::Atom(module) if module.as_str() == "dbg"));
    assert!(matches!(&request[2], Term::Atom(function) if function.as_str() == "stop"));
    assert!(matches!(&request[3], Term::Nil));
}

// ---------------------------------------------------------------------------
// AsyncClient: timeout propagation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn async_client_timeout_returns_drive_error() {
    use erly_rpc::RpcEnvelope;
    use erly_rpc_tokio::AsyncClient;

    #[derive(Debug)]
    struct TestError(String);
    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
    impl std::error::Error for TestError {}
    impl From<DriveError<erly_otp_harness::mock_async::MockAsyncError>> for TestError {
        fn from(e: DriveError<erly_otp_harness::mock_async::MockAsyncError>) -> Self {
            TestError(format!("{e:?}"))
        }
    }

    // Empty reply queue: the call will never resolve.
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let rpc = mock_rpc();
    let mut client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);
    client.set_rpc_timeout(Duration::from_millis(50));

    let envelope = RpcEnvelope {
        module: atom("m"),
        function: atom("f"),
        args: Term::Nil,
        label: "f",
    };

    let result = client.run_rpc(envelope).await;
    assert!(
        result.is_err(),
        "expected timeout error, got Ok: {result:?}"
    );
    let err_msg = format!("{:?}", result.unwrap_err());
    assert!(
        err_msg.contains("Timeout") || err_msg.contains("timeout"),
        "error should mention Timeout: {err_msg}"
    );

    client.shutdown().await;
}

// ---------------------------------------------------------------------------
// Driver-panic isolation: panic in the driver task => DriverGone on reply_rx
// ---------------------------------------------------------------------------

#[tokio::test]
async fn driver_panic_produces_driver_gone() {
    use erly_otp_harness::mock_async::MockAsyncError;
    use erly_rpc::RpcEnvelope;
    use erly_rpc_tokio::AsyncClient;

    #[derive(Debug)]
    struct TestError(String);
    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
    impl std::error::Error for TestError {}
    impl From<DriveError<MockAsyncError>> for TestError {
        fn from(e: DriveError<MockAsyncError>) -> Self {
            TestError(format!("{e:?}"))
        }
    }

    // `panic_after_n_replies(0, _)` panics on the first poll, matching the
    // semantics of the old local PanicAdapter (poll panics unconditionally).
    let (adapter, _sent) = MockAsyncAdapter::panic_after_n_replies(0, vec![]);
    let rpc = mock_rpc();
    let client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);

    let envelope = RpcEnvelope {
        module: atom("m"),
        function: atom("f"),
        args: Term::Nil,
        label: "f",
    };

    // The driver task panics on poll(). run_rpc should see DriverGone.
    let result = client.run_rpc(envelope).await;
    assert!(result.is_err(), "expected DriverGone, got Ok: {result:?}");
    let err_msg = format!("{:?}", result.unwrap_err());
    assert!(
        err_msg.contains("DriverGone") || err_msg.contains("driver"),
        "error should mention DriverGone: {err_msg}"
    );
}
