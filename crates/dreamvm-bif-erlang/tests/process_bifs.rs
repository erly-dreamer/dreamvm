//! Unit tests for process-state BIFs added in v0.5 Phase 2 batch 5:
//! `erlang:group_leader/0`, `erlang:group_leader/2`,
//! `erlang:garbage_collect/0`, `erlang:garbage_collect/1`.
//!
//! All tests drive the BIF bodies directly via the `ProcessBifTable`
//! (same pattern as the in-module `#[cfg(test)]` tests in process.rs)
//! rather than through the full interpreter stack, so they are fast and
//! deterministic.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::ProcessBifTable;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_term::{Pid, Ref as DreamRef, ReprView, Term};

// `erly_symbols` needed for atom_term helper below.

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_table() -> ProcessTable {
    ProcessTable::new(Arc::new(AtomTable::default()))
}

/// Spawn a new process in the table and return a `Pid` wrapper.
fn spawn_in(table: &mut ProcessTable) -> Pid {
    Pid::new(table.spawn(SpawnOpts::default()))
}

/// Construct a `Pid` with a very high serial number that is guaranteed
/// not to be in any freshly-created `ProcessTable`. Used to simulate a
/// dead pid without having to first insert and then remove a process.
fn dead_pid() -> Pid {
    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("static atom");
    // serial=9999 is far beyond what the table generates in a unit test.
    Pid::new(erly_symbols::Pid::new(node, 1, 9999, 0))
}

fn dispatch(
    bif_table: &ProcessBifTable,
    module: &str,
    func: &str,
    arity: u32,
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, dreamvm_error::Exception> {
    let idx = bif_table
        .lookup(module, func, arity)
        .unwrap_or_else(|| panic!("BIF {module}:{func}/{arity} not found in ProcessBifTable"));
    bif_table
        .dispatch(idx, caller, args, table)
        .into_sync_result()
}

// ---------------------------------------------------------------------------
// erlang:group_leader/0
// ---------------------------------------------------------------------------

#[test]
fn group_leader_0_returns_self_when_unset() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let result = dispatch(&table, "erlang", "group_leader", 0, &caller, &[], &mut pt)
        .expect("group_leader/0 must not raise");

    // When group_leader is None (unset), the BIF returns self().
    match result.view() {
        ReprView::Pid(p) => assert_eq!(
            p.inner(),
            caller.inner(),
            "unset group_leader must return self()"
        ),
        other => panic!("expected Pid, got {other:?}"),
    }
}

#[test]
fn group_leader_0_returns_set_leader() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let leader = spawn_in(&mut pt);

    // Set the GL via group_leader/2.
    let leader_term = Term::pid(leader.clone());
    let caller_term = Term::pid(caller.clone());
    dispatch(
        &table,
        "erlang",
        "group_leader",
        2,
        &caller,
        &[leader_term, caller_term],
        &mut pt,
    )
    .expect("group_leader/2 must not raise");

    // group_leader/0 should now return the set leader.
    let result = dispatch(&table, "erlang", "group_leader", 0, &caller, &[], &mut pt)
        .expect("group_leader/0 must not raise after GL set");

    match result.view() {
        ReprView::Pid(p) => assert_eq!(
            p.inner(),
            leader.inner(),
            "group_leader/0 must return the set leader"
        ),
        other => panic!("expected Pid, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// erlang:group_leader/2
// ---------------------------------------------------------------------------

#[test]
fn group_leader_2_returns_true_on_success() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let leader = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    let leader_term = Term::pid(leader.clone());
    let target_term = Term::pid(target.clone());

    let result = dispatch(
        &table,
        "erlang",
        "group_leader",
        2,
        &caller,
        &[leader_term, target_term],
        &mut pt,
    )
    .expect("group_leader/2 must not raise");

    match result.view() {
        ReprView::Atom(a) => {
            assert_eq!(a.atom().as_str(), "true", "group_leader/2 must return true")
        }
        other => panic!("expected atom 'true', got {other:?}"),
    }
}

#[test]
fn group_leader_2_raises_badarg_for_non_pid_leader() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    let not_a_pid = Term::from(42_i64);
    let target_term = Term::pid(target.clone());

    let err = dispatch(
        &table,
        "erlang",
        "group_leader",
        2,
        &caller,
        &[not_a_pid, target_term],
        &mut pt,
    )
    .expect_err("group_leader/2 must raise badarg for non-pid leader");

    assert_eq!(
        err.class,
        dreamvm_error::Class::Error,
        "exception class must be error"
    );
}

#[test]
fn group_leader_2_raises_badarg_for_non_pid_target() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let leader = spawn_in(&mut pt);

    let leader_term = Term::pid(leader.clone());
    let not_a_pid = Term::from(42_i64);

    let err = dispatch(
        &table,
        "erlang",
        "group_leader",
        2,
        &caller,
        &[leader_term, not_a_pid],
        &mut pt,
    )
    .expect_err("group_leader/2 must raise badarg for non-pid target");

    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn group_leader_2_raises_badarg_for_dead_target() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let leader = spawn_in(&mut pt);
    let dead_target = dead_pid(); // not in the process table

    let leader_term = Term::pid(leader.clone());
    let dead_term = Term::pid(dead_target.clone());

    let err = dispatch(
        &table,
        "erlang",
        "group_leader",
        2,
        &caller,
        &[leader_term, dead_term],
        &mut pt,
    )
    .expect_err("group_leader/2 must raise badarg for a dead target pid");

    assert_eq!(err.class, dreamvm_error::Class::Error);
}

// ---------------------------------------------------------------------------
// erlang:garbage_collect/0
// ---------------------------------------------------------------------------

#[test]
fn garbage_collect_0_returns_true() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let result = dispatch(
        &table,
        "erlang",
        "garbage_collect",
        0,
        &caller,
        &[],
        &mut pt,
    )
    .expect("garbage_collect/0 must not raise");

    match result.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "true",
            "garbage_collect/0 must return true"
        ),
        other => panic!("expected atom 'true', got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// erlang:garbage_collect/1
// ---------------------------------------------------------------------------

#[test]
fn garbage_collect_1_returns_true_for_live_pid() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    let pid_term = Term::pid(target.clone());
    let result = dispatch(
        &table,
        "erlang",
        "garbage_collect",
        1,
        &caller,
        &[pid_term],
        &mut pt,
    )
    .expect("garbage_collect/1 must not raise for live pid");

    match result.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "true",
            "garbage_collect/1 must return true for live pid"
        ),
        other => panic!("expected atom 'true', got {other:?}"),
    }
}

#[test]
fn garbage_collect_1_returns_false_for_dead_pid() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dead = dead_pid(); // high serial, not in table

    let pid_term = Term::pid(dead.clone());
    let result = dispatch(
        &table,
        "erlang",
        "garbage_collect",
        1,
        &caller,
        &[pid_term],
        &mut pt,
    )
    .expect("garbage_collect/1 must not raise for dead pid");

    match result.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "false",
            "garbage_collect/1 must return false for dead pid"
        ),
        other => panic!("expected atom 'false', got {other:?}"),
    }
}

#[test]
fn garbage_collect_1_raises_badarg_for_non_pid() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let not_a_pid = Term::from(99_i64);
    let err = dispatch(
        &table,
        "erlang",
        "garbage_collect",
        1,
        &caller,
        &[not_a_pid],
        &mut pt,
    )
    .expect_err("garbage_collect/1 must raise badarg for non-pid");

    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn garbage_collect_0_arms_gc_request() {
    // Verify the flag is set on the caller after garbage_collect/0 runs.
    // This is the load-bearing new behaviour added in the bg-3 task: the
    // no-op stub returned true without touching any process state.
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    // Flag should start clear.
    assert!(
        pt.get(caller.inner()).unwrap().flags.gc_request.is_none(),
        "GC request should be clear before garbage_collect/0"
    );

    dispatch(
        &table,
        "erlang",
        "garbage_collect",
        0,
        &caller,
        &[],
        &mut pt,
    )
    .expect("garbage_collect/0 must not raise");

    // Flag should be armed after the BIF returns.
    assert!(
        pt.get(caller.inner()).unwrap().flags.gc_request.is_some(),
        "garbage_collect/0 should arm a GC request"
    );
}

#[test]
fn garbage_collect_1_arms_gc_request_on_target() {
    // Verify the flag is set on the target pid, not the caller.
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    assert!(
        pt.get(target.inner()).unwrap().flags.gc_request.is_none(),
        "target GC request should be clear before gc/1"
    );

    let pid_term = Term::pid(target.clone());
    dispatch(
        &table,
        "erlang",
        "garbage_collect",
        1,
        &caller,
        &[pid_term],
        &mut pt,
    )
    .expect("garbage_collect/1 must not raise");

    assert!(
        pt.get(target.inner()).unwrap().flags.gc_request.is_some(),
        "gc/1 should arm the target's GC request"
    );
    // Caller's flag must remain clear (we did not request GC on ourselves).
    assert!(
        pt.get(caller.inner()).unwrap().flags.gc_request.is_none(),
        "caller's GC request must remain clear after gc/1 on target"
    );
}

// ---------------------------------------------------------------------------
// process_info: initial_call
// ---------------------------------------------------------------------------

