//! Unit tests for the `erpc_call` / `erpc_cast` family on `AsyncClient` and
//! `AsyncRpcDriver`.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::atom;
use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_local_caller};
use erly_dist::rpc::{ErpcOptions, ErpcReply, Rpc};
use erly_dist::tokio::rpc::{
    AsyncClient, AsyncRpcDriver, CallOutcome, DriveError, DriverCmd, drive_loop,
};
use erly_dist::{
    AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError, SpawnReplyFlags, SpawnResult,
};
use erly_etf::Term;
use erly_symbols::{Atom, MonitorTarget, Pid};
use tokio::sync::{mpsc, oneshot};

fn rpc_with_spawn() -> Rpc {
    Rpc::new(mock_local_caller(), true)
}

#[derive(Debug)]
struct TestError(String);
impl fmt::Display for TestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for TestError {}
impl From<DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>> for TestError {
    fn from(e: DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>) -> Self {
        TestError(format!("{e:?}"))
    }
}

struct ErpcRoundTripAdapter {
    sent: Arc<Mutex<Vec<DistMessage>>>,
    queued_events: VecDeque<Vec<DistEvent>>,
    reply_value: Term,
}

impl ErpcRoundTripAdapter {
    fn new(reply_value: Term) -> (Self, Arc<Mutex<Vec<DistMessage>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                sent: sent.clone(),
                queued_events: VecDeque::new(),
                reply_value,
            },
            sent,
        )
    }
}

impl ErpcRoundTripAdapter {
    /// The record-the-message step shared by [`AsyncAdapter::send`] and
    /// [`AsyncAdapter::enqueue`]. This adapter has no socket, so the two
    /// differ only in that `send` is `async`.
    fn record_send(
        &mut self,
        msg: DistMessage,
    ) -> Result<(), dreamvm_test_support::otp_harness::mock_async::MockAsyncError> {
        if let DistMessage::SpawnRequest {
            request_id,
            from,
            arg_list,
            ..
        } = &msg
        {
            let result_ref = match &arg_list {
                Term::List { elements, .. } => elements.first().cloned().unwrap_or(Term::Nil),
                _ => Term::Nil,
            };
            let worker_pid = Pid::new(Atom::known("peer@127.0.0.1"), 99, 0, 1);
            let spawn_reply = DistEvent::Message(Box::new(DistMessage::SpawnReply {
                request_id: request_id.clone(),
                to: from.clone(),
                flags: SpawnReplyFlags::from_raw(0),
                result: SpawnResult::Spawned(worker_pid.clone()),
                trace_token: None,
            }));
            let reason = Term::Tuple(vec![
                result_ref,
                Term::Atom(atom("return")),
                self.reply_value.clone(),
            ]);
            let monitor_exit = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
                from: MonitorTarget::Pid(worker_pid),
                to: from.clone(),
                ref_: request_id.clone(),
                reason,
            }));
            self.queued_events
                .push_back(vec![spawn_reply, monitor_exit]);
        }
        self.sent.lock().unwrap().push(msg);
        Ok(())
    }
}

impl AsyncAdapter for ErpcRoundTripAdapter {
    type Error = dreamvm_test_support::otp_harness::mock_async::MockAsyncError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        self.record_send(msg)
    }

    /// Records the message exactly as [`AsyncAdapter::send`] does; this
    /// adapter buffers nothing, so nothing is ever left to flush.
    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
        self.record_send(msg).map_err(EnqueueError::Fatal)
    }

    /// Always `Ok(0)`: [`AsyncAdapter::enqueue`] left nothing queued.
    fn try_flush(&mut self) -> Result<usize, Self::Error> {
        Ok(0)
    }

    /// Always `0`: this adapter records messages rather than buffering bytes.
    fn pending_write_bytes(&self) -> usize {
        0
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
        tokio::task::yield_now().await;
        Ok(self.queued_events.pop_front().unwrap_or_default())
    }

    fn negotiated_flags(&self) -> DFlags {
        DFlags::default()
    }
}

#[tokio::test]
async fn erpc_call_returns_reply_term() {
    let reply_value = Term::Atom(atom("pong"));
    let (adapter, _sent) = ErpcRoundTripAdapter::new(reply_value.clone());
    let rpc = rpc_with_spawn();
    let client: AsyncClient<ErpcRoundTripAdapter, TestError> = AsyncClient::spawn(adapter, rpc);

    let result = client.erpc_call(atom("erlang"), atom("node"), vec![]).await;
    client.shutdown().await;

    let term = result.expect("expected Ok(reply), got Err");
    let parsed = ErpcReply::parse(term);
    match parsed {
        ErpcReply::Return(v) => assert_eq!(v, reply_value),
        other => panic!("expected ErpcReply::Return, got {other:?}"),
    }
}

