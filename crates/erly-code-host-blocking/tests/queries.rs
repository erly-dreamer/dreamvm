//! Unit tests for `CodeHost` query dispatch.
//!
//! Tests verify `get_object_code` and `is_loaded` queries against a
//! consumer-supplied module table, registration, and message handling.
//!
//! All tests use `Node::start_no_epmd` so no port binding occurs.
//!
//! Coverage:
//! - `with_node` registers `code_server` on the node.
//! - `get_object_code` returns `{Module, Binary, Filename}` for a known module.
//! - `get_object_code` returns `error` for an unknown module.
//! - `is_loaded` returns `{file, Filename}` for a known module.
//! - `is_loaded` returns `false` for an unknown module.
//! - `handle_mailbox_event` dispatches `{code_call, Pid, {get_object_code, Mod}}`.
//! - `handle_mailbox_event` sends no reply for `is_loaded` over code_call
//!   (OTP does not serve it over that protocol).
//! - `handle_mailbox_event` sends no reply for unrecognised `{code_call, Pid, Req}`.
//! - `handle_mailbox_event` silently ignores unrecognised message shapes.
//! - `with_node` returns `AlreadyRegistered` when called twice.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, Mailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy,
    NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_symbols::{Atom, NodeName};

use erly_code_host_blocking::{CodeHost, CodeHostError, ModuleEntry};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("codehost_test@127.0.0.1").expect("valid name"),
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

fn test_node() -> Node {
    Node::start_no_epmd(test_node_config()).expect("node starts")
}

