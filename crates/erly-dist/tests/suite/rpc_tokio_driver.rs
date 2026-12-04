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

use dreamvm_test_support::otp_harness::mock::atom;
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};
use erly_dist::tokio::rpc::{
    AsyncRpcDriver, CallOutcome, DriveError, DriverCmd, DriverConfig, ProactiveCancel, StepResult,
    drive_loop,
};
use erly_etf::Term;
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
        matches!(status_a, CallOutcome::Reply(erly_dist::rpc::Status::Ready(ref t)) if t == &reply_a),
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
        matches!(status_b, CallOutcome::Reply(erly_dist::rpc::Status::Ready(ref t)) if t == &reply_b),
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
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter;
    use erly_dist::NodeDownReason;
    use erly_dist::tokio::rpc::ClosedReason;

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
// closes in the same poll batch (mirrors the blocking drive loop).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reply_wins_over_simultaneous_close() {
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter;
    use erly_dist::tokio::rpc::ClosedReason;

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
    // The Closed the mock emits on the *next* poll never reaches this waker
    // (it was removed on dispatch), and that next step must surface the
    // close cleanly.
    let r1 = driver.step().await;
    assert!(matches!(r1, StepResult::Continue), "step: {r1:?}");

    let outcome = rx.await.expect("waker notified");
    assert!(
        matches!(outcome, CallOutcome::Reply(erly_dist::rpc::Status::Ready(ref t)) if t == &reply),
        "reply should win over the subsequent close: {outcome:?}"
    );

    // The close the mock emits after the script is exhausted surfaces on the
    // next step, without disturbing the already-resolved waker.
    let r2 = driver.step().await;
    assert!(
        matches!(
            r2,
            StepResult::Closed {
                reason: ClosedReason::ConnectionClosed
            }
        ),
        "the follow-up close must surface as StepResult::Closed, got {r2:?}"
    );
}

// ---------------------------------------------------------------------------
// a freshly-issued call's request is on the wire before issue_call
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
        matches!(outcome, CallOutcome::Reply(erly_dist::rpc::Status::Ready(ref t)) if t == &reply),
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
            CallOutcome::Closed(erly_dist::tokio::rpc::ClosedReason::Graceful)
        ),
        "expected Closed(Graceful) on shutdown, got {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// AsyncClient::run_rpc round trip
// ---------------------------------------------------------------------------