#[tokio::test]
async fn erpc_call_with_options_passes_options_through() {
    use erly_dist::SpawnOption;

    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let rpc = rpc_with_spawn();
    let mut client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);
    client.set_rpc_timeout(Duration::from_millis(50));

    let options = ErpcOptions {
        link: true,
        group_leader: None,
        priority: Some(atom("high")),
        max_heap_size: Some(123),
        timeout_hint: None,
    };
    let _ = client
        .erpc_call_with_options(atom("m"), atom("f"), vec![], options)
        .await;

    let sent_msgs = sent.lock().unwrap().clone();
    assert_eq!(
        sent_msgs.len(),
        1,
        "exactly one SpawnRequest should be sent"
    );

    let DistMessage::SpawnRequest {
        options: wire_opts, ..
    } = &sent_msgs[0]
    else {
        panic!("expected SpawnRequest, got {:?}", sent_msgs[0]);
    };

    let wire_opts = wire_opts.options().expect("erpc emits a proper opts list");

    assert!(
        wire_opts.iter().any(|o| matches!(o, SpawnOption::Link)),
        "Link option missing: {wire_opts:?}"
    );
    assert!(
        wire_opts.iter().any(|o| matches!(o, SpawnOption::Monitor)),
        "Monitor option missing: {wire_opts:?}"
    );
    assert!(
        wire_opts
            .iter()
            .any(|o| matches!(o, SpawnOption::Priority(a) if a.as_str() == "high")),
        "Priority(high) option missing: {wire_opts:?}"
    );
    assert!(
        wire_opts
            .iter()
            .any(|o| matches!(o, SpawnOption::MaxHeapSize(123))),
        "MaxHeapSize(123) option missing: {wire_opts:?}"
    );

    client.shutdown().await;
}

#[tokio::test]
async fn erpc_call_spawn_not_negotiated_surfaces_error() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let rpc = Rpc::new(mock_local_caller(), false);
    let client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);

    let result = client.erpc_call(atom("m"), atom("f"), vec![]).await;
    client.shutdown().await;

    let err = result.expect_err("expected Err(SpawnNotNegotiated)");
    let msg = format!("{err}");
    assert!(
        msg.contains("SpawnNotNegotiated") || msg.contains("DFLAG_SPAWN"),
        "wrapper error should carry SpawnNotNegotiated: {msg}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "no message should be sent on SpawnNotNegotiated"
    );
}

#[tokio::test]
async fn erpc_cast_does_not_wait_for_reply() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let rpc = rpc_with_spawn();
    let mut client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);
    client.set_rpc_timeout(Duration::from_secs(2));

    let result = client.erpc_cast(atom("m"), atom("f"), vec![]).await;
    assert!(
        result.is_ok(),
        "cast should return Ok after send: {result:?}"
    );

    let sent_msgs = sent.lock().unwrap().clone();
    assert_eq!(
        sent_msgs.len(),
        1,
        "cast should send exactly one SpawnRequest"
    );
    assert!(
        matches!(sent_msgs[0], DistMessage::SpawnRequest { .. }),
        "expected SpawnRequest, got {:?}",
        sent_msgs[0]
    );

    client.shutdown().await;
}

#[tokio::test]
async fn erpc_cast_spawn_not_negotiated_surfaces_error() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let rpc = Rpc::new(mock_local_caller(), false);
    let client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);

    let result = client.erpc_cast(atom("m"), atom("f"), vec![]).await;
    client.shutdown().await;

    let err = result.expect_err("expected Err(SpawnNotNegotiated)");
    let msg = format!("{err}");
    assert!(
        msg.contains("SpawnNotNegotiated") || msg.contains("DFLAG_SPAWN"),
        "wrapper error should carry SpawnNotNegotiated: {msg}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "no message should be sent on SpawnNotNegotiated"
    );
}

#[tokio::test]
async fn erpc_call_timeout_cancels_pending() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let rpc = rpc_with_spawn();
    let mut client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);
    client.set_rpc_timeout(Duration::from_millis(50));

    let result = client.erpc_call(atom("m"), atom("f"), vec![]).await;
    let err = result.expect_err("expected timeout error");
    let msg = format!("{err}");
    assert!(
        msg.contains("Timeout") || msg.contains("timed out"),
        "wrapper error should carry Timeout: {msg}"
    );

    client.shutdown().await;
}

#[tokio::test]
async fn drive_loop_issue_erpc_cast_returns_sent_outcome() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let rpc = rpc_with_spawn();
    let driver = AsyncRpcDriver::new(adapter, rpc);

    let (cmd_tx, cmd_rx) = mpsc::channel(8);
    tokio::spawn(drive_loop(driver, cmd_rx, None));

    let (outcome_tx, outcome_rx) = oneshot::channel();
    cmd_tx
        .send(DriverCmd::IssueErpcCast {
            module: atom("m"),
            function: atom("f"),
            args: vec![],
            outcome_tx,
        })
        .await
        .expect("cmd_tx send ok");

    let outcome = tokio::time::timeout(Duration::from_secs(2), outcome_rx)
        .await
        .expect("outcome within 2s")
        .expect("oneshot not dropped");
    assert!(outcome.is_ok(), "cast outcome should be Ok: {outcome:?}");
}

