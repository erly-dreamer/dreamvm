//! Integration tests for the `erly-code-host-tokio` bridge.
//!
//! Tests verify the thin tokio-runtime bridge: that `CodeHost` wires up
//! correctly against a real `erly-node-tokio` `Node`, that `with_substrate`
//! works via the `NodeSubstrateGuard`, and that `handle_mailbox_event`
//! dispatches the tokio-specific `MailboxEvent` types correctly.
//!
//! Unit-level dispatch tests (against `StubSubstrate`, node-agnostic) live in
//! `erly-code-host-core/tests/dispatch.rs`.
//!
//! Coverage:
//! - `with_substrate` registers `code_server` on a real tokio node.
//! - `with_substrate` returns `Substrate` error when called twice.
//! - `get_object_code` returns `{Module, Binary, Filename}` for a known module.
//! - `get_object_code` returns `error` for an unknown module.
//! - `is_loaded` returns `{file, Filename}` for a known module.
//! - `is_loaded` returns `false` for an unknown module.
//! - `handle_mailbox_event` dispatches `{code_call, Pid, {get_object_code, Mod}}`.
//! - `handle_mailbox_event` silently ignores unrecognised messages.
//! - `handle_mailbox_event` sends no reply for unrecognised `{code_call, Pid, Req}`.
//! - `handle_mailbox_event` sends no reply for `is_loaded` over code_call
//!   (OTP does not serve it over that protocol).
//! - Empty table returns `error` / `false` for any query.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use erly_etf::Term;
use erly_node_tokio::{
    MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig, NodeMode,
};
use erly_symbols::{Atom, NodeName};

use erly_code_host_tokio::{CodeHost, CodeHostError, ModuleEntry, handle_mailbox_event};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("codehost_tokio_test@127.0.0.1").expect("valid name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    }
}

fn test_node() -> Node {
    Node::new(test_node_config()).expect("node builds")
}

fn beam_bytes() -> Vec<u8> {
    b"FOR1\x00\x00\x00\x00BEAM".to_vec()
}

fn test_module() -> ModuleEntry {
    ModuleEntry {
        module: Atom::known("mymod"),
        object_code: beam_bytes(),
        source_path: PathBuf::from("/usr/lib/erlang/mymod.beam"),
    }
}

// ---------------------------------------------------------------------------
// Tests: construction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn with_substrate_registers_code_server_name() {
    let node = test_node();
    let _host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![test_module()]).expect("creates ok")
    };
    let names = node.registered_names().await;
    assert!(
        names.iter().any(|n| n.as_str() == "code_server"),
        "expected code_server registered; got {:?}",
        names
    );
}

#[tokio::test]
async fn with_substrate_returns_error_if_called_twice() {
    let node = test_node();
    let _h1 = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![]).expect("first ok")
    };
    let result = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![])
    };
    assert!(
        matches!(result, Err(CodeHostError::Substrate(_))),
        "expected Substrate error for duplicate name; got {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// Tests: get_object_code
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_object_code_known_module_returns_tuple() {
    let node = test_node();
    let host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![test_module()]).expect("creates ok")
    };

    let result = host.get_object_code(&Atom::known("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 3 => {
            assert_eq!(fields[0], Term::Atom(Atom::known("mymod")));
            assert!(matches!(fields[1], Term::Binary(_)));
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

#[tokio::test]
async fn get_object_code_unknown_module_returns_error() {
    let node = test_node();
    let host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![test_module()]).expect("creates ok")
    };
    assert_eq!(
        host.get_object_code(&Atom::known("unknown")),
        Term::Atom(Atom::known("error"))
    );
}

// ---------------------------------------------------------------------------
// Tests: is_loaded
// ---------------------------------------------------------------------------

#[tokio::test]
async fn is_loaded_known_module_returns_file_tuple() {
    let node = test_node();
    let host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![test_module()]).expect("creates ok")
    };

    let result = host.is_loaded(&Atom::known("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 2 => {
            assert_eq!(fields[0], Term::Atom(Atom::known("file")));
        }
        other => panic!("expected 2-tuple {{file, Filename}}, got {other:?}"),
    }
}

#[tokio::test]
async fn is_loaded_unknown_returns_false() {
    let node = test_node();
    let host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![test_module()]).expect("creates ok")
    };
    assert_eq!(
        host.is_loaded(&Atom::known("missing")),
        Term::Atom(Atom::known("false"))
    );
}

// ---------------------------------------------------------------------------
// Tests: handle_mailbox_event
// ---------------------------------------------------------------------------

