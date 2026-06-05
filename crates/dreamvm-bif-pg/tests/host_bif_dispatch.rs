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

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_pg::PgHostBifDispatch;
use dreamvm_host_runtime::PgHostHandle;
use dreamvm_term::{AtomIndex, Pid as DreamPid, Repr, Term};
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};
use tokio::runtime::Runtime;

const HOST_NODE: &str = "dream@127.0.0.1";
const COOKIE: &str = "test_cookie";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn erl_atom(name: &str) -> ErlAtom {
    ErlAtom::from_utf8(name.as_bytes()).expect("valid atom")
}

/// A DREAM atom term (the `Scope` / atom-`Group` argument shape).
fn atom_term(name: &str) -> Term {
    Term(Repr::Atom(AtomIndex::pack(erl_atom(name), 0, 0)))
}

/// A DREAM binary term (the common Phoenix.PubSub group-name shape).
fn binary_term(s: &str) -> Term {
    Term(Repr::Binary(s.as_bytes().to_vec()))
}

/// A DREAM pid term carrying the host node's name, so `PgHost::ensure_local`
/// accepts it -- exactly what a real DREAM pid on this node carries.
fn local_pid_term(id: u32) -> Term {
    Term(Repr::Pid(DreamPid::new(ErlPid::new(
        erl_atom(HOST_NODE),
        id,
        0,
        1,
    ))))
}

/// The underlying `erly_symbols::Pid` for a local pid term (for result asserts).
fn local_pid(id: u32) -> ErlPid {
    ErlPid::new(erl_atom(HOST_NODE), id, 0, 1)
}

/// A multi-thread runtime so the synchronous `block_on` inside the handle's
/// query path does not deadlock the worker that also runs the host task.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

/// Spawn a real host task and wrap it in a host-backed BIF dispatch table.
fn dispatch(rt: &Runtime) -> (PgHostBifDispatch, PgHostHandle, Arc<AtomTable>) {
    let atom_table = Arc::new(AtomTable::new(256));
    let (handle, _events, _outbound) =
        PgHostHandle::spawn(HOST_NODE, COOKIE, erl_atom("pg"), rt.handle().clone())
            .expect("host task spawns");
    let d = PgHostBifDispatch::new(handle.clone(), Arc::clone(&atom_table), erl_atom(HOST_NODE));
    (d, handle, atom_table)
}

/// Decode a DREAM list of pid terms into the underlying pids.
fn pid_list(term: &Term) -> Vec<ErlPid> {
    let mut out = Vec::new();
    let mut cursor = term;
    loop {
        match &cursor.0 {
            Repr::Nil => return out,
            Repr::Cons(c) => {
                let Repr::Pid(p) = &c.0.0 else {
                    panic!("list element must be a pid, got {:?}", c.0);
                };
                out.push(p.inner().clone());
                cursor = &c.1;
            }
            other => panic!("expected a proper list, got {other:?}"),
        }
    }
}

fn lookup(d: &PgHostBifDispatch, f: &str, arity: u32) -> dreamvm_bif_pg::PgHostBifId {
    d.lookup("pg", f, arity)
        .unwrap_or_else(|| panic!("pg:{f}/{arity} must be a recognised host BIF"))
}

// ---------------------------------------------------------------------------
// Lookup surface
// ---------------------------------------------------------------------------

#[test]
fn host_lookup_covers_the_full_v05_surface() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);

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
    // Unknown MFAs are not host BIFs.
    assert!(d.lookup("pg", "join", 2).is_none());
    assert!(d.lookup("erlang", "self", 0).is_none());

    handle.shutdown();
}

// ---------------------------------------------------------------------------
// join / leave / get_members
// ---------------------------------------------------------------------------

#[test]
fn join_then_get_members_reflects_the_member() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);

    let join = lookup(&d, "join", 3);
    let get_members = lookup(&d, "get_members", 2);

    let pid = local_pid_term(1);
    let res = d
        .dispatch(join, &[atom_term("pg"), binary_term("topic:lobby"), pid])
        .expect("join ok");
    assert_eq!(res, atom_term("ok"));

    let members = d
        .dispatch(get_members, &[atom_term("pg"), binary_term("topic:lobby")])
        .expect("get_members ok");
    assert_eq!(pid_list(&members), vec![local_pid(1)]);

    handle.shutdown();
}

