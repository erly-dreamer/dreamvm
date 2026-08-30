//! Cross-scheduler BIF-establishment routing (multi-scheduler K-A cluster sweep).
//!
//! # The bug class
//!
//! Same vein as chunk 5b (signal routing) / 5c (name registry) / 5e (alias table):
//! a BIF that resolves a pid and then touches the target through a bare
//! owner-local lookup. At N=1 every local pid is self-owned so that lookup hits;
//! at N>1 the target may be owned by a sibling scheduler and absent from the
//! caller's Store, so the touch silently misses.
//!
//! Two such BIFs were still bare after 5e:
//!
//! - `erlang:group_leader/2`: a bare resident lookup raised a spurious `badarg`
//!   (and never set the GL) for a live process homed on a sibling. The fix routes
//!   `CrossSchedSignal::GroupLeader` so the owning scheduler applies a
//!   `Signal::SetGroupLeader` under its exact resident authority.
//!
//! - `erlang:demonitor/1,2`: the observer-side `monitors_out` scrub is correct
//!   (the observer is the caller, always self-owned), but the symmetric
//!   `monitors_in[ref]` entry on a sibling-owned TARGET was never removed -- a
//!   leaked watcher record that, on the target's later exit, routes a spurious
//!   `MonitorDown` to the already-demonitored observer. The fix routes
//!   `CrossSchedSignal::Demonitor` so the owning scheduler scrubs the target half.
//!
//! Both drains already exist (`apply_local_cross_sched_signal`); only the BIF call
//! sites failed to route. At N=1 the routing is inert (`try_route_cross_sched`
//! returns false with no outbox) and the local path runs byte-identically -- the
//! existing single-scheduler BIF tests in `dreamvm-bif-erlang` cover that.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
};
use dreamvm_process::{ExitReason, OutgoingMonitorTarget, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, Term, VmIdentityDomain};

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

/// A module whose single 0-arity function parks forever in `receive`, leaving a
/// live resident with a mailbox and signal queue that never self-consumes.
fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom =
        format!("xbif_recv_{suffix}").parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "loop".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(&function_atom).expect("function locus");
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
    (module, func_name)
}

fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = recv_loop_module(sched.atom_table(), suffix);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact receive owner");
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

/// Build a two-scheduler set with P fixed on scheduler 0 and Q fixed on
/// scheduler 1. Returns the schedulers plus P and Q.
fn two_scheds_with_pinned_pair() -> (Vec<Scheduler>, DreamPid, DreamPid) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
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

    let p = spawn_parked_receiver(&mut scheds[SCHED_P], "p");
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_P].vm_identity_domain()),
        SCHED_P,
    );
    let q = spawn_parked_receiver(&mut scheds[SCHED_Q], "q");
    placement.lock().unwrap().insert(
        local_pid_key(&q, scheds[SCHED_Q].vm_identity_domain()),
        SCHED_Q,
    );

    assert!(scheds[SCHED_P].test_contains_resident(&p));
    assert!(!scheds[SCHED_P].test_contains_resident(&q));
    assert!(scheds[SCHED_Q].test_contains_resident(&q));
    assert!(!scheds[SCHED_Q].test_contains_resident(&p));

    (scheds, p, q)
}

/// Drive a scheduler a few slots so a freshly-enqueued cross-sched inbox signal is
/// drained, applied, and (for SetGroupLeader) the target runs its slot to consume
/// the queued signal.
fn settle(sched: &mut Scheduler) {
    for _ in 0..8 {
        let _ = sched.run_one();
    }
}

// ---------------------------------------------------------------------------
// group_leader/2 cross-scheduler
// ---------------------------------------------------------------------------

/// `group_leader(Leader, Q)` from a process on scheduler 0, where Q lives on
/// scheduler 1, must set Q's group leader. With the pre-fix bare `get_mut(Q)`
/// against scheduler 0's Store, Q is absent, so the BIF raised `badarg` and Q's
/// group leader was never changed.
#[test]
fn group_leader_2_reaches_sibling_scheduler_target() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();

    // The new group leader is P itself (any live pid works as the GL value).
    let leader_pid = p.clone();
    let q_pid = q.clone();
    let q_term = Term::pid(q_pid);
    let p_caller = leader_pid.clone();

    let result = scheds[SCHED_P].test_with_resident_ops(|resident_ops| {
        dreamvm_bif_erlang::bif_group_leader_2_inner(
            &p_caller,
            Term::pid(leader_pid),
            q_term,
            resident_ops,
        )
    });
    assert!(
        result.is_ok(),
        "group_leader/2 to a sibling-owned target must not raise badarg; got {result:?}"
    );

    // Drain scheduler 1's inbox + run Q's slot so the queued SetGroupLeader applies.
    settle(&mut scheds[SCHED_Q]);

    scheds[SCHED_Q]
        .test_with_resident(&q, |q_proc| {
            assert_eq!(
                q_proc.group_leader.as_ref(),
                Some(&p),
                "group_leader/2 from a sibling scheduler must set Q's group leader; \
                 the cross-scheduler routing dropped it"
            );
        })
        .expect("Q still alive on its scheduler");
}

// ---------------------------------------------------------------------------
// demonitor cross-scheduler
// ---------------------------------------------------------------------------

