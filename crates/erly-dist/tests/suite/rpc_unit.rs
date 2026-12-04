//! Unit tests for the `Rpc` distribution state machine (`erly_dist::rpc`).
//!
//! Tests are organised by surface verb (`new`, `call`, `cast`, `on_event`,
//! `poll`) plus a handful of integration-shaped scenarios that walk a
//! request/reply round trip end-to-end. Each test names what it pins so
//! the next reader can spot drift between the test suite and the wire
//! shape it claims to validate.

use erly_dist::rpc::{
    ErpcReply, GenServerTarget, GleaderSlot, LocalCaller, Rpc, SpawnNotNegotiated, Status,
    ZeroCreation,
};
use erly_dist::{
    AltactTarget, DFlags, DistEvent, DistMessage, HandshakeIdentity, HandshakeRole, MonitorTarget,
    NodeDownReason, SpawnResult,
};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn local_caller() -> LocalCaller {
    LocalCaller::try_from_raw(NodeName::parse("erly@host").expect("valid node name"), 7)
        .expect("nonzero literal")
}

fn rpc() -> Rpc {
    Rpc::new(local_caller(), false)
}

fn rpc_with_spawn() -> Rpc {
    Rpc::new(local_caller(), true)
}

/// Extract the alias `Ref` from a `[alias | Mref]` improper list.
/// Panics if the term isn't exactly that shape; tests use it to walk
/// into encoded envelopes.
fn alias_ref(term: &Term) -> &Ref {
    let Term::List { elements, tail } = term else {
        panic!("expected improper list, got {term:?}");
    };
    assert_eq!(elements.len(), 1, "alias-tag list has one head element");
    let Term::Atom(head) = &elements[0] else {
        panic!("alias-tag head is not an atom: {:?}", elements[0]);
    };
    assert_eq!(head.as_str(), "alias", "alias-tag head must be 'alias'");
    let Term::Reference(ref_) = tail.as_ref() else {
        panic!("alias-tag tail is not a Reference: {tail:?}");
    };
    ref_
}

/// Build the inbound reply event the wire would deliver for a given
/// pending alias and reply payload.
fn reply_event(target: &Pid, alias: &Ref, reply: Term) -> DistEvent {
    let alias_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    DistEvent::Message(Box::new(DistMessage::Send {
        to: target.clone(),
        message: Term::Tuple(vec![alias_tag, reply]),
        trace_token: None,
    }))
}

// ---------------------------------------------------------------------------
// LocalCaller / ZeroCreation
// ---------------------------------------------------------------------------

/// `creation == 0` is the pre-distribution / local-encoding marker and is
/// not a valid distribution-tier caller identity. `TryFrom<&HandshakeIdentity>`
/// must reject it with `ZeroCreation`.
#[test]
fn local_caller_rejects_zero_creation() {
    let id = HandshakeIdentity::new(
        NodeName::parse("erly@host").expect("valid node name"),
        0,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let err = LocalCaller::try_from(&id).expect_err("zero creation must be rejected");
    assert!(
        matches!(err, ZeroCreation),
        "error must be ZeroCreation, got {err:?}"
    );
}

/// A non-zero creation produces a valid `LocalCaller` carrying the
/// handshake's node name and creation counter.
#[test]
fn local_caller_accepts_nonzero_creation() {
    let id = HandshakeIdentity::new(
        NodeName::parse("erly@host").expect("valid node name"),
        7,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let caller = LocalCaller::try_from(&id).expect("nonzero creation must be accepted");
    assert_eq!(caller.node.as_str(), "erly@host");
    assert_eq!(caller.creation.get(), 7);
}

// ---------------------------------------------------------------------------
// Rpc::new
// ---------------------------------------------------------------------------

#[test]
fn new_synthesises_self_pid_with_local_creation() {
    let r = rpc();
    let pid = r.self_pid();
    assert_eq!(pid.creation(), 7);
    assert_eq!(pid.node().as_str(), "erly@host");
}

/// Each `Rpc` is a distinct caller "process" on the node and must claim a
/// distinct pid -- a real node never hands two processes the same pid.
/// Previously every `Rpc` synthesised `<node.0.0>`, which collided across
/// the per-peer `Rpc`s a pool fan-out creates.
#[test]
fn distinct_rpcs_get_distinct_self_pids() {
    let a = rpc();
    let b = rpc();
    assert_ne!(
        (a.self_pid().id(), a.self_pid().serial()),
        (b.self_pid().id(), b.self_pid().serial()),
        "two Rpcs on the same node must not share a pid"
    );
}

/// The Node-bound construction path supplies a real, Node-allocated pid;
/// `with_self_pid` must bind it verbatim instead of synthesising one.
#[test]
fn with_self_pid_binds_the_supplied_pid() {
    let supplied = Pid::new(Atom::from_utf8(b"erly@host").expect("atom"), 42, 3, 7);
    let r = Rpc::with_self_pid(local_caller(), false, supplied.clone());
    assert_eq!(r.self_pid(), &supplied);
}

/// Even with the same injected `self_pid`, two `Rpc`s draw independent
/// reference namespaces from the global counter, so their alias refs differ.
#[test]
fn with_self_pid_keeps_distinct_reference_namespaces() {
    fn call_alias(msg: &DistMessage) -> Ref {
        let DistMessage::RegSend { message, .. } = msg else {
            panic!("expected RegSend, got {msg:?}");
        };
        let Term::Tuple(top) = message else {
            panic!("envelope not a tuple");
        };
        let Term::Tuple(from_with_alias) = &top[1] else {
            panic!("second element not a tuple");
        };
        alias_ref(&from_with_alias[1]).clone()
    }

    let supplied = Pid::new(Atom::from_utf8(b"erly@host").expect("atom"), 1, 0, 7);
    let mut a = Rpc::with_self_pid(local_caller(), false, supplied.clone());
    let mut b = Rpc::with_self_pid(local_caller(), false, supplied);
    let (_, ma) = a.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (_, mb) = b.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    assert_ne!(
        call_alias(&ma),
        call_alias(&mb),
        "injected-pid Rpcs must still emit distinct alias refs"
    );
}

/// References must be unique across `Rpc`s, like node-wide `make_ref/0` --
/// two `Rpc`s issuing their first call must not emit the same alias ref.
#[test]
fn distinct_rpcs_emit_distinct_reference_namespaces() {
    // Extract the alias `Ref` from a `$gen_call` RegSend envelope:
    // {'$gen_call', {Pid, [alias|Ref]}, Request}.
    fn call_alias(msg: &DistMessage) -> Ref {
        let DistMessage::RegSend { message, .. } = msg else {
            panic!("expected RegSend, got {msg:?}");
        };
        let Term::Tuple(top) = message else {
            panic!("envelope not a tuple");
        };
        let Term::Tuple(from_with_alias) = &top[1] else {
            panic!("second element not a tuple");
        };
        alias_ref(&from_with_alias[1]).clone()
    }

    let mut a = rpc();
    let mut b = rpc();
    let (_, msg_a) = a.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (_, msg_b) = b.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    assert_ne!(
        call_alias(&msg_a),
        call_alias(&msg_b),
        "two Rpcs must not emit colliding alias refs"
    );
}

// ---------------------------------------------------------------------------
// Rpc::call -- envelope shape
// ---------------------------------------------------------------------------

#[test]
fn call_emits_reg_send_to_rex_with_self_pid_from() {
    let mut r = rpc();
    let (_id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let DistMessage::RegSend { from, to_name, .. } = msg else {
        panic!("call should emit DistMessage::RegSend, got {msg:?}");
    };
    assert_eq!(&from, r.self_pid());
    assert_eq!(to_name.as_str(), "rex");
}

#[test]
fn call_envelope_is_three_tuple_starting_with_gen_call_atom() {
    let mut r = rpc();
    let (_id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    assert_eq!(top.len(), 3, "gen_call envelope is a 3-tuple");
    let Term::Atom(tag) = &top[0] else {
        panic!("envelope tag must be atom");
    };
    assert_eq!(tag.as_str(), "$gen_call");
}

#[test]
fn call_envelope_second_element_is_from_with_alias_tag() {
    let mut r = rpc();
    let (_id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(from_with_alias) = &top[1] else {
        panic!("envelope's second element must be a tuple {{From, Tag}}");
    };
    assert_eq!(from_with_alias.len(), 2);
    let Term::Pid(from) = &from_with_alias[0] else {
        panic!("from must be a Pid");
    };
    assert_eq!(from, r.self_pid());
    // Walks the [alias | Mref] improper list; assertions inside.
    let _ = alias_ref(&from_with_alias[1]);
}

#[test]
fn call_envelope_third_element_carries_module_function_args_gleader() {
    let mut r = rpc();
    let module = Atom::known("lists");
    let function = Atom::known("sum");
    let args = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::Nil),
    };
    let (_id, msg) = r.call(module.clone(), function.clone(), args.clone());
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be a tuple {{call, M, F, A, Gleader}}");
    };
    assert_eq!(request.len(), 5);
    let Term::Atom(tag) = &request[0] else {
        panic!("request tag must be atom");
    };
    assert_eq!(tag.as_str(), "call");
    assert_eq!(request[1], Term::Atom(module));
    assert_eq!(request[2], Term::Atom(function));
    assert_eq!(request[3], args);
    let Term::Pid(gleader) = &request[4] else {
        panic!("Gleader slot must be a Pid");
    };
    assert_eq!(gleader, r.self_pid());
}

#[test]
fn call_with_default_gleader_set_uses_it_in_request_tuple_4() {
    // set_default_gleader(Some(pid)) replaces the self_pid fallback in
    // the Gleader slot of subsequent call envelopes. Required so the
    // peer-side rex worker inherits a responsive group leader and
    // anything it spawns (eprof gen_server) plus anything that
    // captures group_leader() (fprof) writes IO to a real io server.
    let mut r = rpc();
    let real_gleader = Pid::new(Atom::known("peer@host"), 42, 0, 1);
    r.set_default_gleader(Some(real_gleader.clone()));
    let (_id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be {{call, M, F, A, Gleader}}");
    };
    let Term::Pid(gleader) = &request[4] else {
        panic!("Gleader slot must be a Pid");
    };
    assert_eq!(gleader, &real_gleader);
    assert_ne!(gleader, r.self_pid());
}

#[test]
fn call_with_default_gleader_cleared_falls_back_to_self_pid() {
    // set_default_gleader(None) restores the historical default (self_pid).
    let mut r = rpc();
    r.set_default_gleader(Some(Pid::new(Atom::known("peer@host"), 42, 0, 1)));
    r.set_default_gleader(None);
    let (_id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be {{call, M, F, A, Gleader}}");
    };
    let Term::Pid(gleader) = &request[4] else {
        panic!("Gleader slot must be a Pid");
    };
    assert_eq!(gleader, r.self_pid());
}

#[test]
fn call_with_gleader_overrides_the_default_gleader() {
    // The explicit `_with_gleader` argument always wins over the default,
    // so consumers can route a single call's IO to a different process
    // without disturbing the session-wide default.
    let mut r = rpc();
    let session_default = Pid::new(Atom::known("peer@host"), 42, 0, 1);
    let per_call_override = Pid::new(Atom::known("peer@host"), 99, 0, 1);
    r.set_default_gleader(Some(session_default.clone()));
    let (_id, msg) = r.call_with_gleader(
        GleaderSlot::Pid(per_call_override.clone()),
        Atom::known("erlang"),
        Atom::known("node"),
        Term::Nil,
    );
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be {{call, M, F, A, Gleader}}");
    };
    let Term::Pid(gleader) = &request[4] else {
        panic!("Gleader slot must be a Pid");
    };
    assert_eq!(gleader, &per_call_override);
    assert_ne!(gleader, &session_default);
}

#[test]
fn each_call_synthesises_a_fresh_alias_reference() {
    let mut r = rpc();
    let (_id_a, msg_a) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (_id_b, msg_b) = r.call(Atom::known("erlang"), Atom::known("nodes"), Term::Nil);
    let alias_a = extract_alias(&msg_a).clone();
    let alias_b = extract_alias(&msg_b).clone();
    assert_ne!(
        alias_a, alias_b,
        "successive calls must use distinct aliases"
    );
}

fn extract_alias(msg: &DistMessage) -> &Ref {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(top) = message else {
        panic!("expected envelope tuple");
    };
    let Term::Tuple(from_with_alias) = &top[1] else {
        panic!("expected from-with-alias tuple");
    };
    alias_ref(&from_with_alias[1])
}

// ---------------------------------------------------------------------------
// Rpc::cast -- envelope shape
// ---------------------------------------------------------------------------

#[test]
fn cast_emits_reg_send_to_rex_with_two_tuple_envelope() {
    let r = rpc();
    let msg = r.cast(
        Atom::known("erlang"),
        Atom::known("garbage_collect"),
        Term::Nil,
    );
    let DistMessage::RegSend {
        from,
        to_name,
        message,
        ..
    } = msg
    else {
        panic!("cast should emit DistMessage::RegSend");
    };
    assert_eq!(&from, r.self_pid());
    assert_eq!(to_name.as_str(), "rex");

    let Term::Tuple(top) = &message else {
        panic!("cast envelope must be a tuple");
    };
    assert_eq!(top.len(), 2, "gen_cast envelope is a 2-tuple");
    let Term::Atom(tag) = &top[0] else {
        panic!("envelope tag must be atom");
    };
    assert_eq!(tag.as_str(), "$gen_cast");
}

#[test]
fn cast_request_inner_tuple_is_cast_module_function_args_gleader() {
    let r = rpc();
    let module = Atom::known("erlang");
    let function = Atom::known("garbage_collect");
    let args = Term::Nil;
    let msg = r.cast(module.clone(), function.clone(), args.clone());
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("expected tuple");
    };
    let Term::Tuple(request) = &top[1] else {
        panic!("inner request must be tuple");
    };
    assert_eq!(request.len(), 5);
    let Term::Atom(tag) = &request[0] else {
        panic!("request tag must be atom");
    };
    assert_eq!(tag.as_str(), "cast");
    assert_eq!(request[1], Term::Atom(module));
    assert_eq!(request[2], Term::Atom(function));
    assert_eq!(request[3], args);
    let Term::Pid(gleader) = &request[4] else {
        panic!("Gleader slot must be a Pid");
    };
    assert_eq!(gleader, r.self_pid());
}

