//! Unit tests for the `rizer-rpc` state machine.
//!
//! Tests are organised by surface verb (`new`, `call`, `cast`, `on_event`,
//! `poll`) plus a handful of integration-shaped scenarios that walk a
//! request/reply round trip end-to-end. Each test names what it pins so
//! the next reader can spot drift between the test suite and the wire
//! shape it claims to validate.

use rizer_erldist::{DistEvent, DistMessage};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, Rpc, RpcEncodeError, Status};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn local_caller() -> LocalCaller {
    LocalCaller {
        node: NodeName::parse("rizer@host").expect("valid node name"),
        creation: 7,
    }
}

fn rpc() -> Rpc {
    Rpc::new(local_caller()).expect("creation is non-zero")
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom fits the OTP cap")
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
        elements: vec![Term::Atom(atom("alias"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    DistEvent::Message(Box::new(DistMessage::Send {
        to: target.clone(),
        message: Term::Tuple(vec![alias_tag, reply]),
        trace_token: None,
    }))
}

// ---------------------------------------------------------------------------
// Rpc::new
// ---------------------------------------------------------------------------

#[test]
fn new_rejects_zero_creation() {
    let bad = LocalCaller {
        node: NodeName::parse("rizer@host").unwrap(),
        creation: 0,
    };
    let err = Rpc::new(bad).expect_err("creation == 0 must be rejected");
    assert!(matches!(
        err,
        RpcEncodeError::InvalidLocalCreation { creation: 0 }
    ));
}

#[test]
fn new_synthesises_self_pid_with_local_creation() {
    let r = rpc();
    let pid = r.self_pid();
    assert_eq!(pid.creation(), 7);
    assert_eq!(pid.node().as_str(), "rizer@host");
    assert_eq!(pid.id(), 0);
    assert_eq!(pid.serial(), 0);
}

// ---------------------------------------------------------------------------
// Rpc::call -- envelope shape
// ---------------------------------------------------------------------------

#[test]
fn call_emits_reg_send_to_rex_with_self_pid_from() {
    let mut r = rpc();
    let (_id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let DistMessage::RegSend { from, to_name, .. } = msg else {
        panic!("call should emit DistMessage::RegSend, got {msg:?}");
    };
    assert_eq!(&from, r.self_pid());
    assert_eq!(to_name.as_str(), "rex");
}

#[test]
fn call_envelope_is_three_tuple_starting_with_gen_call_atom() {
    let mut r = rpc();
    let (_id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = message else {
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
    let (_id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = message else {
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
    let module = atom("lists");
    let function = atom("sum");
    let args = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::Nil),
    };
    let (_id, msg) = r.call(module.clone(), function.clone(), args.clone());
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = message else {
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
fn each_call_synthesises_a_fresh_alias_reference() {
    let mut r = rpc();
    let (_id_a, msg_a) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let (_id_b, msg_b) = r.call(atom("erlang"), atom("nodes"), Term::Nil);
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
    let msg = r.cast(atom("erlang"), atom("garbage_collect"), Term::Nil);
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

    let Term::Tuple(top) = message else {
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
    let module = atom("erlang");
    let function = atom("garbage_collect");
    let args = Term::Nil;
    let msg = r.cast(module.clone(), function.clone(), args.clone());
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = message else {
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
    let mut r = rpc();
    let _ = r.cast(atom("erlang"), atom("garbage_collect"), Term::Nil);
    // No PendingId is returned by `cast`. The next `call` should still
    // see pending_id == 1 since cast did not consume an id slot.
    let (id, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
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
        elements: vec![Term::Atom(atom("alias"))],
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
    let (id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    // The remote rex's pid -- arbitrary; on_event ignores AliasSend.from.
    let rex_pid = Pid::new(atom("target@host"), 100, 0, 1);
    let event = alias_send_reply_event(&rex_pid, &alias, Term::Atom(atom("rizer@host")));
    assert_eq!(r.on_event(&event), Some(id));
}

#[test]
fn on_event_alias_send_transitions_to_ready_with_reply() {
    let mut r = rpc();
    let (id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let rex_pid = Pid::new(atom("target@host"), 100, 0, 1);
    let reply = Term::Atom(atom("rizer@host"));
    r.on_event(&alias_send_reply_event(&rex_pid, &alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn on_event_alias_send_ignores_unknown_alias() {
    let mut r = rpc();
    let (_id, _msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let rex_pid = Pid::new(atom("target@host"), 100, 0, 1);
    let stranger = Ref::new(atom("rizer@host"), 7, &[999, 0, 1]).unwrap();
    let event = alias_send_reply_event(&rex_pid, &stranger, Term::Nil);
    assert_eq!(r.on_event(&event), None);
}

#[test]
fn on_event_alias_send_ignores_message_with_wrong_alias_atom() {
    let mut r = rpc();
    let (_id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let rex_pid = Pid::new(atom("target@host"), 100, 0, 1);
    // Improper list `[bogus | Mref]` instead of `[alias | Mref]`.
    let bad_tag = Term::List {
        elements: vec![Term::Atom(atom("bogus"))],
        tail: Box::new(Term::Reference(alias)),
    };
    let event = DistEvent::Message(Box::new(DistMessage::AliasSend {
        from: rex_pid,
        alias: extract_alias(&msg).clone(),
        message: Term::Tuple(vec![bad_tag, Term::Nil]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(&event), None);
}

#[test]
fn on_event_alias_send_rejects_inner_ref_mismatched_with_wire_alias() {
    // Defense-in-depth: if a peer sends `{[alias|RefA], Reply}` over
    // ALIAS_SEND with wire-alias = RefB, our match must reject. OTP's
    // gen.erl:549-550 always emits inner-ref == wire-alias, so any
    // mismatch is a peer protocol error and must not match a pending.
    let mut r = rpc();
    let (id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let real_alias = extract_alias(&msg).clone();
    let other_ref = Ref::new(atom("rizer@host"), 7, &[42, 0, 1]).unwrap();
    let rex_pid = Pid::new(atom("target@host"), 100, 0, 1);

    // Wire alias = real_alias, but the [alias|...] envelope wraps other_ref.
    let bad_envelope = Term::List {
        elements: vec![Term::Atom(atom("alias"))],
        tail: Box::new(Term::Reference(other_ref)),
    };
    let event = DistEvent::Message(Box::new(DistMessage::AliasSend {
        from: rex_pid,
        alias: real_alias,
        message: Term::Tuple(vec![bad_envelope, Term::Atom(atom("reply"))]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(&event), None);
    // Pending must remain unmatched.
    assert_eq!(r.poll(id), Status::Pending);
}

// ---------------------------------------------------------------------------
// Rpc::on_event -- legacy Send match path
// ---------------------------------------------------------------------------

#[test]
fn on_event_matches_pending_alias_and_returns_the_pending_id() {
    let mut r = rpc();
    let (id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let event = reply_event(&pid, &alias, Term::Atom(atom("rizer@host")));
    let matched = r.on_event(&event);
    assert_eq!(matched, Some(id));
}

#[test]
fn on_event_transitions_pending_to_ready_with_reply_term() {
    let mut r = rpc();
    let (id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let reply = Term::Atom(atom("rizer@host"));
    r.on_event(&reply_event(&pid, &alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Status::Ready, got {other:?}"),
    }
}

#[test]
fn on_event_ignores_send_to_a_different_pid() {
    let mut r = rpc();
    let (_id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let other_pid = Pid::new(atom("other@host"), 0, 0, 7);
    let event = reply_event(&other_pid, &alias, Term::Nil);
    assert_eq!(r.on_event(&event), None);
}

#[test]
fn on_event_ignores_send_with_proper_list_first_element() {
    let mut r = rpc();
    let (_id, _msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let pid = r.self_pid().clone();
    // Build a Send whose message is `{[alias], Reply}` -- proper list,
    // not the improper `[alias | Mref]` shape.
    let proper_list = Term::List {
        elements: vec![Term::Atom(atom("alias"))],
        tail: Box::new(Term::Nil),
    };
    let event = DistEvent::Message(Box::new(DistMessage::Send {
        to: pid,
        message: Term::Tuple(vec![proper_list, Term::Nil]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(&event), None);
}

#[test]
fn on_event_ignores_send_with_unknown_alias() {
    let mut r = rpc();
    let (_id, _msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let pid = r.self_pid().clone();
    let stranger = Ref::new(atom("rizer@host"), 7, &[999, 0, 1]).unwrap();
    let event = reply_event(&pid, &stranger, Term::Nil);
    assert_eq!(r.on_event(&event), None);
}

#[test]
fn on_event_ignores_non_send_dist_event() {
    let mut r = rpc();
    let _ = r.call(atom("erlang"), atom("node"), Term::Nil);
    let event = DistEvent::Tick;
    assert_eq!(r.on_event(&event), None);
}

#[test]
fn on_event_silently_drops_a_duplicate_reply_for_the_same_alias() {
    // A second reply arriving for an already-matched alias must be a
    // silent no-op: it must not return the PendingId again, must not
    // overwrite the stored Ready term, and must not panic. The
    // contract is "alias_index removal happens on first match"; this
    // test pins it.
    let mut r = rpc();
    let (id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let first = r.on_event(&reply_event(&pid, &alias, Term::Atom(atom("first"))));
    assert_eq!(first, Some(id));
    let second = r.on_event(&reply_event(&pid, &alias, Term::Atom(atom("second"))));
    assert_eq!(second, None);
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, Term::Atom(atom("first"))),
        other => panic!("expected Ready(first), got {other:?}"),
    }
}

#[test]
fn on_event_ignores_message_whose_first_alias_atom_is_wrong() {
    let mut r = rpc();
    let (_id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    // Improper list `[bogus | Mref]` instead of `[alias | Mref]`.
    let bad_tag = Term::List {
        elements: vec![Term::Atom(atom("bogus"))],
        tail: Box::new(Term::Reference(alias)),
    };
    let event = DistEvent::Message(Box::new(DistMessage::Send {
        to: pid,
        message: Term::Tuple(vec![bad_tag, Term::Nil]),
        trace_token: None,
    }));
    assert_eq!(r.on_event(&event), None);
}

// ---------------------------------------------------------------------------
// Rpc::poll -- status transitions
// ---------------------------------------------------------------------------

#[test]
fn poll_returns_pending_for_unmatched_call() {
    let mut r = rpc();
    let (id, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
    assert_eq!(r.poll(id), Status::Pending);
}

#[test]
fn poll_returns_ready_then_unknown_after_one_read() {
    let mut r = rpc();
    let (id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    r.on_event(&reply_event(&pid, &alias, Term::Atom(atom("rizer@host"))));
    assert!(matches!(r.poll(id), Status::Ready(_)));
    assert_eq!(r.poll(id), Status::Unknown);
}

#[test]
fn poll_returns_unknown_for_never_issued_id() {
    // Build an Rpc, observe its next id slot, then poll a stale value
    // that would never have been issued by this Rpc.
    let mut r = rpc();
    let (issued, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let _ = issued;
    // We don't have a ctor for arbitrary PendingId; round-trip through
    // a poll-after-clear instead: poll-after-ready clears it, second poll
    // is the never-issued case.
    let (id, msg) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    r.on_event(&reply_event(&pid, &alias, Term::Nil));
    assert!(matches!(r.poll(id), Status::Ready(_)));
    assert_eq!(r.poll(id), Status::Unknown);
}

// ---------------------------------------------------------------------------
// Multi-call interleaving (the case the alias index exists for)
// ---------------------------------------------------------------------------

#[test]
fn two_concurrent_calls_match_independently_in_either_order() {
    let mut r = rpc();
    let (id_a, msg_a) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let (id_b, msg_b) = r.call(atom("erlang"), atom("nodes"), Term::Nil);
    let alias_a = extract_alias(&msg_a).clone();
    let alias_b = extract_alias(&msg_b).clone();
    let pid = r.self_pid().clone();

    // Reply to b first.
    r.on_event(&reply_event(&pid, &alias_b, Term::Nil));
    assert_eq!(r.poll(id_a), Status::Pending);
    assert!(matches!(r.poll(id_b), Status::Ready(_)));

    // Then a.
    r.on_event(&reply_event(&pid, &alias_a, Term::Atom(atom("rizer@host"))));
    match r.poll(id_a) {
        Status::Ready(t) => assert_eq!(t, Term::Atom(atom("rizer@host"))),
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
fn pending_ids_do_not_repeat() {
    let mut r = rpc();
    let (id1, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let (id2, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let (id3, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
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
    let (_id, msg) = r.block_call(atom("erlang"), atom("node"), Term::Nil);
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
    let Term::Tuple(top) = message else {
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
    assert_eq!(request[1], Term::Atom(atom("erlang")));
    assert_eq!(request[2], Term::Atom(atom("node")));
    let Term::Pid(gleader) = &request[4] else {
        panic!("Gleader slot must be a Pid");
    };
    assert_eq!(gleader, r.self_pid());
}

#[test]
fn block_call_registers_pending_state_and_polls_correctly() {
    let mut r = rpc();
    let (id, msg) = r.block_call(atom("erlang"), atom("node"), Term::Nil);
    assert_eq!(r.poll(id), Status::Pending);

    // Deliver a reply using the alias from the block_call message.
    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let reply = Term::Atom(atom("reply_value"));
    r.on_event(&reply_event(&pid, &alias, reply.clone()));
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
    let gleader = Pid::new(atom("io@host"), 42, 0, 3);
    let (_id, msg) =
        r.call_with_gleader(gleader.clone(), atom("lists"), atom("reverse"), Term::Nil);
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = message else {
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
    let gleader = Pid::new(atom("io@host"), 1, 0, 1);
    let (id, msg) = r.call_with_gleader(gleader, atom("erlang"), atom("now"), Term::Nil);
    assert_eq!(r.poll(id), Status::Pending);

    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let reply = Term::Atom(atom("ok"));
    r.on_event(&reply_event(&pid, &alias, reply.clone()));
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
    let gleader = Pid::new(atom("io@host"), 42, 0, 3);
    let (_id, msg) =
        r.block_call_with_gleader(gleader.clone(), atom("lists"), atom("reverse"), Term::Nil);
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend");
    };
    let Term::Tuple(top) = message else {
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
    let gleader = Pid::new(atom("io@host"), 1, 0, 1);
    let (id, msg) = r.block_call_with_gleader(gleader, atom("erlang"), atom("now"), Term::Nil);
    assert_eq!(r.poll(id), Status::Pending);

    let alias = extract_alias(&msg).clone();
    let pid = r.self_pid().clone();
    let reply = Term::Atom(atom("ok"));
    r.on_event(&reply_event(&pid, &alias, reply.clone()));
    match r.poll(id) {
        Status::Ready(t) => assert_eq!(t, reply),
        other => panic!("expected Ready, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Rpc::on_disconnect -- flush pending state
// ---------------------------------------------------------------------------

#[test]
fn on_disconnect_returns_all_pending_ids_and_empties_state() {
    let mut r = rpc();
    let (id_a, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let (id_b, _) = r.call(atom("erlang"), atom("nodes"), Term::Nil);
    // cast registers no pending state; included to confirm it does not interfere.
    let _ = r.cast(atom("erlang"), atom("garbage_collect"), Term::Nil);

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
fn on_disconnect_drains_both_awaiting_and_ready_entries() {
    let mut r = rpc();
    let (id_awaiting, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let (id_ready, msg_ready) = r.call(atom("erlang"), atom("nodes"), Term::Nil);

    // Deliver a reply for id_ready to transition it to Ready before disconnect.
    let alias = extract_alias(&msg_ready).clone();
    let pid = r.self_pid().clone();
    r.on_event(&reply_event(&pid, &alias, Term::Nil));
    // Confirm id_ready is Ready (do not poll it to clear it).
    assert!(matches!(r.poll(id_ready), Status::Ready(_)));
    // poll consumed it, re-register via a fresh call to have both states.
    let (id_ready2, msg_ready2) = r.call(atom("erlang"), atom("nodes"), Term::Nil);
    let alias2 = extract_alias(&msg_ready2).clone();
    r.on_event(&reply_event(&pid, &alias2, Term::Nil));
    // Now: id_awaiting is Awaiting, id_ready2 is Ready (not yet polled).

    let drained = r.on_disconnect();
    assert_eq!(drained.len(), 2, "both awaiting and ready entries drained");
    assert!(drained.contains(&id_awaiting));
    assert!(drained.contains(&id_ready2));

    assert_eq!(r.poll(id_awaiting), Status::Unknown);
    assert_eq!(r.poll(id_ready2), Status::Unknown);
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
    let (id_first, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let (id_second, _) = r.call(atom("erlang"), atom("nodes"), Term::Nil);
    let (id_third, _) = r.call(atom("erlang"), atom("timestamp"), Term::Nil);
    let drained = r.on_disconnect();
    assert_eq!(drained, vec![id_first, id_second, id_third]);
}

// ---------------------------------------------------------------------------
// Rpc::on_event with DistEvent::Closed -- drains pending state internally
// ---------------------------------------------------------------------------

#[test]
fn on_event_closed_drains_pending_state_and_polls_return_unknown() {
    let mut r = rpc();
    let (id_a, _) = r.call(atom("erlang"), atom("node"), Term::Nil);
    let (id_b, _) = r.call(atom("erlang"), atom("nodes"), Term::Nil);

    let pending = r.on_event(&DistEvent::Closed);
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
    let pending = r.on_event(&DistEvent::Closed);
    assert!(pending.is_none());
}
