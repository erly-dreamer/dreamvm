//! Cross-scheduler EXIT / LINK / MONITOR / DOWN signal routing (multi-scheduler
//! K-A chunk 5b).
//!
//! # The bug this guards
//!
//! `op_send` (the `!` operator) and the chunk-5 io_request/io_reply seam already
//! route cross-scheduler: a target owned by a *sibling* scheduler is reached via
//! the per-scheduler cross-owner inbox, drained at the owning scheduler's slot
//! boundary. Before the shared routing rule, the process-signal surface used a
//! bare lookup in the sender's Store. At N=1 every pid is self-owned, so the
//! signal lands. At N>1, when the target lives on a sibling scheduler, that
//! owner-local lookup misses:
//!
//! - `exit/2`: `is_alive(target)` returns `false` for a live sibling-owned pid
//!   (it is absent from the caller's Store), so the kill is silently dropped and
//!   the target never dies.
//! - link-exit cascade: a dying process's linked peer on a sibling never gets the
//!   `Signal::Exit`, so a trapping supervisor never learns its child crashed.
//! - monitor-DOWN cascade: a watcher on a sibling never gets the `Signal::Down`.
//!
//! This is the SAME class of cross-scheduler delivery gap `op_send` and the
//! chunk-5 io seam already needed; the fix routes these signals through the same
//! `try_route_cross_sched` seam. It is the true blocker for the N=CPU default
//! flip: an OTP supervision tree (mnesia's, Phoenix's, any linked/monitored
//! multi-process app) is unstable at N>1 without it because participants on different
//! scheduler threads silently drop each other's exit/down signals.
//!
//! # Why these tests are deterministic
//!
//! Two real `Scheduler`s built by `SchedulerSet::build_with_home_of`
//! over one shared `Environment`, with an explicit placement resolver that pins
//! P to scheduler 0 and Q to scheduler 1. Fixed residency keeps both on those
//! owners. The signal-producing primitive (`do_exit_2` / `exit_process`) runs
//! under scheduler 0's exact resident authority; the cross-scheduler arm enqueues onto
//! scheduler 1's inbox; scheduler 1's `run_one` drains it and applies it under
//! its own Store authority. Every step is explicit and has no thread races.
//!
//! At N=1 the same primitives take the local fast path (no outbox installed);
//! the existing `signal_propagation_oracle.rs` + `monitor_link_signal_battery.rs`
//! cover that. These tests add the N>1 routing the default flip needs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_process::{ExitReason, OutgoingMonitorTarget, ProcessStatus, Signal, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term, VmIdentityDomain};
use erly_symbols::Atom;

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
        format!("xsig_recv_{suffix}").parse().expect("module atom");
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

/// Spawn a parked receiver on `sched` and drive until it parks (Waiting).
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

    // Sanity: each process lives on its own scheduler, not the other.
    assert!(scheds[SCHED_P].test_contains_resident(&p));
    assert!(!scheds[SCHED_P].test_contains_resident(&q));
    assert!(scheds[SCHED_Q].test_contains_resident(&q));
    assert!(!scheds[SCHED_Q].test_contains_resident(&p));

    (scheds, p, q)
}

fn atom(s: &str) -> AtomIndex {
    AtomIndex::pack(Atom::from_utf8(s.as_bytes()).expect("ascii atom"), 0, 0)
}

/// Whether `msg` is a `{'EXIT', From, _Reason}` tuple (the trap_exit message
/// form an EXIT signal is converted to).
fn is_exit_msg_from(msg: &Term, from: &DreamPid) -> bool {
    let ReprView::Tuple(t) = msg.view() else {
        return false;
    };
    if t.len() != 3 {
        return false;
    }
    let is_exit_tag = matches!(t.first().map(|e| e.view()), Some(ReprView::Atom(a)) if a.atom().as_str() == "EXIT");
    let is_from = matches!(t.get(1).map(|e| e.view()), Some(ReprView::Pid(p)) if p == from);
    is_exit_tag && is_from
}

/// Whether `msg` is a `{'DOWN', _Ref, process, Pid, _Reason}` tuple (the monitor
/// DOWN message form).
fn is_down_msg_for(msg: &Term, watched: &DreamPid) -> bool {
    let ReprView::Tuple(t) = msg.view() else {
        return false;
    };
    if t.len() != 5 {
        return false;
    }
    let is_down_tag = matches!(t.first().map(|e| e.view()), Some(ReprView::Atom(a)) if a.atom().as_str() == "DOWN");
    let is_watched = matches!(t.get(3).map(|e| e.view()), Some(ReprView::Pid(p)) if p == watched);
    is_down_tag && is_watched
}

/// Drive a scheduler a few slots so a freshly-enqueued cross-sched inbox signal
/// is drained + applied.
fn settle(sched: &mut Scheduler) {
    for _ in 0..8 {
        let _ = sched.run_one();
    }
}

