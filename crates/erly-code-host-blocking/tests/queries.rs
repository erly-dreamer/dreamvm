//! Integration tests for the `erly-code-host-blocking` bridge.
//!
//! Tests verify the thin blocking-runtime bridge: that `CodeHost` wires up
//! correctly against a real `erly-node-blocking` `Node`, that `with_substrate`
//! works via the `NodeSubstrate` impl, and that `handle_mailbox_event`
//! dispatches the blocking-specific `MailboxEvent` types correctly.
//!
//! Unit-level dispatch tests (against `StubSubstrate`, node-agnostic) live in
//! `erly-code-host-core/tests/dispatch.rs`.
//!
//! Coverage:
//! - `with_substrate` registers `code_server` on a real blocking node.
//! - `with_substrate` returns `Substrate` error when called twice.
//! - `get_object_code` returns `{Module, Binary, Filename}` for a known module.
//! - `get_object_code` returns `error` for an unknown module.
//! - `is_loaded` returns `{file, Filename}` for a known module.
//! - `is_loaded` returns `false` for an unknown module.
//! - `handle_mailbox_event` dispatches `{code_call, Pid, {get_object_code, Mod}}`.
//! - `handle_mailbox_event` sends no reply for `is_loaded` over code_call
//!   (OTP does not serve it over that protocol).
//! - `handle_mailbox_event` sends no reply for unrecognised `{code_call, Pid, Req}`.
//! - `handle_mailbox_event` silently ignores unrecognised message shapes.
//! - Empty module table returns `error` / `false` for any query.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, Mailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy,
    NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_symbols::{Atom, NodeName};

use erly_code_host_blocking::{CodeHost, CodeHostError, ModuleEntry, handle_mailbox_event};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("codehost_blocking_test@127.0.0.1").expect("valid name"),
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

