use std::sync::Arc;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock_async::{
    MockAsyncAdapter, MockAsyncError, mock_peer_info, mock_rpc,
};
use erly_dist::tokio::ConnectOptions;
use erly_dist::{
    AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError, HandshakeIdentity, HandshakeRole,
    MonitorTarget, NodeDownReason,
};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

use erly_inspect::cluster::tokio::{ClusterTokioClient, ClusterTokioClientError};

fn atom_term(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("test atom"))
}

/// A valid probe reply: the node name atom.
fn probe_reply() -> Term {
    atom_term("peer@host")
}

fn badrpc_nodedown_reply() -> Term {
    Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")])
}

fn build_live(replies: Vec<Term>) -> ClusterTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// Like [`build_live`], but also returns the adapter's recorded outgoing
/// `DistMessage`s so a fixture can inspect the requests it drove.
fn build_live_recorded(
    replies: Vec<Term>,
) -> (
    ClusterTokioClient<MockAsyncAdapter>,
    std::sync::Arc<std::sync::Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    (
        ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
        sent,
    )
}

/// Extract each outgoing `rpc:call` the adapter recorded, in send order:
/// `(module, function, args)` from the `{'$gen_call', _, {call, M, F, A, _}}`
/// envelope.
fn sent_calls(sent: &[DistMessage]) -> Vec<(String, String, Vec<Term>)> {
    sent.iter()
        .filter_map(|msg| {
            let DistMessage::RegSend { message, .. } = msg else {
                return None;
            };
            let Term::Tuple(envelope) = message else {
                return None;
            };
            let Term::Tuple(request) = &envelope[2] else {
                return None;
            };
            let (Term::Atom(m), Term::Atom(f)) = (&request[1], &request[2]) else {
                return None;
            };
            let args = match &request[3] {
                Term::List { elements, .. } => elements.clone(),
                Term::Nil => vec![],
                _ => return None,
            };
            Some((m.as_str().to_owned(), f.as_str().to_owned(), args))
        })
        .collect()
}

fn build_failing_live() -> ClusterTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// An adapter that delays each `poll` by the next scripted real-time
/// duration (no delay once the script is exhausted), spending wall clock
/// so tests can drive a shared per-call deadline to expiry. Everything
/// else is delegated to [`MockAsyncAdapter`].
struct SlowPollAdapter {
    inner: MockAsyncAdapter,
    poll_delays: Vec<Duration>,
}

impl SlowPollAdapter {
    fn new(
        replies: Vec<Term>,
        poll_delays: Vec<Duration>,
    ) -> (Self, Arc<std::sync::Mutex<Vec<DistMessage>>>) {
        let (inner, sent) = MockAsyncAdapter::new(replies);
        (Self { inner, poll_delays }, sent)
    }
}

impl AsyncAdapter for SlowPollAdapter {
    type Error = MockAsyncError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), MockAsyncError> {
        self.inner.send(msg).await
    }

    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<MockAsyncError>> {
        self.inner.enqueue(msg)
    }

    fn try_flush(&mut self) -> Result<usize, MockAsyncError> {
        self.inner.try_flush()
    }

    fn pending_write_bytes(&self) -> usize {
        self.inner.pending_write_bytes()
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, MockAsyncError> {
        let delay = self.poll_delays.first().copied().unwrap_or(Duration::ZERO);
        if !self.poll_delays.is_empty() {
            self.poll_delays.remove(0);
        }
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        self.inner.poll().await
    }

    fn negotiated_flags(&self) -> DFlags {
        self.inner.negotiated_flags()
    }
}

// ---------------------------------------------------------------------------
// Lifecycle invariants
// ---------------------------------------------------------------------------

/// `peer()` returns the peer info passed at construction.
#[tokio::test]
async fn peer_returns_constructed_peer_info() {
    let live = build_live(vec![]);
    let peer = live.peer();
    assert_eq!(peer.name.as_str(), "target@127.0.0.1");
    assert_eq!(peer.creation, 7, "mock_peer_info creation must round-trip");
}

/// `close()` does not panic or leave anything dangling.
#[tokio::test]
async fn close_completes_cleanly() {
    let live = build_live(vec![]);
    live.close().await;
}

/// `set_timeout` is callable (compile-time shape check).
#[tokio::test]
async fn set_timeout_is_callable() {
    let mut live = build_live(vec![]);
    live.set_timeout(std::time::Duration::from_secs(10));
}

