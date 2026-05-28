//! Unit tests for `ErpcHost` (tokio) spawn-handler logic.
//!
//! Tests verify the handler's decision logic for MFA filtering and arg
//! decoding using constructed inputs.
//!
//! Coverage:
//! - `SpawnHandler::handle` returns `Refused` for non-erpc MFA.
//! - `SpawnHandler::handle` for erpc:execute_call/4 returns `Defer`.
//! - `ErpcHost::build` produces a working handler + host.

use std::net::SocketAddr;
use std::panic;
use std::time::Duration;

use erly_etf::Term;
use erly_node_tokio::{
    MailboxOverflowPolicy, Node, NodeConfig, NodeEvent, NodeMode, SpawnDecision, SpawnMfa,
    SpawnOpts, SpawnRequest, SpawnResponse,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

use erly_erpc_host_tokio::{ErpcCall, ErpcHost};

static PANIC_HOOK_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

type PanicHook = Box<dyn Fn(&panic::PanicHookInfo<'_>) + Sync + Send + 'static>;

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

fn test_ref() -> Ref {
    let node_atom = atom("test@127.0.0.1");
    Ref::new(node_atom, 1, &[1, 0, 0]).expect("valid ref")
}

fn test_pid() -> Pid {
    let node_atom = atom("peer@127.0.0.1");
    Pid::new(node_atom, 1, 0, 1)
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("erpchost_tokio_test@127.0.0.1").expect("valid name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        spawn_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
    }
}

fn erpc_spawn_request() -> SpawnRequest {
    let correlation_ref = test_ref();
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
            priority: None,
            max_heap_size: None,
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
            priority: None,
            max_heap_size: None,
            other: vec![],
        },
        trace_token: None,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn non_erpc_mfa_is_refused() {
    let (handler, _host) = ErpcHost::build(|_call: ErpcCall| async { Term::Nil });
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
    let (handler, _host) = ErpcHost::build(|_call: ErpcCall| async { Term::Nil });
    let decision = handler.handle(erpc_spawn_request());
    assert!(
        matches!(decision, SpawnDecision::Defer(_)),
        "expected Defer for erpc execute_call"
    );
}

#[test]
fn wrong_arity_is_refused() {
    let (handler, _host) = ErpcHost::build(|_call: ErpcCall| async { Term::Nil });
    let mut req = erpc_spawn_request();
    req.mfa.arity = 3;
    let decision = handler.handle(req);
    assert!(
        matches!(
            decision,
            SpawnDecision::Reply(SpawnResponse::Refused { .. })
        ),
        "expected Refused for wrong arity"
    );
}

#[tokio::test]
async fn handle_node_events_dispatches_pending_erpc_request() {
    let node = Node::new(test_node_config()).expect("node builds");
    let (handler, mut host) = ErpcHost::build(|call: ErpcCall| async move {
        let _ = call;
        Term::Atom(atom("handler_ran"))
    });
    let request = erpc_spawn_request();
    let request_ref = request.ref_.clone();
    assert!(matches!(handler.handle(request), SpawnDecision::Defer(_)));

    let events = host
        .handle_node_events(
            &[NodeEvent::SpawnRequestDeferred {
                from: test_pid(),
                ref_: request_ref,
                fingerprint: "test".to_owned(),
            }],
            &node,
        )
        .await
        .expect("no error");
    assert!(events.is_empty());

    for _ in 0..50 {
        let count = host.drain_results(&node).await.expect("drain results");
        if count == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("erpc result was not drained");
}

#[tokio::test]
async fn panicking_handler_still_drains_error_result() {
    let _panic_hook_lock = PANIC_HOOK_LOCK.lock().await;
    let _panic_hook = SilentPanicHook::install();
    let node = Node::new(test_node_config()).expect("node builds");
    let (handler, mut host) = ErpcHost::build(|_call: ErpcCall| async move {
        panic!("handler panic");
    });
    let request = erpc_spawn_request();
    let request_ref = request.ref_.clone();
    assert!(matches!(handler.handle(request), SpawnDecision::Defer(_)));

    host.handle_node_events(
        &[NodeEvent::SpawnRequestDeferred {
            from: test_pid(),
            ref_: request_ref,
            fingerprint: "test".to_owned(),
        }],
        &node,
    )
    .await
    .expect("no error");

    for _ in 0..50 {
        let count = host.drain_results(&node).await.expect("drain results");
        if count == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("panic result was not drained");
}

#[tokio::test]
async fn panicking_handler_closure_still_drains_error_result() {
    let _panic_hook_lock = PANIC_HOOK_LOCK.lock().await;
    let _panic_hook = SilentPanicHook::install();
    let node = Node::new(test_node_config()).expect("node builds");
    let (handler, mut host) = ErpcHost::build(|_call: ErpcCall| {
        panic!("handler construction panic");
        #[allow(unreachable_code)]
        std::future::ready(Term::Nil)
    });
    let request = erpc_spawn_request();
    let request_ref = request.ref_.clone();
    assert!(matches!(handler.handle(request), SpawnDecision::Defer(_)));

    host.handle_node_events(
        &[NodeEvent::SpawnRequestDeferred {
            from: test_pid(),
            ref_: request_ref,
            fingerprint: "test".to_owned(),
        }],
        &node,
    )
    .await
    .expect("no error");

    for _ in 0..50 {
        let count = host.drain_results(&node).await.expect("drain results");
        if count == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("panic result was not drained");
}

#[tokio::test]
async fn drain_results_is_noop_when_empty() {
    let node = Node::new(test_node_config()).expect("node builds");
    let (_, mut host) = ErpcHost::build(|_: ErpcCall| async { Term::Nil });
    let count = host.drain_results(&node).await.expect("no error");
    assert_eq!(count, 0);
}
