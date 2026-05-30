//! Integration tests for `erly-file-host-tokio`.
//!
//! Tests verify the tokio-runtime bridge: `FileHost::with_substrate` on a real
//! tokio `Node`, `handle_mailbox_event` dispatch, and the registration
//! behaviour. All tests use `Node::start_no_epmd` (no EPMD daemon required).
//!
//! ## Inbound delivery path
//!
//! `erly-node-tokio` decodes inbound `'$gen_call'` messages into structured
//! [`MailboxEvent::GenCall`] variants before delivering to the mailbox (for
//! subscribed pids), mirroring `erly-node-blocking`. The bridge's
//! [`handle_mailbox_event`] lifts the event via `SubstrateEvent::from` and
//! dispatches to the core.
//!
//! ## Local-send caveat
//!
//! The gen_call decode hook only fires on inbound dist messages. A local
//! `node.send(LocalName, term)` bypasses the dist layer and delivers as a raw
//! `MailboxEvent::Message`. The file host ignores raw messages (it acts only
//! on `SubstrateEvent::GenCall`), so local senders get no reply -- correct
//! dist-peer-only semantics (see `docs/by-design.md`).
//!
//! ## Reply-path note
//!
//! `reply_gen_call` on the tokio node routes via the dist peer sender. For a
//! local caller pid (same node, no peer connection), the reply is silently
//! dropped -- correct tokio-node behaviour; a real OTP peer would receive it
//! over a dist connection. The tests verify `Ok` results and dispatch
//! correctness; wire-shape correctness of the reply is covered by the `-core`
//! round-trip tests.
//!
//! Coverage:
//! - `with_substrate` registers `file_server_2` on the node.
//! - `with_substrate` returns `FileHostError::Substrate` when called twice.
//! - `handle_mailbox_event` with a `MailboxEvent::GenCall` for `{read_file, Bin}`
//!   dispatches and returns `Ok`.
//! - `handle_mailbox_event` with a missing file returns `Ok` (posix error
//!   encoded in reply, not lifted as `FileHostError`).
//! - `node.send(LocalName, gen_call_msg)` delivers as raw `Message` (local
//!   send bypasses dist decode hook); host silently ignores it.
//! - `handle_mailbox_event` with a non-gen_call event is a no-op.
//! - Additional request shapes (`list_dir`, `get_cwd`).

use std::net::SocketAddr;
use std::time::Duration;

use erly_etf::Term;
use erly_node_substrate::GenCallEnvelope;
use erly_node_tokio::{
    MailboxEvent, MailboxOverflowPolicy, Node, NodeConfig, NodeMode, SendTarget,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};
use tempfile::TempDir;

use erly_file_host_tokio::{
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
        name: NodeName::parse("filehost_tokio_test@127.0.0.1").expect("valid name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], 4369)),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
    }
}

async fn test_node() -> Node {
    Node::start_no_epmd(test_node_config())
        .await
        .expect("tokio node starts")
}

/// Build a `MailboxEvent::GenCall` as the tokio node delivers it for a
/// subscribed pid receiving an inbound `'$gen_call'` from a dist peer.
///
/// `erly-node-tokio` now decodes inbound `'$gen_call'` into a structured
/// `MailboxEvent::GenCall { envelope }` before mailbox delivery (mirroring
/// `erly-node-blocking`). Direct tests construct the variant here.
fn gen_call_event(from_pid: Pid, tag_ref: Ref, request: Term) -> MailboxEvent {
    let gen_call_atom = Term::Atom(atom("$gen_call"));
    let from_tuple = Term::Tuple(vec![Term::Pid(from_pid), Term::Reference(tag_ref)]);
    let term = Term::Tuple(vec![gen_call_atom, from_tuple, request]);
    let envelope = GenCallEnvelope::try_from_term(&term).expect("valid gen_call term");
    MailboxEvent::GenCall { envelope }
}

