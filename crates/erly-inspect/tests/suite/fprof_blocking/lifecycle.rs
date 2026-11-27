use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, atom_term, mock_peer_info, mock_rpc, proper_list,
};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::fprof::blocking::{FprofClient, FprofClientError, FprofProcs};

fn build_live(replies: Vec<Term>) -> (FprofClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = FprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn wire_charlist(s: &str) -> Term {
    proper_list(s.bytes().map(Term::SmallInteger).collect())
}

/// Extract `(module, function, args)` from a RegSend RPC envelope.
fn extract_call(msg: &DistMessage) -> (&str, &str, &Term) {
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
    assert!(request.len() >= 4);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str(), f.as_str(), &request[3])
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `trace_start -> trace_stop -> profile_file` records three envelopes.
#[test]
fn trace_start_stop_profile_sends_three_envelopes_in_order() {
    // All three calls return ok.
    let replies = vec![
        atom_term("ok"), // trace_start
        atom_term("ok"), // trace_stop
        atom_term("ok"), // profile_file
    ];
    let (mut live, sent) = build_live(replies);

    live.trace_start("test.trace", &FprofProcs::CallerSpawned, false)
        .expect("trace_start");
    live.trace_stop().expect("trace_stop");
    live.profile_file("test.trace").expect("profile_file");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes, got {}",
        messages.len()
    );

    let (m0, f0, a0) = extract_call(&messages[0]);
    assert_eq!((m0, f0), ("fprof", "trace"));
    assert_eq!(
        a0,
        &proper_list(vec![proper_list(vec![
            atom_term("start"),
            Term::Tuple(vec![atom_term("file"), wire_charlist("test.trace")]),
        ])])
    );

    let (m1, f1, a1) = extract_call(&messages[1]);
    assert_eq!((m1, f1), ("fprof", "trace"));
    assert_eq!(a1, &proper_list(vec![atom_term("stop")]));

    let (m2, f2, a2) = extract_call(&messages[2]);
    assert_eq!((m2, f2), ("fprof", "profile"));
    assert_eq!(
        a2,
        &proper_list(vec![proper_list(vec![Term::Tuple(vec![
            atom_term("file"),
            wire_charlist("test.trace"),
        ])])])
    );
}

/// `sample` records four envelopes: trace_start, sleep, trace_stop, profile.
#[test]
fn sample_sends_four_envelopes_in_order() {
    let replies = vec![
        atom_term("ok"), // trace_start
        atom_term("ok"), // timer:sleep
        atom_term("ok"), // trace_stop
        atom_term("ok"), // profile
    ];
    let (mut live, sent) = build_live(replies);

    live.sample(
        "test.trace",
        &FprofProcs::CallerSpawned,
        Duration::from_millis(1),
    )
    .expect("sample");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes, got {}",
        messages.len()
    );

    let (m0, f0, a0) = extract_call(&messages[0]);
    assert_eq!((m0, f0), ("fprof", "trace"));
    assert_eq!(
        a0,
        &proper_list(vec![proper_list(vec![
            atom_term("start"),
            Term::Tuple(vec![atom_term("file"), wire_charlist("test.trace")]),
        ])])
    );

    let (m1, f1, a1) = extract_call(&messages[1]);
    assert_eq!((m1, f1), ("timer", "sleep"));
    assert_eq!(a1, &proper_list(vec![Term::SmallInteger(1)]));

    let (m2, f2, a2) = extract_call(&messages[2]);
    assert_eq!((m2, f2), ("fprof", "trace"));
    assert_eq!(a2, &proper_list(vec![atom_term("stop")]));

    let (m3, f3, a3) = extract_call(&messages[3]);
    assert_eq!((m3, f3), ("fprof", "profile"));
    assert_eq!(
        a3,
        &proper_list(vec![proper_list(vec![Term::Tuple(vec![
            atom_term("file"),
            wire_charlist("test.trace"),
        ])])])
    );
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_sends_no_envelope() {
    let (live, sent) = build_live(vec![]);
    drop(live);
    assert_eq!(
        sent.lock().unwrap().len(),
        0,
        "Drop must not send any envelope"
    );
}