fn atom_term(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

#[test]
fn process_info_initial_call_returns_undefined_when_not_set() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let pid_term = Term::pid(caller.clone());
    let key = atom_term("initial_call");
    let result = dispatch(
        &table,
        "erlang",
        "process_info",
        2,
        &caller,
        &[pid_term, key],
        &mut pt,
    )
    .expect("process_info/2 initial_call must not raise");

    // {initial_call, undefined} when not set (root process).
    match result.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => match parts[1].view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "undefined",
                "initial_call must be undefined when not set"
            ),
            other => panic!("expected atom 'undefined', got {other:?}"),
        },
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

#[test]
fn process_info_initial_call_returns_mfa_when_set() {
    let atom_table = Arc::new(dreamvm_atom_table::AtomTable::default());
    let table = ProcessBifTable::new();
    let mut pt = ProcessTable::new(Arc::clone(&atom_table));
    let caller = Pid::new(pt.spawn(SpawnOpts::default()));

    // Manually set initial_call on the process (as drain_spawn_intents would).
    let m = atom_table.intern("my_module").expect("intern");
    let f = atom_table.intern("my_fun").expect("intern");
    if let Some(proc) = pt.get_mut(caller.inner()) {
        proc.initial_call = Some((m.clone(), f.clone(), 3u32));
    }

    let pid_term = Term::pid(caller.clone());
    let key = atom_term("initial_call");
    let result = dispatch(
        &table,
        "erlang",
        "process_info",
        2,
        &caller,
        &[pid_term, key],
        &mut pt,
    )
    .expect("process_info/2 initial_call must not raise");

    // {initial_call, {my_module, my_fun, 3}}
    match result.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => match parts[1].view() {
            ReprView::Tuple(mfa) if mfa.len() == 3 => {
                match mfa[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "my_module"),
                    other => panic!("expected atom mod, got {other:?}"),
                }
                match mfa[1].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "my_fun"),
                    other => panic!("expected atom fun, got {other:?}"),
                }
                match mfa[2].view() {
                    ReprView::Int(n) => assert_eq!(n, 3),
                    other => panic!("expected int arity, got {other:?}"),
                }
            }
            other => panic!("expected 3-tuple MFA, got {other:?}"),
        },
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// process_info: monitored_by
// ---------------------------------------------------------------------------

#[test]
fn process_info_monitored_by_returns_empty_list_when_none() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let pid_term = Term::pid(caller.clone());
    let key = atom_term("monitored_by");
    let result = dispatch(
        &table,
        "erlang",
        "process_info",
        2,
        &caller,
        &[pid_term, key],
        &mut pt,
    )
    .expect("process_info/2 monitored_by must not raise");

    match result.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => {
            assert!(
                matches!(parts[1].view(), ReprView::Nil),
                "monitored_by must be [] when no monitors are set"
            );
        }
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// process_info: backtrace + last_calls stubs
// ---------------------------------------------------------------------------

#[test]
fn process_info_backtrace_returns_tuple_with_binary() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let pid_term = Term::pid(caller.clone());
    let key = atom_term("backtrace");
    let result = dispatch(
        &table,
        "erlang",
        "process_info",
        2,
        &caller,
        &[pid_term, key],
        &mut pt,
    )
    .expect("process_info/2 backtrace must not raise");

    match result.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => {
            assert!(
                matches!(parts[1].view(), ReprView::Binary(_)),
                "backtrace value must be a binary"
            );
        }
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

#[test]
fn process_info_last_calls_returns_false_stub() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let pid_term = Term::pid(caller.clone());
    let key = atom_term("last_calls");
    let result = dispatch(
        &table,
        "erlang",
        "process_info",
        2,
        &caller,
        &[pid_term, key],
        &mut pt,
    )
    .expect("process_info/2 last_calls must not raise");

    match result.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => match parts[1].view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "false",
                "last_calls must return false when call history not enabled"
            ),
            other => panic!("expected atom 'false', got {other:?}"),
        },
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// erts_internal:flush_monitor_messages/3  (task #124)
// ---------------------------------------------------------------------------

/// Build a reference term from raw ids (no need for a running VM).
fn make_ref_term(lo: u32, hi: u32) -> Term {
    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("static node atom");
    let erl_ref = erly_symbols::Ref::new(node, 0, &[lo, hi, 0])
        .expect("Ref::new must succeed for valid inputs");
    Term::reference(DreamRef::new(erl_ref))
}

/// Build the atom `ok`.
fn atom_ok() -> Term {
    let a = erly_symbols::Atom::from_utf8(b"ok").expect("ok atom");
    Term::atom_indexed(dreamvm_term::AtomIndex::pack(a, 0, 0))
}

/// Build a `{'DOWN', Ref, process, Pid, normal}` tuple matching the target ref.
fn down_msg(ref_term: &Term, sender_pid: &Pid) -> Term {
    let tag = {
        let a = erly_symbols::Atom::from_utf8(b"DOWN").expect("DOWN atom");
        Term::atom_indexed(dreamvm_term::AtomIndex::pack(a, 0, 0))
    };
    let kind = {
        let a = erly_symbols::Atom::from_utf8(b"process").expect("process atom");
        Term::atom_indexed(dreamvm_term::AtomIndex::pack(a, 0, 0))
    };
    let reason = {
        let a = erly_symbols::Atom::from_utf8(b"normal").expect("normal atom");
        Term::atom_indexed(dreamvm_term::AtomIndex::pack(a, 0, 0))
    };
    Term::tuple(vec![
        tag,
        ref_term.clone(),
        kind,
        Term::pid(sender_pid.clone()),
        reason,
    ])
}

/// flush_monitor_messages with a matching DOWN in the mailbox returns Reply
/// and drains the message.
#[test]
fn flush_monitor_messages_drains_matching_down_and_returns_reply() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let sender = spawn_in(&mut pt);

    let ref_term = make_ref_term(1, 2);
    let msg = down_msg(&ref_term, &sender);

    // Push the DOWN message into the caller's mailbox via ProcessTable::send.
    pt.send(caller.inner(), msg);

    assert_eq!(
        pt.get(caller.inner()).unwrap().inbox.message_len(),
        1,
        "mailbox must have 1 message before flush"
    );

    let reply = atom_ok();
    let multi_false = {
        let a = erly_symbols::Atom::from_utf8(b"false").expect("false atom");
        Term::atom_indexed(dreamvm_term::AtomIndex::pack(a, 0, 0))
    };

    let result = dispatch(
        &bif_table,
        "erts_internal",
        "flush_monitor_messages",
        3,
        &caller,
        &[ref_term, multi_false, reply.clone()],
        &mut pt,
    )
    .expect("flush_monitor_messages must not raise");

    assert_eq!(
        result, reply,
        "flush_monitor_messages must return Reply when a DOWN was found"
    );
    assert_eq!(
        pt.get(caller.inner()).unwrap().inbox.message_len(),
        0,
        "matching DOWN must be removed from mailbox"
    );
}

/// flush_monitor_messages on an empty mailbox returns Reply.
#[test]
fn flush_monitor_messages_on_empty_mailbox_returns_reply() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let ref_term = make_ref_term(3, 4);
    let reply = atom_ok();
    let multi_false = {
        let a = erly_symbols::Atom::from_utf8(b"false").expect("false atom");
        Term::atom_indexed(dreamvm_term::AtomIndex::pack(a, 0, 0))
    };

    let result = dispatch(
        &bif_table,
        "erts_internal",
        "flush_monitor_messages",
        3,
        &caller,
        &[ref_term, multi_false, reply.clone()],
        &mut pt,
    )
    .expect("flush_monitor_messages must not raise on empty mailbox");

    assert_eq!(
        result, reply,
        "flush_monitor_messages must return Reply even when mailbox is empty"
    );
    assert_eq!(
        pt.get(caller.inner()).unwrap().inbox.message_len(),
        0,
        "empty mailbox must remain empty"
    );
}

/// flush_monitor_messages with Multi=true drains all matching messages,
/// leaving unrelated messages intact.
#[test]
fn flush_monitor_messages_multi_true_drains_all_matching() {
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let sender = spawn_in(&mut pt);

    let ref_term = make_ref_term(5, 6);
    // Push two matching DOWN messages.
    pt.send(caller.inner(), down_msg(&ref_term, &sender));
    pt.send(caller.inner(), down_msg(&ref_term, &sender));
    // Push one unrelated message (different ref).
    let other_ref = make_ref_term(7, 8);
    pt.send(caller.inner(), down_msg(&other_ref, &sender));

    assert_eq!(
        pt.get(caller.inner()).unwrap().inbox.message_len(),
        3,
        "mailbox must have 3 messages before flush"
    );

    let reply = atom_ok();
    let multi_true = {
        let a = erly_symbols::Atom::from_utf8(b"true").expect("true atom");
        Term::atom_indexed(dreamvm_term::AtomIndex::pack(a, 0, 0))
    };

    let result = dispatch(
        &bif_table,
        "erts_internal",
        "flush_monitor_messages",
        3,
        &caller,
        &[ref_term, multi_true, reply.clone()],
        &mut pt,
    )
    .expect("flush_monitor_messages must not raise");

    assert_eq!(
        result, reply,
        "must return Reply when messages were drained"
    );
    assert_eq!(
        pt.get(caller.inner()).unwrap().inbox.message_len(),
        1,
        "only the unrelated message must remain after Multi=true flush"
    );
}

