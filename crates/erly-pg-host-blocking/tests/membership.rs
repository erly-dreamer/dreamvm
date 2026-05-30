//! Integration tests for the `erly-pg-host-blocking` bridge.
//!
//! These tests verify the thin blocking-runtime bridge: that `PgHost` wires
//! up correctly against a real `erly-node-blocking` `Node` and that the two
//! driver helpers dispatch the right blocking-specific events --
//! `handle_mailbox_event` for mailbox inbound and `handle_node_event` for the
//! `poll()` `NodeEvent` peer-lifecycle stream.
//!
//! Unit-level membership and subscription tests (against `StubSubstrate`,
//! node-agnostic) live in `erly-pg-host-core/tests/`.
//!
//! Coverage:
//! - `join` via the bridge alias adds a local pid to a group.
//! - Monitor-down fires when an exited member's pid is removed from all
//!   groups automatically (real mailbox + real monitor DOWN end-to-end).
//! - A disconnected peer's members are removed via `handle_node_event`
//!   (the `poll()` `NodeEvent` channel, not the mailbox).

use std::net::SocketAddr;
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxEvent, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
    NodeDownReason, NodeEvent, NodeMode, PeerDirection,
};
use erly_pg_host_blocking::{PgHost, handle_mailbox_event, handle_node_event};
use erly_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn group(s: &str) -> Term {
    Term::Atom(atom(s))
}

/// A fabricated remote pid (peer scope process or member) on a foreign node.
fn remote_pid(node: &str, id: u32) -> Pid {
    Pid::new(atom(node), id, 0, 1)
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("pghost_blocking_test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
    }
}

fn test_node() -> Node {
    Node::start_no_epmd(test_node_config()).expect("node starts")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `join` via the bridge type alias adds a local pid to a group and
/// `get_local_members` returns it.
#[test]
fn join_adds_pid_to_group() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, atom("test_scope")).expect("host spawns");

    let pid = node.local_pid();
    pg.join(&mut node, group("workers"), pid.clone())
        .expect("join ok");

    assert_eq!(
        pg.get_local_members(&group("workers")),
        vec![pid],
        "joined pid must appear in get_local_members"
    );
}

/// A member that exits without calling `leave` is removed from all its
/// groups automatically when the monitor-down event is fed through
/// `handle_mailbox_event`.
///
/// End-to-end path: real `Node` monitor -> real `MailboxEvent::MonitorDown`
/// in the host's mailbox -> `handle_mailbox_event` lifts via `From` ->
/// `PgHost::handle_event` clears the pid from every group.
#[test]
fn monitor_down_auto_removes_member_from_all_groups() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, atom("test_scope")).expect("host spawns");

    // Subscribe a mailbox for the member pid so that `node.exit()` goes
    // through the full dispatch path (dispatch_exit_to_local checks
    // is_subscribed; without a subscribed mailbox the exit is silently
    // dropped and the monitor-down is never delivered).
    let pid = node.local_pid();
    let _member_mb = node.subscribe(pid.clone()).expect("subscribe member pid");

    pg.join(&mut node, group("alpha"), pid.clone())
        .expect("join alpha");
    pg.join(&mut node, group("beta"), pid.clone())
        .expect("join beta");

    // Exit the local pid: kills the slot and fires MonitorDown to the
    // host's mailbox.
    node.exit(pid.clone(), Term::Atom(atom("crash")))
        .expect("exit sends");

    // Drain and process events from the host's mailbox.
    while let Ok(Some(event)) = pg.mailbox().try_recv() {
        handle_mailbox_event(&mut pg, &mut node, event).expect("handle ok");
    }

    assert!(
        pg.get_local_members(&group("alpha")).is_empty(),
        "alpha must be empty after monitor-down"
    );
    assert!(
        pg.get_local_members(&group("beta")).is_empty(),
        "beta must be empty after monitor-down"
    );
    assert!(
        pg.which_groups().is_empty(),
        "both emptied groups must be pruned"
    );
}

/// A disconnected peer's contributed members are removed from the overlay when
/// the `NodeEvent::PeerDisconnected` from `Node::poll` is fed through
/// `handle_node_event`.
///
/// This pins the bridge's peer-lifecycle channel: the blocking node delivers
/// peer connect/disconnect on the `Vec<NodeEvent>` returned by `poll`, NOT the
/// mailbox (`MailboxEvent::NodeUp` / `NodeDown` are never emitted), so the
/// overlay-cleanup path runs only via `handle_node_event`. A peer is seeded
/// with members through an inbound `local_data` (which registers it without any
/// outbound send), then a synthesised disconnect drops its contribution.
#[test]
fn peer_disconnect_via_node_event_removes_its_members() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, atom("test_scope")).expect("host spawns");

    let peer = remote_pid("peer@127.0.0.1", 1);
    let member = remote_pid("peer@127.0.0.1", 2);

    // Inbound {local_data, Peer, 1, #{g => [Member]}} registers the peer and
    // its members in the remote overlay (no outbound send on this path).
    let local_data = Term::Tuple(vec![
        Term::Atom(atom("local_data")),
        Term::Pid(peer.clone()),
        Term::SmallInteger(1),
        Term::Map(vec![(
            group("g"),
            Term::List {
                elements: vec![Term::Pid(member.clone())],
                tail: Box::new(Term::Nil),
            },
        )]),
    ]);
    handle_mailbox_event(&mut pg, &mut node, MailboxEvent::Message(local_data))
        .expect("local_data");
    assert_eq!(
        pg.get_members(&group("g")),
        vec![member],
        "peer's member is in the overlay before disconnect"
    );

    // Feed a connect event through the NodeUp arm: with broadcast not enabled
    // it is inert (no discover sent), but it must be handled without error and
    // must not disturb membership.
    handle_node_event(
        &mut pg,
        &mut node,
        NodeEvent::PeerConnected {
            node: NodeName::parse("peer@127.0.0.1").unwrap(),
            direction: PeerDirection::Inbound,
        },
    )
    .expect("peer-connected handled");

    // The peer disconnects: poll() would surface this; feed it through the
    // node-event helper. The peer's contribution must be removed.
    handle_node_event(
        &mut pg,
        &mut node,
        NodeEvent::PeerDisconnected {
            node: NodeName::parse("peer@127.0.0.1").unwrap(),
            reason: NodeDownReason::Closed,
        },
    )
    .expect("peer-disconnected handled");

    assert!(
        pg.get_members(&group("g")).is_empty(),
        "disconnected peer's members must be removed from the overlay"
    );
    assert!(
        pg.peers().is_empty(),
        "the disconnected peer must be dropped from the peer set"
    );
}
