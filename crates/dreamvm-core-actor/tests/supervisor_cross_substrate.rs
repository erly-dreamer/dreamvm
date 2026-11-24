#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#[path = "support/substrate_conformance/mod.rs"]
mod substrate_conformance;

// The supervisor restart logic runs on a FOREIGN substrate (ADR 0034).
//
// This stresses the substrate-generic core directly: a `StubSubstrate`
// (the DREAM shape in miniature -- no `Node`, no mailbox, no clock) drives
// `SupervisorHost<StubSubstrate::Mailbox>`. The closure-out protocol the
// runtime bridges implement is exercised here by a small in-test helper
// (`drain_starts`) that plays the bridge role: pop a pending start, invoke
// the user starter, feed the pid back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use erly_etf::Term;
use dreamvm_core_actor::substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use substrate_conformance::StubSubstrate;
use dreamvm_core_actor::supervisor::{
    ChildSpec, ChildStatus, ChildType, Modules, RestartStrategy, RestartType, Shutdown,
    StartOutcome, SupervisorEvent, SupervisorHost, SupervisorHostError,
};
use erly_symbols::{Atom, Pid};

type Mb = <StubSubstrate as NodeSubstrate>::Mailbox;
type Sup = SupervisorHost<Mb>;
type StartFn = Arc<
    dyn Fn(
            &mut StubSubstrate,
        ) -> Result<Pid, SupervisorHostError<<StubSubstrate as NodeSubstrate>::Error>>
        + Send
        + Sync,
>;

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

/// A start_fn that counts its calls and hands back a pid the substrate hosts
/// as a real process.
///
/// The `spawn_local` is not incidental. `register_started_child` monitors the
/// returned pid, and every substrate answers a monitor on a local pid it has
/// no trace of with an immediate `noproc` and records nothing (OTP `bif.c`'s
/// `monitor` BIF, `local_process:` label). A bare `local_pid()` child would
/// model a process that was dead before the supervisor ever saw it.
fn counting_start_fn(counter: Arc<Mutex<u32>>) -> StartFn {
    Arc::new(move |substrate: &mut StubSubstrate| {
        *counter.lock().unwrap() += 1;
        let (pid, ()) = substrate
            .spawn_local(SpawnOptions::default())
            .expect("stub spawn is infallible");
        Ok(pid)
    })
}

fn spec(id: &str, shutdown: Shutdown) -> ChildSpec {
    ChildSpec {
        id: Atom::known(id),
        restart_type: RestartType::Permanent,
        shutdown,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    }
}

/// Bridge-like helper that owns the closure map for a test and plays the
/// `next_pending_start` / `apply_start_result` cycle.
struct Starters {
    map: HashMap<Atom, StartFn>,
}

impl Starters {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
        }
    }

    fn store(&mut self, id: Atom, start_fn: StartFn) {
        self.map.insert(id, start_fn);
    }

    /// The bridge loop: drain every queued start until `next_pending_start`
    /// returns `None`. Returns the number of start attempts performed.
    fn drain(&self, sup: &mut Sup, stub: &mut StubSubstrate) -> usize {
        let mut count = 0;
        while let Some(idx) = sup.next_pending_start() {
            let id = sup.spec_at(idx).id.clone();
            let starter = self.map.get(&id).expect("starter for child id");
            let result = starter(stub);
            sup.apply_start_result(stub, idx, result)
                .expect("apply_start_result");
            count += 1;
        }
        count
    }
}

/// Convenience: validate + invoke starter + register + drain.
fn start_child(
    sup: &mut Sup,
    starters: &mut Starters,
    stub: &mut StubSubstrate,
    s: ChildSpec,
    start_fn: StartFn,
) -> Result<Pid, SupervisorHostError<<StubSubstrate as NodeSubstrate>::Error>> {
    sup.validate_for_start(&s)?;
    let pid = start_fn(stub)?;
    starters.store(s.id.clone(), start_fn);
    sup.register_started_child(stub, s, pid.clone())?;
    starters.drain(sup, stub);
    Ok(pid)
}

fn start_dynamic_child(
    sup: &mut Sup,
    starters: &mut Starters,
    stub: &mut StubSubstrate,
    s: ChildSpec,
    start_fn: StartFn,
) -> Result<Pid, SupervisorHostError<<StubSubstrate as NodeSubstrate>::Error>> {
    sup.validate_for_dynamic_start(&s)?;
    let pid = start_fn(stub)?;
    starters.store(s.id.clone(), start_fn);
    sup.register_dynamic_started_child(stub, s, pid.clone())?;
    starters.drain(sup, stub);
    Ok(pid)
}