/// After an UnexpectedReply in trace_start, the connection remains usable.
#[test]
fn unexpected_reply_connection_remains_usable() {
    let replies = vec![
        atom_term("nope"), // trace_start -> UnexpectedReply
        atom_term("ok"),   // trace_start second attempt -> ok
    ];
    let (mut live, sent) = build_live(replies);

    let first = live.trace_start("test.trace", &FprofProcs::CallerSpawned, false);
    assert!(
        matches!(first, Err(FprofClientError::UnexpectedReply { .. })),
        "expected UnexpectedReply, got {first:?}"
    );

    let second = live.trace_start("test.trace", &FprofProcs::CallerSpawned, false);
    assert!(
        second.is_ok(),
        "trace_start after error should succeed; got {second:?}"
    );

    assert_eq!(
        sent.lock().unwrap().len(),
        2,
        "two envelopes sent (one per call)"
    );
}

/// `sample(filename, Duration::ZERO)` short-circuits without sending any RPC.
#[test]
fn invalid_window_zero_duration_sends_no_envelope() {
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
        "sample(Duration::ZERO) must not send any RPC"
    );
}

/// `sample("", duration)` short-circuits without sending any RPC.
#[test]
fn invalid_filename_empty_string_sends_no_envelope() {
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
        "sample with empty filename must not send any RPC"
    );
}

