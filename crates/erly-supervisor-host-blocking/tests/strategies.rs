//! Unit tests for `SupervisorHost` restart strategies and invariants.
//!
//! Tests verify callback dispatch and state-machine correctness without a live
//! Node: child `start_fn` closures operate on a stubbed Node started with
//! `Node::start_no_epmd` so we can call `Node::local_pid()` /
//! `Node::spawn_local_named()` without binding a real port.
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

use std::error::Error;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, NetKernelStrategy, Node,
    NodeConfig, NodeError, NodeMode,
};
use erly_supervisor_host_blocking::{
    AutoShutdown, ChildSpec, ChildStatus, ChildType, Modules, RestartStrategy, RestartType,
    Shutdown, StartError, StartFn, StartOutcome, SupervisorHost, SupervisorHostError,
};
use erly_symbols::{Atom, MonitorTarget, Ref};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a minimal `NodeConfig` that does not bind EPMD.
fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: erly_symbols::NodeName::parse("testhost@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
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

/// Start a Node without EPMD registration (test-only).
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

/// Construct a `SimpleOneForOne` `SupervisorHost<Node>` with a shared dynamic
/// spec (test-only convenience over `with_substrate_dynamic`).
fn with_dynamic_node(
    node: &mut Node,
    max_restarts: u32,
    max_seconds: u64,
    shared_spec: ChildSpec<Node>,
) -> SupervisorHost<Node> {
    SupervisorHost::with_substrate_dynamic(node, max_restarts, max_seconds, shared_spec)
        .expect("Node spawn is infallible")
}

/// A `start_fn` that increments a shared counter, then allocates a local pid
/// AND subscribes a mailbox for it.
///
/// The subscription is not incidental. `register_started_child` monitors the
/// returned pid, and `Node::monitor` answers a monitor on a local pid the node
/// has no trace of with an immediate `noproc` DOWN (OTP `bif.c`'s `monitor`
/// BIF). A bare `local_pid()` child would therefore report itself dead the
/// moment it was registered, and every test that lets the supervisor drain its
/// own mailbox would see phantom restarts. The mailbox handle is dropped; the
/// node's manager keeps the subscription alive.
fn counting_start_fn(counter: Arc<Mutex<u32>>) -> StartFn<Node> {
    Arc::new(move |node: &mut Node| {
        *counter.lock().unwrap() += 1;
        let pid = node.local_pid();
        let _mb = node
            .subscribe(pid.clone())
            .expect("fresh pid subscribes cleanly");
        Ok(StartOutcome::Started(pid))
    })
}

/// A `start_fn` that allocates a local pid AND subscribes a mailbox for it, so
/// `Node::exit` delivers real DOWN signals. The mailbox handle is dropped (the
/// node's manager keeps the subscription alive), so the child stays a live,
/// non-trapping process that dies on `shutdown` or `kill`.
///
/// The default child starter for this suite, and the subscription is why.
/// `register_started_child` monitors the pid it is handed, and `Node::monitor`
/// answers a monitor on a local pid the node has no trace of with an immediate
/// `noproc` DOWN (OTP `bif.c`'s `monitor` BIF, `local_process:` label). A bare
/// `local_pid()` child reports itself dead the moment it is registered; a test
/// using one passes only for as long as it never drains the supervisor's own
/// mailbox. `counting_start_fn` was fixed for exactly this reason.
fn subscribed_start_fn(node: &mut Node) -> Result<StartOutcome, StartError> {
    let pid = node.local_pid();
    let _mb = node
        .subscribe(pid.clone())
        .expect("fresh pid subscribes cleanly");
    Ok(StartOutcome::Started(pid))
}

/// A `start_fn` that subscribes a `trap_exit: true` mailbox. A trapping child
/// SURVIVES `exit(pid, shutdown)` (delivered as a trappable `Exit`); only
/// `exit(pid, kill)` terminates it. Used to exercise the timeout -> kill
/// escalation path.
fn trap_exit_start_fn(node: &mut Node) -> Result<StartOutcome, StartError> {
    let pid = node.local_pid();
    let options = MailboxOptions {
        policy: MailboxOverflowPolicy::Unbounded,
        trap_exit: true,
    };
    let _mb = node
        .subscribe_with_options(pid.clone(), options)
        .expect("fresh pid subscribes cleanly");
    Ok(StartOutcome::Started(pid))
}

/// Modules list used by the test specs (single placeholder module).
fn test_modules() -> Modules {
    Modules::List(vec![Atom::known("test_worker")])
}

/// Construct a basic `ChildSpec` with `Permanent` restart and a simple start_fn.
fn permanent_spec(id: &str) -> ChildSpec<Node> {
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

/// Construct a `ChildSpec` with `Temporary` restart.
fn temporary_spec(id: &str) -> ChildSpec<Node> {
    ChildSpec {
        id: Atom::known(id),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Temporary,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    }
}

/// Synthetic monitor-down event delivered to the supervisor mailbox.
fn monitor_down_event(ref_: Ref, reason: Term) -> MailboxEvent {
    // Target is irrelevant for these tests -- the supervisor matches on
    // `ref_` -- but the typed enum requires a value; build a placeholder pid.
    MailboxEvent::MonitorDown {
        ref_,
        target: erly_node_substrate::MonitorDownTarget::Pid(erly_symbols::Pid::new(
            erly_symbols::Atom::known("placeholder@host"),
            0,
            0,
            1,
        )),
        reason,
    }
}

fn abnormal_reason() -> Term {
    Term::Atom(Atom::known("crash"))
}

fn normal_reason() -> Term {
    Term::Atom(Atom::known("normal"))
}

fn shutdown_reason() -> Term {
    Term::Atom(Atom::known("shutdown"))
}

// ---------------------------------------------------------------------------
// one_for_one: basic start + count
// ---------------------------------------------------------------------------

/// start_child registers a child and count_children reflects it.
#[test]
fn one_for_one_start_child_count() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);
    sup.start_child(&mut node, permanent_spec("worker_a"))
        .unwrap();
    sup.start_child(&mut node, permanent_spec("worker_b"))
        .unwrap();

    let counts = sup.count_children();
    assert_eq!(counts.specs, 2);
    assert_eq!(counts.active, 2);
    assert_eq!(counts.workers, 2);
    assert_eq!(counts.supervisors, 0);
}

