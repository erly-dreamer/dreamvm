//! Unit tests for `PgHost` membership operations (tokio variant).
//!
//! Tests verify join/leave semantics, query correctness, multi-join,
//! and automatic removal of a pid when its monitor fires.
//!
//! All tests use `Node::new` so no port binding occurs.
//!
//! Coverage:
//! - `join` adds a pid to a group.
//! - `join_many` adds multiple pids in one call.
//! - `join` increments membership (same pid, same group, twice).
//! - `leave` removes one occurrence; second occurrence remains.
//! - `leave` returns `NotJoined` when pid is not a member.
//! - `leave_many` returns `NotJoined` when no pid in list is a member.
//! - `leave_many` returns `Ok` when at least one pid was removed.
//! - `which_groups` returns only non-empty groups.
//! - `get_local_members` returns empty list for unknown group.
//! - Monitor-down event removes pid from all groups automatically.
//! - Stale `MonitorDown` ref is silently ignored.
//! - `PidNotLocal` on join with a pid from a different node.
//! - `join_many` is atomic: non-local pid in list leaves no members added.
//! - `leave_many` is atomic: non-local pid in list leaves no members removed.
//! - Tuple term as group key (OTP `group() :: term()`).
//! - `monitor_scope` returns the current membership snapshot.
//! - `monitor_scope` notifies subscribers on join and leave.
//! - `monitor` (group) notifies only for its own group.
//! - `join_many` produces a single notification with the full add set.
//! - Monitor-down fires `leave` notifications to subscribers.
//! - `demonitor` stops notifications and returns `true`/`false`.

use std::net::SocketAddr;

use erly_etf::Term;
use erly_node_tokio::{MailboxEvent, MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_pg_host_tokio::{PgHost, PgHostError};
use erly_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn scope() -> Atom {
    atom("test_scope")
}

/// Construct an atom-typed group key. OTP `group() :: term()`; atom is
/// the common case but not the only one.
fn group(s: &str) -> Term {
    Term::Atom(atom(s))
}

/// Construct a tuple-typed group key, e.g. `{node, Role}`.
fn tuple_group(tag: &str, role: &str) -> Term {
    Term::Tuple(vec![Term::Atom(atom(tag)), Term::Atom(atom(role))])
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("pghost_tokio_test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        spawn_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
    }
}

fn test_node() -> Node {
    Node::new(test_node_config()).expect("node builds")
}

fn member_opts() -> erly_node_tokio::MailboxOptions {
    erly_node_tokio::MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: false,
    }
}

// ---------------------------------------------------------------------------
// Tests: basic join / which_groups / get_local_members
// ---------------------------------------------------------------------------

#[tokio::test]
async fn join_adds_pid_to_group() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (pid, _mb) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("workers"), pid.clone())
        .await
        .expect("join ok");

    assert_eq!(pg.get_local_members(&group("workers")), vec![pid]);
}

#[tokio::test]
async fn which_groups_lists_non_empty_groups() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (p1, _mb1) = node.spawn_local(member_opts()).await;
    let (p2, _mb2) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("alpha"), p1)
        .await
        .expect("join alpha");
    pg.join(&node, group("beta"), p2).await.expect("join beta");

    let mut groups = pg.which_groups();
    groups.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    assert_eq!(groups, vec![group("alpha"), group("beta")]);
}

#[tokio::test]
async fn get_local_members_returns_empty_for_unknown_group() {
    let node = test_node();
    let pg = PgHost::with_node(&node, scope()).await;
    assert!(pg.get_local_members(&group("no_such_group")).is_empty());
}

#[tokio::test]
async fn get_members_matches_get_local_members() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (pid, _mb) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("workers"), pid)
        .await
        .expect("join ok");

    assert_eq!(
        pg.get_members(&group("workers")),
        pg.get_local_members(&group("workers"))
    );
}

// ---------------------------------------------------------------------------
// Tests: multi-join
// ---------------------------------------------------------------------------

