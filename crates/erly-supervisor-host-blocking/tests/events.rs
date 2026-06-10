//! Tests for the [`SupervisorEvent`] observability surface.
//!
//! Each test asserts that a specific supervisor lifecycle point produces the
//! expected event(s). A representative test includes a revert-guard assertion
//! (commented inline) that would fail if the event-push were removed, ensuring
//! tests are not vacuously green.
//!
//! Follows the same `start_no_epmd` + real-pid patterns as `strategies.rs`.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOptions, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
    NodeDownCause, NodeError, NodeEvent, NodeMode, PeerDirection,
};
use erly_supervisor_host_blocking::{
    AutoShutdown, ChildSpec, ChildType, Modules, RestartStrategy, RestartType, Shutdown, StartFn,
    StartOutcome, SupervisorEvent, SupervisorHost, SupervisorHostError, handle_node_event,
};
use erly_symbols::{Atom, NodeName};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: erly_symbols::NodeName::parse("evttest@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    }
}

fn test_node() -> Node {
    Node::start_no_epmd(test_node_config()).expect("node starts")
}

/// Construct a `SupervisorHost<Node>` (test-only convenience over the generic
/// `with_substrate`, whose `Node` spawn is infallible).
fn with_node(
    node: &mut Node,
    strategy: RestartStrategy,
    max_restarts: u32,
    max_seconds: u64,
) -> SupervisorHost<Node> {
    SupervisorHost::with_substrate(node, strategy, max_restarts, max_seconds)
        .expect("Node spawn is infallible")
}

/// Start fn that allocates a subscribed pid (dies on exit signal).
fn subscribed_start_fn(node: &mut Node) -> Result<StartOutcome, SupervisorHostError<NodeError>> {
    let pid = node.local_pid();
    let _mb = node
        .subscribe(pid.clone())
        .expect("fresh pid subscribes cleanly");
    Ok(StartOutcome::Started(pid))
}

fn test_modules() -> Modules {
    Modules::List(vec![Atom::known("test_worker")])
}

fn permanent_subscribed_spec(id: &str) -> ChildSpec<Node> {
    ChildSpec {
        id: Atom::known(id),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    }
}

fn transient_subscribed_spec(id: &str) -> ChildSpec<Node> {
    ChildSpec {
        id: Atom::known(id),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Transient,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    }
}

fn significant_transient_spec(id: &str) -> ChildSpec<Node> {
    ChildSpec {
        id: Atom::known(id),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Transient,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: true,
    }
}

/// Drain the supervisor mailbox for one event and pass it through handle_mailbox_event.
fn drain_one(
    sup: &mut SupervisorHost<Node>,
    node: &mut Node,
) -> Result<(), SupervisorHostError<NodeError>> {
    let event = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    sup.handle_mailbox_event(event, node)
}

// ---------------------------------------------------------------------------
// ChildStarted: emitted when a child starts successfully
// ---------------------------------------------------------------------------

/// `start_child` produces a `ChildStarted` event with the correct id and pid.
///
/// Revert guard: if the ChildStarted push is removed, `take_events()` returns
/// an empty vec and the assert fails.
#[test]
fn start_child_produces_child_started_event() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let pid = sup
        .start_child(&mut node, permanent_subscribed_spec("worker"))
        .unwrap()
        .expect("start succeeded");

    let events = sup.take_events();
    assert_eq!(
        events.len(),
        1,
        "expected exactly one event after start_child"
    );
    match &events[0] {
        SupervisorEvent::ChildStarted { id, pid: ep } => {
            assert_eq!(*id, Atom::known("worker"), "id must match the spec id");
            assert_eq!(*ep, pid, "pid must match the returned pid");
        }
        other => panic!("expected ChildStarted, got {other:?}"),
    }
}

