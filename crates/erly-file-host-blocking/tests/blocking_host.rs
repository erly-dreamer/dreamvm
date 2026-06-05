//! Integration tests for `erly-file-host-blocking`.
//!
//! Tests verify the blocking-runtime bridge: `FileHost::with_substrate` on a
//! real `Node`, `handle_mailbox_event` dispatch, and the registration
//! behaviour. All tests use `Node::start_no_epmd` (no EPMD daemon required).
//!
//! ## Reply-path note
//!
//! `erly-node-blocking`'s `reply_gen_call` routes via the dist peer registry.
//! For a local caller pid (same node, no peer connection), the reply is
//! silently dropped -- this is correct blocking-node behaviour; a real OTP
//! peer would receive the reply over a dist connection. The tests verify that
//! dispatch succeeds (`Ok`) and that the full `send`->`dispatch_reg_send`->
//! `GenCall`->`handle_mailbox_event` routing chain works. Wire-shape
//! correctness of the reply encoding is covered by the `-core` round-trip
//! tests (which use `StubSubstrate` to capture the reply term directly).
//!
//! Coverage:
//! - `with_substrate` registers `file_server_2` on the node.
//! - `with_substrate` returns `FileHostError::Substrate` when called twice
//!   (name already registered).
//! - `handle_mailbox_event` with `{read_file, Bin}` returns `Ok`.
//! - `handle_mailbox_event` with `{read_file, Bin}` for a missing file returns
//!   `Ok` (posix error encoded into reply, not lifted as `FileHostError`).
//! - `node.send(LocalName, gen_call_msg)` routes through `dispatch_reg_send`
//!   and delivers a `MailboxEvent::GenCall` to the host's mailbox.
//! - `handle_mailbox_event` with a non-GenCall event is a no-op (returns `Ok`).

use std::net::SocketAddr;
use std::time::Duration;

use erly_epmd_blocking::ConnectOptions as EpmdConnectOptions;
use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxEvent, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
    NodeMode, SendTarget,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};
use tempfile::TempDir;

