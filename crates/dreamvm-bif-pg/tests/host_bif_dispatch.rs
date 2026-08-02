//! Integration tests for the host-side `pg:*` BIFs (v0.5 C7).
//!
//! These drive `PgHostBifDispatch` against a *real* supervised pg host task (a
//! spawned `erly-pg-host-tokio::PgHost` behind a `PgHostHandle` -- no mocking of
//! the host), exercising the local BIFs OTP keeps node-local: `join/3`,
//! `leave/3`, `monitor_scope/1`, `monitor/2`, `demonitor/2`, plus the merged
//! `get_members/2` overlay and `which_groups/1`.
//!
//! The DREAM term <-> ETF conversion (group keys, pid lists, refs) and the
//! handle command bridge are the things under test here. The cross-node
//! remote-view sync that the overlay merges is pinned by ERLY-1's oracle in
//! `erly-pg-host-tokio` and by `dreamvm-host-runtime`'s own inbound tests; the
//! full two-live-node wire is G1.

mod common;

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_pg::PgHostBifDispatch;
use dreamvm_error::NativeOutcome;
use dreamvm_host_runtime::PgHostHandle;
use dreamvm_resources::async_bif;
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term};
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};
use tokio::runtime::Runtime;

use common::SchedulerPump;

const HOST_NODE: &str = "dream@127.0.0.1";

fn erl_atom(name: &str) -> ErlAtom {
    ErlAtom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn atom_term(name: &str) -> Term {
    Term::atom_indexed(AtomIndex::pack(erl_atom(name), 0, 0))
}

fn binary_term(s: &str) -> Term {
    Term::binary(s.as_bytes().to_vec())
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

struct TestDispatch {
    dispatch: PgHostBifDispatch,
    /// The pumped VM the host is bound to. Held for its `Drop`: the pump thread
    /// stops with the dispatch it was started for.
    vm: SchedulerPump,
    runtime: tokio::runtime::Handle,
}

impl TestDispatch {
    /// The resident process this test calls `id`.
    ///
    /// Resident, not merely minted: the pg scope monitors every member it is
    /// asked to join, and DREAM answers a monitor on an unknown pid with an
    /// immediate `noproc` DOWN. See `common::SchedulerPump`.
    fn local_pid(&self, id: u32) -> DreamPid {
        self.vm.member(id)
    }

    fn local_pid_term(&self, id: u32) -> Term {
        Term::pid(self.local_pid(id))
    }

    /// A caller pid for BIF dispatch -- represents the test's calling process.
    fn caller_pid(&self) -> DreamPid {
        self.local_pid(100)
    }

    fn dispatch_as_caller(
        &mut self,
        id: dreamvm_bif_pg::PgHostBifId,
        args: &[Term],
    ) -> Result<Term, dreamvm_error::Exception> {
        let _runtime = self.runtime.enter();
        let caller = self.caller_pid();
        self.dispatch
            .dispatch(id, args, &caller)?
            .into_sync_result()
    }

    fn dispatch(
        &mut self,
        id: dreamvm_bif_pg::PgHostBifId,
        args: &[Term],
        caller: &DreamPid,
    ) -> Result<Term, dreamvm_error::Exception> {
        let _runtime = self.runtime.enter();
        self.dispatch.dispatch(id, args, caller)?.into_sync_result()
    }
}

impl std::ops::Deref for TestDispatch {
    type Target = PgHostBifDispatch;

    fn deref(&self) -> &Self::Target {
        &self.dispatch
    }
}

impl std::ops::DerefMut for TestDispatch {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.dispatch
    }
}

/// Build a dispatch over a real host task bound to a real, pumped VM.
///
/// The identity domain comes from the scheduler's own process table rather than
/// a free-standing `VmIdentityDomain`, so the pg host and the thing that drains
/// its host ops share one authority. See `common::SchedulerPump` for why the
/// pump exists and why it runs on its own thread.
fn mk_dispatch(rt: &Runtime) -> (TestDispatch, PgHostHandle, Arc<AtomTable>) {
    let atom_table = Arc::new(AtomTable::new(256));
    let vm = SchedulerPump::start(HOST_NODE);
    let (handle, _events, _outbound) = PgHostHandle::spawn_in_domain(
        vm.identity_domain().clone(),
        erl_atom("pg"),
        vm.wiring(),
        rt.handle().clone(),
    )
    .expect("host task spawns");
    let dispatch = PgHostBifDispatch::new(handle.clone(), Arc::clone(&atom_table));
    (
        TestDispatch {
            dispatch,
            vm,
            runtime: rt.handle().clone(),
        },
        handle,
        atom_table,
    )
}

fn pid_list(term: &Term) -> Vec<ErlPid> {
    let mut out = Vec::new();
    let mut cursor = term;
    loop {
        match cursor.view() {
            ReprView::Nil => return out,
            ReprView::Cons(c_h, c_t) => {
                let ReprView::Pid(p) = c_h.view() else {
                    panic!("list element must be a pid, got {:?}", c_h);
                };
                out.push(p.to_erly());
                cursor = c_t;
            }
            other => panic!("expected a proper list, got {other:?}"),
        }
    }
}

fn lookup(d: &TestDispatch, f: &str, arity: u32) -> dreamvm_bif_pg::PgHostBifId {
    d.lookup("pg", f, arity)
        .unwrap_or_else(|| panic!("pg:{f}/{arity} must be a recognised host BIF"))
}

#[test]
fn host_lookup_covers_the_full_v05_surface() {
    let rt = runtime();
    let (d, handle, _at) = mk_dispatch(&rt);
    for (f, a) in [
        ("join", 3),
        ("leave", 3),
        ("monitor_scope", 1),
        ("monitor", 2),
        ("demonitor", 2),
        ("get_members", 2),
        ("get_local_members", 2),
        ("which_groups", 1),
    ] {
        assert!(d.lookup("pg", f, a).is_some(), "pg:{f}/{a} must be found");
    }
    assert!(d.lookup("pg", "join", 2).is_none());
    assert!(d.lookup("erlang", "self", 0).is_none());
    handle.shutdown();
}

#[test]
fn join_then_get_members_reflects_the_member() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let get_members = lookup(&d, "get_members", 2);
    let pid = d.local_pid_term(1);
    let res = d
        .dispatch_as_caller(join, &[atom_term("pg"), binary_term("topic:lobby"), pid])
        .expect("join ok");
    assert_eq!(res, atom_term("ok"));
    let members = d
        .dispatch_as_caller(get_members, &[atom_term("pg"), binary_term("topic:lobby")])
        .expect("get_members ok");
    assert_eq!(pid_list(&members), vec![d.local_pid(1).to_erly()]);
    handle.shutdown();
}

