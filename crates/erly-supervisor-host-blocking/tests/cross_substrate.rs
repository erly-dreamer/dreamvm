//! The supervisor restart logic runs on a FOREIGN substrate (ADR 0034).
//!
//! This is the real payoff of the seam for the supervisor host: the same
//! restart-strategy + synchronous-shutdown logic that the blocking driver runs
//! over a concrete `erly-node-blocking` `Node` runs unchanged over the spike's
//! in-memory `StubSubstrate` -- the DREAM shape in miniature. No `Node`, no
//! mailbox, no clock.
//!
//! It stresses the piece the trivial `EchoHost` spike did not: the
//! **synchronous-shutdown state machine**. A group restart and a
//! `terminate_child` are driven purely by feeding the awaited DOWN events
//! (and, for the timeout path, calling `escalate_in_flight`) -- exactly what a
//! foreign cooperative scheduler does in place of the blocking driver's
//! `Mailbox::recv` + deadline clock. The supervisor never blocks; all waiting
//! is the (here, synthetic) driver's job.

use std::sync::{Arc, Mutex};

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SubstrateEvent};
use erly_node_substrate_conformance::StubSubstrate;
use erly_supervisor_host_blocking::{
    ChildSpec, ChildType, Modules, RestartStrategy, RestartType, Shutdown, StartFn,
    SupervisorEvent, SupervisorHost, SupervisorHostError,
};
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

/// A `start_fn` over the foreign substrate: bump a shared counter and allocate a
/// fresh pid from the stub's process table. Infallible (the stub's `local_pid`
/// cannot fail), so the substrate-error arm never fires.
fn counting_start_fn(counter: Arc<Mutex<u32>>) -> StartFn<StubSubstrate> {
    Arc::new(move |substrate: &mut StubSubstrate| {
        *counter.lock().unwrap() += 1;
        Ok(substrate.local_pid())
    })
}

fn spec(id: &str, counter: Arc<Mutex<u32>>, shutdown: Shutdown) -> ChildSpec<StubSubstrate> {
    ChildSpec {
        id: atom(id),
        start_fn: counting_start_fn(counter),
        restart_type: RestartType::Permanent,
        shutdown,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    }
}

/// Feed the DOWN for whichever child the supervisor is currently awaiting, in a
/// loop, until the termination sequence completes. This is the foreign driver's
/// job: in the blocking host the mailbox `recv` produces these; here the test
/// synthesises each from `pending_await()`.
fn drain_pending_downs(sup: &mut SupervisorHost<StubSubstrate>, stub: &mut StubSubstrate) -> usize {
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
        count += 1;
    }
    count
}

/// A `one_for_all` group restart -- the multi-child synchronous-shutdown state
/// machine -- runs end to end over the foreign substrate.
///
/// The supervisor logic is unchanged from the blocking path: it sends the exits
/// via `NodeSubstrate::exit` and records the awaited child, then returns. The
/// test (standing in for a foreign scheduler) feeds each sibling's DOWN; the
/// machine advances child by child, then runs the deferred completion (restart
/// every survivor). Crucially, the supervisor never blocks and never touches a
/// `Mailbox`.
#[test]
fn group_restart_runs_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup = SupervisorHost::with_substrate(&mut stub, RestartStrategy::OneForAll, 10, 60)
        .expect("supervisor spawns on the foreign substrate");

    let starts = Arc::new(Mutex::new(0u32));
    let pid_a = sup
        .start_child(
            &mut stub,
            spec("a", Arc::clone(&starts), Shutdown::BrutalKill),
        )
        .expect("start a");
    sup.start_child(
        &mut stub,
        spec("b", Arc::clone(&starts), Shutdown::BrutalKill),
    )
    .expect("start b");
    sup.start_child(
        &mut stub,
        spec("c", Arc::clone(&starts), Shutdown::BrutalKill),
    )
    .expect("start c");
    let _ = sup.take_events();
    assert_eq!(*starts.lock().unwrap(), 3, "three children started");

    // Trigger the one_for_all restart by feeding A's exit. The pid-scan `Exit`
    // path avoids needing A's (host-internal) monitor ref for the trigger.
    sup.handle_event(
        &mut stub,
        SubstrateEvent::Exit {
            from: pid_a.clone(),
            reason: atom_term("crash"),
        },
    )
    .expect("handle A's exit");

    // The supervisor is now mid-shutdown, awaiting the siblings' DOWNs. It must
    // NOT have restarted anything yet (the group restart waits for every child
    // to be confirmed dead first).
    assert!(
        sup.has_pending_termination(),
        "a termination sequence is in flight after the trigger"
    );
    assert_eq!(
        *starts.lock().unwrap(),
        3,
        "no restart happens before every sibling is confirmed dead"
    );

    // Feed the awaited DOWNs (b and c). The two non-failed alive siblings are
    // terminated and confirmed dead, one at a time.
    let downs = drain_pending_downs(&mut sup, &mut stub);
    assert_eq!(
        downs, 2,
        "two siblings (b, c) were terminated over the substrate"
    );

    // The deferred completion ran: every child was restarted.
    assert_eq!(
        *starts.lock().unwrap(),
        6,
        "the group restart re-ran every child's start_fn"
    );
    assert_eq!(
        sup.count_children().active,
        3,
        "all three children running again"
    );

    // Events: ChildTerminated{a} (the trigger), then ChildRestarted a, b, c.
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
    assert_eq!(
        restarted,
        vec![atom("a"), atom("b"), atom("c")],
        "every child restarts, in start order, over the foreign substrate"
    );
}