/// Feed the DOWN for whichever child the supervisor is currently awaiting, in a
/// loop, until the termination sequence completes. Mirrors the foreign-driver
/// job (in the blocking host the mailbox `recv` produces these).
fn drain_pending_downs(sup: &mut Sup, starters: &Starters, stub: &mut StubSubstrate) -> usize {
    let mut count = 0;
    while let Some(await_info) = sup.pending_await() {
        sup.handle_event(
            stub,
            SubstrateEvent::MonitorDown {
                ref_: await_info.mon_ref,
                target: dreamvm_core_actor::substrate::MonitorDownTarget::Pid(await_info.pid),
                reason: atom_term("killed"),
            },
        )
        .expect("handle_event on the foreign substrate");
        // The DOWN may complete a sequence and queue starts; drain them.
        starters.drain(sup, stub);
        count += 1;
    }
    count
}

#[test]
fn group_restart_runs_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForAll, 10, 60).expect("supervisor");
    let mut starters = Starters::new();

    let starts = Arc::new(Mutex::new(0u32));
    let pid_a = start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("a", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start a");
    start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("b", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start b");
    start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("c", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start c");
    let _ = sup.take_events();
    assert_eq!(*starts.lock().unwrap(), 3);

    sup.handle_event(
        &mut stub,
        SubstrateEvent::Exit {
            from: pid_a.clone(),
            reason: atom_term("crash"),
        },
    )
    .expect("handle A's exit");

    assert!(sup.has_pending_termination());
    assert_eq!(*starts.lock().unwrap(), 3);

    let downs = drain_pending_downs(&mut sup, &starters, &mut stub);
    assert_eq!(downs, 2);

    assert_eq!(*starts.lock().unwrap(), 6);
    assert_eq!(sup.count_children().active, 3);

    let events = sup.take_events();
    assert!(
        matches!(&events[0], SupervisorEvent::ChildTerminated { id, .. } if *id == Atom::known("a")),
        "first event is ChildTerminated for the failed child, got {:?}",
        events.first()
    );
    let restarted: Vec<Atom> = events
        .iter()
        .filter_map(|e| match e {
            SupervisorEvent::ChildRestarted { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        restarted,
        vec![Atom::known("a"), Atom::known("b"), Atom::known("c")]
    );
}

#[test]
fn mass_group_restart_removes_temporaries_and_ignores_stale_downs() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForAll, 100, 60).expect("supervisor");
    let mut starters = Starters::new();
    let starts = Arc::new(Mutex::new(0u32));
    let mut original = Vec::new();

    for index in 0..64 {
        let id = format!("child_{index}");
        let mut child_spec = spec(&id, Shutdown::BrutalKill);
        if index != 0 && index % 2 == 0 {
            child_spec.restart_type = RestartType::Temporary;
        }
        let pid = start_child(
            &mut sup,
            &mut starters,
            &mut stub,
            child_spec,
            counting_start_fn(Arc::clone(&starts)),
        )
        .expect("start mass child");
        let mon_ref = stub.monitor_ref(&pid).expect("child is monitored");
        original.push((pid, mon_ref));
    }
    let _ = sup.take_events();

    sup.handle_event(
        &mut stub,
        SubstrateEvent::Exit {
            from: original[0].0.clone(),
            reason: atom_term("crash"),
        },
    )
    .expect("start mass group restart");
    assert_eq!(drain_pending_downs(&mut sup, &starters, &mut stub), 63);

    let expected_ids: Vec<_> = (0..64)
        .filter(|index| *index == 0 || index % 2 == 1)
        .map(|index| Atom::known(&format!("child_{index}")))
        .collect();
    let actual_ids: Vec<_> = sup
        .which_children()
        .into_iter()
        .map(|child| child.id)
        .collect();
    assert_eq!(actual_ids, expected_ids);
    assert_eq!(sup.count_children().specs, 33);
    assert_eq!(sup.count_children().active, 33);
    assert_eq!(*starts.lock().unwrap(), 97);

    let active_before = sup.count_children().active;
    sup.handle_event(
        &mut stub,
        SubstrateEvent::MonitorDown {
            ref_: original[63].1.clone(),
            target: dreamvm_core_actor::substrate::MonitorDownTarget::Pid(original[63].0.clone()),
            reason: atom_term("late_stale_down"),
        },
    )
    .expect("stale DOWN is ignored");
    assert_eq!(sup.count_children().active, active_before);
}

#[test]
fn terminate_child_escalation_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForOne, 10, 60).expect("supervisor");
    let mut starters = Starters::new();

    let starts = Arc::new(Mutex::new(0u32));
    start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("w", Shutdown::Timeout(5_000)),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start w");
    let _ = sup.take_events();

    sup.request_terminate_child(&mut stub, &Atom::known("w"))
        .expect("request terminate");
    let await_info = sup.pending_await().expect("awaited");
    assert!(!await_info.escalated);
    assert!(matches!(await_info.shutdown, Shutdown::Timeout(5_000)));

    sup.escalate_in_flight(&mut stub).expect("escalate");
    assert!(sup.pending_await().expect("still awaiting").escalated);
    sup.escalate_in_flight(&mut stub).expect("re-escalate noop");

    let await_info = sup.pending_await().expect("still awaiting before DOWN");
    sup.handle_event(
        &mut stub,
        SubstrateEvent::MonitorDown {
            ref_: await_info.mon_ref,
            target: dreamvm_core_actor::substrate::MonitorDownTarget::Pid(await_info.pid),
            reason: atom_term("killed"),
        },
    )
    .expect("handle the awaited DOWN");

    assert!(!sup.has_pending_termination());
    // Permanent spec retained as NotRunning (OTP del_child/2 semantics).
    let which = sup.which_children();
    assert_eq!(
        which.len(),
        1,
        "permanent spec retained after terminate_child"
    );
    assert_eq!(
        which[0].status,
        ChildStatus::NotRunning,
        "terminated permanent child must appear as NotRunning"
    );

    let events = sup.take_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            SupervisorEvent::ShutdownError { id, reason: Term::Atom(r), .. }
            if *id == Atom::known("w") && r.as_str() == "killed"
        )),
        "events: {events:?}"
    );
}

