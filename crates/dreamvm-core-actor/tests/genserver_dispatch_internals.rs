#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#[path = "support/substrate_conformance/mod.rs"]
mod substrate_conformance;

// Direct unit tests for `outcome_from_*` mappers and `classify`.
//
// These tests exercise the pure routing and reply-mapping primitives in
// isolation, without a full GenServer impl or drive loop. They serve as
// executable documentation of the expected mapping from each reply variant
// to its Outcome, and from each SubstrateEvent to its Dispatch.

use dreamvm_core_actor::genserver::{
    ApplyResult, CallReply, CastReply, Dispatch, InfoReply, Outcome, SysReply, apply_outcome,
    classify, outcome_from_call_reply, outcome_from_cast_reply, outcome_from_info_reply,
    outcome_from_sys_reply,
};
use dreamvm_core_actor::substrate::{GenCallEnvelope, GenCallTag, SpawnRequest, SubstrateEvent};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};
use substrate_conformance::{StubSubstrate, StubSubstrateOp};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn caller_pid() -> Pid {
    Pid::new(Atom::known("caller@stub"), 9, 0, 1)
}

fn tag_ref() -> Ref {
    Ref::new(Atom::known("caller@stub"), 1, &[42, 0, 0]).expect("valid ref")
}

fn test_envelope() -> GenCallEnvelope {
    GenCallEnvelope {
        from_pid: caller_pid(),
        tag: GenCallTag::Mref(tag_ref()),
        request: Term::Atom(Atom::known("ping")),
    }
}

fn assert_mref_tag(tag: &GenCallTag, expected: &Ref) {
    match tag {
        GenCallTag::Mref(actual) => assert_eq!(actual, expected),
        GenCallTag::Alias { alias_ref, .. } => {
            panic!("expected Mref tag, got Alias({alias_ref:?})")
        }
    }
}

fn normal() -> Term {
    Term::Atom(Atom::known("normal"))
}

fn ok() -> Term {
    Term::Atom(Atom::known("ok"))
}

// ---------------------------------------------------------------------------
// outcome_from_call_reply tests
// ---------------------------------------------------------------------------

/// CallReply::Reply propagates reply routing, reply, and state into
/// Outcome::Reply without retaining the request payload.
#[test]
fn outcome_from_call_reply_reply_carries_envelope_and_reply() {
    let envelope = test_envelope();
    let reply = CallReply::Reply {
        reply_term: ok(),
        state: 11u32,
    };
    let outcome = outcome_from_call_reply(reply, envelope.from_pid.clone(), envelope.tag.clone());
    match outcome {
        Outcome::Reply {
            envelope: env,
            reply_term,
            state,
        } => {
            assert_eq!(env.from_pid, envelope.from_pid, "from pid propagated");
            assert_mref_tag(&env.tag, &tag_ref());
            assert_eq!(
                env.request,
                Term::Nil,
                "reply routing does not retain the request"
            );
            assert_eq!(reply_term, ok());
            assert_eq!(state, 11u32);
        }
        _ => panic!("expected Outcome::Reply"),
    }
}

/// A reply-bearing hibernate sends the reply before returning the hibernate
/// instruction to the drive loop.
#[test]
fn reply_hibernate_replies_and_preserves_state() {
    let envelope = test_envelope();
    let outcome = outcome_from_call_reply(
        CallReply::ReplyHibernate {
            reply_term: ok(),
            state: 17u32,
        },
        envelope.from_pid.clone(),
        envelope.tag.clone(),
    );

    let mut stub = StubSubstrate::new("host@stub");
    let applied = apply_outcome(&mut stub, outcome);
    assert!(matches!(applied, ApplyResult::Hibernate(17)));
    assert!(stub.ops().into_iter().any(|op| {
        matches!(op, StubSubstrateOp::GenCallReply { to, reply }
            if to == envelope.from_pid && reply == ok())
    }));
}

