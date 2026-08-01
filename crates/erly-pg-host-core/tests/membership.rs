//! Unit tests for `PgHost` membership operations and monitor-based
//! departure detection.
//!
//! Tests verify join/leave semantics, query correctness, multi-join
//! (same pid, same group multiple times), and automatic removal of a pid
//! from all groups when its monitor fires.
//!
//! All tests use `StubSubstrate` -- no real Node, no I/O.
//!
//! Coverage:
//! - `join` adds a pid to a group.
//! - `join_many` adds multiple pids in one call.
//! - `join` increments membership (pid in same group twice).
//! - `leave` removes one occurrence; second occurrence remains.
//! - `leave` returns `NotJoined` when pid is not a member.
//! - `leave_many` returns `NotJoined` when no pid in list is a member.
//! - `leave_many` returns `Ok` when at least one pid was removed.
//! - `leave_many` with a mixed local/remote pid list returns `PidNotLocal`
//!   without modifying state.
//! - `which_groups` returns only non-empty groups.
//! - `get_local_members` returns empty list for unknown group.
//! - `get_members` matches `get_local_members` without peers.
//! - Monitor-down event removes pid from all groups automatically.
//! - Stale `MonitorDown` ref is silently ignored.
//! - `PidNotLocal` on join with a pid from a different node.
//! - `scope_name` accessor.
//! - `with_pid` host adopts the caller's pid and still monitors and
//!   reaps a departed member.

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_node_substrate_conformance::StubSubstrate;
use erly_pg_host_core::{PgHost, PgHostError};
use erly_symbols::{Atom, Pid, Ref};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn scope() -> Atom {
    Atom::known("test_scope")
}

fn group(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn stub() -> StubSubstrate {
    StubSubstrate::new("testnode@127.0.0.1")
}

fn local_pid(sub: &mut StubSubstrate) -> Pid {
    sub.spawn_local(SpawnOptions { trap_exit: false })
        .expect("spawn ok")
        .0
}

fn remote_pid(node: &str, id: u32) -> Pid {
    Pid::new(Atom::known(node), id, 0, 1)
}

fn seed_remote_member(pg: &mut PgHost<()>, sub: &mut StubSubstrate, peer: &Pid, g: &Term, m: &Pid) {
    let local_data = Term::Tuple(vec![
        Term::Atom(Atom::known("local_data")),
        Term::Pid(peer.clone()),
        Term::SmallInteger(1),
        Term::Map(vec![(
            g.clone(),
            Term::List {
                elements: vec![Term::Pid(m.clone())],
                tail: Box::new(Term::Nil),
            },
        )]),
    ]);
    pg.handle_peer_message(sub, &local_data)
        .expect("local_data");
}

fn monitor_down_event(ref_: Ref, pid: Pid) -> SubstrateEvent {
    SubstrateEvent::MonitorDown {
        ref_,
        target: erly_node_substrate::MonitorDownTarget::Pid(pid),
        reason: Term::Atom(Atom::known("normal")),
    }
}

// ---------------------------------------------------------------------------
// Tests: basic join / which_groups / get_local_members
// ---------------------------------------------------------------------------

#[test]
fn join_adds_pid_to_group() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), pid.clone())
        .expect("join ok");

    assert_eq!(pg.get_local_members(&group("workers")), vec![pid]);
}

#[test]
fn which_groups_lists_non_empty_groups() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let p1 = local_pid(&mut sub);
    let p2 = local_pid(&mut sub);
    pg.join(&mut sub, group("alpha"), p1).expect("join ok");
    pg.join(&mut sub, group("beta"), p2).expect("join ok");

    let mut groups = pg.which_groups();
    groups.sort_by(erly_etf::compare_terms);
    assert_eq!(groups.len(), 2);
    assert!(groups.contains(&group("alpha")));
    assert!(groups.contains(&group("beta")));
}

#[test]
fn get_local_members_returns_empty_for_unknown_group() {
    let mut sub = stub();
    let pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");
    assert!(pg.get_local_members(&group("no_such_group")).is_empty());
}

#[test]
fn get_members_matches_get_local_members_without_peers() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), pid).expect("join ok");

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
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), pid.clone())
        .expect("first join ok");
    pg.join(&mut sub, group("workers"), pid.clone())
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
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), pid.clone())
        .expect("first join ok");
    pg.join(&mut sub, group("workers"), pid.clone())
        .expect("second join ok");

    pg.leave(&mut sub, &group("workers"), &pid)
        .expect("leave ok");

    // One occurrence remains.
    let members = pg.get_local_members(&group("workers"));
    assert_eq!(members.len(), 1);
    assert_eq!(members[0], pid);
}

#[test]
fn leave_final_occurrence_removes_group() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), pid.clone())
        .expect("join ok");
    pg.leave(&mut sub, &group("workers"), &pid)
        .expect("leave ok");

    assert!(pg.which_groups().is_empty());
    assert!(pg.get_local_members(&group("workers")).is_empty());
}