/// `terminate_child` + the `Timeout` -> `kill` escalation run over the foreign
/// substrate, driven by `request_terminate_child` / `escalate_in_flight` /
/// fed-in DOWN -- the substrate-neutral halves of the blocking driver's pump.
#[test]
fn terminate_child_escalation_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup = SupervisorHost::with_substrate(&mut stub, RestartStrategy::OneForOne, 10, 60)
        .expect("supervisor spawns on the foreign substrate");

    let starts = Arc::new(Mutex::new(0u32));
    sup.start_child(
        &mut stub,
        spec("w", Arc::clone(&starts), Shutdown::Timeout(5_000)),
    )
    .expect("start w");
    let _ = sup.take_events();

    // Request termination: the exit signal is sent, but the child is not yet
    // confirmed dead -- a `PendingTermination` is in flight.
    sup.request_terminate_child(&mut stub, &atom("w"))
        .expect("request terminate");
    let await_info = sup
        .pending_await()
        .expect("a child is being awaited after request_terminate_child");
    assert!(!await_info.escalated, "not yet escalated");
    assert!(
        matches!(await_info.shutdown, Shutdown::Timeout(5_000)),
        "the awaited child carries its Timeout shutdown policy"
    );

    // Simulate the grace window elapsing: the foreign driver escalates to kill.
    sup.escalate_in_flight(&mut stub).expect("escalate");
    assert!(
        sup.pending_await().expect("still awaiting").escalated,
        "the in-flight child was escalated to kill"
    );
    // Idempotent: a second escalate is a no-op.
    sup.escalate_in_flight(&mut stub)
        .expect("re-escalate is a no-op");

    // Feed the now-guaranteed DOWN: the termination completes and the entry is
    // removed (terminate_child's deferred completion).
    let await_info = sup.pending_await().expect("still awaiting before the DOWN");
    sup.handle_event(
        &mut stub,
        SubstrateEvent::MonitorDown {
            ref_: await_info.mon_ref,
            target: Term::Pid(await_info.pid),
            reason: atom_term("killed"),
        },
    )
    .expect("handle the awaited DOWN");

    assert!(
        !sup.has_pending_termination(),
        "termination completed once the DOWN was fed in"
    );
    assert!(
        sup.which_children().is_empty(),
        "terminate_child removed the entry over the foreign substrate"
    );

    // The child ignored `shutdown` and had to be force-killed within its
    // timeout, so OTP reports a shutdown_error (supervisor.erl:1646-1654:
    // `killed` is NOT in the timeout-branch clean set).
    let events = sup.take_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            SupervisorEvent::ShutdownError { id, reason: Term::Atom(r), .. }
            if *id == atom("w") && r.as_str() == "killed"
        )),
        "a force-killed Timeout child reports ShutdownError(killed); events: {events:?}"
    );
}