#[test]
fn cast_does_not_register_pending_state() {
    // A baseline machine with no cast allocates the first pending id for
    // its first call; a machine that ran a cast first must allocate the
    // same first id, proving the cast consumed no id slot.
    let mut baseline = rpc();
    let (expected_id, _) = baseline.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);

    let mut r = rpc();
    let _ = r.cast(
        Atom::known("erlang"),
        Atom::known("garbage_collect"),
        Term::Nil,
    );
    let (id, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    assert_eq!(id, expected_id, "cast must not consume a pending-id slot");
    let after_cast_then_call_status = r.poll(id);
    assert_eq!(after_cast_then_call_status, Status::Pending);
}

// ---------------------------------------------------------------------------
// Rpc::on_event -- AliasSend match path (real OTP shape)
// ---------------------------------------------------------------------------

/// Build the inbound reply event the wire would deliver via `DOP_ALIAS_SEND`
/// (the canonical OTP gen_server-reply path; see `gen.erl:549-550`).
///
/// Wire shape: `{33, FromPid, AliasRef}` + payload `{[alias|AliasRef], Reply}`.
fn alias_send_reply_event(from: &Pid, alias: &Ref, reply: Term) -> DistEvent {
    let alias_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    DistEvent::Message(Box::new(DistMessage::AliasSend {
        from: from.clone(),
        alias: alias.clone(),
        message: Term::Tuple(vec![alias_tag, reply]),
        trace_token: None,
    }))
}

#[test]
fn on_event_matches_alias_send_reply() {
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    // The remote rex's pid -- arbitrary; on_event ignores AliasSend.from.
    let rex_pid = Pid::new(Atom::known("target@host"), 100, 0, 1);
    let event = alias_send_reply_event(&rex_pid, &alias, Term::Atom(Atom::known("erly@host")));
    assert_eq!(r.on_event(event), Some(id));
}

