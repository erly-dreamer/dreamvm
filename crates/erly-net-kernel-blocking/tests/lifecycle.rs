//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - A sequence of `nodename -> get_state -> get_net_ticktime -> allowed`
//!   on one `NetKernelClient` records four RPC envelopes in order with the
//!   correct (module, function) pair each time (reentrant in sequence).
//! - Dropping `NetKernelClient` does not send any extra envelopes.
//! - After a BadRpc decode-path error on any method, the next call still
//!   sends a fresh envelope (connection remains usable).
//! - A `MockAdapter::failing()` adapter surfaces as
//!   `NetKernelClientError::Adapter`.
//! - `MockAdapter::dropping_after_send` surfaces as
//!   `NetKernelClientError::NodeDown` (`Status::Unknown -> NodeDown` path).

use std::sync::Arc;
use std::sync::Mutex;

use erly_erldist::DistMessage;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom_term, mock_peer_info, mock_rpc};

use erly_net_kernel_blocking::{NetKernelClient, NetKernelClientError};

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (NetKernelClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = NetKernelClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

fn build_failing_live() -> (NetKernelClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::failing();
    let live = NetKernelClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// A valid `nodename` reply: a bare atom.
fn nodename_reply() -> Term {
    atom_term("peer@host")
}

/// A valid `get_state` reply: distribution running, static, shortnames.
fn get_state_reply() -> Term {
    Term::Map(vec![
        (atom_term("started"), atom_term("static")),
        (atom_term("name"), atom_term("peer@host")),
        (atom_term("name_type"), atom_term("static")),
        (atom_term("name_domain"), atom_term("shortnames")),
    ])
}

/// A valid `get_net_ticktime` reply: 60 seconds.
fn get_net_ticktime_reply() -> Term {
    Term::SmallInteger(60_u8)
}

/// A valid `allowed` reply: no explicit allow-list.
fn allowed_reply() -> Term {
    Term::Tuple(vec![atom_term("ok"), Term::Nil])
}

fn badrpc_reply() -> Term {
    Term::Tuple(vec![atom_term("badrpc"), atom_term("nodedown")])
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
/// Call sequence: nodename -> get_state -> get_net_ticktime -> allowed.
#[test]
fn sequential_calls_send_four_envelopes_in_order() {
    let replies = vec![
        nodename_reply(),
        get_state_reply(),
        get_net_ticktime_reply(),
        allowed_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    live.nodename().expect("nodename");
    live.get_state().expect("get_state");
    live.get_net_ticktime().expect("get_net_ticktime");
    live.allowed().expect("allowed");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "expected 4 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "net_kernel");
    assert_eq!(f0, "nodename");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "net_kernel");
    assert_eq!(f1, "get_state");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "net_kernel");
    assert_eq!(f2, "get_net_ticktime");

    let (m3, f3) = extract_call_target(&messages[3]);
    assert_eq!(m3, "net_kernel");
    assert_eq!(f3, "allowed");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

fn assert_badrpc_then_success<T: std::fmt::Debug>(
    good_reply: Term,
    mut call: impl FnMut(&mut NetKernelClient<MockAdapter>) -> Result<T, NetKernelClientError>,
) {
    let (mut live, sent) = build_live_with_replies(vec![badrpc_reply(), good_reply]);

    let first = call(&mut live);
    assert!(
        matches!(first, Err(NetKernelClientError::BadRpc { .. })),
        "first call should fail with BadRpc, got {first:?}"
    );

    let second = call(&mut live);
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// A BadRpc decode-path error leaves the connection usable for `nodename`.
#[test]
fn nodename_badrpc_connection_remains_usable() {
    assert_badrpc_then_success(nodename_reply(), NetKernelClient::nodename);
}

/// A BadRpc decode-path error leaves the connection usable for `get_state`.
#[test]
fn get_state_badrpc_connection_remains_usable() {
    assert_badrpc_then_success(get_state_reply(), NetKernelClient::get_state);
}

/// A BadRpc decode-path error leaves the connection usable for `get_net_ticktime`.
#[test]
fn get_net_ticktime_badrpc_connection_remains_usable() {
    assert_badrpc_then_success(get_net_ticktime_reply(), NetKernelClient::get_net_ticktime);
}

/// A BadRpc decode-path error leaves the connection usable for `allowed`.
#[test]
fn allowed_badrpc_connection_remains_usable() {
    assert_badrpc_then_success(allowed_reply(), NetKernelClient::allowed);
}

/// `MockAdapter::failing()` surfaces as `NetKernelClientError::Adapter`.
#[test]
fn send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.nodename().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::Adapter(_)),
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

/// `get_state` send failure also surfaces as `NetKernelClientError::Adapter`.
#[test]
fn get_state_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.get_state().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `get_net_ticktime` send failure also surfaces as `NetKernelClientError::Adapter`.
#[test]
fn get_net_ticktime_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.get_net_ticktime().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `allowed` send failure also surfaces as `NetKernelClientError::Adapter`.
#[test]
fn allowed_send_failure_surfaces_as_adapter_variant() {
    let (mut live, _) = build_failing_live();
    let err = live.allowed().unwrap_err();
    assert!(
        matches!(err, NetKernelClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `Status::Unknown -> NetKernelClientError::NodeDown` routing path.
/// `MockAdapter::dropping_after_send` records the outgoing call
/// envelope, then on the next `poll` emits `DistEvent::Closed`.
/// `Rpc::on_event` handles `Closed` by calling `on_disconnect()`
/// internally, draining pending state; `rpc.poll(pending_id)` then
/// returns `Status::Unknown`, which `drive_pending` surfaces as
/// `NodeDown { call }`.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = NetKernelClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.nodename();
    assert!(
        matches!(result, Err(NetKernelClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}