#[test]
fn retained_child_can_be_restarted_then_deleted_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForOne, 10, 60).expect("supervisor");
    let mut starters = Starters::new();
    let id = Atom::known("worker");
    let starts = Arc::new(Mutex::new(0u32));
    let starter = counting_start_fn(Arc::clone(&starts));
    let first = start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("worker", Shutdown::BrutalKill),
        Arc::clone(&starter),
    )
    .expect("start worker");

    assert!(matches!(
        sup.validate_for_restart::<<StubSubstrate as NodeSubstrate>::Error>(&id),
        Err(SupervisorHostError::ChildRunning { .. })
    ));
    assert!(matches!(
        sup.delete_child(&mut stub, &id),
        Err(SupervisorHostError::ChildRunning { .. })
    ));

    sup.request_terminate_child(&mut stub, &id)
        .expect("terminate worker");
    drain_pending_downs(&mut sup, &starters, &mut stub);
    assert_eq!(sup.which_children()[0].status, ChildStatus::NotRunning);

    let idx = sup
        .validate_for_restart::<<StubSubstrate as NodeSubstrate>::Error>(&id)
        .expect("retained worker can restart");
    assert_eq!(sup.spec_at(idx).id, id);
    let second = starter(&mut stub).expect("restart closure");
    sup.register_restarted_child(&mut stub, &id, second.clone())
        .expect("register restarted worker");
    assert_ne!(first, second);
    assert_eq!(sup.which_children()[0].status, ChildStatus::Running(second));
    assert_eq!(*starts.lock().unwrap(), 2);

    sup.request_terminate_child(&mut stub, &id)
        .expect("terminate restarted worker");
    drain_pending_downs(&mut sup, &starters, &mut stub);
    sup.delete_child(&mut stub, &id)
        .expect("delete stopped worker spec");
    assert_eq!(sup.count_children().specs, 0);
    assert!(matches!(
        sup.delete_child(&mut stub, &id),
        Err(SupervisorHostError::ChildNotFound { .. })
    ));
}

