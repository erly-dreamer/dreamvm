//! Tests for `handle_node_event` routing.
//!
//! These tests confirm that `NodeEvent::PeerConnected` and
//! `NodeEvent::PeerDisconnected` route cleanly through
//! `SubstrateEvent::NodeUp` / `SubstrateEvent::NodeDown` without error, and
//! that all other `NodeEvent` variants are silently ignored.
//!
//! Mirrors the blocking sibling's `tests/events.rs` (lines 680-747).

use std::net::SocketAddr;
use std::time::Duration;

use erly_node_tokio::{
    MailboxOverflowPolicy, Node, NodeConfig, NodeDownCause, NodeEvent, NodeMode, PeerDirection,
};
use erly_supervisor_host_tokio::{RestartStrategy, SupervisorHost, handle_node_event};
use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn node_name_helper(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name")
}

async fn test_node_for_node_events() -> (Node, SupervisorHost) {
    let config = NodeConfig {
        name: node_name_helper("nodeevt@127.0.0.1"),
        cookie: "nodeevt_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    };
    let node = Node::new(config).expect("node builds");
    let sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");
    (node, sup)
}

// ---------------------------------------------------------------------------
// handle_node_event: NodeUp / NodeDown routing
//
// The supervisor core ignores NodeUp / NodeDown for its own state machine
// (they are not supervisor-protocol events), but the routing must complete
// without error. These tests confirm:
//   - PeerConnected -> SubstrateEvent::NodeUp -> Ok(()) (core ignores, no panic)
//   - PeerDisconnected -> SubstrateEvent::NodeDown -> Ok(()) (same)
//   - Other NodeEvent variants -> silently ignored -> Ok(())
// ---------------------------------------------------------------------------

/// `handle_node_event` with `PeerConnected` completes with `Ok(())`.
/// Pre-fix: no helper existed; `SubstrateEvent::NodeUp` was unreachable
/// through any tokio drive helper.
#[tokio::test]
async fn handle_node_event_peer_connected_returns_ok() {
    let (node, mut sup) = test_node_for_node_events().await;

    let ev = NodeEvent::PeerConnected {
        node: node_name_helper("some_peer@127.0.0.1"),
        direction: PeerDirection::Outbound,
    };

    let result = handle_node_event(&mut sup, &node, ev).await;
    assert!(
        result.is_ok(),
        "PeerConnected must route to SubstrateEvent::NodeUp without error; got {result:?}"
    );
}

/// `handle_node_event` with `PeerDisconnected` completes with `Ok(())`.
/// Pre-fix: no helper existed; `SubstrateEvent::NodeDown` was unreachable
/// through any tokio drive helper.
#[tokio::test]
async fn handle_node_event_peer_disconnected_returns_ok() {
    let (node, mut sup) = test_node_for_node_events().await;

    let ev = NodeEvent::PeerDisconnected {
        node: node_name_helper("gone_peer@127.0.0.1"),
        reason: NodeDownCause::Closed,
    };

    let result = handle_node_event(&mut sup, &node, ev).await;
    assert!(
        result.is_ok(),
        "PeerDisconnected must route to SubstrateEvent::NodeDown without error; got {result:?}"
    );
}

/// `handle_node_event` with an unrelated `NodeEvent` variant returns `Ok(())`
/// with no side effects: the catch-all arm in `handle_node_event` returns
/// immediately before calling `handle_event`.
#[tokio::test]
async fn handle_node_event_other_variants_are_silently_ignored() {
    let (node, mut sup) = test_node_for_node_events().await;

    // InboundHandshakeFailed is a concrete non-peer-lifecycle variant.
    let ev = NodeEvent::InboundHandshakeFailed {
        peer: Some(node_name_helper("some_peer@127.0.0.1")),
        error: std::sync::Arc::new(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "test-only handshake failure",
        )),
    };

    let result = handle_node_event(&mut sup, &node, ev).await;
    assert!(
        result.is_ok(),
        "non-peer NodeEvent must be silently ignored; got {result:?}"
    );

    // No supervisor events must have been generated.
    let events = sup.take_events();
    assert!(
        events.is_empty(),
        "no supervisor events must fire for an ignored NodeEvent; got {events:?}"
    );
}
