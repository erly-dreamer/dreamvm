// Round-trip property tests for the `Rpc` state machine (`erly_dist::rpc`).
//
// `Rpc` is a state machine, not a codec: it builds DistMessage values
// (encoding happens in the dist codec) and extracts Term payloads from
// DistEvent replies (decoding also happens there). There is no
// single `encode(x)` -> `decode(bytes)` -> `x` pair at this crate's boundary.
//
// The meaningful round-trips at THIS boundary are:
//
//   1. **Reply-term preservation through call + reply matching** (the dominant
//      case): `Rpc::call` / `Rpc::block_call` / `Rpc::gen_server_call` encode
//      a request with a fresh alias; feeding the correct reply event back yields
//      exactly the original reply Term from `Rpc::poll`. This property covers
//      the alias-mref correlation path under arbitrary reply Terms.
//
//   2. **`server_call` reply preservation**: same shape but via the
//      `reply_wrapper` match arm rather than alias-mref.
//
//   3. **`ErpcReply::parse` structural decode**: constructing well-formed
//      `{result_ref, Tag, Value}` tuples and asserting the parsed variant.
//      The crate has no ErpcReply -> Term encoder, so this tests the decode
//      direction only -- the "round-trip" is: build Term -> parse -> check
//      variant.
//
// Types that have no encode/decode pair at this crate's boundary:
// - `GleaderSlot::into_term`: one-way encoder only (no `from_term`). Skipped.
// - `is_badrpc`: predicate, not a codec pair. Skipped.
// - `Rpc::cast` / `Rpc::erpc_cast`: fire-and-forget; no pending to match.
//   Skipped.
//
// erly-etf precedent: `crates/erly-etf/tests/roundtrip.rs` established the
// `arb_term` / `arb_atom` / `arb_pid` / `arb_reference` generator vocabulary;
// this file follows the same conventions.

use erly_dist::rpc::{ErpcReply, GenServerTarget, LocalCaller, Rpc, Status};
use erly_dist::{AltactTarget, DistEvent, DistMessage, SpawnReplyFlags, SpawnResult};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid, Ref};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Bounded generators
// ---------------------------------------------------------------------------

fn arb_atom() -> impl Strategy<Value = Atom> {
    proptest::string::string_regex("[a-z_][a-z0-9_]{0,20}")
        .expect("valid regex")
        .prop_map(|s| s.parse::<Atom>().expect("atom fits OTP cap"))
}

fn arb_pid() -> impl Strategy<Value = Pid> {
    (arb_atom(), 0u32..=0xFFFF, 0u32..=0xFFFF, 1u32..=100u32)
        .prop_map(|(node, id, serial, creation)| Pid::new(node, id, serial, creation))
}

fn arb_ref() -> impl Strategy<Value = Ref> {
    (
        arb_atom(),
        1u32..=100u32,
        prop::collection::vec(any::<u32>(), 1usize..=3usize),
    )
        .prop_map(|(node, creation, ids)| Ref::new(node, creation, &ids).expect("valid ref"))
}

/// Depth-limited Term generator. Keeps compound structures small so tests
/// stay fast. Matches the conventions in erly-etf's roundtrip.rs.
fn arb_term(depth: u32) -> BoxedStrategy<Term> {
    let leaf = prop_oneof![
        any::<u8>().prop_map(Term::SmallInteger),
        any::<i32>().prop_map(Term::Integer),
        arb_atom().prop_map(Term::Atom),
        Just(Term::Nil),
        prop::collection::vec(any::<u8>(), 0..=32usize).prop_map(Term::Binary),
        arb_pid().prop_map(Term::Pid),
        arb_ref().prop_map(Term::Reference),
    ];

    if depth == 0 {
        return leaf.boxed();
    }

    let child_depth = depth - 1;

    let tuple_strat = prop::collection::vec(arb_term(child_depth), 0..=6usize)
        .prop_map(Term::Tuple)
        .boxed();

    let proper_list = prop::collection::vec(arb_term(child_depth), 1..=4usize)
        .prop_map(|elems| Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        })
        .boxed();

    prop_oneof![
        1 => leaf.boxed(),
        1 => tuple_strat,
        1 => proper_list,
    ]
    .boxed()
}