// ---------------------------------------------------------------------------
// erlang:suspend_process/1, resume_process/1, erts_internal:suspend_process/2
//
// Per-suspender nested suspend-count model (OTP parity, Audit round 2).
//
// OTP keeps a per-suspender suspend monitor with a count
// (`ErtsMonitorSuspend`): repeated suspends by the same caller increment that
// caller's count; `resume_process` decrements the *caller's* count and
// `badarg`s if the caller is not currently suspending the target; the target
// is scheduler-suspended while ANY suspender's count is > 0. These tests drive
// the real BIFs via `ProcessBifTable` against a real `ProcessTable`, asserting
// on the observable status / suspend-count, not on a mock.
//
// OTP source: `erts/emulator/beam/erl_process.c`
//   `erts_internal_suspend_process_2` / `resume_process_1`.
// ---------------------------------------------------------------------------

use dreamvm_process::ProcessStatus;

/// Build a proper Erlang list term from the given elements.
fn list_term(elems: &[Term]) -> Term {
    let mut acc = Term::nil();
    for e in elems.iter().rev() {
        acc = Term::cons(e.clone(), acc);
    }
    acc
}

/// Suspend `target` once via the registered `erlang:suspend_process/1` BIF,
/// asserting it returned `true`.
fn suspend_once(bif_table: &ProcessBifTable, caller: &Pid, target: &Pid, pt: &mut ProcessTable) {
    let res = dispatch(
        bif_table,
        "erlang",
        "suspend_process",
        1,
        caller,
        &[Term::pid(target.clone())],
        pt,
    )
    .expect("suspend_process/1 must not raise");
    assert!(is_true(&res), "suspend_process/1 returns true, got {res:?}");
}

fn is_true(t: &Term) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "true")
}

#[test]
fn suspend_twice_then_one_resume_keeps_target_suspended() {
    // (a) P1 suspends target x2; one resume by P1 leaves it suspended; the
    // second resume makes it schedulable. Mirrors OTP's nested count.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let p1 = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    suspend_once(&bif_table, &p1, &target, &mut pt);
    suspend_once(&bif_table, &p1, &target, &mut pt);

    assert_eq!(
        pt.get(target.inner()).unwrap().suspend_count(),
        2,
        "two suspends by the same caller accumulate a count of 2"
    );
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Suspended,
        "target is scheduler-suspended while count > 0"
    );

    // First resume: count 2 -> 1, still suspended.
    let r1 = dispatch(
        &bif_table,
        "erlang",
        "resume_process",
        1,
        &p1,
        &[Term::pid(target.clone())],
        &mut pt,
    )
    .expect("resume_process/1 by the suspender must not raise");
    assert!(is_true(&r1));
    assert_eq!(pt.get(target.inner()).unwrap().suspend_count(), 1);
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Suspended,
        "one resume of a doubly-suspended target leaves it suspended"
    );

    // Second resume: count 1 -> 0, now schedulable.
    let r2 = dispatch(
        &bif_table,
        "erlang",
        "resume_process",
        1,
        &p1,
        &[Term::pid(target.clone())],
        &mut pt,
    )
    .expect("second resume must not raise");
    assert!(is_true(&r2));
    assert_eq!(pt.get(target.inner()).unwrap().suspend_count(), 0);
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Runnable,
        "the matching number of resumes makes the target schedulable again"
    );
    assert!(
        pt.pending_wakeups.contains(target.inner()),
        "resuming to zero re-enqueues the target for scheduling"
    );
}

#[test]
fn two_suspenders_resume_independently() {
    // (b) P1 and P2 each suspend the target; the target is schedulable only
    // when BOTH suspenders have resumed (each down to its own count).
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let p1 = spawn_in(&mut pt);
    let p2 = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    suspend_once(&bif_table, &p1, &target, &mut pt);
    suspend_once(&bif_table, &p2, &target, &mut pt);
    assert_eq!(
        pt.get(target.inner()).unwrap().suspend_count(),
        2,
        "two distinct suspenders contribute one each"
    );

    // P1 resumes: target still held by P2.
    dispatch(
        &bif_table,
        "erlang",
        "resume_process",
        1,
        &p1,
        &[Term::pid(target.clone())],
        &mut pt,
    )
    .expect("P1 resume must not raise");
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Suspended,
        "target stays suspended while P2 still suspends it"
    );

    // P2 resumes: now schedulable.
    dispatch(
        &bif_table,
        "erlang",
        "resume_process",
        1,
        &p2,
        &[Term::pid(target.clone())],
        &mut pt,
    )
    .expect("P2 resume must not raise");
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Runnable,
        "target schedulable only once BOTH suspenders reach zero"
    );
}

#[test]
fn resume_by_non_suspender_is_badarg() {
    // (c) A process that never suspended the target cannot resume it: badarg.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let p1 = spawn_in(&mut pt);
    let p2 = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    suspend_once(&bif_table, &p1, &target, &mut pt);

    let err = dispatch(
        &bif_table,
        "erlang",
        "resume_process",
        1,
        &p2,
        &[Term::pid(target.clone())],
        &mut pt,
    )
    .expect_err("resume by a non-suspender must raise badarg");
    assert!(
        format!("{err:?}").contains("badarg"),
        "expected badarg, got {err:?}"
    );
    // The non-suspender's failed resume must NOT have touched P1's count.
    assert_eq!(
        pt.get(target.inner()).unwrap().suspend_count(),
        1,
        "a badarg resume leaves the legitimate suspender's count intact"
    );
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Suspended
    );
}

#[test]
fn resume_never_suspended_target_is_badarg() {
    // A live target nobody is suspending -> resume is badarg (no prior suspend).
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let p1 = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    let err = dispatch(
        &bif_table,
        "erlang",
        "resume_process",
        1,
        &p1,
        &[Term::pid(target.clone())],
        &mut pt,
    )
    .expect_err("resume without a prior suspend must raise badarg");
    assert!(format!("{err:?}").contains("badarg"), "got {err:?}");
}

#[test]
fn unless_suspending_noops_a_repeat_for_same_caller() {
    // (d) erts_internal:suspend_process/2 with [unless_suspending] returns
    // false (no increment) when the caller already suspends the target.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let p1 = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    let opts = list_term(&[atom_term("unless_suspending")]);

    // First call: caller is not yet suspending -> true, count 1.
    let r1 = dispatch(
        &bif_table,
        "erts_internal",
        "suspend_process",
        2,
        &p1,
        &[Term::pid(target.clone()), opts.clone()],
        &mut pt,
    )
    .expect("erts_internal:suspend_process/2 must not raise");
    assert!(is_true(&r1), "first unless_suspending call suspends");
    assert_eq!(pt.get(target.inner()).unwrap().suspend_count(), 1);

    // Second call: caller already suspending -> false, count UNCHANGED.
    let r2 = dispatch(
        &bif_table,
        "erts_internal",
        "suspend_process",
        2,
        &p1,
        &[Term::pid(target.clone()), opts],
        &mut pt,
    )
    .expect("second call must not raise");
    assert!(
        matches!(r2.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
        "unless_suspending no-ops a repeat with false, got {r2:?}"
    );
    assert_eq!(
        pt.get(target.inner()).unwrap().suspend_count(),
        1,
        "unless_suspending must NOT increment the count on a repeat"
    );
}

#[test]
fn async_suspend_process_2_is_supported() {
    // (e) [asynchronous] must actually suspend and return a boolean -- NOT
    // `not_supported`. DREAM applies the suspend synchronously within the slot.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let p1 = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    let opts = list_term(&[atom_term("asynchronous")]);
    let res = dispatch(
        &bif_table,
        "erts_internal",
        "suspend_process",
        2,
        &p1,
        &[Term::pid(target.clone()), opts],
        &mut pt,
    )
    .expect("async suspend must not raise");
    assert!(
        is_true(&res),
        "async suspend returns true (not not_supported), got {res:?}"
    );
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Suspended,
        "async suspend actually suspends the target"
    );
}

#[test]
fn async_suspend_with_reply_tag_is_supported() {
    // {asynchronous, Tag} is also honoured (tag ignored in the sync model).
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let p1 = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    let tagged = Term::tuple(vec![atom_term("asynchronous"), atom_term("my_tag")]);
    let opts = list_term(&[tagged]);
    let res = dispatch(
        &bif_table,
        "erts_internal",
        "suspend_process",
        2,
        &p1,
        &[Term::pid(target.clone()), opts],
        &mut pt,
    )
    .expect("async suspend with tag must not raise");
    assert!(is_true(&res), "got {res:?}");
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Suspended
    );
}

#[test]
fn suspend_self_is_badarg() {
    // (f) Suspending self raises badarg (the caller could never resume itself).
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let err = dispatch(
        &bif_table,
        "erlang",
        "suspend_process",
        1,
        &caller,
        &[Term::pid(caller.clone())],
        &mut pt,
    )
    .expect_err("suspend self must raise badarg");
    assert!(format!("{err:?}").contains("badarg"), "got {err:?}");
}

#[test]
fn suspend_dead_pid_is_badarg() {
    // (f) Suspending a dead pid raises badarg.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dead = dead_pid();

    let err = dispatch(
        &bif_table,
        "erlang",
        "suspend_process",
        1,
        &caller,
        &[Term::pid(dead)],
        &mut pt,
    )
    .expect_err("suspend dead pid must raise badarg");
    assert!(format!("{err:?}").contains("badarg"), "got {err:?}");
}

