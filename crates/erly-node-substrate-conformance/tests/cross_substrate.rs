//! ADR-0034 spike proof: one host code path, two substrates.
//!
//! `drive_echo` is generic over `S: NodeSubstrate` and is the entry point
//! through which every test in this file exercises the host. Both the real
//! `erly-node-blocking` `Node` and the foreign-scheduler `StubSubstrate` flow
//! through it unchanged -- the function never names a concrete substrate. That
//! is the whole claim of the seam: the host logic does not care which substrate
//! it runs on.
//!
//! Each substrate then makes its own observation that the reply / event was
//! produced: the stub asserts the recorded reply term (it records ops instead
//! of doing I/O); the Node asserts the trait call returns `Ok` (its
//! `reply_gen_call` routes to a peer connection, which a synthetic non-peer
//! caller drops silently per the Node's documented fire-and-forget semantics --
//! faithful peer delivery is exercised in erly-node-blocking's realotp tests).
//!
//! # Coverage
//!
//! Currently validated cross-substrate event shapes:
//!
//! - [`SubstrateEvent::GenCall`] -- a `'$gen_call'` arrives and the host echoes
//!   the payload back via `reply_gen_call`.
//! - [`SubstrateEvent::Message`] -- a plain inbound message; host records it.
//! - [`SubstrateEvent::Exit`] -- a trapped exit signal; host records it.
//! - [`SubstrateEvent::MonitorDown`] -- a monitor DOWN; host records it.
//!
//! Deferred for a follow-up sweep: `SysCall`, `SpawnRequest`, `NodeUp`,
//! `NodeDown` -- they involve more substrate state and would balloon this
//! file before the cross-substrate semantics of those shapes need verification.

use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_node_substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate, SubstrateEvent};
use erly_node_substrate_conformance::{EchoHost, EchoObservation, StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, NodeName, Pid, Ref};

/// Build a synthetic `{echo, X}` gen_call from a (non-local) caller.
fn echo_gen_call(caller_node: &str, payload: Term) -> GenCallEnvelope {
    let from_pid = Pid::new(Atom::known(caller_node), 7, 0, 1);
    let mref = Ref::new(Atom::known(caller_node), 1, &[1, 0, 0]).expect("valid ref");
    GenCallEnvelope {
        from_pid,
        tag: GenCallTag::Mref(mref),
        request: Term::Tuple(vec![Term::Atom(Atom::known("echo")), payload]),
    }
}

/// Drive one `GenCall` event through an `EchoHost`. Generic over the
/// substrate; identical for both `Node` and `StubSubstrate`. Returns the
/// host's own registered pid so callers can sanity-check the init step landed.
fn drive_echo<S: NodeSubstrate>(
    substrate: &mut S,
    name: Atom,
    envelope: GenCallEnvelope,
) -> Result<(Pid, Vec<EchoObservation>), S::Error> {
    let mut host = EchoHost::start(substrate, name)?;
    let pid = host.pid().clone();
    host.handle_event(substrate, SubstrateEvent::GenCall { envelope })?;
    Ok((pid, host.drain_observations()))
}

/// Drive one event through an `EchoHost`, returning the drained observations.
fn drive_event<S: NodeSubstrate>(
    substrate: &mut S,
    name: Atom,
    event: SubstrateEvent,
) -> Result<Vec<EchoObservation>, S::Error> {
    let mut host = EchoHost::start(substrate, name)?;
    host.handle_event(substrate, event)?;
    Ok(host.drain_observations())
}

// ---------------------------------------------------------------------------
// GenCall cross-substrate tests
// ---------------------------------------------------------------------------

#[test]
fn echo_host_runs_against_stub_substrate() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let envelope = echo_gen_call("caller@127.0.0.1", Term::Atom(Atom::known("hi")));
    let caller = envelope.from_pid.clone();

    let (pid, observations) = drive_echo(&mut stub, Atom::known("echo_server"), envelope)
        .expect("the host code path must succeed on the stub substrate");

    // init landed: the name resolves to the host's own pid.
    assert_eq!(stub.whereis(&Atom::known("echo_server")), Some(pid));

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
        Term::Atom(Atom::known("hi")),
        "reply echoes the request payload"
    );

    // The host's observation log also recorded the GenCallReplied event.
    assert_eq!(
        observations,
        vec![EchoObservation::GenCallReplied {
            reply: Term::Atom(Atom::known("hi"))
        }],
        "EchoHost must record a GenCallReplied observation"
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
    let envelope = echo_gen_call("caller@127.0.0.1", Term::Atom(Atom::known("hi")));

    // Same host code path, unchanged: it succeeds end-to-end on the real Node.
    // The reply to a non-connected caller drops silently (Ok) -- the assertion
    // is that the identical host code runs and the reply op is wired through.
    let (pid, observations) = drive_echo(&mut node, Atom::known("echo_server"), envelope)
        .expect("the host code path must succeed on the real Node");

    assert_eq!(node.whereis(&Atom::known("echo_server")), Some(pid));

    // Both substrates record the same observation shape.
    assert_eq!(
        observations,
        vec![EchoObservation::GenCallReplied {
            reply: Term::Atom(Atom::known("hi"))
        }],
        "EchoHost must record a GenCallReplied observation on the real Node"
    );

    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Message cross-substrate tests
// ---------------------------------------------------------------------------

#[test]
fn message_event_observed_on_stub() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let term = Term::Atom(Atom::known("plain_message"));
    let observations = drive_event(
        &mut stub,
        Atom::known("msg_host_stub"),
        SubstrateEvent::Message(term.clone()),
    )
    .expect("drive_event on stub");
    assert_eq!(
        observations,
        vec![EchoObservation::Message(term)],
        "Message event must be observed identically on StubSubstrate"
    );
}