/// Duplicate id is rejected.
#[test]
fn one_for_one_duplicate_id_rejected() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);
    sup.start_child(&mut node, permanent_spec("worker_a"))
        .unwrap();
    let err = sup
        .start_child(&mut node, permanent_spec("worker_a"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorHostError::ChildAlreadyRegistered { .. }),
        "expected ChildAlreadyRegistered, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// one_for_one: permanent child restarts on abnormal exit
// ---------------------------------------------------------------------------

/// Permanent child restarts on abnormal exit; start_fn is called twice (once
/// for initial start, once for restart).
#[test]
fn one_for_one_permanent_restarts_on_abnormal() {
    let counter = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("worker"),
        start_fn: counting_start_fn(Arc::clone(&counter)),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();
    assert_eq!(*counter.lock().unwrap(), 1); // initial start

    // Synthetic monitor-down with abnormal reason -- simulate via on_child_down.
    // We extract the monitor ref via which_children + knowledge that monitor_map
    // holds the ref for child index 0.
    // Simplest: directly call handle_mailbox_event with a fabricated ref that
    // won't match (stale) to confirm the path is harmless, then call the internal
    // handler via the public handle_mailbox_event path.
    //
    // To get the actual ref we'd need to expose it or go through the mailbox.
    // Instead: call handle_mailbox_event with an Exit signal for the child's pid.
    let which = sup.which_children();
    let child_pid = which[0].pid().expect("child is running").clone();

    let exit_event = MailboxEvent::Exit {
        from: child_pid,
        reason: abnormal_reason(),
    };
    sup.handle_mailbox_event(exit_event, &mut node).unwrap();
    assert_eq!(*counter.lock().unwrap(), 2); // restarted once

    let counts = sup.count_children();
    assert_eq!(counts.active, 1);
}

/// Permanent child restarts even on normal exit.
#[test]
fn one_for_one_permanent_restarts_on_normal() {
    let counter = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("worker"),
        start_fn: counting_start_fn(Arc::clone(&counter)),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();
    let which = sup.which_children();
    let child_pid = which[0].pid().unwrap().clone();

    let exit_event = MailboxEvent::Exit {
        from: child_pid,
        reason: normal_reason(),
    };
    sup.handle_mailbox_event(exit_event, &mut node).unwrap();
    assert_eq!(*counter.lock().unwrap(), 2); // permanent: restarts even on normal
}

// ---------------------------------------------------------------------------
// Transient: restarts on abnormal, not on normal/shutdown
// ---------------------------------------------------------------------------

/// Transient child restarts on abnormal exit.
#[test]
fn transient_restarts_on_abnormal() {
    let counter = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("transient_worker"),
        start_fn: counting_start_fn(Arc::clone(&counter)),
        restart_type: RestartType::Transient,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();
    let which = sup.which_children();
    let child_pid = which[0].pid().unwrap().clone();

    let exit_event = MailboxEvent::Exit {
        from: child_pid,
        reason: abnormal_reason(),
    };
    sup.handle_mailbox_event(exit_event, &mut node).unwrap();
    assert_eq!(*counter.lock().unwrap(), 2);
    assert_eq!(sup.count_children().active, 1);
}

/// Transient child is NOT restarted on normal exit.
#[test]
fn transient_not_restarted_on_normal() {
    let counter = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("transient_worker"),
        start_fn: counting_start_fn(Arc::clone(&counter)),
        restart_type: RestartType::Transient,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();
    let which = sup.which_children();
    let child_pid = which[0].pid().unwrap().clone();

    let exit_event = MailboxEvent::Exit {
        from: child_pid,
        reason: normal_reason(),
    };
    sup.handle_mailbox_event(exit_event, &mut node).unwrap();
    // start_fn called only once: no restart.
    assert_eq!(*counter.lock().unwrap(), 1);
    // spec remains (transient: spec kept, child inactive).
    assert_eq!(sup.count_children().specs, 1);
    assert_eq!(sup.count_children().active, 0);
}

/// Transient child is NOT restarted on `shutdown` exit reason.
#[test]
fn transient_not_restarted_on_shutdown() {
    let counter = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("transient_worker"),
        start_fn: counting_start_fn(Arc::clone(&counter)),
        restart_type: RestartType::Transient,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();
    let which = sup.which_children();
    let child_pid = which[0].pid().unwrap().clone();

    let exit_event = MailboxEvent::Exit {
        from: child_pid,
        reason: shutdown_reason(),
    };
    sup.handle_mailbox_event(exit_event, &mut node).unwrap();
    assert_eq!(*counter.lock().unwrap(), 1); // no restart
    assert_eq!(sup.count_children().active, 0);
}

// ---------------------------------------------------------------------------
// Temporary: never restarted, spec removed
// ---------------------------------------------------------------------------

/// Temporary child is never restarted; spec is removed after exit.
#[test]
fn temporary_never_restarted_spec_removed() {
    let counter = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("temp_worker"),
        start_fn: counting_start_fn(Arc::clone(&counter)),
        restart_type: RestartType::Temporary,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();
    let which = sup.which_children();
    let child_pid = which[0].pid().unwrap().clone();

    let exit_event = MailboxEvent::Exit {
        from: child_pid,
        reason: abnormal_reason(),
    };
    sup.handle_mailbox_event(exit_event, &mut node).unwrap();
    // start_fn called only once.
    assert_eq!(*counter.lock().unwrap(), 1);
    // Spec is removed.
    assert_eq!(sup.count_children().specs, 0);
}

// ---------------------------------------------------------------------------
// one_for_all: all children restart when one fails
// ---------------------------------------------------------------------------

/// `one_for_all`: when child A fails, both A and B are restarted.
#[test]
fn one_for_all_restarts_all_on_failure() {
    let counter_a = Arc::new(Mutex::new(0u32));
    let counter_b = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForAll, 5, 60);

    let spec_a = ChildSpec {
        id: Atom::known("worker_a"),
        start_fn: counting_start_fn(Arc::clone(&counter_a)),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let spec_b = ChildSpec {
        id: Atom::known("worker_b"),
        start_fn: counting_start_fn(Arc::clone(&counter_b)),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec_a).unwrap();
    sup.start_child(&mut node, spec_b).unwrap();
    assert_eq!(*counter_a.lock().unwrap(), 1);
    assert_eq!(*counter_b.lock().unwrap(), 1);

    let which = sup.which_children();
    let pid_a = which
        .iter()
        .find(|c| c.id == Atom::known("worker_a"))
        .unwrap()
        .pid()
        .unwrap()
        .clone();

    let exit_event = MailboxEvent::Exit {
        from: pid_a,
        reason: abnormal_reason(),
    };
    sup.handle_mailbox_event(exit_event, &mut node).unwrap();

    // Both children restarted: each counter incremented by 1 more.
    assert_eq!(*counter_a.lock().unwrap(), 2);
    assert_eq!(*counter_b.lock().unwrap(), 2);
    assert_eq!(sup.count_children().active, 2);
}

// ---------------------------------------------------------------------------
// rest_for_one: children after failed child restart
// ---------------------------------------------------------------------------

/// `rest_for_one`: child B (after A) restarts when A fails; child C is not
/// affected because it was defined before B (we test with B failing, C after).
#[test]
fn rest_for_one_restarts_rest() {
    let counter_a = Arc::new(Mutex::new(0u32));
    let counter_b = Arc::new(Mutex::new(0u32));
    let counter_c = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::RestForOne, 5, 60);

    let make_spec = |id: &str, counter: Arc<Mutex<u32>>| ChildSpec {
        id: Atom::known(id),
        start_fn: counting_start_fn(counter),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };

    // children: [A(0), B(1), C(2)]
    sup.start_child(&mut node, make_spec("a", Arc::clone(&counter_a)))
        .unwrap();
    sup.start_child(&mut node, make_spec("b", Arc::clone(&counter_b)))
        .unwrap();
    sup.start_child(&mut node, make_spec("c", Arc::clone(&counter_c)))
        .unwrap();

    assert_eq!(*counter_a.lock().unwrap(), 1);
    assert_eq!(*counter_b.lock().unwrap(), 1);
    assert_eq!(*counter_c.lock().unwrap(), 1);

    // B fails: rest_for_one restarts B and C but leaves A running.
    let which = sup.which_children();
    let pid_b = which
        .iter()
        .find(|c| c.id == Atom::known("b"))
        .unwrap()
        .pid()
        .unwrap()
        .clone();

    let exit_event = MailboxEvent::Exit {
        from: pid_b,
        reason: abnormal_reason(),
    };
    sup.handle_mailbox_event(exit_event, &mut node).unwrap();

    assert_eq!(*counter_a.lock().unwrap(), 1, "A should NOT restart");
    assert_eq!(*counter_b.lock().unwrap(), 2, "B should restart");
    assert_eq!(
        *counter_c.lock().unwrap(),
        2,
        "C should restart (defined after B)"
    );
    assert_eq!(sup.count_children().active, 3);
}