/// Every no-reply callback family carries the same hibernate instruction.
#[test]
fn no_reply_hibernate_actions_map_to_hibernate_outcomes() {
    let envelope = test_envelope();
    let deferred = outcome_from_call_reply(
        CallReply::DeferHibernate {
            envelope: test_envelope(),
            state: 1u32,
        },
        envelope.from_pid,
        envelope.tag,
    );
    assert!(matches!(deferred, Outcome::Hibernate(1)));
    assert!(matches!(
        outcome_from_cast_reply(CastReply::Hibernate { state: 2u32 }),
        Outcome::Hibernate(2)
    ));
    assert!(matches!(
        outcome_from_info_reply(InfoReply::Hibernate { state: 3u32 }),
        Outcome::Hibernate(3)
    ));
}

/// CallReply::Stop propagates reply, reason, and state into StopWithReply.
#[test]
fn outcome_from_call_reply_stop_carries_envelope_and_reply() {
    let envelope = test_envelope();
    let reply = CallReply::Stop {
        reply_term: ok(),
        reason: normal(),
        state: 42u32,
    };
    let outcome = outcome_from_call_reply(reply, envelope.from_pid.clone(), envelope.tag.clone());
    match outcome {
        Outcome::StopWithReply {
            envelope: env,
            reply_term,
            reason,
            state,
        } => {
            assert_eq!(env.from_pid, envelope.from_pid, "envelope propagated");
            assert_eq!(reply_term, ok());
            assert_eq!(reason, normal());
            assert_eq!(state, 42u32);
        }
        _ => panic!("expected Outcome::StopWithReply"),
    }
}

/// CallReply::StopNoReply produces Outcome::StopNoReply -- no reply envelope.
#[test]
fn outcome_from_call_reply_stop_noreply_drops_envelope() {
    let envelope = test_envelope();
    let reply = CallReply::StopNoReply {
        reason: normal(),
        state: 99u32,
    };
    let outcome = outcome_from_call_reply(reply, envelope.from_pid, envelope.tag);
    match outcome {
        Outcome::StopNoReply { reason, state } => {
            assert_eq!(reason, normal());
            assert_eq!(state, 99u32);
        }
        _ => panic!("expected Outcome::StopNoReply"),
    }
}

/// CallReply::Defer produces Outcome::Continue; no reply is attached.
#[test]
fn outcome_from_call_reply_defer_drops_envelope() {
    let deferred_envelope = test_envelope();
    let reply_envelope = test_envelope();
    let reply = CallReply::Defer {
        envelope: deferred_envelope,
        state: 7u32,
    };
    let outcome = outcome_from_call_reply(reply, reply_envelope.from_pid, reply_envelope.tag);
    match outcome {
        Outcome::Continue(state) => assert_eq!(state, 7u32),
        _ => panic!("expected Outcome::Continue for Defer"),
    }
}

/// CastReply::Stop produces Outcome::Stop -- no envelope.
#[test]
fn outcome_from_cast_reply_stop_terminates_no_envelope() {
    let reply = CastReply::Stop {
        reason: normal(),
        state: 5u32,
    };
    let outcome = outcome_from_cast_reply(reply);
    match outcome {
        Outcome::Stop { reason, state } => {
            assert_eq!(reason, normal());
            assert_eq!(state, 5u32);
        }
        _ => panic!("expected Outcome::Stop"),
    }
}

/// InfoReply::Stop produces Outcome::Stop -- no envelope.
#[test]
fn outcome_from_info_reply_stop_terminates_no_envelope() {
    let reply = InfoReply::Stop {
        reason: normal(),
        state: 3u32,
    };
    let outcome = outcome_from_info_reply(reply);
    match outcome {
        Outcome::Stop { reason, state } => {
            assert_eq!(reason, normal());
            assert_eq!(state, 3u32);
        }
        _ => panic!("expected Outcome::Stop"),
    }
}

