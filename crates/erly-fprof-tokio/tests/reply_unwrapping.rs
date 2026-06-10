//! Reply-shape unwrapping tests for the async fprof client.
//!
//! Mirrors `erly-fprof-blocking/tests/reply_unwrapping.rs` with async
//! shapes. Uses `MockAsyncAdapter` to exercise the encode -> AsyncClient ->
//! decode path end-to-end.
//!
//! What stays here:
//! - `trace_start` `ok` reply -> `Ok(())`.
//! - `trace_start` non-ok reply -> `UnexpectedReply`.
//! - `trace_start` empty filename -> `InvalidFilename` (no RPC sent).
//! - `trace_start` `{badrpc, _}` -> `BadRpc`.
//! - `trace_stop` `ok` reply -> `Ok(())`.
//! - `trace_stop` non-ok reply -> `UnexpectedReply`.
//! - `profile` `ok` reply -> `Ok(())`.
//! - `profile_file` `ok` reply -> `Ok(())`.
//! - `profile_file` empty filename -> `InvalidFilename` (no RPC sent).
//! - `sample` happy flow.
//! - `sample` zero duration -> `InvalidWindow` (no RPC sent).
//! - `sample` empty filename -> `InvalidFilename` (no RPC sent).
//! - `NodeDown` (adapter send error in async tier drains wakers).

use std::time::Duration;

use erly_etf::Term;
use erly_fprof_tokio::{FprofProcs, FprofTokioClient, FprofTokioClientError};
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_symbols::{Atom, Pid};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn error_tuple(reason: &str) -> Term {
    Term::Tuple(vec![atom_term("error"), atom_term(reason)])
}

fn test_pid() -> Pid {
    Pid::new(Atom::known("testnode@localhost"), 42, 0, 1)
}

fn exit_tuple(pid: &Pid, reason: &str) -> Term {
    Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Pid(pid.clone()),
        atom_term(reason),
    ])
}

fn build_live(replies: Vec<Term>) -> FprofTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn build_failing_live() -> FprofTokioClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::failing();
    FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