#[tokio::test]
async fn drive_loop_issue_erpc_call_spawn_not_negotiated_fires_waker() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let rpc = Rpc::new(mock_local_caller(), false);
    let driver = AsyncRpcDriver::new(adapter, rpc);

    let (cmd_tx, cmd_rx) = mpsc::channel(8);
    tokio::spawn(drive_loop(driver, cmd_rx, None));

    let (reply_tx, reply_rx) = oneshot::channel();
    let (id_tx, id_rx) = oneshot::channel();
    cmd_tx
        .send(DriverCmd::IssueErpcCall {
            module: atom("m"),
            function: atom("f"),
            args: vec![],
            options: ErpcOptions::default(),
            reply_tx,
            id_tx,
        })
        .await
        .expect("cmd_tx send ok");

    let id = tokio::time::timeout(Duration::from_secs(2), id_rx)
        .await
        .expect("id within 2s")
        .expect("id_tx not dropped");
    assert!(id.is_none(), "id should be None on SpawnNotNegotiated");

    let outcome = tokio::time::timeout(Duration::from_secs(2), reply_rx)
        .await
        .expect("outcome within 2s")
        .expect("reply_tx not dropped");
    assert!(
        matches!(outcome, CallOutcome::SpawnNotNegotiated),
        "expected CallOutcome::SpawnNotNegotiated, got {outcome:?}"
    );

    assert!(
        sent.lock().unwrap().is_empty(),
        "no SpawnRequest should be emitted on SpawnNotNegotiated"
    );
}

/// The SpawnRequest the client sends is the wire's `erpc` execution frame
/// and carries the requested MFA in its argument list. Literal values:
/// module `erpc`, function `execute_call`, arity 4 with an argument list of
/// `[result_ref, module, function, args]`. The full wire shape (control
/// tuple, options, token, alias) is pinned separately by the recorded RPC
/// differential oracle (`rpc_oracle.rs`).
#[tokio::test]
async fn erpc_call_sent_message_carries_requested_mfa() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let rpc = rpc_with_spawn();
    let mut client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);
    client.set_rpc_timeout(Duration::from_millis(50));

    let _ = client.erpc_call(atom("erlang"), atom("node"), vec![]).await;

    let sent_msgs = sent.lock().unwrap().clone();
    assert_eq!(
        sent_msgs.len(),
        1,
        "exactly one SpawnRequest should be sent"
    );

    let DistMessage::SpawnRequest {
        module: sent_module,
        function: sent_function,
        arity: sent_arity,
        arg_list,
        ..
    } = &sent_msgs[0]
    else {
        panic!("expected SpawnRequest, got {:?}", sent_msgs[0]);
    };
    assert_eq!(sent_module.as_str(), "erpc", "module mismatch");
    assert_eq!(sent_function.as_str(), "execute_call", "function mismatch");
    assert_eq!(*sent_arity, 4, "arity mismatch");

    // The requested MFA rides in the argument list: [result_ref, M, F, A].
    let Term::List { elements, tail: _ } = arg_list else {
        panic!("arg_list must be a proper list, got {arg_list:?}");
    };
    assert_eq!(elements.len(), 4, "arg_list must carry four elements");
    assert_eq!(elements[1], Term::Atom(atom("erlang")), "requested module");
    assert_eq!(elements[2], Term::Atom(atom("node")), "requested function");
    let expected_args = Term::List {
        elements: Vec::new(),
        tail: Box::new(Term::Nil),
    };
    assert_eq!(elements[3], expected_args, "requested args");

    client.shutdown().await;
}

#[tokio::test]
async fn erpc_cast_on_failing_adapter_surfaces_nodedown() {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    let rpc = rpc_with_spawn();
    let client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);

    let result = client.erpc_cast(atom("m"), atom("f"), vec![]).await;
    client.shutdown().await;

    let err = result.expect_err("expected Err on failing adapter");
    let msg = format!("{err}");
    assert!(
        msg.contains("NodeDown") || msg.contains("node went down"),
        "wrapper error should carry NodeDown on send failure: {msg}"
    );
}

#[tokio::test]
async fn erpc_call_on_failing_adapter_surfaces_nodedown() {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    let rpc = rpc_with_spawn();
    let client: AsyncClient<MockAsyncAdapter, TestError> = AsyncClient::spawn(adapter, rpc);

    let result = client.erpc_call(atom("m"), atom("f"), vec![]).await;
    client.shutdown().await;

    let err = result.expect_err("expected Err on failing adapter");
    let msg = format!("{err}");
    assert!(
        msg.contains("NodeDown") || msg.contains("node went down"),
        "wrapper error should carry NodeDown on send failure: {msg}"
    );
}