/// `ClusterTokioClient::connect` validates the local identity before
/// starting the fallible network setup: a `creation == 0` identity must
/// surface as `ZeroCreation` even though the handshake to a nonexistent
/// peer would also fail. Mirrors the blocking constructor's ordering.
#[tokio::test]
async fn connect_with_zero_creation_returns_typed_error_before_setup() {
    let local = HandshakeIdentity::new(
        NodeName::parse("erly@127.0.0.1").expect("valid node name"),
        0, // creation == 0: invalid for distribution-tier RPC
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("nonexistent@127.0.0.1").expect("valid node name");
    let result =
        ClusterTokioClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).await;
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("expected ZeroCreation error, but connect succeeded"),
    };
    assert!(
        matches!(err, ClusterTokioClientError::ZeroCreation(_)),
        "expected ZeroCreation before any network setup, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Round-trip
// ---------------------------------------------------------------------------

/// `probe` round-trip: returns the atom.
#[tokio::test]
async fn probe_round_trip_returns_atom() {
    let live = build_live(vec![probe_reply()]);
    let result = live.probe().await;
    assert!(result.is_ok(), "probe should succeed, got {result:?}");
    assert_eq!(result.unwrap().as_str(), "peer@host");
}

/// `process_list` happy path: returns a pid list.
#[tokio::test]
async fn process_list_returns_pid_list() {
    use erly_symbols::{Atom, Pid};
    let node = Atom::from_utf8(b"peer@host").expect("atom");
    let pid = Pid::new(node, 42, 0, 1);
    let reply = Term::List {
        elements: vec![Term::Pid(pid.clone())],
        tail: Box::new(Term::Nil),
    };
    let live = build_live(vec![reply]);
    let result = live.process_list().await.expect("process_list");
    assert_eq!(result, vec![pid]);
}

// ---------------------------------------------------------------------------
// Outbound auto-reply drain (shared with the sans-io session drive loop)
// ---------------------------------------------------------------------------

/// A peer `MONITOR_P` against the synthesised `self_pid`, arriving in the
/// same poll batch as the in-flight call's reply, must have its queued
/// `MONITOR_P_EXIT` auto-reply drained from `take_outbound` and sent.
///
/// Without the drain, the peer that ran `erlang:monitor(process, GleaderPid)`
/// (the `io.erl:1667` path) never receives its `'DOWN'` and hangs. The
/// sans-io session drains `take_outbound` after every `on_event` batch
/// (`erly_inspect::cluster::Session`); this pins the async drive loop to
/// the same behaviour. The assertions observe the locally recorded sends,
/// not receipt by the OTP peer.
#[tokio::test]
async fn drive_inner_drains_monitor_p_exit_auto_reply() {
    // Build the rpc up front so we can read its self_pid before handing it to
    // the client (self_pid comes from a process-global counter, so a separate
    // mock_rpc would not match the one the client drives).
    let rpc = mock_rpc();
    let self_pid = rpc.self_pid().clone();

    let monitorer = Pid::new(
        erly_symbols::Atom::from_utf8(b"peer@host").expect("atom"),
        100,
        0,
        1,
    );
    let mref = Ref::new(
        erly_symbols::Atom::from_utf8(b"peer@host").expect("atom"),
        1,
        &[42, 0, 1],
    )
    .expect("ref ids length 3");

    let monitor_event = DistEvent::Message(Box::new(DistMessage::MonitorP {
        from: monitorer.clone(),
        to: MonitorTarget::Pid(self_pid.clone()),
        ref_: mref.clone(),
    }));

    let (adapter, sent) =
        MockAsyncAdapter::inject_then_reply(vec![monitor_event], vec![probe_reply()]);
    let live = ClusterTokioClient::with_adapter(adapter, rpc, mock_peer_info());

    // The call resolves normally (the reply rides the same batch).
    let result = live.probe().await.expect("probe should resolve");
    assert_eq!(result.as_str(), "peer@host");

    // And the MONITOR_P_EXIT auto-reply must have been drained and sent:
    // exactly one exit, with every field the dist state machine answers a
    // monitor against a synthesised identity with (source self pid, target
    // monitorer, reference, `noproc` reason).
    let sent = sent.lock().unwrap();
    let monitor_exits: Vec<_> = sent
        .iter()
        .filter(|m| matches!(m, DistMessage::MonitorPExit { .. }))
        .collect();
    assert_eq!(
        monitor_exits.len(),
        1,
        "exactly one MONITOR_P_EXIT auto-reply must be drained; sent={sent:?}"
    );
    let DistMessage::MonitorPExit {
        from,
        to,
        ref_,
        reason,
    } = monitor_exits[0]
    else {
        unreachable!("filtered to MonitorPExit above")
    };
    assert_eq!(
        *from,
        MonitorTarget::Pid(self_pid),
        "the exit source must be the monitored self pid; sent={sent:?}"
    );
    assert_eq!(*to, monitorer);
    assert_eq!(*ref_, mref);
    assert_eq!(
        *reason,
        atom_term("noproc"),
        "expected the noproc auto-reply reason"
    );
}

// ---------------------------------------------------------------------------
// Error paths
// ---------------------------------------------------------------------------

/// `MockAsyncAdapter::failing()` preserves the `probe` call label and source.
#[tokio::test]
async fn send_failure_surfaces_as_adapter_variant() {
    let live = build_failing_live();
    let err = live.probe().await.unwrap_err();
    let ClusterTokioClientError::Adapter { call, source } = err else {
        panic!("expected Adapter, got {err:?}");
    };
    assert_eq!(call, "probe");
    assert!(source.downcast_ref::<MockAsyncError>().is_some());
}

/// `process_list` preserves its own call label on adapter failure.
#[tokio::test]
async fn process_list_send_failure_surfaces_as_adapter_variant() {
    let live = build_failing_live();
    let err = live.process_list().await.unwrap_err();
    let ClusterTokioClientError::Adapter { call, source } = err else {
        panic!("expected Adapter, got {err:?}");
    };
    assert_eq!(call, "process_list");
    assert!(source.downcast_ref::<MockAsyncError>().is_some());
}

/// Channel close after send surfaces as `NodeDown`.
#[tokio::test]
async fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAsyncAdapter::dropping_after_send();
    let live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.probe().await;
    assert!(
        matches!(
            result,
            Err(ClusterTokioClientError::NodeDown {
                call: "probe",
                reason: Some(NodeDownReason::ConnectionClosed)
            })
        ),
        "expected NodeDown with ConnectionClosed reason, got {result:?}"
    );
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("ConnectionClosed"),
        "display must include the captured close reason, got {msg}"
    );
}

/// A peer that closes with a known dist-layer reason surfaces that reason
/// in `NodeDown { reason }` rather than dropping it.
///
/// Mirrors the sans-io session, which captures `observe_close_reason`
/// before the `on_event` loop and threads it into `NodeDown`
/// (`erly_inspect::cluster::Session`).
#[tokio::test]
async fn node_down_carries_net_tick_timeout_reason() {
    let (adapter, _sent) = MockAsyncAdapter::closing_with_reason(NodeDownReason::NetTickTimeout);
    let live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.probe().await;
    assert!(
        matches!(
            result,
            Err(ClusterTokioClientError::NodeDown {
                call: "probe",
                reason: Some(NodeDownReason::NetTickTimeout)
            })
        ),
        "expected NodeDown {{ reason: Some(NetTickTimeout) }}, got {result:?}"
    );
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("NetTickTimeout"),
        "display must include the captured close reason, got {msg}"
    );
}