#[test]
fn leave_not_joined_error() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    let result = pg.leave(&mut sub, &group("workers"), &pid);
    assert!(
        matches!(result, Err(PgHostError::NotJoined { .. })),
        "expected NotJoined, got {result:?}"
    );
}

#[test]
fn leave_checks_global_view_before_not_joined() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    let peer = remote_pid("peer@h", 1);
    seed_remote_member(&mut pg, &mut sub, &peer, &group("workers"), &pid);
    assert_eq!(pg.get_members(&group("workers")), vec![pid.clone()]);
    assert!(pg.get_local_members(&group("workers")).is_empty());

    pg.leave(&mut sub, &group("workers"), &pid)
        .expect("leave succeeds when pid is in the global view");

    assert!(pg.get_members(&group("workers")).is_empty());
}

// ---------------------------------------------------------------------------
// Tests: join_many / leave_many
// ---------------------------------------------------------------------------

#[test]
fn join_many_adds_all_pids() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let p1 = local_pid(&mut sub);
    let p2 = local_pid(&mut sub);
    let p3 = local_pid(&mut sub);

    pg.join_many(
        &mut sub,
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

/// `join_many` with an empty pid list must not bring the group into
/// existence. `which_groups` reports only groups with members, and nothing
/// prunes a group that never had one.
#[test]
fn join_many_with_no_pids_creates_no_group() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    pg.join_many(&mut sub, group("workers"), Vec::new())
        .expect("join_many with an empty list is a no-op");

    assert!(
        pg.which_groups().is_empty(),
        "an empty batch must not create the group"
    );
    assert!(pg.get_local_members(&group("workers")).is_empty());
}

#[test]
fn leave_many_returns_not_joined_when_all_absent() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let p1 = local_pid(&mut sub);
    let p2 = local_pid(&mut sub);

    let result = pg.leave_many(&mut sub, &group("workers"), &[p1, p2]);
    assert!(
        matches!(result, Err(PgHostError::NotJoined { .. })),
        "expected NotJoined, got {result:?}"
    );
}

#[test]
fn leave_many_returns_ok_when_at_least_one_removed() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let p1 = local_pid(&mut sub);
    let p2 = local_pid(&mut sub);

    pg.join(&mut sub, group("workers"), p1.clone())
        .expect("join ok");

    // p2 is not a member, but p1 is -- should return Ok.
    let result = pg.leave_many(&mut sub, &group("workers"), &[p1, p2]);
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
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let local_pid = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), local_pid.clone())
        .expect("join ok");

    // Fabricate a remote pid that will fail ensure_local.
    let remote_pid = Pid::new(Atom::known("other@127.0.0.1"), 42, 0, 1);

    let result = pg.leave_many(
        &mut sub,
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
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);

    pg.join(&mut sub, group("alpha"), pid.clone())
        .expect("join alpha");
    pg.join(&mut sub, group("beta"), pid.clone())
        .expect("join beta");

    // The host called monitor() internally; retrieve the assigned ref.
    let ref_ = sub
        .monitor_ref(&pid)
        .expect("host must have monitored the pid");

    // Synthesise a MonitorDown for the member pid.
    pg.handle_event(&mut sub, monitor_down_event(ref_, pid))
        .expect("handle ok");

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

/// Leaves interleaved across two groups, with a duplicate join in one of
/// them, unwind one occurrence at a time. Exercises the reverse index that
/// resolves a DOWN to the pid's groups through every intermediate state; the
/// index's `debug_assert` invariant runs on each step.
#[test]
fn interleaved_leaves_unwind_one_occurrence_at_a_time() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    pg.join(&mut sub, group("alpha"), pid.clone())
        .expect("join alpha");
    pg.join(&mut sub, group("alpha"), pid.clone())
        .expect("join alpha again");
    pg.join(&mut sub, group("beta"), pid.clone())
        .expect("join beta");
    assert_eq!(pg.get_local_members(&group("alpha")).len(), 2);
    assert_eq!(pg.get_local_members(&group("beta")).len(), 1);

    pg.leave(&mut sub, &group("alpha"), &pid)
        .expect("leave alpha once");
    assert_eq!(pg.get_local_members(&group("alpha")).len(), 1);

    pg.leave(&mut sub, &group("beta"), &pid)
        .expect("leave beta");
    assert!(
        pg.get_local_members(&group("beta")).is_empty(),
        "beta empties and is pruned"
    );
    assert_eq!(pg.which_groups(), vec![group("alpha")]);

    pg.leave(&mut sub, &group("alpha"), &pid)
        .expect("leave the last alpha occurrence");
    assert!(pg.which_groups().is_empty());
    assert_eq!(
        sub.monitor_ref(&pid),
        None,
        "leaving the last membership released the member monitor -- the \
         one-monitor-per-pid rule the reverse index exists to make cheap"
    );
    assert_eq!(
        sub.monitor_count(),
        0,
        "no monitor outlives the memberships it was taken for"
    );
}

