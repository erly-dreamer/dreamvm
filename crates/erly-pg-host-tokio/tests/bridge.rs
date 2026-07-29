//! Integration tests for the `erly-pg-host-tokio` thin bridge.
//!
//! Tests prove the bridge wiring end-to-end against a real `Node`, NOT the
//! pure state-machine logic (that is `erly-pg-host-core`'s territory).
//!
//! Coverage:
//! - `handle_mailbox_event` routes an inbound `MailboxEvent::Message` protocol
//!   term (discover + local_data) so `get_members` reflects the remote member.
//! - A monitored local member exits -> the `MonitorDown` delivered via
//!   `handle_mailbox_event` auto-removes it from its groups.
//! - `handle_node_event` with a synthesised `NodeEvent::PeerDisconnected`
//!   drops a previously-discovered peer's members (the tokio-specific seam).
//! - `enable_peer_broadcast` over a real Node registers and returns Ok.

use std::net::SocketAddr;

use erly_etf::Term;
use erly_node_tokio::{
    MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig, NodeDownCause,
    NodeEvent, NodeMode, PeerDirection,
};
use erly_pg_host_tokio::{
    PgHost, PgHostError, enable_peer_broadcast, handle_mailbox_event, handle_node_event,
};
use erly_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn scope() -> Atom {
    Atom::known("test_scope")
}

fn group(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("pghost_tokio_bridge_test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    }
}

fn test_node() -> Node {
    Node::new(test_node_config()).expect("node builds")
}

fn member_opts() -> MailboxOptions {
    MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    }
}

/// A fabricated remote peer scope pid on the given node.
fn peer_pid(node_str: &str, id: u32) -> Pid {
    Pid::new(Atom::known(node_str), id, 0, 1)
}

/// Build the bare `{discover, Peer, 1}` term.
fn discover_term(peer: &Pid) -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("discover")),
        Term::Pid(peer.clone()),
        Term::SmallInteger(1),
    ])
}

/// Build a `{local_data, Peer, 1, #{group => [Member]}}` term (v1 wire shape).
fn local_data_term(peer: &Pid, group_name: &str, member: &Pid) -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("local_data")),
        Term::Pid(peer.clone()),
        Term::SmallInteger(1),
        Term::Map(vec![(
            group(group_name),
            Term::List {
                elements: vec![Term::Pid(member.clone())],
                tail: Box::new(Term::Nil),
            },
        )]),
    ])
}

// ---------------------------------------------------------------------------
// Test 1: handle_mailbox_event routes protocol terms into the host
// ---------------------------------------------------------------------------

/// `handle_mailbox_event` with `Message(discover)` + `Message(local_data)`
/// populates the remote membership view so `get_members` reflects the peer's
/// member. This proves the `Message` -> `SubstrateEvent::Message` wiring path.
#[tokio::test]
async fn handle_mailbox_event_routes_protocol_message_into_host() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        PgHost::with_substrate(&mut sub, scope()).expect("construct ok")
    };

    let peer = peer_pid("peer@h", 100);
    let member = peer_pid("peer@h", 101);

    // Deliver discover: the host registers the peer.
    handle_mailbox_event(
        &mut host,
        &node,
        MailboxEvent::Message(discover_term(&peer)),
    )
    .await
    .expect("discover ok");

    // Deliver local_data: the host populates the remote overlay.
    handle_mailbox_event(
        &mut host,
        &node,
        MailboxEvent::Message(local_data_term(&peer, "workers", &member)),
    )
    .await
    .expect("local_data ok");

    assert_eq!(
        host.get_members(&group("workers")),
        vec![member],
        "remote member must appear in get_members after local_data"
    );
}

// ---------------------------------------------------------------------------
// Test 2: MonitorDown auto-removes a local member
// ---------------------------------------------------------------------------

