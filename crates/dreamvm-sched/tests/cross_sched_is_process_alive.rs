#![cfg(feature = "beam")]

//! Cross-scheduler direct liveness observation.
//!
//! # The direct-observation contract this guards
//!
//! `ResidentOps::is_alive_observed` answers a node-wide question: does this pid
//! name a process that exists and has not exited? Before the shared live-set
//! projection, it read only the caller's owner-local residents. At N=1 every
//! live pid is present locally. At N>1 each scheduler owns a distinct Store:
//!
//! - Process P is homed on scheduler 1, so its `Process` record lives in
//!   scheduler 1's Store.
//! - Scheduler 0 calls `is_alive_observed(P)`, reads scheduler 0's Store, finds
//!   nothing, and returns `false` for a genuinely live process.
//!
//! Concrete victim: OTP's `logger_h_common:log/2` asserts
//! `true = is_process_alive(OlpPid)` on EVERY log event. At the N=CPU default the
//! OlpPid frequently lives on a sibling scheduler, the assert fails
//! `{badmatch,false}`, the handler removes itself (`removed_failing_handler`),
//! and logging dies mid-stream under load.
//!
//! The direct observer therefore uses a node-global live-pid set, inserted at
//! spawn and removed at exit, shared into every sibling like the node-global
//! name registry and alias table. Fixed scheduler residence does not change
//! that lifecycle. `is_alive_observed` consults it for a pid absent from the
//! caller's Store. At N=1 every pid is self-owned and present, so the set arm
//! is never taken and the answer is byte-identical.
//!
//! The selected `erlang:is_process_alive/1` BIF deliberately does not use this
//! projection for a non-self PID. It follows OTP's ordered target request and
//! caller-ingress reply protocol. These tests retain the direct observer used
//! by native and compatibility surfaces without weakening that selected
//! ordering boundary.
//!
//! # Why these tests are deterministic
//!
//! `two_scheds()` builds two real `Scheduler`s over one shared live set via
//! `SchedulerSet::build_with_home_of`. A pid live in scheduler 1's Store
//! must read alive from scheduler 0's `is_alive_observed` immediately because
//! it is a shared structure and needs no slot draining. The N=1/2/4 sweep
//! proves the answer is identical at every scheduler count.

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

/// A module whose single 0-arity function parks forever in `receive`, leaving a
/// live resident the liveness query can observe without it self-consuming.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom =
        format!("alive_recv_{suffix}").parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image =
        dreamvm_ir::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(&function_atom).expect("function locus");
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
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: func_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, atoms.intern("loop").expect("entry atom"))
}

/// Spawn a parked receiver on `sched` and drive until it parks.
fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_loop_module(sched.atom_table(), suffix);
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate parked receiver module");
    let pid = sched.spawn_activated_module(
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

    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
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

/// A process P spawned on scheduler 1 must read alive through the direct
/// observer on scheduler 0. Before the shared projection, the per-scheduler
/// `processes` split made scheduler 0 return `false` for the live P.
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
        scheds[SCHED_1].test_with_resident_ops(|residents| residents.is_alive_observed(&p)),
        "the owning scheduler must see its own live process as alive"
    );

    // The sibling scheduler must also see it alive. Before the shared
    // projection, the bare per-scheduler read returned false here.
    assert!(
        scheds[SCHED_0].test_with_resident_ops(|residents| residents.is_alive_observed(&p)),
        "a live process homed on scheduler 1 must read alive from the \
         direct observer on scheduler 0 (the node-global live set must be \
         shared, not per-scheduler)"
    );
}

/// After P exits, a cross-scheduler direct observation must read `false`: the
/// exit reap removes the pid from the shared live set.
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
        scheds[SCHED_0].test_with_resident_ops(|residents| residents.is_alive_observed(&p)),
        "P must be alive from the sibling before it exits"
    );

    // Exit P through its owner's composite resident close path.
    scheds[SCHED_1].terminate_process(&p, ExitReason::Normal);
    for _ in 0..1_000 {
        if !scheds[SCHED_1].test_resident_pids().contains(&p) {
            break;
        }
        let _ = scheds[SCHED_1].run_one();
    }
    assert!(
        !scheds[SCHED_1].test_resident_pids().contains(&p),
        "the original owner exit must finish within the slot budget"
    );

    // The sibling must now observe it dead.
    assert!(
        !scheds[SCHED_0].test_with_resident_ops(|residents| residents.is_alive_observed(&p)),
        "after P exits, a cross-scheduler direct observer must read false \
         (the exit reap clears the shared live set)"
    );
}

/// All N schedulers must share one live set, and `is_alive_observed` must give the
/// same answer for a sibling-owned live pid at N=1, 2, and 4.
#[test]
fn liveness_is_consistent_across_scheduler_counts() {
    for n in [1usize, 2, 4] {
        let (mut scheds, placement) = n_scheds(n);

        // Home a live process on the LAST scheduler (a sibling of scheduler 0
        // whenever n > 1; scheduler 0 itself at n == 1).
        let home = n - 1;
        let p = spawn_parked_receiver(&mut scheds[home], &format!("n{n}"));
        placement
            .lock()
            .unwrap()
            .insert(local_pid_key(&p, scheds[home].vm_identity_domain()), home);

        // Every scheduler's view must agree the process is alive.
        for (i, s) in scheds.iter_mut().enumerate() {
            assert!(
                s.test_with_resident_ops(|residents| residents.is_alive_observed(&p)),
                "N={n}: is_process_alive(P) from scheduler {i} must be true for a \
                 live process homed on scheduler {home}"
            );
        }
    }
}