#[test]
fn suspender_exit_releases_its_suspends() {
    // When a suspender exits, its outstanding suspends are released so the
    // target is not wedged off the run queue forever. Mirrors OTP collapsing
    // the dying process's origin suspend monitors.
    let bif_table = ProcessBifTable::new();
    let mut pt = make_table();
    let p1 = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    suspend_once(&bif_table, &p1, &target, &mut pt);
    suspend_once(&bif_table, &p1, &target, &mut pt); // nested x2
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Suspended
    );

    // P1 dies: it was the only suspender, so the target must be released
    // regardless of its nested count.
    pt.exit_process(p1.inner(), dreamvm_process::ExitReason::Kill);

    assert_eq!(
        pt.get(target.inner()).unwrap().suspend_count(),
        0,
        "a dead suspender's nested count is fully released"
    );
    assert_eq!(
        pt.get(target.inner()).unwrap().status,
        ProcessStatus::Runnable,
        "the target becomes schedulable once its only suspender exits"
    );
}

// ---------------------------------------------------------------------------
// erts_internal:process_display/2
//
// Backs `erlang:process_display/2`. Writes the target process's stack
// backtrace to stderr and returns `true`. The BIF returns the bare atoms
// `badopt` / `badarg` (the Erlang wrapper converts `badopt` to a `badarg`
// raise) rather than raising directly, so these tests assert on the returned
// atom -- the same convention as the other erts_internal helpers.
//
// OTP: `erts/emulator/beam/erl_bif_info.c` `erts_internal_process_display_2`.
// ---------------------------------------------------------------------------

/// Asserts the term is the named atom.
fn assert_atom(term: &Term, expected: &str) {
    match term.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), expected, "wrong atom returned"),
        other => panic!("expected atom {expected:?}, got {other:?}"),
    }
}

#[test]
fn process_display_self_backtrace_returns_true() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    // Give the target a spawn point so the dump has a real MFA to print.
    let m = pt.atom_table().intern("my_mod").unwrap();
    let f = pt.atom_table().intern("init").unwrap();
    pt.get_mut(caller.inner()).unwrap().initial_call = Some((m, f, 0));

    let pid_term = Term::pid(caller.clone());
    let result = dispatch(
        &table,
        "erts_internal",
        "process_display",
        2,
        &caller,
        &[pid_term, atom_term("backtrace")],
        &mut pt,
    )
    .expect("process_display(self, backtrace) must not raise");

    // Writes the backtrace to stderr (observed manually / captured by the
    // test harness) and returns the atom `true`.
    assert_atom(&result, "true");
}

#[test]
fn process_display_unknown_type_returns_badopt() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let pid_term = Term::pid(caller.clone());
    let result = dispatch(
        &table,
        "erts_internal",
        "process_display",
        2,
        &caller,
        &[pid_term, atom_term("not_backtrace")],
        &mut pt,
    )
    .expect("process_display returns the badopt atom, not a raise");

    // OTP: `Type =/= backtrace` -> `am_badopt` (erlang:process_display/2
    // converts this to a badarg raise).
    assert_atom(&result, "badopt");
}

#[test]
fn process_display_dead_pid_returns_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dead = dead_pid();

    let result = dispatch(
        &table,
        "erts_internal",
        "process_display",
        2,
        &caller,
        &[Term::pid(dead), atom_term("backtrace")],
        &mut pt,
    )
    .expect("process_display returns the badarg atom, not a raise");

    // OTP: a dead/exiting target yields badarg.
    assert_atom(&result, "badarg");
}

#[test]
fn process_display_non_pid_returns_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let result = dispatch(
        &table,
        "erts_internal",
        "process_display",
        2,
        &caller,
        &[atom_term("not_a_pid"), atom_term("backtrace")],
        &mut pt,
    )
    .expect("process_display returns the badarg atom, not a raise");

    assert_atom(&result, "badarg");
}

// ---------------------------------------------------------------------------
// erlang:spawn_monitor/3  (BIF surface gap-fill)
//
// OTP `erts/preloaded/src/erlang.erl`:
//   spawn_monitor(M, F, A) when is_atom(M), is_atom(F), is_list(A) ->
//       erlang:spawn_opt(M, F, A, [monitor]);
//   spawn_monitor(M, F, A) -> badarg_with_info([M, F, A]).
//
// Returns {Pid, MonitorRef}; the monitor is established atomically at spawn
// (no race window), so an immediate child exit still delivers a DOWN carrying
// the returned ref.
// ---------------------------------------------------------------------------

#[test]
fn spawn_monitor_3_is_registered_in_the_bif_table() {
    // Failing-first guard: before the gap-fill, the registry has no
    // erlang:spawn_monitor/3 entry and this lookup is None.
    let table = ProcessBifTable::new();
    assert!(
        table.lookup("erlang", "spawn_monitor", 3).is_some(),
        "erlang:spawn_monitor/3 must be registered in the ProcessBifTable"
    );
}

#[test]
fn spawn_monitor_3_returns_pid_ref_tuple_and_records_monitor() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let result = dispatch(
        &table,
        "erlang",
        "spawn_monitor",
        3,
        &caller,
        &[atom_term("lists"), atom_term("seq"), list_term(&[])],
        &mut pt,
    )
    .expect("spawn_monitor/3 must not raise on valid M, F, A");

    // Shape: {Pid, Ref}.
    let (child_pid, mref) = match result.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => {
            let pid = match parts[0].view() {
                ReprView::Pid(p) => p.inner().clone(),
                other => panic!("element 1 must be a pid, got {other:?}"),
            };
            let r = match parts[1].view() {
                ReprView::Ref(r) => r.inner().clone(),
                other => panic!("element 2 must be a reference, got {other:?}"),
            };
            (pid, r)
        }
        other => panic!("spawn_monitor/3 must return a 2-tuple {{Pid, Ref}}, got {other:?}"),
    };

    // The caller (observer) records the returned ref in monitors_out, and the
    // child (target) records the symmetric monitors_in entry -- the monitor is
    // wired at spawn, not lazily.
    let caller_proc = pt.get(caller.inner()).expect("caller in table");
    assert!(
        caller_proc
            .rare_opt()
            .is_some_and(|r| r.monitors_out.contains_key(&mref)),
        "caller must hold the returned ref in monitors_out (atomic monitor)"
    );
    let child_proc = pt.get(&child_pid).expect("child in table");
    assert!(
        child_proc
            .rare_opt()
            .is_some_and(|r| r.monitors_in.contains_key(&mref)),
        "child must hold the symmetric monitors_in entry"
    );
}

#[test]
fn spawn_monitor_3_child_exit_delivers_down_with_returned_ref() {
    use dreamvm_process::{ExitReason, Signal};

    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let result = dispatch(
        &table,
        "erlang",
        "spawn_monitor",
        3,
        &caller,
        &[atom_term("erlang"), atom_term("apply"), list_term(&[])],
        &mut pt,
    )
    .expect("spawn_monitor/3 must not raise");

    let (child_pid, mref) = match result.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => {
            let pid = match parts[0].view() {
                ReprView::Pid(p) => p.inner().clone(),
                _ => panic!("expected pid"),
            };
            let r = match parts[1].view() {
                ReprView::Ref(r) => r.inner().clone(),
                _ => panic!("expected ref"),
            };
            (pid, r)
        }
        _ => panic!("expected {{Pid, Ref}}"),
    };

    // The atomic-monitor property: the child exits and the caller observes a
    // DOWN carrying the *exact* ref that spawn_monitor/3 returned. Because the
    // monitor was established at spawn, even an immediate exit cannot race
    // ahead of the monitor registration.
    pt.exit_process(&child_pid, ExitReason::Normal);

    let caller_proc = pt.get_mut(caller.inner()).expect("caller in table");
    let down = caller_proc
        .next_signal()
        .expect("caller must have a queued DOWN signal after child exit");
    match down {
        Signal::Down {
            ref_id,
            object: dreamvm_process::MonitorObject::Pid(pid),
            ..
        } => {
            assert_eq!(
                ref_id, mref,
                "DOWN must carry the ref returned by spawn_monitor/3"
            );
            assert_eq!(pid.inner(), &child_pid, "DOWN must name the child pid");
        }
        other => panic!("expected Signal::Down, got {other:?}"),
    }
}

#[test]
fn spawn_monitor_3_non_atom_module_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    // M is an integer, not an atom -> error:badarg (OTP badarg_with_info).
    let err = dispatch(
        &table,
        "erlang",
        "spawn_monitor",
        3,
        &caller,
        &[Term::int(42), atom_term("seq"), list_term(&[])],
        &mut pt,
    )
    .expect_err("spawn_monitor/3 with non-atom M must raise");
    assert_eq!(
        err.class,
        dreamvm_error::Class::Error,
        "must be an error-class exception"
    );
}

#[test]
fn spawn_monitor_3_non_list_args_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    // A is an atom, not a list -> error:badarg.
    let err = dispatch(
        &table,
        "erlang",
        "spawn_monitor",
        3,
        &caller,
        &[
            atom_term("lists"),
            atom_term("seq"),
            atom_term("not_a_list"),
        ],
        &mut pt,
    )
    .expect_err("spawn_monitor/3 with non-list A must raise");
    assert_eq!(
        err.class,
        dreamvm_error::Class::Error,
        "must be an error-class exception"
    );
}

// ---------------------------------------------------------------------------
// erlang:start_timer/send_after -- the OTP upper time-bound (ERTS_MONOTONIC_END)
//
// OTP 29.0.1 rejects a relative `Time` (or an absolute deadline) that would
// place the timer past `ERTS_MONOTONIC_END` with `error:badarg`
// (`fvalue = am_time`), NOT a silently-saturated never-firing timer. Verified
// against the mise-pinned OTP: `erlang:system_info(end_time)` converted to
// milliseconds is 8_646_911_283_000, and
//   erlang:start_timer(8_646_911_283_001, self(), x, [{abs,true}])  -> badarg
//   erlang:start_timer(8_646_911_283_000, self(), x, [{abs,true}])  -> ref
// For the relative form OTP checks `now + Time` against the same end, so a
// relative `Time` well past the end span raises while ordinary delays succeed.
//
// OTP source: `erl_hl_timer.c::parse_timeout_pos` (the
// `t > ERTS_MONOTONIC_TO_MSEC(ERTS_MONOTONIC_END) -> return 1` arm, which the
// BIFs turn into `BADARG` with `fvalue = am_time`).
// ---------------------------------------------------------------------------

