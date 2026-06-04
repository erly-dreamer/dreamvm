//! Mock-adapter lifecycle and sequencing tests.
//!
//! Per the scope doc DoD:
//! - `start -> log -> start_profiling -> stop_profiling -> analyze -> stop`
//!   sequence on one `EprofClient` records six envelopes in order.
//! - `sample` records nine envelopes: start, log, start_profiling, sleep,
//!   stop_profiling, analyze, read_file, delete_file, stop.
//! - Drop sends nothing (no cleanup RPC needed).
//! - After an `UnexpectedReply` error, the connection remains usable.
//! - `sample(Duration::ZERO)` short-circuits without sending any RPC.
//! - `channel_close_after_send` -> `NodeDown`.
//! - `failing` adapter -> `Adapter`.
//! - `peer()` roundtrip.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use erly_eprof_blocking::{EprofClient, EprofClientError, EprofPattern, EprofScope};
use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn build_live(replies: Vec<Term>) -> (EprofClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = EprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// Build a minimal valid eprof total-mode analysis text.
///
/// Matches the format written by eprof:analyze(total, []):
///   FUNCTION  CALLS  %  TIME  uS/CALLS
///   --------  -----  -  ----  --------
///   lists:seq/2  1  100.00  5  [5.00]
///   --------  -----  -  ----  --------
///   Total:  1  100.00%  5  [5.00]
fn valid_analysis_text() -> String {
    concat!(
        "FUNCTION          CALLS        %  TIME  [uS / CALLS]\n",
        "--------          -----  -------  ----  [----------]\n",
        "lists:seq/2           1   100.00     5       [5.00]\n",
        "---------         -----  -------  ----  [----------]\n",
        "Total:                1  100.00%     5       [5.00]\n",
    )
    .to_string()
}

/// Build the `{ok, Binary}` reply that `file:read_file/1` returns for a
/// valid eprof log file.
fn read_file_ok_reply() -> Term {
    let text = valid_analysis_text();
    let ok_atom = Term::Atom(atom("ok"));
    Term::Tuple(vec![ok_atom, Term::Binary(text.into_bytes())])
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
    assert!(request.len() >= 3);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str().to_string(), f.as_str().to_string())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `start -> log -> start_profiling -> stop_profiling -> analyze -> stop`
/// records nine envelopes in the correct order.
///
/// `start_profiling` (public) mirrors OTP's `start_profiling/3` which calls
/// `start_internal()` first (eprof.erl:375-377).  The self-heal call is
/// envelope #2; start_profiling itself is #3.
#[test]
fn fine_grained_sequence_sends_envelopes_in_order() {
    let replies = vec![
        // start: {ok, Pid} -- use {ok, ok} to avoid pid construction
        Term::Tuple(vec![atom_term("ok"), atom_term("ok")]),
        atom_term("ok"), // log -> ok
        // start_profiling: self-heal start first (already_started ok), then profiling.
        Term::Tuple(vec![
            atom_term("error"),
            Term::Tuple(vec![atom_term("already_started"), atom_term("ok")]),
        ]),
        atom_term("profiling"),         // start_profiling -> profiling
        atom_term("profiling_stopped"), // stop_profiling
        atom_term("ok"),                // analyze -> ok (data written)
        read_file_ok_reply(),           // file:read_file -> {ok, Binary}
        atom_term("ok"),                // file:delete -> ok
        atom_term("stopped"),           // stop
    ];
    let (mut live, sent) = build_live(replies);

    live.start().expect("start");
    live.log().expect("log");
    live.start_profiling(&EprofScope::Empty, &EprofPattern::ANY)
        .expect("start_profiling");
    live.stop_profiling().expect("stop_profiling");
    live.analyze().expect("analyze");
    live.stop().expect("stop");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        9,
        "expected 9 envelopes, got {}",
        messages.len()
    );

    let steps: &[(&str, &str)] = &[
        ("eprof", "start"),           // [0] explicit start()
        ("eprof", "log"),             // [1]
        ("eprof", "start"),           // [2] self-heal in start_profiling()
        ("eprof", "start_profiling"), // [3]
        ("eprof", "stop_profiling"),  // [4]
        ("eprof", "analyze"),         // [5]
        ("file", "read_file"),        // [6]
        ("file", "delete"),           // [7]
        ("eprof", "stop"),            // [8]
    ];
    for (i, (exp_m, exp_f)) in steps.iter().enumerate() {
        let (m, f) = extract_call_target(&messages[i]);
        assert_eq!(&m, exp_m, "step {i}: wrong module");
        assert_eq!(&f, exp_f, "step {i}: wrong function");
    }
}

