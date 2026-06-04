//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - A sequence of `which_applications -> get_all_env -> get_all_key ->
//!   get_application -> get_key` on one `AppRuntimeClient` records five RPC
//!   envelopes in order with the correct (module, function) pair each time
//!   (Behavioural guarantee 2: reentrant in sequence).
//! - Dropping `AppRuntimeClient` does not send any extra envelopes.
//! - After a `DecodeKey` error, the next call still sends a fresh envelope
//!   (connection remains usable per Behavioural guarantee 4).

use std::sync::Arc;
use std::sync::Mutex;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom, atom_term, mock_peer_info, mock_rpc};
use erly_symbols::Pid;

use erly_app_runtime_blocking::{
    AppRuntimeClient, AppRuntimeClientError, ApplicationKey, PidOrModule,
};

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (AppRuntimeClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

/// A valid `which_applications` reply: empty list.
fn which_apps_reply() -> Term {
    Term::Nil
}

/// A valid `get_all_env` reply: empty proplist.
fn get_all_env_reply() -> Term {
    Term::Nil
}

/// A valid `get_all_key` reply: `undefined` (not loaded).
fn get_all_key_reply() -> Term {
    atom_term("undefined")
}

/// A valid `get_application` reply: `undefined`.
fn get_application_reply() -> Term {
    atom_term("undefined")
}

/// A valid `get_key` reply: `undefined`.
fn get_key_reply() -> Term {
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

/// Behavioural guarantee 2: five sequential calls record five envelopes
/// in order with the correct (module, function) pair.
///
/// Call sequence: which_applications -> get_all_env -> get_all_key ->
///                get_application -> get_key.
#[test]
fn sequential_calls_send_five_envelopes_in_order() {
    let replies = vec![
        which_apps_reply(),
        get_all_env_reply(),
        get_all_key_reply(),
        get_application_reply(),
        get_key_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.which_applications().expect("which_applications");
    live.get_all_env(atom("kernel")).expect("get_all_env");
    live.get_all_key(atom("kernel")).expect("get_all_key");
    live.get_application(PidOrModule::Pid(make_pid()))
        .expect("get_application");
    live.get_key(atom("kernel"), ApplicationKey::Vsn)
        .expect("get_key");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        5,
        "expected 5 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "application");
    assert_eq!(f0, "which_applications");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "application");
    assert_eq!(f1, "get_all_env");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "application");
    assert_eq!(f2, "get_all_key");

    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "application");
    assert_eq!(f3, "get_application");

    let (m4, f4) = extract_call_target(&messages[4]);
    assert_eq!(m4, "application");
    assert_eq!(f4, "get_key");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// Behavioural guarantee 4: a `DecodeKey` error leaves the connection
/// usable. The next call sends a fresh envelope.
#[test]
fn decode_error_connection_remains_usable() {
    // First reply: an integer -- wrong for which_applications (expects list).
    let bad = Term::Integer(999);
    // Second reply: valid which_applications reply.
    let good = which_apps_reply();
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.which_applications();
    assert!(
        matches!(first, Err(AppRuntimeClientError::DecodeKey { .. })),
        "first call should fail with DecodeKey, got {first:?}"
    );

    let second = live.which_applications();
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `get_key` sends the application module (not erlang).
#[test]
fn get_key_sends_application_module() {
    let (mut live, sent) = build_live_with_replies(vec![get_key_reply()]);
    live.get_key(atom("kernel"), ApplicationKey::Vsn)
        .expect("get_key");
    let messages = sent.lock().unwrap();
    let (m, f) = extract_call_target(&messages[0]);
    assert_eq!(m, "application");
    assert_eq!(f, "get_key");
}

/// `get_application` sends the correct function name.
#[test]
fn get_application_sends_correct_function() {
    let (mut live, sent) = build_live_with_replies(vec![get_application_reply()]);
    live.get_application(PidOrModule::Pid(make_pid()))
        .expect("get_application");
    let messages = sent.lock().unwrap();
    let (m, f) = extract_call_target(&messages[0]);
    assert_eq!(m, "application");
    assert_eq!(f, "get_application");
}

/// `peer()` returns the peer info that was passed at construction.
#[test]
fn peer_returns_constructed_peer_info() {
    let (live, _) = build_live_with_replies(vec![]);
    let peer = live.peer();
    assert_eq!(peer.name.as_str(), "target@127.0.0.1");
}

/// `Status::Unknown` -> `AppRuntimeClientError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call
/// envelope, then on the next `poll` emits `DistEvent::Closed`.
/// `Rpc::on_event` handles `Closed` by calling `on_disconnect()`
/// internally, draining pending state; `rpc.poll(pending_id)` then
/// returns `Status::Unknown`, which `drive_pending` surfaces as
/// `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = AppRuntimeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.which_applications();
    assert!(
        matches!(result, Err(AppRuntimeClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}