#[tokio::test]
async fn multi_join_increments_membership() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (pid, _mb) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("workers"), pid.clone())
        .await
        .expect("first join ok");
    pg.join(&node, group("workers"), pid.clone())
        .await
        .expect("second join ok");

    let members = pg.get_local_members(&group("workers"));
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|p| p == &pid));
}

// ---------------------------------------------------------------------------
// Tests: leave
// ---------------------------------------------------------------------------

#[tokio::test]
async fn leave_removes_one_occurrence() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (pid, _mb) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("workers"), pid.clone())
        .await
        .expect("first join ok");
    pg.join(&node, group("workers"), pid.clone())
        .await
        .expect("second join ok");

    pg.leave(&node, &group("workers"), &pid)
        .await
        .expect("leave ok");

    let members = pg.get_local_members(&group("workers"));
    assert_eq!(members.len(), 1);
    assert_eq!(members[0], pid);
}

#[tokio::test]
async fn leave_final_occurrence_removes_group() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (pid, _mb) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("workers"), pid.clone())
        .await
        .expect("join ok");
    pg.leave(&node, &group("workers"), &pid)
        .await
        .expect("leave ok");

    assert!(pg.which_groups().is_empty());
    assert!(pg.get_local_members(&group("workers")).is_empty());
}

#[tokio::test]
async fn leave_not_joined_error() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (pid, _mb) = node.spawn_local(member_opts()).await;
    let result = pg.leave(&node, &group("workers"), &pid).await;
    assert!(
        matches!(result, Err(PgHostError::NotJoined { .. })),
        "expected NotJoined, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests: join_many / leave_many
// ---------------------------------------------------------------------------

#[tokio::test]
async fn join_many_adds_all_pids() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (p1, _mb1) = node.spawn_local(member_opts()).await;
    let (p2, _mb2) = node.spawn_local(member_opts()).await;
    let (p3, _mb3) = node.spawn_local(member_opts()).await;

    pg.join_many(
        &node,
        group("workers"),
        vec![p1.clone(), p2.clone(), p3.clone()],
    )
    .await
    .expect("join_many ok");

    let members = pg.get_local_members(&group("workers"));
    assert_eq!(members.len(), 3);
    assert!(members.contains(&p1));
    assert!(members.contains(&p2));
    assert!(members.contains(&p3));
}

#[tokio::test]
async fn leave_many_returns_not_joined_when_all_absent() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (p1, _mb1) = node.spawn_local(member_opts()).await;
    let (p2, _mb2) = node.spawn_local(member_opts()).await;

    let result = pg.leave_many(&node, &group("workers"), &[p1, p2]).await;
    assert!(
        matches!(result, Err(PgHostError::NotJoined { .. })),
        "expected NotJoined, got {result:?}"
    );
}

#[tokio::test]
async fn leave_many_returns_ok_when_at_least_one_removed() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (p1, _mb1) = node.spawn_local(member_opts()).await;
    let (p2, _mb2) = node.spawn_local(member_opts()).await;

    pg.join(&node, group("workers"), p1.clone())
        .await
        .expect("join ok");

    let result = pg.leave_many(&node, &group("workers"), &[p1, p2]).await;
    assert!(result.is_ok(), "expected Ok, got {result:?}");
}

// ---------------------------------------------------------------------------
// Tests: join_many / leave_many atomicity (OTP pg.erl ensure_local)
// ---------------------------------------------------------------------------

/// `join_many` must be atomic: a non-local pid anywhere in the list must
/// leave the group unchanged (no pids added). Mirrors OTP `pg:join/3`
/// which calls `ensure_local(PidOrPids)` before any state mutation
/// (`pg.erl::join/3` lines 236-241, `ensure_local/1` lines 660-672).
#[tokio::test]
async fn join_many_is_atomic_on_non_local_pid() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (p_local, _mb) = node.spawn_local(member_opts()).await;
    let remote_pid = Pid::new(atom("other@127.0.0.1"), 99, 0, 1);

    // Local pid first, non-local second -- the non-local must prevent any add.
    let result = pg
        .join_many(&node, group("workers"), vec![p_local.clone(), remote_pid])
        .await;

    assert!(
        matches!(result, Err(PgHostError::PidNotLocal)),
        "expected PidNotLocal, got {result:?}"
    );
    // No partial state: the local pid must NOT have been added.
    assert!(
        pg.get_local_members(&group("workers")).is_empty(),
        "join_many must not add any pids when validation fails"
    );
}

