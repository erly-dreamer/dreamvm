//! Mock-adapter lifecycle and sequencing tests.
//!
//! Per the scope doc DoD:
//! - `available -> sample -> stats` sequence on one `MsaccClient` records
//!   four envelopes in order (available, start, stats-from-sample, stats).
//! - Drop sends nothing (no cleanup RPC needed).
//! - After a `Decode` error in `stats`, a subsequent `available` still
//!   goes through (connection remains usable, BG 5).

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_msacc_blocking::{MsaccClient, MsaccClientError};
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (MsaccClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = MsaccClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn valid_msacc_data_list() -> Term {
    let thread_map = Term::Map(vec![
        (atom_term("$type"), atom_term("msacc_data")),
        (atom_term("type"), atom_term("scheduler")),
        (atom_term("id"), Term::SmallInteger(1)),
        (
            atom_term("counters"),
            Term::Map(vec![(atom_term("sleep"), Term::SmallInteger(0))]),
        ),
    ]);
    Term::List {
        elements: vec![thread_map],
        tail: Box::new(Term::Nil),
    }
}

/// Extract the M:F from the RPC RegSend envelope.
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple, got {message:?}");
    };
    assert_eq!(envelope.len(), 3, "envelope is a 3-tuple");
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 3, "request has at least 3 elements");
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

/// `available -> sample -> stats` sequence records four envelopes:
/// available, start (from sample), stats (from sample), stats.
#[test]
fn available_sample_stats_sends_four_envelopes_in_order() {
    let replies = vec![
        atom_term("true"),       // available()
        atom_term("true"),       // sample() -> start/1
        valid_msacc_data_list(), // sample() -> stats/0
        valid_msacc_data_list(), // stats()
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.available().expect("available");
    live.sample(Duration::from_millis(1)).expect("sample");
    live.stats().expect("stats");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "msacc");
    assert_eq!(f0, "available");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "msacc");
    assert_eq!(f1, "start");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "msacc");
    assert_eq!(f2, "stats");

    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "msacc");
    assert_eq!(f3, "stats");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_sends_no_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        0,
        "Drop must not send any envelope (no cleanup RPC)"
    );
}

/// BG 5: after a Decode error in stats, a subsequent available still goes through.
#[test]
fn decode_error_connection_remains_usable_for_available() {
    // A list containing a non-map element -> Decode from erly-msacc.
    let bad_list = Term::List {
        elements: vec![Term::SmallInteger(42)],
        tail: Box::new(Term::Nil),
    };
    let replies = vec![
        bad_list,          // stats() -> Decode
        atom_term("true"), // available() -> Ok(true)
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    let first = live.stats();
    assert!(
        matches!(first, Err(MsaccClientError::Decode { .. })),
        "first call should fail with Decode, got {first:?}"
    );

    let second = live.available();
    assert!(
        matches!(second, Ok(true)),
        "available after Decode error should succeed; got {second:?}"
    );

    assert_eq!(
        sent.lock().unwrap().len(),
        2,
        "two envelopes must have been sent (one per call)"
    );
}

/// `sample(Duration::ZERO)` short-circuits without sending any RPC.
#[test]
fn invalid_window_zero_duration_sends_no_envelope() {
    let (mut live, sent) = build_live_with_replies(vec![]);
    let err = live.sample(Duration::ZERO).unwrap_err();
    assert!(
        matches!(err, MsaccClientError::InvalidWindow(_)),
        "expected InvalidWindow, got {err:?}"
    );
    assert!(
        sent.lock().unwrap().is_empty(),
        "sample(Duration::ZERO) must not send any RPC"
    );
}

/// `Status::Unknown` -> `MsaccClientError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call
/// envelope, then on the next `poll` emits `DistEvent::Closed`.
/// `Rpc::on_event` handles `Closed` by calling `on_disconnect()`
/// internally, draining pending state; `rpc.poll(pending_id)` then
/// returns `Status::Unknown`, which `drive_pending` surfaces as
/// `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = MsaccClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.available();
    assert!(
        matches!(result, Err(MsaccClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}