/// Once the Rpc state machine records a close, every later drive path
/// short-circuits with the same reason instead of degrading it to `None`.
#[tokio::test]
async fn post_close_calls_preserve_node_down_reason() {
    let (adapter, _sent) = MockAsyncAdapter::closing_with_reason(NodeDownReason::NetTickTimeout);
    let live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let first = live.probe().await;
    assert!(matches!(
        first,
        Err(ClusterTokioClientError::NodeDown {
            call: "probe",
            reason: Some(NodeDownReason::NetTickTimeout),
        })
    ));

    let direct = live.process_list().await;
    assert!(matches!(
        direct,
        Err(ClusterTokioClientError::NodeDown {
            call: "process_list",
            reason: Some(NodeDownReason::NetTickTimeout),
        })
    ));

    let delegated = live.net_kernel_state().await;
    assert!(matches!(
        delegated,
        Err(ClusterTokioClientError::NodeDown {
            call: "net_kernel_state",
            reason: Some(NodeDownReason::NetTickTimeout),
        })
    ));
}

/// `drive_inner`'s `is_badrpc` short-circuit fires before the verb parser
/// when a direct cluster verb receives a `{badrpc, Reason}` envelope.
#[tokio::test]
async fn drive_inner_badrpc_reply_surfaces_as_cluster_bad_rpc() {
    let live = build_live(vec![badrpc_nodedown_reply()]);
    let err = live.probe().await.unwrap_err();
    match err {
        ClusterTokioClientError::Cluster {
            call,
            source: erly_inspect::cluster::SessionError::BadRpc(reason),
        } => {
            assert_eq!(call, "probe");
            assert_eq!(
                reason,
                atom_term("nodedown"),
                "badrpc reason must be preserved"
            );
        }
        other => {
            panic!("expected Cluster(BadRpc(_)) from drive_inner is_badrpc check; got {other:?}")
        }
    }
}

// ---------------------------------------------------------------------------
// Error-mapping invariants
// ---------------------------------------------------------------------------

/// `map_session_error` maps `Timeout` to `RpcTimeout { call }`.
#[test]
fn session_timeout_maps_to_rpc_timeout() {
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_inspect::cluster::SessionError;
    use erly_inspect::cluster::tokio::error::map_session_error;

    let err: SessionError<MockAsyncError> = SessionError::Timeout;
    let live_err = map_session_error(err, "process_list");
    assert!(
        matches!(
            live_err,
            ClusterTokioClientError::RpcTimeout {
                call: "process_list"
            }
        ),
        "expected RpcTimeout, got {live_err:?}"
    );
}

/// `map_session_error` maps `NodeDown` to `NodeDown { call }`.
#[test]
fn session_node_down_maps_to_node_down() {
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_inspect::cluster::SessionError;
    use erly_inspect::cluster::tokio::error::map_session_error;

    let err: SessionError<MockAsyncError> = SessionError::NodeDown { reason: None };
    let live_err = map_session_error(err, "probe");
    assert!(
        matches!(
            live_err,
            ClusterTokioClientError::NodeDown {
                call: "probe",
                reason: None
            }
        ),
        "expected NodeDown, got {live_err:?}"
    );
}

/// `map_session_error` retains the call for `Cluster(_)`.
#[test]
fn session_cluster_error_retains_call() {
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_inspect::cluster::tokio::error::map_session_error;
    use erly_inspect::cluster::{ClusterError, SessionError};

    let inner: SessionError<MockAsyncError> =
        SessionError::Cluster(ClusterError::InvalidArgument { reason: "test" });
    let live_err = map_session_error(inner, "process_list");
    let msg = live_err.to_string();
    match live_err {
        ClusterTokioClientError::Cluster {
            call,
            source:
                SessionError::Cluster(erly_inspect::cluster::tokio::ClusterError::InvalidArgument {
                    reason,
                }),
        } => {
            assert_eq!(call, "process_list");
            assert_eq!(reason, "test", "nested reason must be preserved");
        }
        other => panic!("expected contextual Cluster(InvalidArgument), got {other:?}"),
    }
    assert!(msg.contains("during process_list"));
}

/// `map_session_error` retains the call for `BadReply`.
#[test]
fn session_bad_reply_retains_call() {
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_inspect::cluster::tokio::error::map_session_error;
    use erly_inspect::cluster::{ReplyParseError, SessionError, TermDescription};

    let inner: SessionError<MockAsyncError> = SessionError::BadReply {
        reason: ReplyParseError::UnexpectedShape {
            context: "test reply",
            got: TermDescription::Atom("unexpected".into()),
        },
    };
    let live_err = map_session_error(inner, "registered");
    let msg = live_err.to_string();
    match live_err {
        ClusterTokioClientError::Cluster {
            call,
            source: SessionError::BadReply { reason },
        } => {
            assert_eq!(call, "registered");
            assert_eq!(
                reason,
                ReplyParseError::UnexpectedShape {
                    context: "test reply",
                    got: TermDescription::Atom("unexpected".into()),
                },
                "forwarded context and description must be preserved"
            );
        }
        other => panic!("expected contextual BadReply, got {other:?}"),
    }
    assert!(msg.contains("during registered"));
}

/// `map_session_error` retains the call for `BadRpc(_)`.
#[test]
fn session_bad_rpc_retains_call() {
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_inspect::cluster::SessionError;
    use erly_inspect::cluster::tokio::error::map_session_error;

    let inner: SessionError<MockAsyncError> = SessionError::BadRpc(atom_term("undef"));
    let live_err = map_session_error(inner, "process_list");
    let msg = live_err.to_string();
    match live_err {
        ClusterTokioClientError::Cluster {
            call,
            source: SessionError::BadRpc(term),
        } => {
            assert_eq!(call, "process_list");
            assert_eq!(
                term,
                atom_term("undef"),
                "forwarded reason term must be preserved"
            );
        }
        other => panic!("expected contextual BadRpc, got {other:?}"),
    }
    assert!(msg.contains("during process_list"));
}