/// `demonitor(Ref)` by an observer P on scheduler 0, monitoring Q on scheduler 1,
/// must scrub Q's symmetric `monitors_in[ref]`. Before the fix, the local
/// dead-target arm (Q absent from scheduler 0's Store) cleaned only P's side, so
/// Q retained a stale watcher record on scheduler 1.
#[test]
fn demonitor_scrubs_sibling_scheduler_target_half() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();

    let mref = scheds[SCHED_Q]
        .vm_identity_domain()
        .mint_ref([9, 0, 0])
        .expect("the monitor reference fits the scheduler VM");

    // Seed the monitor halves directly: P (observer) records monitors_out[ref] = Q
    // on scheduler 0; Q (target) records monitors_in[ref] = P on scheduler 1.
    scheds[SCHED_P]
        .test_with_resident_mut_preserving_membership(&p, |p_proc| {
            p_proc
                .rare_mut()
                .monitors_out
                .insert(mref.clone(), OutgoingMonitorTarget::Pid(q.clone()));
        })
        .expect("P on sched 0");
    scheds[SCHED_Q]
        .test_with_resident_mut_preserving_membership(&q, |q_proc| {
            q_proc
                .rare_mut()
                .monitors_in
                .insert(mref.clone(), p.clone());
        })
        .expect("Q on sched 1");

    // P demonitors through scheduler 0's resident callback; Q is sibling-owned.
    let p_caller = p.clone();
    let mref_term = Term::reference(mref.clone());
    let result = scheds[SCHED_P].test_with_resident_ops(|resident_ops| {
        dreamvm_bif_erlang::demonitor_impl(
            &p_caller,
            mref_term,
            false, // flush
            false, // info
            resident_ops,
        )
    });
    assert!(result.is_ok(), "demonitor must succeed; got {result:?}");

    // P's observer-side half is cleared locally (self-owned, always works).
    scheds[SCHED_P]
        .test_with_resident(&p, |p_proc| {
            assert!(
                !p_proc
                    .rare_opt()
                    .is_some_and(|r| r.monitors_out.contains_key(&mref)),
                "demonitor must clear the observer's monitors_out half"
            );
        })
        .expect("P still alive");

    // The cross-sched Demonitor must have routed onto scheduler 1's inbox; drain it.
    settle(&mut scheds[SCHED_Q]);

    scheds[SCHED_Q]
        .test_with_resident(&q, |q_proc| {
            assert!(
                !q_proc
                    .rare_opt()
                    .is_some_and(|r| r.monitors_in.contains_key(&mref)),
                "demonitor of a sibling-owned target must scrub the target's monitors_in \
                 half across schedulers; the cross-scheduler demonitor routing dropped it"
            );
        })
        .expect("Q still alive on its scheduler");
}

/// `demonitor(Ref, [flush])` must inspect a `DOWN` that has reached the
/// observer's cross-scheduler producer but has not yet been folded into its
/// scheduler-owned signal queue. OTP implements the flush as a zero-time
/// receive (`erts_internal:flush_monitor_messages/3`), whose receive path
/// fetches the public signal queue before deciding that no matching `DOWN`
/// exists.
#[test]
fn demonitor_flush_scrubs_sibling_down_still_staged_in_producer() {
    let (mut scheds, observer, target) = two_scheds_with_pinned_pair();

    let monitor_ref = scheds[SCHED_Q]
        .vm_identity_domain()
        .mint_ref([10, 0, 0])
        .expect("the monitor reference fits the scheduler VM");

    scheds[SCHED_P]
        .test_with_resident_mut_preserving_membership(&observer, |observer_process| {
            observer_process.rare_mut().monitors_out.insert(
                monitor_ref.clone(),
                OutgoingMonitorTarget::Pid(target.clone()),
            );
        })
        .expect("observer on scheduler 0");
    scheds[SCHED_Q]
        .test_with_resident_mut_preserving_membership(&target, |target_process| {
            target_process
                .rare_mut()
                .monitors_in
                .insert(monitor_ref.clone(), observer.clone());
        })
        .expect("target on scheduler 1");

    // The target exits on scheduler 1. Its DOWN is staged directly into the
    // observer's stable producer, but scheduler 0 has not consumed the Wake or
    // ingested that producer yet.
    scheds[SCHED_Q].terminate_process(&target, ExitReason::Normal);
    scheds[SCHED_P]
        .test_with_resident(&observer, |observer_process| {
            assert_eq!(
                observer_process.inbox.pending_signal_len(),
                1,
                "precondition: the sibling DOWN is admitted"
            );
            assert_eq!(
                observer_process.inbox.signal_len(),
                0,
                "precondition: the sibling DOWN is still staged, not in the inner queue"
            );
        })
        .expect("observer remains alive");

    // Exercise the BEAM-facing BIF path before scheduler 0 processes the Wake.
    let result = scheds[SCHED_P].test_with_resident_ops(|resident_ops| {
        dreamvm_bif_erlang::demonitor_impl(
            &observer,
            Term::reference(monitor_ref.clone()),
            true,
            false,
            resident_ops,
        )
    });
    assert!(result.is_ok(), "demonitor/2 must succeed; got {result:?}");

    // A later ordinary scheduler ingest must not resurrect the flushed DOWN.
    scheds[SCHED_P].test_with_resident_ops(|residents| residents.ingest(&observer));
    scheds[SCHED_P]
        .test_with_resident(&observer, |observer_process| {
            assert_eq!(
                observer_process.inbox.pending_signal_len(),
                0,
                "flush must consume the staged DOWN as well as inner-queue signals"
            );
            assert_eq!(
                observer_process.inbox.message_len(),
                0,
                "the flushed DOWN must never become a BEAM mailbox message"
            );
        })
        .expect("observer remains alive");
}