/// OTP `ERTS_MONOTONIC_TO_MSEC(ERTS_MONOTONIC_END)` for the pinned build,
/// measured via `erlang:convert_time_unit(erlang:system_info(end_time),
/// native, millisecond)`. Keep in sync with the constant in
/// `dreamvm-bif-erlang::process`.
const OTP_MONOTONIC_END_MS: i64 = 8_646_911_283_000;

fn assert_badarg(err: &dreamvm_error::Exception, ctx: &str) {
    assert_eq!(
        err.class,
        dreamvm_error::Class::Error,
        "{ctx}: must be an error-class exception"
    );
    match err.value.view() {
        ReprView::Atom(a) => {
            assert_eq!(a.atom().as_str(), "badarg", "{ctx}: reason must be badarg")
        }
        other => panic!("{ctx}: reason must be the badarg atom, got {other:?}"),
    }
}

fn abs_true_opts() -> Term {
    Term::cons(
        Term::tuple(vec![atom_term("abs"), atom_term("true")]),
        Term::nil(),
    )
}

#[test]
fn start_timer_3_over_monotonic_end_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    // A relative delay far past ERTS_MONOTONIC_END (~274 years): OTP badarg.
    let err = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[
            Term::from(OTP_MONOTONIC_END_MS + 1_000_000),
            dest,
            atom_term("x"),
        ],
        &mut pt,
    )
    .expect_err("start_timer/3 past ERTS_MONOTONIC_END must raise badarg");
    assert_badarg(&err, "start_timer/3 over-limit");
}

#[test]
fn send_after_3_over_monotonic_end_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let err = dispatch(
        &table,
        "erlang",
        "send_after",
        3,
        &caller,
        &[
            Term::from(OTP_MONOTONIC_END_MS + 1_000_000),
            dest,
            atom_term("x"),
        ],
        &mut pt,
    )
    .expect_err("send_after/3 past ERTS_MONOTONIC_END must raise badarg");
    assert_badarg(&err, "send_after/3 over-limit");
}

#[test]
fn start_timer_4_abs_over_monotonic_end_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    // An ABSOLUTE deadline one ms past the fixed end boundary: OTP badarg.
    let err = dispatch(
        &table,
        "erlang",
        "start_timer",
        4,
        &caller,
        &[
            Term::from(OTP_MONOTONIC_END_MS + 1),
            dest,
            atom_term("x"),
            abs_true_opts(),
        ],
        &mut pt,
    )
    .expect_err("start_timer/4 {abs,true} past end must raise badarg");
    assert_badarg(&err, "start_timer/4 abs over-limit");
}

#[test]
fn send_after_4_abs_over_monotonic_end_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let err = dispatch(
        &table,
        "erlang",
        "send_after",
        4,
        &caller,
        &[
            Term::from(OTP_MONOTONIC_END_MS + 1),
            dest,
            atom_term("x"),
            abs_true_opts(),
        ],
        &mut pt,
    )
    .expect_err("send_after/4 {abs,true} past end must raise badarg");
    assert_badarg(&err, "send_after/4 abs over-limit");
}

#[test]
fn start_timer_4_abs_at_monotonic_end_succeeds() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    // The boundary itself is INCLUSIVE in OTP (`t > END -> badarg`), so a
    // deadline exactly at END must return a ref. Cancel it so the test leaves
    // no live far-future timer behind.
    let r = dispatch(
        &table,
        "erlang",
        "start_timer",
        4,
        &caller,
        &[
            Term::from(OTP_MONOTONIC_END_MS),
            dest,
            atom_term("x"),
            abs_true_opts(),
        ],
        &mut pt,
    )
    .expect("start_timer/4 {abs,true} AT the end boundary must succeed");
    assert!(
        matches!(r.view(), ReprView::Ref(_)),
        "must return a timer ref, got {:?}",
        r.view()
    );

    // The returned ref cancels cleanly (timer is live, far in the future).
    let cancelled = dispatch(&table, "erlang", "cancel_timer", 1, &caller, &[r], &mut pt)
        .expect("cancel_timer/1 must not raise");
    assert!(
        matches!(cancelled.view(), ReprView::Int(_)),
        "cancel of a live far-future timer returns remaining ms, got {:?}",
        cancelled.view()
    );
}

#[test]
fn start_timer_3_small_time_still_succeeds() {
    // Guard against an over-eager bound: an ordinary short relative delay must
    // keep working (the bound only rejects past-end values).
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let r = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(50_i64), dest, atom_term("x")],
        &mut pt,
    )
    .expect("start_timer/3 with a 50ms delay must succeed");
    assert!(
        matches!(r.view(), ReprView::Ref(_)),
        "a normal short timer must return a ref"
    );
    let _ = dispatch(&table, "erlang", "cancel_timer", 1, &caller, &[r], &mut pt)
        .expect("cancel must not raise");
}

// ---------------------------------------------------------------------------
// Timer BIF contract battery (differential vs OTP 29.0.1)
//
// These assert the OBSERVABLE CONTRACTS -- message SHAPES, return-value forms,
// cancel/read remaining-ms-or-false, and the `{abs, true}` option -- never an
// exact elapsed time. The real timer wheel + `ProcessTable::expire_timers` are
// driven with an explicit `now` so expiry is deterministic (no sleep, no
// flakiness), matching the wheel's time-source-agnostic design. Contracts were
// captured live from `mise exec erlang -- escript` on OTP 29.0.1; each test
// names the verified shape.
// ---------------------------------------------------------------------------

/// Extract the `(node, creation, ids)` identity of a ref term, for asserting a
/// delivered `{timeout, Ref, Msg}` carries the SAME ref the BIF returned.
fn ref_identity(t: &Term) -> (String, u32, Vec<u32>) {
    match t.view() {
        ReprView::Ref(r) => {
            let r = r.inner();
            (
                r.node().as_str().to_string(),
                r.creation(),
                r.ids().to_vec(),
            )
        }
        other => panic!("expected a ref term, got {other:?}"),
    }
}

/// Drain a process's mailbox into a Vec of message terms (FIFO order).
fn mailbox_msgs(pt: &ProcessTable, pid: &Pid) -> Vec<Term> {
    pt.get(pid.inner())
        .expect("process must still be live")
        .inbox
        .peek_all()
}

/// OTP: `erlang:start_timer(T, Self, Msg)` delivers `{timeout, Ref, Msg}` --
/// the wrapped shape -- where `Ref` is the ref the BIF returned. Verified:
///   start_timer delivered: {timeout,#Ref<...>,hello}
#[test]
fn start_timer_delivers_wrapped_timeout_tuple() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let r = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(10_i64), dest, atom_term("hello")],
        &mut pt,
    )
    .expect("start_timer/3 must return a ref");
    let returned = ref_identity(&r);

    // Fire deterministically: sweep with a `now` well past the deadline.
    let now = dreamvm_timer::now_ms() + 10_000;
    let fired = pt.expire_timers(now);
    assert_eq!(fired, 1, "exactly one timer must fire");

    let msgs = mailbox_msgs(&pt, &caller);
    assert_eq!(msgs.len(), 1, "exactly one message must be delivered");
    let ReprView::Tuple(elems) = msgs[0].view() else {
        panic!(
            "start_timer must deliver a 3-tuple, got {:?}",
            msgs[0].view()
        );
    };
    assert_eq!(elems.len(), 3, "the wrapped shape is a 3-tuple");
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "timeout"),
        "element 1 must be the atom `timeout`"
    );
    assert_eq!(
        ref_identity(&elems[1]),
        returned,
        "element 2 must be the SAME ref the BIF returned"
    );
    assert!(
        matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "hello"),
        "element 3 must be the original Msg"
    );
}

/// OTP: `erlang:send_after(T, Self, Msg)` delivers the BARE `Msg` -- no
/// `{timeout, ...}` wrapper. Verified:
///   send_after delivered: bare_msg
#[test]
fn send_after_delivers_bare_message() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    dispatch(
        &table,
        "erlang",
        "send_after",
        3,
        &caller,
        &[Term::from(10_i64), dest, atom_term("bare_msg")],
        &mut pt,
    )
    .expect("send_after/3 must return a ref");

    let now = dreamvm_timer::now_ms() + 10_000;
    assert_eq!(pt.expire_timers(now), 1, "one timer must fire");

    let msgs = mailbox_msgs(&pt, &caller);
    assert_eq!(msgs.len(), 1, "exactly one message must be delivered");
    assert!(
        matches!(msgs[0].view(), ReprView::Atom(a) if a.atom().as_str() == "bare_msg"),
        "send_after delivers the bare Msg, not a {{timeout, Ref, Msg}} wrapper; got {:?}",
        msgs[0].view()
    );
}

