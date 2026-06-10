//! Async-bridge tests for `SupervisorHost`.
//!
//! These focus on the *async-specific* behaviours that live in the tokio
//! bridge: the async `start_fn` invocation, the `with_node` constructor's
//! `substrate().await` round-trip, async-mailbox-driven event handling, the
//! Killed-vs-Exit intercept, and the synchronous `terminate_child` /
//! `drive_pending` async pump.
//!
//! Substrate-generic state-machine coverage (every restart strategy, every
//! restart type, intensity tracking, auto_shutdown, group restart, deferred
//! retry, etc.) lives in `erly-supervisor-host-core/tests/cross_substrate.rs`
//! and `erly-supervisor-host-blocking/tests/strategies.rs`. The retrofit
//! folded all of that logic into the shared core, so the tokio bridge inherits
//! it -- no need to re-test every strategy here against a concrete tokio
//! Node.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use erly_etf::Term;
use erly_node_tokio::{MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_supervisor_host_tokio::{
    AutoShutdown, ChildSpec, ChildStatus, ChildType, Modules, RestartStrategy, RestartType,
    Shutdown, StartFn, StartOutcome, SupervisorEvent, SupervisorHost, SupervisorHostError,
};
use erly_symbols::{Atom, NodeName};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("testsup@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
    }
}

fn test_node() -> Node {
    Node::new(test_node_config()).expect("node builds")
}

fn simple_start_fn() -> StartFn {
    Arc::new(|node: &Node| {
        Box::pin(async move {
            let (pid, _mb) = node
                .spawn_local(erly_node_tokio::MailboxOptions {
                    policy: MailboxOverflowPolicy::Unbounded,
                    trap_exit: false,
                })
                .await;
            Ok(StartOutcome::Started(pid))
        })
    })
}

fn counting_start_fn(counter: Arc<Mutex<u32>>) -> StartFn {
    Arc::new(move |node: &Node| {
        let counter = Arc::clone(&counter);
        Box::pin(async move {
            *counter.lock().unwrap() += 1;
            let (pid, _mb) = node
                .spawn_local(erly_node_tokio::MailboxOptions {
                    policy: MailboxOverflowPolicy::Unbounded,
                    trap_exit: false,
                })
                .await;
            Ok(StartOutcome::Started(pid))
        })
    })
}

fn abnormal_reason() -> Term {
    Term::Atom(Atom::known("crash"))
}

fn child_spec(id: &str, start_fn: StartFn, restart_type: RestartType) -> ChildSpec {
    ChildSpec {
        id: Atom::known(id),
        start_fn,
        restart_type,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    }
}

// ---------------------------------------------------------------------------
// Construction + basic surface
// ---------------------------------------------------------------------------

#[tokio::test]
async fn with_node_allocates_supervisor_pid() {
    let node = test_node();
    let sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60)
        .await
        .expect("with_node");
    let pid = sup.self_pid().clone();
    assert!(!format!("{pid:?}").is_empty());
}

#[tokio::test]
async fn start_child_registers_and_returns_pid() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60)
        .await
        .expect("with_node");

    let pid = sup
        .start_child(
            &node,
            child_spec("worker", simple_start_fn(), RestartType::Permanent),
        )
        .await
        .expect("start_child")
        .expect("started");

    let children = sup.which_children();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, Atom::known("worker"));
    assert_eq!(children[0].pid().cloned(), Some(pid));
}

#[tokio::test]
async fn start_child_duplicate_id_fails() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60)
        .await
        .expect("with_node");

    sup.start_child(
        &node,
        child_spec("dup", simple_start_fn(), RestartType::Permanent),
    )
    .await
    .expect("first start");

    let result = sup
        .start_child(
            &node,
            child_spec("dup", simple_start_fn(), RestartType::Permanent),
        )
        .await;

    assert!(
        matches!(
            result,
            Err(SupervisorHostError::ChildAlreadyRegistered { .. })
        ),
        "got {result:?}"
    );
}