/// `start_dynamic_child` on a `SimpleOneForOne` also produces `ChildStarted`.
#[test]
fn start_dynamic_child_produces_child_started_event() {
    let mut node = test_node();
    let shared = ChildSpec {
        id: Atom::known("dyn"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let mut sup = SupervisorHost::with_substrate_dynamic(&mut node, 5, 60, shared)
        .expect("Node spawn is infallible");
    let pid = sup
        .start_dynamic_child(&mut node)
        .unwrap()
        .expect("start succeeded");

    let events = sup.take_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        SupervisorEvent::ChildStarted { id, pid: ep } => {
            assert_eq!(*id, Atom::known("dyn"));
            assert_eq!(*ep, pid);
        }
        other => panic!("expected ChildStarted, got {other:?}"),
    }
}

/// `take_events` drains the accumulator: a second call returns an empty vec.
#[test]
fn take_events_drains_accumulator() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);
    sup.start_child(&mut node, permanent_subscribed_spec("w"))
        .unwrap();

    let first = sup.take_events();
    assert!(!first.is_empty(), "first drain should have events");
    let second = sup.take_events();
    assert!(second.is_empty(), "second drain must be empty");
}

// ---------------------------------------------------------------------------
// ChildTerminated + ChildRestarted: crash + successful restart
// ---------------------------------------------------------------------------

/// A permanent child crash produces `ChildTerminated` then `ChildRestarted`
/// (the restart succeeds immediately).
///
/// Revert guard: if ChildTerminated push is removed the first event is
/// ChildRestarted and the match panics; if ChildRestarted push is removed
/// only one event is present.
#[test]
fn child_crash_produces_terminated_then_restarted() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 10, 60);

    let pid = sup
        .start_child(&mut node, permanent_subscribed_spec("worker"))
        .unwrap()
        .expect("start succeeded");
    // Drain the ChildStarted event so take_events after the crash is clean.
    sup.take_events();

    // Kill the child; the supervisor sees the DOWN and restarts it.
    node.exit(pid.clone(), Term::Atom(Atom::known("crash")))
        .unwrap();
    let down = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    sup.handle_mailbox_event(down, &mut node).unwrap();

    let events = sup.take_events();
    assert_eq!(events.len(), 2, "expected ChildTerminated + ChildRestarted");

    match &events[0] {
        SupervisorEvent::ChildTerminated {
            id,
            pid: dp,
            reason,
        } => {
            assert_eq!(*id, Atom::known("worker"));
            assert_eq!(*dp, pid);
            assert!(
                matches!(reason, Term::Atom(a) if a.as_str() == "crash"),
                "reason must be the crash atom"
            );
        }
        other => panic!("expected ChildTerminated first, got {other:?}"),
    }

    match &events[1] {
        SupervisorEvent::ChildRestarted { id, pid: rp } => {
            assert_eq!(*id, Atom::known("worker"));
            assert_ne!(*rp, pid, "fresh pid after restart");
        }
        other => panic!("expected ChildRestarted second, got {other:?}"),
    }
}

/// A transient child exiting normally does NOT produce `ChildTerminated`
/// (OTP does not call `report_error(child_terminated,...)` for normal/shutdown
/// exits of transient children).
#[test]
fn transient_normal_exit_produces_no_terminated_event() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let pid = sup
        .start_child(&mut node, transient_subscribed_spec("worker"))
        .unwrap()
        .expect("start succeeded");
    sup.take_events(); // clear ChildStarted

    // Simulate the child *completing normally* via `node.terminate_local` --
    // the OTP-faithful normal-completion mechanism: a process that returns /
    // completes fires `DOWN(normal)` to its monitors (here the supervisor),
    // exactly as `terminate_local` does. (An external `exit(pid, normal)` is a
    // no-op against a non-trapping process and is the wrong mechanism.)
    node.terminate_local(&pid);
    drain_one(&mut sup, &mut node).unwrap();

    let events = sup.take_events();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, SupervisorEvent::ChildTerminated { .. })),
        "transient normal exit must not produce ChildTerminated"
    );
}

// ---------------------------------------------------------------------------
// ChildStartError + RestartRetryScheduled: start_fn failure during restart
// ---------------------------------------------------------------------------

/// A start_fn that fails on the first RESTART (not the initial start).
fn once_failing_start_fn() -> StartFn<Node> {
    let calls = Arc::new(Mutex::new(0u32));
    Arc::new(move |node: &mut Node| {
        let mut n = calls.lock().unwrap();
        *n += 1;
        let nth = *n;
        drop(n);
        // First call (initial start): succeed with a subscribed pid.
        if nth == 1 {
            return subscribed_start_fn(node);
        }
        // Second call (first restart): fail.
        if nth == 2 {
            return Err(SupervisorHostError::ChildStartFailed {
                id: Atom::known("flaky"),
                source: Box::new(SupervisorHostError::ChildNotFound {
                    id: Atom::known("flaky"),
                }),
            });
        }
        // Subsequent calls: succeed.
        subscribed_start_fn(node)
    })
}