// ---------------------------------------------------------------------------
// exit/2 cross-scheduler
// ---------------------------------------------------------------------------

/// `exit(Q, kill)` from a process on scheduler 0, where Q lives on scheduler 1,
/// must reach Q: its signal queue gets a `Signal::Exit { Kill }`. With the
/// pre-fix bare `is_alive(Q)` lookup against scheduler 0's Store, Q is reported
/// dead and the kill is silently dropped. Q never sees the signal.
#[test]
fn exit_2_kill_reaches_sibling_scheduler_target() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();

    // Run the exit/2 primitive through scheduler 0's resident callback. Q is
    // sibling-owned and absent from scheduler 0's Store.
    let mut signal_wakeups: Vec<DreamPid> = Vec::new();
    let p_pid = p.clone();
    scheds[SCHED_P].test_with_resident_ops(|resident_ops| {
        dreamvm_bif_erlang::do_exit_2(
            &p_pid,
            &q,
            Term::atom_indexed(atom("kill")),
            false,
            resident_ops,
            &mut signal_wakeups,
        )
        .expect("exit/2 returns true");
    });

    // The cross-sched arm must have routed onto scheduler 1's inbox (NOT a bare
    // owner-local miss that silently dropped the signal).
    settle(&mut scheds[SCHED_Q]);

    // Q must have received the kill exit signal (or already be Exiting/gone).
    let has_exit = scheds[SCHED_Q]
        .test_with_resident(&q, |proc| {
            matches!(
                proc.status,
                ProcessStatus::Exiting(_) | ProcessStatus::Exited
            ) || proc
                .inbox
                .signal_iter()
                .any(|s| matches!(s, Signal::Exit { .. }))
        })
        .unwrap_or(true);
    assert!(
        has_exit,
        "exit(Q, kill) from a sibling scheduler must reach Q's signal queue; \
         the cross-scheduler exit-signal routing dropped it"
    );
}

// ---------------------------------------------------------------------------
// link-exit cascade cross-scheduler
// ---------------------------------------------------------------------------

/// A dying process Q on scheduler 1, linked to a trapping P on scheduler 0, must
/// deliver `{'EXIT', Q, Reason}` to P. The `exit_process` link-exit cascade runs
/// under scheduler 1's Store authority; P is sibling-owned, so the cascade must
/// route the `Signal::Exit` cross-scheduler. Before the fix, the bare
/// owner-local lookup missed P and dropped the EXIT, so a supervisor never
/// learned its child crashed.
#[test]
fn link_exit_cascade_reaches_sibling_scheduler_partner() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();

    // Establish the link: record P's half on scheduler 0, Q's half on scheduler
    // 1. (A real link/1 BIF would do this via signals; here we seed both halves
    // directly so the test isolates the EXIT-propagation cascade.) Mark P
    // trap_exit so the EXIT lands as a mailbox message, not a kill.
    scheds[SCHED_P]
        .test_with_resident_mut_preserving_membership(&p, |p_proc| {
            p_proc.rare_mut().links.insert(q.clone());
            p_proc.flags.trap_exit = true;
        })
        .expect("P on sched 0");
    scheds[SCHED_Q]
        .test_with_resident_mut_preserving_membership(&q, |q_proc| {
            q_proc.rare_mut().links.insert(p.clone());
        })
        .expect("Q on sched 1");

    // Q crashes. The cascade runs under scheduler 1's Store authority.
    scheds[SCHED_Q].terminate_process(&q, ExitReason::Abnormal(Term::atom_indexed(atom("boom"))));

    // The link-exit must have routed onto scheduler 0's inbox; drain + apply it.
    settle(&mut scheds[SCHED_P]);

    // P (trapping) must observe the EXIT from Q: either as a still-queued
    // `Signal::Exit` (not yet drained) or, once P ran its slot and converted the
    // trapped exit, as a `{'EXIT', Q, boom}` mailbox message. Accept both so the
    // test asserts the observable outcome regardless of how many slots P ran.
    let (signal_present, exit_msg_present) = scheds[SCHED_P]
        .test_with_resident(&p, |p_proc| {
            (
                p_proc.inbox.signal_iter().any(|s| {
                    matches!(
                        s,
                        Signal::Exit { from, link_exit, .. }
                            if from == &q && *link_exit
                    )
                }),
                p_proc.inbox.message_iter().any(|m| is_exit_msg_from(m, &q)),
            )
        })
        .expect("P still alive");
    assert!(
        signal_present || exit_msg_present,
        "a crashing linked process on a sibling scheduler must propagate its \
         {{'EXIT', Q, Reason}} to the trapping partner; the cross-scheduler \
         link-exit cascade dropped it (signal_queue + mailbox both empty of it)"
    );
}

// ---------------------------------------------------------------------------
// monitor-DOWN cascade cross-scheduler
// ---------------------------------------------------------------------------

