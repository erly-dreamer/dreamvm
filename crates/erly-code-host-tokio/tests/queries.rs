//! Unit tests for `CodeHost` (tokio) query dispatch.
//!
//! Tests verify `get_object_code` and `is_loaded` queries against a
//! consumer-supplied module table, and message handling.
//!
//! All tests use `Node::new` so no port binding occurs.
//!
//! Coverage:
//! - `with_node` registers `code_server` on the node.
//! - `get_object_code` returns `{Module, Binary, Filename}` for a known module.
//! - `get_object_code` returns `error` for an unknown module.
//! - `is_loaded` returns `{file, Filename}` for a known module.
//! - `is_loaded` returns `false` for an unknown module.
//! - `handle_mailbox_event` dispatches `{code_call, Pid, {get_object_code, Mod}}`.
//! - `handle_mailbox_event` silently ignores unrecognised messages.
//! - `handle_mailbox_event` sends no reply for unrecognised `{code_call, Pid, Req}`.
//! - `handle_mailbox_event` sends no reply for `is_loaded` over code_call
//!   (OTP does not serve it over that protocol).
//! - `with_node` returns `AlreadyRegistered` when called twice.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use erly_etf::Term;
use erly_node_tokio::{MailboxEvent, MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_symbols::{Atom, NodeName};

use erly_code_host_tokio::{CodeHost, CodeHostError, ModuleEntry};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("codehost_tokio_test@127.0.0.1").expect("valid name"),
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

fn test_node() -> Node {
    Node::new(test_node_config()).expect("node builds")
}

fn beam_bytes() -> Vec<u8> {
    b"FOR1\x00\x00\x00\x00BEAM".to_vec()
}

fn test_module() -> ModuleEntry {
    ModuleEntry {
        module: atom("mymod"),
        object_code: beam_bytes(),
        source_path: PathBuf::from("/usr/lib/erlang/mymod.beam"),
    }
}

// ---------------------------------------------------------------------------
// Tests: construction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn with_node_registers_code_server_name() {
    let node = test_node();
    let _host = CodeHost::with_node(&node, vec![test_module()])
        .await
        .expect("creates ok");
    let names = node.registered_names().await;
    assert!(
        names.iter().any(|n| n.as_str() == "code_server"),
        "expected code_server registered; got {:?}",
        names
    );
}