fn test_node() -> Node {
    Node::start_no_epmd(test_node_config()).expect("node starts")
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

#[test]
fn with_substrate_registers_code_server_name() {
    let mut node = test_node();
    let _host = CodeHost::with_substrate(&mut node, vec![test_module()]).expect("creates ok");
    let names = node.registered_names();
    assert!(
        names.iter().any(|n| n.as_str() == "code_server"),
        "expected code_server to be registered; got {:?}",
        names
    );
}

#[test]
fn with_substrate_returns_error_if_called_twice() {
    let mut node = test_node();
    let _host1 = CodeHost::with_substrate(&mut node, vec![]).expect("first ok");
    let result = CodeHost::with_substrate(&mut node, vec![]);
    assert!(
        matches!(result, Err(CodeHostError::Substrate(_))),
        "expected Substrate error for duplicate name; got {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// Tests: get_object_code
// ---------------------------------------------------------------------------

#[test]
fn get_object_code_known_module_returns_tuple() {
    let mut node = test_node();
    let host = CodeHost::with_substrate(&mut node, vec![test_module()]).expect("creates ok");

    let result = host.get_object_code(&Atom::known("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 3 => {
            assert_eq!(fields[0], Term::Atom(Atom::known("mymod")));
            assert!(matches!(fields[1], Term::Binary(_)));
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

#[test]
fn get_object_code_unknown_module_returns_error_atom() {
    let mut node = test_node();
    let host = CodeHost::with_substrate(&mut node, vec![test_module()]).expect("creates ok");

    let result = host.get_object_code(&Atom::known("unknown_mod"));
    assert_eq!(result, Term::Atom(Atom::known("error")));
}

// ---------------------------------------------------------------------------
// Tests: is_loaded
// ---------------------------------------------------------------------------

#[test]
fn is_loaded_known_module_returns_file_tuple() {
    let mut node = test_node();
    let host = CodeHost::with_substrate(&mut node, vec![test_module()]).expect("creates ok");

    let result = host.is_loaded(&Atom::known("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 2 => {
            assert_eq!(fields[0], Term::Atom(Atom::known("file")));
        }
        other => panic!("expected 2-tuple {{file, Filename}}, got {other:?}"),
    }
}

#[test]
fn is_loaded_unknown_module_returns_false_atom() {
    let mut node = test_node();
    let host = CodeHost::with_substrate(&mut node, vec![test_module()]).expect("creates ok");

    let result = host.is_loaded(&Atom::known("not_loaded"));
    assert_eq!(result, Term::Atom(Atom::known("false")));
}

// ---------------------------------------------------------------------------
// Tests: handle_mailbox_event
// ---------------------------------------------------------------------------

/// Spawn a local pid with an unbounded mailbox. Returns (pid, mailbox).
fn spawn_caller(node: &mut Node) -> (erly_symbols::Pid, Mailbox) {
    let pid = node.local_pid();
    let mailbox = node
        .subscribe_with_options(
            pid.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        )
        .expect("fresh pid should not already have a mailbox");
    (pid, mailbox)
}

fn code_call_message(node: &mut Node, op: &str, module: Atom) -> MailboxEvent {
    let caller_pid = node.local_pid();
    let request = Term::Tuple(vec![Term::Atom(Atom::known(op)), Term::Atom(module)]);
    let msg = Term::Tuple(vec![
        Term::Atom(Atom::known("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    MailboxEvent::Message(msg)
}

#[test]
fn handle_mailbox_event_get_object_code_dispatches() {
    let mut node = test_node();
    let mut host = CodeHost::with_substrate(&mut node, vec![test_module()]).expect("creates ok");

    // The host tries to send the reply to the caller pid. The pid has no
    // subscribed mailbox so the send dead-letters silently.
    let event = code_call_message(&mut node, "get_object_code", Atom::known("mymod"));
    let result = handle_mailbox_event(&mut host, &mut node, event);
    assert!(result.is_ok(), "handle should not error: {result:?}");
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
#[test]
fn handle_mailbox_event_is_loaded_over_code_call_sends_no_reply() {
    let mut node = test_node();
    let mut host = CodeHost::with_substrate(&mut node, vec![test_module()]).expect("creates ok");

    let (caller_pid, mut caller_mailbox) = spawn_caller(&mut node);

    let request = Term::Tuple(vec![
        Term::Atom(Atom::known("is_loaded")),
        Term::Atom(Atom::known("mymod")),
    ]);
    let msg = Term::Tuple(vec![
        Term::Atom(Atom::known("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    handle_mailbox_event(&mut host, &mut node, MailboxEvent::Message(msg))
        .expect("dispatch should not error");

    let received = caller_mailbox.try_recv().expect("mailbox channel open");
    assert!(
        received.is_none(),
        "OTP code_server does not reply to is_loaded over code_call; got {received:?}"
    );
}

/// Unrecognised `{code_call, Pid, Req}` messages produce no outbound send.
///
/// OTP's `code_server` returns `{noreply, S}` for unrecognised calls
/// (`code_server.erl:373-375`). The host must not reply to the caller.
#[test]
fn handle_mailbox_event_unrecognised_request_sends_no_reply() {
    let mut node = test_node();
    let mut host = CodeHost::with_substrate(&mut node, vec![]).expect("creates ok");

    let (caller_pid, mut caller_mailbox) = spawn_caller(&mut node);

    let request = Term::Tuple(vec![
        Term::Atom(Atom::known("unknown_op")),
        Term::Atom(Atom::known("mymod")),
    ]);
    let msg = Term::Tuple(vec![
        Term::Atom(Atom::known("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    handle_mailbox_event(&mut host, &mut node, MailboxEvent::Message(msg))
        .expect("dispatch should not error");

    let received = caller_mailbox.try_recv().expect("mailbox channel open");
    assert!(
        received.is_none(),
        "expected no reply for unrecognised request; got {received:?}"
    );
}

#[test]
fn handle_mailbox_event_ignores_unrecognised_message() {
    let mut node = test_node();
    let mut host = CodeHost::with_substrate(&mut node, vec![]).expect("creates ok");

    let event = MailboxEvent::Message(Term::Atom(Atom::known("some_other_message")));
    let result = handle_mailbox_event(&mut host, &mut node, event);
    assert!(result.is_ok(), "unrecognised message should not error");
}

#[test]
fn empty_module_table_returns_error_for_any_module() {
    let mut node = test_node();
    let host = CodeHost::with_substrate(&mut node, vec![]).expect("creates ok");

    assert_eq!(
        host.get_object_code(&Atom::known("erlang")),
        Term::Atom(Atom::known("error"))
    );
    assert_eq!(
        host.is_loaded(&Atom::known("kernel")),
        Term::Atom(Atom::known("false"))
    );
}