#[tokio::test]
async fn count_children_reflects_specs_and_active() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60)
        .await
        .expect("with_node");

    sup.start_child(
        &node,
        child_spec("w1", simple_start_fn(), RestartType::Permanent),
    )
    .await
    .expect("start w1");
    sup.start_child(
        &node,
        child_spec("w2", simple_start_fn(), RestartType::Permanent),
    )
    .await
    .expect("start w2");

    let counts = sup.count_children();
    assert_eq!(counts.specs, 2);
    assert_eq!(counts.active, 2);
    assert_eq!(counts.workers, 2);
}

// ---------------------------------------------------------------------------
// Async restart-on-down (the integrated path through the async bridge)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn one_for_one_restarts_on_async_down() {
    let node = test_node();
    let counter_a = Arc::new(Mutex::new(0u32));
    let counter_b = Arc::new(Mutex::new(0u32));

    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");

    let pid_a = sup
        .start_child(
            &node,
            child_spec(
                "a",
                counting_start_fn(Arc::clone(&counter_a)),
                RestartType::Permanent,
            ),
        )
        .await
        .expect("start a")
        .expect("started a");
    let pid_b = sup
        .start_child(
            &node,
            child_spec(
                "b",
                counting_start_fn(Arc::clone(&counter_b)),
                RestartType::Permanent,
            ),
        )
        .await
        .expect("start b")
        .expect("started b");
    let _ = sup.take_events();
    assert_eq!(*counter_a.lock().unwrap(), 1);
    assert_eq!(*counter_b.lock().unwrap(), 1);

    node.exit(pid_a.clone(), abnormal_reason())
        .await
        .expect("exit a");

    // Drain the MonitorDown the exit produced.
    let event = sup
        .mailbox()
        .recv()
        .await
        .expect("supervisor mailbox alive");
    sup.handle_mailbox_event(event, &node)
        .await
        .expect("handle_mailbox_event");

    assert_eq!(*counter_a.lock().unwrap(), 2, "A restarted via async path");
    assert_eq!(*counter_b.lock().unwrap(), 1, "B not restarted");

    let new_pid_a = sup
        .which_children()
        .into_iter()
        .find(|c| c.id == Atom::known("a"))
        .and_then(|c| c.pid().cloned())
        .expect("A has pid");
    assert_ne!(new_pid_a, pid_a, "A has a fresh pid after async restart");

    let current_pid_b = sup
        .which_children()
        .into_iter()
        .find(|c| c.id == Atom::known("b"))
        .and_then(|c| c.pid().cloned())
        .expect("B has pid");
    assert_eq!(current_pid_b, pid_b);

    // Events: ChildTerminated{a}, then ChildRestarted{a}.
    let events = sup.take_events();
    assert!(
        events.iter().any(
            |e| matches!(e, SupervisorEvent::ChildTerminated { id, .. } if *id == Atom::known("a"))
        ),
        "events: {events:?}"
    );
    assert!(
        events.iter().any(
            |e| matches!(e, SupervisorEvent::ChildRestarted { id, .. } if *id == Atom::known("a"))
        ),
        "events: {events:?}"
    );
}

#[tokio::test]
async fn temporary_child_not_restarted_on_async_exit() {
    let node = test_node();
    let counter = Arc::new(Mutex::new(0u32));
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");

    let pid = sup
        .start_child(
            &node,
            child_spec(
                "tmp",
                counting_start_fn(Arc::clone(&counter)),
                RestartType::Temporary,
            ),
        )
        .await
        .expect("start")
        .expect("started");
    assert_eq!(*counter.lock().unwrap(), 1);

    node.exit(pid, abnormal_reason()).await.expect("exit");
    let event = sup.mailbox().recv().await.expect("mailbox alive");
    sup.handle_mailbox_event(event, &node)
        .await
        .expect("handle");

    assert_eq!(*counter.lock().unwrap(), 1, "temporary child not restarted");
    assert!(
        sup.which_children().is_empty(),
        "temporary spec removed on exit"
    );
}