/// `leave_many` must be atomic: a non-local pid anywhere in the list must
/// leave the group unchanged (no pids removed). Mirrors OTP `pg:leave/3`
/// which calls `ensure_local(PidOrPids)` before any state mutation
/// (`pg.erl::leave/3` lines 259-268, `ensure_local/1` lines 660-672).
#[tokio::test]
async fn leave_many_is_atomic_on_non_local_pid() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (p_local, _mb) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("workers"), p_local.clone())
        .await
        .expect("join ok");

    let remote_pid = Pid::new(atom("other@127.0.0.1"), 99, 0, 1);

    // Local pid first (which is a member), non-local second -- the
    // non-local must prevent any removal.
    let result = pg
        .leave_many(&node, &group("workers"), &[p_local.clone(), remote_pid])
        .await;

    assert!(
        matches!(result, Err(PgHostError::PidNotLocal)),
        "expected PidNotLocal, got {result:?}"
    );
    // No partial state: the local pid must still be a member.
    assert_eq!(
        pg.get_local_members(&group("workers")),
        vec![p_local],
        "leave_many must not remove any pids when validation fails"
    );
}

// ---------------------------------------------------------------------------
// Tests: tuple group key (OTP group() :: term())
// ---------------------------------------------------------------------------

/// OTP defines `group() :: term()` (pg.erl:168). Tuple group keys are a
/// common idiom, e.g. `{node, Role}`. Verify that non-atom term keys work
/// correctly as HashMap keys throughout the API.
#[tokio::test]
async fn tuple_term_as_group_key() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (pid, _mb) = node.spawn_local(member_opts()).await;
    let key = tuple_group("node", "primary");

    pg.join(&node, key.clone(), pid.clone())
        .await
        .expect("join with tuple key ok");

    assert_eq!(pg.get_local_members(&key), vec![pid.clone()]);
    assert_eq!(pg.which_groups(), vec![key.clone()]);

    pg.leave(&node, &key, &pid).await.expect("leave ok");
    assert!(pg.get_local_members(&key).is_empty());
    assert!(pg.which_groups().is_empty());
}

// ---------------------------------------------------------------------------
// Tests: monitor-based automatic departure
// ---------------------------------------------------------------------------

#[tokio::test]
async fn monitor_down_removes_pid_from_all_groups() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    // Allocate a member pid with a mailbox so node.exit() goes through
    // the full dispatch path (is_subscribed check).
    let (pid, _member_mb) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("alpha"), pid.clone())
        .await
        .expect("join alpha");
    pg.join(&node, group("beta"), pid.clone())
        .await
        .expect("join beta");

    // Exit the member pid: fires MonitorDown to PgHost's mailbox.
    node.exit(pid.clone(), Term::Atom(atom("crash")))
        .await
        .expect("exit sends");

    // Drain and process events.
    while let Ok(Some(event)) = pg.mailbox().try_recv() {
        pg.handle_mailbox_event(event, &node)
            .await
            .expect("handle ok");
    }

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

#[tokio::test]
async fn stale_monitor_down_ref_is_silently_ignored() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let stale = node.local_ref().await;
    let (dummy_pid, _mb) = node.spawn_local(member_opts()).await;
    let event = MailboxEvent::MonitorDown {
        ref_: stale,
        target: Term::Pid(dummy_pid),
        reason: Term::Atom(atom("normal")),
    };
    pg.handle_mailbox_event(event, &node)
        .await
        .expect("stale ref ignored");
}

// ---------------------------------------------------------------------------
// Tests: PidNotLocal enforcement
// ---------------------------------------------------------------------------