#[test]
fn message_event_observed_on_real_node() {
    let config = NodeConfig {
        name: NodeName::parse("msg_node@127.0.0.1").expect("valid node name"),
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
    let term = Term::Atom(Atom::known("plain_message"));
    let observations = drive_event(
        &mut node,
        Atom::known("msg_host_node"),
        SubstrateEvent::Message(term.clone()),
    )
    .expect("drive_event on node");
    assert_eq!(
        observations,
        vec![EchoObservation::Message(term)],
        "Message event must be observed identically on the real Node"
    );
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// Exit cross-substrate tests
// ---------------------------------------------------------------------------

#[test]
fn exit_event_observed_on_stub() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let from_pid = Pid::new(Atom::known("sender@127.0.0.1"), 1, 0, 1);
    let reason = Term::Atom(Atom::known("shutdown"));
    let observations = drive_event(
        &mut stub,
        Atom::known("exit_host_stub"),
        SubstrateEvent::Exit {
            from: from_pid.clone(),
            reason: reason.clone(),
        },
    )
    .expect("drive_event on stub");
    assert_eq!(
        observations,
        vec![EchoObservation::Exit {
            from: from_pid,
            reason
        }],
        "Exit event must be observed identically on StubSubstrate"
    );
}

#[test]
fn exit_event_observed_on_real_node() {
    let config = NodeConfig {
        name: NodeName::parse("exit_node@127.0.0.1").expect("valid node name"),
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
    let from_pid = Pid::new(Atom::known("sender@127.0.0.1"), 1, 0, 1);
    let reason = Term::Atom(Atom::known("shutdown"));
    let observations = drive_event(
        &mut node,
        Atom::known("exit_host_node"),
        SubstrateEvent::Exit {
            from: from_pid.clone(),
            reason: reason.clone(),
        },
    )
    .expect("drive_event on node");
    assert_eq!(
        observations,
        vec![EchoObservation::Exit {
            from: from_pid,
            reason
        }],
        "Exit event must be observed identically on the real Node"
    );
    node.shutdown().unwrap();
}

// ---------------------------------------------------------------------------
// MonitorDown cross-substrate tests
// ---------------------------------------------------------------------------

#[test]
fn monitor_down_event_observed_on_stub() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let ref_ = Ref::new(Atom::known("stub@127.0.0.1"), 1, &[7, 0, 0]).expect("valid ref");
    let target = erly_node_substrate::MonitorDownTarget::Pid(Pid::new(
        Atom::known("other@127.0.0.1"),
        3,
        0,
        1,
    ));
    let reason = Term::Atom(Atom::known("noproc"));
    let observations = drive_event(
        &mut stub,
        Atom::known("mon_host_stub"),
        SubstrateEvent::MonitorDown {
            ref_: ref_.clone(),
            target: target.clone(),
            reason: reason.clone(),
        },
    )
    .expect("drive_event on stub");
    assert_eq!(
        observations,
        vec![EchoObservation::MonitorDown {
            ref_,
            target,
            reason
        }],
        "MonitorDown event must be observed identically on StubSubstrate"
    );
}

#[test]
fn monitor_down_event_observed_on_real_node() {
    let config = NodeConfig {
        name: NodeName::parse("mon_node@127.0.0.1").expect("valid node name"),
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
    let ref_ = Ref::new(Atom::known("mon_node@127.0.0.1"), 1, &[7, 0, 0]).expect("valid ref");
    let target = erly_node_substrate::MonitorDownTarget::Pid(Pid::new(
        Atom::known("other@127.0.0.1"),
        3,
        0,
        1,
    ));
    let reason = Term::Atom(Atom::known("noproc"));
    let observations = drive_event(
        &mut node,
        Atom::known("mon_host_node"),
        SubstrateEvent::MonitorDown {
            ref_: ref_.clone(),
            target: target.clone(),
            reason: reason.clone(),
        },
    )
    .expect("drive_event on node");
    assert_eq!(
        observations,
        vec![EchoObservation::MonitorDown {
            ref_,
            target,
            reason
        }],
        "MonitorDown event must be observed identically on the real Node"
    );
    node.shutdown().unwrap();
}