#[tokio::test]
async fn async_client_run_rpc_returns_reply() {
    use erly_dist::rpc::RpcEnvelope;
    use erly_dist::tokio::rpc::AsyncClient;

    // We need a concrete error type that implements `From<DriveError<...>>`.
    #[derive(Debug)]
    struct TestError(String);
    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
    impl std::error::Error for TestError {}
    impl From<DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>> for TestError {
        fn from(
            e: DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>,
        ) -> Self {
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
    use erly_dist::DistMessage;
    use erly_dist::rpc::RpcEnvelope;
    use erly_dist::tokio::rpc::AsyncClient;

    #[derive(Debug)]
    struct TestError(String);
    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
    impl std::error::Error for TestError {}
    impl From<DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>> for TestError {
        fn from(
            error: DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>,
        ) -> Self {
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
    use erly_dist::rpc::RpcEnvelope;
    use erly_dist::tokio::rpc::AsyncClient;

    #[derive(Debug)]
    struct TestError(String);
    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
    impl std::error::Error for TestError {}
    impl From<DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>> for TestError {
        fn from(
            e: DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>,
        ) -> Self {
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
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_dist::rpc::RpcEnvelope;
    use erly_dist::tokio::rpc::AsyncClient;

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

// ---------------------------------------------------------------------------
// Outbound backpressure: a peer that never reads must not wedge the driver
// ---------------------------------------------------------------------------

mod stalled_peer {
    //! The driver runs command intake and inbound polling on one task. If the
    //! outbound path awaits a full flush, a peer that stops reading fills both
    //! socket buffers and the task parks inside the write -- no inbound
    //! replies, no ticks, no `Closed` detection -- for every caller sharing
    //! the connection. These tests pin the accumulating-producer contract that
    //! rules that out: `enqueue` and `try_flush` never park, and a refused
    //! message is held rather than dropped.

    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use dreamvm_test_support::otp_harness::mock::atom;
    use dreamvm_test_support::otp_harness::mock_async::{MockAsyncError, mock_rpc};
    use erly_dist::tokio::rpc::{AsyncRpcDriver, StepResult};
    use erly_dist::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError, NodeDownReason};
    use erly_etf::Term;
    use tokio::sync::oneshot;

    /// A peer that has stopped reading: the socket accepts nothing, so
    /// `try_flush` always reports zero bytes moved and the write buffer only
    /// grows. `send` models the old await-until-drained path and never
    /// returns, so any code path that still calls it hangs the test.
    struct StalledPeerAdapter {
        /// Encoded-message stand-in: one entry per queued message.
        queued: Vec<DistMessage>,
        /// Refuse `enqueue` past this many queued messages. Shared so a test
        /// can lift the watermark mid-run (the peer starts reading again).
        watermark: Arc<AtomicUsize>,
        polls: Arc<AtomicUsize>,
    }

    impl StalledPeerAdapter {
        fn new(watermark: usize) -> (Self, Arc<AtomicUsize>, Arc<AtomicUsize>) {
            let polls = Arc::new(AtomicUsize::new(0));
            let watermark = Arc::new(AtomicUsize::new(watermark));
            (
                Self {
                    queued: Vec::new(),
                    watermark: Arc::clone(&watermark),
                    polls: Arc::clone(&polls),
                },
                polls,
                watermark,
            )
        }
    }

    impl AsyncAdapter for StalledPeerAdapter {
        type Error = MockAsyncError;

        async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            // The peer never drains, so a full flush never completes.
            std::future::pending().await
        }

        fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            if self.queued.len() >= self.watermark.load(Ordering::SeqCst) {
                return Err(EnqueueError::BufferFull {
                    msg: Box::new(msg),
                    pending_bytes: self.queued.len(),
                });
            }
            self.queued.push(msg);
            Ok(())
        }

        /// The socket takes nothing; everything stays queued.
        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            self.queued.len()
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            self.polls.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            Ok(vec![])
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    /// The regression: issuing a call and stepping the driver against a peer
    /// that never reads must both complete. Under the await-until-drained
    /// path `issue_call` never returns and `poll` is never reached.
    #[tokio::test]
    async fn a_peer_that_never_reads_does_not_wedge_the_driver() {
        let (adapter, polls, _watermark) = StalledPeerAdapter::new(usize::MAX);
        let mut driver = AsyncRpcDriver::new(adapter, mock_rpc());

        for _ in 0..3 {
            let (tx, _rx) = oneshot::channel();
            let (_id, send) = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                driver.issue_call(atom("m"), atom("f"), Term::Nil, tx),
            )
            .await
            .expect("issue_call must not park on a stalled peer");
            send.expect("backpressure is not a fatal adapter error");

            let step = tokio::time::timeout(std::time::Duration::from_secs(1), driver.step())
                .await
                .expect("step must not park on a stalled peer");
            assert!(matches!(step, StepResult::Continue), "{step:?}");
        }

        assert_eq!(
            polls.load(Ordering::SeqCst),
            3,
            "inbound polling must keep running while the outbound side is stalled"
        );
        let (pending_bytes, deferred) = driver.pending_outbound();
        assert_eq!(pending_bytes, 3, "every request should still be queued");
        assert_eq!(deferred, 0, "nothing was refused at an unlimited watermark");
    }

    /// A refused message is held, not dropped: it goes to the deferred queue
    /// and reaches the adapter once the watermark lifts. Dropping it would
    /// silently lose a request the caller is waiting on. The receivers stay
    /// alive for the whole test: a dropped caller retires its deferred
    /// request instead (pinned separately below).
    #[tokio::test]
    async fn a_refused_message_is_deferred_and_later_delivered() {
        let (adapter, _polls, watermark) = StalledPeerAdapter::new(1);
        let mut driver = AsyncRpcDriver::new(adapter, mock_rpc());

        // First call fits under the watermark; the second and third do not.
        let mut receivers = Vec::new();
        for _ in 0..3 {
            let (tx, rx) = oneshot::channel();
            receivers.push(rx);
            let (_id, send) = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx).await;
            send.expect("backpressure is not a fatal adapter error");
        }

        let (pending_bytes, deferred) = driver.pending_outbound();
        assert_eq!(pending_bytes, 1, "watermark of one message");
        assert_eq!(deferred, 2, "the refused requests are held, not dropped");

        // The connection is still usable: stepping does not tear it down.
        let step = driver.step().await;
        assert!(matches!(step, StepResult::Continue), "{step:?}");
        assert_eq!(
            driver.pending_outbound().1,
            2,
            "still refused while the watermark holds"
        );

        // Peer starts reading again: the deferred requests drain in order.
        watermark.store(usize::MAX, Ordering::SeqCst);
        let step = driver.step().await;
        assert!(matches!(step, StepResult::Continue), "{step:?}");
        assert_eq!(
            driver.pending_outbound(),
            (3, 0),
            "both deferred requests reached the adapter"
        );
    }

    /// A deferred request whose caller dropped its future is retired when
    /// the step offers it: the waker is gone, so no reply future remains,
    /// and shipping the request would only produce a reply nobody waits on.
    ///
    /// Fail-when-reverted: the pop offers the zombie request to the adapter
    /// once the watermark lifts (admitted 1, deferred 0), instead of
    /// retiring it (admitted 0, deferred 0).
    #[tokio::test]
    async fn a_deferred_request_whose_caller_dropped_is_retired_at_the_pop() {
        let (adapter, _polls, watermark) = CountingStalledAdapter::new(1);
        let mut driver = AsyncRpcDriver::new(adapter, mock_rpc());

        // Call 1 is admitted; call 2 is deferred and its caller drops.
        let (tx1, _rx1) = oneshot::channel();
        let (_id1, send) = driver
            .issue_call(atom("m"), atom("f"), Term::Nil, tx1)
            .await;
        send.expect("first call admitted");
        let (tx2, rx2) = oneshot::channel();
        let (_id2, send2) = driver
            .issue_call(atom("m"), atom("f"), Term::Nil, tx2)
            .await;
        send2.expect("second call deferred");
        assert_eq!(driver.pending_outbound().1, 1, "call 2 is deferred");
        drop(rx2);

        // The step that offers the deferred request retires it: nothing is
        // admitted and the queue empties.
        let step = driver.step().await;
        assert!(matches!(step, StepResult::Continue), "{step:?}");
        assert_eq!(
            driver.pending_outbound(),
            (1, 0),
            "the dropped caller's deferred request must be retired, not offered"
        );

        // The peer starts reading: only the live call's request ships.
        watermark.store(usize::MAX, Ordering::SeqCst);
        let step = driver.step().await;
        assert!(matches!(step, StepResult::Continue), "{step:?}");
        assert_eq!(
            driver.pending_outbound(),
            (1, 0),
            "only the live call's request ever reached the adapter"
        );
    }

    /// A `Closed` event still resolves the connection while the outbound side
    /// is stalled -- the case the wedge made undetectable.
    #[tokio::test]
    async fn a_close_is_still_observed_while_outbound_is_stalled() {
        struct ClosingAdapter(StalledPeerAdapter, bool);

        impl AsyncAdapter for ClosingAdapter {
            type Error = MockAsyncError;

            async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
                std::future::pending().await
            }

            fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
                self.0.enqueue(msg)
            }

            fn try_flush(&mut self) -> Result<usize, Self::Error> {
                Ok(0)
            }

            fn pending_write_bytes(&self) -> usize {
                self.0.pending_write_bytes()
            }

            async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
                tokio::task::yield_now().await;
                if self.1 {
                    return Ok(vec![]);
                }
                self.1 = true;
                Ok(vec![DistEvent::Closed {
                    reason: NodeDownReason::ConnectionClosed,
                }])
            }

            fn negotiated_flags(&self) -> DFlags {
                DFlags::default()
            }
        }

        let (inner, _polls, _watermark) = StalledPeerAdapter::new(usize::MAX);
        let mut driver = AsyncRpcDriver::new(ClosingAdapter(inner, false), mock_rpc());

        let (tx, rx) = oneshot::channel();
        let (_id, send) = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx).await;
        send.expect("queued");

        let step = tokio::time::timeout(std::time::Duration::from_secs(1), driver.step())
            .await
            .expect("step must not park");
        assert!(matches!(step, StepResult::Closed { .. }), "{step:?}");
        assert!(rx.await.is_ok(), "the waker is drained on close");
    }

    /// Cancelling a call whose request the adapter refused must retire the
    /// still-deferred request: retired work must not outlive its caller and
    /// surface later as a wire message nobody asked to keep (a remote
    /// execution plus a reply that finds no pending entry).
    ///
    /// Fail-when-reverted: with an untagged deferred queue, `cancel` cannot
    /// find the cancelled call's entry, the deferred count stays at 1, and
    /// the later step ships the zombie request (adapter queue ends at 2).
    #[tokio::test]
    async fn cancel_retires_the_cancelled_calls_deferred_request() {
        let (adapter, _polls, watermark) = StalledPeerAdapter::new(1);
        let mut driver = AsyncRpcDriver::new(adapter, mock_rpc());

        // Call 1 is admitted (fits the watermark); call 2 is deferred.
        let (tx1, rx1) = oneshot::channel();
        let (id1, send) = driver
            .issue_call(atom("m"), atom("f"), Term::Nil, tx1)
            .await;
        send.expect("first call admitted");
        let (tx2, rx2) = oneshot::channel();
        let (id2, send2) = driver
            .issue_call(atom("m"), atom("f"), Term::Nil, tx2)
            .await;
        send2.expect("second call deferred");
        assert_eq!(
            driver.pending_outbound().1,
            1,
            "call 2's request is deferred"
        );

        // The deferred caller gives up (its timeout fired).
        drop(rx2);
        driver.cancel(id2);
        assert_eq!(
            driver.pending_outbound(),
            (1, 0),
            "the cancelled call's still-deferred request must leave the queue"
        );

        // The peer starts reading: only the live call's request ships.
        watermark.store(usize::MAX, Ordering::SeqCst);
        let step = driver.step().await;
        assert!(matches!(step, StepResult::Continue), "{step:?}");
        assert_eq!(
            driver.pending_outbound(),
            (1, 0),
            "only the admitted call's request ever reached the adapter"
        );
        let _ = (id1, rx1);
    }

    /// Deferred retries and auto-replies share one `max_outbound_per_step`
    /// budget per step. The config documents a maximum number of outbound
    /// messages drained per step because the drain is synchronous -- command
    /// intake cannot run while it does -- so letting deferred admissions
    /// bypass the cap would stall intake for the whole backlog.
    ///
    /// Fail-when-reverted: with a separate unbounded `flush_deferred` pass,
    /// one step drains the whole deferred backlog (0 left) regardless of the
    /// configured cap of 1.
    #[tokio::test]
    async fn deferred_retries_share_the_per_step_budget() {
        use erly_dist::tokio::rpc::DriverConfig;

        let (adapter, _polls, watermark) = StalledPeerAdapter::new(1);
        let mut driver = AsyncRpcDriver::with_config(
            adapter,
            mock_rpc(),
            DriverConfig {
                max_outbound_per_step: 1,
                ..DriverConfig::default()
            },
        );

        // Call 1 is admitted; calls 2-4 are deferred. The receivers stay
        // alive so the callers count as live for the whole drain.
        let mut receivers = Vec::new();
        for _ in 0..4 {
            let (tx, rx) = oneshot::channel();
            receivers.push(rx);
            let (_id, send) = driver.issue_call(atom("m"), atom("f"), Term::Nil, tx).await;
            send.expect("backpressure is not a fatal adapter error");
        }
        assert_eq!(driver.pending_outbound(), (1, 3));

        // The peer starts reading: each step admits exactly one deferred
        // message, per the configured per-step budget.
        watermark.store(usize::MAX, Ordering::SeqCst);
        for remaining in (0..3).rev() {
            let step = driver.step().await;
            assert!(matches!(step, StepResult::Continue), "{step:?}");
            assert_eq!(
                driver.pending_outbound().1,
                remaining,
                "one step must admit at most max_outbound_per_step deferred messages"
            );
        }
        assert_eq!(driver.pending_outbound(), (4, 0));
    }

    /// The stalled adapter reporting each admitted message on a shared
    /// counter, so a drive_loop-owned driver (whose queue is private) is
    /// observable through the adapter.
    struct CountingStalledAdapter {
        inner: StalledPeerAdapter,
        admitted: Arc<AtomicU64>,
    }

    impl CountingStalledAdapter {
        fn new(watermark: usize) -> (Self, Arc<AtomicU64>, Arc<AtomicUsize>) {
            let (inner, _polls, watermark) = StalledPeerAdapter::new(watermark);
            let admitted = Arc::new(AtomicU64::new(0));
            (
                Self {
                    inner,
                    admitted: Arc::clone(&admitted),
                },
                admitted,
                watermark,
            )
        }
    }

    impl AsyncAdapter for CountingStalledAdapter {
        type Error = MockAsyncError;
        async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            std::future::pending().await
        }
        fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            let before = self.inner.queued.len();
            let result = self.inner.enqueue(msg);
            if result.is_ok() && self.inner.queued.len() > before {
                self.admitted.fetch_add(1, Ordering::SeqCst);
            }
            result
        }
        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            self.inner.try_flush()
        }
        fn pending_write_bytes(&self) -> usize {
            self.inner.pending_write_bytes()
        }
        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            self.inner.poll().await
        }
        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    /// A command from a caller that dropped its future before the id
    /// handoff must be skipped before anything is issued: with room in the
    /// adapter the pre-fix loop encoded the request and handed it to the
    /// adapter, and the post-acknowledgement cancel only cleaned local
    /// tables -- the zombie still went on the wire.
    ///
    /// Fail-when-reverted: the dropped caller's request reaches the adapter
    /// (admitted count 1) before the live call's does.
    #[tokio::test]
    async fn dropped_caller_command_is_skipped_before_issue() {
        use std::time::Duration;

        use erly_dist::tokio::rpc::{DriverCmd, drive_loop};
        use tokio::sync::mpsc;

        let (adapter, admitted, _watermark) = CountingStalledAdapter::new(usize::MAX);
        let (cmd_tx, cmd_rx) = mpsc::channel::<DriverCmd>(8);
        tokio::spawn(drive_loop(
            AsyncRpcDriver::new(adapter, mock_rpc()),
            cmd_rx,
            None,
        ));

        // A call from a caller that dropped everything before the command
        // is consumed: no id receiver, no reply receiver.
        let (id_tx, id_rx) = oneshot::channel::<erly_dist::rpc::PendingId>();
        let (reply_tx, reply_rx) = oneshot::channel();
        drop(id_rx);
        drop(reply_rx);
        cmd_tx
            .send(DriverCmd::IssueCall {
                module: atom("m"),
                function: atom("f"),
                args: Term::Nil,
                reply_tx,
                id_tx,
            })
            .await
            .expect("loop alive");

        // The adapter has room, so pre-fix the request is admitted
        // immediately. Give the loop time to (not) act on it.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            admitted.load(Ordering::SeqCst),
            0,
            "a dropped caller's command must be skipped before any request \
             is offered to the adapter"
        );

        // The loop stays healthy: a live call goes through normally.
        let (id_tx_live, _id_rx_live) = oneshot::channel();
        let (reply_tx_live, _reply_rx_live) = oneshot::channel();
        cmd_tx
            .send(DriverCmd::IssueCall {
                module: atom("m"),
                function: atom("f"),
                args: Term::Nil,
                reply_tx: reply_tx_live,
                id_tx: id_tx_live,
            })
            .await
            .expect("loop alive");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while admitted.load(Ordering::SeqCst) < 1 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the live call's request never reached the adapter"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            admitted.load(Ordering::SeqCst),
            1,
            "only the live call's request may reach the adapter"
        );
    }
}

