//! Unit tests for `PgHost` membership operations and monitor-based
//! departure detection.
//!
//! Tests verify join/leave semantics, query correctness, multi-join
//! (same pid, same group multiple times), and automatic removal of a pid
//! from all groups when its monitor fires.
//!
//! All tests use `Node::start_no_epmd` so no port binding occurs.
//!
//! Coverage:
//! - `join` adds a pid to a group.
//! - `join_many` adds multiple pids in one call.
//! - `join` increments membership (pid in same group twice).
//! - `leave` removes one occurrence; second occurrence remains (OTP 23-29:
//!   both `lists:delete` in OTP 23-28 and `Pids -- [Pid]` in OTP 29 remove
//!   exactly one occurrence per call for a single-pid leave).
//! - `leave` returns `NotJoined` when pid is not a member.
//! - `leave_many` returns `NotJoined` when no pid in list is a member.
//! - `leave_many` returns `Ok` when at least one pid was removed.
//! - `leave_many` with a mixed local/remote pid list returns `PidNotLocal`
//!   without modifying state (two-pass: validate all pids upfront, mutate
//!   only after all pass; mirrors OTP `pg.erl::ensure_local/1` throwing
//!   before any ETS write).
//! - `which_groups` returns only non-empty groups.
//! - `get_local_members` returns empty list for unknown group.
//! - Monitor-down event removes pid from all groups automatically.
//! - Stale `MonitorDown` ref is silently ignored.
//! - `PidNotLocal` on join with a pid from a different node.

use std::net::SocketAddr;
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxEvent, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
    NodeMode,
};
use erly_pg_host_blocking::{PgHost, PgHostError};
use erly_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn scope() -> Atom {
    atom("test_scope")
}

fn group(s: &str) -> Atom {
    atom(s)
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("pghost_test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        spawn_handler: None,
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

fn monitor_down(ref_: Ref) -> MailboxEvent {
    MailboxEvent::MonitorDown {
        ref_,
        target: Term::Nil,
        reason: Term::Atom(atom("normal")),
    }
}

fn stale_ref(node: &mut Node) -> Ref {
    node.local_ref()
}

// ---------------------------------------------------------------------------
// Tests: basic join / which_groups / get_local_members
// ---------------------------------------------------------------------------

#[test]
fn join_adds_pid_to_group() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let pid = node.local_pid();
    pg.join(&mut node, group("workers"), pid.clone())
        .expect("join ok");

    assert_eq!(pg.get_local_members(&group("workers")), vec![pid]);
}

#[test]
fn which_groups_lists_non_empty_groups() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let pid1 = node.local_pid();
    let pid2 = node.local_pid();
    pg.join(&mut node, group("alpha"), pid1).expect("join ok");
    pg.join(&mut node, group("beta"), pid2).expect("join ok");

    let mut groups = pg.which_groups();
    groups.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    assert_eq!(groups, vec![atom("alpha"), atom("beta")]);
}

#[test]
fn get_local_members_returns_empty_for_unknown_group() {
    let mut node = test_node();
    let pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");
    assert!(pg.get_local_members(&group("no_such_group")).is_empty());
}

#[test]
fn get_members_matches_get_local_members() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let pid = node.local_pid();
    pg.join(&mut node, group("workers"), pid).expect("join ok");

    assert_eq!(
        pg.get_members(&group("workers")),
        pg.get_local_members(&group("workers"))
    );
}

// ---------------------------------------------------------------------------
// Tests: multi-join (same pid, same group multiple times)
// ---------------------------------------------------------------------------

#[test]
fn multi_join_increments_membership() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let pid = node.local_pid();
    pg.join(&mut node, group("workers"), pid.clone())
        .expect("first join ok");
    pg.join(&mut node, group("workers"), pid.clone())
        .expect("second join ok");

    let members = pg.get_local_members(&group("workers"));
    // Both occurrences preserved per OTP semantics.
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|p| p == &pid));
}

// ---------------------------------------------------------------------------
// Tests: leave
// ---------------------------------------------------------------------------

#[test]
fn leave_removes_one_occurrence() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let pid = node.local_pid();
    pg.join(&mut node, group("workers"), pid.clone())
        .expect("first join ok");
    pg.join(&mut node, group("workers"), pid.clone())
        .expect("second join ok");

    pg.leave(&mut node, &group("workers"), &pid)
        .expect("leave ok");

    // One occurrence remains.
    let members = pg.get_local_members(&group("workers"));
    assert_eq!(members.len(), 1);
    assert_eq!(members[0], pid);
}

#[test]
fn leave_final_occurrence_removes_group() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let pid = node.local_pid();
    pg.join(&mut node, group("workers"), pid.clone())
        .expect("join ok");
    pg.leave(&mut node, &group("workers"), &pid)
        .expect("leave ok");

    assert!(pg.which_groups().is_empty());
    assert!(pg.get_local_members(&group("workers")).is_empty());
}

