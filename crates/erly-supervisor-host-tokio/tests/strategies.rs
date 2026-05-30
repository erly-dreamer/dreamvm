//! Unit tests for `SupervisorHost` restart strategies and invariants.
//!
//! Tests verify callback dispatch and state-machine correctness without a live
//! Node: child `start_fn` closures operate on a `Node::new` with a minimal
//! config so `spawn_local` works without binding a real port.
//!
//! Strategy coverage:
//! - `one_for_one`: only the failed child restarts.
//! - `one_for_all`: all children restart on any failure.
//! - `rest_for_one`: children after the failed one restart.
//! - `simple_one_for_one`: dynamic children restart independently.
//!
//! Child-type coverage:
//! - `permanent`: always restarted.
//! - `transient`: restarted only on abnormal exit.
//! - `temporary`: never restarted, spec removed.
//!
//! Intensity threshold: exceeded when restart count > max_restarts within
//! the window.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use erly_etf::Term;
use erly_node_tokio::{MailboxEvent, MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_supervisor_host_tokio::{
    ChildSpec, ChildType, RestartStrategy, RestartType, StartFn, SupervisorHost,
    SupervisorHostError,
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
        net_ticktime: std::time::Duration::from_secs(60),
    }
}

fn test_node() -> Node {
    Node::new(test_node_config()).expect("node builds")
}

/// A `StartFn` that allocates a local pid.
fn simple_start_fn() -> StartFn {
    Arc::new(|node: &Node| {
        Box::pin(async move {
            let (pid, _mailbox) = node
                .spawn_local(erly_node_tokio::MailboxOptions {
                    policy: MailboxOverflowPolicy::Unbounded,
                    trap_exit: false,
                })
                .await;
            Ok(pid)
        })
    })
}

/// A `StartFn` that increments a shared counter before allocating a pid.
fn counting_start_fn(counter: Arc<Mutex<u32>>) -> StartFn {
    Arc::new(move |node: &Node| {
        let counter = Arc::clone(&counter);
        Box::pin(async move {
            *counter.lock().unwrap() += 1;
            let (pid, _mailbox) = node
                .spawn_local(erly_node_tokio::MailboxOptions {
                    policy: MailboxOverflowPolicy::Unbounded,
                    trap_exit: false,
                })
                .await;
            Ok(pid)
        })
    })
}

// NOTE: tests drive a child's *normal completion* via `node.exit(pid,
// normal_reason())`. This relies on the latent `Node::exit` bug where
// `exit(pid, normal)` kills (OTP ignores it -- a process exits `normal` by
// returning). When that bug is fixed, these tests must move onto a real
// process-normal-completion primitive. See docs/process/backlog.md (Known
// bugs: "Node::exit ... missing normal-completion primitive") and this crate's
// scope doc "Known coupling" section.
fn normal_reason() -> Term {
    Term::Atom(atom("normal"))
}

fn abnormal_reason() -> Term {
    Term::Atom(atom("crash"))
}

fn child_spec(id: &str, start_fn: StartFn, restart_type: RestartType) -> ChildSpec {
    ChildSpec {
        id: atom(id),
        start_fn,
        restart_type,
        shutdown_timeout_ms: 5_000,
        child_type: ChildType::Worker,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn with_node_allocates_supervisor_pid() {
    let node = test_node();
    let sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60).await;
    // Verify the supervisor has a pid.
    let pid = sup.self_pid().clone();
    assert!(!format!("{pid:?}").is_empty());
}

#[tokio::test]
async fn start_child_registers_and_returns_pid() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60).await;

    let pid = sup
        .start_child(
            &node,
            child_spec("worker", simple_start_fn(), RestartType::Permanent),
        )
        .await
        .expect("start_child succeeds");

    let children = sup.which_children();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, atom("worker"));
    assert_eq!(children[0].pid, Some(pid));
}

#[tokio::test]
async fn start_child_duplicate_id_fails() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60).await;

    sup.start_child(
        &node,
        child_spec("dup", simple_start_fn(), RestartType::Permanent),
    )
    .await
    .expect("first start_child succeeds");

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
        "expected ChildAlreadyRegistered, got {result:?}"
    );
}

#[tokio::test]
async fn count_children_reflects_specs_and_active() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60).await;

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