// ---------------------------------------------------------------------------
// Killed-vs-Exit intercept (by-design.md)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn killed_event_intercepted_not_routed_as_exit() {
    // If the bridge mis-routed Killed -> Exit, the supervisor would see a fake
    // "linked process died" Exit and run restart logic on its own dying self.
    // The intercept drops the event so the supervisor surrenders gracefully.
    let node = test_node();
    let counter = Arc::new(Mutex::new(0u32));
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");

    sup.start_child(
        &node,
        child_spec(
            "w",
            counting_start_fn(Arc::clone(&counter)),
            RestartType::Permanent,
        ),
    )
    .await
    .expect("start");
    let _ = sup.take_events();
    assert_eq!(*counter.lock().unwrap(), 1);

    // Synthesise a Killed event (the supervisor's own mailbox going down).
    let killed = erly_node_tokio::MailboxEvent::Killed {
        from: sup.self_pid().clone(),
        reason: Term::Atom(Atom::known("killed")),
    };
    let result = sup.handle_mailbox_event(killed, &node).await;
    assert!(
        matches!(
            result,
            Err(SupervisorHostError::SupervisorTerminated { reason: Term::Atom(ref a) })
                if a.as_str() == "killed"
        ),
        "Killed surfaces SupervisorTerminated; got {result:?}"
    );
    // No phantom restart happened (the Killed never reached the restart
    // dispatch arms).
    assert_eq!(
        *counter.lock().unwrap(),
        1,
        "Killed intercept must not trigger restart logic"
    );
    // The child is still in which_children so the consumer can clean it up.
    assert_eq!(sup.which_children().len(), 1);
}

// ---------------------------------------------------------------------------
// Synchronous terminate_child (drive_pending pump)
// ---------------------------------------------------------------------------

/// Regression: a `Killed` arriving mid-group-restart with a buffered sibling
/// DOWN does not infinite-loop the drain. The drain must synthesise DOWNs for
/// every still-awaited child in the group (`pump_next` queues them in
/// sequence on `OneForAll` / `RestForOne`), not just the first one --
/// otherwise the buffered sibling DOWN keeps re-buffering against the new
/// awaited child forever.
#[tokio::test]
async fn killed_during_one_for_all_group_restart_drains_cleanly() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForAll, 5, 60)
        .await
        .expect("with_node");

    let pid_a = sup
        .start_child(
            &node,
            child_spec("a", simple_start_fn(), RestartType::Permanent),
        )
        .await
        .expect("start a")
        .expect("started a");
    let pid_b = sup
        .start_child(
            &node,
            child_spec("b", simple_start_fn(), RestartType::Permanent),
        )
        .await
        .expect("start b")
        .expect("started b");
    let pid_c = sup
        .start_child(
            &node,
            child_spec("c", simple_start_fn(), RestartType::Permanent),
        )
        .await
        .expect("start c")
        .expect("started c");
    let _ = sup.take_events();

    // Trigger group restart via A's exit. The supervisor terminates the
    // remaining alive siblings in reverse start order [C, B]; awaiting C first.
    node.exit(pid_a, abnormal_reason()).await.expect("exit a");
    let event = sup.mailbox().recv().await.expect("mailbox alive");
    sup.handle_mailbox_event(event, &node)
        .await
        .expect("handle a's exit");
    assert!(sup.has_pending_termination());

    // Also exit B. Its DOWN arrives while waiting for C and gets buffered to
    // pending_redispatch.
    node.exit(pid_b, abnormal_reason()).await.expect("exit b");
    let buffered = sup.mailbox().recv().await.expect("mailbox alive");
    sup.handle_mailbox_event(buffered, &node)
        .await
        .expect("buffer b's down");
    assert!(
        sup.has_pending_termination(),
        "still terminating; b buffered"
    );

    // Now kill the supervisor itself. drain_in_flight_on_death must:
    //   - Synthesise C's DOWN (advances termination -> pump_next sets awaiting B)
    //   - Synthesise B's DOWN (advances termination -> completion runs)
    //   - Drain the still-buffered events (none after above)
    //   - Drop the pending starts the group-restart completion queued.
    // Without the loop, B's buffered DOWN would re-buffer indefinitely.
    let killed = erly_node_tokio::MailboxEvent::Killed {
        from: sup.self_pid().clone(),
        reason: Term::Atom(Atom::known("killed")),
    };
    let result = sup.handle_mailbox_event(killed, &node).await;
    assert!(
        matches!(
            result,
            Err(SupervisorHostError::SupervisorTerminated { .. })
        ),
        "got {result:?}"
    );
    assert!(
        !sup.has_pending_termination(),
        "termination drained on death"
    );
    // C and the now-dead supervisor leave A and C in which_children for the
    // user to clean up (the live pids before death).
    let _ = pid_c;
}

