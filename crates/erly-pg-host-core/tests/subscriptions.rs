//! Unit tests for `PgHost`'s membership-change subscription API
//! (`monitor_scope` / `monitor` / `demonitor`, OTP 25.1+).
//!
//! Driven over a `StubSubstrate`: the host notifies a subscriber by `send`ing
//! a `{Ref, join|leave, Group, Pids}` tuple to the subscriber's local pid, so
//! these tests assert on the stub's recorded `Send` ops rather than draining a
//! real mailbox. Ported from `erly-pg-host-tokio/tests/membership.rs`'s
//! subscription section, plus two regression tests for the review fixes:
//!
//! - The initial snapshot is the **global** view (local + connected peers),
//!   not local-only -- OTP `pg:new_subscription/2` reads the all-members ETS
//!   column (`pg.erl:554-557`).
//! - `leave_many` issues exactly ONE batched `{Ref, leave, Group, Pids}`
//!   notification carrying the full removed set, mirroring OTP `pg:leave/3`'s
//!   single `data_publisher:update` (`pg.erl:262-267`).

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_pg_host_core::PgHost;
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

/// A fabricated peer scope pid / remote member on a foreign node.
fn remote_pid(node: &str, id: u32) -> Pid {
    Pid::new(Atom::known(node), id, 0, 1)
}

