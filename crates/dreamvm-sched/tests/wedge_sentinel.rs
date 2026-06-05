//! Tests for the defensive "Runnable but not in queue" wedge sentinel (task #54).
//!
//! # Background
//!
//! The wakeup-loss class of bug (closed in commit
//! "process,interp,bif: fix wakeup loss on signal delivery to parked process")
//! is: a producer flips a process's `ProcessStatus` to `Runnable` without
//! calling `pool.wake`, leaving it in the task map but absent from the run
//! queue. The scheduler never picks it up; the process hangs silently.
//!
//! The sentinel (gated on `#[cfg(debug_assertions)]`) runs at every slot
//! boundary in `run_one`. It scans the pool's task map for any process with
//! status `Runnable` that is NOT in `pool.in_queue`. On detection it logs a
//! `tracing::warn!` and pushes the wedged pid onto `pending_wakeups` so
//! `drain_table_signal_wakeups` re-enqueues it before `pool.dequeue`.
//!
//! # Tests
//!
//! - `wedge_sentinel_detects_and_recovers`: injects the exact wedge condition
//!   (status=Runnable, not in queue) by spawning a process, parking it, then
//!   flipping its status directly via `process_table_mut()` without calling
//!   `pool.wake`. Verifies that `run_one` still eventually schedules and
//!   completes the process (auto-recovery).
//!
//! - `no_false_positive_for_legitimately_parked_process`: a `Waiting` process
//!   (parked on receive) is not flagged by the sentinel even though it is not
//!   in the run queue.

use std::collections::HashMap;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Repr, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a module that parks on `receive`, accepts one message, then returns.
fn receive_any_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    let mod_name = atom_table.intern("wedge_test").expect("intern");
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
            src: Operand::Literal(Term(Repr::Atom(ok_idx))),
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

fn make_scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The sentinel detects a Runnable-but-unenqueued process and auto-recovers.
///
/// Wedge is injected by:
///   1. Spawn a receive-loop process.
///   2. Run it once so it parks as `Waiting`.
///   3. Directly flip its status to `Runnable` via `process_table_mut()`
///      WITHOUT calling `pool.wake` -- this is the forbidden producer pattern.
///   4. Send a message so the process has something to receive when it resumes.
///   5. Call `run_one()` -- the sentinel fires, logs a warning, and pushes the
///      pid to `pending_wakeups`; `drain_table_signal_wakeups` re-enqueues it.
///   6. The process runs, receives the message, and exits normally.
#[test]
fn wedge_sentinel_detects_and_recovers() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(sched.atom_table());

    let pid = sched.spawn(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Slot 1: process hits LoopRec, no message, parks as Waiting.
    let r1 = sched.run_one();
    assert!(
        matches!(r1, RunResult::Waiting(_) | RunResult::Drained),
        "expected park or drained, got {r1:?}"
    );
    assert_eq!(
        sched.process_table().get(&pid).unwrap().status,
        ProcessStatus::Waiting,
        "process should be Waiting after first slot"
    );

    // Inject the wedge: flip status to Runnable without enqueueing.
    // This is the producer anti-pattern the sentinel exists to catch.
    sched.process_table_mut().get_mut(&pid).unwrap().status = ProcessStatus::Runnable;

    // Deliver a message so the process has something to receive when it
    // eventually resumes (otherwise it would park again immediately).
    let ok_atom = sched.atom_table().intern("ok").expect("intern ok");
    sched
        .process_table_mut()
        .send(&pid, Term(Repr::Atom(ok_atom)));

    // Slot 2: the sentinel fires here (debug_assertions build), detects the
    // wedge, and pushes the pid back via pending_wakeups. The process then
    // runs, receives 'ok', and exits normally.
    //
    // In release builds the sentinel is absent; the wedge would hang. This
    // test only exercises the recovery path in debug builds (where `cargo
    // test` runs by default).
    #[cfg(debug_assertions)]
    {
        // The sentinel runs inside run_one. After recovery the process should
        // complete within a bounded number of additional slots.
        let mut completed = false;
        for _ in 0..5 {
            match sched.run_one() {
                RunResult::Exited(exit_pid, _, _) if exit_pid == pid => {
                    completed = true;
                    break;
                }
                RunResult::Drained => {
                    // If the process was recovered and ran to completion
                    // before this slot call (e.g. the sentinel ran inside
                    // a prior run_one that returned Drained), that is also
                    // acceptable -- but we shouldn't hit Drained before the
                    // process exits.
                    break;
                }
                _ => {}
            }
        }
        assert!(
            completed,
            "wedged process should be recovered and run to completion by the sentinel"
        );
    }

    // Release builds: just confirm the test does not panic / hang.
    #[cfg(not(debug_assertions))]
    let _ = sched.run_one(); // wedge hangs but test infra does not drive it further
}

/// A legitimately parked `Waiting` process is NOT flagged as a wedge.
///
/// The sentinel checks for `Runnable` processes absent from the queue, NOT
/// `Waiting` processes (which are correctly parked off the queue by definition).
/// This test confirms no false positive.
#[test]
fn no_false_positive_for_legitimately_parked_process() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(sched.atom_table());

    let pid = sched.spawn(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Slot 1: process parks as Waiting. Status is Waiting, not Runnable.
    let r1 = sched.run_one();
    assert!(
        matches!(r1, RunResult::Waiting(_) | RunResult::Drained),
        "expected park or drained, got {r1:?}"
    );
    assert_eq!(
        sched.process_table().get(&pid).unwrap().status,
        ProcessStatus::Waiting,
        "parked process should be Waiting"
    );

    // Sentinel scan in the next run_one must NOT flag a Waiting process and
    // must NOT crash or double-enqueue it.
    // No message arrives, so the process is still Waiting -- the sentinel
    // must not auto-enqueue it, so run_one returns Drained (nothing runnable).
    let r2 = sched.run_one();
    assert!(
        matches!(r2, RunResult::Drained),
        "no runnable processes -- should drain, got {r2:?}"
    );

    // The process is still alive and Waiting (not exited, not double-run).
    assert!(
        sched.process_table().contains(&pid),
        "parked process should still be in the table"
    );
    assert_eq!(
        sched.process_table().get(&pid).unwrap().status,
        ProcessStatus::Waiting,
        "parked process should remain Waiting"
    );
}