#[tokio::test]
async fn one_for_one_restarts_only_failed_child() {
    let node = test_node();
    let counter_a = Arc::new(Mutex::new(0u32));
    let counter_b = Arc::new(Mutex::new(0u32));

    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60).await;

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

    assert_eq!(*counter_a.lock().unwrap(), 1);
    assert_eq!(*counter_b.lock().unwrap(), 1);

    // Simulate child A going down: exit on pid_a fires MonitorDown to the supervisor.
    node.exit(pid_a.clone(), abnormal_reason())
        .await
        .expect("exit succeeds");

    // The MonitorDown should be in the supervisor's mailbox now.
    // Give the delivery a moment (exit is synchronous in Mode A -- mailbox delivery
    // happens inside the lock, so by the time exit() returns the event is queued).
    let event = sup.mailbox().try_recv().expect("mailbox ok");
    if let Some(event) = event {
        sup.handle_mailbox_event(event, &node)
            .await
            .expect("handle_mailbox_event ok");
    }

    // Child A should have been restarted.
    assert_eq!(*counter_a.lock().unwrap(), 2, "child A restarted once");
    // Child B should NOT have been restarted.
    assert_eq!(*counter_b.lock().unwrap(), 1, "child B not restarted");

    // Pid A is different after restart.
    let new_pid_a = sup
        .which_children()
        .into_iter()
        .find(|c| c.id == atom("a"))
        .and_then(|c| c.pid)
        .expect("child A has pid");
    assert_ne!(new_pid_a, pid_a, "child A has a new pid after restart");

    // Pid B unchanged.
    let current_pid_b = sup
        .which_children()
        .into_iter()
        .find(|c| c.id == atom("b"))
        .and_then(|c| c.pid)
        .expect("child B has pid");
    assert_eq!(current_pid_b, pid_b, "child B pid unchanged");
}

#[tokio::test]
async fn one_for_all_drops_temporary_child_on_restart() {
    // OTP's terminate_children removes temporary children from the list before
    // the start pass: on a one_for_all restart they are terminated but NOT
    // revived. Only non-temporary children survive to start_children.
    let node = test_node();
    let counter_perm = Arc::new(Mutex::new(0u32));
    let counter_tmp = Arc::new(Mutex::new(0u32));

    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForAll, 5, 60).await;

    let pid_perm = sup
        .start_child(
            &node,
            child_spec(
                "perm",
                counting_start_fn(Arc::clone(&counter_perm)),
                RestartType::Permanent,
            ),
        )
        .await
        .expect("start perm");
    let _pid_tmp = sup
        .start_child(
            &node,
            child_spec(
                "tmp",
                counting_start_fn(Arc::clone(&counter_tmp)),
                RestartType::Temporary,
            ),
        )
        .await
        .expect("start tmp");

    assert_eq!(*counter_perm.lock().unwrap(), 1);
    assert_eq!(*counter_tmp.lock().unwrap(), 1);

    // Permanent child dies abnormally -> one_for_all restart pass runs.
    node.exit(pid_perm.clone(), abnormal_reason())
        .await
        .expect("exit succeeds");
    let event = sup.mailbox().try_recv().expect("mailbox ok");
    if let Some(event) = event {
        sup.handle_mailbox_event(event, &node)
            .await
            .expect("handle ok");
    }

    // Permanent child restarted (start_fn fired a second time).
    assert_eq!(
        *counter_perm.lock().unwrap(),
        2,
        "permanent child restarted"
    );
    // Temporary child terminated, NOT revived.
    assert_eq!(
        *counter_tmp.lock().unwrap(),
        1,
        "temporary child not revived"
    );

    // which_children reflects the dropped temporary child.
    let children = sup.which_children();
    assert_eq!(children.len(), 1, "temporary spec removed from list");
    assert_eq!(children[0].id, atom("perm"));
    let new_perm_pid = children[0].pid.clone().expect("perm has a fresh pid");
    assert_ne!(new_perm_pid, pid_perm, "perm has a new pid after restart");
}

