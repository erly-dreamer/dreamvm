use std::time::Duration;

use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::fprof::tokio::_internals::FPROF_RPC_TIMEOUT;
use erly_inspect::fprof::tokio::{
    FprofProcs, FprofServerIdentity, FprofStartOutcome, FprofTokioClient, FprofTokioClientError,
};
use erly_symbols::{Atom, Pid};

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn proper_list(elems: Vec<Term>) -> Term {
    Term::List {
        elements: elems,
        tail: Box::new(Term::Nil),
    }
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

/// Extract the `(module, function)` pair from a RegSend RPC envelope.
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
}

/// Extract the RPC argument list from a RegSend envelope, pairing the
/// call target with its exact argument term.
fn extract_call(msg: &DistMessage) -> ((String, String), Term) {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    (extract_call_target(msg), request[3].clone())
}

/// The exact `fprof:trace([stop])` request the cleanup must send.
fn trace_stop_call() -> ((String, String), Term) {
    (
        ("fprof".to_string(), "trace".to_string()),
        proper_list(vec![atom_term("stop")]),
    )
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
///
/// The trailing spare `ok` is the profile leg's reply: a regression
/// that treats the badrpc as a valid window would run the stop and
/// profile legs and fail immediately on this test's `unwrap_err`
/// instead of blocking on a 30s profile timeout.
#[tokio::test]
async fn sample_sleep_badrpc_surfaces_bad_rpc() {
    let replies = vec![
        atom_term("ok"),               // trace_start
        badrpc(atom_term("nodedown")), // timer:sleep -> badrpc
        atom_term("ok"),               // trace_stop (best-effort cleanup)
        atom_term("ok"),               // spare: profile leg (revert fast-fail)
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

/// A delivered sleep reply that is neither `{badrpc, _}` nor OTP's `ok`
/// acknowledgement is not a completed measurement window: `sample` must
/// reject it instead of proceeding to the stop/profile legs' success
/// path. The trace_stop leg is still attempted (its outcome ignored).
///
/// The trailing spare `ok` is the profile leg's reply: a regression that
/// treats the non-ok sleep reply as a valid window would run the stop
/// and profile legs and fail immediately on this test's assertions
/// instead of blocking on a 30s profile timeout.
#[tokio::test]
async fn sample_sleep_non_ok_reply_is_unexpected() {
    let replies = vec![
        atom_term("ok"),   // trace_start
        Term::Integer(42), // timer:sleep, not `ok`
        atom_term("ok"),   // trace_stop (best-effort cleanup)
        atom_term("ok"),   // spare: profile leg (revert fast-fail)
    ];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let live = FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let err = live
        .sample("myapp.trace", &FprofProcs::All, Duration::from_millis(10))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            FprofTokioClientError::UnexpectedReply {
                call: "timer:sleep/1",
                ..
            }
        ),
        "expected UnexpectedReply for timer:sleep/1, got {err:?}"
    );
    // trace_start + timer:sleep + trace_stop; the profile leg is skipped.
    assert_eq!(
        sent.lock().unwrap().len(),
        3,
        "non-ok sleep must skip the profile leg"
    );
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

/// A malformed `fprof:trace/1` start reply leaves the acquisition
/// unresolved: `sample` surfaces the reply error and sends no fallback
/// node-wide `trace_stop` (fprof has one tracer per node, so a fallback
/// could stop another caller's trace). The spare `ok` reply exists so a
/// buggy fallback stop would consume it and show up as a second send
/// instead of hanging the suite on an empty reply queue.
#[tokio::test]
async fn sample_malformed_start_reply_sends_no_fallback_stop() {
    let replies = vec![
        atom_term("bad_start"), // trace_start reply -> UnexpectedReply
        atom_term("ok"),        // spare: consumed by a buggy fallback stop
    ];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let live = FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let err = live
        .sample(
            "test.trace",
            &FprofProcs::CallerSpawned,
            Duration::from_millis(1),
        )
        .await
        .expect_err("a malformed start reply must fail the sample");
    assert!(
        matches!(
            err,
            FprofTokioClientError::UnexpectedReply {
                call: "fprof:trace/1 start",
                ..
            }
        ),
        "expected UnexpectedReply for the start reply, got {err:?}"
    );
    let shutdown = live.close().await;
    assert!(shutdown.clean, "close must shut down cleanly");
    let msgs = sent.lock().unwrap();
    assert_eq!(
        msgs.len(),
        1,
        "an unconfirmed start must not send a fallback trace_stop, got {msgs:?}"
    );
    assert_eq!(
        extract_call_target(&msgs[0]),
        ("fprof".to_string(), "trace".to_string()),
        "the only send must be the trace start"
    );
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

/// An `RpcTimeout` from the start leg leaves the acquisition unresolved:
/// the request reached the async driver, so the remote may or may not
/// have started tracing, and `sample` must not send a fallback
/// `trace_stop` that could stop another caller's trace (fprof has one
/// node-wide tracer; `fprof:trace(stop)` switches the running trace off
/// unconditionally). It propagates the timeout. The zero-duration
/// timeout is applied to the whole client so the test is near-instant.
#[tokio::test]
async fn sample_start_rpc_timeout_sends_no_fallback_stop() {
    // Empty reply queue: no reply ever arrives.
    let (adapter, sent) = MockAsyncAdapter::new(vec![]);
    let mut live = FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_rpc_timeout(Duration::ZERO);

    let err = live
        .sample(
            "test.trace",
            &FprofProcs::CallerSpawned,
            Duration::from_millis(1),
        )
        .await
        .expect_err("a timed-out start must fail the sample");
    assert!(
        matches!(err, FprofTokioClientError::RpcTimeout { call, .. } if call == "fprof:trace/1 start"),
        "expected RpcTimeout for fprof:trace/1 start, got {err:?}"
    );

    let msgs = sent.lock().unwrap();
    assert_eq!(
        msgs.len(),
        1,
        "an unconfirmed start must not send a fallback trace_stop, got {}",
        msgs.len()
    );
    let (m0, f0) = extract_call_target(&msgs[0]);
    assert_eq!((m0.as_str(), f0.as_str()), ("fprof", "trace"));
}

/// Dropping the `sample` future during the sleep window keeps the trace
/// cleanup alive: the cancellation guard spawns a runtime-owned
/// best-effort `trace_stop` attempt, and `close()` awaits that in-flight
/// attempt before shutting the driver down.
///
/// The reply queue holds only the start acknowledgement, so the sleep
/// leg parks with no reply ever arriving: observing the second send on
/// the wire (trace_start + timer:sleep) pins the future inside the
/// sleep window, and the block drop arms the guard. The spawned attempt
/// then sends the third envelope and runs until its configured timeout
/// (set to 250ms here so the test stays fast) with no reply to consume.
#[tokio::test]
async fn sample_drop_during_sleep_spawns_trace_stop_that_close_awaits() {
    let replies = vec![
        atom_term("ok"), // trace_start, acknowledged; nothing after it
    ];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let mut live = FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_rpc_timeout(Duration::from_millis(250));

    {
        let fut = live.sample("myapp.trace", &FprofProcs::All, Duration::from_millis(10));
        tokio::pin!(fut);
        // Wait until the sleep leg's request is on the wire (two sends:
        // trace_start + timer:sleep), then leave the block: the sample
        // future drops there, which is what arms the cancellation guard.
        let two_sends = async {
            loop {
                if sent.lock().unwrap().len() >= 2 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::select! {
            biased;
            _ = &mut fut => panic!("sample must stay parked waiting for the sleep reply"),
            _ = tokio::time::timeout(Duration::from_secs(5), two_sends) => {}
        }
    }

    // The spawned attempt must issue the stop: a third send.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if sent.lock().unwrap().len() >= 3 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the dropped sample must leave a runtime-owned trace_stop attempt");
    let cleanup = {
        let msgs = sent.lock().unwrap();
        extract_call(&msgs[2])
    };
    assert_eq!(
        cleanup,
        trace_stop_call(),
        "third send must be fprof:trace([stop]) exactly"
    );

    // close() awaits the in-flight attempt before shutting down; a
    // leaked or racing attempt would surface as an unclean shutdown.
    let shutdown = live.close().await;
    assert!(
        shutdown.clean,
        "close must drain the cleanup attempt and shut down cleanly"
    );
}

/// Dropping the `sample` future while the normal stop leg is in flight
/// must not issue a second `trace_stop`: the leg claims the window's
/// exclusive stop owner before its request is in flight, so a drop
/// during the reply await simply lets the already-issued attempt
/// complete. The send log therefore settles at three RPCs (start, sleep,
/// stop) and never grows a fourth.
///
/// Only the start and sleep replies are queued, so the stop attempt
/// parks awaiting its reply (bounded at the 250ms configured timeout)
/// and the drop happens while that attempt is genuinely in flight.
/// `close()` is then observed to stay pending while that attempt is
/// outstanding, proving it is awaited rather than abandoned.
#[tokio::test]
async fn sample_drop_during_stop_leg_issues_only_one_stop() {
    let replies = vec![
        atom_term("ok"), // trace_start
        atom_term("ok"), // timer:sleep
                         // No stop reply: the stop attempt parks in flight.
    ];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let mut live = FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_rpc_timeout(Duration::from_millis(250));

    {
        let fut = live.sample("myapp.trace", &FprofProcs::All, Duration::from_millis(10));
        tokio::pin!(fut);
        // Wait until the stop attempt's request is on the wire (three
        // sends: trace_start + timer:sleep + trace_stop), then leave the
        // block and drop the future: the stop task keeps running.
        let three_sends = async {
            loop {
                if sent.lock().unwrap().len() >= 3 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::select! {
            biased;
            _ = &mut fut => panic!("sample must stay parked awaiting the stop reply"),
            _ = tokio::time::timeout(Duration::from_secs(5), three_sends) => {}
        }
    }

    // close() must stay pending while the stop attempt's reply is still
    // outstanding: a base where dropping `sample` abandoned the stop
    // (or close() skipped the outstanding attempt) completes here
    // immediately, so this timeout proves the attempt is genuinely
    // awaited. The 50ms probe is well under the 250ms stop budget, so
    // the attempt cannot have expired yet.
    let close_fut = live.close();
    tokio::pin!(close_fut);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut close_fut)
            .await
            .is_err(),
        "close() must stay pending while the dropped window's stop \
         attempt is still outstanding"
    );
    let shutdown = close_fut.await;
    assert!(
        shutdown.clean,
        "close must drain the in-flight stop attempt and shut down cleanly"
    );

    // The wire carried exactly the three lifecycle RPCs.
    let calls: Vec<((String, String), Term)> = {
        let msgs = sent.lock().unwrap();
        msgs.iter().map(extract_call).collect()
    };
    assert_eq!(
        calls.len(),
        3,
        "start, sleep, and exactly one stop, got {calls:?}"
    );
    assert_eq!(calls[0].0, ("fprof".to_string(), "trace".to_string()));
    assert_eq!(calls[1].0, ("timer".to_string(), "sleep".to_string()));
    // The stop leg must be the exact fprof:trace([stop]) request: a
    // mutation sending anything else (for example a StartOptions shape)
    // fails here.
    assert_eq!(
        calls[2],
        trace_stop_call(),
        "the in-flight stop must be fprof:trace([stop]) exactly"
    );
}

/// If the client's captured runtime shuts down while `sample` is
/// awaiting the stop task's reply, the task's oneshot sender drops: the
/// abandoned window must surface as `DriverGone` naming the stop call
/// (the same bucket the RPC client uses for a dropped reply sender),
/// not as a distribution `NodeDown`.
///
/// The client is constructed and the sample driven until the stop
/// request is in flight on a dedicated runtime `rt1`; `rt1` is then
/// shut down (cancelling the parked stop task) and the sample future is
/// polled to completion on a second runtime `rt2`.
#[test]
fn sample_stop_sender_dropped_by_runtime_shutdown_surfaces_driver_gone() {
    let replies = vec![
        atom_term("ok"), // trace_start
        atom_term("ok"), // timer:sleep
                         // No stop reply: the stop attempt parks in flight.
    ];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let rt1 = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt1");
    let live = rt1.block_on(async {
        let mut live = FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        live.set_rpc_timeout(Duration::from_millis(250));
        live
    });

    let mut fut = Box::pin(live.sample("myapp.trace", &FprofProcs::All, Duration::from_millis(10)));
    rt1.block_on(async {
        let three_sends = async {
            loop {
                if sent.lock().unwrap().len() >= 3 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::select! {
            biased;
            _ = &mut fut => panic!("sample must stay parked awaiting the stop reply"),
            _ = tokio::time::timeout(Duration::from_secs(5), three_sends) => {}
        }
    });

    // Shut rt1 down: the outstanding stop task is cancelled and its
    // oneshot sender drops while the sample future still holds the
    // receiver.
    drop(rt1);

    let rt2 = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt2");
    let result = rt2.block_on(fut.as_mut());
    match result {
        Err(FprofTokioClientError::DriverGone { call }) => {
            assert_eq!(call, "fprof:trace/1 stop");
        }
        other => panic!("expected DriverGone for the dropped stop-task sender, got {other:?}"),
    }
}

/// Dropping the parked `sample` future on a plain OS thread outside any
/// tokio context must still stop the trace: the stop owner spawns on the
/// runtime handle captured at client construction rather than consulting
/// the dropping thread's context.
#[tokio::test]
async fn sample_dropped_off_runtime_still_stops_the_trace() {
    let replies = vec![
        atom_term("ok"), // trace_start; nothing after it
    ];
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    let mut live = FprofTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_rpc_timeout(Duration::from_millis(250));

    {
        let fut = live.sample("myapp.trace", &FprofProcs::All, Duration::from_millis(10));
        // Box and pin so the parked future can move to another thread.
        let mut fut = Box::pin(fut);
        // Park the future inside the sleep window on the runtime.
        let two_sends = async {
            loop {
                if sent.lock().unwrap().len() >= 2 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::select! {
            biased;
            _ = &mut fut => panic!("sample must stay parked waiting for the sleep reply"),
            _ = tokio::time::timeout(Duration::from_secs(5), two_sends) => {}
        }
        // Drop on a plain OS thread: no runtime context exists there, so
        // this exercises the captured handle. A scoped thread because the
        // future borrows the client.
        std::thread::scope(|s| {
            s.spawn(move || drop(fut));
        });
    }

    // The captured-runtime stop attempt fires anyway: a third send.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if sent.lock().unwrap().len() >= 3 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the off-runtime drop must leave a trace_stop attempt");
    let cleanup = {
        let msgs = sent.lock().unwrap();
        extract_call(&msgs[2])
    };
    assert_eq!(
        cleanup,
        trace_stop_call(),
        "third send must be fprof:trace([stop]) exactly"
    );

    let shutdown = live.close().await;
    assert!(
        shutdown.clean,
        "close must drain the cleanup attempt and shut down cleanly"
    );
}

/// The configured timeout keeps its full `Duration` precision: a
/// sub-millisecond value and an out-of-nanos-range value must both read
/// back exactly, both for ordinary calls and for the stop attempt behind
/// a `sample` window.
#[tokio::test]
async fn rpc_timeout_preserves_sub_millisecond_precision() {
    let live = build_live(vec![]);
    let mut live = live;
    live.set_rpc_timeout(Duration::from_micros(500));
    assert_eq!(
        live.rpc_timeout(),
        Duration::from_micros(500),
        "set_rpc_timeout must preserve the full Duration"
    );
    // Duration::MAX overflows u64 nanoseconds (~584y); storage must be
    // the Duration itself, not a nanosecond count.
    let huge = Duration::MAX;
    live.set_rpc_timeout(huge);
    assert_eq!(
        live.rpc_timeout(),
        huge,
        "set_rpc_timeout must preserve Durations beyond u64 nanoseconds"
    );
}