#[tokio::test]
async fn handle_mailbox_event_get_object_code_dispatches() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![test_module()]).expect("creates ok")
    };

    let (caller_pid, mut caller_mailbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let request = Term::Tuple(vec![
        Term::Atom(Atom::known("get_object_code")),
        Term::Atom(Atom::known("mymod")),
    ]);
    let msg = Term::Tuple(vec![
        Term::Atom(Atom::known("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    let event = MailboxEvent::Message(msg);
    let result = handle_mailbox_event(&mut host, &node, event).await;
    assert!(result.is_ok(), "dispatch should not error: {result:?}");

    // The host replies via {code_server, {Mod, Binary, Filename}} on the
    // caller's mailbox. Verify the reply landed (and that the body matches
    // the seeded module entry).
    let received = caller_mailbox
        .try_recv()
        .expect("mailbox channel open")
        .expect("expected a {code_server, _} reply for get_object_code");
    let MailboxEvent::Message(term) = received else {
        panic!("expected MailboxEvent::Message, got {received:?}");
    };
    let Term::Tuple(outer) = &term else {
        panic!("expected outer Tuple, got {term:?}");
    };
    assert_eq!(outer.len(), 2, "reply envelope is {{code_server, Reply}}");
    assert_eq!(outer[0], Term::Atom(Atom::known("code_server")));
    let Term::Tuple(inner) = &outer[1] else {
        panic!(
            "expected inner Tuple {{Mod, Binary, Filename}}, got {:?}",
            outer[1]
        );
    };
    assert_eq!(inner.len(), 3, "inner reply is {{Mod, Binary, Filename}}");
    assert_eq!(inner[0], Term::Atom(Atom::known("mymod")));
    assert!(
        matches!(inner[1], Term::Binary(_)),
        "binary slot is a Binary"
    );
    // Filename slot: a charlist (List of SmallIntegers) or Nil when the
    // seeded source path is empty -- see path_to_charlist in host-core.
    assert!(
        matches!(inner[2], Term::List { .. } | Term::Nil),
        "filename slot is a charlist (List) or Nil, got {:?}",
        inner[2]
    );
}

#[tokio::test]
async fn handle_mailbox_event_ignores_non_code_call() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![]).expect("creates ok")
    };

    let event = MailboxEvent::Message(Term::Atom(Atom::known("other")));
    let result = handle_mailbox_event(&mut host, &node, event).await;
    assert!(result.is_ok(), "non-code-call message should not error");
}

/// Unrecognised `{code_call, Pid, Req}` messages produce no outbound send.
///
/// OTP's `code_server` returns `{noreply, S}` for unrecognised calls
/// (`code_server.erl:373-375`). The host must not reply to the caller.
#[tokio::test]
async fn handle_mailbox_event_unrecognised_request_sends_no_reply() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![]).expect("creates ok")
    };

    let (caller_pid, mut caller_mailbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let request = Term::Tuple(vec![
        Term::Atom(Atom::known("unknown_op")),
        Term::Atom(Atom::known("mymod")),
    ]);
    let msg = Term::Tuple(vec![
        Term::Atom(Atom::known("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    let event = MailboxEvent::Message(msg);
    handle_mailbox_event(&mut host, &node, event)
        .await
        .expect("dispatch should not error");

    let received = caller_mailbox.try_recv().expect("mailbox channel open");
    assert!(
        received.is_none(),
        "expected no reply for unrecognised request; got {received:?}"
    );
}

/// `{code_call, Pid, {is_loaded, Mod}}` produces no outbound reply.
///
/// OTP's `code_server` never serves `is_loaded` over the `{code_call, ...}`
/// protocol: `code:is_loaded/1` is a direct ETS lookup
/// (`code.erl:755` -> `code_server:is_loaded/1` at `code_server.erl:75-79`),
/// and `{is_loaded, Mod}` has no `handle_call/3` clause, so it falls to the
/// catch-all that logs and returns `{noreply, S}` (`code_server.erl:373-375`).
/// The host stays faithful: `is_loaded` over code_call falls through to the
/// no-reply path. The direct `CodeHost::is_loaded` API remains the way to
/// query loaded status.
#[tokio::test]
async fn handle_mailbox_event_is_loaded_over_code_call_sends_no_reply() {
    let node = test_node();
    let mut host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![test_module()]).expect("creates ok")
    };

    let (caller_pid, mut caller_mailbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let request = Term::Tuple(vec![
        Term::Atom(Atom::known("is_loaded")),
        Term::Atom(Atom::known("mymod")),
    ]);
    let msg = Term::Tuple(vec![
        Term::Atom(Atom::known("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    let event = MailboxEvent::Message(msg);
    handle_mailbox_event(&mut host, &node, event)
        .await
        .expect("dispatch should not error");

    let received = caller_mailbox.try_recv().expect("mailbox channel open");
    assert!(
        received.is_none(),
        "OTP code_server does not reply to is_loaded over code_call; got {received:?}"
    );
}

#[tokio::test]
async fn empty_table_returns_error_for_any_query() {
    let node = test_node();
    let host = {
        let mut sub = node.substrate().await;
        CodeHost::with_substrate(&mut sub, vec![]).expect("creates ok")
    };
    assert_eq!(
        host.get_object_code(&Atom::known("erlang")),
        Term::Atom(Atom::known("error"))
    );
    assert_eq!(
        host.is_loaded(&Atom::known("kernel")),
        Term::Atom(Atom::known("false"))
    );
}