/// `trace_start("")` short-circuits without sending any RPC.
#[test]
fn trace_start_empty_filename_sends_no_envelope() {
    let (mut live, sent) = build_live(vec![]);
    let err = live
        .trace_start("", &FprofProcs::CallerSpawned, false)
        .unwrap_err();
    assert!(
        matches!(err, FprofClientError::InvalidFilename(_)),
        "expected InvalidFilename, got {err:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "trace_start(\"\") must not send any RPC"
    );
}

/// Channel closed after send surfaces as NodeDown.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = FprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.trace_start("test.trace", &FprofProcs::CallerSpawned, false);
    assert!(
        matches!(result, Err(FprofClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// Failing adapter returns Adapter error.
#[test]
fn failing_adapter_returns_adapter_error() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut live = FprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.trace_start("test.trace", &FprofProcs::CallerSpawned, false);
    assert!(
        matches!(result, Err(FprofClientError::Adapter(_))),
        "expected Adapter error, got {result:?}"
    );
}

/// `peer()` returns the constructed peer info intact.
#[test]
fn peer_returns_constructed_peer_info() {
    let (live, _) = build_live(vec![]);
    let peer = live.peer();
    // mock_peer_info() builds a PeerInfo with name="target@127.0.0.1".
    assert_eq!(peer.name.to_string(), "target@127.0.0.1");
}

/// profile/0 sends fprof:profile with no args (Nil).
#[test]
fn profile0_sends_profile_with_nil_args() {
    let (mut live, sent) = build_live(vec![atom_term("ok")]);
    live.profile().expect("profile");
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1);
    let (m, f, args) = extract_call(&messages[0]);
    assert_eq!((m, f), ("fprof", "profile"));
    assert_eq!(args, &Term::Nil);
}

/// `trace_start` with `FprofProcs::Listed` sends the correct envelope shape.
///
/// Distinct from the `CallerSpawned` lifecycle paths covered above; verifies
/// the lifecycle path drives a `Listed` payload end-to-end (wire encoding is
/// covered separately in `wire_encoding.rs`).
#[test]
fn trace_start_listed_sends_one_envelope() {
    use erly_symbols::{Atom, NodeName, Pid};

    let node = NodeName::parse("test@127.0.0.1").unwrap();
    let node_atom = Atom::from_utf8(node.as_str().as_bytes()).unwrap();
    let pid = Pid::new(node_atom, 42, 0, 1);

    let replies = vec![atom_term("ok")];
    let (mut live, sent) = build_live(replies);

    live.trace_start("test.trace", &FprofProcs::Listed(vec![pid.clone()]), false)
        .expect("trace_start");

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1, "expected 1 envelope");
    let (m, f, args) = extract_call(&messages[0]);
    assert_eq!((m, f), ("fprof", "trace"));
    assert_eq!(
        args,
        &proper_list(vec![proper_list(vec![
            atom_term("start"),
            Term::Tuple(vec![atom_term("file"), wire_charlist("test.trace")]),
            Term::Tuple(vec![atom_term("procs"), proper_list(vec![Term::Pid(pid)])]),
        ])])
    );
}

/// When trace_stop fails during sample, the error is returned without sending profile.
#[test]
fn sample_stop_failure_returns_error_without_sending_profile() {
    // trace_start=ok, sleep=ok, trace_stop=error.
    // sample should return UnexpectedReply for stop and not send profile.
    let replies = vec![
        atom_term("ok"),    // trace_start
        atom_term("ok"),    // timer:sleep
        atom_term("error"), // trace_stop -> UnexpectedReply
    ];
    let (mut live, sent) = build_live(replies);
    let result = live.sample(
        "test.trace",
        &FprofProcs::CallerSpawned,
        Duration::from_millis(1),
    );
    assert!(
        matches!(result, Err(FprofClientError::UnexpectedReply { call, .. }) if call == "fprof:trace/1 stop"),
        "expected UnexpectedReply for stop, got {result:?}"
    );
    // Should have sent trace_start, sleep, trace_stop (3 envelopes, no profile).
    assert_eq!(
        sent.lock().unwrap().len(),
        3,
        "expected 3 envelopes (no profile on stop failure)"
    );
}

/// When `trace_start` returns a malformed reply (step 1 reply decode
/// fails), the acquisition is unresolved: `sample` propagates the error
/// and sends no fallback `trace_stop`.
///
/// fprof has one node-wide tracer and `fprof:trace(stop)` switches the
/// running trace off unconditionally (`fprof.erl`
/// `handle_req(#trace_stop{})`). On an unconfirmed start the running
/// trace is at least as likely to be another caller's as ours, so a
/// fallback stop could tear down a foreign session. The caller resolves
/// the ambiguity out of band instead.
#[test]
fn sample_step1_decode_failure_sends_no_fallback_stop() {
    // trace_start returns a non-ok atom -> expect_ok rejects it.
    let replies = vec![
        atom_term("bad_start"), // trace_start reply -> UnexpectedReply
    ];
    let (mut live, sent) = build_live(replies);
    // The zero timeout keeps a regression (a fallback stop running against
    // the unconfirmed acquisition) failing near-instantly instead of
    // waiting out the default 30s fprof budget.
    live.set_rpc_timeout(Duration::ZERO);
    let result = live.sample(
        "test.trace",
        &FprofProcs::CallerSpawned,
        Duration::from_millis(1),
    );
    // The step-1 UnexpectedReply is what surfaces.
    assert!(
        matches!(result, Err(FprofClientError::UnexpectedReply { call, .. }) if call == "fprof:trace/1 start"),
        "expected UnexpectedReply for trace_start, got {result:?}"
    );
    // One envelope: trace_start only. A second envelope here would mean
    // a fallback stop ran against an unconfirmed acquisition.
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        1,
        "an unconfirmed start must not send a fallback trace_stop"
    );
    let (m0, f0, _a0) = extract_call(&messages[0]);
    assert_eq!((m0, f0), ("fprof", "trace"));
}