#[test]
fn leave_not_joined_error() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let pid = node.local_pid();
    let result = pg.leave(&mut node, &group("workers"), &pid);
    assert!(
        matches!(result, Err(PgHostError::NotJoined { .. })),
        "expected NotJoined, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests: join_many / leave_many
// ---------------------------------------------------------------------------

#[test]
fn join_many_adds_all_pids() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let p1 = node.local_pid();
    let p2 = node.local_pid();
    let p3 = node.local_pid();

    pg.join_many(
        &mut node,
        group("workers"),
        vec![p1.clone(), p2.clone(), p3.clone()],
    )
    .expect("join_many ok");

    let members = pg.get_local_members(&group("workers"));
    assert_eq!(members.len(), 3);
    assert!(members.contains(&p1));
    assert!(members.contains(&p2));
    assert!(members.contains(&p3));
}

#[test]
fn leave_many_returns_not_joined_when_all_absent() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let p1 = node.local_pid();
    let p2 = node.local_pid();

    let result = pg.leave_many(&mut node, &group("workers"), &[p1, p2]);
    assert!(
        matches!(result, Err(PgHostError::NotJoined { .. })),
        "expected NotJoined, got {result:?}"
    );
}

#[test]
fn leave_many_returns_ok_when_at_least_one_removed() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let p1 = node.local_pid();
    let p2 = node.local_pid();

    pg.join(&mut node, group("workers"), p1.clone())
        .expect("join ok");

    // p2 is not a member, but p1 is -- should return Ok.
    let result = pg.leave_many(&mut node, &group("workers"), &[p1, p2]);
    assert!(result.is_ok(), "expected Ok, got {result:?}");
}

#[test]
fn leave_many_mixed_local_remote_is_atomic() {
    // A leave_many call with a local pid followed by a remote pid must
    // return PidNotLocal and leave state completely unchanged.
    //
    // OTP's pg:leave/3 calls ensure_local/1 on the entire pid list before
    // any ETS write (pg.erl:260-261). We must validate all pids upfront
    // before mutating any group state.
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let local_pid = node.local_pid();
    pg.join(&mut node, group("workers"), local_pid.clone())
        .expect("join ok");

    // Fabricate a remote pid that will fail ensure_local.
    let remote_pid = Pid::new(atom("other@127.0.0.1"), 42, 0, 1);

    let result = pg.leave_many(
        &mut node,
        &group("workers"),
        &[local_pid.clone(), remote_pid],
    );
    assert!(
        matches!(result, Err(PgHostError::PidNotLocal)),
        "expected PidNotLocal, got {result:?}"
    );

    // State must be completely unchanged: local_pid is still a member.
    let members = pg.get_local_members(&group("workers"));
    assert_eq!(
        members,
        vec![local_pid],
        "local pid must not have been removed before remote pid validation"
    );
}

// ---------------------------------------------------------------------------
// Tests: monitor-based automatic departure
// ---------------------------------------------------------------------------

#[test]
fn monitor_down_removes_pid_from_all_groups() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    // Allocate a pid and subscribe a mailbox for it so that node.exit()
    // goes through the full dispatch path (dispatch_exit_to_local checks
    // is_subscribed; without a mailbox the exit is silently dropped).
    let pid = node.local_pid();
    let _member_mb = node.subscribe(pid.clone()).expect("subscribe member pid");

    pg.join(&mut node, group("alpha"), pid.clone())
        .expect("join alpha");
    pg.join(&mut node, group("beta"), pid.clone())
        .expect("join beta");

    // Exit the local pid: kills the slot and fires MonitorDown to PgHost's mailbox.
    node.exit(pid.clone(), Term::Atom(atom("crash")))
        .expect("exit sends");

    // Drain and process events from PgHost's mailbox.
    while let Ok(Some(event)) = pg.mailbox().try_recv() {
        pg.handle_mailbox_event(event).expect("handle ok");
    }

    // After MonitorDown, pid is removed from both groups.
    assert!(
        pg.get_local_members(&group("alpha")).is_empty(),
        "alpha should be empty after monitor-down"
    );
    assert!(
        pg.get_local_members(&group("beta")).is_empty(),
        "beta should be empty after monitor-down"
    );
    assert!(pg.which_groups().is_empty());
}

#[test]
fn stale_monitor_down_ref_is_silently_ignored() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    let stale = stale_ref(&mut node);
    let event = monitor_down(stale);
    // Should not panic or return an error.
    pg.handle_mailbox_event(event)
        .expect("stale monitor down ignored");
}

// ---------------------------------------------------------------------------
// Tests: PidNotLocal enforcement
// ---------------------------------------------------------------------------

#[test]
fn join_rejects_non_local_pid() {
    let mut node = test_node();
    let mut pg = PgHost::with_substrate(&mut node, scope()).expect("host spawns");

    // Fabricate a pid with a different node name.
    let remote_node = atom("other@127.0.0.1");
    let remote_pid = Pid::new(remote_node, 42, 0, 1);

    let result = pg.join(&mut node, group("workers"), remote_pid);
    assert!(
        matches!(result, Err(PgHostError::PidNotLocal)),
        "expected PidNotLocal, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests: scope name accessor
// ---------------------------------------------------------------------------

#[test]
fn scope_name_accessor() {
    let mut node = test_node();
    let pg = PgHost::with_substrate(&mut node, atom("my_scope")).expect("host spawns");
    assert_eq!(pg.scope().as_str(), "my_scope");
}
