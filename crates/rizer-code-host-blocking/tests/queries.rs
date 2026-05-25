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
//! - `handle_mailbox_event` dispatches `{code_call, Pid, {is_loaded, Mod}}`.
//! - `handle_mailbox_event` silently ignores unrecognised message shapes.
//! - `with_node` returns `AlreadyRegistered` when called twice.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use rizer_etf::Term;
use rizer_node_blocking::{
    GlobalStrategy, MailboxEvent, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
    NodeMode,
};
use rizer_symbols::{Atom, NodeName};

use rizer_code_host_blocking::{CodeHost, CodeHostError, ModuleEntry};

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
        epmd: rizer_epmd_blocking::ConnectOptions::default(),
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

fn local_pid_for_test(node: &mut Node) -> rizer_symbols::Pid {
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

#[test]
fn handle_mailbox_event_is_loaded_dispatches() {
    let mut node = test_node();
    let mut host = CodeHost::with_node(&mut node, vec![test_module()]).expect("creates ok");

    let event = code_call_message(&mut node, "is_loaded", atom("mymod"));
    let result = host.handle_mailbox_event(event, &mut node);
    assert!(result.is_ok(), "handle should not error: {result:?}");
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