// ---------------------------------------------------------------------------
// close() drains the outbound queue
// ---------------------------------------------------------------------------

/// `close()` drains the `Rpc` outbound queue before the adapter is dropped.
///
/// When `Rpc` has queued auto-replies (e.g. `MONITOR_P_EXIT` from a peer
/// monitor), `close()` must send them before dropping the adapter. The
/// monitor event is fed to the state machine BEFORE the client owns it, so
/// no drive loop ever runs: the queued exit can only reach the wire through
/// close()'s drain, and the adapter's send recorder must hold exactly that
/// one message.
#[tokio::test]
async fn close_drains_outbound_before_dropping_adapter() {
    let mut rpc = mock_rpc();
    let self_pid = rpc.self_pid().clone();

    let monitorer = Pid::new(Atom::from_utf8(b"peer@host").expect("atom"), 200, 0, 1);
    let mref = Ref::new(Atom::from_utf8(b"peer@host").expect("atom"), 2, &[99, 0, 1])
        .expect("ref ids length 3");

    // The MonitorP handler unconditionally answers a monitor against our
    // synthesised caller pid with a queued MONITOR_P_EXIT; no pending call
    // or drive loop is required.
    rpc.on_event(DistEvent::Message(Box::new(DistMessage::MonitorP {
        from: monitorer.clone(),
        to: MonitorTarget::Pid(self_pid.clone()),
        ref_: mref.clone(),
    })));

    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let live = ClusterTokioClient::with_adapter(adapter, rpc, mock_peer_info());

    // No drive loop has run, so nothing has been sent yet; only close()'s
    // drain can put the exit on the wire.
    live.close().await;

    let sent = sent.lock().unwrap();
    assert!(
        matches!(
            sent.as_slice(),
            [DistMessage::MonitorPExit { to, ref_, .. }] if *to == monitorer && *ref_ == mref
        ),
        "close() must drain take_outbound and send the MONITOR_P_EXIT; sent={sent:?}"
    );
}

// ---------------------------------------------------------------------------
// Drive-loop deadline (timeout) path
// ---------------------------------------------------------------------------

/// A sub-millisecond timeout fires `RpcTimeout` through the drive loop's
/// deadline arithmetic.
///
/// `MockAsyncAdapter::new(vec![])` returns an empty event batch on every
/// poll (no reply is ever enqueued).  With a 1 ns timeout the deadline
/// passes before the first poll returns, so the `remaining.is_zero()` guard
/// or the post-poll `Instant::now() >= deadline` check fires and the call
/// returns `RpcTimeout`.  Without any timeout logic the same mock would
/// keep the drive loop polling forever, so the call would hang (and the
/// test with it), not silently pass, because no reply ever arrives.
#[tokio::test]
async fn drive_loop_deadline_fires_rpc_timeout() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    // 1 ns is guaranteed to expire before the drive loop gets to check it.
    live.set_timeout(std::time::Duration::from_nanos(1));
    let started = std::time::Instant::now();
    let err = live.probe().await.unwrap_err();
    assert!(
        matches!(err, ClusterTokioClientError::RpcTimeout { call: "probe" }),
        "expected RpcTimeout {{ call: \"probe\" }}, got {err:?}"
    );
    // The error label alone cannot distinguish the selected 1 ns budget
    // from the client's 5 s default (an empty reply queue ends either
    // wait the same way). A return far below the default proves the
    // configured deadline, not the default one, ended the wait.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "the selected 1 ns budget must end the wait, not the 5 s default; took {:?}",
        started.elapsed()
    );
}

/// The timeout stores any `Duration` verbatim, including a value above the
/// u64-nanos boundary that a nanosecond storage format cannot represent.
#[test]
fn set_timeout_round_trips_above_u64_nanos() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let timeout = std::time::Duration::from_secs(u64::MAX);
    live.set_timeout(timeout);
    assert_eq!(live.timeout(), timeout);
}

/// Same deadline path through `drive_codec` (the `net_kernel_state` verb).
///
/// Five `drive_codec`-routed methods all share the same timeout machinery.
/// This pins the deadline path specifically for the `drive_codec` loop.
#[tokio::test]
async fn drive_codec_deadline_fires_rpc_timeout() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
    let mut live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_timeout(std::time::Duration::from_nanos(1));
    let started = std::time::Instant::now();
    let err = live.net_kernel_state().await.unwrap_err();
    assert!(
        matches!(
            err,
            ClusterTokioClientError::RpcTimeout {
                call: "net_kernel_state"
            }
        ),
        "expected RpcTimeout {{ call: \"net_kernel_state\" }}, got {err:?}"
    );
    // The labeled timeout alone cannot distinguish the selected 1 ns
    // budget from the client's 5 s default through the yielding mock.
    // A return far below the default proves the codec path applied the
    // configured deadline.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "the selected 1 ns budget must end the codec wait, not the 5 s default; took {:?}",
        started.elapsed()
    );
}

// ---------------------------------------------------------------------------
// Cancellation safety
// ---------------------------------------------------------------------------

/// Dropping a `probe()` future mid-await leaves the original client's
/// `Mutex<Inner<A>>` in a consistent state: the lock can be re-acquired
/// immediately after the cancel without deadlock.
///
/// The cancellation-safety contract includes releasing the lock so another
/// caller can proceed. The private drive-loop guard's unit test pins the
/// complementary pending-entry cleanup invariant.
///
/// An adapter with no queued reply keeps `probe()` in its drive loop. An
/// independent short timeout then drops that in-flight future after the
/// request has been sent. Rust drops the pending-call guard first and the
/// mutex guard afterwards while unwinding the future's state.
#[tokio::test]
async fn cancelled_drive_future_leaves_state_consistent() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let cancelled = tokio::time::timeout(std::time::Duration::from_millis(10), live.probe()).await;
    assert!(
        cancelled.is_err(),
        "the no-reply adapter must keep probe pending until the outer timeout cancels it"
    );
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "probe must allocate and send its request before cancellation"
    );

    // After cancellation, the original client's mutex must be acquirable.
    // `try_lock` succeeds instantly if and only if the guard was released.
    assert!(
        live.try_lock_inner_for_test(),
        "inner mutex must be released after a cancelled probe(); original client has a deadlock or leaked guard"
    );
}