/// `sample` records nine envelopes: start, log, start_profiling, sleep,
/// stop_profiling, analyze, read_file, delete_file, stop.
#[test]
fn sample_sends_nine_envelopes_in_order() {
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), atom_term("ok")]), // eprof:start
        atom_term("ok"),                                     // eprof:log
        atom_term("profiling"),                              // start_profiling
        atom_term("ok"),                                     // timer:sleep
        atom_term("profiling_stopped"),                      // stop_profiling
        atom_term("ok"),                                     // analyze
        read_file_ok_reply(),                                // file:read_file
        atom_term("ok"),                                     // file:delete
        atom_term("stopped"),                                // eprof:stop
    ];
    let (mut live, sent) = build_live(replies);

    live.sample(
        &EprofScope::Empty,
        &EprofPattern::ANY,
        Duration::from_millis(1),
    )
    .expect("sample");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        9,
        "expected 9 envelopes, got {}",
        messages.len()
    );

    let steps = [
        ("eprof", "start"),
        ("eprof", "log"),
        ("eprof", "start_profiling"),
        ("timer", "sleep"),
        ("eprof", "stop_profiling"),
        ("eprof", "analyze"),
        ("file", "read_file"),
        ("file", "delete"),
        ("eprof", "stop"),
    ];
    for (i, (exp_m, exp_f)) in steps.iter().enumerate() {
        let (m, f) = extract_call_target(&messages[i]);
        assert_eq!(&m, exp_m, "step {i}: wrong module");
        assert_eq!(&f, exp_f, "step {i}: wrong function");
    }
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

/// After an `UnexpectedReply` error, the connection remains usable.
#[test]
fn unexpected_reply_connection_remains_usable() {
    // start_profiling (public) sends eprof:start/0 first (self-heal), so
    // each call uses 2 reply slots: one for start, one for start_profiling.
    // First call: start ok, start_profiling -> nope -> UnexpectedReply.
    // Second call: start already_started ok, start_profiling -> profiling.
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), atom_term("ok")]), // call 1: start ok
        atom_term("nope"), // call 1: start_profiling -> UnexpectedReply
        Term::Tuple(vec![
            atom_term("error"),
            Term::Tuple(vec![atom_term("already_started"), atom_term("ok")]),
        ]), // call 2: start already_started
        atom_term("profiling"), // call 2: start_profiling -> ok
    ];
    let (mut live, sent) = build_live(replies);

    let first = live.start_profiling(&EprofScope::Empty, &EprofPattern::ANY);
    assert!(
        matches!(first, Err(EprofClientError::UnexpectedReply { .. })),
        "expected UnexpectedReply, got {first:?}"
    );

    let second = live.start_profiling(&EprofScope::Empty, &EprofPattern::ANY);
    assert!(
        second.is_ok(),
        "start_profiling after error should succeed; got {second:?}"
    );

    assert_eq!(
        sent.lock().unwrap().len(),
        4,
        "four envelopes sent (two per call)"
    );
}