/// The two read-only BIFs answer `[]` for a group with no ETF encoding.
///
/// OTP's `get_members/2` and `get_local_members/2` carry no clause guard and
/// wrap their whole ETS read in `catch error:badarg -> []`
/// (`lib/kernel/src/pg.erl`), so no group argument raises out of them. `[]` is
/// also the true answer: a group name DREAM cannot encode is a group name
/// `join/3` could never have registered, so it has no members.
#[test]
fn read_only_bifs_answer_empty_for_an_unencodable_group() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let get_members = lookup(&d, "get_members", 2);
    let get_local_members = lookup(&d, "get_local_members", 2);
    for bif in [get_members, get_local_members] {
        let res = d
            .dispatch_as_caller(bif, &[atom_term("pg"), Term::NON_VALUE])
            .expect("an unencodable group must not raise");
        assert_eq!(res, Term::nil(), "unencodable group has no members");
    }
    handle.shutdown();
}

#[test]
fn join_list_of_pids_adds_all() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let get_members = lookup(&d, "get_members", 2);
    let pids = Term::cons(
        d.local_pid_term(10),
        Term::cons(d.local_pid_term(11), Term::nil()),
    );
    d.dispatch_as_caller(join, &[atom_term("pg"), atom_term("g"), pids])
        .expect("join list ok");
    let members = d
        .dispatch_as_caller(get_members, &[atom_term("pg"), atom_term("g")])
        .expect("get_members");
    let mut got = pid_list(&members);
    got.sort();
    let mut want = vec![d.local_pid(10).to_erly(), d.local_pid(11).to_erly()];
    want.sort();
    assert_eq!(got, want);
    handle.shutdown();
}