#[test]
fn join_list_of_pids_adds_all() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let get_members = lookup(&d, "get_members", 2);

    // Pid-or-list: hand a two-element list.
    let pids = Term(Repr::Cons(Box::new((
        local_pid_term(10),
        Term(Repr::Cons(Box::new((local_pid_term(11), Term(Repr::Nil))))),
    ))));
    d.dispatch(join, &[atom_term("pg"), atom_term("g"), pids])
        .expect("join list ok");

    let members = d
        .dispatch(get_members, &[atom_term("pg"), atom_term("g")])
        .expect("get_members");
    let mut got = pid_list(&members);
    got.sort();
    let mut want = vec![local_pid(10), local_pid(11)];
    want.sort();
    assert_eq!(got, want);

    handle.shutdown();
}

#[test]
fn leave_removes_the_member_and_reports_not_joined() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let leave = lookup(&d, "leave", 3);
    let get_members = lookup(&d, "get_members", 2);

    let pid = local_pid_term(2);
    d.dispatch(join, &[atom_term("pg"), atom_term("g"), pid.clone()])
        .expect("join");
    let res = d
        .dispatch(leave, &[atom_term("pg"), atom_term("g"), pid.clone()])
        .expect("leave ok");
    assert_eq!(res, atom_term("ok"));
    assert!(
        pid_list(
            &d.dispatch(get_members, &[atom_term("pg"), atom_term("g")])
                .unwrap()
        )
        .is_empty(),
        "member removed"
    );

    // Leaving again: the pid is no longer a member -> `not_joined`.
    let again = d
        .dispatch(leave, &[atom_term("pg"), atom_term("g"), pid])
        .expect("leave again ok");
    assert_eq!(again, atom_term("not_joined"));

    handle.shutdown();
}

#[test]
fn join_non_local_pid_is_an_error() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);

    // A pid on another node fails the host's ensure_local check. DREAM raises
    // error (currently with reason `badarg`; OTP raises error:{nolocal, Pid}
    // -- see join_non_local_pid_reason_matches_otp_nolocal, the Z3 oracle
    // finding routed to H1). This test pins only the class so it stays green
    // either way.
    let foreign = Term(Repr::Pid(DreamPid::new(ErlPid::new(
        erl_atom("other@127.0.0.1"),
        9,
        0,
        1,
    ))));
    let err = d
        .dispatch(join, &[atom_term("pg"), atom_term("g"), foreign])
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
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);

    // A non-pid/non-list arg is an error. DREAM raises error:badarg; OTP raises
    // error:function_clause (the join/3 head-guard miss) -- see
    // join_non_pid_arg_reason_matches_otp_function_clause (Z3 finding -> H1).
    let err = d
        .dispatch(
            join,
            &[atom_term("pg"), atom_term("g"), atom_term("notapid")],
        )
        .expect_err("non-pid arg is an error");
    assert_eq!(err.class, dreamvm_error::Class::Error);

    handle.shutdown();
}

// ---------------------------------------------------------------------------
// v0.5 Z3 oracle findings: two genuine DREAM-vs-OTP divergences in the join/3
// argument-validation error REASONS. Per ADR 0008 the pg oracle
// (tests/oracles/pg_oracle.toml) carries OTP's correct reasons; these tests
// assert DREAM matches them and are #[ignore]d until H1 fixes the reasons.
// When H1 lands, drop the #[ignore] and they become active regression guards.
// Do NOT "fix" these by changing the oracle to DREAM's wrong reason.
// ---------------------------------------------------------------------------

/// True if the exception value is the given atom.
fn reason_is_atom(exc: &dreamvm_error::Exception, name: &str) -> bool {
    matches!(&exc.value.0, Repr::Atom(a) if a.atom().as_str() == name)
}

/// True if the exception value is a `{nolocal, _}` tuple.
fn reason_is_nolocal_tuple(exc: &dreamvm_error::Exception) -> bool {
    match &exc.value.0 {
        Repr::Tuple(elems) if elems.len() == 2 => {
            matches!(&elems[0].0, Repr::Atom(a) if a.atom().as_str() == "nolocal")
        }
        _ => false,
    }
}