/// OTP `cancel_timer/1` on a LIVE timer returns the remaining ms (a
/// non-negative integer <= the original delay); a second cancel returns
/// `false`. Verified:
///   cancel active integer? true inrange true
///   cancel already-cancelled -> false
#[test]
fn cancel_timer_returns_remaining_ms_then_false() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let r = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(10_000_i64), dest, atom_term("x")],
        &mut pt,
    )
    .expect("start_timer/3 must return a ref");

    let first = dispatch(
        &table,
        "erlang",
        "cancel_timer",
        1,
        &caller,
        std::slice::from_ref(&r),
        &mut pt,
    )
    .expect("cancel_timer/1 must not raise");
    match first.view() {
        ReprView::Int(ms) => {
            assert!(
                (0..=10_000).contains(&ms),
                "remaining ms must be in [0, 10000], got {ms}"
            );
        }
        other => panic!("cancel of a live timer must return remaining ms, got {other:?}"),
    }

    let second = dispatch(&table, "erlang", "cancel_timer", 1, &caller, &[r], &mut pt)
        .expect("second cancel must not raise");
    assert!(
        matches!(second.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
        "cancel of an already-cancelled timer must return `false`, got {:?}",
        second.view()
    );
}

/// OTP `read_timer/1` is a non-destructive peek: returns remaining ms on a
/// live timer, then `false` after the timer is cancelled. Verified:
///   read active integer? true
///   read after cancel -> false
#[test]
fn read_timer_peeks_remaining_then_false_after_cancel() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let r = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(10_000_i64), dest, atom_term("y")],
        &mut pt,
    )
    .expect("start_timer/3 must return a ref");

    // read does NOT remove: two reads in a row both see remaining ms.
    let read1 = dispatch(
        &table,
        "erlang",
        "read_timer",
        1,
        &caller,
        std::slice::from_ref(&r),
        &mut pt,
    )
    .expect("read_timer/1 must not raise");
    assert!(
        matches!(read1.view(), ReprView::Int(_)),
        "read of a live timer returns remaining ms, got {:?}",
        read1.view()
    );
    let read2 = dispatch(
        &table,
        "erlang",
        "read_timer",
        1,
        &caller,
        std::slice::from_ref(&r),
        &mut pt,
    )
    .expect("second read_timer/1 must not raise");
    assert!(
        matches!(read2.view(), ReprView::Int(_)),
        "read is non-destructive: a second read still sees the live timer"
    );

    dispatch(
        &table,
        "erlang",
        "cancel_timer",
        1,
        &caller,
        std::slice::from_ref(&r),
        &mut pt,
    )
    .expect("cancel must not raise");
    let read3 = dispatch(&table, "erlang", "read_timer", 1, &caller, &[r], &mut pt)
        .expect("read after cancel must not raise");
    assert!(
        matches!(read3.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
        "read after cancel must return `false`, got {:?}",
        read3.view()
    );
}

/// OTP: `cancel_timer` / `read_timer` on a ref that names no timer (a fresh
/// `make_ref()` that was never a timer) returns `false`. Verified:
///   cancel fake ref -> false
///   read fake ref -> false
#[test]
fn cancel_and_read_unknown_ref_return_false() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    // A fresh make_ref-shaped ref (creation 0, high id words) that was never a
    // timer -- the wheel has no entry under it.
    let fake = make_ref_term(987654, 321);

    let c = dispatch(
        &table,
        "erlang",
        "cancel_timer",
        1,
        &caller,
        std::slice::from_ref(&fake),
        &mut pt,
    )
    .expect("cancel of an unknown ref must not raise");
    assert!(
        matches!(c.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
        "cancel of an unknown ref returns `false`, got {:?}",
        c.view()
    );
    let rd = dispatch(&table, "erlang", "read_timer", 1, &caller, &[fake], &mut pt)
        .expect("read of an unknown ref must not raise");
    assert!(
        matches!(rd.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
        "read of an unknown ref returns `false`, got {:?}",
        rd.view()
    );
}

/// OTP `cancel_timer(Ref, [{async, true}, {info, true}])`: returns `ok`
/// synchronously AND delivers a `{cancel_timer, Ref, Result}` info message to
/// the caller. Verified:
///   cancel async+info sync-return -> ok
///   cancel async info msg: {cancel_timer,#Ref<...>,10000} (tuple_size 3)
#[test]
fn cancel_timer_async_info_returns_ok_and_delivers_info_message() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let r = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(10_000_i64), dest, atom_term("z")],
        &mut pt,
    )
    .expect("start_timer/3 must return a ref");
    let r_id = ref_identity(&r);

    let opts = Term::cons(
        Term::tuple(vec![atom_term("async"), atom_term("true")]),
        Term::cons(
            Term::tuple(vec![atom_term("info"), atom_term("true")]),
            Term::nil(),
        ),
    );
    let sync = dispatch(
        &table,
        "erlang",
        "cancel_timer",
        2,
        &caller,
        &[r, opts],
        &mut pt,
    )
    .expect("cancel_timer/2 async+info must not raise");
    assert!(
        matches!(sync.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "async cancel returns `ok` synchronously, got {:?}",
        sync.view()
    );

    let msgs = mailbox_msgs(&pt, &caller);
    assert_eq!(
        msgs.len(),
        1,
        "async+info must deliver exactly one info message"
    );
    let ReprView::Tuple(elems) = msgs[0].view() else {
        panic!("info message must be a 3-tuple, got {:?}", msgs[0].view());
    };
    assert_eq!(
        elems.len(),
        3,
        "the info message is `{{cancel_timer, Ref, Result}}`"
    );
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "cancel_timer"),
        "tag must be the atom `cancel_timer`"
    );
    assert_eq!(
        ref_identity(&elems[1]),
        r_id,
        "the info message carries the same ref"
    );
    assert!(
        matches!(elems[2].view(), ReprView::Int(_)),
        "Result is the remaining ms (the timer was live), got {:?}",
        elems[2].view()
    );
}

/// OTP `cancel_timer(Ref, [{async, true}, {info, false}])`: returns `ok`
/// synchronously and delivers NO message. Verified:
///   cancel async+noinfo -> ok
///   async noinfo no message (correct)
#[test]
fn cancel_timer_async_no_info_returns_ok_with_no_message() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let r = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(10_000_i64), dest, atom_term("q")],
        &mut pt,
    )
    .expect("start_timer/3 must return a ref");

    let opts = Term::cons(
        Term::tuple(vec![atom_term("async"), atom_term("true")]),
        Term::cons(
            Term::tuple(vec![atom_term("info"), atom_term("false")]),
            Term::nil(),
        ),
    );
    let sync = dispatch(
        &table,
        "erlang",
        "cancel_timer",
        2,
        &caller,
        &[r, opts],
        &mut pt,
    )
    .expect("cancel_timer/2 async+noinfo must not raise");
    assert!(
        matches!(sync.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "async+noinfo returns `ok`, got {:?}",
        sync.view()
    );
    assert!(
        mailbox_msgs(&pt, &caller).is_empty(),
        "async+{{info, false}} must deliver no message"
    );
}

/// OTP `cancel_timer(Ref, [{info, false}])` (synchronous): returns `ok`, no
/// remaining-ms value. Verified:
///   cancel sync+info=false -> ok
#[test]
fn cancel_timer_sync_no_info_returns_ok() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let r = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(10_000_i64), dest, atom_term("w")],
        &mut pt,
    )
    .expect("start_timer/3 must return a ref");

    let opts = Term::cons(
        Term::tuple(vec![atom_term("info"), atom_term("false")]),
        Term::nil(),
    );
    let res = dispatch(
        &table,
        "erlang",
        "cancel_timer",
        2,
        &caller,
        &[r, opts],
        &mut pt,
    )
    .expect("cancel_timer/2 sync+noinfo must not raise");
    assert!(
        matches!(res.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "sync `{{info, false}}` returns `ok`, not the remaining ms, got {:?}",
        res.view()
    );
}

/// OTP: a malformed option list (`{info, notbool}`, an improper list, or an
/// unknown option) raises `badarg`. Verified:
///   cancel bad opt {info,notbool} -> {error,badarg}
///   cancel unknown opt -> {error,badarg}
#[test]
fn cancel_timer_bad_options_raise_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let r = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(10_000_i64), dest, atom_term("opt")],
        &mut pt,
    )
    .expect("start_timer/3 must return a ref");

    // {info, notbool} -- non-bool value.
    let bad_val = Term::cons(
        Term::tuple(vec![atom_term("info"), atom_term("notbool")]),
        Term::nil(),
    );
    assert_badarg(
        &dispatch(
            &table,
            "erlang",
            "cancel_timer",
            2,
            &caller,
            &[r.clone(), bad_val],
            &mut pt,
        )
        .expect_err("non-bool option value must raise badarg"),
        "cancel_timer {info, notbool}",
    );

    // Unknown option.
    let unknown = Term::cons(
        Term::tuple(vec![atom_term("bogus"), atom_term("true")]),
        Term::nil(),
    );
    assert_badarg(
        &dispatch(
            &table,
            "erlang",
            "cancel_timer",
            2,
            &caller,
            &[r.clone(), unknown],
            &mut pt,
        )
        .expect_err("unknown option must raise badarg"),
        "cancel_timer {bogus, true}",
    );

    // Improper list `[{async, true} | bad]`.
    let improper = Term::cons(
        Term::tuple(vec![atom_term("async"), atom_term("true")]),
        atom_term("bad"),
    );
    assert_badarg(
        &dispatch(
            &table,
            "erlang",
            "cancel_timer",
            2,
            &caller,
            &[r, improper],
            &mut pt,
        )
        .expect_err("improper option list must raise badarg"),
        "cancel_timer improper list",
    );
}