#[test]
fn leave_removes_the_member_and_reports_not_joined() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let leave = lookup(&d, "leave", 3);
    let get_members = lookup(&d, "get_members", 2);
    let pid = d.local_pid_term(2);
    d.dispatch_as_caller(join, &[atom_term("pg"), atom_term("g"), pid.clone()])
        .expect("join");
    let res = d
        .dispatch_as_caller(leave, &[atom_term("pg"), atom_term("g"), pid.clone()])
        .expect("leave ok");
    assert_eq!(res, atom_term("ok"));
    assert!(
        pid_list(
            &d.dispatch_as_caller(get_members, &[atom_term("pg"), atom_term("g")])
                .unwrap()
        )
        .is_empty(),
        "member removed"
    );
    let again = d
        .dispatch_as_caller(leave, &[atom_term("pg"), atom_term("g"), pid])
        .expect("leave again ok");
    assert_eq!(again, atom_term("not_joined"));
    handle.shutdown();
}

#[test]
fn join_non_local_pid_is_an_error() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let foreign = Term::pid(DreamPid::external(ErlPid::new(
        erl_atom("other@127.0.0.1"),
        9,
        0,
        1,
    )));
    let err = d
        .dispatch_as_caller(join, &[atom_term("pg"), atom_term("g"), foreign])
        .expect_err("non-local pid is an error");
    assert_eq!(
        err.class,
        dreamvm_error::Class::Error,
        "non-local pid raises an error"
    );
    handle.shutdown();
}

#[test]
fn join_non_pid_arg_is_an_error() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let err = d
        .dispatch_as_caller(
            join,
            &[atom_term("pg"), atom_term("g"), atom_term("notapid")],
        )
        .expect_err("non-pid arg is an error");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    handle.shutdown();
}

fn reason_is_atom(exc: &dreamvm_error::Exception, name: &str) -> bool {
    matches!(exc.value.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

fn reason_is_nolocal_tuple(exc: &dreamvm_error::Exception) -> bool {
    match exc.value.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "nolocal")
        }
        _ => false,
    }
}

#[test]
fn join_non_pid_arg_reason_matches_otp_function_clause() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let err = d
        .dispatch_as_caller(
            join,
            &[atom_term("pg"), atom_term("g"), atom_term("notapid")],
        )
        .expect_err("non-pid arg is an error");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    assert!(
        reason_is_atom(&err, "function_clause"),
        "OTP 28.3: pg:join(s, g, notapid) -> error:function_clause; DREAM gave reason {:?}",
        err.value
    );
    handle.shutdown();
}

#[test]
fn join_non_local_pid_reason_matches_otp_nolocal() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let foreign_pid = ErlPid::new(erl_atom("other@127.0.0.1"), 9, 0, 1);
    let foreign = Term::pid(DreamPid::external(foreign_pid.clone()));
    let err = d
        .dispatch_as_caller(join, &[atom_term("pg"), atom_term("g"), foreign])
        .expect_err("non-local pid is an error");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    assert!(
        reason_is_nolocal_tuple(&err),
        "OTP 28.3: pg:join(s, g, NonLocalPid) -> error:{{nolocal, Pid}}; DREAM gave reason {:?}",
        err.value
    );
    if let ReprView::Tuple(elems) = err.value.view()
        && let ReprView::Pid(p) = elems[1].view()
    {
        assert_eq!(
            p.to_erly(),
            foreign_pid,
            "the nolocal tuple carries the offending pid"
        );
    } else {
        panic!(
            "expected {{nolocal, Pid}} with a pid second element, got {:?}",
            err.value
        );
    }
    handle.shutdown();
}