/// Codec-delegated verbs use a separate drive loop, so cancellation must
/// release its mutex guard and run the same pending-entry guard there too.
#[tokio::test]
async fn cancelled_drive_codec_future_leaves_state_consistent() {
    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let cancelled = tokio::time::timeout(
        std::time::Duration::from_millis(10),
        live.net_kernel_state(),
    )
    .await;
    assert!(
        cancelled.is_err(),
        "the no-reply adapter must keep net_kernel_state pending until cancellation"
    );
    assert_eq!(
        sent.lock().unwrap().len(),
        1,
        "net_kernel_state must send its request before cancellation"
    );
    assert!(
        live.try_lock_inner_for_test(),
        "inner mutex must be released after a cancelled codec-delegated call"
    );
}

// ---------------------------------------------------------------------------
// F-0009: drive_codec method coverage
// ---------------------------------------------------------------------------

// -- net_kernel_state --------------------------------------------------------

/// `net_kernel_state` happy path: `DistState { started: No }` from the
/// atom `ignored` reply (the simplest valid reply shape).
#[tokio::test]
async fn net_kernel_state_happy_path_returns_dist_state() {
    // The `ignored` atom is the simplest valid reply: OTP returns it when
    // distribution is not running, and the decoder maps it to
    // DistState { started: No, name: None, name_type: None, name_domain: None }.
    let reply = atom_term("ignored");
    let live = build_live(vec![reply]);
    let result = live.net_kernel_state().await;
    assert!(
        result.is_ok(),
        "net_kernel_state should succeed with ignored atom; got {result:?}"
    );
    let state = result.unwrap();
    assert_eq!(
        state.started,
        erly_inspect::net_kernel::StartedKind::No,
        "StartedKind should be No for ignored reply"
    );
}

/// `net_kernel_state` bad-reply path: an integer is not a valid reply shape.
///
/// The decoder expects a map (or the atom `ignored`).  An integer reply
/// causes `parse_get_state_reply` to return `Err(NetKernelError::UnexpectedReply)`,
/// which `drive_codec` maps to `ClusterTokioClientError::Cluster {
/// source: BadReply { .. }, .. }`.
#[tokio::test]
async fn net_kernel_state_bad_reply_surfaces_as_cluster_bad_reply() {
    let bad_reply = Term::SmallInteger(42);
    let live = build_live(vec![bad_reply]);
    let err = live.net_kernel_state().await.unwrap_err();
    assert!(
        matches!(
            err,
            ClusterTokioClientError::Cluster {
                call: "net_kernel_state",
                source: erly_inspect::cluster::SessionError::BadReply { .. }
            }
        ),
        "expected Cluster(BadReply), got {err:?}"
    );
}

// -- net_ticktime ------------------------------------------------------------

/// `net_ticktime` happy path: integer 60 decodes as `Seconds(60)`.
#[tokio::test]
async fn net_ticktime_happy_path_returns_seconds() {
    // SmallInteger(60) -> NetTicktime::Seconds(60)
    let reply = Term::SmallInteger(60);
    let live = build_live(vec![reply]);
    let result = live.net_ticktime().await;
    assert!(
        result.is_ok(),
        "net_ticktime should succeed with integer reply; got {result:?}"
    );
    assert_eq!(
        result.unwrap(),
        erly_inspect::net_kernel::NetTicktime::Seconds(60),
        "NetTicktime should be Seconds(60)"
    );
}

/// `net_ticktime` bad-reply path: atom `ok` is not a valid reply shape.
#[tokio::test]
async fn net_ticktime_bad_reply_surfaces_as_cluster_bad_reply() {
    let bad_reply = atom_term("ok");
    let live = build_live(vec![bad_reply]);
    let err = live.net_ticktime().await.unwrap_err();
    assert!(
        matches!(
            err,
            ClusterTokioClientError::Cluster {
                call: "net_ticktime",
                source: erly_inspect::cluster::SessionError::BadReply { .. }
            }
        ),
        "expected Cluster(BadReply), got {err:?}"
    );
}

// -- peer_node_name ----------------------------------------------------------

/// `peer_node_name` happy path: atom reply decodes as `NodeName::Named`.
#[tokio::test]
async fn peer_node_name_happy_path_returns_named() {
    let reply = atom_term("remotenode@host");
    let live = build_live(vec![reply]);
    let result = live.peer_node_name().await;
    assert!(
        result.is_ok(),
        "peer_node_name should succeed with atom reply; got {result:?}"
    );
    assert!(
        matches!(
            result.unwrap(),
            erly_inspect::net_kernel::NodenameOutcome::Named(_)
        ),
        "NodenameOutcome should be Named"
    );
}

/// `peer_node_name` bad-reply path: an integer is not a valid reply shape.
#[tokio::test]
async fn peer_node_name_bad_reply_surfaces_as_cluster_bad_reply() {
    let bad_reply = Term::SmallInteger(1);
    let live = build_live(vec![bad_reply]);
    let err = live.peer_node_name().await.unwrap_err();
    assert!(
        matches!(
            err,
            ClusterTokioClientError::Cluster {
                call: "peer_node_name",
                source: erly_inspect::cluster::SessionError::BadReply { .. }
            }
        ),
        "expected Cluster(BadReply), got {err:?}"
    );
}

// -- globally_registered_names -----------------------------------------------

/// `globally_registered_names` happy path: nil list decodes as empty vec.
#[tokio::test]
async fn globally_registered_names_happy_path_returns_empty_vec() {
    let reply = Term::Nil;
    let live = build_live(vec![reply]);
    let result = live.globally_registered_names().await;
    assert!(
        result.is_ok(),
        "globally_registered_names should succeed with nil reply; got {result:?}"
    );
    assert!(
        result.unwrap().is_empty(),
        "should return empty vec for nil"
    );
}