// ---------------------------------------------------------------------------
// simple_one_for_one: dynamic children
// ---------------------------------------------------------------------------

/// `simple_one_for_one`: constructor must be `with_substrate_dynamic`; the
/// plain `with_substrate` rejects the strategy. Once constructed,
/// `start_child` (the named-child entry point) is also rejected.
#[test]
fn simple_one_for_one_rejects_start_child() {
    let mut node = test_node();
    // The plain constructor rejects SimpleOneForOne.
    let plain = SupervisorHost::with_substrate(&mut node, RestartStrategy::SimpleOneForOne, 5, 60);
    assert!(
        matches!(
            plain,
            Err(SupervisorHostError::SimpleOneForOneRequiresDynamic)
        ),
        "expected SimpleOneForOneRequiresDynamic from with_substrate, got {:?}",
        plain.as_ref().err()
    );

    // Construct via with_substrate_dynamic, then verify start_child is rejected.
    let shared = permanent_spec("worker");
    let mut sup = with_dynamic_node(&mut node, 5, 60, shared);
    let err = sup
        .start_child(&mut node, permanent_spec("worker"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorHostError::SimpleOneForOneRequiresDynamic),
        "expected SimpleOneForOneRequiresDynamic, got {err:?}"
    );
}

#[test]
fn start_failure_preserves_original_start_error_as_source() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);
    let failing_start: StartFn<Node> = Arc::new(|_node: &mut Node| {
        Err::<StartOutcome, StartError>(Box::new(SupervisorHostError::<NodeError>::ChildNotFound {
            id: Atom::known("source_child"),
        }))
    });

    let result = sup.start_child(
        &mut node,
        ChildSpec {
            id: Atom::known("source_child"),
            start_fn: failing_start,
            restart_type: RestartType::Permanent,
            shutdown: Shutdown::Timeout(5_000),
            child_type: ChildType::Worker,
            modules: test_modules(),
            significant: false,
        },
    );

    match result {
        Err(SupervisorHostError::ChildStartFailed { id, source }) => {
            assert_eq!(id, Atom::known("source_child"));
            let inner = source
                .downcast_ref::<SupervisorHostError<NodeError>>()
                .expect("source keeps the original host error type");
            assert!(
                matches!(
                    inner,
                    SupervisorHostError::ChildNotFound { id }
                        if *id == Atom::known("source_child")
                ),
                "source should be the original ChildNotFound, got {inner:?}"
            );
            assert!(inner.source().is_none(), "source should not be nested");
        }
        other => panic!("expected ChildStartFailed, got {other:?}"),
    }
}