/// A start_fn failure during restart produces `ChildStartError` then
/// `RestartRetryScheduled`.
///
/// Revert guard: if ChildStartError push is removed the test finds only
/// RestartRetryScheduled and the match on events[0] panics.
#[test]
fn start_failure_during_restart_produces_start_error_and_retry_scheduled() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 10, 60);

    let spec = ChildSpec {
        id: Atom::known("flaky"),
        start_fn: once_failing_start_fn(),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let pid = sup
        .start_child(&mut node, spec)
        .unwrap()
        .expect("start succeeded");
    sup.take_events(); // clear ChildStarted

    // Kill the child; the restart attempt fails once.
    node.exit(pid, Term::Atom(Atom::known("crash"))).unwrap();
    let down = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    sup.handle_mailbox_event(down, &mut node)
        .expect("start failure must not collapse supervisor");

    let events = sup.take_events();
    // ChildTerminated + ChildStartError + RestartRetryScheduled
    assert!(
        events.len() >= 3,
        "expected at least ChildTerminated, ChildStartError, RestartRetryScheduled; got {events:?}"
    );

    let has_start_error = events.iter().any(
        |e| matches!(e, SupervisorEvent::ChildStartError { id } if *id == Atom::known("flaky")),
    );
    assert!(has_start_error, "expected ChildStartError for 'flaky'");

    let has_retry = events.iter().any(
        |e| matches!(e, SupervisorEvent::RestartRetryScheduled { id } if *id == Atom::known("flaky")),
    );
    assert!(has_retry, "expected RestartRetryScheduled for 'flaky'");
}

/// A successful `drive_retries` produces `ChildRestarted` (not `ChildStartError`).
#[test]
fn successful_drive_retries_produces_child_restarted() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 10, 60);

    let spec = ChildSpec {
        id: Atom::known("flaky"),
        start_fn: once_failing_start_fn(),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let pid = sup
        .start_child(&mut node, spec)
        .unwrap()
        .expect("start succeeded");
    sup.take_events();

    node.exit(pid, Term::Atom(Atom::known("crash"))).unwrap();
    let down = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    sup.handle_mailbox_event(down, &mut node).unwrap();
    sup.take_events(); // clear crash events

    // The retry should succeed now (3rd call to start_fn succeeds).
    sup.drive_retries(&mut node).unwrap();

    let events = sup.take_events();
    let has_restarted = events.iter().any(
        |e| matches!(e, SupervisorEvent::ChildRestarted { id, .. } if *id == Atom::known("flaky")),
    );
    assert!(
        has_restarted,
        "successful drive_retries must produce ChildRestarted"
    );
}

// ---------------------------------------------------------------------------
// ShutdownError: child dies with unexpected reason during synchronous shutdown
// ---------------------------------------------------------------------------