/// `globally_registered_names` bad-reply path: an integer is not a valid
/// reply shape (the decoder expects a list or nil).
#[tokio::test]
async fn globally_registered_names_bad_reply_surfaces_as_cluster_bad_reply() {
    let bad_reply = Term::SmallInteger(99);
    let live = build_live(vec![bad_reply]);
    let err = live.globally_registered_names().await.unwrap_err();
    assert!(
        matches!(
            err,
            ClusterTokioClientError::Cluster {
                call: "globally_registered_names",
                source: erly_inspect::cluster::SessionError::BadReply { .. }
            }
        ),
        "expected Cluster(BadReply), got {err:?}"
    );
}

// -- whereis_globally --------------------------------------------------------

/// `whereis_globally` happy path: atom `undefined` decodes as `None`.
#[tokio::test]
async fn whereis_globally_happy_path_not_found_returns_none() {
    let reply = atom_term("undefined");
    let live = build_live(vec![reply]);
    let name = Term::Atom(Atom::from_utf8(b"myname").expect("atom"));
    let result = live.whereis_globally(name).await;
    assert!(
        result.is_ok(),
        "whereis_globally should succeed with undefined reply; got {result:?}"
    );
    assert!(
        result.unwrap().is_none(),
        "undefined reply should decode as None"
    );
}

/// `whereis_globally` bad-reply path: an integer is not a valid reply shape.
#[tokio::test]
async fn whereis_globally_bad_reply_surfaces_as_cluster_bad_reply() {
    let bad_reply = Term::SmallInteger(7);
    let live = build_live(vec![bad_reply]);
    let name = Term::Atom(Atom::from_utf8(b"anyname").expect("atom"));
    let err = live.whereis_globally(name).await.unwrap_err();
    assert!(
        matches!(
            err,
            ClusterTokioClientError::Cluster {
                call: "whereis_globally",
                source: erly_inspect::cluster::SessionError::BadReply { .. }
            }
        ),
        "expected Cluster(BadReply), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// F-0010: previously untested verb round-trips
// ---------------------------------------------------------------------------

// -- nodes -------------------------------------------------------------------

/// `nodes` happy path: a single-element list of node-name atoms decodes as
/// `Vec<NodeName>` with one entry.
///
/// Wire shape: `[atom()]` where each atom is a parseable `node@host` string.
/// Reference: `erts/preloaded/src/erlang.erl::nodes/0`.
#[tokio::test]
async fn nodes_round_trip_returns_node_list() {
    let node_atom = Term::Atom(Atom::from_utf8(b"other@127.0.0.1").expect("atom"));
    let reply = Term::List {
        elements: vec![node_atom],
        tail: Box::new(Term::Nil),
    };
    let live = build_live(vec![reply]);
    let result = live.nodes().await.expect("nodes");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].as_str(), "other@127.0.0.1");
}

// -- nodes_filtered ----------------------------------------------------------

/// `nodes_filtered(Connected)` happy path: nil list decodes as empty vec.
///
/// `erlang:nodes(connected)` returns every connected peer (visible + hidden).
/// An empty list is a valid reply (no peers connected).
/// Reference: `erts/preloaded/src/erlang.erl::nodes/1`.
#[tokio::test]
async fn nodes_filtered_round_trip_returns_empty_vec() {
    use erly_inspect::cluster::tokio::NodeFilter;
    let reply = Term::Nil;
    let live = build_live(vec![reply]);
    let result = live
        .nodes_filtered(NodeFilter::Connected)
        .await
        .expect("nodes_filtered");
    assert!(result.is_empty(), "expected empty vec for nil reply");
}

// -- system_flag -------------------------------------------------------------

/// `system_flag(BacktraceDepth(16))` happy path: OTP returns the previous
/// integer value; decodes as `SystemFlagPrevious::UnsignedInteger`.
///
/// Wire shape: `non_neg_integer()` for `BacktraceDepth`.
/// Reference: `erts/preloaded/src/erlang.erl::system_flag/2`.
#[tokio::test]
async fn system_flag_round_trip_returns_previous_value() {
    use erly_inspect::cluster::tokio::{SystemFlag, SystemFlagPrevious};
    // Previous value of backtrace_depth was 8.
    let reply = Term::SmallInteger(8);
    let live = build_live(vec![reply]);
    let result = live
        .system_flag(SystemFlag::BacktraceDepth(16))
        .await
        .expect("system_flag");
    assert_eq!(
        result,
        SystemFlagPrevious::UnsignedInteger(8),
        "expected UnsignedInteger(8) for SmallInteger(8) reply"
    );
}

// -- system_info_one ---------------------------------------------------------

/// `system_info_one(ProcessCount)` happy path: integer reply decodes as
/// `SystemInfoValue::UnsignedInteger`.
///
/// Wire shape for `process_count`: `pos_integer()`.
/// Reference: `erts/preloaded/src/erlang.erl::system_info/1`.
#[tokio::test]
async fn system_info_one_round_trip_returns_typed_value() {
    use erly_inspect::cluster::tokio::{SystemInfoKey, SystemInfoValue};
    let reply = Term::SmallInteger(42);
    let live = build_live(vec![reply]);
    let result = live
        .system_info_one(SystemInfoKey::ProcessCount)
        .await
        .expect("system_info_one");
    assert_eq!(
        result,
        SystemInfoValue::UnsignedInteger(42),
        "expected UnsignedInteger(42)"
    );
}

// -- memory ------------------------------------------------------------------