#[tokio::test]
async fn async_rpc_client_drives_borrowed_query_call_with_default_error() {
    use erly_dist::tokio::rpc::{AsyncRpcClient, QueryCall, RpcCallEnvelope};

    struct PingQuery;

    #[derive(Debug)]
    struct QueryDecodeError;

    impl From<QueryDecodeError>
        for DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>
    {
        fn from(_: QueryDecodeError) -> Self {
            DriveError::DriverGone { label: "decode" }
        }
    }

    impl QueryCall for PingQuery {
        type Output = erly_symbols::Atom;
        type Error = QueryDecodeError;

        fn encode(&self) -> RpcCallEnvelope {
            RpcCallEnvelope {
                module: atom("net_adm"),
                function: atom("ping"),
                args: vec![],
            }
        }

        fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
            match &reply {
                Term::Atom(a) => Ok(a.clone()),
                _ => Err(QueryDecodeError),
            }
        }
    }

    let (adapter, _sent) =
        MockAsyncAdapter::new(vec![Term::Atom(atom("pong")), Term::Atom(atom("pong"))]);
    let client: AsyncRpcClient<MockAsyncAdapter> = AsyncRpcClient::spawn(adapter, mock_rpc());
    let query = PingQuery;

    assert_eq!(client.call_query(&query).await.unwrap(), atom("pong"));
    assert_eq!(client.call_stateless(&query).await.unwrap(), atom("pong"));
    assert!(client.shutdown().await.clean);
}

