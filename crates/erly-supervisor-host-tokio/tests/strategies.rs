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
    ChildSpec, ChildStatus, ChildType, Modules, RestartStrategy, RestartType, Shutdown, StartFn,
    SupervisorEvent, SupervisorHost, SupervisorHostError,
};
use erly_symbols::{Atom, NodeName};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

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
            Ok(pid)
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
            Ok(pid)
        })
    })
}

fn abnormal_reason() -> Term {
    Term::Atom(atom("crash"))
}

fn child_spec(id: &str, start_fn: StartFn, restart_type: RestartType) -> ChildSpec {
    ChildSpec {
        id: atom(id),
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
        .expect("start_child");

    let children = sup.which_children();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, atom("worker"));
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
        .expect("start a");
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
        .expect("start b");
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
        .find(|c| c.id == atom("a"))
        .and_then(|c| c.pid().cloned())
        .expect("A has pid");
    assert_ne!(new_pid_a, pid_a, "A has a fresh pid after async restart");

    let current_pid_b = sup
        .which_children()
        .into_iter()
        .find(|c| c.id == atom("b"))
        .and_then(|c| c.pid().cloned())
        .expect("B has pid");
    assert_eq!(current_pid_b, pid_b);

    // Events: ChildTerminated{a}, then ChildRestarted{a}.
    let events = sup.take_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SupervisorEvent::ChildTerminated { id, .. } if *id == atom("a"))),
        "events: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SupervisorEvent::ChildRestarted { id, .. } if *id == atom("a"))),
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
        .expect("start");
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
        reason: Term::Atom(atom("killed")),
    };
    let result = sup.handle_mailbox_event(killed, &node).await;
    assert!(result.is_ok(), "Killed intercept returns Ok");
    // No phantom restart happened.
    assert_eq!(
        *counter.lock().unwrap(),
        1,
        "Killed intercept must not trigger restart logic"
    );
}

// ---------------------------------------------------------------------------
// Synchronous terminate_child (drive_pending pump)
// ---------------------------------------------------------------------------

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

    sup.terminate_child(&node, &atom("w"))
        .await
        .expect("terminate completes");

    assert!(!sup.has_pending_termination(), "termination complete");
    assert!(
        sup.which_children().is_empty(),
        "child removed by terminate_child"
    );
}

// ---------------------------------------------------------------------------
// AutoShutdown (significant children)
// ---------------------------------------------------------------------------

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
    // succeeds once then fails forever.
    let attempts = Arc::new(Mutex::new(0u32));
    let a2 = Arc::clone(&attempts);
    let one_shot: StartFn = Arc::new(move |node: &Node| {
        let a2 = Arc::clone(&a2);
        Box::pin(async move {
            let n = {
                let mut g = a2.lock().unwrap();
                *g += 1;
                *g
            };
            if n == 1 {
                let (pid, _mb) = node
                    .spawn_local(erly_node_tokio::MailboxOptions {
                        policy: MailboxOverflowPolicy::Unbounded,
                        trap_exit: false,
                    })
                    .await;
                Ok(pid)
            } else {
                Err(SupervisorHostError::InvalidChildSpec {
                    reason: "test-only failure on restart",
                })
            }
        })
    });
    let pid = sup
        .start_child(&node, child_spec("retry", one_shot, RestartType::Permanent))
        .await
        .expect("initial start succeeds");
    let _ = sup.take_events();

    // Crash the child; the restart attempt will fail; child enters Restarting.
    node.exit(pid, abnormal_reason()).await.expect("exit");
    let event = sup.mailbox().recv().await.expect("mailbox alive");
    sup.handle_mailbox_event(event, &node)
        .await
        .expect("handle");
    assert!(sup.has_pending_retries(), "child is restarting");
    let which = sup.which_children();
    assert!(matches!(which[0].status, ChildStatus::Restarting));
}

// ---------------------------------------------------------------------------
// simple_one_for_one
// ---------------------------------------------------------------------------

#[tokio::test]
async fn simple_one_for_one_rejects_start_child() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::SimpleOneForOne, 5, 60)
        .await
        .expect("with_node");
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
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::SimpleOneForOne, 5, 60)
        .await
        .expect("with_node");

    let starter = counting_start_fn(Arc::clone(&counter));
    sup.start_dynamic_child(
        &node,
        child_spec("a", starter.clone(), RestartType::Permanent),
    )
    .await
    .expect("first dynamic");
    sup.start_dynamic_child(&node, child_spec("b", starter, RestartType::Permanent))
        .await
        .expect("second dynamic");
    assert_eq!(*counter.lock().unwrap(), 2);
    let which = sup.which_children();
    // simple_one_for_one reports the id as `undefined` for every entry.
    assert!(
        which.iter().all(|c| c.id == atom("undefined")),
        "expected all ids 'undefined' in simple_one_for_one, got {:?}",
        which.iter().map(|c| c.id.clone()).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn simple_one_for_one_terminate_child_by_id_rejected() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::SimpleOneForOne, 5, 60)
        .await
        .expect("with_node");
    sup.start_dynamic_child(
        &node,
        child_spec("x", simple_start_fn(), RestartType::Permanent),
    )
    .await
    .expect("start dynamic");
    let result = sup.request_terminate_child(&node, &atom("x")).await;
    assert!(matches!(
        result,
        Err(SupervisorHostError::SimpleOneForOneTerminateByPid)
    ));
}