fn beam_bytes() -> Vec<u8> {
    // Minimal valid beam bytes (any bytes work for the host; it doesn't parse them).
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

#[test]
fn with_node_registers_code_server_name() {
    let mut node = test_node();
    let _host = CodeHost::with_node(&mut node, vec![test_module()]).expect("creates ok");
    // Verify name is registered.
    let names = node.registered_names();
    assert!(
        names.iter().any(|n| n.as_str() == "code_server"),
        "expected code_server to be registered; got {:?}",
        names
    );
}

#[test]
fn with_node_returns_already_registered_if_called_twice() {
    let mut node = test_node();
    let _host1 = CodeHost::with_node(&mut node, vec![]).expect("first ok");
    let result = CodeHost::with_node(&mut node, vec![]);
    assert!(
        matches!(result, Err(CodeHostError::AlreadyRegistered)),
        "expected AlreadyRegistered; got {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// Tests: get_object_code
// ---------------------------------------------------------------------------

#[test]
fn get_object_code_known_module_returns_tuple() {
    let mut node = test_node();
    let host = CodeHost::with_node(&mut node, vec![test_module()]).expect("creates ok");

    let result = host.get_object_code(&atom("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 3 => {
            assert_eq!(fields[0], Term::Atom(atom("mymod")));
            assert!(matches!(fields[1], Term::Binary(_)));
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    }
}

#[test]
fn get_object_code_unknown_module_returns_error_atom() {
    let mut node = test_node();
    let host = CodeHost::with_node(&mut node, vec![test_module()]).expect("creates ok");

    let result = host.get_object_code(&atom("unknown_mod"));
    assert_eq!(result, Term::Atom(atom("error")));
}

// ---------------------------------------------------------------------------
// Tests: is_loaded
// ---------------------------------------------------------------------------

#[test]
fn is_loaded_known_module_returns_file_tuple() {
    let mut node = test_node();
    let host = CodeHost::with_node(&mut node, vec![test_module()]).expect("creates ok");

    let result = host.is_loaded(&atom("mymod"));
    match result {
        Term::Tuple(ref fields) if fields.len() == 2 => {
            assert_eq!(fields[0], Term::Atom(atom("file")));
        }
        other => panic!("expected 2-tuple {{file, Filename}}, got {other:?}"),
    }
}

#[test]
fn is_loaded_unknown_module_returns_false_atom() {
    let mut node = test_node();
    let host = CodeHost::with_node(&mut node, vec![test_module()]).expect("creates ok");

    let result = host.is_loaded(&atom("not_loaded"));
    assert_eq!(result, Term::Atom(atom("false")));
}

// ---------------------------------------------------------------------------
// Tests: mailbox event dispatch
// ---------------------------------------------------------------------------

fn local_pid_for_test(node: &mut Node) -> erly_symbols::Pid {
    node.local_pid()
}

fn code_call_message(node: &mut Node, op: &str, module: Atom) -> MailboxEvent {
    let caller_pid = local_pid_for_test(node);
    let request = Term::Tuple(vec![Term::Atom(atom(op)), Term::Atom(module)]);
    let msg = Term::Tuple(vec![
        Term::Atom(atom("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    MailboxEvent::Message(msg)
}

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

#[test]
fn handle_mailbox_event_get_object_code_dispatches() {
    let mut node = test_node();
    let mut host = CodeHost::with_node(&mut node, vec![test_module()]).expect("creates ok");

    // Inject a {code_call, LocalPid, {get_object_code, mymod}} message.
    // The host will try to send the reply to the caller pid. Since the pid
    // is not subscribed (no mailbox), the send will dead-letter silently.
    let event = code_call_message(&mut node, "get_object_code", atom("mymod"));
    let result = host.handle_mailbox_event(event, &mut node);
    assert!(result.is_ok(), "handle should not error: {result:?}");
}

/// `{code_call, Pid, {is_loaded, Mod}}` produces no outbound reply.
///
/// OTP's `code_server` never serves `is_loaded` over the `{code_call, ...}`
/// protocol: `code:is_loaded/1` is a direct ETS lookup
/// (`code.erl:755` -> `code_server:is_loaded/1` at `code_server.erl:75-79`),
/// and `{is_loaded, Mod}` has no `handle_call/3` clause, so it falls to the
/// catch-all that logs and returns `{noreply, S}` (code_server.erl:383-385).
/// The host stays faithful: `is_loaded` over code_call falls through to the
/// no-reply path. The direct `CodeHost::is_loaded` API remains the way to
/// query loaded status.
#[test]
fn handle_mailbox_event_is_loaded_over_code_call_sends_no_reply() {
    let mut node = test_node();
    let mut host = CodeHost::with_node(&mut node, vec![test_module()]).expect("creates ok");

    // Spawn a caller pid with a mailbox so we can observe whether a reply lands.
    let (caller_pid, mut caller_mailbox) = spawn_caller(&mut node);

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
    host.handle_mailbox_event(MailboxEvent::Message(msg), &mut node)
        .expect("dispatch should not error");

    // No reply should have been delivered to the caller's mailbox.
    let received = caller_mailbox.try_recv().expect("mailbox channel open");
    assert!(
        received.is_none(),
        "OTP code_server does not reply to is_loaded over code_call; got {received:?}"
    );
}

/// Unrecognised `{code_call, Pid, Req}` messages produce no outbound send.
///
/// OTP's `code_server` returns `{noreply, S}` for unrecognised calls
/// (code_server.erl:383-385). The host must not reply to the caller.
#[test]
fn handle_mailbox_event_unrecognised_request_sends_no_reply() {
    let mut node = test_node();
    let mut host = CodeHost::with_node(&mut node, vec![]).expect("creates ok");

    let (caller_pid, mut caller_mailbox) = spawn_caller(&mut node);

    let request = Term::Tuple(vec![
        Term::Atom(atom("unknown_op")),
        Term::Atom(atom("mymod")),
    ]);
    let msg = Term::Tuple(vec![
        Term::Atom(atom("code_call")),
        Term::Pid(caller_pid),
        request,
    ]);
    host.handle_mailbox_event(MailboxEvent::Message(msg), &mut node)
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
    let mut host = CodeHost::with_node(&mut node, vec![]).expect("creates ok");

    let event = MailboxEvent::Message(Term::Atom(atom("some_other_message")));
    let result = host.handle_mailbox_event(event, &mut node);
    assert!(result.is_ok(), "unrecognised message should not error");
}

#[test]
fn empty_module_table_returns_error_for_any_module() {
    let mut node = test_node();
    let host = CodeHost::with_node(&mut node, vec![]).expect("creates ok");

    assert_eq!(
        host.get_object_code(&atom("erlang")),
        Term::Atom(atom("error"))
    );
    assert_eq!(host.is_loaded(&atom("kernel")), Term::Atom(atom("false")));
}
