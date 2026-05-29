//! Async mock-adapter lifecycle tests for `erly-cluster-tokio`.
//!
//! Covers:
//! - `with_adapter` / `peer` / `close` lifecycle invariants.
//! - `probe` round-trip via `MockAsyncAdapter` (atom reply).
//! - Send-failure surfaces as `Adapter` (NodeDown in the async tier --
//!   MockAsyncAdapter::failing sends an adapter error; the drive loop
//!   maps `SessionError::Adapter` to `ClusterTokioClientError::Adapter`).
//! - Channel close after send surfaces as `NodeDown`.
//! - `set_timeout` is callable (compile-time check).

use erly_erldist::{DistEvent, DistMessage, MonitorTarget, NodeDownReason};
use erly_etf::Term;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::{Pid, Ref};

use erly_cluster_tokio::{ClusterTokioClient, ClusterTokioClientError};

fn atom_term(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("test atom"))
}

/// A valid probe reply: the node name atom.
fn probe_reply() -> Term {
    atom_term("peer@host")
}

fn build_live(replies: Vec<Term>) -> ClusterTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> ClusterTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    ClusterTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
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
        elements: vec![Term::Pid(pid)],
        tail: Box::new(Term::Nil),
    };
    let live = build_live(vec![reply]);
    let result = live.process_list().await.expect("process_list");
    assert_eq!(result.len(), 1);
}

// ---------------------------------------------------------------------------
// Outbound auto-reply drain (mirrors erly-cluster's drive loops)
// ---------------------------------------------------------------------------

/// A peer `MONITOR_P` against the synthesised `self_pid`, arriving in the
/// same poll batch as the in-flight call's reply, must have its queued
/// `MONITOR_P_EXIT` auto-reply drained from `take_outbound` and sent.
///
/// Without the drain, the peer that ran `erlang:monitor(process, GleaderPid)`
/// (the `io.erl:1667` path) never receives its `'DOWN'` and hangs. The
/// blocking sibling drains `take_outbound` after every `on_event` batch
/// (`erly-cluster/src/lib.rs`); this pins the async drive loop to the same
/// behaviour.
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

    // And the MONITOR_P_EXIT auto-reply must have been drained and sent.
    let sent = sent.lock().unwrap();
    let saw_monitor_exit = sent.iter().any(|m| {
        matches!(
            m,
            DistMessage::MonitorPExit { to, ref_, .. }
                if *to == monitorer && *ref_ == mref
        )
    });
    assert!(
        saw_monitor_exit,
        "drive loop must drain take_outbound and send the MONITOR_P_EXIT; sent={sent:?}"
    );
}

// ---------------------------------------------------------------------------
// Error paths
// ---------------------------------------------------------------------------

/// `MockAsyncAdapter::failing()` surfaces as `Adapter` variant.
#[tokio::test]
async fn send_failure_surfaces_as_adapter_variant() {
    let live = build_failing_live();
    let err = live.probe().await.unwrap_err();
    assert!(
        matches!(err, ClusterTokioClientError::Adapter(_)),
        "expected Adapter(_), got {err:?}"
    );
}

/// `process_list` send failure also surfaces as `Adapter(_)`.
#[tokio::test]
async fn process_list_send_failure_surfaces_as_adapter_variant() {
    let live = build_failing_live();
    let err = live.process_list().await.unwrap_err();
    assert!(
        matches!(err, ClusterTokioClientError::Adapter(_)),
        "expected Adapter(_), got {err:?}"
    );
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
}

/// A peer that closes with a known dist-layer reason surfaces that reason
/// in `NodeDown { reason }` rather than dropping it.
///
/// Mirrors the blocking sibling, which captures `observe_close_reason`
/// before the `on_event` loop and threads it into `NodeDown`
/// (`erly-cluster/src/lib.rs`).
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
}

// ---------------------------------------------------------------------------
// Error-mapping invariants
// ---------------------------------------------------------------------------

/// `map_session_error` maps `Timeout` to `RpcTimeout { call }`.
#[test]
fn session_timeout_maps_to_rpc_timeout() {
    use erly_cluster::SessionError;
    use erly_cluster_tokio::error::map_session_error;
    use erly_otp_harness::mock_async::MockAsyncError;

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
    use erly_cluster::SessionError;
    use erly_cluster_tokio::error::map_session_error;
    use erly_otp_harness::mock_async::MockAsyncError;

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

/// `map_session_error` maps `Cluster(_)` to `Cluster(Cluster(_))`.
#[test]
fn session_cluster_error_maps_to_cluster_cluster() {
    use erly_cluster::{ClusterError, SessionError};
    use erly_cluster_tokio::error::map_session_error;
    use erly_otp_harness::mock_async::MockAsyncError;

    let inner: SessionError<MockAsyncError> =
        SessionError::Cluster(ClusterError::InvalidArgument { reason: "test" });
    let live_err = map_session_error(inner, "process_list");
    assert!(
        matches!(
            live_err,
            ClusterTokioClientError::Cluster(SessionError::Cluster(
                erly_cluster_tokio::ClusterError::InvalidArgument { .. }
            ))
        ),
        "expected Cluster(Cluster(InvalidArgument)), got {live_err:?}"
    );
}

/// `map_session_error` maps `BadRpc(_)` to `Cluster(BadRpc(_))`.
#[test]
fn session_bad_rpc_maps_to_cluster_bad_rpc() {
    use erly_cluster::SessionError;
    use erly_cluster_tokio::error::map_session_error;
    use erly_otp_harness::mock_async::MockAsyncError;

    let inner: SessionError<MockAsyncError> = SessionError::BadRpc(atom_term("undef"));
    let live_err = map_session_error(inner, "process_list");
    assert!(
        matches!(
            live_err,
            ClusterTokioClientError::Cluster(SessionError::BadRpc(_))
        ),
        "expected Cluster(BadRpc), got {live_err:?}"
    );
}
