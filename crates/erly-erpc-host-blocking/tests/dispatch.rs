//! Unit tests for `ErpcHost` event-driven dispatch (ADR 0034 event model).
//!
//! The host reacts to `SubstrateEvent::SpawnRequest` events: a non-erpc MFA (or
//! malformed args) is refused; an `erpc:execute_call/4` request is accepted,
//! dispatched to the worker pool, and its result delivered via `drain_results`.
//! Most tests drive the generic `handle_event` over the foreign `StubSubstrate`
//! (which records each `reply_spawn_request`); one drives the concrete
//! `handle_node_events` bridge over a real `Node`.
//!
//! Coverage:
//! - non-erpc MFA / wrong arity / wrong module / malformed args -> Refused.
//! - `erpc:execute_call/4` -> Accepted + worker dispatch + drained result.
//! - a panicking handler still drains an error result rather than hanging.
//! - `handle_node_events` bridges a `NodeEvent::SpawnRequest` to the host.
//! - `drain_results` is a no-op when nothing has completed.

use std::net::SocketAddr;
use std::panic;
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeEvent, NodeMode,
};
use erly_node_substrate::{SpawnMfa, SpawnOpts, SpawnRequest, SubstrateEvent};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, NodeName, Pid, Ref};

use erly_erpc_host_blocking::{ErpcCall, ErpcHost, ErpcOutcome};