/// Feed a peer's `discover` + `local_data` snapshot so its members land in the
/// host's remote overlay (the path that makes a snapshot global).
fn seed_remote_member(pg: &mut PgHost<()>, sub: &mut StubSubstrate, peer: &Pid, g: &Term, m: &Pid) {
    let discover = Term::Tuple(vec![
        Term::Atom(Atom::known("discover")),
        Term::Pid(peer.clone()),
        Term::SmallInteger(1),
    ]);
    pg.handle_peer_message(sub, &discover).expect("discover");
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

/// Decode a `{Ref, join|leave, Group, [Pid...]}` notification term.
fn decode_notification(term: &Term) -> (Ref, String, Term, Vec<Pid>) {
    let elems = match term {
        Term::Tuple(elems) => elems,
        other => panic!("expected 4-tuple notification, got {other:?}"),
    };
    assert_eq!(elems.len(), 4, "notification is a 4-tuple: {elems:?}");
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

/// Every `{Ref, action, Group, Pids}` notification the host `send`-routed to
/// `subscriber`, in order, decoded from the stub's recorded ops. The stub
/// renders a local-pid send target as `local_pid:{Pid:?}`.
fn notifications_to(sub: &StubSubstrate, subscriber: &Pid) -> Vec<(Ref, String, Term, Vec<Pid>)> {
    let want = format!("local_pid:{subscriber:?}");
    sub.ops()
        .into_iter()
        .filter_map(|op| match op {
            StubSubstrateOp::Send { target, message } if target == want => {
                Some(decode_notification(&message))
            }
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Snapshot is the global view (local + peers)
// ---------------------------------------------------------------------------

#[test]
fn monitor_group_snapshot_includes_remote_members() {
    // Regression for the local-only snapshot bug: a group subscription's
    // initial member list must include remote peers' members (the global
    // view), not just local ones.
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let local = local_pid(&mut sub);
    pg.join(&mut sub, group("g"), local.clone()).expect("join");

    let peer = remote_pid("peer@h", 1);
    let remote = remote_pid("peer@h", 2);
    seed_remote_member(&mut pg, &mut sub, &peer, &group("g"), &remote);

    let subscriber = local_pid(&mut sub);
    let (_ref, mut members) = pg
        .monitor(&mut sub, group("g"), subscriber)
        .expect("monitor");
    members.sort();
    let mut want = vec![local, remote];
    want.sort();
    assert_eq!(
        members, want,
        "snapshot is the global (local + remote) view"
    );
}

#[test]
fn monitor_scope_snapshot_includes_remote_only_group() {
    // A group that exists only on a peer must appear in the scope snapshot
    // with its remote members (the global view spans remote-only groups).
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let peer = remote_pid("peer@h", 1);
    let remote = remote_pid("peer@h", 2);
    seed_remote_member(&mut pg, &mut sub, &peer, &group("remote_only"), &remote);

    let subscriber = local_pid(&mut sub);
    let (_ref, snapshot) = pg
        .monitor_scope(&mut sub, subscriber)
        .expect("monitor scope");
    assert_eq!(
        snapshot,
        vec![(group("remote_only"), vec![remote])],
        "scope snapshot spans remote-only groups"
    );
}

#[test]
fn monitor_scope_returns_current_local_snapshot() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let p1 = local_pid(&mut sub);
    let p2 = local_pid(&mut sub);
    pg.join(&mut sub, group("alpha"), p1.clone())
        .expect("alpha");
    pg.join(&mut sub, group("beta"), p2.clone()).expect("beta");

    let subscriber = local_pid(&mut sub);
    let (_ref, mut snapshot) = pg
        .monitor_scope(&mut sub, subscriber)
        .expect("monitor scope");
    snapshot.sort_by(|a, b| format!("{:?}", a.0).cmp(&format!("{:?}", b.0)));
    assert_eq!(
        snapshot,
        vec![(group("alpha"), vec![p1]), (group("beta"), vec![p2])]
    );
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

#[test]
fn monitor_scope_notifies_on_join_and_leave() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let subscriber = local_pid(&mut sub);
    let (ref_, snapshot) = pg
        .monitor_scope(&mut sub, subscriber.clone())
        .expect("monitor scope");
    assert!(snapshot.is_empty(), "empty scope snapshot");

    let member = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), member.clone())
        .expect("join");
    pg.leave(&mut sub, &group("workers"), &member)
        .expect("leave");

    let notes = notifications_to(&sub, &subscriber);
    assert_eq!(notes.len(), 2, "one join + one leave notification");
    assert_eq!(
        notes[0],
        (
            ref_.clone(),
            "join".into(),
            group("workers"),
            vec![member.clone()]
        )
    );
    assert_eq!(
        notes[1],
        (ref_, "leave".into(), group("workers"), vec![member])
    );
}

#[test]
fn monitor_group_only_notifies_for_its_group() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let seed = local_pid(&mut sub);
    pg.join(&mut sub, group("alpha"), seed.clone())
        .expect("seed alpha");

    let subscriber = local_pid(&mut sub);
    let (ref_, members) = pg
        .monitor(&mut sub, group("alpha"), subscriber.clone())
        .expect("monitor");
    assert_eq!(members, vec![seed], "monitor returns current members");

    // A join on a DIFFERENT group must not notify this group subscriber.
    let member_b = local_pid(&mut sub);
    pg.join(&mut sub, group("beta"), member_b)
        .expect("join beta");
    assert!(
        notifications_to(&sub, &subscriber).is_empty(),
        "group subscriber sees no other-group change"
    );

    // A join on the watched group DOES notify.
    let member_a = local_pid(&mut sub);
    pg.join(&mut sub, group("alpha"), member_a.clone())
        .expect("join alpha 2");
    let notes = notifications_to(&sub, &subscriber);
    assert_eq!(
        notes.len(),
        1,
        "exactly one notification, for the watched group"
    );
    assert_eq!(
        notes[0],
        (ref_, "join".into(), group("alpha"), vec![member_a])
    );
}

#[test]
fn join_many_notifies_with_full_add_set() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let subscriber = local_pid(&mut sub);
    let (ref_, _snap) = pg
        .monitor_scope(&mut sub, subscriber.clone())
        .expect("monitor scope");

    let p1 = local_pid(&mut sub);
    let p2 = local_pid(&mut sub);
    pg.join_many(&mut sub, group("workers"), vec![p1.clone(), p2.clone()])
        .expect("join_many");

    let notes = notifications_to(&sub, &subscriber);
    assert_eq!(notes.len(), 1, "single notification for the batch join");
    assert_eq!(
        notes[0],
        (ref_, "join".into(), group("workers"), vec![p1, p2])
    );
}

