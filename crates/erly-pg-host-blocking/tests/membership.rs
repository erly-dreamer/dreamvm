//! Integration tests for the `erly-pg-host-blocking` bridge.
//!
//! These tests verify the thin blocking-runtime bridge: that `PgHost` wires
//! up correctly against a real `erly-node-blocking` `Node` and that
//! `handle_mailbox_event` correctly dispatches blocking-specific
//! `MailboxEvent` types (including monitor-down driven member removal).
//!
//! Unit-level membership and subscription tests (against `StubSubstrate`,
//! node-agnostic) live in `erly-pg-host-core/tests/`.
//!
//! Coverage:
//! - `join` via the bridge alias adds a local pid to a group.
//! - Monitor-down fires when an exited member's pid is removed from all
//!   groups automatically (real mailbox + real monitor DOWN end-to-end).

use std::net::SocketAddr;
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_pg_host_blocking::{PgHost, handle_mailbox_event};
use erly_symbols::{Atom, NodeName};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn group(s: &str) -> Term {
    Term::Atom(atom(s))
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