type PanicHook = Box<dyn Fn(&panic::PanicHookInfo<'_>) + Sync + Send + 'static>;

struct ConversionObserved(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl From<ConversionObserved> for ErpcOutcome {
    fn from(value: ConversionObserved) -> Self {
        value.0.store(true, std::sync::atomic::Ordering::SeqCst);
        Self::Return(Term::Nil)
    }
}

/// Silences the default panic hook for the duration of a test that deliberately
/// panics inside a worker thread, then restores it.
struct SilentPanicHook {
    previous: Option<PanicHook>,
}

impl SilentPanicHook {
    fn install() -> Self {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(|_| {}));
        Self {
            previous: Some(previous),
        }
    }
}

impl Drop for SilentPanicHook {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            panic::set_hook(previous);
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The SPAWN_REQUEST's own ref (the `ReqId`) -- the key the host replies by.
fn test_ref() -> Ref {
    Ref::new(Atom::known("test@127.0.0.1"), 1, &[1, 0, 0]).expect("valid ref")
}

/// The erpc correlation ref (`Res`), embedded in the spawn args as element 0.
/// OTP generates this with a *separate* `make_ref()` from the spawn ReqId
/// (`erpc.erl` lines 304-305), so it is deliberately distinct from [`test_ref`].
fn test_correlation_ref() -> Ref {
    Ref::new(Atom::known("test@127.0.0.1"), 1, &[2, 0, 0]).expect("valid ref")
}

fn test_pid() -> Pid {
    Pid::new(Atom::known("peer@127.0.0.1"), 1, 0, 1)
}

fn erpc_spawn_request() -> SpawnRequest {
    // Args: [Res, Module, Function, ArgList].
    let args = Term::List {
        elements: vec![
            Term::Reference(test_correlation_ref()),
            Term::Atom(Atom::known("mymod")),
            Term::Atom(Atom::known("my_func")),
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    SpawnRequest {
        from: test_pid(),
        ref_: test_ref(),
        group_leader: test_pid(),
        mfa: SpawnMfa {
            module: Atom::known("erpc"),
            function: Atom::known("execute_call"),
            arity: 4,
        },
        args,
        opts: SpawnOpts {
            link: false,
            monitor: true,
            ..SpawnOpts::default()
        },
        trace_token: None,
    }
}

fn cast_spawn_request() -> SpawnRequest {
    // Cast args: [Module, Function, ArgList] -- no correlation Ref.
    let args = Term::List {
        elements: vec![
            Term::Atom(Atom::known("castmod")),
            Term::Atom(Atom::known("cast_func")),
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    SpawnRequest {
        from: test_pid(),
        ref_: test_ref(),
        group_leader: test_pid(),
        mfa: SpawnMfa {
            module: Atom::known("erpc"),
            function: Atom::known("execute_cast"),
            arity: 3,
        },
        args,
        // erpc:cast/4 spawns with `[{reply, no}]` and no monitor.
        opts: SpawnOpts {
            link: false,
            monitor: false,
            reply: Some(Atom::known("no")),
            ..SpawnOpts::default()
        },
        trace_token: None,
    }
}

fn non_erpc_spawn_request() -> SpawnRequest {
    SpawnRequest {
        from: test_pid(),
        ref_: test_ref(),
        group_leader: test_pid(),
        mfa: SpawnMfa {
            module: Atom::known("some_module"),
            function: Atom::known("some_func"),
            arity: 0,
        },
        args: Term::Nil,
        opts: SpawnOpts {
            link: false,
            monitor: false,
            ..SpawnOpts::default()
        },
        trace_token: None,
    }
}

/// Run one SpawnRequest through the host over a fresh stub and return whether the
/// recorded reply for `test_ref()` was Accepted (`Some(true)`), Refused
/// (`Some(false)`), or absent (`None`).
fn reply_for(request: SpawnRequest) -> Option<bool> {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_call: ErpcCall| Term::Atom(Atom::known("ok")), 1);
    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(request),
        },
    )
    .expect("handle_event");
    stub.ops().into_iter().find_map(|op| match op {
        StubSubstrateOp::SpawnReply {
            request_ref,
            accepted,
            ..
        } if request_ref == test_ref() => Some(accepted),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Tests: accept / refuse decision
// ---------------------------------------------------------------------------

#[test]
fn non_erpc_mfa_is_refused() {
    assert_eq!(reply_for(non_erpc_spawn_request()), Some(false));
}

#[test]
fn erpc_execute_call_is_accepted() {
    assert_eq!(reply_for(erpc_spawn_request()), Some(true));
}

/// The host threads `request.from` into `reply_spawn_request` as the requester
/// (OTP `DOP_SPAWN_REPLY` `To`). A stash-free substrate cannot recover `To` from
/// the request ref alone, so without this routing the requester's
/// `receive {spawn_reply, Ref, ...}` would hang. Pins that the recorded reply's
/// requester is exactly the original `SpawnRequest::from`.
#[test]
fn reply_routes_to_request_from_as_requester() {
    let request = erpc_spawn_request();
    let expected_requester = request.from.clone();

    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_call: ErpcCall| Term::Atom(Atom::known("ok")), 1);
    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(request),
        },
    )
    .expect("handle_event");

    let routed = stub.ops().into_iter().find_map(|op| match op {
        StubSubstrateOp::SpawnReply {
            request_ref,
            requester,
            ..
        } if request_ref == test_ref() => Some(requester),
        _ => None,
    });
    assert_eq!(
        routed.as_ref(),
        Some(&expected_requester),
        "reply_spawn_request must be routed to request.from (the OTP DOP_SPAWN_REPLY To)"
    );
}

#[test]
fn wrong_arity_is_refused() {
    let mut req = erpc_spawn_request();
    req.mfa.arity = 3;
    assert_eq!(reply_for(req), Some(false));
}

#[test]
fn wrong_module_is_refused() {
    let mut req = erpc_spawn_request();
    req.mfa.module = Atom::known("rpc");
    assert_eq!(reply_for(req), Some(false));
}

#[test]
fn malformed_args_list_is_refused() {
    let mut req = erpc_spawn_request();
    // Wrong element count (3 instead of 4).
    req.args = Term::List {
        elements: vec![
            Term::Reference(test_ref()),
            Term::Atom(Atom::known("m")),
            Term::Atom(Atom::known("f")),
        ],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(reply_for(req), Some(false));
}

// ---------------------------------------------------------------------------
// Tests: end-to-end dispatch + drain
// ---------------------------------------------------------------------------

/// An accepted erpc request dispatches to the worker pool and `drain_results`
/// delivers exactly one exit term, over the foreign substrate.
#[test]
fn erpc_request_dispatches_and_drains() {
    let arg_owners = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler_arg_owners = std::sync::Arc::clone(&arg_owners);
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(
        move |call: ErpcCall| {
            handler_arg_owners.store(
                std::sync::Arc::strong_count(&call.args),
                std::sync::atomic::Ordering::SeqCst,
            );
            Term::Atom(Atom::known("handler_ran"))
        },
        1,
    );

    let events = host
        .handle_event(
            &mut stub,
            SubstrateEvent::SpawnRequest {
                request: Box::new(erpc_spawn_request()),
            },
        )
        .expect("handle_event");
    assert!(events.is_empty(), "no PoolShutdown on a live pool");
    assert_eq!(reply_for_in(&stub), Some(true), "the request was accepted");

    for _ in 0..50 {
        let count = host.drain_results(&mut stub).expect("drain");
        if count == 1 {
            assert_eq!(
                arg_owners.load(std::sync::atomic::Ordering::SeqCst),
                2,
                "a call shares args only between the host error context and handler"
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("erpc result was never drained -- dispatch chain did not complete");
}

/// A handler that panics must still produce a drained error result rather than
/// leaving the caller hanging.
#[test]
fn panicking_handler_still_drains_error_result() {
    let _hook = SilentPanicHook::install();
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_call: ErpcCall| -> Term { panic!("handler panic") }, 1);

    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(erpc_spawn_request()),
        },
    )
    .expect("handle_event");

    for _ in 0..50 {
        let count = host.drain_results(&mut stub).expect("drain");
        if count == 1 {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("panic result was never drained");
}

/// The concrete `handle_node_events` bridge maps a `NodeEvent::SpawnRequest`
/// into the host over a real `Node` (the blocking driver path).
#[test]
fn handle_node_events_bridges_node_event() {
    let mut node = Node::start_no_epmd(test_node_config()).expect("node starts");
    let mut host = ErpcHost::build(|_call: ErpcCall| Term::Atom(Atom::known("ok")), 1);

    let events = host
        .handle_node_events(
            vec![NodeEvent::SpawnRequest {
                request: Box::new(erpc_spawn_request()),
            }],
            &mut node,
        )
        .expect("handle_node_events");
    assert!(events.is_empty(), "no PoolShutdown on a live pool");

    for _ in 0..50 {
        let count = host.drain_results(&mut node).expect("drain");
        if count == 1 {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("erpc result was never drained via the Node bridge");
}

/// A `cast` request sends no `SPAWN_REPLY` and delivers no exit result: the
/// handler runs fire-and-forget (`erpc.erl::cast/4` lines 1243-1251).
#[test]
fn cast_request_produces_no_reply_and_no_exit() {
    let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ran_handler = std::sync::Arc::clone(&ran);
    let converted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let converted_handler = std::sync::Arc::clone(&converted);
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(
        move |call: ErpcCall| {
            assert_eq!(
                std::sync::Arc::strong_count(&call.args),
                1,
                "a fire-and-forget cast moves its args into the handler"
            );
            ran_handler.store(true, std::sync::atomic::Ordering::SeqCst);
            ConversionObserved(std::sync::Arc::clone(&converted_handler))
        },
        1,
    );

    let events = host
        .handle_event(
            &mut stub,
            SubstrateEvent::SpawnRequest {
                request: Box::new(cast_spawn_request()),
            },
        )
        .expect("handle_event");
    assert!(events.is_empty(), "no PoolShutdown on a live pool");
    assert_eq!(
        reply_for_in(&stub),
        None,
        "a cast must not produce a SPAWN_REPLY"
    );

    // Give the worker time to run the handler and discard its converted
    // outcome, then confirm nothing was ever enqueued for exit delivery.
    for _ in 0..25 {
        if converted.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(ran.load(std::sync::atomic::Ordering::SeqCst), "handler ran");
    assert!(
        converted.load(std::sync::atomic::Ordering::SeqCst),
        "cast handler results still run their Into<ErpcOutcome> conversion"
    );
    assert_eq!(
        host.drain_results(&mut stub).expect("drain"),
        0,
        "a cast delivers no exit result"
    );
}

/// A handler that returns an explicit non-`return` [`ErpcOutcome`] still
/// dispatches and drains exactly one result (the `throw` exit shape).
#[test]
fn throw_outcome_dispatches_and_drains() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(
        |_call: ErpcCall| ErpcOutcome::Throw(Term::Atom(Atom::known("boom"))),
        1,
    );

    host.handle_event(
        &mut stub,
        SubstrateEvent::SpawnRequest {
            request: Box::new(erpc_spawn_request()),
        },
    )
    .expect("handle_event");
    assert_eq!(reply_for_in(&stub), Some(true), "the call was accepted");

    for _ in 0..50 {
        if host.drain_results(&mut stub).expect("drain") == 1 {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("throw-outcome result was never drained");
}

/// `drain_results` is a no-op when nothing has completed.
#[test]
fn drain_results_is_noop_when_empty() {
    let mut stub = StubSubstrate::new("erpchost@stub");
    let mut host = ErpcHost::build(|_: ErpcCall| Term::Nil, 1);
    assert_eq!(host.drain_results(&mut stub).expect("drain"), 0);
}

// ---------------------------------------------------------------------------
// Local helpers needing access to a borrowed stub
// ---------------------------------------------------------------------------

fn reply_for_in(stub: &StubSubstrate) -> Option<bool> {
    stub.ops().into_iter().find_map(|op| match op {
        StubSubstrateOp::SpawnReply {
            request_ref,
            accepted,
            ..
        } if request_ref == test_ref() => Some(accepted),
        _ => None,
    })
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("erpchost_test@127.0.0.1").expect("valid name"),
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
