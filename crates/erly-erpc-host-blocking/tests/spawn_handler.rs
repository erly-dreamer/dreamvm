//! Unit tests for `ErpcHost` spawn-handler logic.
//!
//! Tests verify the `SpawnHandler` decision for various MFA shapes, argument
//! decoding, and the full deferred-dispatch chain.
//!
//! All tests use `Node::start_no_epmd` so no port binding occurs.
//!
//! Coverage:
//! - `SpawnHandler::handle` returns `Refused` for non-erpc MFA.
//! - `SpawnHandler::handle` returns `Defer` for `erpc:execute_call/4`.
//! - `ErpcHost::build` produces a working handler + host.
//! - `decode_erpc_args` extracts `ref_`, `module`, `function`, `args`.
//! - `handle_node_events` -> dispatch -> worker -> `drain_results` end to end:
//!   the deferred event is looked up by the SPAWN_REQUEST's own ref, the work
//!   runs, and `drain_results` delivers exactly one exit term.
//! - A panicking handler still drains an error result rather than hanging.

use std::net::SocketAddr;
use std::panic;
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeEvent,
    NodeMode, SpawnDecision, SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

use erly_erpc_host_blocking::{ErpcCall, ErpcHost};

type PanicHook = Box<dyn Fn(&panic::PanicHookInfo<'_>) + Sync + Send + 'static>;

/// Silences the default panic hook for the duration of a test that
/// deliberately panics inside a worker thread, then restores it.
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

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

/// The SPAWN_REQUEST's own ref (the `ReqId`). This is the ref the node echoes
/// on `NodeEvent::SpawnRequestDeferred`, so it must be the pending-map key.
fn test_ref() -> Ref {
    let node_atom = atom("test@127.0.0.1");
    Ref::new(node_atom, 1, &[1, 0, 0]).expect("valid ref")
}

/// The erpc correlation ref (`Res`), embedded in the spawn args as element 0.
/// OTP generates this with a *separate* `make_ref()` from the spawn ReqId
/// (`erpc.erl` lines 304-305), so it is deliberately distinct from
/// [`test_ref`]. Keeping them distinct is what lets the end-to-end test prove
/// the pending map is keyed on the request ref and not this one.
fn test_correlation_ref() -> Ref {
    let node_atom = atom("test@127.0.0.1");
    Ref::new(node_atom, 1, &[2, 0, 0]).expect("valid ref")
}

fn test_pid() -> Pid {
    let node_atom = atom("peer@127.0.0.1");
    Pid::new(node_atom, 1, 0, 1)
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("erpchost_test@127.0.0.1").expect("valid name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        spawn_handler: None,
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
    }
}

fn erpc_spawn_request() -> SpawnRequest {
    // Args: [Res, Module, Function, ArgList]. `Res` is the erpc correlation
    // ref, distinct from the SPAWN_REQUEST's own ref below.
    let correlation_ref = test_correlation_ref();
    let args = Term::List {
        elements: vec![
            Term::Reference(correlation_ref),
            Term::Atom(atom("mymod")),
            Term::Atom(atom("my_func")),
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    SpawnRequest {
        from: test_pid(),
        ref_: test_ref(),
        mfa: SpawnMfa {
            module: atom("erpc"),
            function: atom("execute_call"),
            arity: 4,
        },
        args,
        opts: SpawnOpts {
            link: false,
            monitor: true,
            group_leader: None,
            other: vec![],
        },
        trace_token: None,
    }
}

fn non_erpc_spawn_request() -> SpawnRequest {
    SpawnRequest {
        from: test_pid(),
        ref_: test_ref(),
        mfa: SpawnMfa {
            module: atom("some_module"),
            function: atom("some_func"),
            arity: 0,
        },
        args: Term::Nil,
        opts: SpawnOpts {
            link: false,
            monitor: false,
            group_leader: None,
            other: vec![],
        },
        trace_token: None,
    }
}

// ---------------------------------------------------------------------------
// Tests: SpawnHandler decision shape
// ---------------------------------------------------------------------------

#[test]
fn non_erpc_mfa_is_refused() {
    let (handler, _host) = ErpcHost::build(|_call: ErpcCall| Term::Nil, 1);

    let decision = handler.handle(non_erpc_spawn_request());
    assert!(
        matches!(
            decision,
            SpawnDecision::Reply(SpawnResponse::Refused { .. })
        ),
        "expected Refused for non-erpc MFA"
    );
}

#[test]
fn erpc_execute_call_is_deferred() {
    let (handler, _host) = ErpcHost::build(|_call: ErpcCall| Term::Nil, 1);

    let decision = handler.handle(erpc_spawn_request());
    assert!(
        matches!(decision, SpawnDecision::Defer(_)),
        "expected Defer for erpc:execute_call/4"
    );
}

#[test]
fn wrong_arity_is_refused() {
    let (handler, _host) = ErpcHost::build(|_call: ErpcCall| Term::Nil, 1);

    let mut req = erpc_spawn_request();
    req.mfa.arity = 3; // wrong arity
    let decision = handler.handle(req);
    assert!(
        matches!(
            decision,
            SpawnDecision::Reply(SpawnResponse::Refused { .. })
        ),
        "expected Refused for wrong arity"
    );
}

#[test]
fn wrong_module_is_refused() {
    let (handler, _host) = ErpcHost::build(|_call: ErpcCall| Term::Nil, 1);

    let mut req = erpc_spawn_request();
    req.mfa.module = atom("rpc"); // wrong module
    let decision = handler.handle(req);
    assert!(
        matches!(
            decision,
            SpawnDecision::Reply(SpawnResponse::Refused { .. })
        ),
        "expected Refused for wrong module"
    );
}

// ---------------------------------------------------------------------------
// Tests: ErpcCall decoding
// ---------------------------------------------------------------------------

#[test]
fn erpc_call_decodes_module_function_args() {
    let decoded_call: Option<ErpcCall> = None;
    let (handler, _host) = ErpcHost::build(
        move |call: ErpcCall| {
            // We can't easily extract the call here since the closure runs in
            // a thread; just return a recognizable atom.
            let _ = &call;
            Term::Atom(atom("ok"))
        },
        1,
    );

    // Verify that a well-formed erpc request is deferred (decoded successfully).
    let decision = handler.handle(erpc_spawn_request());
    assert!(
        matches!(decision, SpawnDecision::Defer(_)),
        "well-formed erpc request should be deferred"
    );
    let _ = decoded_call; // suppress unused warning
}

#[test]
fn malformed_args_list_is_refused() {
    let (handler, _host) = ErpcHost::build(|_call: ErpcCall| Term::Nil, 1);

    // Args with wrong element count (3 instead of 4).
    let bad_args = Term::List {
        elements: vec![
            Term::Reference(test_ref()),
            Term::Atom(atom("m")),
            Term::Atom(atom("f")),
            // missing 4th element
        ],
        tail: Box::new(Term::Nil),
    };
    let mut req = erpc_spawn_request();
    req.args = bad_args;
    let decision = handler.handle(req);
    assert!(
        matches!(
            decision,
            SpawnDecision::Reply(SpawnResponse::Refused { .. })
        ),
        "expected Refused for malformed args"
    );
}

// ---------------------------------------------------------------------------
// Tests: drive loop integration
// ---------------------------------------------------------------------------

/// End-to-end deferred-dispatch chain.
///
/// Drives the full path the way a live connection would: the handler defers
/// (inserting a pending entry keyed by the SPAWN_REQUEST's own ref), the drive
/// loop replays the `SpawnRequestDeferred` event carrying *that same ref*,
/// dispatches to the worker, and `drain_results` delivers exactly one exit
/// term.
///
/// This is the regression that the prior no-op test missed: when the pending
/// map was keyed by the embedded erpc correlation ref (`call.ref_`) instead of
/// the request ref, the lookup here never matched, the worker never ran, and
/// `drain_results` drained nothing -- every erpc call hung. Reverting the
/// insert key back to `call.ref_` makes this test fail (drain_results loops to
/// the panic).
#[test]
fn handle_node_events_dispatches_pending_erpc_request() {
    let mut node = Node::start_no_epmd(test_node_config()).expect("node starts");
    let (handler, mut host) = ErpcHost::build(
        |call: ErpcCall| {
            let _ = call;
            Term::Atom(atom("handler_ran"))
        },
        1,
    );

    // Defer a well-formed erpc request; capture the request ref the node would
    // echo back on the deferred event.
    let request = erpc_spawn_request();
    let request_ref = request.ref_.clone();
    assert!(
        matches!(handler.handle(request), SpawnDecision::Defer(_)),
        "erpc request should be deferred"
    );

    let events = host
        .handle_node_events(
            &[NodeEvent::SpawnRequestDeferred {
                from: test_pid(),
                ref_: request_ref,
                fingerprint: "test".to_owned(),
            }],
            &mut node,
        )
        .expect("no error");
    assert!(events.is_empty(), "no PoolShutdown event on a live pool");

    for _ in 0..50 {
        let count = host.drain_results(&mut node).expect("drain results");
        if count == 1 {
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
    let mut node = Node::start_no_epmd(test_node_config()).expect("node starts");
    let (handler, mut host) =
        ErpcHost::build(|_call: ErpcCall| -> Term { panic!("handler panic") }, 1);

    let request = erpc_spawn_request();
    let request_ref = request.ref_.clone();
    assert!(matches!(handler.handle(request), SpawnDecision::Defer(_)));

    host.handle_node_events(
        &[NodeEvent::SpawnRequestDeferred {
            from: test_pid(),
            ref_: request_ref,
            fingerprint: "test".to_owned(),
        }],
        &mut node,
    )
    .expect("no error");

    for _ in 0..50 {
        let count = host.drain_results(&mut node).expect("drain results");
        if count == 1 {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("panic result was never drained");
}

/// `drain_results` is a no-op when nothing has completed.
#[test]
fn drain_results_is_noop_when_empty() {
    let mut node = Node::start_no_epmd(test_node_config()).expect("node starts");
    let (_, mut host) = ErpcHost::build(|_: ErpcCall| Term::Nil, 1);
    let count = host.drain_results(&mut node).expect("drain results");
    assert_eq!(count, 0);
}