/// `ShutdownError` fires when a child's DOWN reason is not in the clean-exit
/// set (`killed`, `shutdown`, `{shutdown,_}`, `normal`).
///
/// Setup: a subscribed (non-trapping) child is started with
/// `Shutdown::Timeout(2000ms)`. Before `terminate_child` is called, we
/// kill the child directly with reason `bang`. The child dies immediately
/// (non-trapping). The supervisor's `wait_for_target_down` loop reads the
/// already-enqueued DOWN{reason=bang} when it polls the mailbox, detects the
/// unexpected reason, and emits `ShutdownError`.
///
/// OTP `shutdown/1` (`supervisor.erl:1625-1656`): the DOWN reason is compared
/// against the clean-exit set; `bang` is not in that set -> `{error, bang}` ->
/// `report_error(shutdown_error, bang, ...)`.
///
/// Revert guard: if the ShutdownError push in `do_terminate_one` is removed,
/// `events` is empty and the assert fails.
#[test]
fn do_terminate_one_unexpected_exit_reason_produces_shutdown_error() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("worker"),
        start_fn: Arc::new(subscribed_start_fn), // non-trapping: exit(pid, bang) kills it
        restart_type: RestartType::Permanent,
        // Long timeout: test should complete well within this.
        shutdown: Shutdown::Timeout(2_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let child_pid = sup
        .start_child(&mut node, spec)
        .unwrap()
        .expect("start succeeded");
    sup.take_events(); // clear ChildStarted

    // Kill the child directly with an abnormal reason. Since the child is
    // non-trapping, it dies immediately with reason `bang`. The supervisor's
    // monitor fires a DOWN{reason=bang} into the supervisor mailbox.
    node.exit(child_pid.clone(), Term::Atom(Atom::known("bang")))
        .unwrap();

    // terminate_child -> do_terminate_one: sends exit(child, shutdown), then
    // wait_for_target_down reads the already-queued DOWN{reason=bang}. `bang`
    // is not shutdown/killed/normal, so ShutdownError is emitted.
    sup.terminate_child(&mut node, &Atom::known("worker"))
        .unwrap();

    let events = sup.take_events();
    let has_shutdown_error = events.iter().any(|e| {
        matches!(
            e,
            SupervisorEvent::ShutdownError {
                id,
                pid: ep,
                reason: Term::Atom(r),
            }
            if *id == Atom::known("worker") && *ep == child_pid && r.as_str() == "bang"
        )
    });
    assert!(
        has_shutdown_error,
        "expected ShutdownError with reason=bang; events: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// AutoShutdownTriggered
// ---------------------------------------------------------------------------

/// `auto_shutdown = AnySignificant`: a significant transient child exiting
/// normally produces `AutoShutdownTriggered` before the error is returned.
///
/// Revert guard: if AutoShutdownTriggered push is removed, `take_events()`
/// returns no AutoShutdownTriggered variant and the assert fails.
#[test]
fn any_significant_exit_produces_auto_shutdown_triggered_event() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);
    sup.set_auto_shutdown(AutoShutdown::AnySignificant).unwrap();

    let sig_pid = sup
        .start_child(&mut node, significant_transient_spec("sig"))
        .unwrap()
        .expect("start succeeded");
    sup.take_events();

    // Normal completion via the OTP-faithful mechanism (see the note in
    // `transient_normal_exit_produces_no_terminated_event`).
    node.terminate_local(&sig_pid);
    let result = drain_one(&mut sup, &mut node);
    assert!(
        matches!(result, Err(SupervisorHostError::AutoShutdownTriggered)),
        "expected AutoShutdownTriggered error"
    );

    let events = sup.take_events();
    let has_event = events.iter().any(|e| {
        matches!(e, SupervisorEvent::AutoShutdownTriggered { trigger_id } if *trigger_id == Atom::known("sig"))
    });
    assert!(
        has_event,
        "expected AutoShutdownTriggered event with trigger_id=sig; events: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// MaxRestartIntensityReached
// ---------------------------------------------------------------------------

/// Exceeding the intensity limit produces `MaxRestartIntensityReached` before
/// the error is returned.
///
/// Revert guard: if MaxRestartIntensityReached push is removed, the events vec
/// has no such variant and the assert fails.
#[test]
fn intensity_exceeded_produces_max_restart_intensity_reached_event() {
    let mut node = test_node();
    // max_restarts=1: 1 allowed restart; the 2nd restart trips intensity.
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 1, 60);

    let spec = ChildSpec {
        id: Atom::known("crashy"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();
    sup.take_events();

    // First crash: restart is within the limit (max_restarts=1 allows 1 restart).
    let pid = sup.which_children()[0].pid().unwrap().clone();
    node.exit(pid, Term::Atom(Atom::known("crash"))).unwrap();
    let down = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    sup.handle_mailbox_event(down, &mut node).unwrap();
    sup.take_events(); // clear first-crash events

    // Second crash: trips intensity (history already holds max_restarts=1 restart).
    let pid2 = sup.which_children()[0].pid().unwrap().clone();
    node.exit(pid2, Term::Atom(Atom::known("crash"))).unwrap();
    let down2 = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    let result = sup.handle_mailbox_event(down2, &mut node);
    assert!(
        matches!(
            result,
            Err(SupervisorHostError::MaxRestartIntensityExceeded { .. })
        ),
        "expected MaxRestartIntensityExceeded error"
    );

    let events = sup.take_events();
    let has_event = events
        .iter()
        .any(|e| matches!(e, SupervisorEvent::MaxRestartIntensityReached));
    assert!(
        has_event,
        "expected MaxRestartIntensityReached event; events: {events:?}"
    );
}

/// `drive_retries` tripping intensity also produces `MaxRestartIntensityReached`.
#[test]
fn drive_retries_intensity_exceeded_produces_event() {
    let calls = Arc::new(Mutex::new(0u32));
    let calls2 = Arc::clone(&calls);
    // Always fail after the first call.
    let start_fn: StartFn<Node> = Arc::new(move |node: &mut Node| {
        let mut n = calls2.lock().unwrap();
        *n += 1;
        let nth = *n;
        drop(n);
        if nth == 1 {
            return subscribed_start_fn(node);
        }
        Err(SupervisorHostError::ChildStartFailed {
            id: Atom::known("always_fails"),
            source: Box::new(SupervisorHostError::ChildNotFound {
                id: Atom::known("always_fails"),
            }),
        })
    });

    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 1, 60);

    let spec = ChildSpec {
        id: Atom::known("always_fails"),
        start_fn,
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let pid = sup
        .start_child(&mut node, spec)
        .unwrap()
        .expect("start succeeded");
    sup.take_events();

    // First crash: restart fails -> Restarting, records 1 restart (within limit).
    node.exit(pid, Term::Atom(Atom::known("crash"))).unwrap();
    let down = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    sup.handle_mailbox_event(down, &mut node).unwrap();
    sup.take_events();

    // drive_retries records another restart; max=1 already full -> intensity exceeded.
    let result = sup.drive_retries(&mut node);
    assert!(
        matches!(
            result,
            Err(SupervisorHostError::MaxRestartIntensityExceeded { .. })
        ),
        "expected MaxRestartIntensityExceeded from drive_retries"
    );

    let events = sup.take_events();
    let has_event = events
        .iter()
        .any(|e| matches!(e, SupervisorEvent::MaxRestartIntensityReached));
    assert!(
        has_event,
        "expected MaxRestartIntensityReached from drive_retries; events: {events:?}"
    );
}

// ---------------------------------------------------------------------------
// handle_node_event: NodeUp / NodeDown routing
//
// These tests use synthetic NodeEvent values (public named-field variants).
// The supervisor core ignores NodeUp / NodeDown for its own state machine
// (they are not supervisor-protocol events), but the routing must complete
// without error. These tests confirm:
//   - PeerConnected -> SubstrateEvent::NodeUp -> Ok(()) (core ignores, no panic)
//   - PeerDisconnected -> SubstrateEvent::NodeDown -> Ok(()) (same)
//   - Other NodeEvent variants -> silently ignored -> Ok(())
// Pre-fix: no handle_node_event existed; NodeUp/NodeDown were unreachable
// through any blocking drive helper.
// ---------------------------------------------------------------------------

fn node_name_helper(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name")
}

fn test_node_for_node_events() -> (Node, SupervisorHost<Node>) {
    let config = NodeConfig {
        name: NodeName::parse("nodeevt@127.0.0.1").expect("valid node name"),
        cookie: "nodeevt_cookie".to_string(),
        mode: erly_node_blocking::NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().unwrap(),
        creation: 1,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    };
    let mut node = Node::start_no_epmd(config).expect("node starts");
    let sup = SupervisorHost::with_substrate(&mut node, RestartStrategy::OneForOne, 5, 60)
        .expect("Node spawn is infallible");
    (node, sup)
}

/// `handle_node_event` with `PeerConnected` completes with `Ok(())`.
/// Pre-fix: no helper existed; `SubstrateEvent::NodeUp` was unreachable through
/// any blocking drive helper.
#[test]
fn handle_node_event_peer_connected_returns_ok() {
    let (mut node, mut sup) = test_node_for_node_events();

    let ev = NodeEvent::PeerConnected {
        node: node_name_helper("some_peer@127.0.0.1"),
        direction: PeerDirection::Outbound,
    };

    let result = handle_node_event(&mut sup, &mut node, ev);
    assert!(
        result.is_ok(),
        "PeerConnected must route to SubstrateEvent::NodeUp without error; got {result:?}"
    );

    node.shutdown().unwrap();
}

/// `handle_node_event` with `PeerDisconnected` completes with `Ok(())`.
/// Pre-fix: no helper existed; `SubstrateEvent::NodeDown` was unreachable
/// through any blocking drive helper.
#[test]
fn handle_node_event_peer_disconnected_returns_ok() {
    let (mut node, mut sup) = test_node_for_node_events();

    let ev = NodeEvent::PeerDisconnected {
        node: node_name_helper("gone_peer@127.0.0.1"),
        reason: NodeDownCause::Closed,
    };

    let result = handle_node_event(&mut sup, &mut node, ev);
    assert!(
        result.is_ok(),
        "PeerDisconnected must route to SubstrateEvent::NodeDown without error; got {result:?}"
    );

    node.shutdown().unwrap();
}

/// `handle_node_event` with an unrelated `NodeEvent` variant returns `Ok(())`
/// with no side effects: the catch-all arm in `handle_node_event` returns
/// immediately before calling `handle_event`.
#[test]
fn handle_node_event_other_variants_are_silently_ignored() {
    let (mut node, mut sup) = test_node_for_node_events();

    let ev = NodeEvent::MailboxBackpressureReleased {
        peer: node_name_helper("some_peer@127.0.0.1"),
    };

    let result = handle_node_event(&mut sup, &mut node, ev);
    assert!(
        result.is_ok(),
        "non-peer NodeEvent must be silently ignored; got {result:?}"
    );

    // No child events must have been generated.
    let events = sup.take_events();
    assert!(
        events.is_empty(),
        "no supervisor events must fire for an ignored NodeEvent; got {events:?}"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// drive_pending: MailboxError::Killed intercept
// ---------------------------------------------------------------------------

/// A `MailboxError::Killed` arriving during `drive_pending` (while a
/// termination is in flight) surfaces `SupervisorHostError::SupervisorTerminated`
/// with the kill reason and leaves surviving children in `which_children`.
///
/// The test kills the supervisor's own pid BEFORE calling `terminate_child` so
/// that when `drive_pending` calls `recv` it gets `Err(MailboxError::Killed)`
/// immediately. The child uses a trapping mailbox so the shutdown signal is
/// ignored (child stays alive) -- this ensures the pending-termination is
/// still active when the supervisor's mailbox goes down.
///
/// Pre-fix: the drive loop panicked on `unwrap()` instead of propagating a
/// typed error; this exercises `drain_in_flight_on_death` + the
/// `SupervisorTerminated` return path.
#[test]
fn drive_pending_mailbox_killed_surfaces_supervisor_terminated() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    // Start a trapping child: it survives the `shutdown` signal the supervisor
    // sends on `terminate_child`, ensuring the pending-termination is still
    // set when the supervisor's own mailbox is killed.
    let trapping_start_fn: StartFn<Node> = Arc::new(|node: &mut Node| {
        let pid = node.local_pid();
        let options = MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: true,
        };
        let _mb = node
            .subscribe_with_options(pid.clone(), options)
            .expect("subscribe");
        Ok(StartOutcome::Started(pid))
    });
    let spec = ChildSpec {
        id: Atom::known("trapper"),
        start_fn: trapping_start_fn,
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec)
        .unwrap()
        .expect("start succeeded");
    sup.take_events();

    // Kill the supervisor's own pid so its mailbox slot is torn down. The
    // next `recv` call in `drive_pending` will return `Err(Killed)`.
    let sup_pid = sup.self_pid().clone();
    node.exit(sup_pid, Term::Atom(Atom::known("kill"))).unwrap();

    // `terminate_child` sends the shutdown signal to the child (which traps
    // it), records the pending termination, then calls `drive_pending`. The
    // first `recv` call returns `Err(MailboxError::Killed { reason: "killed" })`
    // because the supervisor's mailbox is already dead.
    let result = sup.terminate_child(&mut node, &Atom::known("trapper"));
    assert!(
        matches!(
            result,
            Err(SupervisorHostError::SupervisorTerminated {
                reason: Term::Atom(ref a)
            }) if a.as_str() == "killed"
        ),
        "Killed mailbox must surface SupervisorTerminated; got {result:?}"
    );

    // The child entry must remain in which_children after SupervisorTerminated
    // so the consumer can inspect and clean up. The drain synthetically cleared
    // the pid (queued restart discarded), so we check by id rather than pid.
    let which = sup.which_children();
    assert!(
        which.iter().any(|c| c.id == Atom::known("trapper")),
        "child entry must remain in which_children after SupervisorTerminated; got {which:?}"
    );
}

// ---------------------------------------------------------------------------
// start_dynamic_child: Ignored path
// ---------------------------------------------------------------------------

/// When the start closure returns `StartOutcome::Ignored`, `start_dynamic_child`
/// returns `Ok(None)` and no child entry is recorded.
///
/// Mirrors OTP `supervisor.erl:1079-1080`: for `simple_one_for_one` + `{ok, undefined}`
/// the entry is discarded (not tracked). Pre-fix: the Ignored arm existed but
/// was not tested.
#[test]
fn start_dynamic_child_ignored_returns_none() {
    let mut node = test_node();
    let ignored_start_fn: StartFn<Node> = Arc::new(|_node: &mut Node| Ok(StartOutcome::Ignored));
    let shared = ChildSpec {
        id: Atom::known("dyn"),
        start_fn: ignored_start_fn,
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let mut sup = SupervisorHost::with_substrate_dynamic(&mut node, 5, 60, shared)
        .expect("Node spawn is infallible");

    let result = sup.start_dynamic_child(&mut node);
    assert!(
        matches!(result, Ok(None)),
        "Ignored start outcome must produce Ok(None); got {result:?}"
    );

    // No child entry must have been recorded.
    assert_eq!(
        sup.which_children().len(),
        0,
        "Ignored dynamic child must not appear in which_children"
    );

    // No ChildStarted event must have been emitted for an ignored start.
    let events = sup.take_events();
    assert!(
        events.is_empty(),
        "Ignored dynamic start must not produce supervisor events; got {events:?}"
    );
}

// ---------------------------------------------------------------------------
// ChildSpec Debug
// ---------------------------------------------------------------------------

/// `ChildSpec`'s `Debug` impl renders the closure as a stable pointer to its
/// `Arc` allocation, so two specs sharing one start closure render
/// identically and distinct closures render distinctly. This is enough signal
/// for postmortem inspection of a `ChildSpec` (e.g. from logs / panic
/// output) without leaking closure internals.
#[test]
fn child_spec_debug_renders_pointer_for_start_fn() {
    let spec_a = permanent_subscribed_spec("alpha");
    let spec_a_again = ChildSpec {
        id: Atom::known("alpha2"),
        start_fn: spec_a.start_fn.clone(),
        restart_type: spec_a.restart_type,
        shutdown: spec_a.shutdown,
        child_type: spec_a.child_type,
        modules: spec_a.modules.clone(),
        significant: spec_a.significant,
    };
    let spec_b = transient_subscribed_spec("beta");

    let dbg_a = format!("{:?}", spec_a);
    let dbg_a_again = format!("{:?}", spec_a_again);
    let dbg_b = format!("{:?}", spec_b);

    // The new repr names the type and includes a hex pointer.
    assert!(
        dbg_a.contains("start_fn: Arc<dyn Fn> at 0x"),
        "Debug must name Arc<dyn Fn> and a pointer; got {dbg_a}"
    );

    // Specs sharing the same start closure render the same pointer.
    let ptr_a = extract_start_fn_ptr(&dbg_a);
    let ptr_a_again = extract_start_fn_ptr(&dbg_a_again);
    assert_eq!(
        ptr_a, ptr_a_again,
        "shared start_fn must render the same pointer; got {dbg_a} vs {dbg_a_again}"
    );

    // Distinct start closures render distinct pointers.
    let ptr_b = extract_start_fn_ptr(&dbg_b);
    assert_ne!(
        ptr_a, ptr_b,
        "distinct start_fn allocations must render distinct pointers; got {dbg_a} vs {dbg_b}"
    );
}

/// Pull the `start_fn` pointer hex out of a `Debug`-rendered ChildSpec.
fn extract_start_fn_ptr(dbg: &str) -> String {
    let needle = "start_fn: Arc<dyn Fn> at ";
    let start = dbg.find(needle).expect("start_fn field present") + needle.len();
    let tail = &dbg[start..];
    let end = tail.find([',', ' ', '}']).unwrap_or(tail.len());
    tail[..end].to_string()
}