#[tokio::test]
async fn with_node_returns_already_registered_if_called_twice() {
    let node = test_node();
    let _h1 = CodeHost::with_node(&node, vec![]).await.expect("first ok");
    let result = CodeHost::with_node(&node, vec![]).await;
    assert!(
        matches!(result, Err(CodeHostError::AlreadyRegistered)),
        "expected AlreadyRegistered; got {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// Tests: get_object_code
// ---------------------------------------------------------------------------

#[tokio::test]
async fn get_object_code_known_module_returns_tuple() {
    let node = test_node();
    let host = CodeHost::with_node(&node, vec![test_module()])
        .await
        .expect("creates ok");

    let result = host.get_object_code(&atom("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 3 => {
            assert_eq!(fields[0], Term::Atom(atom("mymod")));
            assert!(matches!(fields[1], Term::Binary(_)));
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

#[tokio::test]
async fn get_object_code_unknown_module_returns_error() {
    let node = test_node();
    let host = CodeHost::with_node(&node, vec![test_module()])
        .await
        .expect("creates ok");
    assert_eq!(
        host.get_object_code(&atom("unknown")),
        Term::Atom(atom("error"))
    );
}

// ---------------------------------------------------------------------------
// Tests: is_loaded
// ---------------------------------------------------------------------------

#[tokio::test]
async fn is_loaded_known_module_returns_file_tuple() {
    let node = test_node();
    let host = CodeHost::with_node(&node, vec![test_module()])
        .await
        .expect("creates ok");

    let result = host.is_loaded(&atom("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 2 => {
            assert_eq!(fields[0], Term::Atom(atom("file")));
        }
        other => panic!("expected 2-tuple {{file, Filename}}, got {other:?}"),
    }
}

#[tokio::test]
async fn is_loaded_unknown_returns_false() {
    let node = test_node();
    let host = CodeHost::with_node(&node, vec![test_module()])
        .await
        .expect("creates ok");
    assert_eq!(host.is_loaded(&atom("missing")), Term::Atom(atom("false")));
}

// ---------------------------------------------------------------------------
// Tests: mailbox event dispatch
// ---------------------------------------------------------------------------

#[tokio::test]
async fn handle_mailbox_event_get_object_code_dispatches() {
    let node = test_node();
    let mut host = CodeHost::with_node(&node, vec![test_module()])
        .await
        .expect("creates ok");

    // Build a {code_call, LocalPid, {get_object_code, mymod}} message.
    let caller_pid = node.local_pid().await;
    let request = Term::Tuple(vec![
        Term::Atom(atom("get_object_code")),
        Term::Atom(atom("mymod")),
    ]);
    let msg = Term::Tuple(vec![
        Term::Atom(atom("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    let event = MailboxEvent::Message(msg);
    let result = host.handle_mailbox_event(event, &node).await;
    assert!(result.is_ok(), "dispatch should not error: {result:?}");
}

#[tokio::test]
async fn handle_mailbox_event_ignores_non_code_call() {
    let node = test_node();
    let mut host = CodeHost::with_node(&node, vec![])
        .await
        .expect("creates ok");

    let event = MailboxEvent::Message(Term::Atom(atom("other")));
    let result = host.handle_mailbox_event(event, &node).await;
    assert!(result.is_ok(), "non-code-call message should not error");
}

/// Unrecognised `{code_call, Pid, Req}` messages produce no outbound send.
///
/// OTP's `code_server` returns `{noreply, S}` for unrecognised calls
/// (code_server.erl:373-375). The host must not reply to the caller.
#[tokio::test]
async fn handle_mailbox_event_unrecognised_request_sends_no_reply() {
    let node = test_node();
    let mut host = CodeHost::with_node(&node, vec![])
        .await
        .expect("creates ok");

    // Spawn a caller pid so we can check its mailbox for stray replies.
    let (caller_pid, mut caller_mailbox) = node
        .spawn_local(erly_node_tokio::MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let request = Term::Tuple(vec![
        Term::Atom(atom("unknown_op")),
        Term::Atom(atom("mymod")),
    ]);
    let msg = Term::Tuple(vec![
        Term::Atom(atom("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    let event = MailboxEvent::Message(msg);
    host.handle_mailbox_event(event, &node)
        .await
        .expect("dispatch should not error");

    // No reply should have been delivered to the caller's mailbox.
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
/// catch-all that logs and returns `{noreply, S}` (code_server.erl:373-375).
/// The host stays faithful: `is_loaded` over code_call falls through to the
/// no-reply path. The direct `CodeHost::is_loaded` API remains the way to
/// query loaded status.
#[tokio::test]
async fn handle_mailbox_event_is_loaded_over_code_call_sends_no_reply() {
    let node = test_node();
    let mut host = CodeHost::with_node(&node, vec![test_module()])
        .await
        .expect("creates ok");

    let (caller_pid, mut caller_mailbox) = node
        .spawn_local(erly_node_tokio::MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    // {code_call, Pid, {is_loaded, mymod}} -- mymod IS in the table, so a
    // first-classed is_loaded arm would reply {code_server, {file, _}}.
    let request = Term::Tuple(vec![
        Term::Atom(atom("is_loaded")),
        Term::Atom(atom("mymod")),
    ]);
    let msg = Term::Tuple(vec![
        Term::Atom(atom("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    let event = MailboxEvent::Message(msg);
    host.handle_mailbox_event(event, &node)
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
    let host = CodeHost::with_node(&node, vec![])
        .await
        .expect("creates ok");
    assert_eq!(
        host.get_object_code(&atom("erlang")),
        Term::Atom(atom("error"))
    );
    assert_eq!(host.is_loaded(&atom("kernel")), Term::Atom(atom("false")));
}