#[test]
fn buffered_sibling_down_does_not_strand_group_restart() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForAll, 10, 60).expect("supervisor");
    let mut starters = Starters::new();

    let starts = Arc::new(Mutex::new(0u32));
    let pid_a = start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("a", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start a");
    let pid_b = start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("b", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start b");
    start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("c", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start c");
    let _ = sup.take_events();

    let ref_b = stub.monitor_ref(&pid_b).expect("b is monitored");

    sup.handle_event(
        &mut stub,
        SubstrateEvent::Exit {
            from: pid_a,
            reason: atom_term("crash"),
        },
    )
    .expect("handle A's exit");
    let awaited = sup.pending_await().expect("a sibling is awaited");
    assert_ne!(
        awaited.mon_ref, ref_b,
        "C is awaited first; B is the buffered case"
    );

    sup.handle_event(
        &mut stub,
        SubstrateEvent::MonitorDown {
            ref_: ref_b.clone(),
            target: dreamvm_core_actor::substrate::MonitorDownTarget::Pid(pid_b),
            reason: atom_term("killed"),
        },
    )
    .expect("buffer B's DOWN");
    assert!(sup.has_pending_termination());

    let awaited_c = sup.pending_await().expect("still awaiting C");
    sup.handle_event(
        &mut stub,
        SubstrateEvent::MonitorDown {
            ref_: awaited_c.mon_ref,
            target: dreamvm_core_actor::substrate::MonitorDownTarget::Pid(awaited_c.pid),
            reason: atom_term("killed"),
        },
    )
    .expect("handle C's DOWN");
    starters.drain(&mut sup, &mut stub);

    assert!(!sup.has_pending_termination());
    assert_eq!(sup.count_children().active, 3);
    assert_eq!(*starts.lock().unwrap(), 6);
}

#[test]
fn mutating_ops_rejected_mid_termination_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForAll, 10, 60).expect("supervisor");
    let mut starters = Starters::new();

    let starts = Arc::new(Mutex::new(0u32));
    let pid_a = start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("a", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start a");
    start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("b", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start b");
    let _ = sup.take_events();

    sup.handle_event(
        &mut stub,
        SubstrateEvent::Exit {
            from: pid_a,
            reason: atom_term("crash"),
        },
    )
    .expect("handle A's exit");
    assert!(sup.has_pending_termination());

    let s = spec("c", Shutdown::BrutalKill);
    assert!(matches!(
        sup.validate_for_start::<<StubSubstrate as NodeSubstrate>::Error>(&s),
        Err(SupervisorHostError::TerminationInProgress)
    ));
    assert!(matches!(
        sup.request_terminate_child(&mut stub, &Atom::known("a")),
        Err(SupervisorHostError::TerminationInProgress)
    ));
    assert!(matches!(
        sup.drive_retries(&mut stub),
        Err(SupervisorHostError::TerminationInProgress)
    ));
    // start_dynamic_child path: validate_for_dynamic_start also runs the idle
    // guard first, so it reports TerminationInProgress.
    let d = spec("d", Shutdown::BrutalKill);
    assert!(matches!(
        sup.validate_for_dynamic_start::<<StubSubstrate as NodeSubstrate>::Error>(&d),
        Err(SupervisorHostError::TerminationInProgress)
    ));

    drain_pending_downs(&mut sup, &starters, &mut stub);
    assert!(!sup.has_pending_termination());
    start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("c", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start_child works once idle");

    // Suppress unused warning: starters and start_dynamic_child both reachable
    // via the start path above.
    let _ = (start_dynamic_child as fn(_, _, _, _, _) -> _,);
}

/// F-0003: `request_terminate_child` on a running permanent child retains the
/// spec as `NotRunning` after the DOWN (OTP `del_child/2`, `supervisor.erl:1835`).
#[test]
fn terminate_permanent_child_retains_spec_as_not_running() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForOne, 10, 60).expect("supervisor");
    let mut starters = Starters::new();

    let starts = Arc::new(Mutex::new(0u32));
    start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("a", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start a");
    start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("b", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start b");
    let _ = sup.take_events();

    // Request termination of a running permanent child.
    sup.request_terminate_child(&mut stub, &Atom::known("a"))
        .expect("request terminate a");
    assert!(sup.has_pending_termination(), "awaiting A's DOWN");

    // Feed the expected DOWN.
    let await_info = sup.pending_await().expect("awaiting a");
    sup.handle_event(
        &mut stub,
        SubstrateEvent::MonitorDown {
            ref_: await_info.mon_ref,
            target: dreamvm_core_actor::substrate::MonitorDownTarget::Pid(await_info.pid),
            reason: atom_term("killed"),
        },
    )
    .expect("handle A's DOWN");
    starters.drain(&mut sup, &mut stub);

    // Permanent spec retained as NotRunning; B unaffected.
    assert_eq!(
        sup.count_children().specs,
        2,
        "permanent spec retained after terminate_child"
    );
    let which = sup.which_children();
    let wa = which
        .iter()
        .find(|c| c.id == Atom::known("a"))
        .expect("a retained");
    assert_eq!(
        wa.status,
        ChildStatus::NotRunning,
        "terminated permanent child must appear as NotRunning"
    );
    assert_eq!(sup.count_children().active, 1, "b still running");
    // No pending starts from the terminate sequence (no restart queued).
    assert!(sup.next_pending_start().is_none());
}

/// F-0003: `request_terminate_child` on a non-running permanent child (pid=None,
/// queued for restart) retains the spec, cancels the queued restart, and clears
/// the restarting flag -- without calling `remove_child_at`.
///
/// OTP semantics: `do_terminate` is a no-op when `pid=undefined`;
/// `del_child/2` keeps the spec with `pid=undefined`.
///
/// This is also the regression guard for the original `remove_child_at`
/// pending-starts-cleanup invariant: the cancel path must clear A's entry
/// from `pending_starts` so the next drain does not attempt a stale restart.
#[test]
fn terminate_non_running_permanent_child_retains_spec_and_cancels_restart() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForOne, 10, 60).expect("supervisor");
    let mut starters = Starters::new();

    let starts = Arc::new(Mutex::new(0u32));
    let pid_a = start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("a", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start a");
    start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec("b", Shutdown::BrutalKill),
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start b");
    let _ = sup.take_events();

    // Crash A. on_child_down clears its pid and queues a single restart in
    // pending_starts. We do NOT drain (simulating a bridge that aborted).
    sup.handle_event(
        &mut stub,
        SubstrateEvent::Exit {
            from: pid_a,
            reason: atom_term("crash"),
        },
    )
    .expect("handle A's exit");
    assert!(
        !sup.has_pending_termination(),
        "OneForOne queues a single restart, no group termination"
    );

    // User explicitly terminates A while it is not running (pid=None).
    sup.request_terminate_child(&mut stub, &Atom::known("a"))
        .expect("terminate non-running a");

    // Permanent spec retained: both entries still present.
    assert_eq!(
        sup.count_children().specs,
        2,
        "permanent spec retained after terminate on non-running child"
    );
    let which = sup.which_children();
    let wa = which
        .iter()
        .find(|c| c.id == Atom::known("a"))
        .expect("a retained");
    assert_eq!(
        wa.status,
        ChildStatus::NotRunning,
        "terminated permanent child appears as NotRunning"
    );
    // Queued restart cancelled: the next drain must NOT re-spawn A.
    assert!(
        sup.next_pending_start().is_none(),
        "pending restart cancelled by terminate_child on non-running permanent child"
    );
    // B's pid is unchanged.
    assert_eq!(sup.count_children().active, 1);
}

// ---------------------------------------------------------------------------
// F-0007: StartOutcome::Ignored on initial start and restart path
// ---------------------------------------------------------------------------

/// F-0007: `register_ignored_child` for a non-temporary spec retains the spec
/// with `pid=undefined`. The child appears as `NotRunning` in `which_children`.
///
/// OTP `handle_start_child` (`supervisor.erl:1395`): `{ok, undefined}` for a
/// non-temporary child -> `save_child(Child#child{pid=undefined}, State)`.
#[test]
fn register_ignored_child_retains_spec_for_non_temporary() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForOne, 5, 60).expect("supervisor");

    let s = ChildSpec {
        id: Atom::known("ignorable"),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };
    sup.validate_for_start::<<StubSubstrate as NodeSubstrate>::Error>(&s)
        .expect("valid spec");
    sup.register_ignored_child(&mut stub, s)
        .expect("register_ignored_child");

    // Spec retained with pid=None.
    let which = sup.which_children();
    assert_eq!(which.len(), 1, "spec retained");
    assert_eq!(
        which[0].status,
        ChildStatus::NotRunning,
        "ignored non-temporary child appears as NotRunning"
    );
    assert_eq!(sup.count_children().specs, 1);
    assert_eq!(sup.count_children().active, 0);
}

