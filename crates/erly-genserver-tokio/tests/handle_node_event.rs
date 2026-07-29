//! Tests for `erly-genserver-tokio::handle_node_event`.
//!
//! Verifies that peer lifecycle `NodeEvent`s are correctly mapped to
//! `handle_info` calls with OTP-style `{nodeup, NodeName}` /
//! `{nodedown, NodeName}` terms, and that other `NodeEvent` variants are
//! silently ignored.
//!
//! Uses synthetic `NodeEvent` values (their fields are public named-field
//! variants) so no live TCP connection is needed.

use std::net::SocketAddr;

use erly_etf::Term;
use erly_genserver_core::ApplyResult;
use erly_genserver_tokio::{
    AsyncGenServer, CallReply, CastReply, InfoReply, SysReply, handle_node_event,
};
use erly_node_tokio::{
    GenCallEnvelope, MailboxOverflowPolicy, Node, NodeConfig, NodeDownCause, NodeEvent, NodeMode,
    PeerDirection, SystemMessage,
};
use erly_symbols::{Atom, NodeName};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn term_atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn peer_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name")
}

fn test_node() -> Node {
    Node::new(NodeConfig {
        name: NodeName::parse("testgne@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    })
    .expect("node builds")
}

// ---------------------------------------------------------------------------
// RecordingServer: captures all handle_info calls.
// ---------------------------------------------------------------------------

struct RecordingServer;

#[derive(Default)]
struct RecordingState {
    info_msgs: Vec<Term>,
}

impl AsyncGenServer for RecordingServer {
    type State = RecordingState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(RecordingState::default())
    }

    async fn handle_call(state: Self::State, _env: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: term_atom("ok"),
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(mut state: Self::State, msg: Term) -> InfoReply<Self::State> {
        state.info_msgs.push(msg);
        InfoReply::Continue { state }
    }

    async fn handle_sys(state: Self::State, _msg: SystemMessage) -> SysReply<Self::State> {
        SysReply::Ignore { state }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `PeerConnected` -> `handle_info({nodeup, NodeName})`.
///
/// Mirrors `erly-genserver-blocking::handle_node_event` tests and the OTP
/// gen_server pattern of synthesising `{nodeup, Node}` for `SubstrateEvent::NodeUp`.
#[tokio::test]
async fn peer_connected_dispatches_nodeup() {
    let node = test_node();
    let state = RecordingState::default();

    let event = NodeEvent::PeerConnected {
        node: peer_name("peer@127.0.0.1"),
        direction: PeerDirection::Outbound,
    };

    let result = handle_node_event::<RecordingServer>(&node, state, event).await;
    let state = match result {
        ApplyResult::Continue(s) => s,
        ApplyResult::ContinueTimeout { .. } => panic!("expected Continue, got ContinueTimeout"),
        ApplyResult::Hibernate(_) => panic!("expected Continue, got Hibernate"),
        ApplyResult::Stop { .. } => panic!("expected Continue"),
        // NodeUp routes to handle_info -> InfoReply, which never carries a
        // gen_call envelope; this arm is unreachable in practice.
        ApplyResult::StopWithReply { .. } => panic!("unexpected StopWithReply"),
    };

    assert_eq!(state.info_msgs.len(), 1, "one handle_info call expected");
    let nodeup_node_name = peer_name("peer@127.0.0.1");
    let expected = Term::Tuple(vec![
        term_atom("nodeup"),
        Term::Atom(Atom::from_utf8(nodeup_node_name.as_str().as_bytes()).expect("valid atom")),
    ]);
    assert_eq!(
        state.info_msgs[0], expected,
        "PeerConnected must dispatch {{nodeup, NodeName}}"
    );
}

/// `PeerDisconnected` -> `handle_info({nodedown, NodeName})`.
///
/// The NodeDownCause is lowered to its OTP nodedown_reason atom; the
/// info message is `{nodedown, NodeName}` (matching SubstrateEvent::NodeDown
/// dispatch, which carries the full reason but classify routes it as
/// `{nodedown, NodeName}` to handle_info per OTP gen_server semantics).
#[tokio::test]
async fn peer_disconnected_dispatches_nodedown() {
    let node = test_node();
    let state = RecordingState::default();

    let event = NodeEvent::PeerDisconnected {
        node: peer_name("peer@127.0.0.1"),
        reason: NodeDownCause::Closed,
    };

    let result = handle_node_event::<RecordingServer>(&node, state, event).await;
    let state = match result {
        ApplyResult::Continue(s) => s,
        ApplyResult::ContinueTimeout { .. } => panic!("expected Continue, got ContinueTimeout"),
        ApplyResult::Hibernate(_) => panic!("expected Continue, got Hibernate"),
        ApplyResult::Stop { .. } => panic!("expected Continue"),
        // NodeDown routes to handle_info -> InfoReply, which never carries a
        // gen_call envelope; this arm is unreachable in practice.
        ApplyResult::StopWithReply { .. } => panic!("unexpected StopWithReply"),
    };

    assert_eq!(state.info_msgs.len(), 1, "one handle_info call expected");
    // SubstrateEvent::NodeDown dispatches as {nodedown, NodeName} to handle_info.
    let nodedown_node_name = peer_name("peer@127.0.0.1");
    let expected = Term::Tuple(vec![
        term_atom("nodedown"),
        Term::Atom(Atom::from_utf8(nodedown_node_name.as_str().as_bytes()).expect("valid atom")),
    ]);
    assert_eq!(
        state.info_msgs[0], expected,
        "PeerDisconnected must dispatch {{nodedown, NodeName}}"
    );
}

/// Other `NodeEvent` variants (SpawnRequest, InboundHandshakeFailed) are
/// silently ignored -- `handle_info` is NOT called.
#[tokio::test]
async fn other_node_events_silently_ignored() {
    let node = test_node();
    let state = RecordingState::default();

    // InboundHandshakeFailed: no handle_info call.
    let event = NodeEvent::InboundHandshakeFailed {
        peer: None,
        error: std::sync::Arc::new(std::io::Error::other("test")),
    };

    let result = handle_node_event::<RecordingServer>(&node, state, event).await;
    let state = match result {
        ApplyResult::Continue(s) => s,
        ApplyResult::ContinueTimeout { .. } => panic!("expected Continue, got ContinueTimeout"),
        ApplyResult::Hibernate(_) => panic!("expected Continue, got Hibernate"),
        ApplyResult::Stop { .. } => panic!("expected Continue"),
        // Non-peer events return Continue immediately; this arm is unreachable.
        ApplyResult::StopWithReply { .. } => panic!("unexpected StopWithReply"),
    };
    assert!(
        state.info_msgs.is_empty(),
        "InboundHandshakeFailed must not dispatch to handle_info"
    );
}