#[tokio::test]
async fn rest_for_one_drops_temporary_child_on_restart() {
    // rest_for_one restarts the failed child and everything after it; a
    // temporary child in that suffix is terminated but NOT revived. A child
    // before the failed one is untouched.
    let node = test_node();
    let counter_head = Arc::new(Mutex::new(0u32));
    let counter_fail = Arc::new(Mutex::new(0u32));
    let counter_tmp = Arc::new(Mutex::new(0u32));

    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::RestForOne, 5, 60).await;

    let pid_head = sup
        .start_child(
            &node,
            child_spec(
                "head",
                counting_start_fn(Arc::clone(&counter_head)),
                RestartType::Permanent,
            ),
        )
        .await
        .expect("start head");
    let pid_fail = sup
        .start_child(
            &node,
            child_spec(
                "fail",
                counting_start_fn(Arc::clone(&counter_fail)),
                RestartType::Permanent,
            ),
        )
        .await
        .expect("start fail");
    let _pid_tmp = sup
        .start_child(
            &node,
            child_spec(
                "tmp",
                counting_start_fn(Arc::clone(&counter_tmp)),
                RestartType::Temporary,
            ),
        )
        .await
        .expect("start tmp");

    // Middle child fails -> "fail" and "tmp" (the suffix) are affected; "head"
    // is untouched.
    node.exit(pid_fail.clone(), abnormal_reason())
        .await
        .expect("exit succeeds");
    let event = sup.mailbox().try_recv().expect("mailbox ok");
    if let Some(event) = event {
        sup.handle_mailbox_event(event, &node)
            .await
            .expect("handle ok");
    }

    assert_eq!(*counter_head.lock().unwrap(), 1, "head untouched");
    assert_eq!(*counter_fail.lock().unwrap(), 2, "failed child restarted");
    assert_eq!(
        *counter_tmp.lock().unwrap(),
        1,
        "temporary child not revived"
    );

    let children = sup.which_children();
    assert_eq!(children.len(), 2, "temporary spec dropped");
    assert_eq!(children[0].id, atom("head"));
    assert_eq!(children[0].pid, Some(pid_head), "head pid unchanged");
    assert_eq!(children[1].id, atom("fail"));
}

#[tokio::test]
async fn temporary_child_not_restarted_on_exit() {
    let node = test_node();
    let counter = Arc::new(Mutex::new(0u32));

    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60).await;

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
        .expect("start tmp");

    // Kill the child.
    node.exit(pid, abnormal_reason())
        .await
        .expect("exit succeeds");

    let event = sup.mailbox().try_recv().expect("mailbox ok");
    if let Some(event) = event {
        sup.handle_mailbox_event(event, &node)
            .await
            .expect("handle ok");
    }

    // Temporary: not restarted, spec removed.
    assert_eq!(*counter.lock().unwrap(), 1, "not restarted");
    assert_eq!(sup.which_children().len(), 0, "spec removed");
}

#[tokio::test]
async fn transient_child_not_restarted_on_normal_exit() {
    let node = test_node();
    let counter = Arc::new(Mutex::new(0u32));

    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60).await;

    let pid = sup
        .start_child(
            &node,
            child_spec(
                "trans",
                counting_start_fn(Arc::clone(&counter)),
                RestartType::Transient,
            ),
        )
        .await
        .expect("start trans");

    // Normal exit.
    node.exit(pid, normal_reason())
        .await
        .expect("exit succeeds");

    let event = sup.mailbox().try_recv().expect("mailbox ok");
    if let Some(event) = event {
        sup.handle_mailbox_event(event, &node)
            .await
            .expect("handle ok");
    }

    // Transient + normal exit: not restarted.
    assert_eq!(*counter.lock().unwrap(), 1, "not restarted on normal exit");
    assert_eq!(sup.which_children().len(), 1, "spec kept (not temporary)");
}

#[tokio::test]
async fn transient_child_restarted_on_abnormal_exit() {
    let node = test_node();
    let counter = Arc::new(Mutex::new(0u32));

    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 5, 60).await;

    let pid = sup
        .start_child(
            &node,
            child_spec(
                "trans",
                counting_start_fn(Arc::clone(&counter)),
                RestartType::Transient,
            ),
        )
        .await
        .expect("start trans");

    // Abnormal exit.
    node.exit(pid, abnormal_reason())
        .await
        .expect("exit succeeds");

    let event = sup.mailbox().try_recv().expect("mailbox ok");
    if let Some(event) = event {
        sup.handle_mailbox_event(event, &node)
            .await
            .expect("handle ok");
    }

    // Transient + abnormal: restarted.
    assert_eq!(*counter.lock().unwrap(), 2, "restarted on abnormal exit");
}

