//! Async mock-adapter lifecycle tests for `rizer-cluster-tokio`.
//!
//! Covers:
//! - `with_adapter` / `peer` / `close` lifecycle invariants.
//! - `probe` round-trip via `MockAsyncAdapter` (atom reply).
//! - Send-failure surfaces as `Adapter` (NodeDown in the async tier --
//!   MockAsyncAdapter::failing sends an adapter error; the drive loop
//!   maps `SessionError::Adapter` to `ClusterTokioClientError::Adapter`).
//! - Channel close after send surfaces as `NodeDown`.
//! - `set_timeout` is callable (compile-time check).

use rizer_etf::Term;
use rizer_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};

use rizer_cluster_tokio::{ClusterTokioClient, ClusterTokioClientError};

fn atom_term(s: &str) -> Term {
    Term::Atom(rizer_symbols::Atom::from_utf8(s.as_bytes()).expect("test atom"))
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
    use rizer_symbols::{Atom, Pid};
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
            Err(ClusterTokioClientError::NodeDown { call: "probe" })
        ),
        "expected NodeDown {{ call: \"probe\" }}, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Error-mapping invariants
// ---------------------------------------------------------------------------

/// `map_session_error` maps `Timeout` to `RpcTimeout { call }`.
#[test]
fn session_timeout_maps_to_rpc_timeout() {
    use rizer_cluster::SessionError;
    use rizer_cluster_tokio::error::map_session_error;
    use rizer_otp_harness::mock_async::MockAsyncError;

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
    use rizer_cluster::SessionError;
    use rizer_cluster_tokio::error::map_session_error;
    use rizer_otp_harness::mock_async::MockAsyncError;

    let err: SessionError<MockAsyncError> = SessionError::NodeDown { reason: None };
    let live_err = map_session_error(err, "probe");
    assert!(
        matches!(
            live_err,
            ClusterTokioClientError::NodeDown { call: "probe" }
        ),
        "expected NodeDown, got {live_err:?}"
    );
}

/// `map_session_error` maps `Cluster(_)` to `Cluster(Cluster(_))`.
#[test]
fn session_cluster_error_maps_to_cluster_cluster() {
    use rizer_cluster::{ClusterError, SessionError};
    use rizer_cluster_tokio::error::map_session_error;
    use rizer_otp_harness::mock_async::MockAsyncError;

    let inner: SessionError<MockAsyncError> =
        SessionError::Cluster(ClusterError::InvalidArgument { reason: "test" });
    let live_err = map_session_error(inner, "process_list");
    assert!(
        matches!(
            live_err,
            ClusterTokioClientError::Cluster(SessionError::Cluster(
                rizer_cluster_tokio::ClusterError::InvalidArgument { .. }
            ))
        ),
        "expected Cluster(Cluster(InvalidArgument)), got {live_err:?}"
    );
}

/// `map_session_error` maps `BadRpc(_)` to `Cluster(BadRpc(_))`.
#[test]
fn session_bad_rpc_maps_to_cluster_bad_rpc() {
    use rizer_cluster::SessionError;
    use rizer_cluster_tokio::error::map_session_error;
    use rizer_otp_harness::mock_async::MockAsyncError;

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