#[test]
fn join_list_first_bad_in_order_is_the_nolocal_reason() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let foreign_pid = ErlPid::new(erl_atom("other@127.0.0.1"), 9, 0, 1);
    let foreign = Term::pid(DreamPid::external(foreign_pid.clone()));
    let list = Term::cons(foreign, Term::cons(atom_term("an_atom"), Term::nil()));
    let err = d
        .dispatch_as_caller(join, &[atom_term("pg"), atom_term("g"), list])
        .expect_err("a non-local pid in the list is an error");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    assert!(reason_is_nolocal_tuple(&err), "got {:?}", err.value);
    match err.value.view() {
        ReprView::Tuple(elems) => match elems[1].view() {
            ReprView::Pid(p) => assert_eq!(
                p.to_erly(),
                foreign_pid,
                "first bad in list order is the non-local pid, not the trailing atom"
            ),
            other => panic!("expected the non-local pid as Bad, got {other:?}"),
        },
        _ => unreachable!(),
    }
    let local = d.local_pid_term(1);
    let list2 = Term::cons(local, Term::cons(atom_term("an_atom"), Term::nil()));
    let err2 = d
        .dispatch_as_caller(join, &[atom_term("pg"), atom_term("g"), list2])
        .expect_err("a non-pid element is an error");
    assert!(reason_is_nolocal_tuple(&err2), "got {:?}", err2.value);
    match err2.value.view() {
        ReprView::Tuple(elems) => assert!(
            matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "an_atom"),
            "first bad after a local pid is the trailing atom, got {:?}",
            elems[1]
        ),
        _ => unreachable!(),
    }
    handle.shutdown();
}

#[test]
fn monitor_scope_returns_ref_and_snapshot_map() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let monitor_scope = lookup(&d, "monitor_scope", 1);
    let member = d.local_pid_term(1);
    d.dispatch_as_caller(join, &[atom_term("pg"), atom_term("g"), member])
        .expect("join");
    let result = d
        .dispatch_as_caller(monitor_scope, &[atom_term("pg")])
        .expect("monitor_scope ok");
    let ReprView::Tuple(elems) = result.view() else {
        panic!("monitor_scope returns a 2-tuple, got {result:?}");
    };
    assert_eq!(elems.len(), 2);
    assert!(
        matches!(elems[0].view(), ReprView::Ref(_)),
        "first element is a reference"
    );
    let ReprView::Map(pairs) = elems[1].view() else {
        panic!("second element is a snapshot map, got {:?}", elems[1]);
    };
    assert_eq!(pairs.len(), 1, "one group in the snapshot");
    assert_eq!(pairs[0].0, atom_term("g"));
    assert_eq!(pid_list(&pairs[0].1), vec![d.local_pid(1).to_erly()]);
    handle.shutdown();
}

/// monitor_scope uses the real caller pid, not a fake sentinel.
/// Evidence: the subscription is accepted and demonitor succeeds.
#[test]
fn monitor_scope_records_subscriber_uses_caller_pid() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let monitor_scope = lookup(&d, "monitor_scope", 1);
    let my_caller = d.local_pid(42);
    let result = d
        .dispatch(monitor_scope, &[atom_term("pg")], &my_caller)
        .expect("monitor_scope with explicit caller pid");
    let ReprView::Tuple(elems) = result.view() else {
        panic!("monitor_scope returns a 2-tuple, got {result:?}");
    };
    assert_eq!(elems.len(), 2, "result is a 2-tuple");
    assert!(
        matches!(elems[0].view(), ReprView::Ref(_)),
        "first element is a ref"
    );
    let demonitor = lookup(&d, "demonitor", 2);
    let ref_term = elems[0].clone();
    let ok = d
        .dispatch(demonitor, &[atom_term("pg"), ref_term], &my_caller)
        .expect("demonitor ok");
    assert_eq!(ok, atom_term("ok"));
    handle.shutdown();
}

#[test]
fn monitor_returns_ref_and_member_list() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let monitor = lookup(&d, "monitor", 2);
    let member = d.local_pid_term(5);
    d.dispatch_as_caller(join, &[atom_term("pg"), atom_term("g"), member])
        .expect("join");
    let result = d
        .dispatch_as_caller(monitor, &[atom_term("pg"), atom_term("g")])
        .expect("monitor ok");
    let ReprView::Tuple(elems) = result.view() else {
        panic!("monitor returns a 2-tuple, got {result:?}");
    };
    assert!(
        matches!(elems[0].view(), ReprView::Ref(_)),
        "first element is a ref"
    );
    assert_eq!(pid_list(&elems[1]), vec![d.local_pid(5).to_erly()]);
    handle.shutdown();
}