/// A real local member exits -> the `MonitorDown` delivered to the host's
/// mailbox via `handle_mailbox_event` auto-removes it from its groups. This
/// proves the `MonitorDown` -> `SubstrateEvent::MonitorDown` wiring path and
/// that the substrate guard is acquired correctly after the monitor fires.
#[tokio::test]
async fn handle_mailbox_event_monitor_down_removes_local_member() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        PgHost::with_substrate(&mut sub, scope()).expect("construct ok")
    };

    // Spawn a real local member and join it.
    let (member, _member_mb) = node.spawn_local(member_opts()).await;
    {
        let mut sub = node.substrate().await;
        host.join(&mut sub, group("alpha"), member.clone())
            .expect("join ok");
    }
    assert_eq!(
        host.get_local_members(&group("alpha")),
        vec![member.clone()]
    );

    // Exit the member: fires MonitorDown to the host's mailbox.
    node.exit(member.clone(), Term::Atom(Atom::known("crash")))
        .await
        .expect("exit ok");

    // Drain and process all pending mailbox events.
    loop {
        match host.mailbox().try_recv() {
            Ok(Some(ev)) => {
                handle_mailbox_event(&mut host, &node, ev)
                    .await
                    .expect("handle ok");
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }

    assert!(
        host.get_local_members(&group("alpha")).is_empty(),
        "member must be removed from group after MonitorDown"
    );
}

// ---------------------------------------------------------------------------
// Test 3: handle_node_event PeerDisconnected drops peer members
// ---------------------------------------------------------------------------

/// `handle_node_event` with a synthesised `NodeEvent::PeerDisconnected` drops
/// a previously-discovered peer's members from the remote overlay. This
/// exercises the tokio-specific peer-lifecycle seam: `NodeEvent` -> `NodeDown`
/// -> `handle_peer_disconnected`.
#[tokio::test]
async fn handle_node_event_peer_disconnected_drops_members() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        PgHost::with_substrate(&mut sub, scope()).expect("construct ok")
    };

    let peer = peer_pid("n1@h", 200);
    let member = peer_pid("n1@h", 201);

    // Establish the peer via handle_mailbox_event (discover + local_data).
    handle_mailbox_event(
        &mut host,
        &node,
        MailboxEvent::Message(discover_term(&peer)),
    )
    .await
    .expect("discover ok");
    handle_mailbox_event(
        &mut host,
        &node,
        MailboxEvent::Message(local_data_term(&peer, "workers", &member)),
    )
    .await
    .expect("local_data ok");

    assert_eq!(host.get_members(&group("workers")), vec![member.clone()]);

    // Now synthesise a PeerDisconnected NodeEvent and feed it through
    // handle_node_event -- the tokio-specific path.
    let disconnect = NodeEvent::PeerDisconnected {
        node: NodeName::parse("n1@h").expect("valid node name"),
        reason: NodeDownCause::Closed,
    };
    handle_node_event(&mut host, &node, disconnect)
        .await
        .expect("peer disconnected ok");

    assert!(
        host.get_members(&group("workers")).is_empty(),
        "peer's members must be removed after PeerDisconnected"
    );
    assert!(host.peers().is_empty(), "peer must be removed from peers()");
}

// ---------------------------------------------------------------------------
// Test 4: enable_peer_broadcast registers the host and returns Ok
// ---------------------------------------------------------------------------

/// `enable_peer_broadcast` registers the host under the scope atom on the node
/// and returns `Ok`. This proves the `node.peers()` + `node.substrate()`
/// ordering (peers collected before substrate lock acquired) and that
/// `PgHost::enable_peer_broadcast` succeeds without real peers present.
#[tokio::test]
async fn enable_peer_broadcast_registers_and_returns_ok() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        PgHost::with_substrate(&mut sub, scope()).expect("construct ok")
    };

    let result = enable_peer_broadcast(&mut host, &node).await;
    assert!(
        result.is_ok(),
        "enable_peer_broadcast must succeed: {result:?}"
    );

    // Calling again must fail: the scope name is already registered.
    let second = enable_peer_broadcast(&mut host, &node).await;
    assert!(
        matches!(second, Err(PgHostError::Substrate(_))),
        "second enable_peer_broadcast must fail with Substrate error: {second:?}"
    );
}

// ---------------------------------------------------------------------------
// Test 5a: handle_node_event PeerConnected is robust against a fabricated peer
// ---------------------------------------------------------------------------

/// `handle_node_event` with `NodeEvent::PeerConnected` does not panic when the
/// peer is fabricated (no real dist connection). The bridge wires through to the
/// host without panicking; the outbound discover send either silently drops or
/// surfaces as a `Substrate` error -- both are acceptable outcomes here.
#[tokio::test]
async fn handle_node_event_peer_connected_is_robust_against_fabricated_peer() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        PgHost::with_substrate(&mut sub, scope()).expect("construct ok")
    };

    // Enable broadcast first so NodeUp is not silently ignored.
    enable_peer_broadcast(&mut host, &node)
        .await
        .expect("enable ok");

    let connected = NodeEvent::PeerConnected {
        node: NodeName::parse("newpeer@h").expect("valid node name"),
        direction: PeerDirection::Outbound,
    };
    let result = handle_node_event(&mut host, &node, connected).await;
    match result {
        Ok(()) => {}
        Err(PgHostError::Substrate(_)) => {}
        Err(other) => panic!("unexpected error variant: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Test 5b: handle_node_event PeerConnected is a no-op without broadcast enabled
// ---------------------------------------------------------------------------

/// Without `enable_peer_broadcast`, `NodeUp` is silently ignored by the host
/// state machine. This verifies the bridge's `NodeEvent::PeerConnected` ->
/// `SubstrateEvent::NodeUp` mapping reaches the host without error and that
/// the host does not fabricate a peer entry from thin air -- `host.peers()` is
/// empty after the event because the core only tracks peers discovered via the
/// `discover` handshake.
#[tokio::test]
async fn handle_node_event_peer_connected_without_broadcast_is_noop() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        PgHost::with_substrate(&mut sub, scope()).expect("construct ok")
    };

    // Do NOT call enable_peer_broadcast: NodeUp will be silently ignored.
    let connected = NodeEvent::PeerConnected {
        node: NodeName::parse("newpeer@h").expect("valid node name"),
        direction: PeerDirection::Outbound,
    };
    handle_node_event(&mut host, &node, connected)
        .await
        .expect("NodeUp without broadcast must return Ok");

    assert!(
        host.peers().is_empty(),
        "no peer must be recorded without broadcast enabled"
    );
}