// ---------------------------------------------------------------------------
// Tests: construction and registration
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn with_substrate_registers_file_server_2() {
    let node = test_node().await;
    let dir = TempDir::new().expect("tempdir");

    let _host = {
        let mut sub = node.substrate().await;
        FileHost::with_substrate(
            &mut sub,
            FileRoot::new(dir.path().to_path_buf()),
            FileHostConfig::default(),
        )
        .expect("host construction should succeed")
    };

    let names = node.registered_names().await;
    assert!(
        names.iter().any(|n| n.as_str() == "file_server_2"),
        "expected file_server_2 to be registered; got {names:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn with_substrate_fails_on_double_registration() {
    let node = test_node().await;
    let dir = TempDir::new().expect("tempdir");

    let _host1 = {
        let mut sub = node.substrate().await;
        FileHost::with_substrate(
            &mut sub,
            FileRoot::new(dir.path().to_path_buf()),
            FileHostConfig::default(),
        )
        .expect("first construction succeeds")
    };

    let result = {
        let mut sub = node.substrate().await;
        FileHost::with_substrate(
            &mut sub,
            FileRoot::new(dir.path().to_path_buf()),
            FileHostConfig::default(),
        )
    };

    assert!(
        matches!(result, Err(FileHostError::Substrate(_))),
        "expected Substrate error on double registration"
    );
}

// ---------------------------------------------------------------------------
// Tests: handle_mailbox_event dispatch
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn handle_mailbox_event_read_file_ok_returns_ok() {
    let node = test_node().await;
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("data.bin"), b"hello beam").expect("write fixture");

    let mut host = {
        let mut sub = node.substrate().await;
        FileHost::with_substrate(
            &mut sub,
            FileRoot::new(dir.path().to_path_buf()),
            FileHostConfig::default(),
        )
        .expect("host")
    };

    let from_pid = node.local_pid().await;
    let tag_ref = node.local_ref().await;
    let request = Term::Tuple(vec![
        Term::Atom(atom("read_file")),
        Term::Binary(b"data.bin".to_vec()),
    ]);
    let event = gen_call_event(from_pid, tag_ref, request);

    let result = handle_mailbox_event(&mut host, &node, event).await;
    assert!(
        result.is_ok(),
        "dispatch should not error for an existing file; got {result:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn handle_mailbox_event_read_file_enoent_returns_ok() {
    // Posix errors are encoded into the reply term, not lifted as FileHostError.
    let node = test_node().await;
    let dir = TempDir::new().expect("tempdir");

    let mut host = {
        let mut sub = node.substrate().await;
        FileHost::with_substrate(
            &mut sub,
            FileRoot::new(dir.path().to_path_buf()),
            FileHostConfig::default(),
        )
        .expect("host")
    };

    let from_pid = node.local_pid().await;
    let tag_ref = node.local_ref().await;
    let request = Term::Tuple(vec![
        Term::Atom(atom("read_file")),
        Term::Binary(b"no_such_file.txt".to_vec()),
    ]);
    let event = gen_call_event(from_pid, tag_ref, request);

    let result = handle_mailbox_event(&mut host, &node, event).await;
    assert!(
        result.is_ok(),
        "dispatch should not error for a missing file; got {result:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn handle_mailbox_event_non_gen_call_message_is_noop() {
    let node = test_node().await;
    let dir = TempDir::new().expect("tempdir");

    let mut host = {
        let mut sub = node.substrate().await;
        FileHost::with_substrate(
            &mut sub,
            FileRoot::new(dir.path().to_path_buf()),
            FileHostConfig::default(),
        )
        .expect("host")
    };

    // A non-gen_call event (e.g. a plain Message or Exit) is silently ignored.
    let event = MailboxEvent::Message(Term::Atom(atom("some_unrelated_message")));
    let result = handle_mailbox_event(&mut host, &node, event).await;
    assert!(
        result.is_ok(),
        "non-gen_call event should be ignored; got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Tests: message routing through node.send -> AsyncMailbox
// ---------------------------------------------------------------------------

/// Prove that `node.send(LocalName, gen_call_term)` delivers the term as a raw
/// `MailboxEvent::Message` (not `GenCall`) because the gen_call decode hook only
/// fires on inbound dist messages. The host silently ignores raw messages.
///
/// This documents the dist-peer-only semantics: the tokio (and blocking) node's
/// decode hook is a dist-layer concern; a local `node.send` bypasses it. A real
/// OTP peer's gen_server:call arrives over the dist connection and is decoded
/// before delivery (as `MailboxEvent::GenCall`).
#[tokio::test(flavor = "multi_thread")]
async fn send_to_named_host_delivers_message_to_host_mailbox() {
    let node = test_node().await;
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("route.txt"), b"routing test").expect("write fixture");

    let mut host = {
        let mut sub = node.substrate().await;
        FileHost::with_substrate(
            &mut sub,
            FileRoot::new(dir.path().to_path_buf()),
            FileHostConfig::default(),
        )
        .expect("host")
    };

    let from_pid = node.local_pid().await;
    let tag_ref = node.local_ref().await;

    let request = Term::Tuple(vec![
        Term::Atom(atom("read_file")),
        Term::Binary(b"route.txt".to_vec()),
    ]);
    let gen_call_atom = Term::Atom(atom("$gen_call"));
    let from_tuple = Term::Tuple(vec![Term::Pid(from_pid), Term::Reference(tag_ref)]);
    let gen_call_term = Term::Tuple(vec![gen_call_atom, from_tuple, request]);

    // A local send bypasses the dist decode hook.
    node.send(SendTarget::LocalName(atom("file_server_2")), gen_call_term)
        .await
        .expect("send to registered name");

    // The tokio node delivers it as MailboxEvent::Message (raw term) --
    // not GenCall, because local sends bypass the dist decode hook.
    let received = host.mailbox().try_recv().expect("mailbox channel open");

    assert!(
        matches!(received, Some(MailboxEvent::Message(_))),
        "expected raw Message (local send; dist decode hook not triggered); got {received:?}"
    );

    // The host ignores raw messages (file_server_2 only acts on GenCall).
    if let Some(event) = received {
        let result = handle_mailbox_event(&mut host, &node, event).await;
        assert!(
            result.is_ok(),
            "handle_mailbox_event should return Ok for silently-ignored Message; got {result:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Tests: additional request shapes
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn handle_mailbox_event_list_dir_returns_ok() {
    let node = test_node().await;
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("a.beam"), b"FOR1").expect("write fixture");

    let mut host = {
        let mut sub = node.substrate().await;
        FileHost::with_substrate(
            &mut sub,
            FileRoot::new(dir.path().to_path_buf()),
            FileHostConfig::default(),
        )
        .expect("host")
    };

    let from_pid = node.local_pid().await;
    let tag_ref = node.local_ref().await;
    let request = Term::Tuple(vec![
        Term::Atom(atom("list_dir")),
        Term::Binary(b".".to_vec()),
    ]);
    let event = gen_call_event(from_pid, tag_ref, request);
    let result = handle_mailbox_event(&mut host, &node, event).await;
    assert!(
        result.is_ok(),
        "list_dir dispatch should succeed; got {result:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn handle_mailbox_event_get_cwd_returns_ok() {
    let node = test_node().await;
    let dir = TempDir::new().expect("tempdir");

    let mut host = {
        let mut sub = node.substrate().await;
        FileHost::with_substrate(
            &mut sub,
            FileRoot::new(dir.path().to_path_buf()),
            FileHostConfig::default(),
        )
        .expect("host")
    };

    let from_pid = node.local_pid().await;
    let tag_ref = node.local_ref().await;
    // get_cwd as bare atom (also works as {get_cwd} 1-tuple per -core decode_request)
    let request = Term::Atom(atom("get_cwd"));
    let event = gen_call_event(from_pid, tag_ref, request);
    let result = handle_mailbox_event(&mut host, &node, event).await;
    assert!(
        result.is_ok(),
        "get_cwd dispatch should succeed; got {result:?}"
    );
}