#[tokio::test]
async fn terminate_child_completes_synchronously_via_drive_pending() {
    let node = test_node();
    let counter = Arc::new(Mutex::new(0u32));
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");

    sup.start_child(
        &node,
        child_spec(
            "w",
            counting_start_fn(Arc::clone(&counter)),
            RestartType::Permanent,
        ),
    )
    .await
    .expect("start");
    let _ = sup.take_events();

    sup.terminate_child(&node, &Atom::known("w"))
        .await
        .expect("terminate completes");

    assert!(!sup.has_pending_termination(), "termination complete");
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
        "terminated permanent child appears as NotRunning"
    );
}

/// `drive_pending` with `Shutdown::BrutalKill`: the child is killed without
/// waiting for a graceful exit signal, and `terminate_child` returns after
/// the DOWN arrives.
#[tokio::test]
async fn terminate_child_with_brutal_kill_completes_synchronously_via_drive_pending() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");

    sup.start_child(
        &node,
        ChildSpec {
            id: Atom::known("bk"),
            start_fn: simple_start_fn(),
            restart_type: RestartType::Permanent,
            shutdown: Shutdown::BrutalKill,
            child_type: ChildType::Worker,
            modules: Modules::Dynamic,
            significant: false,
        },
    )
    .await
    .expect("start");
    let _ = sup.take_events();

    sup.terminate_child(&node, &Atom::known("bk"))
        .await
        .expect("BrutalKill terminate completes");

    assert!(!sup.has_pending_termination(), "termination complete");
    let which = sup.which_children();
    assert_eq!(which.len(), 1, "permanent spec retained");
    assert_eq!(
        which[0].status,
        ChildStatus::NotRunning,
        "killed permanent child appears as NotRunning"
    );
}

/// `drive_pending` with `Shutdown::Infinity`: the child exits cleanly when it
/// receives the shutdown signal (non-trapping process dies on shutdown exit
/// signal), and `terminate_child` returns after the DOWN arrives without
/// any timeout escalation.
#[tokio::test]
async fn terminate_child_with_infinity_shutdown_completes_synchronously_via_drive_pending() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");

    sup.start_child(
        &node,
        ChildSpec {
            id: Atom::known("inf"),
            start_fn: simple_start_fn(),
            restart_type: RestartType::Permanent,
            shutdown: Shutdown::Infinity,
            child_type: ChildType::Worker,
            modules: Modules::Dynamic,
            significant: false,
        },
    )
    .await
    .expect("start");
    let _ = sup.take_events();

    sup.terminate_child(&node, &Atom::known("inf"))
        .await
        .expect("Infinity terminate completes");

    assert!(!sup.has_pending_termination(), "termination complete");
    let which = sup.which_children();
    assert_eq!(which.len(), 1, "permanent spec retained");
    assert_eq!(
        which[0].status,
        ChildStatus::NotRunning,
        "terminated permanent child appears as NotRunning"
    );
}

