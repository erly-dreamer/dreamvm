//! Cross-scheduler `erlang:is_process_alive/1` liveness (multi-scheduler K-A
//! chunk 5f query-BIF follow-up).
//!
//! # The bug this guards
//!
//! `erlang:is_process_alive(Pid)` answers a node-wide question: does this pid
//! name a process that exists and has not exited? The BIF resolves it via
//! `ProcessTable::is_alive_observed`, which before this fix read ONLY the
//! caller's per-scheduler `processes` map. At N=1 there is one table, so every
//! live pid is present. At N>1 each scheduler owns a DISTINCT table:
//!
//! - Process P is homed on (or stolen onto) scheduler 1 -> its `Process` record
//!   lives in scheduler 1's table.
//! - A process on scheduler 0 calls `is_process_alive(P)` -> `is_alive_observed`
//!   reads scheduler 0's table, finds nothing, returns `false` for a GENUINELY
//!   LIVE process.
//!
//! Concrete victim: OTP's `logger_h_common:log/2` asserts
//! `true = is_process_alive(OlpPid)` on EVERY log event. At the N=CPU default the
//! OlpPid frequently lives on a sibling scheduler, the assert fails
//! `{badmatch,false}`, the handler removes itself (`removed_failing_handler`),
//! and logging dies mid-stream under load.
//!
//! Unlike a pid send (which routes cross-scheduler via the home encoding),
//! `is_process_alive` is a synchronous QUERY -- it needs a boolean answer in the
//! BIF body. The fix adds a node-global live-pid SET (insert at spawn, remove at
//! exit) shared into every sibling exactly like the node-global name registry /
//! alias table; fixed scheduler residence does not change that lifecycle.
//! `is_alive_observed` consults it for a pid absent from the caller's table. At
//! N=1 every pid is self-owned and present, so the set arm is never taken and
//! the answer is byte-identical.
//!
//! # Why these tests are deterministic
//!
//! `two_scheds()` builds two real `Scheduler`s over one shared live set via
//! `SchedulerSet::build_with_home_of`. A pid live in scheduler 1's table
//! must read alive from scheduler 0's `is_alive_observed` immediately -- it is a
//! shared structure, no slot draining needed. The N=1/2/4 sweep proves the answer
//! is identical at every scheduler count.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, VmIdentityDomain};

const SCHED_0: usize = 0;
const SCHED_1: usize = 1;

type Placement = Arc<Mutex<HashMap<(u32, u32), usize>>>;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

/// A module whose single 0-arity function parks forever in `receive` -- a live
/// table entry the liveness query can observe without it self-consuming.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let mod_name = atoms
        .intern(&format!("alive_recv_{suffix}"))
        .expect("intern module name");
    let func_name = atoms.intern("loop").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Wait { start: Label(2) },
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
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// Spawn a parked receiver on `sched` and drive until it parks.
fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_loop_module(sched.atom_table(), suffix);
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

/// Build an N-scheduler set with an explicit per-pid home placement map.
fn n_scheds(n: usize) -> (Vec<Scheduler>, Placement) {
    let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        n,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    (set.into_schedulers(), placement)
}

// ---------------------------------------------------------------------------
// the core repro: a live process on a sibling reads alive from another scheduler
// ---------------------------------------------------------------------------

/// A process P spawned on scheduler 1 must read ALIVE from an
/// `is_process_alive(P)` issued on scheduler 0. Pre-fix the per-scheduler
/// `processes` split makes scheduler 0's `is_alive_observed` return `false` for
/// the live P.
#[test]
fn sibling_owned_process_reads_alive_from_other_scheduler() {
    let (mut scheds, placement) = n_scheds(2);

    // P parks on scheduler 1 (a sibling of the scheduler doing the query).
    let p = spawn_parked_receiver(&mut scheds[SCHED_1], "p");
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_1].vm_identity_domain()),
        SCHED_1,
    );

    // The owner scheduler sees it alive (sanity).
    assert!(
        scheds[SCHED_1].process_table().is_alive_observed(&p),
        "the owning scheduler must see its own live process as alive"
    );

    // The SIBLING scheduler (scheduler 0) must also see it alive -- this is the
    // bug: pre-fix the bare per-scheduler read returns false here.
    assert!(
        scheds[SCHED_0].process_table().is_alive_observed(&p),
        "a live process homed on scheduler 1 must read alive from an \
         is_process_alive query on scheduler 0 (the node-global live set must be \
         shared, not per-scheduler)"
    );
}

/// After P exits, a cross-scheduler `is_process_alive(P)` must read `false`:
/// the exit reap removes the pid from the shared live set.
#[test]
fn sibling_owned_process_reads_dead_after_exit() {
    let (mut scheds, placement) = n_scheds(2);

    let p = spawn_parked_receiver(&mut scheds[SCHED_1], "exit");
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_1].vm_identity_domain()),
        SCHED_1,
    );

    // Alive from the sibling before exit.
    assert!(
        scheds[SCHED_0].process_table().is_alive_observed(&p),
        "P must be alive from the sibling before it exits"
    );

    // Exit P through its owner's table (normal reap path).
    scheds[SCHED_1]
        .process_table_mut()
        .exit_process(&p, ExitReason::Normal);

    // The sibling must now observe it dead.
    assert!(
        !scheds[SCHED_0].process_table().is_alive_observed(&p),
        "after P exits, a cross-scheduler is_process_alive must read false \
         (the exit reap clears the shared live set)"
    );
}

/// All N tables must share ONE live set, and `is_alive_observed` must give the
/// same answer for a sibling-owned live pid at N=1, 2, and 4.
#[test]
fn liveness_is_consistent_across_scheduler_counts() {
    for n in [1usize, 2, 4] {
        let (mut scheds, placement) = n_scheds(n);

        // Sanity: every sibling shares the primary's live set.
        let primary_handle = scheds[0].process_table().live_set_handle();
        for s in &scheds {
            assert!(
                Arc::ptr_eq(&s.process_table().live_set_handle(), &primary_handle),
                "N={n}: all sibling schedulers must share one node-global live set"
            );
        }

        // Home a live process on the LAST scheduler (a sibling of scheduler 0
        // whenever n > 1; scheduler 0 itself at n == 1).
        let home = n - 1;
        let p = spawn_parked_receiver(&mut scheds[home], &format!("n{n}"));
        placement
            .lock()
            .unwrap()
            .insert(local_pid_key(&p, scheds[home].vm_identity_domain()), home);

        // Every scheduler's view must agree the process is alive.
        for (i, s) in scheds.iter().enumerate() {
            assert!(
                s.process_table().is_alive_observed(&p),
                "N={n}: is_process_alive(P) from scheduler {i} must be true for a \
                 live process homed on scheduler {home}"
            );
        }
    }
}