/// OTP: `start_timer/4` with `{abs, true}` arms an ABSOLUTE monotonic
/// deadline. Because DREAM's `dreamvm_timer::now_ms` and `erlang:monotonic_time`
/// now share ONE epoch, a deadline computed from `monotonic_time(millisecond)`
/// expires correctly against the wheel's sweep. A near-future absolute deadline
/// fires `{timeout, Ref, Msg}`. Verified:
///   abs future delivered: {timeout,#Ref<...>,abs_hi}
#[test]
fn start_timer_abs_true_future_deadline_fires() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    // Deadline = now (monotonic ms, shared epoch) + 10. Drive the sweep past it.
    let now_ms = dreamvm_timer::now_ms();
    let deadline = (now_ms + 10) as i64;
    dispatch(
        &table,
        "erlang",
        "start_timer",
        4,
        &caller,
        &[
            Term::from(deadline),
            dest,
            atom_term("abs_hi"),
            abs_true_opts(),
        ],
        &mut pt,
    )
    .expect("start_timer/4 {abs, true} future deadline must return a ref");

    assert_eq!(
        pt.expire_timers(now_ms + 10_000),
        1,
        "an absolute deadline in the (near) future must fire on a later sweep"
    );
    let msgs = mailbox_msgs(&pt, &caller);
    assert_eq!(msgs.len(), 1, "exactly one message delivered");
    let ReprView::Tuple(elems) = msgs[0].view() else {
        panic!(
            "abs start_timer delivers {{timeout, Ref, Msg}}, got {:?}",
            msgs[0].view()
        );
    };
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "timeout")
            && matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "abs_hi"),
        "the wrapped shape and original Msg must survive the abs path"
    );
}

/// OTP: an `{abs, true}` deadline at or just past `now` fires on the next
/// sweep (a non-negative deadline within `[BEGIN, END]` is valid). DREAM's
/// BEGIN is 0, so deadline 0 is the boundary and is accepted.
#[test]
fn start_timer_abs_true_zero_deadline_fires_immediately() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    // Deadline 0 == BEGIN: already in the past, fires on the next sweep.
    dispatch(
        &table,
        "erlang",
        "send_after",
        4,
        &caller,
        &[
            Term::from(0_i64),
            dest,
            atom_term("abs_now"),
            abs_true_opts(),
        ],
        &mut pt,
    )
    .expect("send_after/4 {abs, true} deadline 0 must return a ref");

    assert_eq!(
        pt.expire_timers(dreamvm_timer::now_ms() + 1),
        1,
        "a past absolute deadline fires on the next sweep"
    );
    let msgs = mailbox_msgs(&pt, &caller);
    assert_eq!(msgs.len(), 1);
    assert!(
        matches!(msgs[0].view(), ReprView::Atom(a) if a.atom().as_str() == "abs_now"),
        "send_after delivers the bare Msg even on the abs path"
    );
}

/// DIVERGENCE FIX: OTP rejects an `{abs, true}` deadline BELOW
/// `ERTS_MONOTONIC_BEGIN` with `badarg` -- it does NOT clamp. DREAM's monotonic
/// epoch starts at 0, so a NEGATIVE absolute deadline is below BEGIN and must
/// raise `badarg`. Verified live against OTP 29.0.1:
///   erlang:start_timer(NegBelowBegin, self(), m, [{abs, true}]) -> {error, badarg}
/// (the pre-fix DREAM clamped a negative abs deadline to 0 and armed a
/// fires-immediately timer -- a silent divergence).
#[test]
fn start_timer_abs_true_negative_deadline_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let err = dispatch(
        &table,
        "erlang",
        "start_timer",
        4,
        &caller,
        &[
            Term::from(-1_i64),
            dest.clone(),
            atom_term("m"),
            abs_true_opts(),
        ],
        &mut pt,
    )
    .expect_err("a negative abs deadline (below BEGIN) must raise badarg");
    assert_badarg(&err, "start_timer/4 abs negative deadline");

    // send_after/4 shares the same arm-time guard.
    let err2 = dispatch(
        &table,
        "erlang",
        "send_after",
        4,
        &caller,
        &[Term::from(-1_i64), dest, atom_term("m"), abs_true_opts()],
        &mut pt,
    )
    .expect_err("send_after/4 abs negative deadline must raise badarg");
    assert_badarg(&err2, "send_after/4 abs negative deadline");
}

/// OTP: `send_after(0, Self, Msg)` (relative, zero delay) is valid and fires
/// the bare Msg on the next sweep. Verified:
///   zero-delay: zero
#[test]
fn send_after_zero_relative_delay_fires() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    dispatch(
        &table,
        "erlang",
        "send_after",
        3,
        &caller,
        &[Term::from(0_i64), dest, atom_term("zero")],
        &mut pt,
    )
    .expect("send_after/3 with a 0ms delay must return a ref");

    assert_eq!(
        pt.expire_timers(dreamvm_timer::now_ms() + 1),
        1,
        "zero-delay fires"
    );
    let msgs = mailbox_msgs(&pt, &caller);
    assert_eq!(msgs.len(), 1);
    assert!(
        matches!(msgs[0].view(), ReprView::Atom(a) if a.atom().as_str() == "zero"),
        "zero-delay send_after delivers the bare Msg"
    );
}

/// OTP: a negative relative `Time` raises `badarg`. Verified:
///   start_timer neg -> {'EXIT', {badarg, ...}}
#[test]
fn start_timer_negative_relative_time_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let err = dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(-1_i64), dest, atom_term("m")],
        &mut pt,
    )
    .expect_err("a negative relative Time must raise badarg");
    assert_badarg(&err, "start_timer/3 negative time");
}

/// OTP: `start_timer/4` with an unknown option raises `badarg`. Verified:
///   start_timer unknown opt -> {'EXIT', {badarg, ...}}
#[test]
fn start_timer_unknown_option_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let dest = Term::pid(caller.clone());

    let opts = Term::cons(
        Term::tuple(vec![atom_term("bogus"), atom_term("true")]),
        Term::nil(),
    );
    let err = dispatch(
        &table,
        "erlang",
        "start_timer",
        4,
        &caller,
        &[Term::from(10_i64), dest, atom_term("m"), opts],
        &mut pt,
    )
    .expect_err("an unknown start_timer option must raise badarg");
    assert_badarg(&err, "start_timer/4 unknown option");
}

/// OTP: `cancel_timer/1` on a non-ref argument raises `badarg`. Verified:
///   cancel_timer non-ref -> {'EXIT', {badarg, ...}}
#[test]
fn cancel_timer_non_ref_raises_badarg() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let err = dispatch(
        &table,
        "erlang",
        "cancel_timer",
        1,
        &caller,
        &[atom_term("foo")],
        &mut pt,
    )
    .expect_err("cancel_timer/1 on a non-ref must raise badarg");
    assert_badarg(&err, "cancel_timer/1 non-ref");
}

/// `start_timer` resolves a REGISTERED-NAME dest at FIRE time (OTP defers
/// `erts_whereis_name_to_id` to expiry). Arm to a name registered AFTER the
/// timer is set; it still delivers. This pins the wheel's "store the atom, do
/// not resolve at arm time" contract.
#[test]
fn start_timer_to_registered_name_resolves_at_fire_time() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let target = spawn_in(&mut pt);

    // Arm a timer to a name that is NOT YET registered.
    dispatch(
        &table,
        "erlang",
        "start_timer",
        3,
        &caller,
        &[Term::from(10_i64), atom_term("late_name"), atom_term("hi")],
        &mut pt,
    )
    .expect("start_timer to an unregistered name must still arm (no arm-time badarg)");

    // Register the name only now, after the timer was set.
    dispatch(
        &table,
        "erlang",
        "register",
        2,
        &caller,
        &[atom_term("late_name"), Term::pid(target.clone())],
        &mut pt,
    )
    .expect("register/2 must succeed");

    assert_eq!(
        pt.expire_timers(dreamvm_timer::now_ms() + 10_000),
        1,
        "the timer fires"
    );
    let msgs = mailbox_msgs(&pt, &target);
    assert_eq!(
        msgs.len(),
        1,
        "the message reaches the late-registered target"
    );
    let ReprView::Tuple(elems) = msgs[0].view() else {
        panic!("must be {{timeout, Ref, Msg}}, got {:?}", msgs[0].view());
    };
    assert!(
        matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "hi"),
        "fire-time name resolution delivers the original Msg"
    );
}

// ---------------------------------------------------------------------------
// io:put_chars/1 -- routes through the caller's custom group leader
// ---------------------------------------------------------------------------

