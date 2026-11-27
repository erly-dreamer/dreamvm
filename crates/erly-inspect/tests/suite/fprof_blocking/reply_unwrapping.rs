use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_dist::blocking::rpc::BlockingClient;
use erly_etf::Term;
use erly_inspect::fprof::blocking::_internals::bootstrap_default_gleader;
use erly_inspect::fprof::blocking::{
    FprofClient, FprofClientError, FprofProcs, FprofServerIdentity, FprofStartOutcome,
};
use erly_symbols::{Atom, Pid};

fn build_live(replies: Vec<Term>) -> (FprofClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = FprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

// ---------------------------------------------------------------------------
// trace_start reply paths
// ---------------------------------------------------------------------------

#[test]
fn trace_start_ok_reply_returns_unit() {
    let (mut live, _sent) = build_live(vec![atom_term("ok")]);
    let result = live.trace_start("test.trace", &FprofProcs::CallerSpawned, false);
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[test]
fn trace_start_error_tuple_is_operation_failed() {
    // fprof's documented `{error, already_tracing}` contract value must
    // surface as OperationFailed carrying the reason -- not collapse into
    // UnexpectedReply, which would discard that the call hit a known,
    // documented failure mode (`fprof.erl` spec: ok | {error, Reason}).
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("already_tracing")]);
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .unwrap_err();
    match err {
        FprofClientError::OperationFailed { call, reason } => {
            assert_eq!(call, "fprof:trace/1 start");
            assert_eq!(*reason, atom_term("already_tracing"));
        }
        other => panic!("expected OperationFailed, got {other:?}"),
    }
}