#[test]
fn demonitor_always_returns_ok() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let monitor_scope = lookup(&d, "monitor_scope", 1);
    let demonitor = lookup(&d, "demonitor", 2);
    let result = d
        .dispatch_as_caller(monitor_scope, &[atom_term("pg")])
        .expect("monitor_scope");
    let ReprView::Tuple(elems) = result.view() else {
        unreachable!()
    };
    let ref_term = elems[0].clone();
    let first = d
        .dispatch_as_caller(demonitor, &[atom_term("pg"), ref_term.clone()])
        .expect("demonitor ok");
    assert_eq!(first, atom_term("ok"));
    let second = d
        .dispatch_as_caller(demonitor, &[atom_term("pg"), ref_term])
        .expect("demonitor again");
    assert_eq!(second, atom_term("ok"));
    handle.shutdown();
}

#[test]
fn demonitor_non_ref_arg_raises_badarg() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let demonitor = lookup(&d, "demonitor", 2);
    let err = d
        .dispatch_as_caller(demonitor, &[atom_term("pg"), atom_term("notaref")])
        .expect_err("non-ref arg is badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    handle.shutdown();
}

// ---------------------------------------------------------------------------
// Caller-pid sentinel: subscription cleanup on subscriber exit (#pg-1)
//
// OTP data_publisher monitors each subscriber and calls remove_subscribe
// on DOWN (data_publisher.erl line 261). DREAM's equivalent is
// cleanup_dead_subscriber, which sweeps all refs owned by the dead pid.
// ---------------------------------------------------------------------------

#[test]
fn cleanup_dead_subscriber_removes_monitor_scope_subscription() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let monitor_scope = lookup(&d, "monitor_scope", 1);
    let subscriber = d.local_pid(77);
    let result = d
        .dispatch(monitor_scope, &[atom_term("pg")], &subscriber)
        .expect("monitor_scope ok");
    let ReprView::Tuple(elems) = result.view() else {
        panic!("monitor_scope returned non-tuple");
    };
    let ReprView::Ref(ref_) = elems[0].view() else {
        panic!("first element not a ref");
    };
    let subscription_ref = ref_.clone();
    // Simulate subscriber process dying.
    d.cleanup_dead_subscriber(&subscriber);
    // The host should no longer know the ref: demonitor returns false.
    let still_present = rt
        .block_on(handle.demonitor(subscription_ref))
        .expect("handle.demonitor ok");
    assert!(
        !still_present,
        "cleanup_dead_subscriber must have already removed the subscription"
    );
    handle.shutdown();
}

#[test]
fn cleanup_dead_subscriber_removes_monitor_subscription() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let monitor = lookup(&d, "monitor", 2);
    let subscriber = d.local_pid(88);
    let result = d
        .dispatch(
            monitor,
            &[atom_term("pg"), atom_term("mygroup")],
            &subscriber,
        )
        .expect("monitor ok");
    let ReprView::Tuple(elems) = result.view() else {
        panic!("monitor returned non-tuple");
    };
    let ReprView::Ref(ref_) = elems[0].view() else {
        panic!("first element not a ref");
    };
    let subscription_ref = ref_.clone();
    d.cleanup_dead_subscriber(&subscriber);
    let still_present = rt
        .block_on(handle.demonitor(subscription_ref))
        .expect("handle.demonitor ok");
    assert!(
        !still_present,
        "subscription for monitor/2 must be swept by cleanup_dead_subscriber"
    );
    handle.shutdown();
}

#[test]
fn cleanup_dead_subscriber_is_idempotent() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let monitor_scope = lookup(&d, "monitor_scope", 1);
    let subscriber = d.local_pid(99);
    d.dispatch(monitor_scope, &[atom_term("pg")], &subscriber)
        .expect("monitor_scope ok");
    d.cleanup_dead_subscriber(&subscriber);
    d.cleanup_dead_subscriber(&subscriber); // second call must not panic
    handle.shutdown();
}