#[test]
fn on_event_alias_send_transitions_to_ready_with_reply() {
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let rex_pid = Pid::new(Atom::known("target@host"), 100, 0, 1);
    let reply = Term::Atom(Atom::known("erly@host"));
    r.on_event(alias_send_reply_event(&rex_pid, &alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn on_event_alias_send_ignores_unknown_alias() {
    let mut r = rpc();
    let (_id, _msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let rex_pid = Pid::new(Atom::known("target@host"), 100, 0, 1);
    let stranger = Ref::new(Atom::known("erly@host"), 7, &[999, 0, 1]).unwrap();
    let event = alias_send_reply_event(&rex_pid, &stranger, Term::Nil);
    assert_eq!(r.on_event(event), None);
}

/// Build the inbound reply event a modern OTP-28+ peer delivers via
/// `DOP_ALTACT_SIG_SEND` (op 37) when `DFLAG_ALTACT_SIG` is negotiated -- the
/// alias-targeted reply path that replaces `DOP_ALIAS_SEND`.
///
/// Wire shape: `{37, Flags(ALIAS), FromPid, AliasRef}` + payload
/// `{[alias|AliasRef], Reply}`.
fn altact_alias_reply_event(from: &Pid, alias: &Ref, reply: Term) -> DistEvent {
    let alias_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    DistEvent::Message(Box::new(DistMessage::AltactSigSend {
        from: from.clone(),
        to: AltactTarget::Alias(alias.clone()),
        is_exit: false,
        prio: false,
        payload: Term::Tuple(vec![alias_tag, reply]),
        trace_token: None,
    }))
}

#[test]
fn on_event_matches_altact_alias_reply() {
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let rex_pid = Pid::new(Atom::known("target@host"), 100, 0, 1);
    let event = altact_alias_reply_event(&rex_pid, &alias, Term::Atom(Atom::known("erly@host")));
    assert_eq!(r.on_event(event), Some(id));
}

#[test]
fn on_event_altact_alias_reply_transitions_to_ready_with_reply() {
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let rex_pid = Pid::new(Atom::known("target@host"), 100, 0, 1);
    let reply = Term::Atom(Atom::known("erly@host"));
    r.on_event(altact_alias_reply_event(&rex_pid, &alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn on_event_altact_exit_signal_is_not_a_reply() {
    // An ALTACT exit signal (is_exit=true) to our alias is not a call reply;
    // on_event must ignore it and leave the pending call unresolved.
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let alias_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    let event = DistEvent::Message(Box::new(DistMessage::AltactSigSend {
        from: Pid::new(Atom::known("target@host"), 100, 0, 1),
        to: AltactTarget::Alias(alias),
        is_exit: true,
        prio: false,
        payload: Term::Tuple(vec![alias_tag, Term::Atom(Atom::known("killed"))]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(event), None);
    assert!(matches!(r.poll(id), Status::Pending));
}

#[test]
fn on_event_alias_send_ignores_message_with_wrong_alias_atom() {
    let mut r = rpc();
    let (_id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let rex_pid = Pid::new(Atom::known("target@host"), 100, 0, 1);
    // Improper list `[bogus | Mref]` instead of `[alias | Mref]`.
    let bad_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("bogus"))],
        tail: Box::new(Term::Reference(alias)),
    };
    let event = DistEvent::Message(Box::new(DistMessage::AliasSend {
        from: rex_pid,
        alias: extract_alias(&msg).clone(),
        message: Term::Tuple(vec![bad_tag, Term::Nil]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(event), None);
}

#[test]
fn on_event_alias_send_rejects_inner_ref_mismatched_with_wire_alias() {
    // Defense-in-depth: if a peer sends `{[alias|RefA], Reply}` over
    // ALIAS_SEND with wire-alias = RefB, our match must reject. OTP's
    // gen.erl:549-550 always emits inner-ref == wire-alias, so any
    // mismatch is a peer protocol error and must not match a pending.
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let real_alias = extract_alias(&msg).clone();
    let other_ref = Ref::new(Atom::known("erly@host"), 7, &[42, 0, 1]).unwrap();
    let rex_pid = Pid::new(Atom::known("target@host"), 100, 0, 1);

    // Wire alias = real_alias, but the [alias|...] envelope wraps other_ref.
    let bad_envelope = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(other_ref)),
    };
    let event = DistEvent::Message(Box::new(DistMessage::AliasSend {
        from: rex_pid,
        alias: real_alias,
        message: Term::Tuple(vec![bad_envelope, Term::Atom(Atom::known("reply"))]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(event), None);
    // Pending must remain unmatched.
    assert_eq!(r.poll(id), Status::Pending);
}

// ---------------------------------------------------------------------------
// Rpc::on_event -- legacy Send match path
// ---------------------------------------------------------------------------

#[test]
fn on_event_matches_pending_alias_and_returns_the_pending_id() {
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let event = reply_event(&pid, &alias, Term::Atom(Atom::known("erly@host")));
    let matched = r.on_event(event);
    assert_eq!(matched, Some(id));
}

#[test]
fn on_event_transitions_pending_to_ready_with_reply_term() {
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let reply = Term::Atom(Atom::known("erly@host"));
    r.on_event(reply_event(&pid, &alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Status::Ready, got {other:?}"),
    }
}

#[test]
fn on_event_ignores_send_to_a_different_pid() {
    let mut r = rpc();
    let (_id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let other_pid = Pid::new(Atom::known("other@host"), 0, 0, 7);
    let event = reply_event(&other_pid, &alias, Term::Nil);
    assert_eq!(r.on_event(event), None);
}

#[test]
fn on_event_ignores_send_with_proper_list_first_element() {
    let mut r = rpc();
    let (_id, _msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let pid = r.self_pid().clone();
    // Build a Send whose message is `{[alias], Reply}` -- proper list,
    // not the improper `[alias | Mref]` shape.
    let proper_list = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Nil),
    };
    let event = DistEvent::Message(Box::new(DistMessage::Send {
        to: pid,
        message: Term::Tuple(vec![proper_list, Term::Nil]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(event), None);
}

#[test]
fn on_event_ignores_send_with_unknown_alias() {
    let mut r = rpc();
    let (_id, _msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let pid = r.self_pid().clone();
    let stranger = Ref::new(Atom::known("erly@host"), 7, &[999, 0, 1]).unwrap();
    let event = reply_event(&pid, &stranger, Term::Nil);
    assert_eq!(r.on_event(event), None);
}

#[test]
fn on_event_ignores_non_send_dist_event() {
    let mut r = rpc();
    let _ = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let event = DistEvent::Tick;
    assert_eq!(r.on_event(event), None);
}

#[test]
fn on_event_silently_drops_a_duplicate_reply_for_the_same_alias() {
    // A second reply arriving for an already-matched alias must be a
    // silent no-op: it must not return the PendingId again, must not
    // overwrite the stored Ready term, and must not panic. The
    // contract is "alias_index removal happens on first match"; this
    // test pins it.
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let first = r.on_event(reply_event(&pid, &alias, Term::Atom(Atom::known("first"))));
    assert_eq!(first, Some(id));
    let second = r.on_event(reply_event(&pid, &alias, Term::Atom(Atom::known("second"))));
    assert_eq!(second, None);
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, Term::Atom(Atom::known("first"))),
        other => panic!("expected Ready(first), got {other:?}"),
    }
}

#[test]
fn on_event_ignores_message_whose_first_alias_atom_is_wrong() {
    let mut r = rpc();
    let (_id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    // Improper list `[bogus | Mref]` instead of `[alias | Mref]`.
    let bad_tag = Term::List {
        elements: vec![Term::Atom(Atom::known("bogus"))],
        tail: Box::new(Term::Reference(alias)),
    };
    let event = DistEvent::Message(Box::new(DistMessage::Send {
        to: pid,
        message: Term::Tuple(vec![bad_tag, Term::Nil]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(event), None);
}

// ---------------------------------------------------------------------------
// Rpc::poll -- status transitions
// ---------------------------------------------------------------------------

#[test]
fn poll_returns_pending_for_unmatched_call() {
    let mut r = rpc();
    let (id, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    assert_eq!(r.poll(id), Status::Pending);
}

#[test]
fn poll_returns_ready_then_unknown_after_one_read() {
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    r.on_event(reply_event(
        &pid,
        &alias,
        Term::Atom(Atom::known("erly@host")),
    ));
    assert!(matches!(r.poll(id), Status::Ready(_)));
    assert_eq!(r.poll(id), Status::Unknown);
}

#[test]
fn poll_returns_unknown_for_never_issued_id() {
    // Build an Rpc, observe its next id slot, then poll a stale value
    // that would never have been issued by this Rpc.
    let mut r = rpc();
    let (issued, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let _ = issued;
    // We don't have a ctor for arbitrary PendingId; round-trip through
    // a poll-after-clear instead: poll-after-ready clears it, second poll
    // is the never-issued case.
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    r.on_event(reply_event(&pid, &alias, Term::Nil));
    assert!(matches!(r.poll(id), Status::Ready(_)));
    assert_eq!(r.poll(id), Status::Unknown);
}

// ---------------------------------------------------------------------------
// Multi-call interleaving (the case the alias index exists for)
// ---------------------------------------------------------------------------

#[test]
fn two_concurrent_calls_match_independently_in_either_order() {
    let mut r = rpc();
    let (id_a, msg_a) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (id_b, msg_b) = r.call(Atom::known("erlang"), Atom::known("nodes"), Term::Nil);
    let alias_a = extract_alias(&msg_a).clone();
    let alias_b = extract_alias(&msg_b).clone();
    let pid = r.self_pid().clone();

    // Reply to b first.
    r.on_event(reply_event(&pid, &alias_b, Term::Nil));
    assert_eq!(r.poll(id_a), Status::Pending);
    assert!(matches!(r.poll(id_b), Status::Ready(_)));

    // Then a.
    r.on_event(reply_event(
        &pid,
        &alias_a,
        Term::Atom(Atom::known("erly@host")),
    ));
    match r.poll(id_a) {
        Status::Ready(t) => assert_eq!(t, Term::Atom(Atom::known("erly@host"))),
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn pending_ids_do_not_repeat() {
    let mut r = rpc();
    let (id1, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (id2, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (id3, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    assert_ne!(id1, id2);
    assert_ne!(id2, id3);
    assert_ne!(id1, id3);
}

// ---------------------------------------------------------------------------
// Rpc::block_call -- envelope shape
// ---------------------------------------------------------------------------

#[test]
fn block_call_emits_reg_send_to_rex_with_block_call_tag() {
    let mut r = rpc();
    let (_id, msg) = r.block_call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let DistMessage::RegSend {
        from,
        to_name,
        message,
        ..
    } = msg
    else {
        panic!("block_call should emit DistMessage::RegSend, got {msg:?}");
    };
    assert_eq!(&from, r.self_pid());
    assert_eq!(to_name.as_str(), "rex");

    // Outer envelope: {'$gen_call', {Pid, [alias|Ref]}, {block_call, M, F, A, Pid}}
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    assert_eq!(top.len(), 3, "gen_call envelope is a 3-tuple");
    let Term::Atom(tag) = &top[0] else {
        panic!("envelope tag must be atom");
    };
    assert_eq!(tag.as_str(), "$gen_call");

    // Inner request: {block_call, M, F, A, Pid}
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be request tuple");
    };
    assert_eq!(request.len(), 5);
    let Term::Atom(req_tag) = &request[0] else {
        panic!("request tag must be atom");
    };
    assert_eq!(req_tag.as_str(), "block_call", "block_call request tag");
    assert_eq!(request[1], Term::Atom(Atom::known("erlang")));
    assert_eq!(request[2], Term::Atom(Atom::known("node")));
    let Term::Pid(gleader) = &request[4] else {
        panic!("Gleader slot must be a Pid");
    };
    assert_eq!(gleader, r.self_pid());
}

#[test]
fn block_call_registers_pending_state_and_polls_correctly() {
    let mut r = rpc();
    let (id, msg) = r.block_call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    assert_eq!(r.poll(id), Status::Pending);

    // Deliver a reply using the alias from the block_call message.
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let reply = Term::Atom(Atom::known("reply_value"));
    r.on_event(reply_event(&pid, &alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Ready after reply, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Rpc::call_with_gleader -- envelope shape
// ---------------------------------------------------------------------------

#[test]
fn call_with_gleader_places_supplied_pid_in_gleader_slot() {
    let mut r = rpc();
    let gleader = Pid::new(Atom::known("io@host"), 42, 0, 3);
    let (_id, msg) = r.call_with_gleader(
        GleaderSlot::Pid(gleader.clone()),
        Atom::known("lists"),
        Atom::known("reverse"),
        Term::Nil,
    );
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be request tuple");
    };
    assert_eq!(request.len(), 5);
    let Term::Atom(req_tag) = &request[0] else {
        panic!("request tag must be atom");
    };
    assert_eq!(req_tag.as_str(), "call");
    let Term::Pid(gleader_in_msg) = &request[4] else {
        panic!("Gleader slot must be a Pid");
    };
    // Gleader is the supplied pid, not self_pid.
    assert_eq!(gleader_in_msg, &gleader);
    assert_ne!(gleader_in_msg, r.self_pid());
}

#[test]
fn call_with_gleader_registers_pending_and_polls_correctly() {
    let mut r = rpc();
    let gleader = Pid::new(Atom::known("io@host"), 1, 0, 1);
    let (id, msg) = r.call_with_gleader(
        GleaderSlot::Pid(gleader),
        Atom::known("erlang"),
        Atom::known("now"),
        Term::Nil,
    );
    assert_eq!(r.poll(id), Status::Pending);

    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let reply = Term::Atom(Atom::known("ok"));
    r.on_event(reply_event(&pid, &alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Ready, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Rpc::block_call_with_gleader -- envelope shape
// ---------------------------------------------------------------------------

#[test]
fn block_call_with_gleader_places_supplied_pid_in_gleader_slot() {
    let mut r = rpc();
    let gleader = Pid::new(Atom::known("io@host"), 42, 0, 3);
    let (_id, msg) = r.block_call_with_gleader(
        GleaderSlot::Pid(gleader.clone()),
        Atom::known("lists"),
        Atom::known("reverse"),
        Term::Nil,
    );
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be request tuple");
    };
    assert_eq!(request.len(), 5);
    let Term::Atom(req_tag) = &request[0] else {
        panic!("request tag must be atom");
    };
    assert_eq!(req_tag.as_str(), "block_call", "request tag is block_call");
    let Term::Pid(gleader_in_msg) = &request[4] else {
        panic!("Gleader slot must be a Pid");
    };
    // Gleader is the supplied pid, not self_pid.
    assert_eq!(gleader_in_msg, &gleader);
    assert_ne!(gleader_in_msg, r.self_pid());
}

#[test]
fn block_call_with_gleader_registers_pending_and_polls_correctly() {
    let mut r = rpc();
    let gleader = Pid::new(Atom::known("io@host"), 1, 0, 1);
    let (id, msg) = r.block_call_with_gleader(
        GleaderSlot::Pid(gleader),
        Atom::known("erlang"),
        Atom::known("now"),
        Term::Nil,
    );
    assert_eq!(r.poll(id), Status::Pending);

    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let reply = Term::Atom(Atom::known("ok"));
    r.on_event(reply_event(&pid, &alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Ready, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// GleaderSlot::SendStdoutToCaller -- wire encoding
// ---------------------------------------------------------------------------

#[test]
fn call_with_gleader_send_stdout_to_caller_encodes_two_tuple_in_gleader_slot() {
    // OTP rpc.erl:179-189 (handle_call): when Gleader is
    // {send_stdout_to_caller, CallerPid}, rex passes the 2-tuple to
    // set_group_leader/1 (rpc.erl:327) which spawns a dedicated
    // cnode_call_group_leader process that routes stdout to CallerPid.
    // We must put the 2-tuple on the wire, not the bare pid.
    let mut r = rpc();
    let caller_pid = Pid::new(Atom::known("caller@host"), 99, 0, 2);
    let (_id, msg) = r.call_with_gleader(
        GleaderSlot::SendStdoutToCaller(caller_pid.clone()),
        Atom::known("io"),
        Atom::known("format"),
        Term::Nil,
    );
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be request tuple");
    };
    assert_eq!(request.len(), 5);
    // Gleader slot is {send_stdout_to_caller, CallerPid} -- a 2-tuple, not a bare Pid.
    let Term::Tuple(gl_tuple) = &request[4] else {
        panic!(
            "Gleader slot must be a 2-tuple for SendStdoutToCaller, got {:?}",
            request[4]
        );
    };
    assert_eq!(gl_tuple.len(), 2, "gleader tuple is a 2-tuple");
    let Term::Atom(tag) = &gl_tuple[0] else {
        panic!("gleader tuple head must be an atom");
    };
    assert_eq!(tag.as_str(), "send_stdout_to_caller");
    let Term::Pid(embedded_pid) = &gl_tuple[1] else {
        panic!("gleader tuple second element must be a Pid");
    };
    assert_eq!(embedded_pid, &caller_pid);
}

#[test]
fn block_call_with_gleader_send_stdout_to_caller_encodes_two_tuple_in_gleader_slot() {
    // Same shape validation as above but for block_call.
    let mut r = rpc();
    let caller_pid = Pid::new(Atom::known("caller@host"), 77, 0, 1);
    let (_id, msg) = r.block_call_with_gleader(
        GleaderSlot::SendStdoutToCaller(caller_pid.clone()),
        Atom::known("io"),
        Atom::known("format"),
        Term::Nil,
    );
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be request tuple");
    };
    assert_eq!(request.len(), 5);
    let Term::Atom(req_tag) = &request[0] else {
        panic!("request tag must be atom");
    };
    assert_eq!(req_tag.as_str(), "block_call");
    let Term::Tuple(gl_tuple) = &request[4] else {
        panic!(
            "Gleader slot must be a 2-tuple for SendStdoutToCaller, got {:?}",
            request[4]
        );
    };
    assert_eq!(gl_tuple.len(), 2);
    let Term::Atom(tag) = &gl_tuple[0] else {
        panic!("gleader tuple head must be an atom");
    };
    assert_eq!(tag.as_str(), "send_stdout_to_caller");
    let Term::Pid(embedded_pid) = &gl_tuple[1] else {
        panic!("gleader tuple second element must be a Pid");
    };
    assert_eq!(embedded_pid, &caller_pid);
}

#[test]
fn call_with_gleader_pid_variant_still_encodes_bare_pid() {
    // GleaderSlot::Pid must encode identically to the pre-enum plain-Pid behaviour.
    let mut r = rpc();
    let gl_pid = Pid::new(Atom::known("io@host"), 42, 0, 3);
    let (_id, msg) = r.call_with_gleader(
        GleaderSlot::Pid(gl_pid.clone()),
        Atom::known("lists"),
        Atom::known("reverse"),
        Term::Nil,
    );
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = &message else {
        panic!("envelope must be a tuple");
    };
    let Term::Tuple(request) = &top[2] else {
        panic!("third element must be request tuple");
    };
    let Term::Pid(gleader_in_msg) = &request[4] else {
        panic!(
            "GleaderSlot::Pid must encode as a bare Pid, got {:?}",
            request[4]
        );
    };
    assert_eq!(gleader_in_msg, &gl_pid);
}

// ---------------------------------------------------------------------------
// Rpc::on_disconnect -- flush pending state
// ---------------------------------------------------------------------------

#[test]
fn on_disconnect_returns_all_pending_ids_and_empties_state() {
    let mut r = rpc();
    let (id_a, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (id_b, _) = r.call(Atom::known("erlang"), Atom::known("nodes"), Term::Nil);
    // cast registers no pending state; included to confirm it does not interfere.
    let _ = r.cast(
        Atom::known("erlang"),
        Atom::known("garbage_collect"),
        Term::Nil,
    );

    let drained = r.on_disconnect();
    // Two calls registered; cast registered nothing.
    assert_eq!(drained.len(), 2, "on_disconnect drains both pending calls");
    assert!(drained.contains(&id_a));
    assert!(drained.contains(&id_b));

    // After disconnect, polling any id returns Unknown.
    assert_eq!(r.poll(id_a), Status::Unknown);
    assert_eq!(r.poll(id_b), Status::Unknown);
}

#[test]
fn on_disconnect_drains_awaiting_but_preserves_ready_replies() {
    let mut r = rpc();
    let (id_awaiting, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (id_ready, msg_ready) = r.call(Atom::known("erlang"), Atom::known("nodes"), Term::Nil);

    // Deliver a reply for id_ready so it transitions to Ready before the
    // disconnect, WITHOUT polling it (polling would consume it).
    let alias = extract_alias(&msg_ready).clone();
    let pid = r.self_pid().clone();
    r.on_event(reply_event(&pid, &alias, Term::Nil));
    // Now: id_awaiting is Awaiting, id_ready is Ready (reply already arrived).

    let drained = r.on_disconnect();
    // Only the still-awaiting entry is drained (resolved to NodeDown). The
    // Ready entry is preserved -- a reply that already arrived is still
    // delivered, mirroring OTP's gen:call reply-arm-before-noconnection-DOWN.
    assert_eq!(
        drained,
        vec![id_awaiting],
        "only the awaiting entry is drained"
    );

    // The awaiting call becomes NodeDown (Unknown on poll).
    assert_eq!(r.poll(id_awaiting), Status::Unknown);
    // The reply that arrived is still delivered, not lost to the disconnect.
    assert!(
        matches!(r.poll(id_ready), Status::Ready(_)),
        "a reply that arrived before disconnect must still be delivered"
    );
}

#[test]
fn on_disconnect_on_empty_state_returns_empty_vec() {
    let mut r = rpc();
    let ids = r.on_disconnect();
    assert!(ids.is_empty(), "disconnect on empty state yields empty vec");
}

#[test]
fn on_disconnect_returns_ids_in_ascending_order() {
    let mut r = rpc();
    let (id_first, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (id_second, _) = r.call(Atom::known("erlang"), Atom::known("nodes"), Term::Nil);
    let (id_third, _) = r.call(Atom::known("erlang"), Atom::known("timestamp"), Term::Nil);
    let drained = r.on_disconnect();
    assert_eq!(drained, vec![id_first, id_second, id_third]);
}

// ---------------------------------------------------------------------------
// Rpc::on_event with DistEvent::Closed -- drains pending state internally
// ---------------------------------------------------------------------------

#[test]
fn on_event_closed_drains_pending_state_and_polls_return_unknown() {
    let mut r = rpc();
    let (id_a, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let (id_b, _) = r.call(Atom::known("erlang"), Atom::known("nodes"), Term::Nil);

    let pending = r.on_event(DistEvent::Closed {
        reason: NodeDownReason::ConnectionClosed,
    });
    assert!(
        pending.is_none(),
        "Closed event matches no specific pending id; got {pending:?}"
    );

    // Both pending ids should now resolve to Unknown -- the natural
    // signal for "peer went down mid-call" that `drive_pending`-style
    // loops surface as `NodeDown`.
    assert_eq!(r.poll(id_a), Status::Unknown);
    assert_eq!(r.poll(id_b), Status::Unknown);
}

#[test]
fn on_event_closed_on_empty_state_is_a_noop_with_unknown_for_unknown_ids() {
    let mut r = rpc();
    let pending = r.on_event(DistEvent::Closed {
        reason: NodeDownReason::ConnectionClosed,
    });
    assert!(pending.is_none());
}

#[test]
fn close_reason_is_none_until_closed_event_observed() {
    let r = rpc();
    assert!(r.close_reason().is_none());
}

#[test]
fn close_reason_is_set_after_closed_event_and_carries_reason() {
    let mut r = rpc();
    let _ = r.on_event(DistEvent::Closed {
        reason: NodeDownReason::NetTickTimeout,
    });
    assert_eq!(r.close_reason(), Some(&NodeDownReason::NetTickTimeout));
}

#[test]
fn close_reason_keeps_first_reason_when_multiple_close_events_observed() {
    // Adapters are documented to emit Closed exactly once, but defending
    // against a misbehaving adapter is cheap and the first reason is the
    // genuine cause -- subsequent ones are noise.
    let mut r = rpc();
    let _ = r.on_event(DistEvent::Closed {
        reason: NodeDownReason::NetTickTimeout,
    });
    let _ = r.on_event(DistEvent::Closed {
        reason: NodeDownReason::ConnectionClosed,
    });
    assert_eq!(r.close_reason(), Some(&NodeDownReason::NetTickTimeout));
}

// ---------------------------------------------------------------------------
// Rpc::server_call -- wire shape and reply matching
// ---------------------------------------------------------------------------

#[test]
fn server_call_emits_reg_send_with_two_tuple_message() {
    let mut r = rpc();
    let reply_wrapper = Term::Atom(Atom::known("my_tag"));
    let msg = Term::Atom(Atom::known("ping"));
    let (_id, dist_msg) = r.server_call(Atom::known("my_server"), reply_wrapper, msg);

    let DistMessage::RegSend {
        from,
        to_name,
        message,
        ..
    } = dist_msg
    else {
        panic!("server_call must emit RegSend, got {dist_msg:?}");
    };
    assert_eq!(&from, r.self_pid(), "from is self_pid");
    assert_eq!(to_name.as_str(), "my_server", "to_name is server_name");

    let Term::Tuple(elems) = &message else {
        panic!("message must be a tuple, got {message:?}");
    };
    assert_eq!(elems.len(), 2, "message is a 2-tuple {{self_pid, msg}}");
    assert_eq!(
        &elems[0],
        &Term::Pid(r.self_pid().clone()),
        "message[0] is self_pid"
    );
    assert_eq!(
        elems[1],
        Term::Atom(Atom::known("ping")),
        "message[1] is the user msg"
    );
}

#[test]
fn server_call_reply_matched_by_reply_wrapper_in_three_tuple() {
    let mut r = rpc();
    let reply_wrapper = Term::Atom(Atom::known("my_tag"));
    let (id, _dist_msg) = r.server_call(Atom::known("my_server"), reply_wrapper.clone(), Term::Nil);
    assert_eq!(r.poll(id), Status::Pending);

    // Deliver the reply: {reply_wrapper, node, pong}
    let node = Term::Atom(Atom::known("fake_node@host"));
    let pong = Term::Atom(Atom::known("pong"));
    let pid = r.self_pid().clone();
    let reply_event = DistEvent::Message(Box::new(DistMessage::Send {
        to: pid,
        message: Term::Tuple(vec![reply_wrapper, node, pong.clone()]),
        trace_token: None,
    }));
    let matched = r.on_event(reply_event);
    assert_eq!(
        matched,
        Some(id),
        "on_event must match the server_call pending"
    );
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, pong, "reply is the third element"),
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn server_call_ignores_reply_with_wrong_wrapper() {
    let mut r = rpc();
    let reply_wrapper = Term::Atom(Atom::known("my_tag"));
    let (id, _) = r.server_call(Atom::known("my_server"), reply_wrapper, Term::Nil);

    let pid = r.self_pid().clone();
    let wrong_wrapper = Term::Atom(Atom::known("wrong_tag"));
    let event = DistEvent::Message(Box::new(DistMessage::Send {
        to: pid,
        message: Term::Tuple(vec![wrong_wrapper, Term::Nil, Term::Nil]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(event), None, "wrong wrapper must not match");
    assert_eq!(r.poll(id), Status::Pending, "pending still waiting");
}

// ---------------------------------------------------------------------------
// Rpc::gen_server_call -- wire shape
// ---------------------------------------------------------------------------

#[test]
fn gen_server_call_named_emits_reg_send_with_gen_call_envelope() {
    let mut r = rpc();
    let request = Term::Atom(Atom::known("state"));
    let (_id, msg) = r.gen_server_call(
        GenServerTarget::Named(Atom::known("my_gs")),
        request.clone(),
    );

    let DistMessage::RegSend {
        from,
        to_name,
        message,
        ..
    } = msg
    else {
        panic!("gen_server_call Named must emit RegSend, got {msg:?}");
    };
    assert_eq!(&from, r.self_pid());
    assert_eq!(to_name.as_str(), "my_gs");

    let Term::Tuple(top) = &message else {
        panic!("envelope must be tuple");
    };
    assert_eq!(top.len(), 3);
    let Term::Atom(label) = &top[0] else {
        panic!("top[0] must be atom");
    };
    assert_eq!(label.as_str(), "$gen_call");
    // top[1]: {self_pid, [alias|Ref]}
    // top[2]: request
    assert_eq!(top[2], request);
}

#[test]
fn gen_server_call_pid_emits_send_with_gen_call_envelope() {
    let mut r = rpc();
    let target_pid = Pid::new(Atom::known("remote@host"), 42, 0, 3);
    let request = Term::Atom(Atom::known("state"));
    let (_id, msg) = r.gen_server_call(GenServerTarget::Pid(target_pid.clone()), request.clone());

    let DistMessage::Send { to, message, .. } = msg else {
        panic!("gen_server_call Pid must emit Send, got {msg:?}");
    };
    assert_eq!(to, target_pid, "Send target is the supplied pid");

    let Term::Tuple(top) = &message else {
        panic!("envelope must be tuple");
    };
    assert_eq!(top.len(), 3);
    let Term::Atom(label) = &top[0] else {
        panic!("top[0] must be atom");
    };
    assert_eq!(label.as_str(), "$gen_call");
    assert_eq!(top[2], request);
}

#[test]
fn gen_server_call_reply_matched_via_alias_mref() {
    let mut r = rpc();
    let (id, msg) = r.gen_server_call(GenServerTarget::Named(Atom::known("my_gs")), Term::Nil);
    assert_eq!(r.poll(id), Status::Pending);

    // Extract the alias from the envelope.
    let DistMessage::RegSend { message, .. } = &msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = message else {
        panic!("expected tuple");
    };
    let Term::Tuple(from_with_alias) = &top[1] else {
        panic!("expected from-with-alias");
    };
    let gen_alias = alias_ref(&from_with_alias[1]).clone();

    let pid = r.self_pid().clone();
    let reply = Term::Atom(Atom::known("ok"));
    r.on_event(reply_event(&pid, &gen_alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Ready, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Rpc::erpc_call -- wire shape and reply matching
// ---------------------------------------------------------------------------

#[test]
fn erpc_call_requires_spawn_negotiated() {
    let mut r = rpc(); // spawn_negotiated = false
    let err = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect_err("erpc_call must fail without spawn_negotiated");
    assert!(
        matches!(err, SpawnNotNegotiated),
        "error must be SpawnNotNegotiated, got {err:?}"
    );
}

#[test]
fn erpc_call_emits_spawn_request_to_erpc_execute_call() {
    let mut r = rpc_with_spawn();
    let (_id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        from,
        group_leader,
        module,
        function,
        arity,
        ..
    } = &msg
    else {
        panic!("erpc_call must emit SpawnRequest, got {msg:?}");
    };
    assert_eq!(from, r.self_pid(), "from is self_pid");
    assert_eq!(group_leader, r.self_pid(), "gl is self_pid");
    assert_eq!(module.as_str(), "erpc");
    assert_eq!(function.as_str(), "execute_call");
    assert_eq!(*arity, 4u32);
}

#[test]
fn erpc_call_arg_list_has_result_ref_module_function_args() {
    let mut r = rpc_with_spawn();
    let module = Atom::known("erlang");
    let function = Atom::known("node");
    let args: Vec<Term> = vec![];
    let (_id, msg) = r
        .erpc_call(module.clone(), function.clone(), args)
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { arg_list, .. } = &msg else {
        panic!("expected SpawnRequest");
    };
    let Term::List { elements, .. } = arg_list else {
        panic!("arg_list must be a proper list, got {arg_list:?}");
    };
    assert_eq!(elements.len(), 4, "arg_list must have 4 elements");
    assert!(
        matches!(&elements[0], Term::Reference(_)),
        "arg_list[0] is result_ref (Reference)"
    );
    assert_eq!(elements[1], Term::Atom(module), "arg_list[1] is module");
    assert_eq!(elements[2], Term::Atom(function), "arg_list[2] is function");
    assert!(
        matches!(&elements[3], Term::List { .. } | Term::Nil),
        "arg_list[3] is the arg list"
    );
}

#[test]
fn erpc_call_options_include_only_monitor_on_the_wire() {
    // Wire-shape pin: OTP's spawn_request/4 BIF strips local-control options
    // (`{reply, ...}`, `reply_tag`) before they hit the wire (`dist.c:5959`).
    // For erpc:call/4 the source-level options are `[{reply, error_only},
    // monitor]`, but the wire carries `[monitor]` only. `Rpc` mirrors
    // this exactly so the encoded SpawnRequest is byte-for-byte equivalent
    // to what OTP emits.
    let mut r = rpc_with_spawn();
    let (_id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { options, .. } = &msg else {
        panic!("expected SpawnRequest");
    };

    use erly_dist::SpawnOption;
    let options = options.options().expect("erpc emits a proper opts list");
    let has_monitor = options.iter().any(|o| matches!(o, SpawnOption::Monitor));
    assert!(has_monitor, "options must include Monitor");

    // Negative: `{reply, _}` must NOT appear on the wire. Pins the OTP
    // BIF-strip behaviour discovered in the second-pass review.
    let has_reply_option = options.iter().any(|o| {
        let SpawnOption::Other(Term::Tuple(elems)) = o else {
            return false;
        };
        elems.len() == 2 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "reply")
    });
    assert!(
        !has_reply_option,
        "options must NOT include {{reply, _}} on the wire (OTP BIF strips it); got: {options:?}"
    );
}

#[test]
fn erpc_call_with_group_leader_does_not_add_opts_tuple() {
    // Regression: `ErpcOptions::group_leader` must flow ONLY into the
    // dedicated `group_leader` field of the SpawnRequest control tuple,
    // never as a `{group_leader, Pid}` 2-tuple in the spawn-options list.
    //
    // OTP's `erts_parse_spawn_opts` (erl_process.c:12222-12434) does not
    // recognise `group_leader` as a valid spawn-option key: every 2-tuple
    // whose key is not in the small enumerated set (`priority`, `link`,
    // `monitor`, `max_heap_size`, `min_heap_size`, `reply`, `reply_tag`,
    // `message_queue_data`, `async_dist`, ...) falls through to
    // `result = -1` (the badopt rail at line 12418). `dist.c:2931-2935`
    // maps that to `am_badopt`, and the peer responds with
    // `SpawnReply{error, badopt}` -- the spawn never runs.
    //
    // The correct wire location for the override is the SpawnRequest
    // control tuple's dedicated `group_leader` field (filled by OTP from
    // the caller's `group_leader()` at `dist.c:6128-6130`); the opts list
    // never carries it.
    let gl = Pid::new(Atom::known("peer@host"), 42, 0, 1);
    let mut r = rpc_with_spawn();
    let options = erly_dist::rpc::ErpcOptions {
        group_leader: Some(gl.clone()),
        ..erly_dist::rpc::ErpcOptions::default()
    };
    let (_id, msg) = r
        .erpc_call_with_options(Atom::known("erlang"), Atom::known("node"), vec![], &options)
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        group_leader,
        options: spawn_opts,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest, got {msg:?}");
    };

    // Dedicated control-tuple field carries the override.
    assert_eq!(
        group_leader, &gl,
        "SpawnRequest.group_leader (control-tuple field) must carry the override"
    );

    // Opts list must NOT contain a `{group_leader, _}` 2-tuple. There is
    // deliberately no typed variant for one -- OTP has no such spawn
    // option -- so the only representation to rule out is a raw
    // `SpawnOption::Other(Term::Tuple([atom, pid]))`.
    use erly_dist::SpawnOption;
    let spawn_opts = spawn_opts.options().expect("erpc emits a proper opts list");
    let has_gl_opt = spawn_opts.iter().any(|o| match o {
        SpawnOption::Other(Term::Tuple(elems)) => {
            elems.len() == 2 && matches!(&elems[0], Term::Atom(a) if a.as_str() == "group_leader")
        }
        _ => false,
    });
    assert!(
        !has_gl_opt,
        "opts list must NOT include {{group_leader, _}} (OTP rejects with badopt); got: {spawn_opts:?}"
    );
}

#[test]
fn erpc_call_with_link_adds_link_option() {
    // `ErpcOptions::link = true` must place `SpawnOption::Link` in the wire
    // options list. OTP's `erts_parse_spawn_opts` recognises `link` as a bare
    // atom and sets up the link on spawn (`erl_process.c:12270-12271`).
    let mut r = rpc_with_spawn();
    let options = erly_dist::rpc::ErpcOptions {
        link: true,
        ..erly_dist::rpc::ErpcOptions::default()
    };
    let (_id, msg) = r
        .erpc_call_with_options(Atom::known("erlang"), Atom::known("node"), vec![], &options)
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        options: spawn_opts,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest, got {msg:?}");
    };

    use erly_dist::SpawnOption;
    let spawn_opts = spawn_opts.options().expect("erpc emits a proper opts list");
    let has_link = spawn_opts.iter().any(|o| matches!(o, SpawnOption::Link));
    assert!(
        has_link,
        "SpawnOption::Link must appear in opts when ErpcOptions::link is true; got: {spawn_opts:?}"
    );
}

#[test]
fn erpc_call_with_priority_adds_priority_option() {
    // `ErpcOptions::priority = Some(Atom)` must place `SpawnOption::Priority`
    // in the wire options list. OTP recognises `{priority, Atom}` as a valid
    // spawn-option 2-tuple (`erl_process.c:12280-12289`).
    let mut r = rpc_with_spawn();
    let options = erly_dist::rpc::ErpcOptions {
        priority: Some(Atom::known("low")),
        ..erly_dist::rpc::ErpcOptions::default()
    };
    let (_id, msg) = r
        .erpc_call_with_options(Atom::known("erlang"), Atom::known("node"), vec![], &options)
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        options: spawn_opts,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest, got {msg:?}");
    };

    use erly_dist::SpawnOption;
    let spawn_opts = spawn_opts.options().expect("erpc emits a proper opts list");
    let has_priority = spawn_opts
        .iter()
        .any(|o| matches!(o, SpawnOption::Priority(_)));
    assert!(
        has_priority,
        "SpawnOption::Priority(_) must appear in opts when ErpcOptions::priority is Some; got: {spawn_opts:?}"
    );
}

#[test]
fn erpc_call_with_max_heap_size_adds_max_heap_size_option() {
    // `ErpcOptions::max_heap_size = Some(n)` must place `SpawnOption::MaxHeapSize(n)`
    // in the wire options list. OTP recognises `{max_heap_size, N}` as a valid
    // spawn-option 2-tuple (`erl_process.c:12292-12303`).
    let mut r = rpc_with_spawn();
    let options = erly_dist::rpc::ErpcOptions {
        max_heap_size: Some(1024),
        ..erly_dist::rpc::ErpcOptions::default()
    };
    let (_id, msg) = r
        .erpc_call_with_options(Atom::known("erlang"), Atom::known("node"), vec![], &options)
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        options: spawn_opts,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest, got {msg:?}");
    };

    use erly_dist::SpawnOption;
    let spawn_opts = spawn_opts.options().expect("erpc emits a proper opts list");
    let has_mhs = spawn_opts
        .iter()
        .any(|o| matches!(o, SpawnOption::MaxHeapSize(1024)));
    assert!(
        has_mhs,
        "SpawnOption::MaxHeapSize(1024) must appear in opts when ErpcOptions::max_heap_size is Some(1024); got: {spawn_opts:?}"
    );
}

#[test]
fn erpc_call_request_id_and_result_ref_are_distinct_refs() {
    let mut r = rpc_with_spawn();
    let (_id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        request_id,
        arg_list,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest");
    };
    let Term::List { elements, .. } = arg_list else {
        panic!("arg_list must be a list");
    };
    let Term::Reference(result_ref) = &elements[0] else {
        panic!("arg_list[0] must be a Reference");
    };
    assert_ne!(
        request_id, result_ref,
        "request_id and result_ref must be distinct references"
    );
}

#[test]
fn erpc_call_registers_pending_in_awaiting_spawn_state() {
    let mut r = rpc_with_spawn();
    let (id, _msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");
    assert_eq!(r.poll(id), Status::Pending);
}

#[test]
fn erpc_call_monitor_p_exit_with_return_resolves_to_ready() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        request_id,
        arg_list,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest");
    };
    let Term::List { elements, .. } = arg_list else {
        panic!("arg_list must be a list");
    };
    let result_ref = elements[0].clone();

    // Synthesise a MonitorPExit with {result_ref, return, fake_node@host}
    use erly_dist::MonitorTarget;
    let worker_pid = Pid::new(Atom::known("fake_node@host"), 42, 0, 1);
    let reason = Term::Tuple(vec![
        result_ref,
        Term::Atom(Atom::known("return")),
        Term::Atom(Atom::known("fake_node@host")),
    ]);
    let event = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(worker_pid),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason: reason.clone(),
    }));

    let matched = r.on_event(event);
    assert_eq!(matched, Some(id), "MonitorPExit must resolve the pending");

    match r.poll(id) {
        Status::Ready(t) => {
            let erpc_reply = ErpcReply::parse(t);
            assert!(
                matches!(erpc_reply, ErpcReply::Return(_)),
                "must parse to Return, got {erpc_reply:?}"
            );
        }
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn erpc_call_spawn_reply_error_resolves_to_ready() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { request_id, .. } = &msg else {
        panic!("expected SpawnRequest");
    };

    use erly_dist::SpawnReplyFlags;
    let event = DistEvent::Message(Box::new(DistMessage::SpawnReply {
        request_id: request_id.clone(),
        to: r.self_pid().clone(),
        flags: SpawnReplyFlags::from_raw(0),
        result: SpawnResult::Error(Atom::known("badarg")),
        trace_token: None,
    }));

    let matched = r.on_event(event);
    assert_eq!(
        matched,
        Some(id),
        "SpawnReply::Error must resolve the pending"
    );
    assert!(matches!(r.poll(id), Status::Ready(_)));
}

#[test]
fn erpc_call_spawn_reply_spawned_advances_to_awaiting_execute() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { request_id, .. } = &msg else {
        panic!("expected SpawnRequest");
    };

    let worker_pid = Pid::new(Atom::known("fake_node@host"), 99, 0, 1);
    use erly_dist::SpawnReplyFlags;
    let event = DistEvent::Message(Box::new(DistMessage::SpawnReply {
        request_id: request_id.clone(),
        to: r.self_pid().clone(),
        flags: SpawnReplyFlags::from_raw(0),
        result: SpawnResult::Spawned(worker_pid),
        trace_token: None,
    }));

    // SpawnReply::Spawned should NOT resolve the pending.
    let matched = r.on_event(event);
    assert_eq!(matched, None, "SpawnReply::Spawned must not resolve yet");
    assert_eq!(r.poll(id), Status::Pending, "still pending after Spawned");

    // The pending must have transitioned AwaitingSpawn -> AwaitingExecute.
    // Without this assertion, a regression that skipped the state advance
    // would also pass (poll() returns Pending for both states).
    assert_eq!(
        r.debug_pending_variant(id),
        Some("AwaitingExecute"),
        "Spawned must advance the pending to AwaitingExecute"
    );
}

/// A second `SpawnReply::Spawned` for the same `request_id` (e.g. a
/// peer-protocol violation: the spec says exactly one) must NOT destroy
/// the entry. The previous shape unconditionally `remove()`d the
/// pending, then re-inserted only if the let-pattern matched
/// `AwaitingSpawn` -- a duplicate `Spawned` against an entry already
/// advanced to `AwaitingExecute` therefore silently destroyed it,
/// leaving `spawn_index` pointing at an orphan slot. Revert the
/// match-on-remove to the `if let Some(...) = remove(...)` shape and
/// this test fires.
#[test]
fn erpc_call_duplicate_spawned_does_not_destroy_pending() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { request_id, .. } = &msg else {
        panic!("expected SpawnRequest");
    };
    let request_id = request_id.clone();
    let self_pid = r.self_pid().clone();

    use erly_dist::SpawnReplyFlags;
    let worker_pid = Pid::new(Atom::known("fake_node@host"), 99, 0, 1);
    let make_spawned = || {
        DistEvent::Message(Box::new(DistMessage::SpawnReply {
            request_id: request_id.clone(),
            to: self_pid.clone(),
            flags: SpawnReplyFlags::from_raw(0),
            result: SpawnResult::Spawned(worker_pid.clone()),
            trace_token: None,
        }))
    };

    // First Spawned: advances to AwaitingExecute.
    let _ = r.on_event(make_spawned());
    assert_eq!(r.debug_pending_variant(id), Some("AwaitingExecute"));

    // Second Spawned (duplicate / late): must NOT destroy the entry.
    let _ = r.on_event(make_spawned());
    assert_eq!(
        r.debug_pending_variant(id),
        Some("AwaitingExecute"),
        "duplicate Spawned must leave the entry intact"
    );
}

#[test]
fn erpc_call_payload_monitor_p_exit_resolves_like_monitor_p_exit() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        request_id,
        arg_list,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest");
    };
    let Term::List { elements, .. } = arg_list else {
        panic!("arg_list must be a list");
    };
    let result_ref = elements[0].clone();

    use erly_dist::MonitorTarget;
    let worker_pid = Pid::new(Atom::known("fake_node@host"), 42, 0, 1);
    let reason = Term::Tuple(vec![
        result_ref,
        Term::Atom(Atom::known("return")),
        Term::Atom(Atom::known("ok")),
    ]);
    let event = DistEvent::Message(Box::new(DistMessage::PayloadMonitorPExit {
        from: MonitorTarget::Pid(worker_pid),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason,
    }));

    let matched = r.on_event(event);
    assert_eq!(matched, Some(id));
    assert!(matches!(r.poll(id), Status::Ready(_)));
}

// ---------------------------------------------------------------------------
// Rpc::erpc_cast -- wire shape
// ---------------------------------------------------------------------------

#[test]
fn erpc_cast_requires_spawn_negotiated() {
    let mut r = rpc(); // spawn_negotiated = false
    let err = r
        .erpc_cast(
            Atom::known("erlang"),
            Atom::known("garbage_collect"),
            vec![],
        )
        .expect_err("erpc_cast must fail without spawn_negotiated");
    assert!(matches!(err, SpawnNotNegotiated));
}

#[test]
fn erpc_cast_emits_spawn_request_with_empty_options_matching_otp_wire() {
    // Wire-shape pin: OTP's `erpc:cast/4` source passes `[{reply, no}]` to
    // `spawn_request/4`, but the BIF strips that option locally
    // (`dist.c:5959`) before the SpawnRequest hits the wire. The wire
    // OTP emits has an EMPTY options list. `Rpc` mirrors this exactly.
    let mut r = rpc_with_spawn();
    let msg = r
        .erpc_cast(
            Atom::known("erlang"),
            Atom::known("garbage_collect"),
            vec![],
        )
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        module,
        function,
        arity,
        options,
        ..
    } = &msg
    else {
        panic!("erpc_cast must emit SpawnRequest, got {msg:?}");
    };
    assert_eq!(module.as_str(), "erpc");
    assert_eq!(function.as_str(), "execute_cast");
    assert_eq!(*arity, 3u32);
    assert!(
        options
            .options()
            .expect("erpc emits a proper opts list")
            .is_empty(),
        "erpc_cast wire options must be empty (OTP BIF strips {{reply, no}}); got: {options:?}"
    );
}

#[test]
fn erpc_cast_arg_list_has_three_elements_no_result_ref() {
    let mut r = rpc_with_spawn();
    let msg = r
        .erpc_cast(
            Atom::known("erlang"),
            Atom::known("garbage_collect"),
            vec![],
        )
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { arg_list, .. } = &msg else {
        panic!("expected SpawnRequest");
    };
    let Term::List { elements, .. } = arg_list else {
        panic!("arg_list must be a list");
    };
    assert_eq!(
        elements.len(),
        3,
        "erpc_cast arg_list: [module, function, args]"
    );
    assert_eq!(elements[0], Term::Atom(Atom::known("erlang")));
    assert_eq!(elements[1], Term::Atom(Atom::known("garbage_collect")));
}

// ---------------------------------------------------------------------------
// Rpc::cancel -- cancellation semantics
// ---------------------------------------------------------------------------

#[test]
fn cancel_pending_returns_pending_and_entry_is_gone() {
    let mut r = rpc();
    let (id, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    assert_eq!(r.cancel(id), Status::Pending);
    // After cancel, the entry is removed; polling returns Unknown.
    assert_eq!(r.poll(id), Status::Unknown);
}

#[test]
fn cancel_ready_returns_ready_and_entry_is_gone() {
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    r.on_event(reply_event(&pid, &alias, Term::Atom(Atom::known("reply"))));
    // Reply arrived but not yet polled.
    let status = r.cancel(id);
    assert!(
        matches!(status, Status::Ready(_)),
        "cancel on Ready must return Ready, got {status:?}"
    );
    // After cancel, the entry is removed; polling returns Unknown.
    assert_eq!(r.poll(id), Status::Unknown);
}

#[test]
fn cancel_unknown_id_returns_unknown() {
    let mut r = rpc();
    let (id, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    // Cancel once: removes the entry.
    r.cancel(id);
    // Second cancel: no entry; returns Unknown.
    assert_eq!(r.cancel(id), Status::Unknown);
}

#[test]
fn double_cancel_legacy_then_late_reply_is_dropped_not_resurrected() {
    // After cancel, the alias_index entry is cleaned. A late inbound reply
    // for the same alias finds no index entry and is silently dropped via the
    // `?`-early-return in the correlator. The second cancel is a no-op that
    // returns Unknown because the entry is already gone.
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();

    // Cancel twice. Both calls succeed; the second returns Unknown (no entry).
    r.cancel(id);
    r.cancel(id);

    // Late reply must be silently dropped (alias_index has no entry for alias).
    let matched = r.on_event(reply_event(&pid, &alias, Term::Atom(Atom::known("reply"))));
    assert_eq!(
        matched, None,
        "late reply after cancel must be dropped (alias index cleaned)"
    );
    assert_eq!(r.poll(id), Status::Unknown);
}

#[test]
fn double_cancel_erpc_then_late_monitor_exit_is_dropped_not_resurrected() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        request_id,
        arg_list,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest");
    };
    let Term::List { elements, .. } = arg_list else {
        panic!();
    };
    let result_ref = elements[0].clone();

    // Double-cancel.
    r.cancel(id);
    r.cancel(id);

    use erly_dist::MonitorTarget;
    let worker_pid = Pid::new(Atom::known("fake_node@host"), 1, 0, 1);
    let reason = Term::Tuple(vec![
        result_ref,
        Term::Atom(Atom::known("return")),
        Term::Atom(Atom::known("ok")),
    ]);
    let event = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(worker_pid),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason,
    }));
    let matched = r.on_event(event);
    assert_eq!(
        matched, None,
        "late MonitorPExit after double-cancel must be dropped"
    );
    assert_eq!(r.poll(id), Status::Unknown);
}

#[test]
fn monitor_p_exit_with_mismatched_result_ref_is_dropped_and_pending_intact() {
    // Regression: the scope doc mandates that the embedded result_ref in the
    // monitor-exit reason tuple be checked against the entry's stored
    // result_ref. A mismatched ref means the event is malformed or carries
    // someone else's reply -- drop it without resolving the pending.
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        request_id,
        arg_list,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest");
    };
    // The entry's stored result_ref is the reference embedded in the request
    // payload (erpc.erl's result clauses match it exactly).
    let Term::List { elements, .. } = arg_list else {
        panic!("arg_list must be a list");
    };
    let result_ref = elements[0].clone();

    // Build a reason tuple with a *different* Reference in slot 0.
    let bogus_ref = Ref::new(Atom::known("fake_node@host"), 1, &[42, 0, 1]).unwrap();
    let reason = Term::Tuple(vec![
        Term::Reference(bogus_ref),
        Term::Atom(Atom::known("return")),
        Term::Atom(Atom::known("ok")),
    ]);

    use erly_dist::MonitorTarget;
    let worker_pid = Pid::new(Atom::known("fake_node@host"), 1, 0, 1);
    let event = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(worker_pid.clone()),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason,
    }));
    let matched = r.on_event(event);
    assert_eq!(
        matched, None,
        "MonitorPExit with mismatched result_ref must be dropped"
    );
    // Pending stays awaiting; a subsequent well-formed reply must still
    // resolve it, proving the dropped event did not poison the entry.
    assert_eq!(r.poll(id), Status::Pending);

    let good_reason = Term::Tuple(vec![
        result_ref,
        Term::Atom(Atom::known("return")),
        Term::Atom(Atom::known("ok")),
    ]);
    let good_event = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(worker_pid),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason: good_reason,
    }));
    assert_eq!(
        r.on_event(good_event),
        Some(id),
        "the subsequent well-formed reply must resolve the still-pending call"
    );
    match r.poll(id) {
        Status::Ready(t) => {
            // The raw state machine delivers the reason tuple verbatim; the
            // erpc wrapping happens in ErpcReply::parse above it.
            let Term::Tuple(elems) = &t else {
                panic!("expected the reason tuple, got {t:?}");
            };
            assert_eq!(elems.len(), 3);
            assert_eq!(elems[1], Term::Atom(Atom::known("return")));
            assert_eq!(elems[2], Term::Atom(Atom::known("ok")));
        }
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn cancel_cleans_alias_index_so_inbound_reply_is_silently_dropped() {
    // cancel() removes both the pending entry and the alias_index entry.
    // A late inbound reply for the same alias finds no index mapping and is
    // silently dropped via the `?`-early-return in correlate_alias_reply.
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();

    // Cancel before reply arrives.
    r.cancel(id);

    // A reply arriving after cancel must be silently dropped (no PendingId returned).
    let result = r.on_event(reply_event(&pid, &alias, Term::Atom(Atom::known("reply"))));
    assert_eq!(result, None, "reply after cancel must be silently dropped");

    // Entry is gone; poll returns Unknown.
    assert_eq!(r.poll(id), Status::Unknown);
}

#[test]
fn cancel_erpc_pending_is_silently_dropped_on_monitor_p_exit() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        request_id,
        arg_list,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest");
    };
    let Term::List { elements, .. } = arg_list else {
        panic!();
    };
    let result_ref = elements[0].clone();

    // Cancel before any reply.
    assert_eq!(r.cancel(id), Status::Pending);

    // MonitorPExit arrives after cancel -- must be silently dropped.
    use erly_dist::MonitorTarget;
    let worker_pid = Pid::new(Atom::known("fake_node@host"), 1, 0, 1);
    let reason = Term::Tuple(vec![
        result_ref,
        Term::Atom(Atom::known("return")),
        Term::Atom(Atom::known("ok")),
    ]);
    let event = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(worker_pid),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason,
    }));
    let matched = r.on_event(event);
    assert_eq!(matched, None, "cancelled erpc reply must be dropped");
    assert_eq!(r.poll(id), Status::Unknown);
}

#[test]
fn cancelled_erpc_spawned_and_monitor_exit_are_both_dropped() {
    // cancel() cleans both the pending entry and spawn_index. Subsequent
    // SpawnReply::Spawned and MonitorPExit events find no spawn_index entry
    // (the `?`-early-return in each handler fires) and are silently dropped.
    // Neither resurrects the cancelled call.
    //
    // With the old tombstone design, on_disconnect would drain the tombstone
    // and return the id. With the clean-cancel design the entry is gone, so
    // on_disconnect does NOT include the id (nothing left to drain).
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest {
        request_id,
        arg_list,
        ..
    } = &msg
    else {
        panic!("expected SpawnRequest");
    };
    let Term::List { elements, .. } = arg_list else {
        panic!("arg_list must be a list");
    };
    let result_ref = elements[0].clone();

    // Cancel: removes the pending entry and cleans spawn_index.
    assert_eq!(r.cancel(id), Status::Pending);

    // SpawnResult::Spawned arrives; spawn_index has no entry -> silently dropped.
    use erly_dist::SpawnReplyFlags;
    let worker_pid = Pid::new(Atom::known("fake_node@host"), 99, 0, 1);
    let spawned_event = DistEvent::Message(Box::new(DistMessage::SpawnReply {
        request_id: request_id.clone(),
        to: r.self_pid().clone(),
        flags: SpawnReplyFlags::from_raw(0),
        result: SpawnResult::Spawned(worker_pid.clone()),
        trace_token: None,
    }));
    let matched = r.on_event(spawned_event);
    assert_eq!(
        matched, None,
        "SpawnReply::Spawned for cancelled erpc must not resolve"
    );

    // MonitorPExit arrives; spawn_index still has no entry -> silently dropped.
    use erly_dist::MonitorTarget;
    let reason = Term::Tuple(vec![
        result_ref,
        Term::Atom(Atom::known("return")),
        Term::Atom(Atom::known("ok")),
    ]);
    let monitor_event = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(worker_pid),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason,
    }));
    let matched = r.on_event(monitor_event);
    assert_eq!(
        matched, None,
        "MonitorPExit for cancelled erpc must not resolve"
    );

    // Entry is gone (clean cancel); on_disconnect does NOT include the id.
    let drained = r.on_disconnect();
    assert!(
        !drained.contains(&id),
        "cancelled id must not appear in on_disconnect drained set (entry was cleaned at cancel)"
    );

    // poll returns Unknown regardless.
    assert_eq!(
        r.poll(id),
        Status::Unknown,
        "cancelled pending stays Unknown"
    );
}

// ---------------------------------------------------------------------------
// Rpc::cancel -- pending map does not accumulate cancelled entries (leak test)
// ---------------------------------------------------------------------------
//
// The old tombstone design left a Cancelled entry in `self.pending` after
// every cancel. On a long-running connection with many timed-out calls the map
// grows without bound; the only reaper was on_disconnect(). The clean-cancel
// design removes the entry entirely, so the map stays at zero after N cancels.

#[test]
fn cancel_does_not_leak_pending_entries() {
    // Failing test under the old design: after N cancels the pending map had N
    // Cancelled tombstones. Under the new design the map must be empty.
    let mut r = rpc();
    let n = 20_usize;
    let mut ids = Vec::with_capacity(n);
    for _ in 0..n {
        let (id, _) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
        ids.push(id);
    }
    for id in &ids {
        r.cancel(*id);
    }
    assert_eq!(
        r._test_pending_count(),
        0,
        "pending map must be empty after N cancels (no tombstone accumulation)"
    );
}

#[test]
fn cancel_erpc_does_not_leak_pending_entries() {
    // Same regression test for the erpc path.
    let mut r = rpc_with_spawn();
    let n = 10_usize;
    let mut ids = Vec::with_capacity(n);
    for _ in 0..n {
        let (id, _) = r
            .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
            .expect("spawn negotiated");
        ids.push(id);
    }
    for id in &ids {
        r.cancel(*id);
    }
    assert_eq!(
        r._test_pending_count(),
        0,
        "pending map must be empty after N erpc cancels"
    );
}

// ---------------------------------------------------------------------------
// ErpcReply::parse
// ---------------------------------------------------------------------------

#[test]
fn erpc_reply_parse_return() {
    let dummy_ref = Term::Reference(Ref::new(Atom::known("node@host"), 1, &[1, 0, 1]).unwrap());
    let value = Term::SmallInteger(42);
    let reason = Term::Tuple(vec![
        dummy_ref,
        Term::Atom(Atom::known("return")),
        value.clone(),
    ]);
    assert!(matches!(ErpcReply::parse(reason), ErpcReply::Return(v) if v == value));
}

#[test]
fn erpc_reply_parse_throw() {
    let dummy_ref = Term::Reference(Ref::new(Atom::known("node@host"), 1, &[1, 0, 1]).unwrap());
    let value = Term::Atom(Atom::known("my_throw"));
    let reason = Term::Tuple(vec![
        dummy_ref,
        Term::Atom(Atom::known("throw")),
        value.clone(),
    ]);
    assert!(matches!(ErpcReply::parse(reason), ErpcReply::Throw(v) if v == value));
}

#[test]
fn erpc_reply_parse_exit() {
    let dummy_ref = Term::Reference(Ref::new(Atom::known("node@host"), 1, &[1, 0, 1]).unwrap());
    let value = Term::Atom(Atom::known("shutdown"));
    let reason = Term::Tuple(vec![
        dummy_ref,
        Term::Atom(Atom::known("exit")),
        value.clone(),
    ]);
    assert!(matches!(ErpcReply::parse(reason), ErpcReply::Exit(v) if v == value));
}

#[test]
fn erpc_reply_parse_error() {
    let dummy_ref = Term::Reference(Ref::new(Atom::known("node@host"), 1, &[1, 0, 1]).unwrap());
    let value = Term::Atom(Atom::known("badarg"));
    let reason = Term::Tuple(vec![
        dummy_ref,
        Term::Atom(Atom::known("error")),
        value.clone(),
    ]);
    assert!(matches!(ErpcReply::parse(reason), ErpcReply::Error(v) if v == value));
}

#[test]
fn erpc_reply_parse_error4() {
    let dummy_ref = Term::Reference(Ref::new(Atom::known("node@host"), 1, &[1, 0, 1]).unwrap());
    let err_reason = Term::Atom(Atom::known("badarg"));
    let stack = Term::Nil;
    let reason = Term::Tuple(vec![
        dummy_ref,
        Term::Atom(Atom::known("error")),
        err_reason.clone(),
        stack.clone(),
    ]);
    match ErpcReply::parse(reason) {
        ErpcReply::Error4 {
            reason: r,
            stack: s,
        } => {
            assert_eq!(r, err_reason);
            assert_eq!(s, stack);
        }
        other => panic!("expected Error4, got {other:?}"),
    }
}

#[test]
fn erpc_reply_parse_noconnection_is_down() {
    let reason = Term::Atom(Atom::known("noconnection"));
    match ErpcReply::parse(reason.clone()) {
        ErpcReply::Down(r) => assert_eq!(r, reason),
        other => panic!("expected Down, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// on_disconnect drains erpc pendings too
// ---------------------------------------------------------------------------

#[test]
fn on_disconnect_drains_erpc_pendings_and_clears_indices() {
    let mut r = rpc_with_spawn();
    let (id, _msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let drained = r.on_disconnect();
    assert!(drained.contains(&id), "erpc pending must be drained");
    assert_eq!(r.poll(id), Status::Unknown, "drained id is Unknown");
}

// ---------------------------------------------------------------------------
// MONITOR_P against self_pid -> auto-reply MONITOR_P_EXIT { noproc }
//
// Pinned OTP behaviour ("Synthesised self_pid + peer
// `io:format` hangs forever". OTP runtime fires `MONITOR_P_EXIT` with
// reason `noproc` for any monitor against a non-existent local pid
// (`erts/emulator/beam/dist.c:2340-2411`, `am_noproc` path). We mirror
// that for our synthesised `self_pid` so an `io.erl:1667`
// `erlang:monitor(process, GleaderPid)` from the peer gets its 'DOWN'
// promptly rather than hanging the io_reply round trip.
// ---------------------------------------------------------------------------

fn peer_pid(node: &str, id: u32, serial: u32) -> Pid {
    Pid::new(Atom::known(node), id, serial, 1)
}

fn fresh_ref_for(node: &str) -> Ref {
    Ref::new(Atom::known(node), 1, &[42, 0, 1]).expect("ids slice has length 3")
}

#[test]
fn monitor_p_targeting_self_pid_enqueues_monitor_p_exit_noproc() {
    let mut r = rpc();
    let monitorer = peer_pid("peer@host", 100, 0);
    let mref = fresh_ref_for("peer@host");

    let event = DistEvent::Message(Box::new(DistMessage::MonitorP {
        from: monitorer.clone(),
        to: MonitorTarget::Pid(r.self_pid().clone()),
        ref_: mref.clone(),
    }));

    // No pending family matches; the event yields no PendingId.
    assert!(r.on_event(event).is_none());

    // But it must have enqueued a MONITOR_P_EXIT auto-reply.
    let out = r
        .take_outbound()
        .expect("MONITOR_P against self_pid must enqueue an auto-reply");
    match out {
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            assert_eq!(
                from,
                MonitorTarget::Pid(r.self_pid().clone()),
                "MONITOR_P_EXIT.from must be the watched (self_pid) per dist.h"
            );
            assert_eq!(
                to, monitorer,
                "MONITOR_P_EXIT.to must be the original monitorer"
            );
            assert_eq!(ref_, mref, "MONITOR_P_EXIT.ref echoes the monitor's ref");
            assert_eq!(
                reason,
                Term::Atom(Atom::known("noproc")),
                "reason must be `noproc` per dist.c:2407 am_noproc"
            );
        }
        other => panic!("expected DistMessage::MonitorPExit, got {other:?}"),
    }

    // The queue is drained after one pop.
    assert!(
        r.take_outbound().is_none(),
        "take_outbound is FIFO and the queue is empty after the single pop"
    );
}

#[test]
fn monitor_p_targeting_unrelated_pid_does_not_enqueue_auto_reply() {
    let mut r = rpc();
    let monitorer = peer_pid("peer@host", 200, 0);
    // Target is some other process on the peer, not our self_pid.
    let other = peer_pid("peer@host", 99, 0);
    let mref = fresh_ref_for("peer@host");

    let event = DistEvent::Message(Box::new(DistMessage::MonitorP {
        from: monitorer,
        to: MonitorTarget::Pid(other),
        ref_: mref,
    }));

    assert!(r.on_event(event).is_none());
    assert!(
        r.take_outbound().is_none(),
        "MONITOR_P against an unrelated pid is not our concern"
    );
}

#[test]
fn monitor_p_with_atom_target_does_not_enqueue_auto_reply() {
    let mut r = rpc();
    let monitorer = peer_pid("peer@host", 300, 0);
    let mref = fresh_ref_for("peer@host");

    // Atom-target MONITOR_P is the registered-name shape; it cannot
    // target our pid-only synthesised self_pid.
    let event = DistEvent::Message(Box::new(DistMessage::MonitorP {
        from: monitorer,
        to: MonitorTarget::Name(Atom::known("some_registered_name")),
        ref_: mref,
    }));

    assert!(r.on_event(event).is_none());
    assert!(r.take_outbound().is_none());
}

#[test]
fn on_disconnect_drains_pending_outbound_auto_replies() {
    let mut r = rpc();
    let monitorer = peer_pid("peer@host", 400, 0);
    let mref = fresh_ref_for("peer@host");

    let event = DistEvent::Message(Box::new(DistMessage::MonitorP {
        from: monitorer,
        to: MonitorTarget::Pid(r.self_pid().clone()),
        ref_: mref,
    }));
    let _ = r.on_event(event);
    // Establish the premise: the synthetic-absence auto-reply is observably
    // admitted before the disconnect, so the negative assertion below proves
    // the disconnect cleared a populated queue rather than passing vacuously.
    let auto_reply = r
        .take_outbound()
        .expect("MONITOR_P against self_pid must enqueue an auto-reply");
    assert!(matches!(auto_reply, DistMessage::MonitorPExit { .. }));

    // Feed a second monitor event so the queue holds an admitted response,
    // then disconnect without draining it.
    let monitorer2 = peer_pid("peer@host", 401, 0);
    let mref2 = fresh_ref_for("peer@host");
    let second = DistEvent::Message(Box::new(DistMessage::MonitorP {
        from: monitorer2,
        to: MonitorTarget::Pid(r.self_pid().clone()),
        ref_: mref2,
    }));
    let _ = r.on_event(second);

    // Consumer disconnects before draining the auto-reply; the queue is
    // cleared so a reconnected Rpc does not resurrect stale messages.
    let _ = r.on_disconnect();
    assert!(
        r.take_outbound().is_none(),
        "on_disconnect must clear the outbound auto-reply queue"
    );
}

// ---------------------------------------------------------------------------
// Host-bound pid (`with_self_pid`): monitor authority stays with the host
//
// The bound pid belongs to the hosting registry, which owns the pid's real
// monitor table. A `noproc` auto-reply from the state machine would race the
// host's own router, so the synthetic-absence reply is scoped to
// synthesised identities only.
// ---------------------------------------------------------------------------

#[test]
fn monitor_p_against_bound_pid_does_not_auto_reply_noproc() {
    let bound = Pid::new(Atom::known("erly@host"), 77, 0, 7);
    let mut r = Rpc::with_self_pid(local_caller(), false, bound.clone());
    assert_eq!(r.self_pid(), &bound);

    let monitorer = peer_pid("peer@host", 500, 0);
    let mref = fresh_ref_for("peer@host");

    let event = DistEvent::Message(Box::new(DistMessage::MonitorP {
        from: monitorer,
        to: MonitorTarget::Pid(bound),
        ref_: mref,
    }));

    assert!(r.on_event(event).is_none());
    assert!(
        r.take_outbound().is_none(),
        "a peer monitor against a host-owned pid must be left to the host's \
         monitor routing, not answered noproc by the state machine"
    );
}

// ---------------------------------------------------------------------------
// Typed erpc result shapes: the embedded reference must be ours
//
// OTP's erpc result clauses match the known reference
// (`erpc.erl:1260-1277,1373-1388`); the parse docs promise the ref "has
// already been verified" by the time the caller parses. A typed-shaped
// reason whose first element is not exactly the stamped result_ref --
// including a non-reference -- must be dropped, not classified.
// ---------------------------------------------------------------------------

#[test]
fn typed_erpc_result_without_a_reference_first_element_is_dropped() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { request_id, .. } = &msg else {
        panic!("expected SpawnRequest");
    };

    // Typed shape ({_, return, V}) but the first element is an atom, not
    // the result reference: before the fix this resolved to Ready and
    // ErpcReply::parse classified it as Return despite the unvalidated
    // first element.
    let worker_pid = Pid::new(Atom::known("fake_node@host"), 42, 0, 1);
    let reason = Term::Tuple(vec![
        Term::Atom(Atom::known("not_a_ref")),
        Term::Atom(Atom::known("return")),
        Term::Atom(Atom::known("fake_node@host")),
    ]);
    let event = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(worker_pid),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason,
    }));

    assert!(
        r.on_event(event).is_none(),
        "a typed-shaped reason without the stamped reference must be dropped"
    );
    assert_eq!(r.poll(id), Status::Pending, "the pending must survive");
}

// ---------------------------------------------------------------------------
// Pid-addressed reply correlation across delivery variants
//
// With DFLAG_SEND_SENDER or DFLAG_ALTACT_SIG negotiated, a modern peer
// delivers an ordinary pid send as `SendSender` (op 22) or a pid-targeted
// non-exit `AltactSigSend` (op 37) instead of op 2. OTP's server_call reply
// is exactly such a pid send (`rpc.erl:603-641`), so correlation must cover
// every non-exit variant.
// ---------------------------------------------------------------------------

#[test]
fn send_sender_pid_reply_resolves_server_call() {
    let mut r = rpc();
    let wrapper = Term::Atom(Atom::known("call_tag"));
    let (id, _msg) = r.server_call(Atom::known("gen_server"), wrapper.clone(), Term::Nil);

    let reply = Term::Tuple(vec![
        wrapper,
        Term::Atom(Atom::known("peer@host")),
        Term::Atom(Atom::known("the_reply")),
    ]);
    let event = DistEvent::Message(Box::new(DistMessage::SendSender {
        from: peer_pid("peer@host", 9, 0),
        to: r.self_pid().clone(),
        message: reply,
        trace_token: None,
    }));

    let matched = r.on_event(event);
    assert_eq!(
        matched,
        Some(id),
        "a SendSender pid reply must resolve the server_call like op 2 does"
    );
    assert!(matches!(r.poll(id), Status::Ready(_)));
}

#[test]
fn altact_pid_reply_resolves_legacy_alias_call() {
    let mut r = rpc();
    let (id, msg) = r.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
    let alias = match &msg {
        DistMessage::RegSend { message, .. } => {
            let Term::Tuple(elements) = message else {
                panic!("envelope must be a tuple");
            };
            let Term::Tuple(from_with_alias) = &elements[1] else {
                panic!("from slot must be a {{From, Tag}} tuple");
            };
            alias_ref(&from_with_alias[1]).clone()
        }
        other => panic!("expected RegSend, got {other:?}"),
    };

    let tag = Term::List {
        elements: vec![Term::Atom(Atom::known("alias"))],
        tail: Box::new(Term::Reference(alias)),
    };
    let reply = Term::Tuple(vec![tag, Term::Atom(Atom::known("pong"))]);
    let event = DistEvent::Message(Box::new(DistMessage::AltactSigSend {
        from: peer_pid("peer@host", 10, 0),
        to: AltactTarget::Pid(r.self_pid().clone()),
        is_exit: false,
        prio: false,
        payload: reply,
        trace_token: None,
    }));

    let matched = r.on_event(event);
    assert_eq!(
        matched,
        Some(id),
        "a pid-targeted non-exit AltactSigSend reply must correlate like Send"
    );
    assert!(matches!(r.poll(id), Status::Ready(_)));
}

// ---------------------------------------------------------------------------
// Participant identity checks on erpc completion events
//
// OTP routes a spawn reply to the request's parent and a monitor exit to
// the process that set the monitor before any erpc receive sees them. The
// state machine consumes adapter events directly, so it performs that
// routing check itself: an event addressed elsewhere is not ours even when
// its reference matches an entry, and once the worker pid is known, a
// monitor exit from a different origin is not this call's completion.
// ---------------------------------------------------------------------------

#[test]
fn spawn_reply_addressed_elsewhere_is_ignored() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { request_id, .. } = &msg else {
        panic!("expected SpawnRequest");
    };

    use erly_dist::SpawnReplyFlags;
    let event = DistEvent::Message(Box::new(DistMessage::SpawnReply {
        request_id: request_id.clone(),
        to: peer_pid("peer@host", 11, 0), // not our self_pid
        flags: SpawnReplyFlags::from_raw(0),
        result: SpawnResult::Error(Atom::known("badarg")),
        trace_token: None,
    }));

    assert!(r.on_event(event).is_none());
    assert_eq!(
        r.poll(id),
        Status::Pending,
        "a spawn reply addressed elsewhere must not resolve our pending"
    );
}

#[test]
fn monitor_p_exit_addressed_elsewhere_is_ignored() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { request_id, .. } = &msg else {
        panic!("expected SpawnRequest");
    };

    let worker_pid = Pid::new(Atom::known("fake_node@host"), 42, 0, 1);
    let reason = Term::Atom(Atom::known("noconnection"));
    let event = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(worker_pid),
        to: peer_pid("peer@host", 12, 0), // not our self_pid
        ref_: request_id.clone(),
        reason,
    }));

    assert!(r.on_event(event).is_none());
    assert_eq!(
        r.poll(id),
        Status::Pending,
        "a monitor exit addressed elsewhere must not resolve our pending"
    );
}

#[test]
fn monitor_p_exit_from_wrong_worker_after_spawn_is_ignored() {
    let mut r = rpc_with_spawn();
    let (id, msg) = r
        .erpc_call(Atom::known("erlang"), Atom::known("node"), vec![])
        .expect("spawn negotiated");

    let DistMessage::SpawnRequest { request_id, .. } = &msg else {
        panic!("expected SpawnRequest");
    };

    // Advance to AwaitingExecute: the pending now records the worker pid.
    let worker_pid = Pid::new(Atom::known("fake_node@host"), 42, 0, 1);
    use erly_dist::SpawnReplyFlags;
    let spawned = DistEvent::Message(Box::new(DistMessage::SpawnReply {
        request_id: request_id.clone(),
        to: r.self_pid().clone(),
        flags: SpawnReplyFlags::from_raw(0),
        result: SpawnResult::Spawned(worker_pid.clone()),
        trace_token: None,
    }));
    let _ = r.on_event(spawned);
    assert_eq!(r.debug_pending_variant(id), Some("AwaitingExecute"));

    // A monitor exit claiming the same correlation ref but a different
    // monitored origin is not this call's completion. A plain-atom reason
    // keeps the typed result-ref validation out of the picture so this test
    // isolates the worker-identity check.
    let impostor = Pid::new(Atom::known("fake_node@host"), 43, 0, 1);
    let reason = Term::Atom(Atom::known("killed"));
    let event = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(impostor),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason,
    }));

    assert!(r.on_event(event).is_none());
    assert_eq!(
        r.poll(id),
        Status::Pending,
        "a monitor exit from a pid other than the recorded worker must be dropped"
    );

    // The real worker's exit still resolves the call.
    let completion = DistEvent::Message(Box::new(DistMessage::MonitorPExit {
        from: MonitorTarget::Pid(worker_pid),
        to: r.self_pid().clone(),
        ref_: request_id.clone(),
        reason: Term::Atom(Atom::known("normal")),
    }));
    assert_eq!(r.on_event(completion), Some(id));
}