/// `simple_one_for_one`: dynamic child restarts independently. The shared
/// spec is set at construction; each `start_dynamic_child` spawns a new
/// instance via the shared closure.
#[test]
fn simple_one_for_one_dynamic_child_restarts() {
    let counter = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let shared = ChildSpec {
        id: Atom::known("dyn_worker"),
        start_fn: counting_start_fn(Arc::clone(&counter)),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let mut sup = with_dynamic_node(&mut node, 5, 60, shared);
    sup.start_dynamic_child(&mut node).unwrap();
    assert_eq!(*counter.lock().unwrap(), 1);

    let which = sup.which_children();
    let child_pid = which[0].pid().unwrap().clone();

    let exit_event = MailboxEvent::Exit {
        from: child_pid,
        reason: abnormal_reason(),
    };
    sup.handle_mailbox_event(exit_event, &mut node).unwrap();
    assert_eq!(*counter.lock().unwrap(), 2);
    assert_eq!(sup.count_children().active, 1);
}

// ---------------------------------------------------------------------------
// Restart intensity threshold
// ---------------------------------------------------------------------------

/// Intensity exceeded when restart count > max_restarts within the window.
#[test]
fn intensity_exceeded_stops_supervisor() {
    let mut node = test_node();
    // max_restarts=2, so 3rd restart exceeds.
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 2, 60);

    let spec = ChildSpec {
        id: Atom::known("crashy"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();

    // Trigger restarts until intensity is exceeded.
    let mut exceeded = false;
    for _ in 0..5 {
        let which = sup.which_children();
        let Some(pid) = which.first().and_then(|c| c.pid().cloned()) else {
            break;
        };
        let event = MailboxEvent::Exit {
            from: pid,
            reason: abnormal_reason(),
        };
        match sup.handle_mailbox_event(event, &mut node) {
            Ok(()) => {}
            Err(SupervisorHostError::MaxRestartIntensityExceeded { .. }) => {
                exceeded = true;
                break;
            }
            Err(e) => panic!("unexpected error: {e:?}"),
        }
    }
    assert!(
        exceeded,
        "should have exceeded intensity within 5 restarts with max=2"
    );
}

// ---------------------------------------------------------------------------
// terminate_child
// ---------------------------------------------------------------------------

/// `terminate_child` on a permanent child retains the spec with pid=undefined
/// (OTP `del_child/2`, `supervisor.erl:1835`). The temporary variant removes.
#[test]
fn terminate_child_retains_spec_for_permanent_child() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);
    sup.start_child(&mut node, permanent_spec("worker_a"))
        .unwrap();
    sup.start_child(&mut node, permanent_spec("worker_b"))
        .unwrap();

    sup.terminate_child(&mut node, &Atom::known("worker_a"))
        .unwrap();

    // Non-temporary spec retained: both entries still present.
    let counts = sup.count_children();
    assert_eq!(
        counts.specs, 2,
        "permanent spec must be retained after terminate_child"
    );
    // Active count drops: the process is dead.
    assert_eq!(counts.active, 1, "only worker_b still running");
    let which = sup.which_children();
    let wa = which
        .iter()
        .find(|c| c.id == Atom::known("worker_a"))
        .expect("worker_a spec retained");
    assert_eq!(
        wa.status,
        ChildStatus::NotRunning,
        "terminated permanent child appears as NotRunning in which_children"
    );
}

/// `terminate_child` on a temporary child removes the spec entirely.
#[test]
fn terminate_child_removes_temporary_spec() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);
    let tmp_spec = ChildSpec {
        id: Atom::known("tmp"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Temporary,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, tmp_spec).unwrap();
    sup.start_child(&mut node, permanent_spec("perm")).unwrap();

    // Terminate the temporary child -- spec must be dropped.
    sup.terminate_child(&mut node, &Atom::known("tmp")).unwrap();

    let counts = sup.count_children();
    assert_eq!(
        counts.specs, 1,
        "temporary spec dropped after terminate_child"
    );
    let which = sup.which_children();
    assert_eq!(which[0].id, Atom::known("perm"));
}

/// `terminate_child` for unknown id returns `ChildNotFound`.
#[test]
fn terminate_child_not_found() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);
    let err = sup
        .terminate_child(&mut node, &Atom::known("ghost"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorHostError::ChildNotFound { .. }),
        "expected ChildNotFound, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// which_children / count_children
// ---------------------------------------------------------------------------

/// `which_children` includes child_type and restart_type correctly.
#[test]
fn which_children_returns_full_snapshot() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);

    let sup_spec = ChildSpec {
        id: Atom::known("nested_sup"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Transient,
        shutdown: Shutdown::Infinity,
        child_type: ChildType::Supervisor,
        modules: Modules::List(vec![Atom::known("nested_sup_mod")]),
        significant: false,
    };
    sup.start_child(&mut node, sup_spec).unwrap();
    sup.start_child(&mut node, temporary_spec("temp_worker"))
        .unwrap();

    let which = sup.which_children();
    assert_eq!(which.len(), 2);

    let nested = which
        .iter()
        .find(|c| c.id == Atom::known("nested_sup"))
        .unwrap();
    assert_eq!(nested.child_type, ChildType::Supervisor);
    // OTP's which_children 4th element is the modules list, not restart_type.
    assert_eq!(
        nested.modules,
        Modules::List(vec![Atom::known("nested_sup_mod")])
    );
    assert!(nested.pid().is_some());

    let tmp = which
        .iter()
        .find(|c| c.id == Atom::known("temp_worker"))
        .unwrap();
    assert_eq!(tmp.child_type, ChildType::Worker);
    assert_eq!(tmp.modules, test_modules());
}

/// `count_children` distinguishes workers from supervisors.
#[test]
fn count_children_distinguishes_types() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);

    let sup_spec = ChildSpec {
        id: Atom::known("nested_sup"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Infinity,
        child_type: ChildType::Supervisor,
        modules: Modules::List(vec![Atom::known("nested_sup_mod")]),
        significant: false,
    };
    sup.start_child(&mut node, sup_spec).unwrap();
    sup.start_child(&mut node, permanent_spec("worker_a"))
        .unwrap();

    let counts = sup.count_children();
    assert_eq!(counts.specs, 2);
    assert_eq!(counts.supervisors, 1);
    assert_eq!(counts.workers, 1);
    assert_eq!(counts.active, 2);
}