// ---------------------------------------------------------------------------
// trace_start reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn trace_start_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    let result = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned)
        .await;
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[tokio::test]
async fn trace_start_non_ok_atom_is_unexpected() {
    let live = build_live(vec![atom_term("error")]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            FprofTokioClientError::UnexpectedReply {
                call: "fprof:trace/1 start",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[tokio::test]
async fn trace_start_error_tuple_is_operation_failed() {
    // fprof's documented `{error, already_tracing}` contract value must
    // surface as OperationFailed carrying the reason -- not collapse into
    // UnexpectedReply, which discards that the call hit a known failure.
    let live = build_live(vec![error_tuple("already_tracing")]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned)
        .await
        .unwrap_err();
    match err {
        FprofTokioClientError::OperationFailed { call, reason } => {
            assert_eq!(call, "fprof:trace/1 start");
            assert_eq!(*reason, atom_term("already_tracing"));
        }
        other => panic!("expected OperationFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn trace_start_empty_filename_is_invalid() {
    let live = build_live(vec![]);
    let err = live
        .trace_start("", &FprofProcs::CallerSpawned)
        .await
        .unwrap_err();
    assert!(
        matches!(err, FprofTokioClientError::InvalidFilename(_)),
        "expected InvalidFilename, got {err:?}"
    );
}

#[tokio::test]
async fn trace_start_badrpc_surfaces_badrpc() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            FprofTokioClientError::BadRpc {
                call: "fprof:trace/1 start",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// trace_stop reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn trace_stop_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    let result = live.trace_stop().await;
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[tokio::test]
async fn trace_stop_non_ok_is_unexpected() {
    let live = build_live(vec![atom_term("nope")]);
    let err = live.trace_stop().await.unwrap_err();
    assert!(
        matches!(
            err,
            FprofTokioClientError::UnexpectedReply {
                call: "fprof:trace/1 stop",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// profile / profile_file reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn profile_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    let result = live.profile().await;
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[tokio::test]
async fn profile_file_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    let result = live.profile_file("myapp.trace").await;
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[tokio::test]
async fn profile_file_empty_filename_is_invalid() {
    let live = build_live(vec![]);
    let err = live.profile_file("").await.unwrap_err();
    assert!(
        matches!(err, FprofTokioClientError::InvalidFilename(_)),
        "expected InvalidFilename, got {err:?}"
    );
}

#[tokio::test]
async fn profile_non_ok_is_unexpected() {
    let live = build_live(vec![atom_term("error")]);
    let err = live.profile().await.unwrap_err();
    assert!(
        matches!(
            err,
            FprofTokioClientError::UnexpectedReply {
                call: "fprof:profile/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample reply paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sample_happy_flow() {
    // sample sends: trace_start, timer:sleep, trace_stop, profile/1
    let replies = vec![
        atom_term("ok"), // trace_start
        atom_term("ok"), // sleep
        atom_term("ok"), // trace_stop
        atom_term("ok"), // profile/1
    ];
    let live = build_live(replies);
    let result = live
        .sample("myapp.trace", &FprofProcs::All, Duration::from_millis(10))
        .await;
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

#[tokio::test]
async fn sample_zero_duration_is_invalid_window() {
    let live = build_live(vec![]);
    let err = live
        .sample("myapp.trace", &FprofProcs::All, Duration::ZERO)
        .await
        .unwrap_err();
    assert!(
        matches!(err, FprofTokioClientError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
}

#[tokio::test]
async fn sample_empty_filename_is_invalid() {
    let live = build_live(vec![]);
    let err = live
        .sample("", &FprofProcs::All, Duration::from_millis(10))
        .await
        .unwrap_err();
    assert!(
        matches!(err, FprofTokioClientError::InvalidFilename(_)),
        "expected InvalidFilename, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// NodeDown -- adapter send error drains wakers
// ---------------------------------------------------------------------------

#[tokio::test]
async fn node_down_surfaces_node_down() {
    let live = build_failing_live();
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned)
        .await
        .unwrap_err();
    // Adapter send error: the driver drains wakers with Status::Unknown
    // before exiting, so this surfaces as NodeDown rather than Adapter.
    assert!(
        matches!(err, FprofTokioClientError::NodeDown { .. }),
        "expected NodeDown on adapter send failure, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// ServerDown -- EXIT tuple reply paths
// ---------------------------------------------------------------------------

/// `{'EXIT', Pid, noproc}` -- the plain return from `fprof:just_call/2` when
/// the server is not registered (`fprof.erl` line 1547-1548) -- must surface
/// as `ServerDown`, not `UnexpectedReply`.
#[tokio::test]
async fn trace_start_exit_tuple_surfaces_as_server_down() {
    let pid = test_pid();
    let live = build_live(vec![exit_tuple(&pid, "noproc")]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned)
        .await
        .unwrap_err();
    match err {
        FprofTokioClientError::ServerDown { server_pid, reason } => {
            assert_eq!(
                *server_pid, pid,
                "server_pid should match the pid in the tuple"
            );
            assert!(
                matches!(*reason, Term::Atom(ref a) if a.as_str() == "noproc"),
                "reason should be noproc, got {reason:?}"
            );
        }
        other => panic!("expected ServerDown, got {other:?}"),
    }
}

/// `{'EXIT', Pid, killed}` -- server died during the call
/// (`fprof.erl` lines 1572-1574) -- surfaces as `ServerDown`.
#[tokio::test]
async fn trace_start_exit_tuple_killed_surfaces_as_server_down() {
    let pid = test_pid();
    let live = build_live(vec![exit_tuple(&pid, "killed")]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned)
        .await
        .unwrap_err();
    assert!(
        matches!(err, FprofTokioClientError::ServerDown { .. }),
        "expected ServerDown, got {err:?}"
    );
}

/// `{error, already_tracing}` -- documented contract value -- surfaces as
/// `OperationFailed`. Verifies the `error` arm still fires after the
/// `EXIT` arm was inserted before the catch-all.
#[tokio::test]
async fn trace_start_error_tuple_surfaces_as_operation_failed_after_exit_arm() {
    let live = build_live(vec![error_tuple("already_tracing")]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned)
        .await
        .unwrap_err();
    match err {
        FprofTokioClientError::OperationFailed { call, reason } => {
            assert_eq!(call, "fprof:trace/1 start");
            assert_eq!(*reason, atom_term("already_tracing"));
        }
        other => panic!("expected OperationFailed, got {other:?}"),
    }
}