/// Terminal `step()` exits (`Closed` and `AdapterError`) clear unadmitted
/// deferred requests so manual callers do not observe leaked entries via
/// `pending_outbound()`.
#[tokio::test]
async fn terminal_step_clears_deferred_outbound_queue() {
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_dist::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError};

    struct ClosingFullAdapter {
        queued: Vec<DistMessage>,
        close_on_poll: bool,
    }

    impl AsyncAdapter for ClosingFullAdapter {
        type Error = MockAsyncError;

        async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            Ok(())
        }

        fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            if !self.queued.is_empty() {
                return Err(EnqueueError::BufferFull {
                    msg: Box::new(msg),
                    pending_bytes: self.queued.len(),
                });
            }
            self.queued.push(msg);
            Ok(())
        }

        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            self.queued.len()
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            if self.close_on_poll {
                Ok(vec![DistEvent::Closed {
                    reason: erly_dist::NodeDownReason::ConnectionClosed,
                }])
            } else {
                Err(MockAsyncError("boom"))
            }
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    for close_on_poll in [true, false] {
        let adapter = ClosingFullAdapter {
            queued: Vec::new(),
            close_on_poll,
        };
        let mut driver = AsyncRpcDriver::new(adapter, mock_rpc());
        let (tx1, _rx1) = oneshot::channel();
        let (tx2, _rx2) = oneshot::channel();
        let _ = driver
            .issue_call(atom("m"), atom("f"), Term::Nil, tx1)
            .await;
        let _ = driver
            .issue_call(atom("m"), atom("f"), Term::Nil, tx2)
            .await;
        assert_eq!(driver.pending_outbound().1, 1);

        let step = driver.step().await;
        assert!(
            matches!(
                step,
                StepResult::Closed { .. } | StepResult::AdapterError(_)
            ),
            "expected terminal step, got {step:?}"
        );
        assert_eq!(
            driver.pending_outbound().1,
            0,
            "terminal step must clear deferred_outbound"
        );
    }
}