/// Dispatch a BIF that may return a `Trap` (e.g. an io_request awaiting a
/// reply). The io_request message is delivered synchronously inside the BIF
/// body before the trap future is returned, so the GL's mailbox can be
/// inspected even though the call traps. Returns `Ok(())` on either a plain
/// `Term` or a `Trap`; surfaces a raised exception as `Err`.
fn dispatch_allow_trap(
    bif_table: &ProcessBifTable,
    module: &str,
    func: &str,
    arity: u32,
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<(), dreamvm_error::Exception> {
    let idx = bif_table
        .lookup(module, func, arity)
        .unwrap_or_else(|| panic!("BIF {module}:{func}/{arity} not found in ProcessBifTable"));
    // Trap is a legitimate success here (async I/O parks); only a raised
    // exception is an error.
    match bif_table.dispatch(idx, caller, args, table) {
        dreamvm_error::NativeOutcome::Except(e) => Err(e),
        _ => Ok(()),
    }
}

fn set_group_leader(table: &ProcessBifTable, pt: &mut ProcessTable, who: &Pid, leader: &Pid) {
    dispatch(
        table,
        "erlang",
        "group_leader",
        2,
        who,
        &[Term::pid(leader.clone()), Term::pid(who.clone())],
        pt,
    )
    .expect("group_leader/2 must not raise");
}

/// `io:put_chars/1` writes to the calling process's group leader. When the GL
/// is a custom (non-self) process -- as every eunit test process installs --
/// the write must be delivered as `{io_request, Caller, ReplyAs, {put_chars,
/// unicode, Binary}}` to that GL, NOT printed to host stdout.
///
/// Pre-fix, `io:put_chars/1` always wrote to host stdout and delivered no
/// io_request, so eunit captured `[]` where OTP captures `[<<>>]` and leaked a
/// spurious empty `Output:` line into rebar3's eunit failure reports. The
/// payload is always a binary (a charlist or empty iolist is encoded), matching
/// OTP `io_request(Pid, {put_chars,Enc,Chars}) -> {put_chars, Enc, Binary}`.
#[test]
fn io_put_chars_1_routes_to_custom_group_leader_as_binary() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let gl = spawn_in(&mut pt);
    set_group_leader(&table, &mut pt, &caller, &gl);

    // A non-empty charlist must encode to a binary in the io_request.
    let chars = Term::cons(
        Term::int(b'h' as i64),
        Term::cons(Term::int(b'i' as i64), Term::nil()),
    );
    dispatch_allow_trap(&table, "io", "put_chars", 1, &caller, &[chars], &mut pt)
        .expect("io:put_chars/1 must not raise");

    let msgs = mailbox_msgs(&pt, &gl);
    assert_eq!(
        msgs.len(),
        1,
        "the GL must receive exactly one io_request, got {msgs:?}"
    );
    let ReprView::Tuple(elems) = msgs[0].view() else {
        panic!("io_request must be a 4-tuple, got {:?}", msgs[0].view());
    };
    assert_eq!(elems.len(), 4, "io_request tuple arity");
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "io_request"),
        "tag must be io_request"
    );
    assert!(
        matches!(elems[1].view(), ReprView::Pid(p) if p.inner() == caller.inner()),
        "From must be the caller pid"
    );
    let ReprView::Tuple(req) = elems[3].view() else {
        panic!("request must be a {{put_chars, unicode, Binary}} tuple");
    };
    assert_eq!(req.len(), 3, "put_chars request arity");
    assert!(
        matches!(req[0].view(), ReprView::Atom(a) if a.atom().as_str() == "put_chars"),
        "request tag must be put_chars"
    );
    assert!(
        matches!(req[1].view(), ReprView::Atom(a) if a.atom().as_str() == "unicode"),
        "encoding must be unicode"
    );
    let ReprView::Binary(bytes) = req[2].view() else {
        panic!(
            "payload must be a Binary (OTP encodes the chars), got {:?}",
            req[2].view()
        );
    };
    assert_eq!(bytes, b"hi", "payload bytes must be the encoded chars");
}

/// The empty-iolist case is the one eunit actually hits: a passing/failing test
/// with no output triggers `io:put_chars([])` from `eunit_proc:run_test/1`'s
/// output re-emit. OTP encodes `[]` to `<<>>`; that is what lets eunit's
/// `print_failure_output(_, [<<>>], _) -> ok` clause suppress the empty line.
#[test]
fn io_put_chars_1_empty_iolist_encodes_to_empty_binary() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let gl = spawn_in(&mut pt);
    set_group_leader(&table, &mut pt, &caller, &gl);

    dispatch_allow_trap(
        &table,
        "io",
        "put_chars",
        1,
        &caller,
        &[Term::nil()],
        &mut pt,
    )
    .expect("io:put_chars/1 on [] must not raise");

    let msgs = mailbox_msgs(&pt, &gl);
    assert_eq!(
        msgs.len(),
        1,
        "empty put_chars still delivers one io_request"
    );
    let ReprView::Tuple(elems) = msgs[0].view() else {
        panic!("io_request 4-tuple expected");
    };
    let ReprView::Tuple(req) = elems[3].view() else {
        panic!("put_chars request tuple expected");
    };
    let ReprView::Binary(bytes) = req[2].view() else {
        panic!("payload must be an (empty) Binary, got {:?}", req[2].view());
    };
    assert!(bytes.is_empty(), "empty iolist must encode to <<>>");
}

/// `io:format(RegisteredName, Fmt, Args)` where `RegisteredName` names a live
/// local io_server (NOT the `standard_io` GL alias, nor the `standard_error` /
/// host fast-path atoms) must resolve the name via `whereis` and forward the
/// io_request to that process -- OTP `io.erl::request(Name) ->
/// request(whereis(Name))`. common_test's `ct_default_gl` is the motivating
/// consumer: under `rebar3 ct` it relays the io_request to a `file:open`
/// group leader, so `ct_framework`'s `ct_error_notify` separator block lands in
/// `ct.latest.log`, NOT on stdout.
///
/// Pre-fix, `classify_device` sent any non-special atom device to
/// `Device::Stdout`, so `io:format(ct_default_gl, ...)` wrote to host stdout and
/// delivered no io_request -- the extra separator block OTP suppresses leaked
/// onto `rebar3 ct` stdout (#175a). The write must be the function-form io_request
/// `{io_request, Caller, ReplyAs, {put_chars, unicode, io_lib, format, [Fmt, Args]}}`
/// with `Fmt`/`Args` forwarded UNEVALUATED (matching the explicit-pid device path).
#[test]
fn io_format_3_to_registered_io_server_forwards_io_request() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    let server = spawn_in(&mut pt);
    // Register the server under a ct_default_gl-like name.
    dispatch(
        &table,
        "erlang",
        "register",
        2,
        &caller,
        &[atom_term("ct_default_gl"), Term::pid(server.clone())],
        &mut pt,
    )
    .expect("register/2 must succeed");

    let fmt = Term::binary(b"~ts~n".to_vec());
    let args = Term::cons(Term::binary(b"block".to_vec()), Term::nil());
    dispatch_allow_trap(
        &table,
        "io",
        "format",
        3,
        &caller,
        &[atom_term("ct_default_gl"), fmt.clone(), args.clone()],
        &mut pt,
    )
    .expect("io:format/3 to a registered io_server must not raise");

    let msgs = mailbox_msgs(&pt, &server);
    assert_eq!(
        msgs.len(),
        1,
        "the registered io_server must receive exactly one io_request (not host stdout), got {msgs:?}"
    );
    let ReprView::Tuple(elems) = msgs[0].view() else {
        panic!("io_request must be a 4-tuple, got {:?}", msgs[0].view());
    };
    assert_eq!(elems.len(), 4, "io_request tuple arity");
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "io_request"),
        "tag must be io_request"
    );
    assert!(
        matches!(elems[1].view(), ReprView::Pid(p) if p.inner() == caller.inner()),
        "From must be the caller pid so the io_reply routes back to it"
    );
    // Function-form request: {put_chars, unicode, io_lib, format, [Fmt, Args]}.
    let ReprView::Tuple(req) = elems[3].view() else {
        panic!("request must be a {{put_chars, unicode, io_lib, format, [Fmt, Args]}} tuple");
    };
    assert_eq!(req.len(), 5, "function-form put_chars request arity");
    assert!(
        matches!(req[0].view(), ReprView::Atom(a) if a.atom().as_str() == "put_chars"),
        "request tag must be put_chars"
    );
    assert!(
        matches!(req[3].view(), ReprView::Atom(a) if a.atom().as_str() == "format"),
        "function atom must be format (unevaluated function-form, per OTP io.erl:1752)"
    );
    // [Fmt, Args] forwarded unevaluated.
    let ReprView::Cons(h, t) = req[4].view() else {
        panic!("[Fmt, Args] must be a cons");
    };
    assert!(
        matches!(h.view(), ReprView::Binary(b) if b == b"~ts~n"),
        "Fmt must be forwarded unevaluated"
    );
    let ReprView::Cons(a2, _) = t.view() else {
        panic!("Args must be the second list element");
    };
    let ReprView::Cons(inner, _) = a2.view() else {
        panic!("Args must be the ['block'] list");
    };
    assert!(
        matches!(inner.view(), ReprView::Binary(b) if b == b"block"),
        "Args must be forwarded unevaluated"
    );
}

/// With no custom group leader (GL == self, the default), `io:put_chars/1`
/// fast-paths to host stdout and returns `ok` -- it must NOT trap or deliver an
/// io_request to itself. This guards against regressing the common headless
/// path while fixing the custom-GL path.
#[test]
fn io_put_chars_1_self_group_leader_fast_paths_to_stdout() {
    let table = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);
    // No group_leader set => GL is self => stdout fast path.

    let chars = Term::binary(b"x".to_vec());
    let idx = table
        .lookup("io", "put_chars", 1)
        .expect("io:put_chars/1 registered");
    let ret = table.dispatch(idx, &caller, &[chars], &mut pt);
    match ret {
        dreamvm_error::NativeOutcome::Return(t) => assert!(
            matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "stdout fast path returns ok"
        ),
        other => panic!("stdout fast path must return a plain ok Term, got {other:?}"),
    }
    // No io_request delivered to self.
    assert!(
        mailbox_msgs(&pt, &caller).is_empty(),
        "self-GL put_chars must not deliver an io_request to itself"
    );
}