/// SysReply::Ignore produces Outcome::Continue -- no reply is sent.
#[test]
fn outcome_from_sys_reply_ignore_no_envelope() {
    let reply = SysReply::Ignore { state: 0u32 };
    let pid = caller_pid();
    let tag = GenCallTag::Mref(tag_ref());
    let outcome = outcome_from_sys_reply(reply, pid, tag);
    assert!(matches!(outcome, Outcome::Continue(0u32)));
}

/// SysReply::Reply reconstructs the reply envelope from the sys call fields.
#[test]
fn outcome_from_sys_reply_reply_reconstructs_envelope() {
    let reply = SysReply::Reply {
        reply_term: ok(),
        state: 19u32,
    };
    let pid = caller_pid();
    let expected_tag = tag_ref();
    let tag = GenCallTag::Mref(expected_tag.clone());
    let outcome = outcome_from_sys_reply(reply, pid.clone(), tag);
    match outcome {
        Outcome::SysReply {
            envelope,
            reply_term,
            state,
        } => {
            assert_eq!(envelope.from_pid, pid);
            assert_mref_tag(&envelope.tag, &expected_tag);
            assert_eq!(envelope.request, Term::Nil);
            assert_eq!(reply_term, ok());
            assert_eq!(state, 19u32);
        }
        _ => panic!("expected Outcome::SysReply"),
    }
}

// ---------------------------------------------------------------------------
// classify tests
// ---------------------------------------------------------------------------

/// classify(Exit) synthesises `{'EXIT', from_pid, reason}` and routes to Info.
#[test]
fn classify_exit_synthesizes_exit_tuple() {
    let from = Pid::new(Atom::known("other@host"), 2, 0, 1);
    let reason = Term::Atom(Atom::known("killed"));
    let event = SubstrateEvent::Exit {
        from: from.clone(),
        reason: reason.clone(),
    };
    let dispatch = classify(event);
    match dispatch {
        Dispatch::Info(msg) => match &msg {
            Term::Tuple(els) => {
                assert_eq!(els.len(), 3);
                assert_eq!(els[0], Term::Atom(Atom::known("EXIT")));
                assert_eq!(els[1], Term::Pid(from));
                assert_eq!(els[2], reason);
            }
            _ => panic!("expected Tuple for EXIT info message"),
        },
        _ => panic!("expected Dispatch::Info for Exit event"),
    }
}

/// classify(MonitorDown) synthesises `{'DOWN', Ref, process, Object, Reason}`.
#[test]
fn classify_monitor_down_synthesizes_down_tuple() {
    let ref_ = Ref::new(Atom::known("mon@host"), 1, &[1, 0, 0]).expect("valid ref");
    let target_pid = Pid::new(Atom::known("target@host"), 3, 0, 1);
    let target = dreamvm_core_actor::substrate::MonitorDownTarget::Pid(target_pid.clone());
    let reason = Term::Atom(Atom::known("noproc"));
    let event = SubstrateEvent::MonitorDown {
        ref_: ref_.clone(),
        target: target.clone(),
        reason: reason.clone(),
    };
    let dispatch = classify(event);
    match dispatch {
        Dispatch::Info(msg) => match &msg {
            Term::Tuple(els) => {
                assert_eq!(els.len(), 5);
                assert_eq!(els[0], Term::Atom(Atom::known("DOWN")));
                assert_eq!(els[1], Term::Reference(ref_));
                assert_eq!(els[2], Term::Atom(Atom::known("process")));
                assert_eq!(els[3], Term::Pid(target_pid));
                assert_eq!(els[4], reason);
            }
            _ => panic!("expected Tuple for DOWN info message"),
        },
        _ => panic!("expected Dispatch::Info for MonitorDown event"),
    }
}

/// classify(NodeUp) synthesises `{nodeup, Node}`.
#[test]
fn classify_node_up_synthesizes_nodeup() {
    let node = NodeName::parse("peer@host").expect("valid node name");
    let event = SubstrateEvent::NodeUp(node);
    let dispatch = classify(event);
    match dispatch {
        Dispatch::Info(msg) => match &msg {
            Term::Tuple(els) => {
                assert_eq!(els.len(), 2);
                assert_eq!(els[0], Term::Atom(Atom::known("nodeup")));
                assert_eq!(els[1], Term::Atom(Atom::known("peer@host")));
            }
            _ => panic!("expected Tuple for nodeup message"),
        },
        _ => panic!("expected Dispatch::Info for NodeUp event"),
    }
}

