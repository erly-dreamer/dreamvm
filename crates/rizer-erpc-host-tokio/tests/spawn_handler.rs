//! Unit tests for `ErpcHost` (tokio) spawn-handler logic.
//!
//! At v0.1 (Mode A), `rizer-node-tokio` is initiator-only; inbound
//! `SPAWN_REQUEST` messages do not arrive. Tests verify the handler's
//! decision logic for MFA filtering and arg decoding using constructed inputs.
//!
//! Coverage:
//! - `SpawnHandler::handle` returns `Refused` for non-erpc MFA.
//! - `SpawnHandler::handle` for erpc:execute_call/4 returns `Refused` at v0.1
//!   (Mode A stub; real Defer lands when Mode B/C is implemented).
//! - `ErpcHost::build` produces a working handler + host.

use std::net::SocketAddr;
use std::time::Duration;

use rizer_etf::Term;
use rizer_node_tokio::{
    MailboxOverflowPolicy, Node, NodeConfig, NodeMode, SpawnDecision, SpawnMfa, SpawnOpts,
    SpawnRequest, SpawnResponse,
};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

use rizer_erpc_host_tokio::{ErpcCall, ErpcHost};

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
fn erpc_execute_call_is_refused_until_mode_b_lands() {
    // At v0.1 Mode A, the handler stubs Refused (no inbound connections anyway).
    // Gated on the async acceptor-path handshake bug in `rizer-erldist-tokio`;
    // once that lands, Mode B/C enables real `Defer(handle)` dispatch here.
    let (handler, _host) = ErpcHost::build(|_call: ErpcCall| async { Term::Nil });
    let decision = handler.handle(erpc_spawn_request());
    assert!(
        matches!(
            decision,
            SpawnDecision::Reply(SpawnResponse::Refused { .. })
        ),
        "Mode A handler should return Refused (no Defer without inbound connections)"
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
async fn handle_node_events_is_noop_until_mode_b_lands() {
    let node = Node::new(test_node_config()).expect("node builds");
    let (_, mut host) = ErpcHost::build(|_: ErpcCall| async { Term::Nil });
    let events = host.handle_node_events(&[], &node).await.expect("no error");
    assert!(events.is_empty());
}

#[tokio::test]
async fn drain_results_is_noop_until_mode_b_lands() {
    let node = Node::new(test_node_config()).expect("node builds");
    let (_, mut host) = ErpcHost::build(|_: ErpcCall| async { Term::Nil });
    let count = host.drain_results(&node).await.expect("no error");
    assert_eq!(count, 0);
}