// H1 fixed the reason: a non-pid/non-list join arg misses the join/3 head guard
// and now raises error:function_clause (was error:badarg). Active regression
// guard -- reverting the fix makes this fail.
#[test]
fn join_non_pid_arg_reason_matches_otp_function_clause() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);

    let err = d
        .dispatch(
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

// H1 fixed the reason: a non-local pid passes the join/3 head guard, then
// ensure_local rejects it -> error:{nolocal, Pid} (was error:badarg). The
// offending pid is threaded through the typed HostRuntimeError::PidNotLocal, so
// the {nolocal, _} tuple carries the real pid. Active regression guard.
#[test]
fn join_non_local_pid_reason_matches_otp_nolocal() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);

    let foreign_pid = ErlPid::new(erl_atom("other@127.0.0.1"), 9, 0, 1);
    let foreign = Term(Repr::Pid(DreamPid::new(foreign_pid.clone())));
    let err = d
        .dispatch(join, &[atom_term("pg"), atom_term("g"), foreign])
        .expect_err("non-local pid is an error");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    assert!(
        reason_is_nolocal_tuple(&err),
        "OTP 28.3: pg:join(s, g, NonLocalPid) -> error:{{nolocal, Pid}}; DREAM gave reason {:?}",
        err.value
    );
    // The {nolocal, Bad} tuple carries the offending pid itself (ensure_local's
    // erlang:error({nolocal, Bad})), not a placeholder.
    if let Repr::Tuple(elems) = &err.value.0
        && let Repr::Pid(p) = &elems[1].0
    {
        assert_eq!(
            p.inner(),
            &foreign_pid,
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

// OTP's ensure_local walks the list and raises {nolocal, Bad} for the FIRST
// element that is non-pid OR non-local (pg.erl:657-668, verified live against
// OTP 28.3: pg:join(s, g, [self(), an_atom]) -> {nolocal, an_atom}). For
// [NonLocalPid, an_atom] the FIRST bad is the non-local pid, so the reason must
// be {nolocal, NonLocalPid} -- NOT {nolocal, an_atom}. extract_pids scans in
// list order and reports the first non-pid-or-non-local element.
#[test]
fn join_list_first_bad_in_order_is_the_nolocal_reason() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);

    // [NonLocalPid, an_atom]: the non-local pid comes first, so it is Bad.
    let foreign_pid = ErlPid::new(erl_atom("other@127.0.0.1"), 9, 0, 1);
    let foreign = Term(Repr::Pid(DreamPid::new(foreign_pid.clone())));
    let list = Term(Repr::Cons(Box::new((
        foreign,
        Term(Repr::Cons(Box::new((
            atom_term("an_atom"),
            Term(Repr::Nil),
        )))),
    ))));
    let err = d
        .dispatch(join, &[atom_term("pg"), atom_term("g"), list])
        .expect_err("a non-local pid in the list is an error");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    assert!(reason_is_nolocal_tuple(&err), "got {:?}", err.value);
    match &err.value.0 {
        Repr::Tuple(elems) => match &elems[1].0 {
            Repr::Pid(p) => assert_eq!(
                p.inner(),
                &foreign_pid,
                "first bad in list order is the non-local pid, not the trailing atom"
            ),
            other => panic!("expected the non-local pid as Bad, got {other:?}"),
        },
        _ => unreachable!(),
    }

    // Mirror: [LocalPid, an_atom] -- the local pid is fine, so the FIRST bad is
    // the atom -> {nolocal, an_atom}.
    let local = local_pid_term(1);
    let list2 = Term(Repr::Cons(Box::new((
        local,
        Term(Repr::Cons(Box::new((
            atom_term("an_atom"),
            Term(Repr::Nil),
        )))),
    ))));
    let err2 = d
        .dispatch(join, &[atom_term("pg"), atom_term("g"), list2])
        .expect_err("a non-pid element is an error");
    assert!(reason_is_nolocal_tuple(&err2), "got {:?}", err2.value);
    match &err2.value.0 {
        Repr::Tuple(elems) => assert!(
            matches!(&elems[1].0, Repr::Atom(a) if a.atom().as_str() == "an_atom"),
            "first bad after a local pid is the trailing atom, got {:?}",
            elems[1]
        ),
        _ => unreachable!(),
    }

    handle.shutdown();
}

// ---------------------------------------------------------------------------
// monitor_scope / monitor / demonitor
// ---------------------------------------------------------------------------

#[test]
fn monitor_scope_returns_ref_and_snapshot_map() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let monitor_scope = lookup(&d, "monitor_scope", 1);

    // Pre-populate one group so the snapshot is non-empty.
    d.dispatch(join, &[atom_term("pg"), atom_term("g"), local_pid_term(1)])
        .expect("join");

    let result = d
        .dispatch(monitor_scope, &[atom_term("pg")])
        .expect("monitor_scope ok");
    let Repr::Tuple(elems) = &result.0 else {
        panic!("monitor_scope returns a 2-tuple, got {result:?}");
    };
    assert_eq!(elems.len(), 2);
    assert!(
        matches!(elems[0].0, Repr::Ref(_)),
        "first element is a reference"
    );
    let Repr::Map(pairs) = &elems[1].0 else {
        panic!("second element is a snapshot map, got {:?}", elems[1]);
    };
    assert_eq!(pairs.len(), 1, "one group in the snapshot");
    assert_eq!(pairs[0].0, atom_term("g"));
    assert_eq!(pid_list(&pairs[0].1), vec![local_pid(1)]);

    handle.shutdown();
}