#[tokio::test]
async fn terminate_child_keeps_permanent_spec_with_no_pid() {
    // OTP's del_child/2 keeps non-temporary specs (pid set to undefined) so
    // they remain in which_children and can be restarted. Only temporary
    // children are fully removed.
    let node = test_node();
    let counter = Arc::new(Mutex::new(0u32));
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60).await;

    sup.start_child(
        &node,
        child_spec(
            "w",
            counting_start_fn(Arc::clone(&counter)),
            RestartType::Permanent,
        ),
    )
    .await
    .expect("start w");
    assert_eq!(*counter.lock().unwrap(), 1);

    sup.terminate_child(&node, &atom("w"))
        .await
        .expect("terminate_child succeeds");

    // Spec retained, pid cleared.
    let children = sup.which_children();
    assert_eq!(children.len(), 1, "permanent spec retained");
    assert_eq!(children[0].id, atom("w"));
    assert_eq!(children[0].pid, None, "pid cleared after terminate");
    assert_eq!(sup.count_children().specs, 1);
    assert_eq!(sup.count_children().active, 0, "no live pid");
}

#[tokio::test]
async fn terminate_child_removes_temporary_spec() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60).await;

    sup.start_child(
        &node,
        child_spec("tmp", simple_start_fn(), RestartType::Temporary),
    )
    .await
    .expect("start tmp");

    sup.terminate_child(&node, &atom("tmp"))
        .await
        .expect("terminate_child succeeds");

    assert_eq!(sup.which_children().len(), 0, "temporary spec removed");
    assert_eq!(sup.count_children().specs, 0);
}

#[tokio::test]
async fn terminate_child_unknown_id_fails() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60).await;

    let result = sup.terminate_child(&node, &atom("nonexistent")).await;

    assert!(
        matches!(result, Err(SupervisorHostError::ChildNotFound { .. })),
        "expected ChildNotFound, got {result:?}"
    );
}

#[tokio::test]
async fn intensity_exceeded_returns_error() {
    let node = test_node();
    let counter = Arc::new(Mutex::new(0u32));

    // max_restarts = 1: exceeds after 2 restarts (count 2 > max 1).
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 1, 60).await;

    let pid1 = sup
        .start_child(
            &node,
            child_spec(
                "w",
                counting_start_fn(Arc::clone(&counter)),
                RestartType::Permanent,
            ),
        )
        .await
        .expect("start w");

    // First failure: triggers first restart (count 1, not exceeded).
    node.exit(pid1, abnormal_reason())
        .await
        .expect("exit succeeds");
    let event1 = sup.mailbox().try_recv().expect("mailbox ok");
    if let Some(ev) = event1 {
        let _ = sup.handle_mailbox_event(ev, &node).await;
    }

    // Second failure: triggers second restart (count 2 > max 1, exceeded).
    let pid2 = sup
        .which_children()
        .into_iter()
        .find(|c| c.id == atom("w"))
        .and_then(|c| c.pid)
        .expect("child w has pid after first restart");

    node.exit(pid2, abnormal_reason())
        .await
        .expect("exit succeeds");
    let event2 = sup.mailbox().try_recv().expect("mailbox ok");
    let result = if let Some(ev) = event2 {
        sup.handle_mailbox_event(ev, &node).await
    } else {
        Ok(())
    };

    assert!(
        matches!(
            result,
            Err(SupervisorHostError::MaxRestartIntensityExceeded { .. })
        ),
        "expected MaxRestartIntensityExceeded, got {result:?}"
    );
}

#[tokio::test]
async fn simple_one_for_one_start_child_fails() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::SimpleOneForOne, 3, 60).await;

    let result = sup
        .start_child(
            &node,
            child_spec("w", simple_start_fn(), RestartType::Permanent),
        )
        .await;

    assert!(
        matches!(
            result,
            Err(SupervisorHostError::SimpleOneForOneRequiresDynamic)
        ),
        "expected SimpleOneForOneRequiresDynamic"
    );
}

#[tokio::test]
async fn simple_one_for_one_dynamic_child_starts() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::SimpleOneForOne, 3, 60).await;

    let pid = sup
        .start_dynamic_child(
            &node,
            child_spec("dyn", simple_start_fn(), RestartType::Permanent),
        )
        .await
        .expect("start_dynamic_child succeeds");

    let children = sup.which_children();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].pid, Some(pid));
}

#[tokio::test]
async fn handle_mailbox_event_ignores_unknown_events() {
    let node = test_node();
    let mut sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne, 3, 60).await;

    // A plain Message event should be silently ignored.
    let result = sup
        .handle_mailbox_event(MailboxEvent::Message(Term::Nil), &node)
        .await;

    assert!(result.is_ok());
    assert_eq!(sup.which_children().len(), 0);
}