/// `memory` happy path: proplist with `total` and `processes` keys decodes
/// into a `MemorySnapshot` with those fields populated.
///
/// Wire shape: `[{atom(), non_neg_integer()}]` proplist.
/// Reference: `erts/preloaded/src/erlang.erl::memory/0`.
#[tokio::test]
async fn memory_round_trip_returns_snapshot() {
    fn kv(k: &str, v: i32) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(k.as_bytes()).expect("atom")),
            Term::Integer(v),
        ])
    }
    let reply = Term::List {
        elements: vec![
            kv("total", 1_000_000),
            kv("processes", 200_000),
            kv("processes_used", 180_000),
            kv("system", 800_000),
            kv("atom", 10_000),
            kv("atom_used", 9_000),
            kv("binary", 50_000),
            kv("code", 300_000),
            kv("ets", 20_000),
        ],
        tail: Box::new(Term::Nil),
    };
    let live = build_live(vec![reply]);
    let result = live.memory().await.expect("memory");
    // Every supplied metric must survive the round trip.
    assert_eq!(result.total, Some(1_000_000));
    assert_eq!(result.processes, Some(200_000));
    assert_eq!(result.processes_used, Some(180_000));
    assert_eq!(result.system, Some(800_000));
    assert_eq!(result.atom, Some(10_000));
    assert_eq!(result.atom_used, Some(9_000));
    assert_eq!(result.binary, Some(50_000));
    assert_eq!(result.code, Some(300_000));
    assert_eq!(result.ets, Some(20_000));
}

// -- statistics --------------------------------------------------------------

/// `statistics(RunQueue)` happy path: integer reply decodes as
/// `StatisticsValue::Integer`.
///
/// Wire shape for `run_queue`: `non_neg_integer()`.
/// Reference: `erts/preloaded/src/erlang.erl::statistics/1`.
#[tokio::test]
async fn statistics_round_trip_returns_integer_value() {
    use erly_inspect::cluster::tokio::{StatisticsKey, StatisticsValue};
    let reply = Term::SmallInteger(3);
    let live = build_live(vec![reply]);
    let result = live
        .statistics(StatisticsKey::RunQueue)
        .await
        .expect("statistics");
    assert_eq!(
        result,
        StatisticsValue::Integer(3),
        "expected Integer(3) for run_queue reply"
    );
}

// -- application_master_child ------------------------------------------------

/// `application_master_child` happy path: a `{RootSupervisorPid, Module}`
/// 2-tuple reply decodes as `Some(Pid)`.
///
/// Wire shape: `{pid(), module()}` or the atom `error`.
/// Reference: `lib/kernel/src/application_master.erl::get_child/1`.
#[tokio::test]
async fn application_master_child_round_trip_returns_some_pid() {
    let node = Atom::from_utf8(b"peer@host").expect("atom");
    let child_pid = Pid::new(node.clone(), 77, 0, 1);
    // The reply is a 2-tuple: {RootSupervisorPid, AppCallbackModule}.
    let reply = Term::Tuple(vec![
        Term::Pid(child_pid.clone()),
        Term::Atom(Atom::from_utf8(b"my_app").expect("atom")),
    ]);
    let master_pid = Pid::new(node, 50, 0, 1);
    let (live, sent) = build_live_recorded(vec![reply]);
    let result = live
        .application_master_child(master_pid.clone())
        .await
        .expect("application_master_child");
    assert_eq!(
        result,
        Some(child_pid),
        "expected Some(child_pid) for 2-tuple reply"
    );
    // The recorded request must carry the requested master identity, not
    // just any pid argument.
    assert_eq!(
        sent_calls(&sent.lock().expect("sent lock")),
        vec![(
            "application_master".to_owned(),
            "get_child".to_owned(),
            vec![Term::Pid(master_pid)]
        )],
        "the outgoing request must target get_child with the master pid"
    );
}

// ---------------------------------------------------------------------------
// F-0011: drive_codec BadRpc path
// ---------------------------------------------------------------------------

/// `drive_codec`'s `is_badrpc` short-circuit fires before the parse closure
/// when the reply is a `{badrpc, Reason}` envelope.
///
/// This exercises the `drive_codec` copy of the badrpc guard. The direct
/// cluster verbs use the same guard in `drive_inner`, covered separately by
/// `drive_inner_badrpc_reply_surfaces_as_cluster_bad_rpc`.
///
/// We use `net_kernel_state` as the representative `drive_codec`-routed verb.
#[tokio::test]
async fn drive_codec_badrpc_reply_surfaces_as_cluster_bad_rpc() {
    let live = build_live(vec![badrpc_nodedown_reply()]);
    let err = live.net_kernel_state().await.unwrap_err();
    let ClusterTokioClientError::Cluster { call, source } = err else {
        panic!("expected Cluster wrapper, got a different variant");
    };
    assert_eq!(call, "net_kernel_state");
    // The badrpc guard selects the whole envelope: the reason the mock
    // supplied must survive the drive_codec path.
    let erly_inspect::cluster::SessionError::BadRpc(reason) = source else {
        panic!("expected SessionError::BadRpc from drive_codec is_badrpc check");
    };
    assert_eq!(reason, atom_term("nodedown"));
}

// ---------------------------------------------------------------------------
// Blocking-parity verbs: code_which, ets_first_keys, nodes_connected
// ---------------------------------------------------------------------------

// -- code_which --------------------------------------------------------------

/// `code_which` maps a `non_existing` reply to `None`.
#[tokio::test]
async fn code_which_non_existing_returns_none() {
    let live = build_live(vec![atom_term("non_existing")]);
    let loc = live
        .code_which(Atom::known("no_such_module"))
        .await
        .expect("code_which");
    assert!(loc.is_none(), "non_existing maps to None");
}

/// `code_which` maps a `preloaded` reply to `Some(ModuleSource::Preloaded)`.
#[tokio::test]
async fn code_which_preloaded_returns_some() {
    use erly_inspect::cluster::tokio::ModuleSource;
    let live = build_live(vec![atom_term("preloaded")]);
    let loc = live
        .code_which(Atom::known("erlang"))
        .await
        .expect("code_which");
    assert_eq!(loc, Some(ModuleSource::Preloaded));
}

// -- nodes_connected ---------------------------------------------------------