/// Regression: a sibling that crashes during a group-restart termination window
/// (its `MonitorDown` buffered before the sequence reaches it) must not strand
/// the sequence. Each real DOWN is delivered exactly once -- the blocking driver
/// cannot re-synthesise a buffered one from `pending_await`, so a stranded
/// buffered DOWN would hang `drive_pending` forever. The fix: `pump_next`
/// consumes a matching buffered DOWN instead of awaiting a fresh one.
///
/// This is the two-near-simultaneous-failures-under-`one_for_all` scenario, the
/// strategy's core reason to exist.
#[test]
fn buffered_sibling_down_does_not_strand_group_restart() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup = SupervisorHost::with_substrate(&mut stub, RestartStrategy::OneForAll, 10, 60)
        .expect("supervisor spawns on the foreign substrate");

    let starts = Arc::new(Mutex::new(0u32));
    let pid_a = sup
        .start_child(
            &mut stub,
            spec("a", Arc::clone(&starts), Shutdown::BrutalKill),
        )
        .expect("start a");
    let pid_b = sup
        .start_child(
            &mut stub,
            spec("b", Arc::clone(&starts), Shutdown::BrutalKill),
        )
        .expect("start b");
    sup.start_child(
        &mut stub,
        spec("c", Arc::clone(&starts), Shutdown::BrutalKill),
    )
    .expect("start c");
    let _ = sup.take_events();

    // Capture B's monitor ref so its DOWN can be fed out of order.
    let ref_b = stub.monitor_ref(&pid_b).expect("b is monitored");

    // A fails -> one_for_all terminates the alive siblings in reverse start
    // order [C, B]; the supervisor awaits C first.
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

    // B *also* crashes now (near-simultaneous failure): its DOWN arrives while C
    // is awaited, so it is buffered onto pending_redispatch.
    sup.handle_event(
        &mut stub,
        SubstrateEvent::MonitorDown {
            ref_: ref_b.clone(),
            target: Term::Pid(pid_b),
            reason: atom_term("killed"),
        },
    )
    .expect("buffer B's DOWN");
    assert!(
        sup.has_pending_termination(),
        "still terminating; B's DOWN was buffered, not the awaited one"
    );

    // Feed ONLY the currently-awaited child's DOWN (C), exactly once. The
    // blocking driver could not re-synthesise B's DOWN -- it lives in the buffer,
    // not the substrate.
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

    // The fix: advancing to B consumed its buffered DOWN; the sequence completed
    // with no re-feed. Pre-fix, B stays awaited forever (the driver would hang).
    assert!(
        !sup.has_pending_termination(),
        "buffered sibling DOWN must not strand the group restart"
    );
    assert_eq!(
        sup.count_children().active,
        3,
        "all three children restarted"
    );
    assert_eq!(
        *starts.lock().unwrap(),
        6,
        "every child's start_fn re-ran (3 initial + 3 restart)"
    );
}

/// Mutating ops are rejected while a termination is in flight, instead of
/// silently corrupting the in-flight `PendingTermination`. A foreign driver
/// must drive the sequence to completion (feed the awaited DOWNs) first; the
/// blocking driver never trips this because it pumps each sequence to
/// completion before returning.
#[test]
fn mutating_ops_rejected_mid_termination_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("sup@stub");
    let mut sup = SupervisorHost::with_substrate(&mut stub, RestartStrategy::OneForAll, 10, 60)
        .expect("supervisor spawns on the foreign substrate");

    let starts = Arc::new(Mutex::new(0u32));
    let pid_a = sup
        .start_child(
            &mut stub,
            spec("a", Arc::clone(&starts), Shutdown::BrutalKill),
        )
        .expect("start a");
    sup.start_child(
        &mut stub,
        spec("b", Arc::clone(&starts), Shutdown::BrutalKill),
    )
    .expect("start b");
    let _ = sup.take_events();

    // A fails -> one_for_all begins terminating B; a PendingTermination is now
    // in flight (B's DOWN not yet fed).
    sup.handle_event(
        &mut stub,
        SubstrateEvent::Exit {
            from: pid_a,
            reason: atom_term("crash"),
        },
    )
    .expect("handle A's exit");
    assert!(sup.has_pending_termination(), "termination in flight");

    // Every mutating entry point refuses, rather than clobbering the sequence.
    assert!(matches!(
        sup.start_child(
            &mut stub,
            spec("c", Arc::clone(&starts), Shutdown::BrutalKill)
        ),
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
    // `start_dynamic_child` too: the idle guard runs before the strategy check,
    // so it reports TerminationInProgress (not SimpleOneForOneRequiresDynamic)
    // while a sequence is in flight.
    assert!(matches!(
        sup.start_dynamic_child(
            &mut stub,
            spec("d", Arc::clone(&starts), Shutdown::BrutalKill)
        ),
        Err(SupervisorHostError::TerminationInProgress)
    ));

    // Once the sequence completes, mutating ops work again.
    drain_pending_downs(&mut sup, &mut stub);
    assert!(!sup.has_pending_termination());
    sup.start_child(
        &mut stub,
        spec("c", Arc::clone(&starts), Shutdown::BrutalKill),
    )
    .expect("start_child works once idle");
}
