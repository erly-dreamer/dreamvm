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
use dreamvm_term::{Pid, Repr, Term};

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
        .map(|br| match br {
            dreamvm_error::BifReturn::Term(t) => t,
            dreamvm_error::BifReturn::Trap(_) => {
                unreachable!(
                    "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
                )
            }
            dreamvm_error::BifReturn::ApplyFunCall { .. } => {
                unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
            }
        })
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
    match &result.0 {
        Repr::Pid(p) => assert_eq!(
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
    let leader_term = Term(Repr::Pid(leader.clone()));
    let caller_term = Term(Repr::Pid(caller.clone()));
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

    match &result.0 {
        Repr::Pid(p) => assert_eq!(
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

    let leader_term = Term(Repr::Pid(leader.clone()));
    let target_term = Term(Repr::Pid(target.clone()));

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

    match &result.0 {
        Repr::Atom(a) => assert_eq!(a.atom().as_str(), "true", "group_leader/2 must return true"),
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
    let target_term = Term(Repr::Pid(target.clone()));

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

    let leader_term = Term(Repr::Pid(leader.clone()));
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

    let leader_term = Term(Repr::Pid(leader.clone()));
    let dead_term = Term(Repr::Pid(dead_target.clone()));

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

    match &result.0 {
        Repr::Atom(a) => assert_eq!(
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

    let pid_term = Term(Repr::Pid(target.clone()));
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

    match &result.0 {
        Repr::Atom(a) => assert_eq!(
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

    let pid_term = Term(Repr::Pid(dead.clone()));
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

    match &result.0 {
        Repr::Atom(a) => assert_eq!(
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