/// `nodes_connected` happy path: a single-element list of node-name atoms
/// decodes as `Vec<NodeName>` with one entry.
///
/// `erlang:nodes(connected)` returns every connected peer (visible + hidden).
/// Reference: `erts/preloaded/src/erlang.erl::nodes/1`.
#[tokio::test]
async fn nodes_connected_round_trip_returns_node_list() {
    let node_atom = Term::Atom(Atom::from_utf8(b"hidden@127.0.0.1").expect("atom"));
    let reply = Term::List {
        elements: vec![node_atom],
        tail: Box::new(Term::Nil),
    };
    let (live, sent) = build_live_recorded(vec![reply]);
    let result = live.nodes_connected().await.expect("nodes_connected");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].as_str(), "hidden@127.0.0.1");
    // The request must select the connected-node route (`nodes(connected)`),
    // not the plain visible-nodes `erlang:nodes/0` call.
    assert_eq!(
        sent_calls(&sent.lock().expect("sent lock")),
        vec![(
            "erlang".to_owned(),
            "nodes".to_owned(),
            vec![atom_term("connected")]
        )],
        "nodes_connected must send the connected selector"
    );
}

// -- ets_first_keys ----------------------------------------------------------

/// `ets_first_keys` happy path: the companion probe (`code:which`) reports the
/// module present, then the companion call returns `{ok, Keys}`.
///
/// Two round trips share one deadline; the mock feeds the probe reply first
/// (`preloaded` -> present) and the companion reply second.
#[tokio::test]
async fn ets_first_keys_returns_keys_when_companion_present() {
    use erly_inspect::cluster::tokio::EtsTableId;
    let probe_reply = atom_term("preloaded");
    let keys_reply = Term::Tuple(vec![
        atom_term("ok"),
        Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        },
    ]);
    let (live, sent) = build_live_recorded(vec![probe_reply, keys_reply]);
    let keys = live
        .ets_first_keys(EtsTableId::Name(Atom::known("my_table")), 5)
        .await
        .expect("ets_first_keys");
    assert_eq!(keys, vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
    // Both RPC legs went out, in order: the companion probe, then the
    // companion verb carrying the table and the requested count.
    assert_eq!(
        sent_calls(&sent.lock().expect("sent lock")),
        vec![
            (
                "code".to_owned(),
                "which".to_owned(),
                vec![atom_term("erly_companion")]
            ),
            (
                "erly_companion".to_owned(),
                "ets_first_keys".to_owned(),
                vec![atom_term("my_table"), Term::SmallInteger(5)]
            ),
        ],
        "probe and companion call must be issued in order"
    );
}

/// `ets_first_keys` spends ONE budget across the probe and the companion
/// call: a probe reply that consumes part of it leaves the companion leg
/// only the remainder, so a companion reply arriving past the shared
/// deadline times out the whole call. A fresh per-leg deadline at the
/// companion call would instead deliver the keys, which is the regression
/// this test pins.
///
/// The poll delays are real wall clock against a 500 ms budget: the probe
/// reply lands at ~100 ms, the companion reply at ~450 ms (within a fresh
/// 500 ms leg budget, past the ~400 ms shared remainder).
#[tokio::test]
async fn ets_first_keys_companion_leg_gets_no_fresh_deadline() {
    use erly_inspect::cluster::tokio::EtsTableId;
    let probe_reply = atom_term("preloaded");
    let keys_reply = Term::Tuple(vec![
        atom_term("ok"),
        Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        },
    ]);
    let (adapter, sent) = SlowPollAdapter::new(
        vec![probe_reply, keys_reply],
        vec![Duration::from_millis(100), Duration::from_millis(450)],
    );
    let mut live = ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_timeout(Duration::from_millis(500));

    let err = live
        .ets_first_keys(EtsTableId::Name(Atom::known("my_table")), 5)
        .await
        .expect_err("the shared budget must expire during the companion wait");
    assert!(
        matches!(&err, ClusterTokioClientError::RpcTimeout { call } if *call == "ets_first_keys"),
        "expected RpcTimeout from the shared deadline, got {err:?}"
    );
    // Raw send count first, so a spurious extra send of any message shape
    // fails here before the shape-filtered assertions below.
    assert_eq!(
        sent.lock().expect("sent lock").len(),
        2,
        "the probe and the companion call must both be sent; \
         the deadline expires waiting for the companion reply"
    );
}

/// `ets_first_keys` surfaces `CompanionRequired` when the probe reports the
/// `erly_companion` module absent (`non_existing`), without issuing the
/// companion call.
#[tokio::test]
async fn ets_first_keys_companion_absent_surfaces_companion_required() {
    use erly_inspect::cluster::tokio::{ClusterError, EtsTableId};
    let (live, sent) = build_live_recorded(vec![atom_term("non_existing")]);
    let err = live
        .ets_first_keys(EtsTableId::Name(Atom::known("my_table")), 5)
        .await
        .unwrap_err();
    let ClusterTokioClientError::Cluster { call, source } = err else {
        panic!("expected Cluster wrapper, got a different variant");
    };
    assert_eq!(call, "ets_first_keys");
    // The raw send count must be exactly the one probe request: a second
    // recorded send of any message shape means the companion call was not
    // suppressed.
    assert_eq!(
        sent.lock().expect("sent lock").len(),
        1,
        "only the companion probe may be sent"
    );
    // The diagnostic must name the absent companion module.
    let erly_inspect::cluster::SessionError::Cluster(ClusterError::CompanionRequired { module }) =
        source
    else {
        panic!("expected Cluster(CompanionRequired), got a different error");
    };
    assert_eq!(module.as_str(), "erly_companion");
    // Only the companion probe was sent; the companion call is suppressed.
    assert_eq!(
        sent_calls(&sent.lock().expect("sent lock")),
        vec![(
            "code".to_owned(),
            "which".to_owned(),
            vec![atom_term("erly_companion")]
        )],
        "a missing companion must stop the sequence after the probe"
    );
}
