//! Unit tests for `Scheduler::begin_shutdown_drain` and the `-shutdown_time`
//! teardown fence.
//!
//! # What these tests cover
//!
//! `Scheduler::begin_shutdown_drain` enqueues `exit(Master, shutdown)` to
//! every registered application master and wakes each parked master so the
//! teardown signal is drained at its next `LoopRec` boundary.  After the
//! call the scheduler is ready for a drain loop that completes gracefully.
//!
//! Two scenarios are tested:
//!
//! 1. **Well-behaved master** -- a process that enters `receive` and handles
//!    any message exits normally after receiving the shutdown signal (trap_exit
//!    is enabled so the `{'EXIT', From, shutdown}` arrives as a mailbox
//!    message).  After `begin_shutdown_drain` + drain loop, the process table
//!    is empty.
//!
//! 2. **No-applications case** -- when no application masters are registered,
//!    `begin_shutdown_drain` is a no-op and the process table stays empty.
//!
//! # OTP citations
//!
//! - `application_controller.erl:1263`: iterates `S#state.running` and calls
//!   `exit(Id, shutdown)` for each master.
//! - `init.erl:shutdown_pids/4`: drives the drain loop bounded by the
//!   `-shutdown_time` flag.
//! - Signal delivery: `erl_proc_sig_queue.c:handle_exit_signal` (trap_exit
//!   gate at line 4741).

use std::collections::HashMap;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::StartType;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Repr, Term};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Build a `DreamModule` that parks at `receive` (no match required).
///
/// The process accepts any single message and returns `ok`.  With `trap_exit`
/// enabled, a `shutdown` exit signal is converted to an `{'EXIT', From,
/// shutdown}` mailbox message which the `receive` accepts, causing a normal
/// exit.
fn receive_any_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    let mod_name = atom_table.intern("shutdown_test_recv").expect("intern");
    let func_name = atom_table.intern("run").expect("intern");
    let ok_idx = atom_table.intern("ok").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Move {
            src: Operand::Literal(Term(Repr::Atom(ok_idx.clone()))),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];

    let mut label_offsets = HashMap::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

    let module = DreamModule::with_defaults(
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );

    (module, func_name)
}

/// Build a scheduler with default atom table and BIF table.
fn make_scheduler() -> Scheduler {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    Scheduler::new(atom_table, bif_table)
}

// ---------------------------------------------------------------------------
// Test 1: begin_shutdown_drain sends shutdown to a registered app master;
//         the master exits normally after draining the signal.
// ---------------------------------------------------------------------------

#[test]
fn begin_shutdown_drain_exits_well_behaved_master() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(sched.atom_table());

    // Spawn the app master process (it will park at receive).
    let master_pid = sched.spawn(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Enable trap_exit so the shutdown exit signal converts to an
    // {'EXIT', From, shutdown} mailbox message instead of killing the
    // process unconditionally.  OTP application masters use trap_exit.
    sched
        .process_table_mut()
        .get_mut(&master_pid)
        .expect("master must be in table")
        .flags
        .trap_exit = true;

    // Register the process as the master of a permanent application.
    {
        let (ctrl, _ets) = sched.application_env_mut();
        ctrl.record_started(
            "testapp",
            StartType::Permanent,
            master_pid.clone(),
            master_pid.clone(),
        );
    }

    // Slot 1: the master parks at `receive` (no messages yet).
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Waiting(ref p) if p == &master_pid),
        "master must park on empty receive; got: {:?}",
        slot1
    );
    assert_eq!(
        sched.process_table().get(&master_pid).unwrap().status,
        ProcessStatus::Waiting,
        "master must be Waiting before begin_shutdown_drain"
    );

    // Trigger teardown: enqueues exit(Master, shutdown) and wakes the master.
    sched.begin_shutdown_drain();

    // The master should now be Runnable (woken by the shutdown drain).
    assert_eq!(
        sched.process_table().get(&master_pid).unwrap().status,
        ProcessStatus::Runnable,
        "master must be Runnable after begin_shutdown_drain woke it"
    );

    // Drive the drain loop until the master exits or a safety limit fires.
    // The master hits LoopRec, drains the shutdown Exit signal (trap_exit =
    // true converts it to {'EXIT', Controller, shutdown} in the mailbox),
    // then RemoveMessage + Return causes a normal exit.
    let mut exited = false;
    for _ in 0..32 {
        match sched.run_one() {
            RunResult::Exited(ref p, _, _) if p == &master_pid => {
                exited = true;
                break;
            }
            RunResult::Drained => break,
            RunResult::NodeTerminated(_) => break,
            _ => continue,
        }
    }

    assert!(
        exited || sched.is_process_table_empty(),
        "master must have exited after begin_shutdown_drain + drain loop"
    );
    assert!(
        !sched.process_table().contains(&master_pid),
        "master must be removed from the process table after teardown"
    );
}

// ---------------------------------------------------------------------------
// Test 2: begin_shutdown_drain with no registered masters is a no-op.
//
// The scheduler always has an internal controller placeholder in the process
// table, so `is_process_table_empty()` is never true on a fresh scheduler.
// The observable effect of "no masters" is: the run pool stays empty
// (no runnable tasks), so `run_one()` returns `Drained` immediately.
// ---------------------------------------------------------------------------

#[test]
fn begin_shutdown_drain_with_no_masters_is_noop() {
    let mut sched = make_scheduler();

    // No applications registered; the pool has no runnable tasks.
    assert_eq!(
        sched.process_count(),
        0,
        "run pool must be empty before begin_shutdown_drain (controller placeholder is not runnable)"
    );

    // Must not panic.
    sched.begin_shutdown_drain();

    // Pool stays empty -- no masters were woken.
    assert_eq!(
        sched.process_count(),
        0,
        "run pool must still be empty after begin_shutdown_drain with no masters"
    );

    // run_one on a drained pool returns Drained immediately.
    assert!(
        matches!(sched.run_one(), RunResult::Drained),
        "scheduler with no runnable tasks must return Drained after begin_shutdown_drain"
    );
}

// ---------------------------------------------------------------------------
// Test 3: is_process_table_empty reflects user process presence.
//
// A fresh scheduler holds the internal controller placeholder (spawned by
// `Scheduler::new`), so `is_process_table_empty()` starts false. After the
// user process is spawned, runs, parks, and then dies, the table still holds
// the controller placeholder, so `is_process_table_empty()` remains false.
// `process_count()` (run-pool tasks) is the right signal for "no runnable
// work".
// ---------------------------------------------------------------------------

#[test]
fn is_process_table_empty_false_for_fresh_scheduler() {
    let sched = make_scheduler();

    // The controller placeholder is in the table but not runnable; the table
    // itself is not empty.
    assert!(
        !sched.is_process_table_empty(),
        "fresh scheduler process table must NOT be empty (holds the controller placeholder)"
    );

    // But the pool has nothing runnable.
    assert_eq!(
        sched.process_count(),
        0,
        "fresh scheduler run pool must be empty"
    );
}