#[test]
fn trace_start_atom_non_ok_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .unwrap_err();
    assert!(
        matches!(err, FprofClientError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn trace_start_empty_filename_is_invalid() {
    let (mut live, _sent) = build_live(vec![]);
    let err = live
        .trace_start("", &FprofProcs::CallerSpawned, false)
        .unwrap_err();
    assert!(
        matches!(err, FprofClientError::InvalidFilename(_)),
        "expected InvalidFilename, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// trace_stop reply paths
// ---------------------------------------------------------------------------

#[test]
fn trace_stop_ok_reply_returns_unit() {
    let (mut live, _sent) = build_live(vec![atom_term("ok")]);
    let result = live.trace_stop();
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[test]
fn trace_stop_non_ok_atom_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live.trace_stop().unwrap_err();
    assert!(
        matches!(
            err,
            FprofClientError::UnexpectedReply {
                call: "fprof:trace/1 stop",
                ..
            }
        ),
        "expected UnexpectedReply for stop, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// profile/0 reply paths
// ---------------------------------------------------------------------------

#[test]
fn profile_ok_reply_returns_unit() {
    let (mut live, _sent) = build_live(vec![atom_term("ok")]);
    let result = live.profile();
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[test]
fn profile_error_tuple_is_operation_failed() {
    // `{error, Reason}` from profile/0 is the documented contract leg, not
    // an unexpected shape -- it surfaces as OperationFailed.
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("not_supported")]);
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.profile().unwrap_err();
    match err {
        FprofClientError::OperationFailed { call, reason } => {
            assert_eq!(call, "fprof:profile/0");
            assert_eq!(*reason, atom_term("not_supported"));
        }
        other => panic!("expected OperationFailed for profile/0, got {other:?}"),
    }
}

#[test]
fn profile_non_tuple_non_ok_is_unexpected() {
    // A genuinely unexpected shape (neither `ok` nor a 2-tuple tagged
    // `error`) still surfaces as UnexpectedReply.
    let (mut live, _sent) = build_live(vec![atom_term("surprise")]);
    let err = live.profile().unwrap_err();
    assert!(
        matches!(
            err,
            FprofClientError::UnexpectedReply {
                call: "fprof:profile/0",
                ..
            }
        ),
        "expected UnexpectedReply for profile/0, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// profile_file reply paths
// ---------------------------------------------------------------------------

#[test]
fn profile_file_ok_reply_returns_unit() {
    let (mut live, _sent) = build_live(vec![atom_term("ok")]);
    let result = live.profile_file("test.trace");
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[test]
fn profile_file_non_ok_is_unexpected() {
    let (mut live, _sent) = build_live(vec![atom_term("error")]);
    let err = live.profile_file("test.trace").unwrap_err();
    assert!(
        matches!(
            err,
            FprofClientError::UnexpectedReply {
                call: "fprof:profile/1",
                ..
            }
        ),
        "expected UnexpectedReply for profile_file, got {err:?}"
    );
}

#[test]
fn profile_file_empty_filename_is_invalid() {
    let (mut live, _sent) = build_live(vec![]);
    let err = live.profile_file("").unwrap_err();
    assert!(
        matches!(err, FprofClientError::InvalidFilename(_)),
        "expected InvalidFilename, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// sample happy path
// ---------------------------------------------------------------------------

#[test]
fn sample_valid_flow_returns_unit() {
    let replies = vec![
        atom_term("ok"), // trace_start
        atom_term("ok"), // timer:sleep
        atom_term("ok"), // trace_stop
        atom_term("ok"), // profile
    ];
    let (mut live, _sent) = build_live(replies);
    let result = live.sample(
        "test.trace",
        &FprofProcs::CallerSpawned,
        Duration::from_millis(1),
    );
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

#[test]
fn sample_zero_duration_is_invalid_window() {
    let (mut live, sent) = build_live(vec![]);
    let err = live
        .sample("test.trace", &FprofProcs::CallerSpawned, Duration::ZERO)
        .unwrap_err();
    assert!(
        matches!(err, FprofClientError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "no RPC must be sent for zero-duration sample"
    );
}

#[test]
fn sample_empty_filename_is_invalid() {
    let (mut live, sent) = build_live(vec![]);
    let err = live
        .sample("", &FprofProcs::CallerSpawned, Duration::from_millis(1))
        .unwrap_err();
    assert!(
        matches!(err, FprofClientError::InvalidFilename(_)),
        "expected InvalidFilename, got {err:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "no RPC must be sent for empty filename"
    );
}

// ---------------------------------------------------------------------------
// BadRpc detection -- expect_ok path (trace_start / trace_stop / profile)
// ---------------------------------------------------------------------------

/// `{badrpc, nodedown}` fed to `trace_start` surfaces as `BadRpc`, not
/// `UnexpectedReply`. The call label in the error must match the helper.
#[test]
fn expect_ok_badrpc_nodedown_surfaces_bad_rpc() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let (mut live, _sent) = build_live(vec![badrpc]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .unwrap_err();
    match err {
        FprofClientError::BadRpc { call, reason } => {
            assert_eq!(call, "fprof:trace/1 start");
            assert_eq!(*reason, atom_term("nodedown"));
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

/// `{badrpc, {'EXIT', system_limit}}` fed to `trace_stop` surfaces as `BadRpc`
/// with the EXIT tuple preserved in the reason field.
#[test]
fn expect_ok_badrpc_exit_system_limit_surfaces_bad_rpc() {
    let exit_tuple = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), exit_tuple.clone()]);
    let (mut live, _sent) = build_live(vec![badrpc]);
    let err = live.trace_stop().unwrap_err();
    match err {
        FprofClientError::BadRpc { call, reason } => {
            assert_eq!(call, "fprof:trace/1 stop");
            assert_eq!(*reason, exit_tuple);
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

/// A happy-path `ok` reply to `profile` continues to work correctly --
/// the is_badrpc guard does not interfere with legitimate `ok` replies.
#[test]
fn expect_ok_ok_reply_still_succeeds_after_badrpc_guard() {
    let (mut live, _sent) = build_live(vec![atom_term("ok")]);
    let result = live.profile();
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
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
#[test]
fn sample_sleep_badrpc_surfaces_bad_rpc() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let replies = vec![
        atom_term("ok"), // trace_start
        badrpc,          // timer:sleep -> badrpc
        atom_term("ok"), // trace_stop (best-effort cleanup)
        atom_term("ok"), // spare: profile leg (revert fast-fail)
    ];
    let (mut live, _sent) = build_live(replies);
    let err = live
        .sample(
            "test.trace",
            &FprofProcs::CallerSpawned,
            Duration::from_millis(1),
        )
        .unwrap_err();
    match err {
        FprofClientError::BadRpc { call, reason } => {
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
#[test]
fn sample_sleep_non_ok_reply_is_unexpected() {
    let replies = vec![
        atom_term("ok"),   // trace_start
        Term::Integer(42), // timer:sleep, not `ok`
        atom_term("ok"),   // trace_stop (best-effort cleanup)
        atom_term("ok"),   // spare: profile leg (revert fast-fail)
    ];
    let (mut live, sent) = build_live(replies);
    let err = live
        .sample(
            "test.trace",
            &FprofProcs::CallerSpawned,
            Duration::from_millis(1),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            FprofClientError::UnexpectedReply {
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

// ---------------------------------------------------------------------------
// BadRpc detection -- probe path
// ---------------------------------------------------------------------------

/// `{badrpc, nodedown}` from `erlang:node/0` surfaces as `BadRpc`, not
/// `UnexpectedReply`.
#[test]
fn probe_badrpc_nodedown_surfaces_bad_rpc() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let (mut live, _sent) = build_live(vec![badrpc]);
    let err = live.probe().unwrap_err();
    match err {
        FprofClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erlang:node/0");
            assert_eq!(*reason, atom_term("nodedown"));
        }
        other => panic!("expected BadRpc from probe, got {other:?}"),
    }
}

/// `{badrpc, {'EXIT', system_limit}}` from `erlang:node/0` surfaces as
/// `BadRpc` with the EXIT tuple in the reason field.
#[test]
fn probe_badrpc_exit_system_limit_surfaces_bad_rpc() {
    let exit_tuple = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), exit_tuple.clone()]);
    let (mut live, _sent) = build_live(vec![badrpc]);
    let err = live.probe().unwrap_err();
    match err {
        FprofClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erlang:node/0");
            assert_eq!(*reason, exit_tuple);
        }
        other => panic!("expected BadRpc from probe, got {other:?}"),
    }
}

/// A happy-path atom reply to `probe` continues to work correctly.
#[test]
fn probe_atom_reply_succeeds_with_badrpc_guard_in_place() {
    let (mut live, _sent) = build_live(vec![atom_term("mynode@host")]);
    let result = live.probe();
    assert!(result.is_ok(), "expected Ok(atom), got {result:?}");
}

// ---------------------------------------------------------------------------
// BadRpc detection -- bootstrap_default_gleader path
// ---------------------------------------------------------------------------

fn build_blocking_client(replies: Vec<Term>) -> BlockingClient<MockAdapter, FprofClientError> {
    let (adapter, _sent) = MockAdapter::new(replies);
    BlockingClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

/// `{badrpc, nodedown}` from `erlang:whereis(user)` surfaces as `BadRpc`.
#[test]
fn bootstrap_gleader_badrpc_nodedown_surfaces_bad_rpc() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let mut client = build_blocking_client(vec![badrpc]);
    let err = bootstrap_default_gleader(&mut client).unwrap_err();
    match err {
        FprofClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erlang:whereis(user)");
            assert_eq!(*reason, atom_term("nodedown"));
        }
        other => panic!("expected BadRpc from bootstrap_gleader, got {other:?}"),
    }
}

/// `{badrpc, {'EXIT', system_limit}}` from `erlang:whereis(user)` surfaces as
/// `BadRpc` with the EXIT tuple in the reason field.
#[test]
fn bootstrap_gleader_badrpc_exit_system_limit_surfaces_bad_rpc() {
    let exit_tuple = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), exit_tuple.clone()]);
    let mut client = build_blocking_client(vec![badrpc]);
    let err = bootstrap_default_gleader(&mut client).unwrap_err();
    match err {
        FprofClientError::BadRpc { call, reason } => {
            assert_eq!(call, "erlang:whereis(user)");
            assert_eq!(*reason, exit_tuple);
        }
        other => panic!("expected BadRpc from bootstrap_gleader, got {other:?}"),
    }
}

/// A happy-path `undefined` atom from `erlang:whereis(user)` continues to
/// work (no group leader set; is_badrpc guard does not fire).
#[test]
fn bootstrap_gleader_undefined_succeeds_with_badrpc_guard_in_place() {
    let mut client = build_blocking_client(vec![atom_term("undefined")]);
    let result = bootstrap_default_gleader(&mut client);
    assert!(result.is_ok(), "expected Ok(()), got {result:?}");
}

// ---------------------------------------------------------------------------
// UnexpectedReply does not invalidate the connection
// ---------------------------------------------------------------------------

#[test]
fn unexpected_reply_does_not_prevent_subsequent_call() {
    // First trace_start: non-ok reply -> UnexpectedReply.
    // Second trace_start: ok -> succeeds.
    let replies = vec![atom_term("error"), atom_term("ok")];
    let (mut live, _sent) = build_live(replies);

    let first = live.trace_start("test.trace", &FprofProcs::CallerSpawned, false);
    assert!(
        matches!(first, Err(FprofClientError::UnexpectedReply { .. })),
        "first call should fail with UnexpectedReply, got {first:?}"
    );

    let second = live.trace_start("test.trace", &FprofProcs::CallerSpawned, false);
    assert!(
        second.is_ok(),
        "second call on same FprofClient should succeed; got {second:?}"
    );
}

// ---------------------------------------------------------------------------
// ServerDown -- EXIT tuple reply paths through the public API
// ---------------------------------------------------------------------------
//
// Distinct from the unit tests on `expect_ok` in `client.rs`: these
// drive the EXIT-tuple reply through the full `FprofClient::trace_start`
// path so the routing from `run_rpc` -> `expect_ok` -> typed error
// is exercised end-to-end via the mock adapter.

fn server_pid() -> Pid {
    Pid::new(Atom::known("target@127.0.0.1"), 7, 0, 1)
}

/// `{'EXIT', Pid, Reason}` fed through `trace_start` surfaces as
/// `ServerDown` with [`FprofServerIdentity::Pid`] carrying the pid
/// from slot 1 of the tuple. Matches the `fprof.erl` lines 1572-1574
/// path where the server died mid-call.
#[test]
fn trace_start_exit_pid_tuple_surfaces_as_server_down() {
    let pid = server_pid();
    let exit_reply = Term::Tuple(vec![
        atom_term("EXIT"),
        Term::Pid(pid.clone()),
        atom_term("killed"),
    ]);
    let (mut live, _sent) = build_live(vec![exit_reply]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .unwrap_err();
    match err {
        FprofClientError::ServerDown { server, reason } => {
            match server {
                FprofServerIdentity::Pid(boxed) => {
                    assert_eq!(*boxed, pid, "pid should match the tuple's slot 1");
                }
                FprofServerIdentity::NotRegistered => {
                    panic!("expected Pid identity, got NotRegistered")
                }
            }
            assert_eq!(*reason, atom_term("killed"));
        }
        other => panic!("expected ServerDown, got {other:?}"),
    }
}

/// `{'EXIT', fprof_server, noproc}` fed through `trace_start` surfaces
/// as `ServerDown` with [`FprofServerIdentity::NotRegistered`]. Matches
/// the `fprof.erl` lines 1547-1548 path where `whereis(?FPROF_SERVER)`
/// returned `undefined`, so OTP synthesises an EXIT tuple with the
/// atom literal `fprof_server` in slot 1 instead of a pid.
///
/// Pre-fix this reply fell through to `UnexpectedReply`, losing the
/// "not registered" semantics. The integration test guards the public
/// API against regressing back to that shape.
#[test]
fn trace_start_exit_fprof_server_atom_surfaces_as_server_down_not_registered() {
    let exit_reply = Term::Tuple(vec![
        atom_term("EXIT"),
        atom_term("fprof_server"),
        atom_term("noproc"),
    ]);
    let (mut live, _sent) = build_live(vec![exit_reply]);
    let err = live
        .trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .unwrap_err();
    match err {
        FprofClientError::ServerDown { server, reason } => {
            assert!(
                matches!(server, FprofServerIdentity::NotRegistered),
                "expected NotRegistered, got {server:?}"
            );
            assert_eq!(*reason, atom_term("noproc"));
        }
        other => panic!("expected ServerDown for atom-arm EXIT, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// start/0 reply paths
// ---------------------------------------------------------------------------

/// `{ok, Pid}` from `fprof:start/0` surfaces as
/// [`FprofStartOutcome::Started`] carrying the server pid.
#[test]
fn start_ok_pid_surfaces_as_started() {
    let pid = server_pid();
    let reply = Term::Tuple(vec![atom_term("ok"), Term::Pid(pid.clone())]);
    let (mut live, _sent) = build_live(vec![reply]);
    let outcome = live.start().expect("start should succeed");
    assert!(outcome.is_started(), "fresh start is is_started");
    assert_eq!(outcome.pid(), &pid, "pid() returns the server pid");
    match outcome {
        FprofStartOutcome::Started(boxed) => assert_eq!(*boxed, pid),
        other => panic!("expected Started, got {other:?}"),
    }
}

/// `{error, {already_started, Pid}}` surfaces as
/// [`FprofStartOutcome::AlreadyStarted`] (a success, not an error).
#[test]
fn start_already_started_surfaces_as_already_started() {
    let pid = server_pid();
    let inner = Term::Tuple(vec![atom_term("already_started"), Term::Pid(pid.clone())]);
    let reply = Term::Tuple(vec![atom_term("error"), inner]);
    let (mut live, _sent) = build_live(vec![reply]);
    let outcome = live.start().expect("already_started is a success path");
    assert_eq!(outcome.pid(), &pid, "pid() returns the server pid");
    assert!(!outcome.is_started(), "already_started is not is_started");
    match outcome {
        FprofStartOutcome::AlreadyStarted(boxed) => assert_eq!(*boxed, pid),
        other => panic!("expected AlreadyStarted, got {other:?}"),
    }
}

/// `{badrpc, nodedown}` from `fprof:start/0` surfaces as `BadRpc`.
#[test]
fn start_badrpc_surfaces_as_bad_rpc() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let (mut live, _sent) = build_live(vec![badrpc]);
    let err = live.start().unwrap_err();
    match err {
        FprofClientError::BadRpc { call, reason } => {
            assert_eq!(call, "fprof:start/0");
            assert_eq!(*reason, atom_term("nodedown"));
        }
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

/// A malformed start reply (`{ok, not_a_pid}`) surfaces as `UnexpectedReply`.
#[test]
fn start_ok_without_pid_is_unexpected() {
    let reply = Term::Tuple(vec![atom_term("ok"), atom_term("not_a_pid")]);
    let (mut live, _sent) = build_live(vec![reply]);
    let err = live.start().unwrap_err();
    assert!(
        matches!(
            err,
            FprofClientError::UnexpectedReply {
                call: "fprof:start/0",
                ..
            }
        ),
        "expected UnexpectedReply, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// stop/0 reply path
// ---------------------------------------------------------------------------

/// `fprof:stop/0` returns the atom `ok`; the client maps it to `Ok(())`.
#[test]
fn stop_ok_reply_returns_unit() {
    let (mut live, _sent) = build_live(vec![atom_term("ok")]);
    let result = live.stop();
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

/// `{badrpc, nodedown}` from `fprof:stop/0` surfaces as `BadRpc` with the
/// stop call label.
#[test]
fn stop_badrpc_surfaces_as_bad_rpc() {
    let badrpc = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    let (mut live, _sent) = build_live(vec![badrpc]);
    let err = live.stop().unwrap_err();
    match err {
        FprofClientError::BadRpc { call, .. } => assert_eq!(call, "fprof:stop/0"),
        other => panic!("expected BadRpc, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// trace_start with cpu_time
// ---------------------------------------------------------------------------

/// `trace_start(_, _, true)` (CPU-time timestamps) with an `ok` reply
/// returns `Ok(())`. The on-wire `cpu_time` atom is asserted in
/// `wire_encoding.rs`; this checks the reply path is unaffected.
#[test]
fn trace_start_cpu_time_ok_reply_returns_unit() {
    let (mut live, _sent) = build_live(vec![atom_term("ok")]);
    let result = live.trace_start("test.trace", &FprofProcs::All, true);
    assert!(matches!(result, Ok(())), "expected Ok(()), got {result:?}");
}

// ---------------------------------------------------------------------------
// sample teardown custody
// ---------------------------------------------------------------------------

/// A typed `{error, already_tracing}` start refusal is a definite
/// no-start: the running trace is another caller's, and fprof's
/// `trace_stop` switches the running trace off unconditionally
/// (fprof.erl `handle_req(#trace_stop{})`). `sample` must therefore not
/// dispatch its defensive cleanup for a refused acquisition.
#[test]
fn sample_refused_start_does_not_stop_a_foreign_trace() {
    let replies = vec![Term::Tuple(vec![
        atom_term("error"),
        atom_term("already_tracing"),
    ])];
    let (mut live, sent) = build_live(replies);
    let err = live
        .sample(
            "other.trace",
            &FprofProcs::CallerSpawned,
            Duration::from_millis(1),
        )
        .expect_err("a refused trace start must fail the sample");
    assert!(
        matches!(err, FprofClientError::OperationFailed { .. }),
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