/// F-0007: `register_ignored_child` for a temporary spec drops the spec
/// entirely (spec was never committed to self.children at initial-start time).
///
/// OTP `handle_start_child` (`supervisor.erl:1396`): `{ok, undefined}` for a
/// temporary child -> `{{ok, undefined}, State}` (State unchanged, spec not added).
#[test]
fn register_ignored_child_drops_temporary_spec() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForOne, 5, 60).expect("supervisor");

    let s = ChildSpec {
        id: Atom::known("ephemeral"),
        restart_type: RestartType::Temporary,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };
    sup.validate_for_start::<<StubSubstrate as NodeSubstrate>::Error>(&s)
        .expect("valid spec");
    sup.register_ignored_child(&mut stub, s)
        .expect("register_ignored_child");

    // Temporary + ignored: spec not stored.
    assert_eq!(
        sup.count_children().specs,
        0,
        "temporary spec dropped on ignore"
    );
    assert!(sup.which_children().is_empty());
}

/// F-0007: `apply_start_outcome(Ignored)` on the RESTART path retains the
/// non-temporary spec with `pid=None`.
///
/// OTP `start_children` (`supervisor.erl:1006`): `{ok, undefined}` for a
/// non-temporary child falls through to `{update, Child#child{pid=undefined}}`.
#[test]
fn apply_start_outcome_ignored_retains_non_temporary_spec_on_restart() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForOne, 5, 60).expect("supervisor");
    let mut starters = Starters::new();

    let starts = Arc::new(Mutex::new(0u32));
    let pid_a = start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        ChildSpec {
            id: Atom::known("a"),
            restart_type: RestartType::Permanent,
            shutdown: Shutdown::BrutalKill,
            child_type: ChildType::Worker,
            modules: Modules::Dynamic,
            significant: false,
        },
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start a");
    let _ = sup.take_events();

    // Crash A: the supervisor queues a restart.
    sup.handle_event(
        &mut stub,
        SubstrateEvent::Exit {
            from: pid_a,
            reason: atom_term("crash"),
        },
    )
    .expect("handle A's exit");

    // Bridge pops the pending start and feeds back `Ignored`.
    let idx = sup.next_pending_start().expect("restart queued");
    sup.apply_start_outcome(
        &mut stub,
        idx,
        Ok::<StartOutcome, SupervisorHostError<<StubSubstrate as NodeSubstrate>::Error>>(
            StartOutcome::Ignored,
        ),
    )
    .expect("apply_start_outcome Ignored");

    // Spec retained with pid=None; no monitor, no restart event.
    let which = sup.which_children();
    assert_eq!(which.len(), 1, "spec retained after ignored restart");
    assert_eq!(
        which[0].status,
        ChildStatus::NotRunning,
        "ignored restart: child appears as NotRunning"
    );
    assert_eq!(sup.count_children().active, 0);
}