/// classify(NodeDown) synthesises `{nodedown, Node}`; reason is intentionally discarded.
///
/// `net_kernel:monitor_nodes/1` and `monitor_nodes/2` with `[]` deliver the
/// `{nodedown, Node}` two-tuple; any options argument at all, even `%{}`,
/// selects the three-field `{nodedown, Node, Info}` shape instead
/// (net_kernel.erl:504-530, OTP 29.1.2). Keeping `reason` here would diverge
/// from that two-tuple gen_server nodedown message shape.
#[test]
fn classify_node_down_synthesizes_nodedown_dropping_reason() {
    let node = NodeName::parse("peer@host").expect("valid node name");
    let reason = Term::Atom(Atom::known("net_tick_timeout"));
    let event = SubstrateEvent::NodeDown { node, reason };
    let dispatch = classify(event);
    match dispatch {
        Dispatch::Info(msg) => match &msg {
            Term::Tuple(els) => {
                // canonical {nodedown, Node} is a 2-tuple; reason is not present
                assert_eq!(els.len(), 2);
                assert_eq!(els[0], Term::Atom(Atom::known("nodedown")));
                assert_eq!(els[1], Term::Atom(Atom::known("peer@host")));
            }
            _ => panic!("expected Tuple for nodedown message"),
        },
        _ => panic!("expected Dispatch::Info for NodeDown event"),
    }
}

/// classify(SpawnRequest) returns Dispatch::Ignore.
///
/// A gen_server is not a spawn host; inbound SPAWN_REQUEST has no reply path
/// in the gen_server model and must not be forwarded to handle_info.
#[test]
fn classify_spawn_request_returns_ignore() {
    use dreamvm_core_actor::substrate::{SpawnMfa, SpawnOpts};
    let request = SpawnRequest {
        from: Pid::new(Atom::known("caller@host"), 1, 0, 1),
        ref_: Ref::new(Atom::known("req@host"), 1, &[1, 0, 0]).expect("valid ref"),
        group_leader: Pid::new(Atom::known("caller@host"), 2, 0, 1),
        mfa: SpawnMfa {
            module: Atom::known("mod"),
            function: Atom::known("fun"),
            arity: 0,
        },
        args: Term::Nil,
        opts: SpawnOpts {
            link: false,
            monitor: false,
            ..SpawnOpts::default()
        },
        trace_token: None,
    };
    let event = SubstrateEvent::SpawnRequest {
        request: Box::new(request),
    };
    assert!(matches!(classify(event), Dispatch::Ignore));
}

// ---------------------------------------------------------------------------
// apply_outcome tests for StopNoReply
// ---------------------------------------------------------------------------

/// apply_outcome(StopNoReply) returns ApplyResult::Stop with no reply sent
/// (and no process involved: the mapping touches nothing but the outcome).
#[test]
fn apply_outcome_stop_noreply_no_reply_sent() {
    let mut stub = StubSubstrate::new("host@stub");

    let outcome = Outcome::<u32>::StopNoReply {
        reason: normal(),
        state: 55u32,
    };
    let result = apply_outcome(&mut stub, outcome);

    // No GenCallReply ops must have been recorded.
    let reply_ops: Vec<_> = stub
        .ops()
        .into_iter()
        .filter(|op| matches!(op, StubSubstrateOp::GenCallReply { .. }))
        .collect();
    assert!(
        reply_ops.is_empty(),
        "StopNoReply must not send a reply; got ops: {reply_ops:?}"
    );

    match result {
        ApplyResult::Stop { reason, state } => {
            assert_eq!(reason, normal());
            assert_eq!(state, 55u32);
        }
        _ => panic!("expected ApplyResult::Stop"),
    }
}