/// `sample(Duration::ZERO)` short-circuits without sending any RPC.
#[test]
fn invalid_window_zero_duration_sends_no_envelope() {
    let (mut live, sent) = build_live(vec![]);
    let err = live
        .sample(&EprofScope::Empty, &EprofPattern::ANY, Duration::ZERO)
        .unwrap_err();
    assert!(
        matches!(err, EprofClientError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "sample(Duration::ZERO) must not send any RPC"
    );
}

/// Channel closed after send surfaces as NodeDown.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = EprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.start();
    assert!(
        matches!(result, Err(EprofClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// Failing adapter returns Adapter error.
#[test]
fn failing_adapter_returns_adapter_error() {
    let (adapter, _sent) = MockAdapter::failing();
    let mut live = EprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.start_profiling(&EprofScope::Empty, &EprofPattern::ANY);
    assert!(
        matches!(result, Err(EprofClientError::Adapter(_))),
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

/// `start_profiling` with a named scope sends the correct call target.
///
/// The public `start_profiling()` sends eprof:start/0 first (self-heal),
/// so two envelopes are produced: [0] eprof:start, [1] eprof:start_profiling.
#[test]
fn named_scope_sends_correct_call_target() {
    let names = vec![atom("my_app"), atom("my_server")];
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), atom_term("ok")]), // self-heal start
        atom_term("profiling"),                              // start_profiling
    ];
    let (mut live, sent) = build_live(replies);
    live.start_profiling(&EprofScope::Named(names.clone()), &EprofPattern::ANY)
        .expect("start_profiling");
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 envelopes (start + start_profiling)"
    );
    // Verify envelopes in order.
    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "eprof");
    assert_eq!(
        f0, "start",
        "first envelope must be eprof:start (self-heal)"
    );
    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "eprof");
    assert_eq!(f1, "start_profiling");
}

/// `sample` propagates `NodeDown` when the channel drops mid-sleep
/// (after start / log / start_profiling have succeeded), and still
/// attempts the cleanup `stop_profiling` send on the now-dead channel
/// per behavioural guarantee #1.
///
/// Uses `MockAdapter::replies_then_drop`: replies normally for the
/// first three RPCs (start, log, start_profiling), then on the
/// fourth send (sleep) records the envelope and drops the channel
/// on the next poll. The cleanup `stop_profiling` send fires after
/// the close has been signalled; the adapter (matching real
/// `DistConnection`) rejects sends on a closed channel, so the
/// cleanup send returns an adapter error that the lifecycle swallows
/// per the `let _ = stop_profiling()` cleanup discipline. The final
/// `sample` return is `NodeDown` from the sleep step.
///
/// Pinned regression: this test used to take ~30 seconds because the
/// Mock previously accepted post-close sends, so the cleanup
/// `stop_profiling` waited the full `ANALYZE_RPC_TIMEOUT` for a reply
/// that would never come. Aligning the Mock with `DistConnection`'s
/// real send-after-close behaviour collapses the wait to ~0ms.
#[test]
fn sample_mid_sleep_channel_close_surfaces_nodedown() {
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), atom_term("ok")]), // eprof:start
        atom_term("ok"),                                     // eprof:log
        atom_term("profiling"),                              // eprof:start_profiling
                                                             // No 4th reply -- the adapter drops the channel after the
                                                             // 4th send (sleep) and the next poll emits Closed.
    ];
    let (adapter, sent) = MockAdapter::replies_then_drop(replies);
    let mut live = EprofClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let start = std::time::Instant::now();
    let result = live.sample(
        &EprofScope::Empty,
        &EprofPattern::ANY,
        Duration::from_millis(50),
    );
    let elapsed = start.elapsed();
    assert!(
        matches!(result, Err(EprofClientError::NodeDown { .. })),
        "expected NodeDown after mid-sleep channel closure, got {result:?}"
    );
    // Channel close fires fast; the cleanup attempts must NOT wait the
    // 30s ANALYZE_RPC_TIMEOUT. A generous 5s ceiling catches the
    // regression even on slow CI.
    assert!(
        elapsed < Duration::from_secs(5),
        "sample with mid-sleep channel close should fail fast (<5s); took {elapsed:?}"
    );
    // start, log, start_profiling, sleep all recorded; cleanup
    // stop_profiling attempts a 5th send but the adapter (now
    // matching `DistConnection`) rejects it as post-close.
    assert!(
        sent.lock().unwrap().len() >= 4,
        "expected at least 4 RPCs (start, log, start_profiling, sleep), got {}",
        sent.lock().unwrap().len()
    );
}