/// When the sleep RPC fails (channel closes mid-window), `sample`
/// surfaces the sleep error -- not a stop error, and not a profile
/// error -- and never reaches the profile step.
///
/// `replies_then_drop(vec![ok_start])` models the start succeeding,
/// then the dist channel closing before the sleep reply arrives. The
/// drive loop emits Closed -> `NodeDown { call: "timer:sleep/1" }`.
/// `sample`'s unconditional `let stop_result = ...` then attempts a
/// stop RPC on the already-closed channel; the send fails silently
/// and `let _ = stop_result;` drops the resulting error. The sleep
/// error is the one returned, and no profile envelope is sent --
/// `sent.len() == 2` (start + sleep, no profile).
///
/// Guards the safety property: a mid-window failure leaves no profile
/// step running on the remote and does not mask the sleep error with
/// a downstream stop-or-profile error.
#[test]
fn sample_sleep_failure_does_not_reach_profile_step() {
    let (adapter, sent) = MockAdapter::replies_then_drop(vec![atom_term("ok")]);
    let mut live = FprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.sample(
        "test.trace",
        &FprofProcs::CallerSpawned,
        Duration::from_millis(1),
    );
    // The sleep leg surfaces NodeDown -- not a stop or profile error.
    assert!(
        matches!(
            result,
            Err(FprofClientError::NodeDown {
                call: "timer:sleep/1"
            })
        ),
        "expected NodeDown for sleep leg, got {result:?}"
    );
    // Two envelopes recorded: trace_start + timer:sleep. The unconditional
    // trace_stop attempt was made but the closed-channel send failed
    // silently (no envelope recorded). Critically, no profile envelope
    // was ever sent -- sample short-circuited before step 4.
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 envelopes (trace_start + timer:sleep), got {} -- \
         a third envelope here would indicate the profile step was reached \
         despite the sleep failure",
        messages.len()
    );
    let (m0, f0, _a0) = extract_call(&messages[0]);
    assert_eq!(m0, "fprof");
    assert_eq!(f0, "trace");
    let (m1, f1, _a1) = extract_call(&messages[1]);
    assert_eq!(m1, "timer");
    assert_eq!(f1, "sleep");
}

/// When the start request is sent and its reply times out, the
/// acquisition is unresolved: the remote may or may not have started
/// tracing, and `sample` must not send a fallback `trace_stop` that
/// could stop another caller's trace. It propagates the timeout.
///
/// Uses a zero-duration RPC timeout so the drive loop returns
/// `RpcTimeout` immediately after send (without actually waiting),
/// keeping the test near-instant.
#[test]
fn sample_start_rpc_timeout_sends_no_fallback_stop() {
    // Empty reply queue: no reply ever arrives.
    let (adapter, sent) = MockAdapter::new(vec![]);
    let mut live = FprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    live.set_rpc_timeout(Duration::ZERO);

    let result = live.sample(
        "test.trace",
        &FprofProcs::CallerSpawned,
        Duration::from_millis(1),
    );

    // The timeout from the start step must propagate to the caller.
    assert!(
        matches!(
            result,
            Err(FprofClientError::RpcTimeout {
                call: "fprof:trace/1 start"
            })
        ),
        "expected RpcTimeout for fprof:trace/1 start, got {result:?}"
    );

    // One send attempt: fprof:trace start. A second send here would mean
    // a fallback stop ran against an unconfirmed acquisition.
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        1,
        "an unconfirmed start must not send a fallback trace_stop, got {}",
        messages.len()
    );

    let (m0, f0, _a0) = extract_call(&messages[0]);
    assert_eq!((m0, f0), ("fprof", "trace"));
}

/// A MockAdapter that never delivers a reply combined with a past deadline
/// (rpc_timeout = Duration::ZERO) surfaces as `FprofClientError::RpcTimeout`.
///
/// The mock's `poll` returns `Ok(vec![])` immediately (no reply enqueued);
/// with a zero-length budget the drive loop hits `remaining.is_zero()` on
/// the first iteration and returns `DriveError::Timeout`, which the
/// `BlockingClient` maps to `FprofClientError::RpcTimeout`.
#[test]
fn rpc_timeout_surfaces_when_deadline_already_past() {
    use std::time::Duration;
    // No replies queued -- the mock poll returns Ok(vec![]) immediately.
    let (adapter, _sent) = MockAdapter::new(vec![]);
    let mut live = FprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    // Collapse the budget to zero so the deadline is already past on entry.
    live.set_rpc_timeout(Duration::ZERO);
    let result = live.trace_start("test.trace", &FprofProcs::CallerSpawned, false);
    assert!(
        matches!(result, Err(FprofClientError::RpcTimeout { .. })),
        "expected RpcTimeout with zero deadline, got {result:?}"
    );
}