/// Deferred messages retry promptly when `try_flush` frees adapter buffer
/// space even while `poll()` has no inbound events arriving.
#[tokio::test]
async fn deferred_outbound_retries_without_waiting_for_inbound_poll_event() {
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_dist::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FlushFreesSpaceAdapter {
        queued: Vec<DistMessage>,
        writable: Arc<AtomicBool>,
    }

    impl AsyncAdapter for FlushFreesSpaceAdapter {
        type Error = MockAsyncError;

        async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            Ok(())
        }

        fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            if !self.queued.is_empty() {
                return Err(EnqueueError::BufferFull {
                    msg: Box::new(msg),
                    pending_bytes: self.queued.len(),
                });
            }
            self.queued.push(msg);
            Ok(())
        }

        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            if self.writable.load(Ordering::Acquire) && !self.queued.is_empty() {
                let n = self.queued.len();
                self.queued.clear();
                return Ok(n);
            }
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            self.queued.len()
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            // Simulate a quiet connection whose poll would otherwise block for
            // the full net_ticktime window.
            std::future::pending().await
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    let writable = Arc::new(AtomicBool::new(false));
    let adapter = FlushFreesSpaceAdapter {
        queued: Vec::new(),
        writable: Arc::clone(&writable),
    };
    let mut driver = AsyncRpcDriver::new(adapter, mock_rpc());

    let (tx1, _rx1) = oneshot::channel();
    let (tx2, _rx2) = oneshot::channel();
    let _ = driver
        .issue_call(atom("m"), atom("f"), Term::Nil, tx1)
        .await;
    let _ = driver
        .issue_call(atom("m"), atom("f"), Term::Nil, tx2)
        .await;
    assert_eq!(driver.pending_outbound(), (1, 1));

    // Socket becomes writable without any inbound poll event arriving.
    writable.store(true, Ordering::Release);
    let step = tokio::time::timeout(Duration::from_millis(250), driver.step())
        .await
        .expect("step must wake and retry deferred outbound without waiting for inbound poll");
    assert!(matches!(step, StepResult::Continue), "{step:?}");
    assert_eq!(
        driver.pending_outbound(),
        (0, 0),
        "try_flush + deferred retry must admit and flush the waiting message"
    );
}