#[test]
fn cleanup_dead_subscriber_does_not_touch_other_subscribers() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let monitor_scope = lookup(&d, "monitor_scope", 1);
    let sub_a = d.local_pid(200);
    let sub_b = d.local_pid(201);
    let _res_a = d
        .dispatch(monitor_scope, &[atom_term("pg")], &sub_a)
        .expect("monitor_scope A");
    let res_b = d
        .dispatch(monitor_scope, &[atom_term("pg")], &sub_b)
        .expect("monitor_scope B");
    let ReprView::Tuple(elems_b) = res_b.view() else {
        panic!("B result non-tuple");
    };
    let ReprView::Ref(ref_b) = elems_b[0].view() else {
        panic!("B ref not a ref");
    };
    let ref_b = ref_b.clone();
    d.cleanup_dead_subscriber(&sub_a);
    let b_was_present = rt
        .block_on(handle.demonitor(ref_b))
        .expect("handle.demonitor B");
    assert!(
        b_was_present,
        "cleanup_dead_subscriber(A) must not remove B's subscription"
    );
    handle.shutdown();
}

#[test]
fn which_groups_lists_groups_with_members() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let which_groups = lookup(&d, "which_groups", 1);
    let member = d.local_pid_term(1);
    d.dispatch_as_caller(join, &[atom_term("pg"), atom_term("alpha"), member])
        .expect("join");
    let groups = d
        .dispatch_as_caller(which_groups, &[atom_term("pg")])
        .expect("which_groups");
    let ReprView::Cons(c_h, c_t) = groups.view() else {
        panic!("which_groups returns a non-empty list, got {groups:?}");
    };
    assert_eq!(*c_h, atom_term("alpha"));
    assert!(matches!(c_t.view(), ReprView::Nil), "exactly one group");
    handle.shutdown();
}

#[test]
fn get_members_non_atom_scope_yields_empty_list() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let get_members = lookup(&d, "get_members", 2);
    let res = d
        .dispatch_as_caller(get_members, &[binary_term("not_an_atom"), atom_term("g")])
        .expect("non-atom scope yields []");
    assert!(matches!(res.view(), ReprView::Nil));
    handle.shutdown();
}

// ---------------------------------------------------------------------------
// Per-scope isolation: each named scope is an independent registry.
//
// OTP `pg:join(Scope, Group, Pid)` operates only within Scope -- every scope
// name is an independent registered server (`lib/kernel/src/pg.erl` lines
// 96-105, 236-238). A join into `s1` must NOT be visible in `s2`. The host
// already keeps one independent registry per scope name; the BIF dispatch must
// route each call to its named scope, not collapse every call into the default
// scope.
// ---------------------------------------------------------------------------

#[test]
fn join_into_one_scope_is_invisible_in_another_scope() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let get_members = lookup(&d, "get_members", 2);
    let which_groups = lookup(&d, "which_groups", 1);

    // Join a local pid into group `g` in scope `s1`.
    let member = d.local_pid_term(1);
    d.dispatch_as_caller(join, &[atom_term("s1"), atom_term("g"), member])
        .expect("join into s1 ok");

    // s1 sees the member.
    let in_s1 = d
        .dispatch_as_caller(get_members, &[atom_term("s1"), atom_term("g")])
        .expect("get_members s1 ok");
    assert_eq!(
        pid_list(&in_s1),
        vec![d.local_pid(1).to_erly()],
        "OTP: pg:get_members(s1, g) sees the pid joined in s1"
    );

    // s2 is a separate registry: it sees nothing.
    let in_s2 = d
        .dispatch_as_caller(get_members, &[atom_term("s2"), atom_term("g")])
        .expect("get_members s2 ok");
    assert!(
        matches!(in_s2.view(), ReprView::Nil),
        "OTP: pg:get_members(s2, g) == [] -- a join in s1 must not leak into s2; got {in_s2:?}"
    );

    // which_groups(s2) is likewise empty: the group only exists in s1.
    let groups_s2 = d
        .dispatch_as_caller(which_groups, &[atom_term("s2")])
        .expect("which_groups s2 ok");
    assert!(
        matches!(groups_s2.view(), ReprView::Nil),
        "OTP: pg:which_groups(s2) == [] -- s1's group must not leak into s2; got {groups_s2:?}"
    );

    handle.shutdown();
}