// ---------------------------------------------------------------------------
// Test infrastructure
// ---------------------------------------------------------------------------

/// A `LocalCaller` usable in property tests. Creation is non-zero per ADR 0012.
fn test_local_caller() -> LocalCaller {
    LocalCaller::try_from_raw(
        NodeName::parse("erly_prop@host").expect("valid node name"),
        7,
    )
    .expect("nonzero creation")
}

/// Build the canonical `AliasSend` reply event OTP's gen_server delivers
/// for an alias-mref pending: `{[alias|AliasRef], Reply}`.
fn alias_send_event(alias: &Ref, reply: Term) -> DistEvent {
    let from_pid = Pid::new(Atom::from_utf8(b"peer@host").expect("atom"), 1, 0, 1);
    let alias_tag = Term::List {
        elements: vec![Term::Atom(Atom::from_utf8(b"alias").expect("atom"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    DistEvent::Message(Box::new(DistMessage::AliasSend {
        from: from_pid,
        alias: alias.clone(),
        message: Term::Tuple(vec![alias_tag, reply]),
        trace_token: None,
    }))
}

/// Build the modern `AltactSigSend` alias reply event (OTP-28+
/// `DFLAG_ALTACT_SIG` path, op 37): same payload shape as AliasSend.
fn altact_alias_send_event(alias: &Ref, reply: Term) -> DistEvent {
    let from_pid = Pid::new(Atom::from_utf8(b"peer@host").expect("atom"), 1, 0, 1);
    let alias_tag = Term::List {
        elements: vec![Term::Atom(Atom::from_utf8(b"alias").expect("atom"))],
        tail: Box::new(Term::Reference(alias.clone())),
    };
    DistEvent::Message(Box::new(DistMessage::AltactSigSend {
        from: from_pid,
        to: AltactTarget::Alias(alias.clone()),
        is_exit: false,
        prio: false,
        payload: Term::Tuple(vec![alias_tag, reply]),
        trace_token: None,
    }))
}

/// Extract the alias Ref from the `{'$gen_call', {Pid, [alias|Ref]}, ...}`
/// envelope inside a RegSend.
fn extract_alias_from_reg_send(msg: &DistMessage) -> Ref {
    let DistMessage::RegSend { message, .. } = msg else {
        panic!("expected RegSend, got {msg:?}");
    };
    let Term::Tuple(top) = message else {
        panic!("envelope not a tuple");
    };
    // top[1]: {self_pid, [alias|Ref]}
    let Term::Tuple(from_with_alias) = &top[1] else {
        panic!("top[1] not a tuple");
    };
    let Term::List { elements, tail } = &from_with_alias[1] else {
        panic!("alias tag not a list");
    };
    assert_eq!(elements.len(), 1);
    let Term::Reference(ref_) = tail.as_ref() else {
        panic!("tail not a Reference");
    };
    ref_.clone()
}

/// Extract the alias Ref from the `{'$gen_call', {Pid, [alias|Ref]}, ...}`
/// envelope inside a Send.
fn extract_alias_from_send(msg: &DistMessage) -> Result<Ref, TestCaseError> {
    let DistMessage::Send { message, .. } = msg else {
        return Err(TestCaseError::fail(format!(
            "expected Send for Pid target, got {msg:?}"
        )));
    };
    let Term::Tuple(top) = message else {
        return Err(TestCaseError::fail("envelope not a tuple".to_owned()));
    };
    let Term::Tuple(from_with_alias) = &top[1] else {
        return Err(TestCaseError::fail("top[1] not a tuple".to_owned()));
    };
    let Term::List { tail, .. } = &from_with_alias[1] else {
        return Err(TestCaseError::fail("alias tag not a list".to_owned()));
    };
    let Term::Reference(alias) = tail.as_ref() else {
        return Err(TestCaseError::fail("tail not a Reference".to_owned()));
    };
    Ok(alias.clone())
}

// ---------------------------------------------------------------------------
// Property: Rpc::call reply-term preservation via AliasSend
// ---------------------------------------------------------------------------
//
// Coverage: `call` + `AliasSend` match arm + `poll`. The alias-mref
// correlation path under arbitrary (module, function, args, reply) terms.

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        ..ProptestConfig::default()
    })]

    /// `Rpc::call` + `AliasSend` reply: the reply term comes back verbatim from
    /// `Rpc::poll`. Arbitrary module, function, args, and reply terms.
    #[test]
    fn call_alias_send_reply_preserved(
        module in arb_atom(),
        function in arb_atom(),
        args in arb_term(2),
        reply in arb_term(2),
    ) {
        let mut rpc = Rpc::new(test_local_caller(), false);
        let (id, msg) = rpc.call(module, function, args);

        let alias = extract_alias_from_reg_send(&msg);
        let event = alias_send_event(&alias, reply.clone());

        let matched = rpc.on_event(event);
        prop_assert_eq!(matched, Some(id));

        match rpc.poll(id) {
            Status::Ready(got) => prop_assert_eq!(got, reply),
            other => return Err(TestCaseError::fail(
                format!("expected Ready, got {other:?}")
            )),
        }
    }

    /// `Rpc::block_call` + `AliasSend` reply: same alias-mref path but
    /// using the `block_call` request tag. Verifies the path is independent
    /// of the request verb.
    #[test]
    fn block_call_alias_send_reply_preserved(
        module in arb_atom(),
        function in arb_atom(),
        args in arb_term(2),
        reply in arb_term(2),
    ) {
        let mut rpc = Rpc::new(test_local_caller(), false);
        let (id, msg) = rpc.block_call(module, function, args);

        let alias = extract_alias_from_reg_send(&msg);
        let event = alias_send_event(&alias, reply.clone());

        let matched = rpc.on_event(event);
        prop_assert_eq!(matched, Some(id));

        match rpc.poll(id) {
            Status::Ready(got) => prop_assert_eq!(got, reply),
            other => return Err(TestCaseError::fail(
                format!("expected Ready, got {other:?}")
            )),
        }
    }

    /// `Rpc::call` + modern `AltactSigSend` (OTP-28+ op 37) reply: same
    /// alias-mref correlation but via the AltactSigSend match arm. This is
    /// the path modern OTP peers use when `DFLAG_ALTACT_SIG` is negotiated.
    #[test]
    fn call_altact_alias_send_reply_preserved(
        module in arb_atom(),
        function in arb_atom(),
        args in arb_term(2),
        reply in arb_term(2),
    ) {
        let mut rpc = Rpc::new(test_local_caller(), false);
        let (id, msg) = rpc.call(module, function, args);

        let alias = extract_alias_from_reg_send(&msg);
        let event = altact_alias_send_event(&alias, reply.clone());

        let matched = rpc.on_event(event);
        prop_assert_eq!(matched, Some(id));

        match rpc.poll(id) {
            Status::Ready(got) => prop_assert_eq!(got, reply),
            other => return Err(TestCaseError::fail(
                format!("expected Ready, got {other:?}")
            )),
        }
    }

    /// `Rpc::gen_server_call` (Named target) + `AliasSend` reply: the
    /// direct gen_server path uses the same alias-mref envelope as `call`
    /// but routes to a named process rather than rex.
    #[test]
    fn gen_server_call_named_reply_preserved(
        server in arb_atom(),
        request in arb_term(2),
        reply in arb_term(2),
    ) {
        let mut rpc = Rpc::new(test_local_caller(), false);
        let (id, msg) = rpc.gen_server_call(GenServerTarget::Named(server), request);

        let alias = extract_alias_from_reg_send(&msg);
        let event = alias_send_event(&alias, reply.clone());

        let matched = rpc.on_event(event);
        prop_assert_eq!(matched, Some(id));

        match rpc.poll(id) {
            Status::Ready(got) => prop_assert_eq!(got, reply),
            other => return Err(TestCaseError::fail(
                format!("expected Ready, got {other:?}")
            )),
        }
    }

    /// `Rpc::gen_server_call` (Pid target) + `AliasSend` reply: same
    /// alias-mref path but via `DistMessage::Send` to a specific pid.
    #[test]
    fn gen_server_call_pid_target_reply_preserved(
        target in arb_pid(),
        request in arb_term(2),
        reply in arb_term(2),
    ) {
        let mut rpc = Rpc::new(test_local_caller(), false);
        let (id, msg) = rpc.gen_server_call(GenServerTarget::Pid(target), request);
        let alias = extract_alias_from_send(&msg)?;

        let event = alias_send_event(&alias, reply.clone());
        let matched = rpc.on_event(event);
        prop_assert_eq!(matched, Some(id));

        match rpc.poll(id) {
            Status::Ready(got) => prop_assert_eq!(got, reply),
            other => return Err(TestCaseError::fail(
                format!("expected Ready, got {other:?}")
            )),
        }
    }

    /// `Rpc::gen_server_call` (Pid target) + modern `AltactSigSend` reply:
    /// same direct-pid request shape as the legacy property above, but via
    /// the OTP-28+ alias signal path.
    #[test]
    fn gen_server_call_pid_target_altact_reply_preserved(
        target in arb_pid(),
        request in arb_term(2),
        reply in arb_term(2),
    ) {
        let mut rpc = Rpc::new(test_local_caller(), false);
        let (id, msg) = rpc.gen_server_call(GenServerTarget::Pid(target), request);
        let alias = extract_alias_from_send(&msg)?;

        let event = altact_alias_send_event(&alias, reply.clone());
        let matched = rpc.on_event(event);
        prop_assert_eq!(matched, Some(id));

        match rpc.poll(id) {
            Status::Ready(got) => prop_assert_eq!(got, reply),
            other => return Err(TestCaseError::fail(
                format!("expected Ready, got {other:?}")
            )),
        }
    }

    // ---------------------------------------------------------------------------
    // Property: Rpc::server_call reply-term preservation
    // ---------------------------------------------------------------------------
    //
    // Coverage: `server_call` + `Send { message: {wrapper, node, reply} }` match
    // arm. The reply_wrapper term is the correlation key; the reply is the third
    // element of the 3-tuple reply.

    /// `Rpc::server_call` + `Send {wrapper, node, reply}` reply: arbitrary
    /// reply_wrapper and reply terms round-trip cleanly through the server_call
    /// match arm.
    ///
    /// The outgoing envelope and a competing pending wrapper are checked
    /// separately: the reply must be selected by its wrapper term (not by
    /// being the only pending entry), and the wrapper never rides into the
    /// envelope's message slot.
    #[test]
    fn server_call_reply_preserved(
        server_name in arb_atom(),
        // Use leaf-depth atoms/binaries for the wrapper -- it must be
        // equality-comparable but can be any Term the caller controls.
        wrapper in arb_term(0),
        msg in arb_term(1),
        reply in arb_term(2),
    ) {
        let mut rpc = Rpc::new(test_local_caller(), false);
        let (id, dist_msg) = rpc.server_call(server_name.clone(), wrapper.clone(), msg.clone());

        // The outgoing envelope is a RegSend to the named server carrying the
        // exact 2-tuple {self_pid, user-msg}; the wrapper stays out of the
        // payload, and both slots are compared in full so a changed request
        // body cannot pass.
        let DistMessage::RegSend { to_name, message, .. } = &dist_msg else {
            return Err(TestCaseError::fail(format!(
                "server_call must emit RegSend, got {dist_msg:?}"
            )));
        };
        prop_assert_eq!(to_name, &server_name);
        let Term::Tuple(elems) = message else {
            return Err(TestCaseError::fail("server_call envelope must be a tuple"));
        };
        prop_assert_eq!(elems.len(), 2);
        prop_assert_eq!(
            &elems[0],
            &Term::Pid(rpc.self_pid().clone()),
            "envelope slot 0 must be the caller's self_pid"
        );
        prop_assert_eq!(&elems[1], &msg, "envelope slot 1 must be the request body");

        // A competing pending entry with a different wrapper: the second
        // reply is matched while BOTH calls are still pending, so the
        // wrapper-keyed selection is exercised before either entry resolves.
        let other_wrapper = Term::Tuple(vec![
            Term::SmallInteger(0x51),
            wrapper.clone(),
            Term::SmallInteger(1),
        ]);
        let (other_id, _other_msg) =
            rpc.server_call(server_name, other_wrapper.clone(), msg.clone());
        prop_assert_ne!(id, other_id);

        let self_pid = rpc.self_pid().clone();
        let node_atom = Term::Atom(Atom::from_utf8(b"peer@host").expect("atom"));
        let other_reply = Term::Tuple(vec![
            other_wrapper,
            node_atom.clone(),
            Term::SmallInteger(0x51),
        ]);
        let other_event = DistEvent::Message(Box::new(DistMessage::Send {
            to: self_pid,
            message: other_reply,
            trace_token: None,
        }));
        prop_assert_eq!(rpc.on_event(other_event), Some(other_id));
        // The first call must not have been touched by the sibling's reply.
        prop_assert_eq!(rpc.poll(id), Status::Pending);

        let reply_event = DistEvent::Message(Box::new(DistMessage::Send {
            to: rpc.self_pid().clone(),
            message: Term::Tuple(vec![wrapper, node_atom, reply.clone()]),
            trace_token: None,
        }));

        let matched = rpc.on_event(reply_event);
        prop_assert_eq!(matched, Some(id));

        match rpc.poll(id) {
            // server_call extracts the third element (index 2) as the reply.
            Status::Ready(got) => prop_assert_eq!(got, reply),
            other => return Err(TestCaseError::fail(
                format!("expected Ready, got {other:?}")
            )),
        }
    }

    // ---------------------------------------------------------------------------
    // Property: multiple concurrent calls do not cross-pollinate replies
    // ---------------------------------------------------------------------------
    //
    // Coverage: alias_index isolation under arbitrary (m, f, args, reply) pairs.
    // Each call's reply must resolve only its own pending id, not a sibling's.

    /// Two concurrent `call`s with different reply terms must each resolve
    /// independently: no cross-correlation under arbitrary inputs.
    #[test]
    fn concurrent_calls_preserve_independent_replies(
        module_a in arb_atom(),
        function_a in arb_atom(),
        args_a in arb_term(1),
        reply_a in arb_term(2),
        module_b in arb_atom(),
        function_b in arb_atom(),
        args_b in arb_term(1),
        reply_b in arb_term(2),
    ) {
        let mut rpc = Rpc::new(test_local_caller(), false);
        let (id_a, msg_a) = rpc.call(module_a, function_a, args_a);
        let (id_b, msg_b) = rpc.call(module_b, function_b, args_b);

        prop_assert_ne!(id_a, id_b, "pending ids must be distinct");

        let alias_a = extract_alias_from_reg_send(&msg_a);
        let alias_b = extract_alias_from_reg_send(&msg_b);
        prop_assert_ne!(alias_a.clone(), alias_b.clone(), "aliases must be distinct across calls");

        // Reply b first.
        rpc.on_event(alias_send_event(&alias_b, reply_b.clone()));
        // a is still pending.
        prop_assert_eq!(rpc.poll(id_a), Status::Pending);
        // b is ready with its own reply.
        match rpc.poll(id_b) {
            Status::Ready(got) => prop_assert_eq!(got, reply_b),
            other => return Err(TestCaseError::fail(
                format!("expected b Ready, got {other:?}")
            )),
        }

        // Now reply a.
        rpc.on_event(alias_send_event(&alias_a, reply_a.clone()));
        match rpc.poll(id_a) {
            Status::Ready(got) => prop_assert_eq!(got, reply_a),
            other => return Err(TestCaseError::fail(
                format!("expected a Ready, got {other:?}")
            )),
        }
    }

    // ---------------------------------------------------------------------------
    // Property: ErpcReply::parse structural decode
    // ---------------------------------------------------------------------------
    //
    // Coverage: the five typed result-tuple shapes that `erpc:execute_call/4`
    // produces. These are decode-direction tests -- `ErpcReply` has no
    // into-term encoder at this crate's boundary, so we test the decode only.
    //
    // For each well-formed `{result_ref, Tag, Value}` tuple: assert the
    // variant and that the embedded Term is preserved verbatim.

    /// `{ref, return, Value}` parses as `ErpcReply::Return(Value)` and preserves
    /// the value term.
    #[test]
    fn erpc_reply_parse_return_preserves_value(
        value in arb_term(2),
        r in arb_ref(),
    ) {
        let result_ref = Term::Reference(r);
        let reason = Term::Tuple(vec![
            result_ref,
            Term::Atom(Atom::from_utf8(b"return").expect("atom")),
            value.clone(),
        ]);
        match ErpcReply::parse(reason) {
            ErpcReply::Return(got) => prop_assert_eq!(got, value),
            other => return Err(TestCaseError::fail(
                format!("expected Return, got {other:?}")
            )),
        }
    }

    /// `{ref, throw, Value}` parses as `ErpcReply::Throw(Value)`.
    #[test]
    fn erpc_reply_parse_throw_preserves_value(
        value in arb_term(2),
        r in arb_ref(),
    ) {
        let result_ref = Term::Reference(r);
        let reason = Term::Tuple(vec![
            result_ref,
            Term::Atom(Atom::from_utf8(b"throw").expect("atom")),
            value.clone(),
        ]);
        match ErpcReply::parse(reason) {
            ErpcReply::Throw(got) => prop_assert_eq!(got, value),
            other => return Err(TestCaseError::fail(
                format!("expected Throw, got {other:?}")
            )),
        }
    }

    /// `{ref, exit, Value}` parses as `ErpcReply::Exit(Value)`.
    #[test]
    fn erpc_reply_parse_exit_preserves_value(
        value in arb_term(2),
        r in arb_ref(),
    ) {
        let result_ref = Term::Reference(r);
        let reason = Term::Tuple(vec![
            result_ref,
            Term::Atom(Atom::from_utf8(b"exit").expect("atom")),
            value.clone(),
        ]);
        match ErpcReply::parse(reason) {
            ErpcReply::Exit(got) => prop_assert_eq!(got, value),
            other => return Err(TestCaseError::fail(
                format!("expected Exit, got {other:?}")
            )),
        }
    }

    /// `{ref, error, Value}` (3-element) parses as `ErpcReply::Error(Value)`.
    #[test]
    fn erpc_reply_parse_error3_preserves_value(
        value in arb_term(2),
        r in arb_ref(),
    ) {
        let result_ref = Term::Reference(r);
        let reason = Term::Tuple(vec![
            result_ref,
            Term::Atom(Atom::from_utf8(b"error").expect("atom")),
            value.clone(),
        ]);
        match ErpcReply::parse(reason) {
            ErpcReply::Error(got) => prop_assert_eq!(got, value),
            other => return Err(TestCaseError::fail(
                format!("expected Error, got {other:?}")
            )),
        }
    }

    /// `{ref, error, Reason, Stack}` (4-element) parses as
    /// `ErpcReply::Error4 { reason, stack }` with both terms preserved.
    #[test]
    fn erpc_reply_parse_error4_preserves_reason_and_stack(
        err_reason in arb_term(2),
        stack in arb_term(2),
        r in arb_ref(),
    ) {
        let result_ref = Term::Reference(r);
        let reason_term = Term::Tuple(vec![
            result_ref,
            Term::Atom(Atom::from_utf8(b"error").expect("atom")),
            err_reason.clone(),
            stack.clone(),
        ]);
        match ErpcReply::parse(reason_term) {
            ErpcReply::Error4 { reason: got_reason, stack: got_stack } => {
                prop_assert_eq!(got_reason, err_reason);
                prop_assert_eq!(got_stack, stack);
            }
            other => return Err(TestCaseError::fail(
                format!("expected Error4, got {other:?}")
            )),
        }
    }

    /// Non-tuple terms parse as `ErpcReply::Down`. Atoms, integers, binaries,
    /// and pids are not reply tuples; the state machine falls through to Down.
    #[test]
    fn erpc_reply_parse_non_tuple_yields_down(non_tuple in arb_term(0).prop_filter(
        "must not be a tuple",
        |t| !matches!(t, Term::Tuple(_)),
    )) {
        match ErpcReply::parse(non_tuple.clone()) {
            ErpcReply::Down(got) => prop_assert_eq!(got, non_tuple),
            other => return Err(TestCaseError::fail(
                format!("expected Down for non-tuple, got {other:?}")
            )),
        }
    }

    // ---------------------------------------------------------------------------
    // Property: erpc SpawnReply::Error resolves to Ready immediately
    // ---------------------------------------------------------------------------
    //
    // Coverage: the SpawnReply Error arm in `Rpc::on_event`. When the peer
    // sends `SpawnReply { result: Error(reason_atom) }`, the pending must
    // transition to Ready with `Term::Atom(reason_atom)` verbatim.

    /// A `SpawnReply::Error` resolves the erpc pending immediately, carrying
    /// the error reason atom as the Ready term.
    #[test]
    fn erpc_spawn_reply_error_resolves_pending(
        module in arb_atom(),
        function in arb_atom(),
        args in arb_term(1),
        error_reason in arb_atom(),
    ) {
        let mut rpc = Rpc::new(test_local_caller(), true); // spawn_negotiated=true
        let (id, msg) = rpc.erpc_call(module, function, vec![args])
            .expect("spawn negotiated");

        // Extract the request_id from the SpawnRequest.
        let DistMessage::SpawnRequest { request_id, .. } = &msg else {
            return Err(TestCaseError::fail(
                format!("expected SpawnRequest, got {msg:?}")
            ));
        };
        let request_id = request_id.clone();

        // OTP sends SpawnReply::Error when spawn fails (e.g. system_limit).
        // `to` is our self_pid; `flags` are zero (no link/monitor setup on error).
        let self_pid = rpc.self_pid().clone();
        let spawn_reply_event = DistEvent::Message(Box::new(DistMessage::SpawnReply {
            request_id: request_id.clone(),
            to: self_pid,
            flags: SpawnReplyFlags::from_raw(0),
            result: SpawnResult::Error(error_reason.clone()),
            trace_token: None,
        }));

        let matched = rpc.on_event(spawn_reply_event);
        prop_assert_eq!(matched, Some(id));

        match rpc.poll(id) {
            Status::Ready(got) => {
                prop_assert_eq!(got, Term::Atom(error_reason));
            }
            other => return Err(TestCaseError::fail(
                format!("expected Ready after SpawnReply::Error, got {other:?}")
            )),
        }
    }
}