/// A dying monitored process Q on scheduler 1, watched by P on scheduler 0, must
/// deliver `{'DOWN', Ref, process, Q, Reason}` to P. The `exit_process`
/// monitor-DOWN cascade runs under scheduler 1's Store authority; P (the
/// watcher) is sibling-owned, so the cascade must route the `Signal::Down`
/// cross-scheduler. Before the fix, the bare owner-local lookup missed P and
/// dropped the DOWN.
#[test]
fn monitor_down_cascade_reaches_sibling_scheduler_watcher() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();

    let mref = scheds[SCHED_Q]
        .vm_identity_domain()
        .mint_ref([5, 0, 0])
        .expect("the monitor reference fits the scheduler VM");

    // Seed the monitor: P (watcher) records monitors_out[ref] = Q on scheduler 0;
    // Q (target) records monitors_in[ref] = P on scheduler 1.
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

    // Q exits. The monitor-DOWN cascade runs under scheduler 1's Store authority.
    scheds[SCHED_Q].terminate_process(&q, ExitReason::Abnormal(Term::atom_indexed(atom("boom"))));

    // The DOWN must have routed onto scheduler 0's inbox; drain + apply it.
    settle(&mut scheds[SCHED_P]);

    let (signal_present, down_msg_present) = scheds[SCHED_P]
        .test_with_resident(&p, |p_proc| {
            (
                p_proc.inbox.signal_iter().any(|s| {
                    matches!(
                        s,
                        Signal::Down {
                            ref_id,
                            object: dreamvm_process::MonitorObject::Pid(pid),
                            ..
                        }
                            if ref_id == &mref && pid == &q
                    )
                }),
                p_proc.inbox.message_iter().any(|m| is_down_msg_for(m, &q)),
            )
        })
        .expect("P still alive");
    assert!(
        signal_present || down_msg_present,
        "a monitored process dying on a sibling scheduler must propagate its \
         {{'DOWN', Ref, process, Q, Reason}} to the watcher; the cross-scheduler \
         monitor-DOWN cascade dropped it (signal_queue + mailbox both empty of it)"
    );
}

// ---------------------------------------------------------------------------
// Registered-name send cross-scheduler (multi-scheduler K-A chunk 5d, tertiary)
// ---------------------------------------------------------------------------

/// A `Name ! Msg` (or `erlang:send(Name, Msg)`) where the registered process Q
/// lives on a SIBLING scheduler must route the message to Q -- not raise badarg.
///
/// `deliver_send` resolves the registered name to Q's pid via the node-global
/// registry (shared since chunk 5c), but then delivered it with a BARE
/// owner-local send against the caller's Store. At N>1, Q is
/// sibling-owned, so the bare lookup MISSES, `deliver_send`
/// returns `Ok(None)`. Because the target term is an atom, the `!` operator or
/// `erlang:send` BIF raises `error:badarg`. This is the
/// `erlang:send(mnesia_tm, {delete_transaction, ...}) -> badarg` crash the +S4/+S8
/// mnesia probe hit: mnesia_tm is a registered gen_server whose pid homed on a
/// sibling. The fix routes the name-resolved pid through the same
/// `try_route_cross_sched` seam the bare-Pid arm already uses.
#[test]
fn send_to_registered_name_on_sibling_scheduler_routes_not_badarg() {
    let (mut scheds, p, q) = two_scheds_with_pinned_pair();

    // Register a name for Q on its OWN scheduler (the registry requires the pid be
    // resident there); the shared node-global table makes it visible from sched 0.
    let name = scheds[SCHED_P]
        .atom_table()
        .intern("a_named_server")
        .unwrap();
    scheds[SCHED_Q]
        .test_with_resident_ops(|residents| residents.register_name(name.clone(), q.clone()))
        .expect("register Q under a name on its home scheduler");

    // From scheduler 0's resident callback, send to the registered name. Q is
    // sibling-owned, so this must route cross-scheduler and must not return
    // Ok(None) (which the BIF maps to badarg for an atom target).
    let to_term = Term::atom_indexed(name);
    let result = scheds[SCHED_P].test_with_resident_ops(|residents| {
        residents.deliver_send(&p, &to_term, &Term::from(7i64), false)
    });
    assert!(
        matches!(result, Ok(Some(_))),
        "a send to a sibling-registered name must resolve + route (Ok(Some(pid))), \
         not miss (Ok(None) -> badarg); got {result:?}"
    );

    // The message must arrive in Q's mailbox after Q's scheduler drains its inbox.
    settle(&mut scheds[SCHED_Q]);
    let got = scheds[SCHED_Q]
        .test_with_resident(&q, |q_proc| {
            q_proc
                .inbox
                .message_iter()
                .any(|m| matches!(m.view(), ReprView::Int(7)))
        })
        .expect("Q still alive on its scheduler");
    assert!(
        got,
        "the registered-name send must reach Q's mailbox across schedulers"
    );
}
