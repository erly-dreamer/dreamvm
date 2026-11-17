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
//! owners. Real BEAM exit/send producers and canonical owner termination run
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
use dreamvm_process::{OutgoingMonitorTarget, ProcessStatus, Signal, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{
    OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid, VmIdentityDomain,
};
use erly_etf::Term;
use erly_symbols::Atom;

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

fn fixture_module(
    sched: &mut Scheduler,
    name: &str,
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let atom = sched.atom_table().intern(name).unwrap();
    if let Some(module) = sched.acquire_current_dispatch_module(&atom) {
        return module;
    }
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
    let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    sched.activate_portable_module(Arc::new(module)).unwrap()
}

/// The real receiver matches only stop, leaving routed test messages queued.
fn spawn_parked_receiver(sched: &mut Scheduler, _suffix: &str) -> DreamPid {
    let module = fixture_module(sched, "waiting_suspend");
    let function = sched.atom_table().intern("watched").unwrap();
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if matches!(sched.run_one(), RunResult::Waiting(ref waiting) if waiting == &pid) {
            return pid;
        }
    }
    panic!("real receiver did not park within the original bound");
}

/// Invoke the committed selected producer on this scheduler's owner.
fn start_call(sched: &mut Scheduler, fixture: &str, function: &str, args: &[Term]) -> DreamPid {
    let module = fixture_module(sched, fixture);
    let function = sched.atom_table().intern(function).unwrap();
    let entry = sched.prepare_selected_direct_entry(function, args).unwrap();
    sched.spawn_activated_module(module, entry, SpawnOpts::default())
}

/// Build a two-scheduler set with P fixed on scheduler 0 and Q fixed on
/// scheduler 1. Returns the schedulers plus P and Q.
fn two_scheds_with_pinned_pair() -> (Vec<Scheduler>, DreamPid, DreamPid) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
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

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

#[derive(Default)]
struct PidVisitor(Vec<DreamPid>);
impl OwnedTermVisitor for PidVisitor {
    type Error = core::convert::Infallible;
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        if let OwnedTermVisitEvent::Pid(pid) = event {
            self.0.push(pid);
        }
        Ok(())
    }
}

fn is_signal_message(
    msg: &OwnedTerm,
    tag: &str,
    subject: &DreamPid,
    reference: Option<&erly_symbols::Ref>,
) -> bool {
    let mut visitor = PidVisitor::default();
    msg.clone()
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("qualified signal PID"));
    let value = dreamvm_etf::owned_to_etf(msg.clone()).unwrap();
    let Term::Tuple(fields) = &value else {
        return false;
    };
    let shape = if tag == "EXIT" {
        fields.len() == 3 && fields[1] == Term::Pid(subject.to_erly()) && fields[2] == atom("boom")
    } else {
        fields.len() == 5
            && fields[2] == atom("process")
            && fields[3] == Term::Pid(subject.to_erly())
            && fields[4] == atom("boom")
            && reference.is_some_and(|reference| fields[1] == Term::Reference(reference.clone()))
    };
    shape && fields[0] == atom(tag) && visitor.0.first() == Some(subject)
}

fn messages(sched: &mut Scheduler, pid: &DreamPid) -> Vec<OwnedTerm> {
    let mut messages = Vec::new();
    for _ in 0..8 {
        match sched.test_take_mailbox_message(pid) {
            Ok(Some(message)) => messages.push(message),
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
            )) => {}
            Err(error) => panic!("selected mailbox projection failed: {error:?}"),
        }
    }
    panic!("signal mailbox projection exceeded the original settle bound");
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

    let producer = start_call(
        &mut scheds[SCHED_P],
        "signal_drain_sites",
        "exit_port",
        &[Term::Pid(q.to_erly()), atom("kill")],
    );
    let mut returned = false;
    for _ in 0..8 {
        if let RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value) =
            scheds[SCHED_P].run_one()
            && pid == producer
        {
            assert_eq!(dreamvm_etf::owned_to_etf(value).unwrap(), atom("true"));
            returned = true;
            break;
        }
    }
    assert!(returned, "real exit/2 producer must return true");
    let _ = p;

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
    assert_eq!(
        scheds[SCHED_Q].test_with_resident(&q, |process| process.flags.trap_exit),
        Some(false),
        "Q must not trap the authored abnormal exit"
    );
    start_call(
        &mut scheds[SCHED_Q],
        "signal_drain_sites",
        "exit_port",
        &[Term::Pid(q.to_erly()), atom("boom")],
    );
    settle(&mut scheds[SCHED_Q]);
    assert!(
        !scheds[SCHED_Q].test_contains_resident(&q),
        "the real exit/2 producer must retire Q before its cascade is observed"
    );

    // The link-exit must have routed onto scheduler 0's inbox; drain + apply it.
    settle(&mut scheds[SCHED_P]);

    // P must observe the fully settled trap-exit message with Q's qualified
    // identity and exact reason, rather than treating queued work as delivery.
    let delivered = messages(&mut scheds[SCHED_P], &p);
    assert!(
        delivered
            .iter()
            .any(|message| is_signal_message(message, "EXIT", &q, None)),
        "sibling link exit must deliver exact current-VM Q and boom: {delivered:?}"
    );
}

// ---------------------------------------------------------------------------
// monitor-DOWN cascade cross-scheduler
// ---------------------------------------------------------------------------