// ---------------------------------------------------------------------------
// Stale monitor events are silently ignored
// ---------------------------------------------------------------------------

/// A `MonitorDown` event for an unknown ref is silently discarded.
#[test]
fn stale_monitor_down_ignored() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);
    sup.start_child(&mut node, permanent_spec("worker"))
        .unwrap();

    let stale_ref = node.local_ref();
    let event = monitor_down_event(stale_ref, abnormal_reason());
    // Should not error or panic.
    sup.handle_mailbox_event(event, &mut node).unwrap();
    // Child still alive.
    assert_eq!(sup.count_children().active, 1);
}

// ---------------------------------------------------------------------------
// Temporary children are removed (not restarted) in one_for_all / rest_for_one
// ---------------------------------------------------------------------------

/// Build a counting spec with a given restart type.
fn counting_spec(id: &str, restart: RestartType, counter: Arc<Mutex<u32>>) -> ChildSpec<Node> {
    ChildSpec {
        id: Atom::known(id),
        start_fn: counting_start_fn(counter),
        restart_type: restart,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    }
}

/// `one_for_all`: a temporary sibling caught in the restart is terminated and
/// removed, not restarted. OTP's `terminate_children/2` returns `remove` for
/// temporary children (`supervisor.erl:1571-1586`).
#[test]
fn one_for_all_temporary_sibling_removed_not_restarted() {
    let counter_perm = Arc::new(Mutex::new(0u32));
    let counter_temp = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForAll, 5, 60);

    sup.start_child(
        &mut node,
        counting_spec("perm", RestartType::Permanent, Arc::clone(&counter_perm)),
    )
    .unwrap();
    sup.start_child(
        &mut node,
        counting_spec("temp", RestartType::Temporary, Arc::clone(&counter_temp)),
    )
    .unwrap();
    assert_eq!(*counter_perm.lock().unwrap(), 1);
    assert_eq!(*counter_temp.lock().unwrap(), 1);

    // The permanent child fails; one_for_all restarts the whole set.
    let which = sup.which_children();
    let pid_perm = which
        .iter()
        .find(|c| c.id == Atom::known("perm"))
        .unwrap()
        .pid()
        .unwrap()
        .clone();
    sup.handle_mailbox_event(
        MailboxEvent::Exit {
            from: pid_perm,
            reason: abnormal_reason(),
        },
        &mut node,
    )
    .unwrap();

    // Permanent restarted once more; temporary terminated and dropped.
    assert_eq!(*counter_perm.lock().unwrap(), 2);
    assert_eq!(
        *counter_temp.lock().unwrap(),
        1,
        "temporary child must NOT be restarted in one_for_all"
    );
    let counts = sup.count_children();
    assert_eq!(counts.specs, 1, "temporary spec must be removed");
    assert!(
        sup.which_children()
            .iter()
            .all(|c| c.id != Atom::known("temp"))
    );
}

/// `rest_for_one`: a temporary child started after the failed child is
/// terminated and removed, not restarted.
#[test]
fn rest_for_one_temporary_after_failed_removed_not_restarted() {
    let counter_a = Arc::new(Mutex::new(0u32));
    let counter_b = Arc::new(Mutex::new(0u32));
    let counter_c = Arc::new(Mutex::new(0u32));
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::RestForOne, 5, 60);

    // [A(permanent), B(permanent), C(temporary)]
    sup.start_child(
        &mut node,
        counting_spec("a", RestartType::Permanent, Arc::clone(&counter_a)),
    )
    .unwrap();
    sup.start_child(
        &mut node,
        counting_spec("b", RestartType::Permanent, Arc::clone(&counter_b)),
    )
    .unwrap();
    sup.start_child(
        &mut node,
        counting_spec("c", RestartType::Temporary, Arc::clone(&counter_c)),
    )
    .unwrap();

    // B fails: rest_for_one restarts B and the children after it (C). C is
    // temporary, so it is removed rather than restarted; A keeps running.
    let pid_b = sup
        .which_children()
        .iter()
        .find(|c| c.id == Atom::known("b"))
        .unwrap()
        .pid()
        .unwrap()
        .clone();
    sup.handle_mailbox_event(
        MailboxEvent::Exit {
            from: pid_b,
            reason: abnormal_reason(),
        },
        &mut node,
    )
    .unwrap();

    assert_eq!(*counter_a.lock().unwrap(), 1, "A (before B) keeps running");
    assert_eq!(*counter_b.lock().unwrap(), 2, "B restarts");
    assert_eq!(
        *counter_c.lock().unwrap(),
        1,
        "C is temporary: terminated and removed, not restarted"
    );
    let counts = sup.count_children();
    assert_eq!(counts.specs, 2, "temporary C removed");
    assert!(
        sup.which_children()
            .iter()
            .all(|c| c.id != Atom::known("c"))
    );
}

// ---------------------------------------------------------------------------
// terminate_child guard for simple_one_for_one
// ---------------------------------------------------------------------------