#[tokio::test]
async fn join_rejects_non_local_pid() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let remote_node = atom("other@127.0.0.1");
    let remote_pid = Pid::new(remote_node, 42, 0, 1);

    let result = pg.join(&node, group("workers"), remote_pid).await;
    assert!(
        matches!(result, Err(PgHostError::PidNotLocal)),
        "expected PidNotLocal, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests: scope name accessor
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scope_name_accessor() {
    let node = test_node();
    let pg = PgHost::with_node(&node, atom("my_scope")).await;
    assert_eq!(pg.scope().as_str(), "my_scope");
}

// ---------------------------------------------------------------------------
// Tests: monitor_scope / monitor / demonitor subscription API (OTP 25.1+)
// ---------------------------------------------------------------------------

/// Decode a `{Ref, join|leave, Group, [Pid...]}` notification term into its
/// parts, asserting the shape OTP `pg.erl::notify/5` produces.
fn decode_notification(term: &Term) -> (erly_symbols::Ref, String, Term, Vec<Pid>) {
    let elems = match term {
        Term::Tuple(elems) => elems,
        other => panic!("expected 4-tuple notification, got {other:?}"),
    };
    assert_eq!(elems.len(), 4, "notification must be a 4-tuple: {elems:?}");
    let ref_ = match &elems[0] {
        Term::Reference(r) => r.clone(),
        other => panic!("element 0 must be a Reference, got {other:?}"),
    };
    let action = match &elems[1] {
        Term::Atom(a) => a.as_str().to_string(),
        other => panic!("element 1 must be an Atom, got {other:?}"),
    };
    let group = elems[2].clone();
    let pids = match &elems[3] {
        Term::Nil => vec![],
        Term::List { elements, tail } => {
            assert_eq!(**tail, Term::Nil, "pid list must be proper");
            elements
                .iter()
                .map(|e| match e {
                    Term::Pid(p) => p.clone(),
                    other => panic!("pid list element must be a Pid, got {other:?}"),
                })
                .collect()
        }
        other => panic!("element 3 must be a list, got {other:?}"),
    };
    (ref_, action, group, pids)
}

/// Drain the next `Message` event off a mailbox, asserting one is present.
fn next_notification(mb: &mut erly_node_tokio::AsyncMailbox) -> Term {
    match mb.try_recv() {
        Ok(Some(MailboxEvent::Message(term))) => term,
        other => panic!("expected a Message notification, got {other:?}"),
    }
}

#[tokio::test]
async fn monitor_scope_returns_current_snapshot() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (p1, _m1) = node.spawn_local(member_opts()).await;
    let (p2, _m2) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("alpha"), p1.clone())
        .await
        .expect("join alpha");
    pg.join(&node, group("beta"), p2.clone())
        .await
        .expect("join beta");

    let (sub_pid, _sub_mb) = node.spawn_local(member_opts()).await;
    let (_ref, snapshot) = pg.monitor_scope(&node, sub_pid).await;

    let mut snapshot = snapshot;
    snapshot.sort_by(|a, b| format!("{:?}", a.0).cmp(&format!("{:?}", b.0)));
    assert_eq!(
        snapshot,
        vec![(group("alpha"), vec![p1]), (group("beta"), vec![p2]),]
    );
}

#[tokio::test]
async fn monitor_scope_notifies_on_join_and_leave() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (sub_pid, mut sub_mb) = node.spawn_local(member_opts()).await;
    let (ref_, snapshot) = pg.monitor_scope(&node, sub_pid).await;
    assert!(snapshot.is_empty(), "empty scope snapshot");

    let (member, _m) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("workers"), member.clone())
        .await
        .expect("join");

    let (got_ref, action, got_group, pids) = decode_notification(&next_notification(&mut sub_mb));
    assert_eq!(got_ref, ref_);
    assert_eq!(action, "join");
    assert_eq!(got_group, group("workers"));
    assert_eq!(pids, vec![member.clone()]);

    pg.leave(&node, &group("workers"), &member)
        .await
        .expect("leave");

    let (got_ref, action, got_group, pids) = decode_notification(&next_notification(&mut sub_mb));
    assert_eq!(got_ref, ref_);
    assert_eq!(action, "leave");
    assert_eq!(got_group, group("workers"));
    assert_eq!(pids, vec![member]);
}