/// F-0007: `apply_start_outcome(Ignored)` on the RESTART path for a
/// non-temporary child retains the spec as not running.
#[test]
fn apply_start_outcome_ignored_retains_transient_spec_on_restart() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup =
        Sup::with_substrate(&mut stub, RestartStrategy::OneForOne, 5, 60).expect("supervisor");
    let mut starters = Starters::new();

    let starts = Arc::new(Mutex::new(0u32));
    // This exercises the non-temporary branch. Temporary children never reach
    // the restart-path apply_start_outcome(Ignored) arm: on_child_down removes
    // them immediately instead of queuing a restart.
    let _ = starts; // not used in this path
    let spec = ChildSpec {
        id: Atom::known("transient_child"),
        restart_type: RestartType::Transient,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };
    let pid_t = start_child(
        &mut sup,
        &mut starters,
        &mut stub,
        spec,
        counting_start_fn(Arc::clone(&starts)),
    )
    .expect("start transient");
    let _ = sup.take_events();

    // Crash with abnormal reason -> transient is restarted.
    sup.handle_event(
        &mut stub,
        SubstrateEvent::Exit {
            from: pid_t,
            reason: atom_term("crash"),
        },
    )
    .expect("handle transient exit");

    // Now simulate the restart closure returning Ignored on the restart path.
    // For a transient child Ignored on restart: non-temporary Ignored keeps
    // the spec. Transient is not temporary, so it should be kept.
    let idx = sup.next_pending_start().expect("restart queued");
    sup.apply_start_outcome(
        &mut stub,
        idx,
        Ok::<StartOutcome, SupervisorHostError<<StubSubstrate as NodeSubstrate>::Error>>(
            StartOutcome::Ignored,
        ),
    )
    .expect("apply Ignored to transient restart");

    // Transient (non-temporary): spec retained as NotRunning.
    assert_eq!(
        sup.count_children().specs,
        1,
        "transient spec retained on ignored restart"
    );
    let which = sup.which_children();
    assert_eq!(which[0].status, ChildStatus::NotRunning);
}