// ---------------------------------------------------------------------------
// AutoShutdown (significant children)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn auto_shutdown_any_significant_triggers_on_significant_down() {
    // OTP `do_auto_shutdown/2` (`supervisor.erl:1446-1470`): under
    // AnySignificant, a significant child that exits without restart trips
    // the supervisor. Drive the child's normal-completion via
    // `node.terminate_local`, which fires `DOWN(normal)` (the OTP-faithful
    // "process returned from its loop" primitive). `node.exit(pid, normal)`
    // is NOT a stand-in -- OTP silently ignores `normal` exit signals.
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");
    sup.set_auto_shutdown(AutoShutdown::AnySignificant)
        .expect("set policy");

    let mut spec = child_spec("sig", simple_start_fn(), RestartType::Transient);
    spec.significant = true;
    let pid = sup
        .start_child(&node, spec)
        .await
        .expect("start sig")
        .expect("started");

    // A second, non-significant child must NOT trigger anything.
    sup.start_child(
        &node,
        child_spec("plain", simple_start_fn(), RestartType::Transient),
    )
    .await
    .expect("start plain");
    let _ = sup.take_events();

    // Significant child exits normally (Transient + normal -> no restart).
    node.terminate_local(&pid).await;
    let event = sup.mailbox().recv().await.expect("mailbox alive");
    let result = sup.handle_mailbox_event(event, &node).await;
    assert!(
        matches!(result, Err(SupervisorHostError::AutoShutdownTriggered)),
        "auto_shutdown triggered, got {result:?}"
    );

    let events = sup.take_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            SupervisorEvent::AutoShutdownTriggered { trigger_id } if *trigger_id == Atom::known("sig")
        )),
        "events: {events:?}"
    );
}