/// `terminate_child` by id is rejected on a `simple_one_for_one` supervisor
/// (OTP returns `{error, simple_one_for_one}`, `supervisor.erl:1098-1101`).
#[test]
fn simple_one_for_one_terminate_child_by_id_rejected() {
    let mut node = test_node();
    let shared = ChildSpec {
        id: Atom::known("dyn_worker"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let mut sup = with_dynamic_node(&mut node, 5, 60, shared);
    sup.start_dynamic_child(&mut node).unwrap();

    let err = sup
        .terminate_child(&mut node, &Atom::known("dyn_worker"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorHostError::SimpleOneForOneTerminateByPid),
        "expected SimpleOneForOneTerminateByPid, got {err:?}"
    );
    // Child untouched.
    assert_eq!(sup.count_children().active, 1);
}

// ---------------------------------------------------------------------------
// which_children data model (modules, simple_one_for_one undefined id)
// ---------------------------------------------------------------------------

/// `which_children` reports the spec's `modules`, with `dynamic` preserved.
#[test]
fn which_children_reports_modules() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);

    let dyn_mods_spec = ChildSpec {
        id: Atom::known("evt_mgr"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Infinity,
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };
    sup.start_child(&mut node, dyn_mods_spec).unwrap();

    let which = sup.which_children();
    let evt = which
        .iter()
        .find(|c| c.id == Atom::known("evt_mgr"))
        .unwrap();
    assert_eq!(evt.modules, Modules::Dynamic);
}

// ---------------------------------------------------------------------------
// Closure child modules semantics
// ---------------------------------------------------------------------------

/// A closure-started child whose module set is not statically known must
/// supply `Modules::Dynamic` in its `ChildSpec`.  OTP derives `[M]` from the
/// start MFA's module (`supervisor.erl:2182-2184`); `SupervisorHost` children
/// have no MFA, so OTP's automatic derivation cannot apply.  `Dynamic` is the
/// OTP-faithful choice for any opaque closure child.
///
/// This test pins the semantic: when the consumer supplies `Modules::Dynamic`,
/// `which_children` reports `Modules::Dynamic` -- erly does not coerce the
/// value or silently substitute a module name.
#[test]
fn closure_child_without_static_modules_reports_dynamic() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 5);

    // Closure child: no MFA -> Dynamic is the OTP-faithful modules sentinel.
    let spec = ChildSpec {
        id: Atom::known("closure_worker"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: Modules::Dynamic,
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();

    let which = sup.which_children();
    let entry = which
        .iter()
        .find(|c| c.id == Atom::known("closure_worker"))
        .expect("child present");
    assert_eq!(
        entry.modules,
        Modules::Dynamic,
        "closure child with Modules::Dynamic must be reported as dynamic in which_children"
    );
}

/// `simple_one_for_one`: `which_children` reports the id as the atom
/// `undefined` (`supervisor.erl:1162-1167`), not the spec id.
#[test]
fn simple_one_for_one_which_children_id_is_undefined() {
    let mut node = test_node();
    let shared = ChildSpec {
        id: Atom::known("dyn_worker"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(0),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let mut sup = with_dynamic_node(&mut node, 5, 60, shared);
    sup.start_dynamic_child(&mut node).unwrap();

    let which = sup.which_children();
    assert_eq!(which.len(), 1);
    assert_eq!(
        which[0].id,
        Atom::known("undefined"),
        "simple_one_for_one which_children id must be the atom undefined"
    );
}

// ---------------------------------------------------------------------------
// Synchronous shutdown (OTP shutdown/1, supervisor.erl:1609-1657)
// ---------------------------------------------------------------------------

/// `terminate_child` on a live subscribed child waits for the child's DOWN
/// before returning, and the child is confirmed gone (no zombie / leak).
///
/// The supervisor's mailbox must NOT still hold the child's DOWN after the
/// terminate returns -- the synchronous wait consumes it.
#[test]
fn terminate_child_waits_for_down_and_consumes_it() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("worker"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    sup.start_child(&mut node, spec).unwrap();
    assert_eq!(sup.count_children().active, 1);

    sup.terminate_child(&mut node, &Atom::known("worker"))
        .unwrap();

    // Permanent spec retained (pid=undefined), and no leftover DOWN sits in
    // the supervisor mailbox: the synchronous wait consumed it. Under
    // fire-and-forget the DOWN would still be sitting unconsumed.
    let which = sup.which_children();
    assert_eq!(
        which.len(),
        1,
        "permanent spec retained after synchronous terminate"
    );
    assert_eq!(
        which[0].status,
        ChildStatus::NotRunning,
        "terminated permanent child must appear as NotRunning"
    );
    assert!(
        matches!(sup.mailbox().try_recv(), Ok(None)),
        "the child's DOWN must have been consumed by the synchronous wait"
    );
}

/// A `trap_exit` child SURVIVES `exit(pid, shutdown)`. With `Shutdown::Timeout`,
/// the supervisor must escalate to `exit(pid, kill)` after the grace period and
/// then observe the guaranteed DOWN -- the terminate must complete, not hang.
#[test]
fn shutdown_timeout_escalates_to_kill_for_trapping_child() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("trapper"),
        start_fn: Arc::new(trap_exit_start_fn),
        restart_type: RestartType::Permanent,
        // Short grace period: shutdown is trapped (ignored), so the deadline
        // fires and the supervisor escalates to kill.
        shutdown: Shutdown::Timeout(50),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let trapper_pid = sup
        .start_child(&mut node, spec)
        .unwrap()
        .expect("start succeeded");

    // Independent test-side observer monitor: it fires DOWN iff the child is
    // actually terminated. With fire-and-forget `shutdown` a trapping child
    // survives and the observer never sees a DOWN -- this asserts the kill
    // escalation ran.
    let observer = node.local_pid();
    let mut obs_mb = node.subscribe(observer.clone()).unwrap();
    let obs_ref = node
        .monitor(observer.clone(), MonitorTarget::Pid(trapper_pid.clone()))
        .unwrap();

    sup.terminate_child(&mut node, &Atom::known("trapper"))
        .unwrap();
    // Permanent spec retained as NotRunning (OTP del_child/2 semantics).
    let which = sup.which_children();
    assert_eq!(which.len(), 1);
    assert_eq!(
        which[0].status,
        ChildStatus::NotRunning,
        "trapper retained as NotRunning"
    );

    let down = obs_mb.recv(Duration::from_secs(1)).unwrap();
    assert!(
        matches!(down, Some(MailboxEvent::MonitorDown { ref_, .. }) if ref_ == obs_ref),
        "observer must see the trapping child's DOWN after kill escalation"
    );
}

/// `BrutalKill` sends `kill` (untrappable) and waits; even a trapping child
/// dies immediately and the terminate completes.
#[test]
fn brutal_kill_terminates_trapping_child() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);

    let spec = ChildSpec {
        id: Atom::known("trapper"),
        start_fn: Arc::new(trap_exit_start_fn),
        restart_type: RestartType::Permanent,
        shutdown: Shutdown::BrutalKill,
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let pid = sup
        .start_child(&mut node, spec)
        .unwrap()
        .expect("start succeeded");

    let observer = node.local_pid();
    let mut obs_mb = node.subscribe(observer.clone()).unwrap();
    let obs_ref = node
        .monitor(observer.clone(), MonitorTarget::Pid(pid.clone()))
        .unwrap();

    sup.terminate_child(&mut node, &Atom::known("trapper"))
        .unwrap();
    // Permanent spec retained as NotRunning (OTP del_child/2 semantics).
    let which = sup.which_children();
    assert_eq!(which.len(), 1);
    assert_eq!(
        which[0].status,
        ChildStatus::NotRunning,
        "trapper retained as NotRunning"
    );

    let down = obs_mb.recv(Duration::from_secs(1)).unwrap();
    assert!(
        matches!(down, Some(MailboxEvent::MonitorDown { ref_, .. }) if ref_ == obs_ref),
        "brutal_kill must kill even a trapping child"
    );
}

/// `one_for_all` waits for each terminated child's DOWN before restarting the
/// group. With real subscribed children the group restart completes: all
/// children end up alive again with fresh pids.
#[test]
fn one_for_all_group_restart_waits_for_each_death() {
    let restart_count = Arc::new(Mutex::new(0u32));
    let counter = Arc::clone(&restart_count);
    let start = move |node: &mut Node| -> Result<StartOutcome, StartError> {
        *counter.lock().unwrap() += 1;
        subscribed_start_fn(node)
    };
    let start: StartFn<Node> = Arc::new(start);

    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForAll, 10, 60);

    for id in ["a", "b", "c"] {
        sup.start_child(
            &mut node,
            ChildSpec {
                id: Atom::known(id),
                start_fn: Arc::clone(&start),
                restart_type: RestartType::Permanent,
                shutdown: Shutdown::Timeout(5_000),
                child_type: ChildType::Worker,
                modules: test_modules(),
                significant: false,
            },
        )
        .unwrap();
    }
    assert_eq!(*restart_count.lock().unwrap(), 3); // 3 initial starts

    // Kill child `a` directly; the supervisor sees its DOWN and restarts all.
    let a_pid = sup.which_children()[0].pid().unwrap().clone();
    node.exit(a_pid, Term::Atom(Atom::known("crash"))).unwrap();
    let down = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    sup.handle_mailbox_event(down, &mut node).unwrap();

    // a crashed (1) + b,c terminated-and-restarted (2 starts) + a restarted (1)
    // = 3 initial + 3 restarts.
    assert_eq!(*restart_count.lock().unwrap(), 6);
    let counts = sup.count_children();
    assert_eq!(
        counts.active, 3,
        "all three children alive after group restart"
    );
}