#[test]
fn monitor_returns_ref_and_member_list() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let monitor = lookup(&d, "monitor", 2);

    d.dispatch(join, &[atom_term("pg"), atom_term("g"), local_pid_term(5)])
        .expect("join");

    let result = d
        .dispatch(monitor, &[atom_term("pg"), atom_term("g")])
        .expect("monitor ok");
    let Repr::Tuple(elems) = &result.0 else {
        panic!("monitor returns a 2-tuple, got {result:?}");
    };
    assert!(matches!(elems[0].0, Repr::Ref(_)), "first element is a ref");
    assert_eq!(pid_list(&elems[1]), vec![local_pid(5)]);

    handle.shutdown();
}

#[test]
fn demonitor_always_returns_ok() {
    // OTP 29.0.1: pg:demonitor/2 always returns ok (idempotent via
    // data_publisher:unsubscribe + flush/1). OTP 28 returned false on
    // the second call; DREAM follows OTP 29.
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let monitor_scope = lookup(&d, "monitor_scope", 1);
    let demonitor = lookup(&d, "demonitor", 2);

    let result = d
        .dispatch(monitor_scope, &[atom_term("pg")])
        .expect("monitor_scope");
    let Repr::Tuple(elems) = &result.0 else {
        unreachable!()
    };
    let ref_term = elems[0].clone();

    // First demonitor removes the subscription -> ok.
    let first = d
        .dispatch(demonitor, &[atom_term("pg"), ref_term.clone()])
        .expect("demonitor ok");
    assert_eq!(first, atom_term("ok"));
    // Second demonitor of the same ref -> ok (OTP 29: idempotent).
    let second = d
        .dispatch(demonitor, &[atom_term("pg"), ref_term])
        .expect("demonitor again");
    assert_eq!(second, atom_term("ok"));

    handle.shutdown();
}

#[test]
fn demonitor_non_ref_arg_raises_badarg() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let demonitor = lookup(&d, "demonitor", 2);

    let err = d
        .dispatch(demonitor, &[atom_term("pg"), atom_term("notaref")])
        .expect_err("non-ref arg is badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);

    handle.shutdown();
}

// ---------------------------------------------------------------------------
// which_groups / get_local_members error shapes
// ---------------------------------------------------------------------------

#[test]
fn which_groups_lists_groups_with_members() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let join = lookup(&d, "join", 3);
    let which_groups = lookup(&d, "which_groups", 1);

    d.dispatch(
        join,
        &[atom_term("pg"), atom_term("alpha"), local_pid_term(1)],
    )
    .expect("join");
    let groups = d
        .dispatch(which_groups, &[atom_term("pg")])
        .expect("which_groups");
    // One group, the one we joined.
    let Repr::Cons(c) = &groups.0 else {
        panic!("which_groups returns a non-empty list, got {groups:?}");
    };
    assert_eq!(c.0, atom_term("alpha"));
    assert!(matches!(c.1.0, Repr::Nil), "exactly one group");

    handle.shutdown();
}

#[test]
fn get_members_non_atom_scope_yields_empty_list() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let get_members = lookup(&d, "get_members", 2);

    // OTP's get_members/2 has no is_atom guard: a non-atom Scope yields [].
    let res = d
        .dispatch(get_members, &[binary_term("not_an_atom"), atom_term("g")])
        .expect("non-atom scope yields []");
    assert!(matches!(res.0, Repr::Nil));

    handle.shutdown();
}

#[test]
fn which_groups_non_atom_scope_raises_function_clause() {
    let rt = runtime();
    let (d, handle, _at) = dispatch(&rt);
    let which_groups = lookup(&d, "which_groups", 1);

    // OTP's which_groups/1 has a `when is_atom(Scope)` clause guard.
    let err = d
        .dispatch(which_groups, &[binary_term("not_an_atom")])
        .expect_err("non-atom scope is function_clause");
    assert_eq!(err.class, dreamvm_error::Class::Error);

    handle.shutdown();
}