/// A DOWN arriving after some memberships were already left cleans up exactly
/// the ones that remain, and leaves an unrelated pid's group untouched.
#[test]
fn monitor_down_after_partial_leave_cleans_the_remaining_groups() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    let other = local_pid(&mut sub);
    pg.join(&mut sub, group("alpha"), pid.clone())
        .expect("join alpha");
    pg.join(&mut sub, group("beta"), pid.clone())
        .expect("join beta");
    pg.join(&mut sub, group("beta"), other.clone())
        .expect("other joins beta");

    pg.leave(&mut sub, &group("alpha"), &pid)
        .expect("leave alpha");

    let ref_ = sub.monitor_ref(&pid).expect("still monitored via beta");
    assert_eq!(
        sub.monitor_refs(&pid).len(),
        1,
        "one monitor per pid, not one per membership: leaving alpha left the \
         single monitor beta still needs"
    );
    pg.handle_event(&mut sub, monitor_down_event(ref_, pid.clone()))
        .expect("handle ok");

    assert_eq!(
        pg.get_local_members(&group("beta")),
        vec![other],
        "only the departed pid leaves beta"
    );
    assert!(pg.get_local_members(&group("alpha")).is_empty());
}

#[test]
fn monitor_down_removes_duplicate_joins() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let pid = local_pid(&mut sub);
    pg.join(&mut sub, group("alpha"), pid.clone())
        .expect("first join");
    pg.join(&mut sub, group("alpha"), pid.clone())
        .expect("second join");
    assert_eq!(pg.get_local_members(&group("alpha")).len(), 2);

    let ref_ = sub
        .monitor_ref(&pid)
        .expect("host must have monitored the pid");
    pg.handle_event(&mut sub, monitor_down_event(ref_, pid))
        .expect("handle ok");

    assert!(
        pg.get_local_members(&group("alpha")).is_empty(),
        "alpha should be empty after monitor-down with duplicate joins"
    );
    assert!(pg.which_groups().is_empty());
}

#[test]
fn stale_monitor_down_ref_is_silently_ignored() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    // Allocate a ref that was never used as a monitor.
    let stale = erly_node_substrate::NodeSubstrate::local_ref(&mut sub);
    let stale_pid = Pid::new(Atom::known("testnode@127.0.0.1"), 99, 0, 1);
    let event = monitor_down_event(stale, stale_pid);

    // Should not panic or return an error.
    pg.handle_event(&mut sub, event)
        .expect("stale monitor down ignored");
}

// ---------------------------------------------------------------------------
// Tests: PidNotLocal enforcement
// ---------------------------------------------------------------------------

#[test]
fn join_rejects_non_local_pid() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    // Fabricate a pid with a different node name.
    let remote_pid = Pid::new(Atom::known("other@127.0.0.1"), 42, 0, 1);

    let result = pg.join(&mut sub, group("workers"), remote_pid);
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
    let mut sub = stub();
    let pg = PgHost::with_substrate(&mut sub, Atom::known("my_scope")).expect("host spawns");
    assert_eq!(pg.scope().as_str(), "my_scope");
}

// ---------------------------------------------------------------------------
// Tests: with_pid
// ---------------------------------------------------------------------------

/// A host built around a caller-supplied pid is fully functional: it takes the
/// pid it was handed, and joins, monitors and departure-reaping all behave as
/// they do for a substrate-spawned host.
///
/// This is the constructor a caller uses when it -- not the substrate -- owns
/// the host's process. `with_substrate` cannot serve that caller, because a
/// substrate whose `spawn_local` mints an identity without installing a
/// process yields a pid whose monitors are never established. Asserting the
/// reap here is the point: it is the behaviour that silently disappears when
/// the pid is not one the substrate's process table knows.
#[test]
fn with_pid_host_joins_and_reaps_like_a_spawned_one() {
    let mut sub = stub();
    // A pid the substrate really owns, standing in for the caller's own
    // process.
    let host_pid = local_pid(&mut sub);
    let mut pg = PgHost::with_pid(host_pid.clone(), (), Atom::known("owned_scope"));

    assert_eq!(pg.scope().as_str(), "owned_scope");
    assert_eq!(
        pg.self_pid(),
        &host_pid,
        "the host must adopt the caller's pid, not mint its own"
    );

    let member = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), member.clone())
        .expect("join ok");
    assert_eq!(
        pg.get_local_members(&group("workers")),
        vec![member.clone()]
    );

    // The monitor the join established must still fire and reap.
    let ref_ = sub
        .monitor_ref(&member)
        .expect("host must have monitored the member");
    pg.handle_event(&mut sub, monitor_down_event(ref_, member.clone()))
        .expect("monitor down handled");
    assert!(
        pg.get_local_members(&group("workers")).is_empty(),
        "a departed member must be reaped from a with_pid host too"
    );
}