// ---------------------------------------------------------------------------
// try_again_restart (OTP supervisor.erl:1536-1569)
// ---------------------------------------------------------------------------

/// A `start_fn` whose first `fail_until` (re-)start attempts return an error;
/// subsequent attempts subscribe a real child and succeed. The INITIAL start is
/// always allowed to succeed so the supervisor can be populated.
fn flaky_start_fn(fail_window: Arc<Mutex<u32>>) -> StartFn<Node> {
    let calls = Arc::new(Mutex::new(0u32));
    Arc::new(move |node: &mut Node| {
        let mut n = calls.lock().unwrap();
        *n += 1;
        let nth = *n;
        drop(n);
        // First call: initial start, always succeeds.
        if nth == 1 {
            return subscribed_start_fn(node);
        }
        let mut remaining = fail_window.lock().unwrap();
        if *remaining > 0 {
            *remaining -= 1;
            return Err(Box::new(SupervisorHostError::<NodeError>::ChildNotFound {
                id: Atom::known("flaky"),
            }));
        }
        drop(remaining);
        subscribed_start_fn(node)
    })
}

/// A transient start failure does NOT tear the supervisor down: the child
/// enters the `Restarting` state, the supervisor stays responsive, and a
/// subsequent `drive_retries` recovers it (OTP `try_again_restart`).
#[test]
fn start_failure_defers_retry_instead_of_collapsing() {
    let fail_window = Arc::new(Mutex::new(1u32)); // fail the first RESTART once
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 10, 60);

    let spec = ChildSpec {
        id: Atom::known("flaky"),
        start_fn: flaky_start_fn(Arc::clone(&fail_window)),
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

    // Crash the child: the restart attempt fails once. The supervisor must NOT
    // return Err (no collapse); the child enters Restarting.
    node.exit(pid, Term::Atom(Atom::known("crash"))).unwrap();
    let down = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    sup.handle_mailbox_event(down, &mut node)
        .expect("a transient start failure must not collapse the supervisor");

    assert!(
        sup.has_pending_retries(),
        "child must be awaiting a deferred retry"
    );
    let which = sup.which_children();
    assert_eq!(
        which[0].status,
        ChildStatus::Restarting,
        "which_children must report the child as Restarting"
    );

    // The consumer drives the retry; this time the start succeeds.
    sup.drive_retries(&mut node).unwrap();
    assert!(!sup.has_pending_retries(), "retry should have succeeded");
    assert_eq!(sup.count_children().active, 1);
    assert!(matches!(
        sup.which_children()[0].status,
        ChildStatus::Running(_)
    ));
}

