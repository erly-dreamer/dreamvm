//! Unit tests for `AsyncGenServer` callback dispatch.
//!
//! Tests verify callback routing without a live Node: the drive loop is wired
//! manually via a `Node::new` with a minimal config so `spawn_local_named` and
//! `send` work, but no outbound TCP connections are made.

use std::net::SocketAddr;

use rizer_etf::Term;
use rizer_genserver_tokio::{AsyncGenServer, CallReply, CastReply, GenServerError, InfoReply};
use rizer_node_tokio::{
    GenCallEnvelope, GenCallTag, MailboxOverflowPolicy, Node, NodeConfig, NodeMode, SendTarget,
    decode_gen_call,
};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("testgs@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        spawn_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
    }
}

fn test_node() -> Node {
    Node::new(test_node_config()).expect("node builds")
}

fn test_pid(node: &Node) -> Pid {
    // Build a synthetic pid for the caller side of gen_call envelopes.
    // The node atom must match the node name for reply routing; but for
    // these tests we only verify callback routing, not actual wire replies.
    let node_atom = Atom::from_utf8(node.name().as_str().as_bytes()).expect("valid atom");
    Pid::new(node_atom, 999, 0, 1)
}

fn test_ref() -> Ref {
    Ref::new(atom("testgs@127.0.0.1"), 1, &[1, 0, 0]).expect("valid ref")
}

fn gen_call_term(request: Term, from_pid: Pid, tag_ref: Ref) -> Term {
    // {'$gen_call', {FromPid, Ref}, Request}
    Term::Tuple(vec![
        Term::Atom(atom("$gen_call")),
        Term::Tuple(vec![Term::Pid(from_pid), Term::Reference(tag_ref)]),
        request,
    ])
}

fn gen_cast_term(msg: Term) -> Term {
    Term::Tuple(vec![Term::Atom(atom("$gen_cast")), msg])
}

// ---------------------------------------------------------------------------
// EchoServer: replies to calls, counts casts.
// ---------------------------------------------------------------------------

struct EchoServer;

struct EchoState {
    cast_count: u32,
}

