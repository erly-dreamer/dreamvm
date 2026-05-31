//! The supervisor restart logic runs on a FOREIGN substrate (ADR 0034).
//!
//! This stresses the substrate-generic core directly: a `StubSubstrate`
//! (the DREAM shape in miniature -- no `Node`, no mailbox, no clock) drives
//! `SupervisorHost<StubSubstrate::Mailbox>`. The closure-out protocol the
//! runtime bridges implement is exercised here by a small in-test helper
//! (`drain_starts`) that plays the bridge role: pop a pending start, invoke
//! the user starter, feed the pid back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SubstrateEvent};
use erly_node_substrate_conformance::StubSubstrate;
use erly_supervisor_host_core::{
    ChildSpec, ChildType, Modules, RestartStrategy, RestartType, Shutdown, SupervisorEvent,
    SupervisorHost, SupervisorHostError,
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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn counting_start_fn(counter: Arc<Mutex<u32>>) -> StartFn {
    Arc::new(move |substrate: &mut StubSubstrate| {
        *counter.lock().unwrap() += 1;
        Ok(substrate.local_pid())
    })
}

fn spec(id: &str, shutdown: Shutdown) -> ChildSpec {
    ChildSpec {
        id: atom(id),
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
                target: Term::Pid(await_info.pid),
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
        matches!(&events[0], SupervisorEvent::ChildTerminated { id, .. } if *id == atom("a")),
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
    assert_eq!(restarted, vec![atom("a"), atom("b"), atom("c")]);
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

    sup.request_terminate_child(&mut stub, &atom("w"))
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
            target: Term::Pid(await_info.pid),
            reason: atom_term("killed"),
        },
    )
    .expect("handle the awaited DOWN");

    assert!(!sup.has_pending_termination());
    assert!(sup.which_children().is_empty());

    let events = sup.take_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            SupervisorEvent::ShutdownError { id, reason: Term::Atom(r), .. }
            if *id == atom("w") && r.as_str() == "killed"
        )),
        "events: {events:?}"
    );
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
            target: Term::Pid(pid_b),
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
            target: Term::Pid(awaited_c.pid),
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
        sup.request_terminate_child(&mut stub, &atom("a")),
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

/// Regression: `remove_child_at` must drop the removed child's own entry
/// from `pending_starts`, not just shift higher entries. Reachable when a
/// drain aborted mid-way (Substrate error from `apply_start_result`) leaves
/// the failed idx queued and the user then calls `request_terminate_child`
/// for that child, hitting the pid=None short-circuit. Without the drop,
/// the stale idx would refer to the next-up child after the Vec shrinks,
/// and the next drain would invoke the wrong starter.
#[test]
fn remove_child_at_drops_self_from_pending_starts() {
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

    // Crash A. on_child_down clears its pid and queues a single restart;
    // pending_starts = [idx_A=0]. We do NOT drain (simulating a bridge that
    // aborted mid-drain via a Substrate error from apply_start_result).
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

    // User cleans up by terminating A (now pid=None). The short-circuit
    // calls remove_child_at(0).
    sup.request_terminate_child(&mut stub, &atom("a"))
        .expect("terminate non-running a");

    // After the fix: pending_starts is empty (A's queued restart was
    // dropped along with A). Before the fix: pending_starts still contained
    // [0], now referring to B's slot (B shifted from idx 1 to idx 0). The
    // next drain would invoke A's starter against B -- wrong starter for
    // the wrong child. Verified by next_pending_start returning None.
    assert!(
        sup.next_pending_start().is_none(),
        "pending_starts must drop the removed child's queued restart"
    );
    // B's pid is unchanged.
    assert_eq!(sup.count_children().active, 1);
}
