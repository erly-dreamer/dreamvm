#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#[path = "support/substrate_conformance/mod.rs"]
mod substrate_conformance;

// ADR-0034 spike proof: host code path over `StubSubstrate`.
//
// `drive_echo` is generic over `S: NodeSubstrate` and is the entry point
// through which every test in this file exercises the host.

use erly_etf::Term;
use dreamvm_core_actor::substrate::{
    GenCallEnvelope, GenCallTag, NodeSubstrate, SpawnMfa, SpawnOpts, SpawnRequest, SubstrateEvent,
    SystemMessage,
};
use substrate_conformance::{EchoHost, EchoObservation, StubSubstrate, StubSubstrateOp};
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

/// Drive one `GenCall` event through an `EchoHost`.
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
// GenCall substrate tests
// ---------------------------------------------------------------------------

#[test]
fn echo_host_runs_against_stub_substrate() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let envelope = echo_gen_call("caller@127.0.0.1", Term::Atom(Atom::known("hi")));
    let caller = envelope.from_pid.clone();

    let (pid, observations) = drive_echo(&mut stub, Atom::known("echo_server"), envelope)
        .expect("the host code path must succeed on the stub substrate");

    assert_eq!(stub.whereis(&Atom::known("echo_server")), Some(pid));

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

    assert_eq!(
        observations,
        vec![EchoObservation::GenCallReplied {
            reply: Term::Atom(Atom::known("hi"))
        }],
        "EchoHost must record a GenCallReplied observation"
    );
}

// ---------------------------------------------------------------------------
// Message substrate tests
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

// ---------------------------------------------------------------------------
// Exit substrate tests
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

// ---------------------------------------------------------------------------
// MonitorDown substrate tests
// ---------------------------------------------------------------------------

#[test]
fn monitor_down_event_observed_on_stub() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let ref_ = Ref::new(Atom::known("stub@127.0.0.1"), 1, &[7, 0, 0]).expect("valid ref");
    let target = dreamvm_core_actor::substrate::MonitorDownTarget::Pid(Pid::new(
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

// ---------------------------------------------------------------------------
// Cast substrate tests
// ---------------------------------------------------------------------------

#[test]
fn cast_event_observed_on_stub() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let msg = Term::Atom(Atom::known("cast_payload"));
    let observations = drive_event(
        &mut stub,
        Atom::known("cast_host_stub"),
        SubstrateEvent::Cast { msg: msg.clone() },
    )
    .expect("drive_event on stub");
    assert_eq!(
        observations,
        vec![EchoObservation::Cast(msg)],
        "Cast event must be observed identically on StubSubstrate"
    );
}

// ---------------------------------------------------------------------------
// SysCall substrate tests
// ---------------------------------------------------------------------------

fn get_state_syscall(caller_node: &str) -> SubstrateEvent {
    let from_pid = Pid::new(Atom::known(caller_node), 9, 0, 1);
    let mref = Ref::new(Atom::known(caller_node), 1, &[2, 0, 0]).expect("valid ref");
    SubstrateEvent::SysCall {
        from_pid,
        tag: GenCallTag::Mref(mref),
        message: SystemMessage::GetState,
    }
}

#[test]
fn syscall_event_replied_on_stub() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let caller = Pid::new(Atom::known("caller@127.0.0.1"), 9, 0, 1);
    let observations = drive_event(
        &mut stub,
        Atom::known("sys_host_stub"),
        get_state_syscall("caller@127.0.0.1"),
    )
    .expect("drive_event on stub");

    let reply = stub
        .ops()
        .into_iter()
        .find_map(|op| match op {
            StubSubstrateOp::GenCallReply { to, reply } => Some((to, reply)),
            _ => None,
        })
        .expect("the host must have answered the SysCall via reply_gen_call");
    assert_eq!(reply.0, caller, "sys reply addressed to the caller");
    assert_eq!(reply.1, Term::Atom(Atom::known("ok")));

    assert_eq!(
        observations,
        vec![EchoObservation::SysCallReplied {
            reply: Term::Atom(Atom::known("ok"))
        }],
        "SysCall must be answered and observed identically on StubSubstrate"
    );
}

// ---------------------------------------------------------------------------
// SpawnRequest substrate tests
// ---------------------------------------------------------------------------

fn spawn_request(peer_node: &str) -> SubstrateEvent {
    let from = Pid::new(Atom::known(peer_node), 11, 0, 1);
    let ref_ = Ref::new(Atom::known(peer_node), 1, &[3, 0, 0]).expect("valid ref");
    SubstrateEvent::SpawnRequest {
        request: Box::new(SpawnRequest {
            from: from.clone(),
            ref_,
            group_leader: from,
            mfa: SpawnMfa {
                module: Atom::known("erlang"),
                function: Atom::known("apply"),
                arity: 2,
            },
            args: Term::Nil,
            opts: SpawnOpts {
                link: false,
                monitor: true,
                ..SpawnOpts::default()
            },
            trace_token: None,
        }),
    }
}

#[test]
fn spawn_request_accepted_on_stub() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let before = stub.live_count();
    let observations = drive_event(
        &mut stub,
        Atom::known("spawn_host_stub"),
        spawn_request("peer@127.0.0.1"),
    )
    .expect("drive_event on stub");

    assert_eq!(
        stub.live_count(),
        before + 2,
        "host must have spawned a local child to accept the request"
    );
    let accepted = stub
        .ops()
        .into_iter()
        .find_map(|op| match op {
            StubSubstrateOp::SpawnReply { accepted, .. } => Some(accepted),
            _ => None,
        })
        .expect("the host must have replied to the spawn request");
    assert!(accepted, "host accepted the spawn request");

    assert_eq!(
        observations,
        vec![EchoObservation::SpawnRequestReplied { accepted: true }],
        "SpawnRequest must be accepted and observed identically on StubSubstrate"
    );
}

// ---------------------------------------------------------------------------
// NodeUp / NodeDown substrate tests
// ---------------------------------------------------------------------------

#[test]
fn node_up_event_observed_on_stub() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let peer = NodeName::parse("peer@127.0.0.1").expect("valid node name");
    let observations = drive_event(
        &mut stub,
        Atom::known("up_host_stub"),
        SubstrateEvent::NodeUp(peer.clone()),
    )
    .expect("drive_event on stub");
    assert_eq!(
        observations,
        vec![EchoObservation::NodeUp(peer)],
        "NodeUp event must be observed identically on StubSubstrate"
    );
}

#[test]
fn node_down_event_observed_on_stub() {
    let mut stub = StubSubstrate::new("stub@127.0.0.1");
    let peer = NodeName::parse("peer@127.0.0.1").expect("valid node name");
    let reason = Term::Atom(Atom::known("connection_closed"));
    let observations = drive_event(
        &mut stub,
        Atom::known("down_host_stub"),
        SubstrateEvent::NodeDown {
            node: peer.clone(),
            reason: reason.clone(),
        },
    )
    .expect("drive_event on stub");
    assert_eq!(
        observations,
        vec![EchoObservation::NodeDown { node: peer, reason }],
        "NodeDown event must be observed identically on StubSubstrate"
    );
}