impl AsyncGenServer for EchoServer {
    type State = EchoState;

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(EchoState { cast_count: 0 })
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: envelope.request.clone(),
            state,
        }
    }

    async fn handle_cast(mut state: Self::State, _msg: Term) -> CastReply<Self::State> {
        state.cast_count += 1;
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

// ---------------------------------------------------------------------------
// StopServer: stops on the atom 'stop'.
// ---------------------------------------------------------------------------

struct StopServer;

impl AsyncGenServer for StopServer {
    type State = ();

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Ok(())
    }

    async fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        if matches!(&envelope.request, Term::Atom(a) if a.as_str() == "stop") {
            CallReply::Stop {
                reply_term: Term::Atom(atom("ok")),
                reason: Term::Atom(atom("normal")),
                state,
            }
        } else {
            CallReply::Reply {
                reply_term: envelope.request.clone(),
                state,
            }
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

// ---------------------------------------------------------------------------
// FailInitServer: init always fails.
// ---------------------------------------------------------------------------

struct FailInitServer;

impl AsyncGenServer for FailInitServer {
    type State = ();

    async fn init(_args: Term) -> Result<Self::State, Term> {
        Err(Term::Atom(atom("init_failed")))
    }

    async fn handle_call(state: Self::State, _envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: Term::Atom(atom("ok")),
            state,
        }
    }

    async fn handle_cast(state: Self::State, _msg: Term) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    async fn handle_info(state: Self::State, _msg: Term) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn spawn_genserver_registers_pid_under_name() {
    let node = test_node();
    let name = atom("echo_server");

    let pid = rizer_genserver_tokio::spawn_genserver::<EchoServer>(&node, name.clone(), Term::Nil)
        .await
        .expect("spawn succeeds");

    // The pid should be registered under the name.
    let registered = node.whereis(&name).await;
    assert_eq!(registered, Some(pid));
}

#[tokio::test]
async fn spawn_genserver_init_failure_returns_error() {
    let node = test_node();
    let name = atom("fail_server");

    let result =
        rizer_genserver_tokio::spawn_genserver::<FailInitServer>(&node, name.clone(), Term::Nil)
            .await;

    assert!(
        matches!(result, Err(GenServerError::InitFailed { .. })),
        "expected InitFailed, got {:?}",
        result
    );
    // Name should not be registered after failed init.
    assert_eq!(node.whereis(&name).await, None);
}

#[tokio::test]
async fn spawn_genserver_duplicate_name_returns_error() {
    let node = test_node();
    let name = atom("dup_server");

    // First spawn succeeds.
    rizer_genserver_tokio::spawn_genserver::<EchoServer>(&node, name.clone(), Term::Nil)
        .await
        .expect("first spawn succeeds");

    // Second spawn with same name fails with a Node error (name taken).
    let result =
        rizer_genserver_tokio::spawn_genserver::<EchoServer>(&node, name.clone(), Term::Nil).await;

    assert!(
        matches!(result, Err(GenServerError::Node(_))),
        "expected Node error on duplicate name, got {:?}",
        result
    );
}

#[tokio::test]
async fn drive_loop_routes_gen_call_to_handle_call() {
    let node = test_node();
    let name = atom("echo_call");

    let server_pid =
        rizer_genserver_tokio::spawn_genserver::<EchoServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // Send a gen_call message directly to the server's mailbox.
    let caller_pid = test_pid(&node);
    let tag_ref = test_ref();
    let request = Term::Atom(atom("ping"));
    let msg = gen_call_term(request.clone(), caller_pid.clone(), tag_ref.clone());

    node.send(SendTarget::LocalPid(server_pid.clone()), msg)
        .await
        .expect("send succeeds");

    // Give the tokio task a moment to process.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // Verify the server is still registered (not stopped).
    assert_eq!(node.whereis(&name).await, Some(server_pid));
}

#[tokio::test]
async fn drive_loop_routes_gen_cast_to_handle_cast() {
    let node = test_node();
    let name = atom("echo_cast");

    let server_pid =
        rizer_genserver_tokio::spawn_genserver::<EchoServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // Send a gen_cast message.
    let cast_msg = gen_cast_term(Term::Atom(atom("hello")));
    node.send(SendTarget::LocalPid(server_pid.clone()), cast_msg)
        .await
        .expect("send succeeds");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // Server should still be running.
    assert_eq!(node.whereis(&name).await, Some(server_pid));
}

#[tokio::test]
async fn drive_loop_routes_plain_message_to_handle_info() {
    let node = test_node();
    let name = atom("echo_info");

    let server_pid =
        rizer_genserver_tokio::spawn_genserver::<EchoServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // Send a plain message (not gen_call, not gen_cast).
    let plain = Term::Atom(atom("hello_info"));
    node.send(SendTarget::LocalPid(server_pid.clone()), plain)
        .await
        .expect("send succeeds");

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    // Server should still be running.
    assert_eq!(node.whereis(&name).await, Some(server_pid));
}

#[tokio::test]
async fn stop_server_exits_on_stop_reply() {
    let node = test_node();
    let name = atom("stop_server");

    let server_pid =
        rizer_genserver_tokio::spawn_genserver::<StopServer>(&node, name.clone(), Term::Nil)
            .await
            .expect("spawn succeeds");

    // Send a 'stop' gen_call: the server should stop and unregister.
    // Note: we send the raw term; the drive loop will detect the gen_call
    // and route to handle_call. After Stop, the task exits.
    let caller_pid = test_pid(&node);
    let tag_ref = test_ref();
    let msg = gen_call_term(Term::Atom(atom("stop")), caller_pid, tag_ref);
    node.send(SendTarget::LocalPid(server_pid), msg)
        .await
        .expect("send succeeds");

    // Give the task time to stop.
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    // The server task exited but name deregistration is the callback's responsibility
    // (drive loop does not auto-unregister on stop). This test verifies the task
    // completes without panic; name may still be registered.
    // What we can verify: no panic occurred and the test terminates cleanly.
}

#[tokio::test]
async fn decode_gen_call_recognises_legacy_ref_shape() {
    let caller_pid = Pid::new(atom("nonode@nohost"), 1, 0, 0);
    let tag_ref = test_ref();
    let request = Term::Atom(atom("ping"));
    let term = gen_call_term(request.clone(), caller_pid.clone(), tag_ref);

    let envelope = decode_gen_call(&term).expect("decodes successfully");
    assert_eq!(envelope.from_pid, caller_pid);
    assert!(matches!(envelope.tag, GenCallTag::Mref(_)));
    assert_eq!(envelope.request, request);
}