#[tokio::test]
async fn monitor_group_only_notifies_for_its_group() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (member_a, _ma) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("alpha"), member_a.clone())
        .await
        .expect("seed alpha");

    let (sub_pid, mut sub_mb) = node.spawn_local(member_opts()).await;
    let (ref_, members) = pg.monitor(&node, group("alpha"), sub_pid).await;
    assert_eq!(members, vec![member_a], "monitor returns current members");

    // A join on a DIFFERENT group must not notify this group subscriber.
    let (member_b, _mb) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("beta"), member_b)
        .await
        .expect("join beta");
    assert!(
        matches!(sub_mb.try_recv(), Ok(None)),
        "group subscriber must not see other-group changes"
    );

    // A join on the watched group DOES notify.
    let (member_a2, _ma2) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("alpha"), member_a2.clone())
        .await
        .expect("join alpha 2");
    let (got_ref, action, got_group, pids) = decode_notification(&next_notification(&mut sub_mb));
    assert_eq!(got_ref, ref_);
    assert_eq!(action, "join");
    assert_eq!(got_group, group("alpha"));
    assert_eq!(pids, vec![member_a2]);
}

#[tokio::test]
async fn join_many_notifies_with_full_add_set() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (sub_pid, mut sub_mb) = node.spawn_local(member_opts()).await;
    let (ref_, _snap) = pg.monitor_scope(&node, sub_pid).await;

    let (p1, _m1) = node.spawn_local(member_opts()).await;
    let (p2, _m2) = node.spawn_local(member_opts()).await;
    pg.join_many(&node, group("workers"), vec![p1.clone(), p2.clone()])
        .await
        .expect("join_many");

    // OTP issues a single notification carrying the full add set.
    let (got_ref, action, got_group, pids) = decode_notification(&next_notification(&mut sub_mb));
    assert_eq!(got_ref, ref_);
    assert_eq!(action, "join");
    assert_eq!(got_group, group("workers"));
    assert_eq!(pids, vec![p1, p2]);
    assert!(
        matches!(sub_mb.try_recv(), Ok(None)),
        "exactly one notification for the batch join"
    );
}

#[tokio::test]
async fn monitor_down_notifies_subscribers() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (member, _mm) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("alpha"), member.clone())
        .await
        .expect("join");

    let (sub_pid, mut sub_mb) = node.spawn_local(member_opts()).await;
    let (ref_, _members) = pg.monitor(&node, group("alpha"), sub_pid).await;

    node.exit(member.clone(), Term::Atom(atom("crash")))
        .await
        .expect("exit");
    while let Ok(Some(event)) = pg.mailbox().try_recv() {
        pg.handle_mailbox_event(event, &node).await.expect("handle");
    }

    let (got_ref, action, got_group, pids) = decode_notification(&next_notification(&mut sub_mb));
    assert_eq!(got_ref, ref_);
    assert_eq!(action, "leave");
    assert_eq!(got_group, group("alpha"));
    assert_eq!(pids, vec![member]);
}

#[tokio::test]
async fn demonitor_stops_notifications() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let (sub_pid, mut sub_mb) = node.spawn_local(member_opts()).await;
    let (ref_, _snap) = pg.monitor_scope(&node, sub_pid).await;

    // Unsubscribe, then a join must produce nothing.
    assert!(
        pg.demonitor(&node, ref_.clone()).await,
        "demonitor returns true for a known ref"
    );
    assert!(
        !pg.demonitor(&node, ref_).await,
        "demonitor returns false for an unknown ref"
    );

    let (member, _m) = node.spawn_local(member_opts()).await;
    pg.join(&node, group("workers"), member)
        .await
        .expect("join");
    assert!(
        matches!(sub_mb.try_recv(), Ok(None)),
        "no notification after demonitor"
    );
}