#[tokio::test]
async fn significant_under_never_rejected_at_spec_validation() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");
    // AutoShutdown::Never (the default) rejects significant children.
    let mut spec = child_spec("sig", simple_start_fn(), RestartType::Transient);
    spec.significant = true;
    let result = sup.start_child(&node, spec).await;
    assert!(
        matches!(result, Err(SupervisorHostError::InvalidChildSpec { .. })),
        "got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// drive_retries / ChildStatus::Restarting
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_failure_defers_retry_via_drive_retries() {
    // When start_fn fails, the child enters the Restarting state and
    // has_pending_retries holds; drive_retries re-attempts. With a starter that
    // keeps failing, intensity eventually trips.
    let node = test_node();
    let fail_count = Arc::new(Mutex::new(0u32));
    let fc = Arc::clone(&fail_count);
    let failing_start: StartFn = Arc::new(move |_node: &Node| {
        let fc = Arc::clone(&fc);
        Box::pin(async move {
            *fc.lock().unwrap() += 1;
            Err(SupervisorHostError::InvalidChildSpec {
                reason: "test-only synthetic start failure",
            })
        })
    });

    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");

    // First start fails -> ChildStartFailed bubbles up on the initial path.
    let spec = child_spec("flaky", failing_start.clone(), RestartType::Permanent);
    let result = sup.start_child(&node, spec).await;
    assert!(
        matches!(result, Err(SupervisorHostError::ChildStartFailed { .. })),
        "initial start failure surfaces ChildStartFailed; got {result:?}"
    );
    // The child was never registered (initial start failed before
    // register_started_child); has_pending_retries is false.
    assert!(!sup.has_pending_retries());
    assert!(sup.which_children().is_empty());
    let _ = sup.take_events();

    // Now register a successful child, then induce a runtime restart
    // failure to exercise the deferred-retry path: use a starter that
    // succeeds on the 1st call (initial start), fails on the 2nd call
    // (first restart attempt), then succeeds on the 3rd call
    // (drive_retries).
    let attempts = Arc::new(Mutex::new(0u32));
    let a2 = Arc::clone(&attempts);
    let two_shot: StartFn = Arc::new(move |node: &Node| {
        let a2 = Arc::clone(&a2);
        Box::pin(async move {
            let n = {
                let mut g = a2.lock().unwrap();
                *g += 1;
                *g
            };
            if n == 2 {
                // Second invocation: the first restart attempt fails.
                Err(SupervisorHostError::InvalidChildSpec {
                    reason: "test-only failure on first restart",
                })
            } else {
                // Calls 1 and 3+: succeed.
                let (pid, _mb) = node
                    .spawn_local(erly_node_tokio::MailboxOptions {
                        policy: MailboxOverflowPolicy::Unbounded,
                        trap_exit: false,
                    })
                    .await;
                Ok(StartOutcome::Started(pid))
            }
        })
    });
    let pid = sup
        .start_child(&node, child_spec("retry", two_shot, RestartType::Permanent))
        .await
        .expect("initial start succeeds")
        .expect("started");
    let _ = sup.take_events();

    // Crash the child; the restart attempt will fail; child enters Restarting.
    node.exit(pid, abnormal_reason()).await.expect("exit");
    let event = sup.mailbox().recv().await.expect("mailbox alive");
    sup.handle_mailbox_event(event, &node)
        .await
        .expect("handle");
    assert!(sup.has_pending_retries(), "child is restarting");
    let which = sup.which_children();
    assert!(
        matches!(which[0].status, ChildStatus::Restarting),
        "child must be Restarting before drive_retries; got {:?}",
        which[0].status
    );

    // drive_retries calls the starter a third time (n=3), which succeeds.
    // The child must be Running with a fresh pid afterward.
    sup.drive_retries(&node)
        .await
        .expect("drive_retries succeeds on second attempt");
    assert!(
        !sup.has_pending_retries(),
        "no pending retries after successful drive_retries"
    );
    let which_after = sup.which_children();
    assert_eq!(which_after.len(), 1, "child still registered");
    assert!(
        matches!(which_after[0].status, ChildStatus::Running(_)),
        "child is Running after successful drive_retries; got {:?}",
        which_after[0].status
    );
    assert!(
        which_after[0].pid().is_some(),
        "child has a pid after successful drive_retries"
    );
}

// ---------------------------------------------------------------------------
// simple_one_for_one
// ---------------------------------------------------------------------------

#[tokio::test]
async fn simple_one_for_one_rejects_plain_with_node() {
    // The plain `with_node` constructor rejects SimpleOneForOne -- the
    // shared spec must be set at construction via `with_node_dynamic`.
    let node = test_node();
    let result = SupervisorHost::with_node(&node, RestartStrategy::SimpleOneForOne, 5, 60).await;
    assert!(
        matches!(
            result,
            Err(SupervisorHostError::SimpleOneForOneRequiresDynamic)
        ),
        "expected SimpleOneForOneRequiresDynamic, got {:?}",
        result.as_ref().err()
    );
}

#[tokio::test]
async fn simple_one_for_one_rejects_start_child() {
    let node = test_node();
    let shared = child_spec("x", simple_start_fn(), RestartType::Permanent);
    let mut sup = SupervisorHost::with_node_dynamic(&node, 5, 60, shared)
        .await
        .expect("with_node_dynamic");
    let result = sup
        .start_child(
            &node,
            child_spec("x", simple_start_fn(), RestartType::Permanent),
        )
        .await;
    assert!(matches!(
        result,
        Err(SupervisorHostError::SimpleOneForOneRequiresDynamic)
    ));
}

#[tokio::test]
async fn simple_one_for_one_dynamic_children_share_starter() {
    let node = test_node();
    let counter = Arc::new(Mutex::new(0u32));
    let shared = child_spec(
        "tmpl",
        counting_start_fn(Arc::clone(&counter)),
        RestartType::Permanent,
    );
    let mut sup = SupervisorHost::with_node_dynamic(&node, 5, 60, shared)
        .await
        .expect("with_node_dynamic");

    sup.start_dynamic_child(&node).await.expect("first dynamic");
    sup.start_dynamic_child(&node)
        .await
        .expect("second dynamic");
    assert_eq!(*counter.lock().unwrap(), 2);
    let which = sup.which_children();
    // simple_one_for_one reports the id as `undefined` for every entry.
    assert!(
        which.iter().all(|c| c.id == Atom::known("undefined")),
        "expected all ids 'undefined' in simple_one_for_one, got {:?}",
        which.iter().map(|c| c.id.clone()).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn simple_one_for_one_terminate_child_by_id_rejected() {
    let node = test_node();
    let shared = child_spec("x", simple_start_fn(), RestartType::Permanent);
    let mut sup = SupervisorHost::with_node_dynamic(&node, 5, 60, shared)
        .await
        .expect("with_node_dynamic");
    sup.start_dynamic_child(&node).await.expect("start dynamic");
    let result = sup.request_terminate_child(&node, &Atom::known("x")).await;
    assert!(matches!(
        result,
        Err(SupervisorHostError::SimpleOneForOneTerminateByPid)
    ));
}

// ---------------------------------------------------------------------------
// StartOutcome::Ignored
// ---------------------------------------------------------------------------

/// When the start closure returns `StartOutcome::Ignored` for a named
/// non-temporary child, `start_child` returns `Ok(None)` and the child spec
/// is retained with `ChildStatus::NotRunning`.
///
/// OTP `handle_start_child` (`supervisor.erl:1395`): `{ok, undefined}` for a
/// non-temporary child -> `save_child(Child#child{pid=undefined}, State)`.
#[tokio::test]
async fn start_child_ignored_outcome_registers_via_register_ignored_child() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60)
        .await
        .expect("with_node");

    let ignored_start_fn: StartFn =
        Arc::new(|_node: &Node| Box::pin(async move { Ok(StartOutcome::Ignored) }));

    let result = sup
        .start_child(
            &node,
            ChildSpec {
                id: Atom::known("ignorable"),
                start_fn: ignored_start_fn,
                restart_type: RestartType::Permanent,
                shutdown: Shutdown::Timeout(5_000),
                child_type: ChildType::Worker,
                modules: Modules::Dynamic,
                significant: false,
            },
        )
        .await;

    assert!(
        matches!(result, Ok(None)),
        "Ignored start outcome must produce Ok(None); got {result:?}"
    );

    // Spec retained with pid=None.
    let which = sup.which_children();
    assert_eq!(which.len(), 1, "spec retained for non-temporary child");
    assert_eq!(
        which[0].status,
        ChildStatus::NotRunning,
        "ignored non-temporary child appears as NotRunning"
    );
    assert_eq!(which[0].id, Atom::known("ignorable"));
}

/// When the start closure returns `StartOutcome::Ignored` for a dynamic
/// child under `SimpleOneForOne`, `start_dynamic_child` returns `Ok(None)`
/// and the child is NOT tracked.
///
/// OTP `simple_one_for_one` + `{ok, undefined}` (`supervisor.erl:1079-1080`):
/// the entry is discarded (not added to the children list).
#[tokio::test]
async fn start_dynamic_child_ignored_outcome_returns_ok_none() {
    let node = test_node();
    let ignored_start_fn: StartFn =
        Arc::new(|_node: &Node| Box::pin(async move { Ok(StartOutcome::Ignored) }));
    let shared = ChildSpec {
        id: Atom::known("dyn"),
        start_fn: ignored_start_fn,
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };
    let mut sup = SupervisorHost::with_node_dynamic(&node, 5, 60, shared)
        .await
        .expect("with_node_dynamic");

    let result = sup.start_dynamic_child(&node).await;
    assert!(
        matches!(result, Ok(None)),
        "Ignored dynamic start outcome must produce Ok(None); got {result:?}"
    );

    // No child entry must have been recorded.
    assert_eq!(
        sup.which_children().len(),
        0,
        "Ignored dynamic child must not appear in which_children"
    );
}
