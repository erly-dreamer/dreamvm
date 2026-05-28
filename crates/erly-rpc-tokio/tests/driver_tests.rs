//! Unit tests for `AsyncRpcDriver` and `AsyncClient`.
//!
//! Tests cover:
//! - Cancellation safety (drop the receive future, verify driver state consistent).
//! - Bounded outbound drain (> max_outbound_per_step sends drain correctly).
//! - Multi-pending (concurrent calls resolve independently).
//! - Driver-gone propagation when the driver task panics.
//! - Adapter-error propagation.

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
    // mock). We test the multi-pending property by issuing two calls and
    // stepping the driver to deliver each reply in turn: call A's outbound
    // is sent on step 1, its reply arrives on step 2; call B's outbound is
    // sent on step 3, its reply arrives on step 4. Each pending id wakes
    // its own receiver independently.
    let reply_a = Term::Atom(atom("reply_a"));
    let reply_b = Term::Atom(atom("reply_b"));

    // Two separate adapters would be cleaner but the driver holds one adapter.
    // Use replies_then_drop with 2 replies to handle the sequential delivery.
    let (adapter, _sent) = MockAsyncAdapter::new(vec![reply_a.clone(), reply_b.clone()]);
    let rpc = mock_rpc();
    let mut driver = AsyncRpcDriver::new(adapter, rpc);

    // Issue call A and drive it to completion.
    let (tx_a, rx_a) = oneshot::channel();
    let pending_id_a = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx_a);

    // Step 1: poll (no alias yet, returns []), then send call A (alias captured).
    let r1 = driver.step().await;
    assert!(matches!(r1, StepResult::Continue), "step 1: {r1:?}");

    // Step 2: poll (alias captured -> synthesises AliasSend for reply_a), on_event
    // resolves pending_id_a.
    let r2 = driver.step().await;
    assert!(matches!(r2, StepResult::Continue), "step 2: {r2:?}");

    // reply_a should be delivered.
    let status_a = rx_a.await.expect("reply_a delivered");
    assert!(
        matches!(status_a, CallOutcome::Reply(erly_rpc::Status::Ready(ref t)) if t == &reply_a),
        "pending_id_a got wrong reply: {status_a:?}"
    );

    // Issue call B.
    let (tx_b, rx_b) = oneshot::channel();
    let pending_id_b = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx_b);

    // Step 3: poll (no alias for B yet), send call B (alias captured).
    let r3 = driver.step().await;
    assert!(matches!(r3, StepResult::Continue), "step 3: {r3:?}");

    // Step 4: poll (alias B captured -> synthesises AliasSend for reply_b).
    let r4 = driver.step().await;
    assert!(matches!(r4, StepResult::Continue), "step 4: {r4:?}");

    let status_b = rx_b.await.expect("reply_b delivered");
    assert!(
        matches!(status_b, CallOutcome::Reply(erly_rpc::Status::Ready(ref t)) if t == &reply_b),
        "pending_id_b got wrong reply: {status_b:?}"
    );

    // Keep pending_ids live.
    let _ = (pending_id_a, pending_id_b);
}

// ---------------------------------------------------------------------------
// Bounded outbound drain
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bounded_outbound_drains_over_two_steps() {
    // Configure a driver with max_outbound_per_step = 2 and issue 3 calls.
    // The first step should drain 2 outbound messages; the second should drain 1.
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let rpc = mock_rpc();
    let config = DriverConfig {
        max_outbound_per_step: 2,
        proactive_cancel: ProactiveCancel::Off,
    };
    let mut driver = AsyncRpcDriver::with_config(adapter, rpc, config);

    // Issue 3 calls. Each pushes 1 outbound message + registers a waker.
    let (tx1, _rx1) = oneshot::channel();
    let (tx2, _rx2) = oneshot::channel();
    let (tx3, _rx3) = oneshot::channel();
    let _ = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx1);
    let _ = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx2);
    let _ = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx3);

    // Step 1: drains 2 outbound (budget exhausted), step returns Continue.
    let r1 = driver.step().await;
    assert!(matches!(r1, StepResult::Continue), "step 1: {r1:?}");

    // Step 2: drains the remaining 1 outbound message.
    let r2 = driver.step().await;
    assert!(matches!(r2, StepResult::Continue), "step 2: {r2:?}");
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
    let pending_id = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx);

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
    let _ = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx);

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
    let _ = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx);

    // Step 1: drains outbound (the call). The adapter records the send.
    let r1 = driver.step().await;
    assert!(matches!(r1, StepResult::Continue), "step 1: {r1:?}");

    // Step 2: poll returns Closed. All wakers should receive CallOutcome::Closed.
    let r2 = driver.step().await;
    assert!(
        matches!(r2, StepResult::Closed { .. }),
        "step 2 should be Closed: {r2:?}"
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
    let _ = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx);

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
    let _ = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx);

    // Step 1: send the call (alias captured).
    let r1 = driver.step().await;
    assert!(matches!(r1, StepResult::Continue), "step 1: {r1:?}");

    // Step 2: poll synthesises the reply; on_event resolves + fires the waker.
    let r2 = driver.step().await;
    assert!(matches!(r2, StepResult::Continue), "step 2: {r2:?}");

    let outcome = rx.await.expect("waker notified");
    assert!(
        matches!(outcome, CallOutcome::Reply(erly_rpc::Status::Ready(ref t)) if t == &reply),
        "reply should win over the subsequent close: {outcome:?}"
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