/// A dying monitored process Q on scheduler 1, watched by P on scheduler 0, must
/// deliver default and custom-tagged DOWN tuples to P. The `exit_process`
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
    let tagged_mref = scheds[SCHED_Q]
        .vm_identity_domain()
        .mint_ref([6, 0, 0])
        .expect("the tagged monitor reference fits the scheduler VM");
    let custom_tag = Atom::from_utf8(b"custom_down").unwrap();

    // Seed the monitor: P (watcher) records monitors_out[ref] = Q on scheduler 0;
    // Q (target) records monitors_in[ref] = P on scheduler 1.
    scheds[SCHED_P]
        .test_with_resident_mut_preserving_membership(&p, |p_proc| {
            p_proc
                .rare_mut()
                .monitors_out
                .insert(mref.clone(), OutgoingMonitorTarget::Pid(q.clone()));
            p_proc.try_reserve_selected_monitor_tag().unwrap();
            p_proc.rare_mut().selected_monitor_tags.insert(
                tagged_mref.clone(),
                OwnedTerm::portable_atom(custom_tag.clone()),
            );
            p_proc
                .rare_mut()
                .monitors_out
                .insert(tagged_mref.clone(), OutgoingMonitorTarget::Pid(q.clone()));
        })
        .expect("P on sched 0");
    scheds[SCHED_Q]
        .test_with_resident_mut_preserving_membership(&q, |q_proc| {
            q_proc
                .rare_mut()
                .monitors_in
                .insert(mref.clone(), p.clone());
            q_proc
                .rare_mut()
                .monitors_in
                .insert(tagged_mref.clone(), p.clone());
        })
        .expect("Q on sched 1");

    // Q exits. The monitor-DOWN cascade runs under scheduler 1's Store authority.
    assert_eq!(
        scheds[SCHED_Q].test_with_resident(&q, |process| process.flags.trap_exit),
        Some(false),
        "Q must not trap the authored abnormal exit"
    );
    start_call(
        &mut scheds[SCHED_Q],
        "signal_drain_sites",
        "exit_port",
        &[Term::Pid(q.to_erly()), atom("boom")],
    );
    settle(&mut scheds[SCHED_Q]);
    assert!(
        !scheds[SCHED_Q].test_contains_resident(&q),
        "the real exit/2 producer must retire Q before its cascade is observed"
    );

    // The DOWN must have routed onto scheduler 0's inbox; drain + apply it.
    settle(&mut scheds[SCHED_P]);

    let delivered = messages(&mut scheds[SCHED_P], &p);
    assert!(
        delivered.iter().any(|message| is_signal_message(
            message,
            "DOWN",
            &q,
            Some(&mref.to_erly())
        )),
        "sibling monitor must deliver exact Ref, current-VM Q and boom: {delivered:?}"
    );
    assert!(
        delivered.iter().any(|message| is_signal_message(
            message,
            "custom_down",
            &q,
            Some(&tagged_mref.to_erly())
        )),
        "sibling monitor must retain its custom DOWN tag: {delivered:?}"
    );
    assert_eq!(
        delivered.len(),
        2,
        "each monitor publishes exactly one DOWN"
    );
    scheds[SCHED_P]
        .test_with_resident(&p, |process| {
            let rare = process.rare_opt().unwrap();
            assert!(!rare.monitors_out.contains_key(&mref));
            assert!(!rare.monitors_out.contains_key(&tagged_mref));
            assert!(!rare.selected_monitor_tags.contains_key(&tagged_mref));
        })
        .unwrap();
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

    let producer = start_call(
        &mut scheds[SCHED_P],
        "selected_send_destinations",
        "bang",
        &[Term::Atom(name.atom().clone()), Term::SmallInteger(7)],
    );
    let mut returned = false;
    for _ in 0..8 {
        if let RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value) =
            scheds[SCHED_P].run_one()
            && pid == producer
        {
            assert_eq!(
                dreamvm_etf::owned_to_etf(value).unwrap(),
                Term::SmallInteger(7)
            );
            returned = true;
            break;
        }
    }
    assert!(returned, "real registered send must return its payload");
    let _ = p;
    settle(&mut scheds[SCHED_Q]);
    let got = messages(&mut scheds[SCHED_Q], &q)
        .into_iter()
        .any(|message| dreamvm_etf::owned_to_etf(message).unwrap() == Term::SmallInteger(7));
    assert!(got, "registered-name send must reach the sibling mailbox");
}

// Boot applications start before SchedulerSet wires the final topology. Both
// the same-home and routed producer must wake that original resident after
// external ingress closes, including its parked MONITOR prefix.
#[test]
fn monitor_exit_wakes_prewired_trapping_resident_during_shutdown() {
    for producer_home in [0, 1] {
        for reason in ["shutdown", "kill"] {
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut primary = Scheduler::new(AtomTable::default(), bifs).unwrap();
            let target = start_call(&mut primary, "monitor_exit_shutdown", "resident", &[]);
            settle(&mut primary);
            let mut scheds = SchedulerSet::build(primary, 4).into_schedulers();
            scheds[0].begin_cooperative_shutdown();
            scheds[0].begin_shutdown_drain();
            let producer = start_call(
                &mut scheds[producer_home],
                "monitor_exit_shutdown",
                "stop",
                &[Term::Pid(target.to_erly()), atom(reason)],
            );
            let mut returned = false;
            for _ in 0..128 {
                for sched in &mut scheds {
                    if let RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value) =
                        sched.run_one()
                        && pid == producer
                    {
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(value).unwrap(),
                            atom(if reason == "kill" { "killed" } else { "normal" })
                        );
                        returned = true;
                    }
                }
                if returned {
                    break;
                }
            }
            assert!(returned, "monitor/exit must finish on home {producer_home}");
        }
    }
}
