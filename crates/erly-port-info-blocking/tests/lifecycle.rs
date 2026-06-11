//! Mock-adapter lifecycle tests.
//!
//! Per the scope doc DoD:
//! - A sequence of `ports -> info -> info_item` on one `PortInfoClient`
//!   records three RPC envelopes in order with the correct
//!   (module, function) pair each time (reentrant in sequence).
//! - Dropping `PortInfoClient` does not send any extra envelopes.
//! - After a codec error, the next call still sends a fresh envelope
//!   (connection remains usable).
//! - A `MockAdapter::failing()` adapter surfaces as
//!   `PortInfoClientError::Adapter`.
//! - A channel close after send surfaces as `NodeDown`.

use std::sync::Arc;
use std::sync::Mutex;

use erly_erldist::{DFlags, DistMessage, HandshakeIdentity, HandshakeRole};
use erly_erldist_blocking::ConnectOptions;
use erly_etf::Term;
use erly_otp_harness::mock::{MockAdapter, atom, atom_term, mock_peer_info, mock_rpc, proper_list};
use erly_port_info_blocking::{Item, PortInfoClient, PortInfoClientError};
use erly_symbols::{NodeName, Port};

fn make_port() -> Port {
    Port::new(atom("nonode@nohost"), 1, 1)
}

/// A valid `ports` reply: empty port list.
fn ports_reply() -> Term {
    Term::Nil
}

/// A valid `port_info/1` reply: minimal proplist. A bare `[]` is not a
/// valid `/1` reply (the spec is `[ResultItem] | undefined`), so this
/// returns a real single-entry proplist.
fn port_info_reply() -> Term {
    proper_list(vec![Term::Tuple(vec![
        atom_term("id"),
        Term::SmallInteger(1),
    ])])
}

/// A valid `port_info/2` reply for `id`.
fn port_info_item_reply() -> Term {
    Term::Tuple(vec![atom_term("id"), Term::SmallInteger(1)])
}

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (PortInfoClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = PortInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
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

/// Three sequential calls record three envelopes in order with the correct
/// (module, function) pair (reentrant-in-sequence invariant).
///
/// Call sequence: ports -> info -> info_item.
#[test]
fn sequential_calls_send_three_envelopes_in_order() {
    let port = make_port();
    let replies = vec![ports_reply(), port_info_reply(), port_info_item_reply()];
    let (mut live, sent) = build_live_with_replies(replies);

    live.ports().expect("ports");
    live.info(port.clone()).expect("info");
    live.info_item(port.clone(), Item::Id).expect("info_item");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        3,
        "expected 3 envelopes, got {}",
        messages.len()
    );

    let (m0, f0) = extract_call_target(&messages[0]);
    assert_eq!(m0, "erlang");
    assert_eq!(f0, "ports");

    let (m1, f1) = extract_call_target(&messages[1]);
    assert_eq!(m1, "erlang");
    assert_eq!(f1, "port_info");

    let (m2, f2) = extract_call_target(&messages[2]);
    assert_eq!(m2, "erlang");
    assert_eq!(f2, "port_info");
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// A codec error leaves the connection usable; the next call sends a fresh
/// envelope.
#[test]
fn codec_error_connection_remains_usable() {
    // First reply: a non-list / non-port item in the ports list -> decode error.
    let bad = proper_list(vec![atom_term("not_a_port")]);
    // Second reply: valid empty ports list.
    let good = ports_reply();
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.ports();
    assert!(
        matches!(first, Err(PortInfoClientError::Codec(_))),
        "first call should fail with Codec error, got {first:?}"
    );

    let second = live.ports();
    assert!(second.is_ok(), "second call should succeed, got {second:?}");

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `MockAdapter::failing()` surfaces as `PortInfoClientError::Adapter`.
#[test]
fn send_failure_surfaces_as_adapter_variant() {
    let (adapter, _) = MockAdapter::failing();
    let mut live = PortInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let err = live.ports().unwrap_err();
    assert!(
        matches!(err, PortInfoClientError::Adapter(_)),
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

/// `Status::Unknown` -> `PortInfoClientError::NodeDown` routing path.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = PortInfoClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.ports();
    assert!(
        matches!(result, Err(PortInfoClientError::NodeDown { .. })),
        "expected NodeDown after channel closure, got {result:?}"
    );
}

/// `info` returns `PortDead` when port_info/1 returns `undefined`.
#[test]
fn info_returns_port_dead_on_undefined_reply() {
    let port = make_port();
    // `undefined` reply from port_info/1.
    let (mut live, _) = build_live_with_replies(vec![atom_term("undefined")]);
    let err = live.info(port.clone()).unwrap_err();
    assert!(
        matches!(err, PortInfoClientError::PortDead { .. }),
        "expected PortDead, got {err:?}"
    );
}

/// `info_item` returns `None` when port_info/2 returns `undefined`.
#[test]
fn info_item_returns_none_on_undefined_reply() {
    let port = make_port();
    let (mut live, _) = build_live_with_replies(vec![atom_term("undefined")]);
    let result = live.info_item(port, Item::Id).unwrap();
    assert!(result.is_none(), "expected None for dead port");
}

/// `PortInfoClient::connect` with a `creation == 0` identity returns
/// `Err(PortInfoClientError::ZeroCreation)` before attempting the
/// network handshake (ADR 0022). Revert the early guard in
/// `erly-rpc-blocking::BlockingClient::connect` and this test panics
/// instead of returning the typed error.
#[test]
fn connect_with_zero_creation_returns_typed_error() {
    let local = HandshakeIdentity::new(
        NodeName::parse("erly@127.0.0.1").unwrap(),
        0,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let peer = NodeName::parse("nonexistent@127.0.0.1").unwrap();
    let result = PortInfoClient::connect(&local, &peer, "cookie", &ConnectOptions::default());
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("expected ZeroCreation error, but connect succeeded"),
    };
    assert!(
        matches!(err, PortInfoClientError::ZeroCreation(_)),
        "expected ZeroCreation error, got {err:?}"
    );
}