/// Rapid `Cancel` commands arriving faster than the 10 ms deferred-retry
/// interval must not reset the retry deadline and starve deferred admission on
/// a quiet peer.
#[tokio::test(start_paused = true)]
async fn rapid_cancel_commands_do_not_starve_deferred_outbound_retry() {
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_dist::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct CountingFlushAdapter {
        queued: Vec<DistMessage>,
        writable: Arc<AtomicBool>,
        flushed: Arc<AtomicUsize>,
    }

    impl AsyncAdapter for CountingFlushAdapter {
        type Error = MockAsyncError;

        async fn send(&mut self, _msg: DistMessage) -> Result<(), Self::Error> {
            Ok(())
        }

        fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
            if !self.queued.is_empty() {
                return Err(EnqueueError::BufferFull {
                    msg: Box::new(msg),
                    pending_bytes: self.queued.len(),
                });
            }
            self.queued.push(msg);
            Ok(())
        }

        fn try_flush(&mut self) -> Result<usize, Self::Error> {
            if self.writable.load(Ordering::Acquire) && !self.queued.is_empty() {
                let n = self.queued.len();
                self.queued.clear();
                self.flushed.fetch_add(n, Ordering::AcqRel);
                return Ok(n);
            }
            Ok(0)
        }

        fn pending_write_bytes(&self) -> usize {
            self.queued.len()
        }

        async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
            std::future::pending().await
        }

        fn negotiated_flags(&self) -> DFlags {
            DFlags::default()
        }
    }

    let writable = Arc::new(AtomicBool::new(false));
    let flushed = Arc::new(AtomicUsize::new(0));
    let adapter = CountingFlushAdapter {
        queued: Vec::new(),
        writable: Arc::clone(&writable),
        flushed: Arc::clone(&flushed),
    };
    let (cmd_tx, cmd_rx) = mpsc::channel(16);
    let task = tokio::spawn(drive_loop(
        AsyncRpcDriver::new(adapter, mock_rpc()),
        cmd_rx,
        None,
    ));

    // Issue call 1 (admitted) and call 2 (deferred while writable = false).
    let (id_tx1, id_rx1) = oneshot::channel();
    let (reply_tx1, _reply_rx1) = oneshot::channel();
    cmd_tx
        .send(DriverCmd::IssueCall {
            module: atom("m"),
            function: atom("f1"),
            args: Term::Nil,
            reply_tx: reply_tx1,
            id_tx: id_tx1,
        })
        .await
        .expect("send call 1");
    let _id1 = id_rx1.await.expect("call 1 id");

    let (id_tx2, id_rx2) = oneshot::channel();
    let (reply_tx2, _reply_rx2) = oneshot::channel();
    cmd_tx
        .send(DriverCmd::IssueCall {
            module: atom("m"),
            function: atom("f2"),
            args: Term::Nil,
            reply_tx: reply_tx2,
            id_tx: id_tx2,
        })
        .await
        .expect("send call 2");
    let _id2 = id_rx2.await.expect("call 2 id");
    assert_eq!(flushed.load(Ordering::Acquire), 0);

    // Make the adapter writable and hammer the driver with unrelated Cancel
    // commands every 2 ms (well below the 10 ms retry interval).
    writable.store(true, Ordering::Release);
    let mut scratch = mock_rpc();
    let (unknown_id, _) = scratch.call(atom("noop"), atom("f"), Term::Nil);

    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(2)).await;
        cmd_tx
            .send(DriverCmd::Cancel {
                pending_id: unknown_id,
            })
            .await
            .expect("send cancel");
        tokio::task::yield_now().await;
        if flushed.load(Ordering::Acquire) >= 2 {
            break;
        }
    }

    assert_eq!(
        flushed.load(Ordering::Acquire),
        2,
        "persistent deferred-retry deadline must fire despite rapid Cancel commands"
    );

    cmd_tx.send(DriverCmd::Shutdown).await.expect("shutdown");
    task.await.expect("driver exits cleanly");
}