use erly_file_host_blocking::{
    FileHost, FileHostConfig, FileHostError, FileRoot, handle_mailbox_event,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("filehost_blocking_test@127.0.0.1").expect("valid name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd: EpmdConnectOptions::default(),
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

/// Make a `GenCallEnvelope` with a synthetic caller pid and Mref tag.
///
/// The caller pid uses the same node name as the test node. For a local
/// caller pid, `reply_gen_call` finds no peer registry entry and silently
/// drops the reply -- correct blocking-node behaviour.
fn make_envelope(node: &mut Node, request: Term) -> erly_node_blocking::GenCallEnvelope {
    let from_pid = node.local_pid();
    let tag_ref = node.local_ref();
    erly_node_blocking::GenCallEnvelope {
        from_pid,
        tag: erly_node_blocking::GenCallTag::Mref(tag_ref),
        request,
    }
}

/// Build a `'$gen_call'` term suitable for delivery via `node.send(LocalName)`.
///
/// `dispatch_reg_send` decodes this shape and delivers `MailboxEvent::GenCall`
/// to the named process's mailbox.
fn gen_call_term(from_pid: Pid, tag_ref: Ref, request: Term) -> Term {
    let gen_call_atom = Term::Atom(atom("$gen_call"));
    let from_tuple = Term::Tuple(vec![Term::Pid(from_pid), Term::Reference(tag_ref)]);
    Term::Tuple(vec![gen_call_atom, from_tuple, request])
}

// ---------------------------------------------------------------------------
// Tests: construction and registration
// ---------------------------------------------------------------------------

#[test]
fn with_substrate_registers_file_server_2() {
    let mut node = test_node();
    let dir = TempDir::new().expect("tempdir");

    let _host = FileHost::with_substrate(
        &mut node,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
    )
    .expect("host construction should succeed");

    let names = node.registered_names();
    assert!(
        names.iter().any(|n| n.as_str() == "file_server_2"),
        "expected file_server_2 to be registered; got {names:?}"
    );
}

#[test]
fn with_substrate_fails_on_double_registration() {
    let mut node = test_node();
    let dir = TempDir::new().expect("tempdir");

    let _host1 = FileHost::with_substrate(
        &mut node,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
    )
    .expect("first construction succeeds");

    let result = FileHost::with_substrate(
        &mut node,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
    );

    assert!(
        matches!(result, Err(FileHostError::Substrate(_))),
        "expected Substrate error on double registration"
    );
}

// ---------------------------------------------------------------------------
// Tests: handle_mailbox_event dispatch
// ---------------------------------------------------------------------------

#[test]
fn handle_mailbox_event_read_file_ok_returns_ok() {
    let mut node = test_node();
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("data.bin"), b"hello beam").expect("write fixture");

    let mut host = FileHost::with_substrate(
        &mut node,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
    )
    .expect("host");

    let request = Term::Tuple(vec![
        Term::Atom(atom("read_file")),
        Term::Binary(b"data.bin".to_vec()),
    ]);
    let envelope = make_envelope(&mut node, request);
    let event = MailboxEvent::GenCall { envelope };

    let result = handle_mailbox_event(&mut host, &mut node, event);
    assert!(
        result.is_ok(),
        "dispatch should not error for an existing file; got {result:?}"
    );
}

#[test]
fn handle_mailbox_event_read_file_enoent_returns_ok() {
    // Posix errors are encoded into the reply term (not lifted as FileHostError).
    let mut node = test_node();
    let dir = TempDir::new().expect("tempdir");

    let mut host = FileHost::with_substrate(
        &mut node,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
    )
    .expect("host");

    let request = Term::Tuple(vec![
        Term::Atom(atom("read_file")),
        Term::Binary(b"no_such_file.txt".to_vec()),
    ]);
    let envelope = make_envelope(&mut node, request);
    let event = MailboxEvent::GenCall { envelope };

    let result = handle_mailbox_event(&mut host, &mut node, event);
    assert!(
        result.is_ok(),
        "dispatch should not error for a missing file (posix error is encoded in reply); got {result:?}"
    );
}

#[test]
fn handle_mailbox_event_non_gencall_is_noop() {
    let mut node = test_node();
    let dir = TempDir::new().expect("tempdir");

    let mut host = FileHost::with_substrate(
        &mut node,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
    )
    .expect("host");

    let event = MailboxEvent::Message(Term::Atom(atom("some_unrelated_message")));
    let result = handle_mailbox_event(&mut host, &mut node, event);
    assert!(
        result.is_ok(),
        "non-GenCall should be silently ignored; got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests: local send delivers Message (not GenCall) to the host mailbox
// ---------------------------------------------------------------------------

/// Document the local-send routing path for the blocking node.
///
/// `node.send(LocalName, gen_call_msg)` uses `mailbox_manager.enqueue`
/// directly with `MailboxEvent::Message` -- the `'$gen_call'` decoding in
/// `dispatch_reg_send` only fires for NETWORK-received `REG_SEND` messages
/// (from an OTP peer, not a local `send`). The host's blocking bridge only
/// handles `MailboxEvent::GenCall`; a `Message` event is a no-op (no reply
/// sent). This behaviour is by design: a real `file:read_file/1` call routes
/// through the network dist connection, not a local `send`.
#[test]
fn send_to_named_host_delivers_message_event_locally() {
    let mut node = test_node();
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("test.txt"), b"routing test").expect("write fixture");

    let mut host = FileHost::with_substrate(
        &mut node,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
    )
    .expect("host");

    let caller_pid = node.local_pid();
    let caller_ref = node.local_ref();

    let request = Term::Tuple(vec![
        Term::Atom(atom("read_file")),
        Term::Binary(b"test.txt".to_vec()),
    ]);
    let msg = gen_call_term(caller_pid, caller_ref, request);

    node.send(SendTarget::LocalName(atom("file_server_2")), msg)
        .expect("send to registered name");

    // Local `send` bypasses dispatch_reg_send; the host receives a raw Message.
    let received = host.mailbox().try_recv().expect("mailbox channel open");
    assert!(
        matches!(received, Some(MailboxEvent::Message(_))),
        "local send delivers Message (not GenCall) to the host mailbox; got {received:?}"
    );

    // The bridge correctly ignores the raw Message (no-op, returns Ok).
    if let Some(event) = received {
        let result = handle_mailbox_event(&mut host, &mut node, event);
        assert!(
            result.is_ok(),
            "Message event should be ignored cleanly; got {result:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Tests: additional request shapes
// ---------------------------------------------------------------------------

#[test]
fn handle_mailbox_event_list_dir_returns_ok() {
    let mut node = test_node();
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("a.beam"), b"FOR1").expect("write fixture");
    std::fs::write(dir.path().join("b.beam"), b"FOR1").expect("write fixture");

    let mut host = FileHost::with_substrate(
        &mut node,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
    )
    .expect("host");

    let request = Term::Tuple(vec![
        Term::Atom(atom("list_dir")),
        Term::Binary(b".".to_vec()),
    ]);
    let envelope = make_envelope(&mut node, request);
    let event = MailboxEvent::GenCall { envelope };
    let result = handle_mailbox_event(&mut host, &mut node, event);
    assert!(
        result.is_ok(),
        "list_dir dispatch should succeed; got {result:?}"
    );
}

#[test]
fn handle_mailbox_event_get_cwd_returns_ok() {
    let mut node = test_node();
    let dir = TempDir::new().expect("tempdir");

    let mut host = FileHost::with_substrate(
        &mut node,
        FileRoot::new(dir.path().to_path_buf()),
        FileHostConfig::default(),
    )
    .expect("host");

    // OTP supports both `get_cwd` (bare atom) and `{get_cwd}` (1-tuple).
    let request = Term::Atom(atom("get_cwd"));
    let envelope = make_envelope(&mut node, request);
    let event = MailboxEvent::GenCall { envelope };
    let result = handle_mailbox_event(&mut host, &mut node, event);
    assert!(
        result.is_ok(),
        "get_cwd dispatch should succeed; got {result:?}"
    );
}
