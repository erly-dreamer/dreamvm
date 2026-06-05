//! ADR-0034 spike proof: one host code path, two substrates.
//!
//! `drive_echo` is generic over `S: NodeSubstrate` and is the *only* place the
//! host is exercised. Both the real `erly-node-blocking` `Node` and the
//! foreign-scheduler `StubSubstrate` flow through it unchanged -- the function
//! never names a concrete substrate. That is the whole claim of the seam: the
//! host logic does not care which substrate it runs on.
//!
//! Each substrate then makes its own observation that the reply was produced:
//! the stub asserts the recorded reply term (it records ops instead of doing
//! I/O); the Node asserts the trait call returns `Ok` (its `reply_gen_call`
//! routes to a peer connection, which a synthetic non-peer caller drops
//! silently per the Node's documented fire-and-forget semantics -- faithful
//! peer delivery is exercised in erly-node-blocking's realotp tests).

use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_node_substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate, SubstrateEvent};
use erly_node_substrate_conformance::{EchoHost, StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, NodeName, Pid, Ref};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

/// Build a synthetic `{echo, X}` gen_call from a (non-local) caller.
fn echo_gen_call(caller_node: &str, payload: Term) -> GenCallEnvelope {
    let from_pid = Pid::new(atom(caller_node), 7, 0, 1);
    let mref = Ref::new(atom(caller_node), 1, &[1, 0, 0]).expect("valid ref");
    GenCallEnvelope {
        from_pid,
        tag: GenCallTag::Mref(mref),
        request: Term::Tuple(vec![Term::Atom(atom("echo")), payload]),
    }
}

/// The one and only host exercise. Generic over the substrate; identical for
/// both `Node` and `StubSubstrate`. Returns the host's own registered pid so
/// callers can sanity-check the init step landed.
fn drive_echo<S: NodeSubstrate>(
    substrate: &mut S,
    name: Atom,
    envelope: GenCallEnvelope,
) -> Result<Pid, S::Error> {
    let mut host = EchoHost::start(substrate, name)?;
    let pid = host.pid().clone();
    host.handle_event(substrate, SubstrateEvent::GenCall { envelope })?;
    Ok(pid)
}

#[test]
fn echo_host_runs_against_stub_substrate() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let envelope = echo_gen_call("caller@127.0.0.1", Term::Atom(atom("hi")));
    let caller = envelope.from_pid.clone();

    let pid = drive_echo(&mut stub, atom("echo_server"), envelope)
        .expect("the host code path must succeed on the stub substrate");

    // init landed: the name resolves to the host's own pid.
    assert_eq!(stub.whereis(&atom("echo_server")), Some(pid));

    // The reply was produced: the stub recorded a GenCallReply carrying the
    // echoed payload, addressed to the caller.
    let ops = stub.ops();
    let reply = ops
        .iter()
        .find_map(|op| match op {
            StubSubstrateOp::GenCallReply { to, reply } => Some((to.clone(), reply.clone())),
            _ => None,
        })
        .expect("the host must have called reply_gen_call");
    assert_eq!(reply.0, caller, "reply addressed to the caller");
    assert_eq!(
        reply.1,
        Term::Atom(atom("hi")),
        "reply echoes the request payload"
    );
}

#[test]
fn echo_host_runs_against_real_node() {
    let config = NodeConfig {
        name: NodeName::parse("spike@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("valid bind addr"),
        creation: 1,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    };
    let mut node = Node::start_no_epmd(config).expect("node starts");
    let envelope = echo_gen_call("caller@127.0.0.1", Term::Atom(atom("hi")));

    // Same host code path, unchanged: it succeeds end-to-end on the real Node.
    // The reply to a non-connected caller drops silently (Ok) -- the assertion
    // is that the identical host code runs and the reply op is wired through.
    let pid = drive_echo(&mut node, atom("echo_server"), envelope)
        .expect("the host code path must succeed on the real Node");

    assert_eq!(node.whereis(&atom("echo_server")), Some(pid));

    node.shutdown().unwrap();
}
