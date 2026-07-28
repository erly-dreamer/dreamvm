//! A process parked on a BARE `receive` (no `after`) wakes when a sibling
//! scheduler sends it a message (multi-scheduler R2/R6 wakeup machinery).
//!
//! # What this pins
//!
//! The cross-scheduler delivery + wakeup path for a plain message to a
//! bare-`receive`-parked target owned by another scheduler:
//!
//! 1. **Sender side (the "poke").** A `!` / `erlang:send` to a sibling-owned pid
//!    resolves the target's home (`home_is_local` -> false) and routes a
//!    `CrossSchedSignal::Send` onto that scheduler's inbox via
//!    `ProcessTable::try_route_cross_sched` (`deliver_send`'s cross-scheduler
//!    arm), which pokes the destination's `sched_inbox_notify`.
//! 2. **Receiver side (the "park-honor").** The owning scheduler drains the
//!    inbox at its slot boundary (`drain_scheduler_inbox`), delivers the message
//!    into the parked target's mailbox, pushes it onto `pending_wakeups`, and the
//!    slot's second `drain_table_signal_wakeups` flips it `Waiting -> Runnable`
//!    and re-enqueues it -- so the target runs and consumes the message.
//!
//! # Why this is a regression guard, not a bug fix
//!
//! This machinery is already correct. A 2026-06-28 investigation of the
//! contended-`mnesia`-transaction wedge under `>=2` schedulers
//! (`dreamvm-cli/tests/dream_mnesia_concurrency_diff.rs`,
//! `dream_mnesia_contended_txn_cross_scheduler_matches_otp`) confirmed the wedge
//! is NOT a cross-scheduler wakeup loss -- migrated processes parked on a bare
//! `receive` ARE woken by sibling sends and re-dispatched. The wedge's root cause
//! is a separate per-sender FIFO break in steal-on-idle process *migration* (the
//! design's deferred cross-table-migration follow-on, ADR 0014 "After R6"). This
//! test pins the wakeup path so that diagnosis stays honest: a future change that
//! silently breaks the sibling-send wakeup makes THIS test go red, distinct from
//! the migration-FIFO work.
//!
//! # Why it is deterministic
//!
//! Two real `Scheduler`s over one shared `Environment`, built by
//! `SchedulerSet::build_with_home_of_no_steal` with an explicit placement
//! resolver pinning P to scheduler 0 and Q to scheduler 1 (steal OFF, so neither
//! migrates). Every step is an explicit `run_one` -- no thread races. The
//! real-thread park/`Notify` blocking is covered separately by
//! `multi_scheduler_stress.rs`; here the correctness-critical half (delivery +
//! `Waiting -> Runnable` enqueue) is exercised by stepping the owning scheduler.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term, VmIdentityDomain};
use erly_symbols::Atom;

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

/// A module that receives exactly one message and RETURNS it, so the scheduler's
/// `Exited(_, Normal, value)` carries the message the process actually consumed.
///
/// ```text
/// Label(1)
///   LoopRec { fail: Label(2), dst: X(0) }   <- peek; X(0) <- matched message
///   RemoveMessage                            <- consume it
///   Return                                   <- return X(0) (the message)
/// Label(2)
///   Wait { start: Label(1) }                 <- park on a BARE receive if empty
/// ```
fn receive_return_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let mod_name = atoms
        .intern(&format!("xs_wake_recv_{suffix}"))
        .expect("intern module name");
    let func = atoms.intern("run").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        mod_name,
        vec![FunctionIr {
            name: func.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func)
}

/// Spawn a `receive_return` process on `sched` and drive until it parks on its
/// bare `receive` (run queue drained, process `Waiting`, mailbox empty).
fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = receive_return_module(sched.atom_table(), suffix);
    let pid = sched.spawn(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    pid
}

fn atom_idx(s: &str) -> AtomIndex {
    AtomIndex::pack(Atom::from_utf8(s.as_bytes()).expect("ascii atom"), 0, 0)
}

