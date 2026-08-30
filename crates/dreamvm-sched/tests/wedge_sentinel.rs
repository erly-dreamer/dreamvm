//! Regression tests for parked-process wake publication.
//!
//! # Background
//!
//! A producer that makes a parked process runnable must also publish its run
//! obligation. Otherwise the scheduler can drain while live work is stranded.
//! These tests exercise the real inbound-distribution path and a correctly
//! parked resident without manufacturing an impossible split between status
//! and Store membership.
//!
//! # Tests
//!
//! - `no_false_positive_for_legitimately_parked_process`: a `Waiting` process
//!   stays parked until actual work arrives.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, ModuleValue, Operand, PortableModuleAtomImage,
    Register,
};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_resources::DistEvent;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Term};

fn spawn_portable(
    scheduler: &mut Scheduler,
    module: DreamModule,
    entry: EntryPoint,
) -> dreamvm_term::Pid {
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate wedge fixture module");
    scheduler.spawn_activated_module(module, entry, SpawnOpts::default())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a module that parks on `receive`, accepts one message, then returns.
fn receive_any_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom = "wedge_test".parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let ok_atom: erly_symbols::Atom = "ok".parse().expect("ok atom");
    let atom_image = PortableModuleAtomImage::deduplicated([
        module_atom.clone(),
        function_atom.clone(),
        ok_atom.clone(),
    ])
    .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let ok_locus = atom_image.locus_of(&ok_atom).expect("ok locus");
    let func_name = atom_table.intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Atom(ok_locus))),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: function_locus,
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

/// Regression: an inbound dist message that wakes a parked process must NOT
/// wedge it (backlog §7, "wakeup-loss wedge").
///
/// This reproduces the real lost-wakeup path -- not the synthetic status flip
/// above. The chain is:
///   1. Spawn a receive-loop process and run it once so it parks `Waiting`.
///   2. Push a `DistEvent::Send` onto the dist inbox -- exactly what an inbound
///      `rpc:call` / cross-node `!` does. The scheduler's `drain_dist_inbox`
///      delivers it via `deliver_external`, which flips the target
///      `Waiting -> Runnable` and pushes it onto `pending_wakeups` WITHOUT
///      inserting resident-lane membership (the enqueue is the scheduler's
///      job).
///   3. Run ONE slot. `drain_dist_inbox` runs AFTER the top-of-slot
///      `drain_table_signal_wakeups`, so before the fix the woken process sat
///      in `pending_wakeups` un-enqueued -- `Runnable` but absent from the run
///      queue: the exact wedge the sentinel was papering over (and that a
///      release build would lose silently, since the only runnable process
///      stranded means resident dequeue returns empty and the daemon parks).
///
/// The fix adds a SECOND `drain_table_signal_wakeups` after the inbound-event
/// drains and before resident dequeue, so the woken process is enqueued in the
/// same slot. The oracle: the wedge sentinel must record ZERO detections across
/// the wake slot (it runs after the second drain, so a correctly-enqueued
/// process is never flagged), AND the process must run to completion off that
/// single dist event -- never stranded.
#[test]
fn inbound_dist_send_wakes_parked_process_without_wedge() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(sched.atom_table());

    let pid = spawn_portable(
        &mut sched,
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
    );

    // Slot 1: process hits LoopRec, empty mailbox, parks Waiting.
    let _ = sched.run_one();
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Waiting,
        "process should be Waiting (parked on receive) after the first slot"
    );

    // Baseline the sentinel detection count AFTER the park so any pre-existing
    // boot-time recoveries (none expected here, but be robust) do not leak into
    // the assertion. Debug-only -- the sentinel and counter compile out in
    // release, so the wedge-count assertion is gated on debug_assertions.
    #[cfg(debug_assertions)]
    let wedges_before = sched.wedge_detection_count();

    // Push the inbound dist message -- the production wake path that lost the
    // enqueue. `to` is the canonical pid the table is keyed under.
    let ok_atom = sched.atom_table().intern("ok").expect("intern ok");
    sched.dist_inbox_sender().push(DistEvent::Send {
        to: pid.clone(),
        msg: dreamvm_term::OffHeapTerm::detach(&Term::atom_indexed(ok_atom)),
        trace_token: None,
    });

    // Slot 2: drain_dist_inbox delivers the message and wakes the process; the
    // second wakeup drain must enqueue it BEFORE resident dequeue, so this slot
    // actually RUNS the process (it receives 'ok' and returns). Without the fix
    // the process would be Runnable-but-unqueued and this slot would return
    // Drained, stranding it (in debug the sentinel would recover it -- and
    // record a detection, which the assertion below catches).
    let r2 = sched.run_one();
    assert!(
        !matches!(r2, RunResult::Drained),
        "the woken process must be scheduled in the same slot the dist message \
         arrived, not stranded in pending_wakeups (got {r2:?})"
    );

    // The wedge sentinel must NOT have fired across the wake slot: a correctly
    // enqueued process is never Runnable-but-unqueued at the sentinel scan.
    #[cfg(debug_assertions)]
    assert_eq!(
        sched.wedge_detection_count(),
        wedges_before,
        "inbound dist wake must not trip the wedge sentinel -- the woken process \
         should already be in the run queue by the time the sentinel scans"
    );

    // And the process runs to completion off that single event.
    let exited = matches!(r2, RunResult::Exited(p, _, _) if p == pid)
        || (0..4).any(|_| matches!(sched.run_one(), RunResult::Exited(p, _, _) if p == pid));
    assert!(
        exited,
        "the woken process should receive 'ok' and exit normally"
    );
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

    let pid = spawn_portable(
        &mut sched,
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
    );

    // Slot 1: process parks as Waiting. Status is Waiting, not Runnable.
    let r1 = sched.run_one();
    assert!(
        matches!(r1, RunResult::Waiting(_) | RunResult::Drained),
        "expected park or drained, got {r1:?}"
    );
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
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
        sched.test_contains_resident(&pid),
        "parked process should still be resident"
    );
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Waiting,
        "parked process should remain Waiting"
    );
}
