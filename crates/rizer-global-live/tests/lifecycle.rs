//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - A sequence of `registered_names -> whereis_name` on one `GlobalLive`
//!   records two RPC envelopes in order with the correct (module, function)
//!   pair each time (reentrant in sequence).
//! - Dropping `GlobalLive` does not send any extra envelopes.
//! - After an `UnexpectedReply` decode error, the next call still sends a
//!   fresh envelope (connection remains usable).
//! - A `MockAdapter::failing()` adapter surfaces as
//!   `GlobalLiveError::Adapter`.

use std::cell::RefCell;
use std::rc::Rc;

use rizer_erldist::DistMessage;
use rizer_etf::Term;
use rizer_otp_harness::mock::{MockAdapter, atom, atom_term, mock_peer_info, mock_rpc};

use rizer_global_live::{GlobalLive, GlobalLiveError};

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (GlobalLive<MockAdapter>, Rc<RefCell<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = GlobalLive::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn build_failing_live() -> (GlobalLive<MockAdapter>, Rc<RefCell<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::failing();
    let live = GlobalLive::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// A valid `registered_names` reply: empty name list.
fn registered_names_reply() -> Term {
    Term::Nil
}

/// A valid `whereis_name` reply: the atom `undefined` (name not registered).
fn whereis_name_undefined_reply() -> Term {
    atom_term("undefined")
}

/// Extract the call target `(M, F)` from a RegSend envelope.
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

/// Two sequential calls record two envelopes in order with the correct
/// (module, function) pair (reentrant-in-sequence invariant).
///
/// Call sequence: registered_names -> whereis_name.
#[test]
fn sequential_calls_send_two_envelopes_in_order() {
    let replies = vec![registered_names_reply(), whereis_name_undefined_reply()];
    let (mut live, sent) = build_live_with_replies(replies);

    live.registered_names().expect("registered_names");
    live.whereis_name(atom_term("my_server"))
        .expect("whereis_name");

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        2,
        "expected 2 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "global");
    assert_eq!(f0, "registered_names");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "global");
    assert_eq!(f1, "whereis_name");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.borrow();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// A decode error leaves the connection usable.
/// The next call sends a fresh envelope.
#[test]
fn decode_error_connection_remains_usable() {
    // First reply: a tuple -- triggers UnexpectedReply for registered_names.
    let bad = Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")]);
    // Second reply: valid empty name list.
    let good = registered_names_reply();
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.registered_names();
    assert!(
        matches!(first, Err(GlobalLiveError::UnexpectedReply { .. })),
        "first call should fail with UnexpectedReply, got {first:?}"
    );

    let second = live.registered_names();
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.borrow();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `MockAdapter::failing()` surfaces as `GlobalLiveError::Adapter`.
#[test]
fn send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.registered_names().unwrap_err();
    assert!(
        matches!(err, GlobalLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `peer()` returns the peer info that was passed at construction.
#[test]
fn peer_returns_constructed_peer_info() {
    let (live, _) = build_live_with_replies(vec![]);
    let peer = live.peer();
    assert_eq!(peer.name.as_str(), "target@127.0.0.1");
}

/// `whereis_name` send failure also surfaces as `GlobalLiveError::Adapter`.
#[test]
fn whereis_name_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.whereis_name(atom_term("my_server")).unwrap_err();
    assert!(
        matches!(err, GlobalLiveError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `undefined`-atom reply from `whereis_name` decodes cleanly to `None`.
#[test]
fn whereis_name_undefined_decodes_cleanly() {
    let (mut live, _sent) = build_live_with_replies(vec![whereis_name_undefined_reply()]);
    let result = live
        .whereis_name(atom_term("no_such_name"))
        .expect("whereis_name");
    assert!(result.is_none(), "undefined reply should decode to None");
}

/// `whereis_name` with a pid reply decodes to `Some(pid)`.
#[test]
fn whereis_name_pid_decodes_to_some() {
    use rizer_symbols::Pid;
    let pid = Pid::new(atom("nonode@nohost"), 0, 0, 1);
    let reply = Term::Pid(pid.clone());
    let (mut live, _sent) = build_live_with_replies(vec![reply]);
    let result = live
        .whereis_name(atom_term("my_server"))
        .expect("whereis_name");
    assert_eq!(result, Some(pid));
}

/// `Status::Unknown` -> `GlobalLiveError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call
/// envelope, then on the next `poll` emits `DistEvent::Closed`.
/// `Rpc::on_event` handles `Closed` by calling `on_disconnect()`
/// internally, draining pending state; `rpc.poll(pending_id)` then
/// returns `Status::Unknown`, which `drive_pending` surfaces as
/// `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = GlobalLive::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.registered_names();
    assert!(
        matches!(result, Err(GlobalLiveError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}