#[test]
fn leave_many_notifies_once_with_full_remove_set() {
    // Regression: leave_many must issue ONE batched leave notification with
    // the full removed set, not one per pid (OTP pg:leave/3 list path).
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let p1 = local_pid(&mut sub);
    let p2 = local_pid(&mut sub);
    pg.join_many(&mut sub, group("workers"), vec![p1.clone(), p2.clone()])
        .expect("join_many");

    let subscriber = local_pid(&mut sub);
    let (ref_, _snap) = pg
        .monitor_scope(&mut sub, subscriber.clone())
        .expect("monitor scope");

    pg.leave_many(&mut sub, &group("workers"), &[p1.clone(), p2.clone()])
        .expect("leave_many");

    let notes = notifications_to(&sub, &subscriber);
    assert_eq!(
        notes.len(),
        1,
        "exactly one leave notification for the batch"
    );
    assert_eq!(
        notes[0],
        (ref_, "leave".into(), group("workers"), vec![p1, p2])
    );
}

#[test]
fn monitor_down_notifies_subscribers() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let member = local_pid(&mut sub);
    pg.join(&mut sub, group("alpha"), member.clone())
        .expect("join");

    let subscriber = local_pid(&mut sub);
    let (ref_, _members) = pg
        .monitor(&mut sub, group("alpha"), subscriber.clone())
        .expect("monitor");

    // The member exits: feed the MonitorDown the host registered for it.
    let mon_ref = sub.monitor_ref(&member).expect("member is monitored");
    pg.handle_event(
        &mut sub,
        erly_node_substrate::SubstrateEvent::MonitorDown {
            ref_: mon_ref,
            target: erly_node_substrate::MonitorDownTarget::Pid(member.clone()),
            reason: Term::Atom(Atom::known("crash")),
        },
    )
    .expect("handle monitor down");

    let notes = notifications_to(&sub, &subscriber);
    assert_eq!(notes.len(), 1, "departure notifies the group subscriber");
    assert_eq!(
        notes[0],
        (ref_, "leave".into(), group("alpha"), vec![member])
    );
}

#[test]
fn demonitor_stops_notifications() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let subscriber = local_pid(&mut sub);
    let (ref_, _snap) = pg
        .monitor_scope(&mut sub, subscriber.clone())
        .expect("monitor scope");

    assert!(
        pg.demonitor(&mut sub, ref_.clone()),
        "demonitor returns true for a known ref"
    );
    assert!(
        !pg.demonitor(&mut sub, ref_),
        "demonitor returns false for an unknown ref"
    );

    let member = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), member).expect("join");
    assert!(
        notifications_to(&sub, &subscriber).is_empty(),
        "no notification after demonitor"
    );
}

#[test]
fn subscriber_monitor_down_removes_subscription() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).expect("host spawns");

    let subscriber = local_pid(&mut sub);
    let (ref_, _snap) = pg
        .monitor_scope(&mut sub, subscriber.clone())
        .expect("monitor scope");

    pg.handle_event(
        &mut sub,
        SubstrateEvent::MonitorDown {
            ref_: ref_.clone(),
            target: erly_node_substrate::MonitorDownTarget::Pid(subscriber.clone()),
            reason: Term::Atom(Atom::known("shutdown")),
        },
    )
    .expect("subscription DOWN handled");

    let member = local_pid(&mut sub);
    pg.join(&mut sub, group("workers"), member)
        .expect("join after subscriber down");
    assert!(
        notifications_to(&sub, &subscriber).is_empty(),
        "dead subscriber must not receive later notifications"
    );
    assert!(
        !pg.demonitor(&mut sub, ref_),
        "subscription ref was removed by subscriber DOWN"
    );
}
