//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - A sequence of `get_status -> get_state -> log -> statistics` on one
//!   `SysClient` records four RPC envelopes in order with the correct
//!   (module, function) pair each time (reentrant in sequence).
//! - Dropping `SysClient` does not send any extra envelopes.
//! - After an `UnexpectedReply` decode error, the next call still sends a
//!   fresh envelope (connection remains usable).
//! - `MockAdapter::failing()` adapter surfaces as `SysClientError::Adapter`
//!   for each of the four BIFs.
//! - `MockAdapter::dropping_after_send` surfaces as `SysClientError::NodeDown`
//!   (`Status::Unknown -> NodeDown` routing path).
//! - `peer()` returns the constructed peer info.

use std::sync::Arc;
use std::sync::Mutex;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc, proper_list};

use erly_sys::{LogFlag, StatisticsFlag};
use erly_sys_blocking::{SysClient, SysClientError};

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (SysClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = SysClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn build_failing_live() -> (SysClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::failing();
    let live = SysClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// A valid `get_status` reply for a running server.
fn get_status_reply() -> Term {
    use erly_otp_harness::mock::atom;
    use erly_symbols::Pid;
    let pid = Pid::new(atom("nonode@nohost"), 0, 0, 1);
    let parent = Pid::new(atom("nonode@nohost"), 1, 0, 1);
    let items = proper_list(vec![
        Term::Nil,
        atom_term("running"),
        Term::Pid(parent),
        Term::Nil,
        atom_term("misc"),
    ]);
    Term::Tuple(vec![
        atom_term("status"),
        Term::Pid(pid),
        Term::Tuple(vec![atom_term("module"), atom_term("my_server")]),
        items,
    ])
}

/// A valid `get_state` reply: bare term.
fn get_state_reply() -> Term {
    atom_term("my_state")
}

/// A valid `log` reply: bare ok.
fn log_ok_reply() -> Term {
    atom_term("ok")
}

/// A valid `statistics` reply: bare ok (stats disabled).
fn statistics_ok_reply() -> Term {
    atom_term("ok")
}

/// Extract the call target `(M, F)` from a `RegSend` envelope.
fn extract_call_target(msg: &DistMessage) -> (String, String) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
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

/// Four sequential calls record four envelopes in order with the correct
/// (module, function) pair (reentrant-in-sequence invariant).
///
/// Call sequence: get_status -> get_state -> log -> statistics.
#[test]
fn sequential_calls_send_four_envelopes_in_order() {
    let replies = vec![
        get_status_reply(),
        get_state_reply(),
        log_ok_reply(),
        statistics_ok_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);
    let name = atom_term("code_server");

    live.get_status(name.clone()).expect("get_status");
    live.get_state(name.clone()).expect("get_state");
    live.log(name.clone(), LogFlag::Get).expect("log");
    live.statistics(name.clone(), StatisticsFlag::Get)
        .expect("statistics");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "sys");
    assert_eq!(f0, "get_status");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "sys");
    assert_eq!(f1, "get_state");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "sys");
    assert_eq!(f2, "log");

    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "sys");
    assert_eq!(f3, "statistics");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// A decode error leaves the connection usable.
#[test]
fn decode_error_connection_remains_usable() {
    // First reply: a badrpc envelope -- triggers BadRpc for get_status.
    // (A real badrpc arrives when the remote side crashes or the node is
    // going down; `{badrpc, nodedown}` is the canonical OTP shape.)
    let bad = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    // Second reply: a valid bare state term for get_state.
    let good = atom_term("idle_state");
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);
    let name = atom_term("code_server");

    let first = live.get_status(name.clone());
    assert!(
        matches!(first, Err(SysClientError::BadRpc { .. })),
        "first call should fail with BadRpc, got {first:?}"
    );

    let second = live.get_state(name.clone());
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `MockAdapter::failing()` surfaces as `SysClientError::Adapter` for `get_status`.
#[test]
fn get_status_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.get_status(atom_term("s")).unwrap_err();
    assert!(
        matches!(err, SysClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `MockAdapter::failing()` surfaces as `SysClientError::Adapter` for `get_state`.
#[test]
fn get_state_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.get_state(atom_term("s")).unwrap_err();
    assert!(
        matches!(err, SysClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `MockAdapter::failing()` surfaces as `SysClientError::Adapter` for `log`.
#[test]
fn log_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.log(atom_term("s"), LogFlag::Get).unwrap_err();
    assert!(
        matches!(err, SysClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `MockAdapter::failing()` surfaces as `SysClientError::Adapter` for `statistics`.
#[test]
fn statistics_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live
        .statistics(atom_term("s"), StatisticsFlag::Get)
        .unwrap_err();
    assert!(
        matches!(err, SysClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `MockAdapter::dropping_after_send` surfaces as `SysClientError::NodeDown`.
///
/// `MockAdapter::dropping_after_send` records the outgoing call envelope, then
/// on the next `poll` emits `DistEvent::Closed`. `Rpc::on_event` handles
/// `Closed` by calling `on_disconnect()` internally, draining pending state;
/// `rpc.poll(pending_id)` then returns `Status::Unknown`, which
/// `drive_pending` surfaces as `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = SysClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.get_status(atom_term("code_server"));
    assert!(
        matches!(result, Err(SysClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// `peer()` returns the peer info that was passed at construction.
#[test]
fn peer_returns_constructed_peer_info() {
    let (live, _) = build_live_with_replies(vec![]);
    let peer = live.peer();
    assert_eq!(peer.name.as_str(), "target@127.0.0.1");
}
