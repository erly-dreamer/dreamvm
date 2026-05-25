//! Unit tests for `NetKernelHost` query classification.
//!
//! Tests verify that `handle_node_events` correctly classifies each
//! `NetKernelQueryKind` variant and ignores non-net_kernel `NodeEvent`s.
//!
//! All tests use constructed `NodeEvent` values; no real node is started.
//!
//! Coverage:
//! - Nodes query is classified as `NetKernelEvent::Nodes`.
//! - GetStatus query is classified as `NetKernelEvent::GetStatus`.
//! - MonitorNodes(true) is classified with enabled=true.
//! - MonitorNodes(false) is classified with enabled=false.
//! - Other query is classified as `NetKernelEvent::Other`.
//! - Non-net_kernel events are skipped.
//! - Multiple events in one batch all classified.

use rizer_node_blocking::{NetKernelQueryKind, NodeDownReason, NodeEvent};
use rizer_symbols::NodeName;

use rizer_net_kernel_host_blocking::{NetKernelEvent, NetKernelHost};

fn peer_name() -> NodeName {
    NodeName::parse("peer@127.0.0.1").expect("valid node name")
}

fn nk_event(kind: NetKernelQueryKind) -> NodeEvent {
    NodeEvent::NetKernelQuery {
        from: peer_name(),
        query: kind,
    }
}

fn non_nk_event() -> NodeEvent {
    NodeEvent::PeerDisconnected {
        node: peer_name(),
        reason: NodeDownReason::Closed,
    }
}

#[test]
fn nodes_query_classified() {
    let host = NetKernelHost::new();
    let events = [nk_event(NetKernelQueryKind::Nodes)];
    let result = host.handle_node_events(&events);
    assert_eq!(result.len(), 1);
    assert!(matches!(result[0], NetKernelEvent::Nodes { .. }));
}

#[test]
fn get_status_query_classified() {
    let host = NetKernelHost::new();
    let events = [nk_event(NetKernelQueryKind::GetStatus)];
    let result = host.handle_node_events(&events);
    assert_eq!(result.len(), 1);
    assert!(matches!(result[0], NetKernelEvent::GetStatus { .. }));
}

#[test]
fn monitor_nodes_enabled_classified() {
    let host = NetKernelHost::new();
    let events = [nk_event(NetKernelQueryKind::MonitorNodes {
        enabled: true,
        options: rizer_etf::Term::Nil,
    })];
    let result = host.handle_node_events(&events);
    assert_eq!(result.len(), 1);
    assert!(matches!(
        result[0],
        NetKernelEvent::MonitorNodes { enabled: true, .. }
    ));
}

#[test]
fn monitor_nodes_disabled_classified() {
    let host = NetKernelHost::new();
    let events = [nk_event(NetKernelQueryKind::MonitorNodes {
        enabled: false,
        options: rizer_etf::Term::Nil,
    })];
    let result = host.handle_node_events(&events);
    assert_eq!(result.len(), 1);
    assert!(matches!(
        result[0],
        NetKernelEvent::MonitorNodes { enabled: false, .. }
    ));
}

#[test]
fn other_query_classified() {
    let host = NetKernelHost::new();
    let events = [nk_event(NetKernelQueryKind::Other(rizer_etf::Term::Nil))];
    let result = host.handle_node_events(&events);
    assert_eq!(result.len(), 1);
    assert!(matches!(result[0], NetKernelEvent::Other { .. }));
}

#[test]
fn non_net_kernel_events_skipped() {
    let host = NetKernelHost::new();
    let events = [non_nk_event(), non_nk_event()];
    let result = host.handle_node_events(&events);
    assert_eq!(result.len(), 0);
}

#[test]
fn mixed_batch_classified_correctly() {
    let host = NetKernelHost::new();
    let events = [
        non_nk_event(),
        nk_event(NetKernelQueryKind::Nodes),
        non_nk_event(),
        nk_event(NetKernelQueryKind::GetStatus),
    ];
    let result = host.handle_node_events(&events);
    assert_eq!(result.len(), 2);
    assert!(matches!(result[0], NetKernelEvent::Nodes { .. }));
    assert!(matches!(result[1], NetKernelEvent::GetStatus { .. }));
}

#[test]
fn empty_events_returns_empty() {
    let host = NetKernelHost::new();
    let result = host.handle_node_events(&[]);
    assert_eq!(result.len(), 0);
}

#[test]
fn default_constructor_works() {
    let _host = NetKernelHost::new();
}

#[test]
fn from_field_is_correct() {
    let host = NetKernelHost::new();
    let events = [nk_event(NetKernelQueryKind::Nodes)];
    let result = host.handle_node_events(&events);
    assert_eq!(result.len(), 1);
    match &result[0] {
        NetKernelEvent::Nodes { from } => {
            assert_eq!(from.as_str(), "peer@127.0.0.1");
        }
        other => panic!("unexpected: {other:?}"),
    }
}