#[test]
fn which_groups_non_atom_scope_raises_function_clause() {
    let rt = runtime();
    let (mut d, handle, _at) = mk_dispatch(&rt);
    let which_groups = lookup(&d, "which_groups", 1);
    let err = d
        .dispatch_as_caller(which_groups, &[binary_term("not_an_atom")])
        .expect_err("non-atom scope is function_clause");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    handle.shutdown();
}

#[test]
fn host_query_traps_under_scheduler_attribution_and_runtime_keeps_progressing() {
    let rt = runtime();
    let (d, handle, _at) = mk_dispatch(&rt);
    let which_groups = lookup(&d, "which_groups", 1);
    let caller = d.caller_pid();

    let outcome = {
        let _runtime = rt.enter();
        async_bif::set_current_pid(caller.clone());
        let outcome = d
            .dispatch
            .dispatch(which_groups, &[atom_term("pg")], &caller)
            .expect("valid query dispatches");
        async_bif::clear_current_pid();
        outcome
    };
    let NativeOutcome::Trap(trap) = outcome else {
        panic!("an attributed host query must park only its calling process");
    };

    // Keep the pg completion parked while unrelated runtime work runs. This
    // catches the old Handle::block_on path, which could not return a Trap at
    // all and held the scheduler thread until the host replied.
    let (progress_tx, progress_rx) = tokio::sync::oneshot::channel();
    rt.spawn(async move {
        let _ = progress_tx.send(());
    });
    rt.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(1), progress_rx)
            .await
            .expect("unrelated runtime work progresses while pg is parked")
            .expect("progress probe stays connected");
        // The trap wakes DREAM's scheduler registry, not this test task's
        // waker. Give the host producer a turn before polling it directly.
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let result = trap.await.expect("host query trap succeeds");
        assert!(matches!(result.view(), ReprView::Nil));
    });
    handle.shutdown();
}

#[test]
fn host_dispatch_is_shared_across_concurrent_read_callers() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PgHostBifDispatch>();

    let rt = runtime();
    let (d, handle, _at) = mk_dispatch(&rt);
    let which_groups = lookup(&d, "which_groups", 1);
    let caller = d.caller_pid();
    let dispatch = Arc::new(d.dispatch);

    let workers: Vec<_> = (0..2)
        .map(|_| {
            let dispatch = Arc::clone(&dispatch);
            let runtime = rt.handle().clone();
            let caller = caller.clone();
            std::thread::spawn(move || {
                let _runtime = runtime.enter();
                let groups = dispatch
                    .dispatch(which_groups, &[atom_term("pg")], &caller)
                    .expect("shared read dispatch accepts immutable access")
                    .into_sync_result()
                    .expect("off-slot read completes");
                assert!(matches!(groups.view(), ReprView::Nil));
            })
        })
        .collect();

    for worker in workers {
        worker.join().expect("read caller thread joins");
    }
    handle.shutdown();
}

#[test]
fn host_gone_error_surfaces_through_the_trap_completion() {
    let rt = runtime();
    let (d, handle, _at) = mk_dispatch(&rt);
    handle.shutdown();

    // Wait until the task has dropped its receiver, then prove the typed
    // HostGone admission failure follows the same asynchronous BIF path.
    for _ in 0..50 {
        if matches!(
            rt.block_on(handle.which_groups()),
            Err(dreamvm_host_runtime::HostRuntimeError::HostGone)
        ) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let which_groups = lookup(&d, "which_groups", 1);
    let caller = d.caller_pid();
    let outcome = {
        let _runtime = rt.enter();
        async_bif::set_current_pid(caller.clone());
        let outcome = d
            .dispatch
            .dispatch(which_groups, &[atom_term("pg")], &caller)
            .expect("valid arguments arm the host trap");
        async_bif::clear_current_pid();
        outcome
    };
    let NativeOutcome::Trap(trap) = outcome else {
        panic!("an attributed host query must return a trap even when admission failed");
    };
    // Native trap completion wakes DREAM's scheduler through the VM wake
    // registry, not this test executor's task waker. Let the already-ready
    // admission failure publish before the test polls the trap directly.
    rt.block_on(async {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    });
    let error = rt
        .block_on(trap)
        .expect_err("HostGone is reported when the parked process resumes");
    assert_eq!(error.class, dreamvm_error::Class::Error);
}