/// A child that keeps failing to start eventually trips the intensity limit
/// across repeated `drive_retries` calls, rather than retrying forever.
#[test]
fn repeated_retry_failures_trip_intensity() {
    let fail_window = Arc::new(Mutex::new(100u32)); // effectively always fail
    let mut node = test_node();
    // Allow one restart in the window; the retries past that trip intensity.
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 1, 60);

    let spec = ChildSpec {
        id: Atom::known("flaky"),
        start_fn: flaky_start_fn(Arc::clone(&fail_window)),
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

    node.exit(pid, Term::Atom(Atom::known("crash"))).unwrap();
    let down = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    // First restart attempt (records 1 restart) fails -> Restarting, no error.
    sup.handle_mailbox_event(down, &mut node).unwrap();
    assert!(sup.has_pending_retries());

    // The retry records another restart; with max_restarts=1 the window is
    // already full, so the retry trips the intensity limit.
    let err = sup.drive_retries(&mut node).unwrap_err();
    assert!(
        matches!(err, SupervisorHostError::MaxRestartIntensityExceeded { .. }),
        "repeated start failures must eventually trip intensity, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// auto_shutdown / significant (OTP supervisor.erl:1446-1470, 2207-2210)
// ---------------------------------------------------------------------------

/// A significant child spec: `Transient` (significant cannot be `Permanent`),
/// subscribed so `Node::exit` fires a real DOWN.
fn significant_spec(id: &str) -> ChildSpec<Node> {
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

/// Deliver the supervisor's DOWN for `child_pid` (already monitored).
fn drain_one(
    sup: &mut SupervisorHost<Node>,
    node: &mut Node,
) -> Result<(), SupervisorHostError<NodeError>> {
    let event = sup.mailbox().recv(Duration::from_secs(1)).unwrap().unwrap();
    sup.handle_mailbox_event(event, node)
}

/// `significant: true` with the default `AutoShutdown::Never` is rejected
/// (`supervisor.erl:2207-2208`).
#[test]
fn significant_child_rejected_under_never() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);
    let err = sup
        .start_child(&mut node, significant_spec("sig"))
        .unwrap_err();
    assert!(
        matches!(err, SupervisorHostError::InvalidChildSpec { .. }),
        "significant child under auto_shutdown=never must be rejected, got {err:?}"
    );
}

/// `significant: true` with `restart_type: Permanent` is rejected
/// (`supervisor.erl:2209-2210`).
#[test]
fn significant_permanent_child_rejected() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);
    sup.set_auto_shutdown(AutoShutdown::AnySignificant).unwrap();
    let spec = ChildSpec {
        restart_type: RestartType::Permanent,
        ..significant_spec("sig")
    };
    let err = sup.start_child(&mut node, spec).unwrap_err();
    assert!(
        matches!(err, SupervisorHostError::InvalidChildSpec { .. }),
        "significant permanent child must be rejected, got {err:?}"
    );
}

/// `AutoShutdown::AnySignificant` / `AllSignificant` is invalid on a
/// `SimpleOneForOne` supervisor (`supervisor.erl:2080-2083`).
#[test]
fn auto_shutdown_rejected_for_simple_one_for_one() {
    let mut node = test_node();
    let shared = permanent_spec("dyn_worker");
    let mut sup = with_dynamic_node(&mut node, 5, 60, shared);
    assert!(matches!(
        sup.set_auto_shutdown(AutoShutdown::AnySignificant),
        Err(SupervisorHostError::InvalidChildSpec { .. })
    ));
}

/// `AutoShutdown::Never` (default): a significant-flagged-but-rejected child
/// cannot exist, and a plain child exiting never triggers a shutdown.
#[test]
fn never_policy_does_not_trigger_shutdown() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);
    let spec = ChildSpec {
        id: Atom::known("plain"),
        start_fn: Arc::new(subscribed_start_fn),
        restart_type: RestartType::Transient,
        shutdown: Shutdown::Timeout(5_000),
        child_type: ChildType::Worker,
        modules: test_modules(),
        significant: false,
    };
    let pid = sup
        .start_child(&mut node, spec)
        .unwrap()
        .expect("start succeeded");
    node.terminate_local(&pid); // child completes normally (fires DOWN(normal))
    drain_one(&mut sup, &mut node).expect("never policy must not auto-shut-down");
}

/// `AutoShutdown::AnySignificant`: the supervisor shuts down when a significant
/// child terminates without restart (here a transient child exiting `normal`).
#[test]
fn any_significant_triggers_on_first_significant_down() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);
    sup.set_auto_shutdown(AutoShutdown::AnySignificant).unwrap();

    // One non-significant and one significant child.
    sup.start_child(
        &mut node,
        ChildSpec {
            significant: false,
            ..significant_spec("plain")
        },
    )
    .unwrap();
    let sig_pid = sup
        .start_child(&mut node, significant_spec("sig"))
        .unwrap()
        .expect("start succeeded");

    // Significant child completes normally (transient -> not restarted).
    node.terminate_local(&sig_pid);
    let err = drain_one(&mut sup, &mut node).unwrap_err();
    assert!(
        matches!(err, SupervisorHostError::AutoShutdownTriggered),
        "any_significant must shut down on the significant child's down, got {err:?}"
    );
}

/// `AutoShutdown::AllSignificant`: shutdown only when the LAST significant
/// child terminates. The first significant down (with another still alive) does
/// NOT trigger; the second (last) does.
#[test]
fn all_significant_triggers_only_on_last_significant_down() {
    let mut node = test_node();
    let mut sup = with_node(&mut node, RestartStrategy::OneForOne, 5, 60);
    sup.set_auto_shutdown(AutoShutdown::AllSignificant).unwrap();

    let sig_a = sup
        .start_child(&mut node, significant_spec("sig_a"))
        .unwrap()
        .expect("start succeeded");
    let sig_b = sup
        .start_child(&mut node, significant_spec("sig_b"))
        .unwrap()
        .expect("start succeeded");

    // First significant down: sig_b is still alive, so NO shutdown.
    node.terminate_local(&sig_a);
    drain_one(&mut sup, &mut node)
        .expect("all_significant must not shut down while a significant child is alive");

    // Last significant down: triggers shutdown.
    node.terminate_local(&sig_b);
    let err = drain_one(&mut sup, &mut node).unwrap_err();
    assert!(
        matches!(err, SupervisorHostError::AutoShutdownTriggered),
        "all_significant must shut down on the last significant child's down, got {err:?}"
    );
}