/// When analyze fails, eprof:stop is still sent.
#[test]
fn analyze_failure_attempts_eprof_stop() {
    // Replies: start ok, log ok, start_profiling ok, sleep ok,
    // stop_profiling ok, analyze -> unexpected, eprof:stop ok.
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), atom_term("ok")]), // eprof:start
        atom_term("ok"),                                     // eprof:log
        atom_term("profiling"),                              // start_profiling
        atom_term("ok"),                                     // timer:sleep
        atom_term("profiling_stopped"),                      // stop_profiling
        atom_term("bad_analyze_reply"),                      // analyze -> UnexpectedReply
        atom_term("stopped"),                                // eprof:stop
    ];
    let (mut live, sent) = build_live(replies);
    let result = live.sample(
        &EprofScope::Empty,
        &EprofPattern::ANY,
        Duration::from_millis(1),
    );
    assert!(result.is_err(), "expected error on analyze failure, got Ok");
    let messages = sent.lock().unwrap();
    // All 7 envelopes should have been sent.
    assert_eq!(
        messages.len(),
        7,
        "expected 7 envelopes (eprof:stop sent even on analyze failure), got {}",
        messages.len()
    );
    let (m6, f6) = extract_call_target(&messages[6]);
    assert_eq!(m6, "eprof");
    assert_eq!(f6, "stop", "7th envelope must be eprof:stop");
}

/// When `eprof:log` fails (step 2), `eprof:stop` is still attempted.
///
/// This guards the leak path where the gen_server is running after step 1
/// but the log-redirect fails before profiling begins. The cleanup
/// `eprof:stop` is best-effort; the original step-2 error surfaces.
#[test]
fn log_failure_still_attempts_eprof_stop() {
    // start ok, log -> bad reply (UnexpectedReply), eprof:stop cleanup.
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), atom_term("ok")]), // eprof:start
        atom_term("bad_log_reply"),                          // eprof:log -> UnexpectedReply
        atom_term("stopped"),                                // eprof:stop cleanup
    ];
    let (mut live, sent) = build_live(replies);
    let result = live.sample(
        &EprofScope::Empty,
        &EprofPattern::ANY,
        Duration::from_millis(1),
    );
    assert!(result.is_err(), "expected error on log failure, got Ok");
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes: start + log + cleanup stop, got {}",
        messages.len()
    );
    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "eprof");
    assert_eq!(f2, "stop", "third envelope must be eprof:stop cleanup");
}

/// When `eprof:start_profiling` fails (step 3), `eprof:stop` is still
/// attempted.
///
/// Guards the leak path where the gen_server is running after step 1 and
/// the log is redirected, but start_profiling fails before the measurement
/// window opens.
#[test]
fn start_profiling_failure_still_attempts_eprof_stop() {
    // start ok, log ok, start_profiling -> bad reply, eprof:stop cleanup.
    let replies = vec![
        Term::Tuple(vec![atom_term("ok"), atom_term("ok")]), // eprof:start
        atom_term("ok"),                                     // eprof:log
        atom_term("bad_start_profiling"),                    // start_profiling -> UnexpectedReply
        atom_term("stopped"),                                // eprof:stop cleanup
    ];
    let (mut live, sent) = build_live(replies);
    let result = live.sample(
        &EprofScope::Empty,
        &EprofPattern::ANY,
        Duration::from_millis(1),
    );
    assert!(
        result.is_err(),
        "expected error on start_profiling failure, got Ok"
    );
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes: start + log + start_profiling + cleanup stop, got {}",
        messages.len()
    );
    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "eprof");
    assert_eq!(f3, "stop", "fourth envelope must be eprof:stop cleanup");
}

/// `stop_profiling` with `profiling_already_stopped` reply is treated as Ok.
#[test]
fn stop_profiling_already_stopped_is_ok() {
    let (mut live, _) = build_live(vec![atom_term("profiling_already_stopped")]);
    let result = live.stop_profiling();
    assert!(result.is_ok(), "profiling_already_stopped must be Ok");
}

/// `eprof:start/0` with `{error, {already_started, Pid}}` is treated as Ok.
#[test]
fn eprof_start_already_started_is_ok() {
    let already = Term::Tuple(vec![atom_term("already_started"), atom_term("fake_pid")]);
    let reply = Term::Tuple(vec![atom_term("error"), already]);
    let (mut live, _) = build_live(vec![reply]);
    let result = live.start();
    assert!(result.is_ok(), "already_started must be Ok");
}