/// Drive `sched` until `pid` exits, returning its normal-exit value. Bounded so a
/// regression (the target never wakes) fails as a panic rather than hanging.
fn run_until_exit_value(sched: &mut Scheduler, pid: &DreamPid) -> Term {
    for _ in 0..64 {
        match sched.run_one() {
            RunResult::Exited(p, _reason, value) if &p == pid => return value,
            RunResult::Drained => {
                // Idle with the target still alive => it never woke. Keep a few
                // more trips in case a drain is pending, but the bound below
                // catches a genuine wakeup loss.
            }
            _ => {}
        }
    }
    panic!(
        "target {pid:?} never exited: a cross-scheduler send to a bare-receive \
         process did not wake it (wakeup machinery regressed)"
    );
}

/// P parked on a bare `receive` on scheduler 0 wakes and consumes a message sent
/// by Q from scheduler 1.
#[test]
fn bare_receive_process_wakes_on_cross_scheduler_send() {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        N,
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    let mut scheds = set.into_schedulers();

    // P: the bare-receive target on scheduler 0. Q: the sender on scheduler 1.
    let p = spawn_parked_receiver(&mut scheds[SCHED_P], "p");
    let p_erly = p.clone();
    placement.lock().unwrap().insert(
        local_pid_key(&p_erly, scheds[SCHED_P].vm_identity_domain()),
        SCHED_P,
    );
    let q = spawn_parked_receiver(&mut scheds[SCHED_Q], "q");
    let q_erly = q;
    placement.lock().unwrap().insert(
        local_pid_key(&q_erly, scheds[SCHED_Q].vm_identity_domain()),
        SCHED_Q,
    );

    // Each process lives on its own scheduler only.
    assert!(scheds[SCHED_P].process_table().get(&p_erly).is_some());
    assert!(scheds[SCHED_P].process_table().get(&q_erly).is_none());
    assert!(scheds[SCHED_Q].process_table().get(&q_erly).is_some());
    assert!(scheds[SCHED_Q].process_table().get(&p_erly).is_none());

    // Pre-send: P is parked on its bare receive with an empty mailbox.
    {
        let p_proc = scheds[SCHED_P]
            .process_table()
            .get(&p_erly)
            .expect("P on sched 0");
        assert_eq!(
            p_proc.status,
            ProcessStatus::Waiting,
            "P must be parked on its bare receive before the send"
        );
        assert!(
            p_proc.inbox.message_is_empty(),
            "P's mailbox must be empty before the send"
        );
    }

    // Q (scheduler 1) sends P (scheduler 0) a plain message. `deliver_send` is the
    // single source of truth for `!` / `erlang:send`; the cross-scheduler arm
    // routes onto scheduler 0's inbox (it does NOT touch scheduler 0's table here)
    // and returns the resolved target.
    let payload = Term::atom_indexed(atom_idx("cross_sched_wake"));
    let routed = scheds[SCHED_Q]
        .process_table_mut()
        .deliver_send(&q_erly, &Term::pid(p_erly.clone()), &payload, true)
        .expect("deliver_send resolves the target");
    assert_eq!(
        routed.as_ref(),
        Some(&p_erly),
        "the send must resolve to P (routed onto its home scheduler's inbox)"
    );

    // The message went through the cross-scheduler inbox: scheduler 0 has not run,
    // so P is still parked with an empty mailbox (no bare local-table delivery).
    {
        let p_proc = scheds[SCHED_P]
            .process_table()
            .get(&p_erly)
            .expect("P on sched 0");
        assert_eq!(
            p_proc.status,
            ProcessStatus::Waiting,
            "the cross-scheduler send must not deliver into P's table directly; \
             P stays parked until its owning scheduler drains the inbox"
        );
        assert!(
            p_proc.inbox.message_is_empty(),
            "the message must sit in scheduler 0's cross-scheduler inbox, not yet \
             in P's mailbox, until scheduler 0 runs"
        );
    }

    // Scheduler 0 runs: drains its inbox, delivers + wakes P, P runs and consumes
    // the message, returning it as its normal-exit value.
    let value = run_until_exit_value(&mut scheds[SCHED_P], &p);
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "cross_sched_wake",
            "P must wake and consume the exact message Q sent from the sibling \
             scheduler"
        ),
        other => panic!("P returned an unexpected value (expected the sent atom): {other:?}"),
    }
}
