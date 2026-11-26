use std::time::Duration;

use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_etf::Term;
use erly_inspect::fprof::tokio::_internals::FPROF_RPC_TIMEOUT;
use erly_inspect::fprof::tokio::{
    FprofProcs, FprofServerIdentity, FprofStartOutcome, FprofTokioClient, FprofTokioClientError,
};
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
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .await;
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[tokio::test]
async fn trace_start_non_ok_atom_is_unexpected() {
    let live = build_live(vec![atom_term("error")]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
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
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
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
        .trace_start("", &FprofProcs::CallerSpawned, false)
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
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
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

/// During `sample`, an `Ok({badrpc, nodedown})` reply to the
/// `timer:sleep/1` leg means the remote sleep never ran -- the
/// measurement window is invalid. It must surface as `BadRpc`,
/// not be treated as a successful window. trace_start succeeds,
/// the sleep reply is `{badrpc, nodedown}`.
#[tokio::test]
async fn sample_sleep_badrpc_surfaces_bad_rpc() {
    let replies = vec![
        atom_term("ok"),               // trace_start
        badrpc(atom_term("nodedown")), // timer:sleep -> badrpc
        atom_term("ok"),               // trace_stop (best-effort cleanup)
    ];
    let live = build_live(replies);
    let err = live
        .sample("myapp.trace", &FprofProcs::All, Duration::from_millis(10))
        .await
        .unwrap_err();
    match err {
        FprofTokioClientError::BadRpc { call, reason } => {
            assert_eq!(call, "timer:sleep/1");
            assert_eq!(*reason, atom_term("nodedown"));
        }
        other => panic!("expected BadRpc from sleep leg, got {other:?}"),
    }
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
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .await
        .unwrap_err();
    // Adapter send error: the driver resolves the connection as node-down
    // and drains the pending waker with CallOutcome::Closed (the default
    // connection-closed reason), so this surfaces as NodeDown rather than
    // Adapter.
    assert!(
        matches!(err, FprofTokioClientError::NodeDown { .. }),
        "expected NodeDown on adapter send failure, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// ServerDown -- EXIT tuple reply paths
// ---------------------------------------------------------------------------

/// `{'EXIT', Pid, Reason}` -- live pid in slot 1 (`fprof.erl`
/// lines 1572-1574, server died mid-call) -- surfaces as `ServerDown`
/// with [`FprofServerIdentity::Pid`].
#[tokio::test]
async fn trace_start_exit_pid_tuple_surfaces_as_server_down() {
    let pid = test_pid();
    let live = build_live(vec![exit_tuple(&pid, "killed")]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .await
        .unwrap_err();
    match err {
        FprofTokioClientError::ServerDown { server, reason } => {
            match server {
                FprofServerIdentity::Pid(boxed) => {
                    assert_eq!(*boxed, pid, "pid should match slot 1 of the tuple");
                }
                FprofServerIdentity::NotRegistered => {
                    panic!("expected Pid identity, got NotRegistered")
                }
            }
            assert!(
                matches!(*reason, Term::Atom(ref a) if a.as_str() == "killed"),
                "reason should be killed, got {reason:?}"
            );
        }
        other => panic!("expected ServerDown, got {other:?}"),
    }
}

/// `{'EXIT', fprof_server, noproc}` -- the atom literal `?FPROF_SERVER`
/// in slot 1 (`fprof.erl` lines 1547-1548, server never registered) --
/// must surface as `ServerDown` with [`FprofServerIdentity::NotRegistered`],
/// not `UnexpectedReply`. Pre-fix this reply fell through to
/// `UnexpectedReply`, losing the "not registered" semantics.
#[tokio::test]
async fn trace_start_exit_fprof_server_atom_surfaces_as_server_down_not_registered() {
    let exit_reply = Term::Tuple(vec![
        atom_term("EXIT"),
        atom_term("fprof_server"),
        atom_term("noproc"),
    ]);
    let live = build_live(vec![exit_reply]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .await
        .unwrap_err();
    match err {
        FprofTokioClientError::ServerDown { server, reason } => {
            assert!(
                matches!(server, FprofServerIdentity::NotRegistered),
                "expected NotRegistered, got {server:?}"
            );
            assert_eq!(*reason, atom_term("noproc"));
        }
        other => panic!("expected ServerDown for atom-arm EXIT, got {other:?}"),
    }
}

/// `{'EXIT', some_other_atom, _}` -- an unrecognised atom in slot 1
/// (not `fprof_server`) does NOT match the NotRegistered arm and
/// surfaces as `UnexpectedReply`. Guards against the atom arm
/// catching arbitrary `{'EXIT', atom, _}` tuples that did not come
/// from `fprof:just_call/2`.
#[tokio::test]
async fn trace_start_exit_unrelated_atom_surfaces_as_unexpected_reply() {
    let exit_reply = Term::Tuple(vec![
        atom_term("EXIT"),
        atom_term("some_other_server"),
        atom_term("noproc"),
    ]);
    let live = build_live(vec![exit_reply]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .await
        .unwrap_err();
    assert!(
        matches!(err, FprofTokioClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply for non-fprof_server atom, got {err:?}"
    );
}

/// `{'EXIT', Pid, killed}` -- server died during the call
/// (`fprof.erl` lines 1572-1574) -- surfaces as `ServerDown`.
/// Kept as a coarse-grained smoke test alongside the identity-asserting
/// variant above.
#[tokio::test]
async fn trace_start_exit_tuple_killed_surfaces_as_server_down() {
    let pid = test_pid();
    let live = build_live(vec![exit_tuple(&pid, "killed")]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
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
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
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

// ---------------------------------------------------------------------------
// start/0 and stop/0 lifecycle
// ---------------------------------------------------------------------------

/// `{ok, Pid}` from `fprof:start/0` surfaces as
/// [`FprofStartOutcome::Started`] carrying the server pid.
#[tokio::test]
async fn start_ok_pid_surfaces_as_started() {
    let pid = test_pid();
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
    let live = build_live(vec![reply]);
    let outcome = live.start().await.expect("start should succeed");
    assert!(outcome.is_started());
    assert_eq!(outcome.pid(), &pid);
    match outcome {
        FprofStartOutcome::Started(boxed) => assert_eq!(*boxed, pid),
        other => panic!("expected Started, got {other:?}"),
    }
}

/// `{error, {already_started, Pid}}` surfaces as
/// [`FprofStartOutcome::AlreadyStarted`] (a success, not an error).
#[tokio::test]
async fn start_already_started_surfaces_as_already_started() {
    let pid = test_pid();
    let inner = Term::Tuple(vec![atom_term("already_started"), Term::Pid(pid.clone())]);
    let reply = Term::Tuple(vec![atom_term("error"), inner]);
    let live = build_live(vec![reply]);
    let outcome = live
        .start()
        .await
        .expect("already_started is a success path");
    match outcome {
        FprofStartOutcome::AlreadyStarted(boxed) => assert_eq!(*boxed, pid),
        other => panic!("expected AlreadyStarted, got {other:?}"),
    }
}

/// `{badrpc, nodedown}` from `fprof:start/0` surfaces as `BadRpc`.
#[tokio::test]
async fn start_badrpc_surfaces_as_bad_rpc() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live.start().await.unwrap_err();
    match err {
        FprofTokioClientError::BadRpc { call, .. } => assert_eq!(call, "fprof:start/0"),
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

/// A malformed start reply surfaces as `UnexpectedReply`.
#[tokio::test]
async fn start_ok_without_pid_is_unexpected() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("not_a_pid")]);
    let live = build_live(vec![reply]);
    let err = live.start().await.unwrap_err();
    assert!(
        matches!(
            err,
            FprofTokioClientError::UnexpectedReply {
                call: "fprof:start/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

/// `fprof:stop/0` returns the atom `ok`; the client maps it to `Ok(())`.
#[tokio::test]
async fn stop_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    let result = live.stop().await;
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

/// `{badrpc, nodedown}` from `fprof:stop/0` surfaces as `BadRpc`.
#[tokio::test]
async fn stop_badrpc_surfaces_as_bad_rpc() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live.stop().await.unwrap_err();
    match err {
        FprofTokioClientError::BadRpc { call, .. } => assert_eq!(call, "fprof:stop/0"),
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// trace_start with cpu_time
// ---------------------------------------------------------------------------

/// `trace_start(_, _, true)` (CPU-time timestamps) with an `ok` reply
/// returns `Ok(())`. The on-wire `cpu_time` atom is asserted in the
/// blocking sibling's `wire_encoding.rs` (shared encoder).
#[tokio::test]
async fn trace_start_cpu_time_ok_reply_returns_unit() {
    let live = build_live(vec![atom_term("ok")]);
    let result = live.trace_start("test.trace", &FprofProcs::All, true).await;
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

// ---------------------------------------------------------------------------
// probe -- liveness sentinel
// ---------------------------------------------------------------------------

/// A happy-path atom reply to `probe` returns the node atom. Mirrors
/// `erly-fprof-blocking::tests::reply_unwrapping::probe_atom_reply_succeeds_with_badrpc_guard_in_place`.
#[tokio::test]
async fn probe_atom_reply_returns_node_atom() {
    let live = build_live(vec![atom_term("mynode@host")]);
    let result = live.probe().await;
    assert!(
        matches!(&result, Ok(a) if a == &Atom::known("mynode@host")),
        "expected Ok(mynode@host atom), got {result:?}"
    );
}

/// `{badrpc, nodedown}` from `erlang:node/0` surfaces as `BadRpc`, not
/// `UnexpectedReply`.
#[tokio::test]
async fn probe_badrpc_nodedown_surfaces_bad_rpc() {
    let live = build_live(vec![badrpc(atom_term("nodedown"))]);
    let err = live.probe().await.unwrap_err();
    match err {
        FprofTokioClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erlang:node/0");
            assert_eq!(*reason, atom_term("nodedown"));
        }
        other => panic!("expected BadRpc from probe, got {other:?}"),
    }
}

/// A non-atom reply to `probe` surfaces as `UnexpectedReply`.
#[tokio::test]
async fn probe_non_atom_reply_surfaces_unexpected_reply() {
    let live = build_live(vec![error_tuple("not_a_node")]);
    let err = live.probe().await.unwrap_err();
    match err {
        FprofTokioClientError::UnexpectedReply { call, term } => {
            assert_eq!(call, "erlang:node/0");
            assert_eq!(*term, error_tuple("not_a_node"));
        }
        other => panic!("expected UnexpectedReply from probe, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// with_adapter -- timeout alignment with the blocking sibling
// ---------------------------------------------------------------------------

/// `with_adapter` installs `FPROF_RPC_TIMEOUT` (30s) on the constructed
/// client, mirroring `erly-fprof-blocking::FprofClient::with_adapter`.
///
/// Without the override the inner `AsyncClient` keeps its 5s default; the
/// profile leg can run longer than 5s on a real trace and would trip
/// `RpcTimeout` silently. Production callers chaining `with_adapter` for
/// multi-family adapter sharing (ADR 0024) hit the same trap.
#[tokio::test]
async fn with_adapter_defaults_rpc_timeout_to_fprof_budget() {
    let live = build_live(vec![]);
    assert_eq!(
        live.rpc_timeout(),
        FPROF_RPC_TIMEOUT,
        "with_adapter should install FPROF_RPC_TIMEOUT for parity with connect()"
    );
}

// ---------------------------------------------------------------------------
// sample teardown custody
// ---------------------------------------------------------------------------

/// A typed `{error, already_tracing}` start refusal is a definite
/// no-start: the running trace is another caller's, and fprof's
/// `trace_stop` switches the running trace off unconditionally
/// (fprof.erl `handle_req(#trace_stop{})`). `sample` must therefore not
/// dispatch its defensive cleanup for a refused acquisition.
#[tokio::test]
async fn sample_refused_start_does_not_stop_a_foreign_trace() {
    let replies = vec![Term::Tuple(vec![
        atom_term("error"),
        atom_term("already_tracing"),
    ])];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let live = FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let err = live
        .sample(
            "other.trace",
            &FprofProcs::CallerSpawned,
            Duration::from_millis(1),
        )
        .await
        .expect_err("a refused trace start must fail the sample");
    assert!(
        matches!(err, FprofTokioClientError::OperationFailed { .. }),
        "expected OperationFailed, got {err:?}"
    );
    let msgs = sent.lock().unwrap();
    assert_eq!(
        msgs.len(),
        1,
        "only the trace_start may be dispatched on a refused acquisition; got {:?}",
        msgs
    );
}
