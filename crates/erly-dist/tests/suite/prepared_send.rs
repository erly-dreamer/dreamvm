//! Prepared distribution send coverage.
//!
//! Constructed input is appropriate here: these tests pin segmented ownership,
//! cache-neutral framing, and source-preserving rejection. Real-OTP coverage
//! for the emitted send control shapes remains in `erldist_oracle.rs`.

use erly_dist::{
    Connection, DFlag, DFlags, DistEvent, DistMessage, PreencodedEtfTerm, PreparedDistSend,
    PreparedDistSendFailureKind, PreparedDistSendTarget, PreparedDistSpawnReply,
    PreparedDistSpawnReplyFailureKind, PreparedDistSpawnRequest,
    PreparedDistSpawnRequestFailureKind, SpawnOption, SpawnReplyFlags, SpawnResult,
};
use erly_etf::{Term, encode_term};
use erly_symbols::{Atom, Pid, Ref};

fn pid(node: &Atom, id: u32) -> Pid {
    Pid::new(node.clone(), id, 0, 1)
}

fn preencoded(term: &Term, split_at: Option<usize>) -> PreencodedEtfTerm {
    let mut bytes = Vec::new();
    encode_term(term, &mut bytes);
    let chunks = match split_at {
        Some(split) => vec![
            bytes[..split].to_vec().into_boxed_slice(),
            bytes[split..].to_vec().into_boxed_slice(),
        ],
        None => vec![bytes.into_boxed_slice()],
    };
    PreencodedEtfTerm::try_from_chunks(chunks).expect("valid non-empty term body")
}

fn frame_bytes(frame: &erly_dist::PreparedDistFrame) -> Vec<u8> {
    frame
        .chunks()
        .flat_map(|chunk| chunk.iter().copied())
        .collect()
}

#[test]
fn prepared_pid_send_keeps_chunks_and_does_not_advance_atom_cache() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let to = pid(&node, 9);
    let message = Term::Tuple(vec![
        Term::Atom(Atom::known("hello")),
        Term::SmallInteger(42),
    ]);
    let token = Term::Tuple(vec![
        Term::SmallInteger(3),
        Term::Atom(Atom::known("label")),
        Term::SmallInteger(4),
    ]);

    let flags = DFlags::default();
    let sender = Connection::establish(flags, 1, 1);
    let before = sender.atom_cache_stats().expect("default cache");
    let send = PreparedDistSend::new(
        from.clone(),
        PreparedDistSendTarget::Pid {
            pid: to.clone(),
            priority: false,
        },
        Some(preencoded(&token, Some(2))),
        preencoded(&message, Some(3)),
    );
    let frame = sender
        .prepare_preencoded_send(send)
        .expect("prepared send frames");
    let after = sender.atom_cache_stats().expect("default cache");
    assert_eq!(before, after, "prepared framing never advances atom cache");
    assert!(
        frame.chunks().count() >= 5,
        "token and payload stay segmented"
    );

    let mut receiver = Connection::establish(flags, 1, 1);
    let events = receiver.feed_bytes(&frame_bytes(&frame));
    assert_eq!(events.len(), 1);
    let DistEvent::Message(decoded) = &events[0] else {
        panic!("expected prepared message, got {:?}", events[0]);
    };
    assert_eq!(
        decoded.as_ref(),
        &DistMessage::SendSender {
            from,
            to,
            message,
            trace_token: Some(token),
        }
    );
}

#[test]
fn prepared_alias_send_round_trips_through_empty_distribution_header() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let alias = Ref::new(node, 1, &[11, 12, 0, 0, 0]).expect("alias ref");
    let message = Term::Binary(vec![0xa5; 17]);
    let flags = DFlags::default().clear(DFlag::AltactSig);
    let sender = Connection::establish(flags, 1, 1);
    let frame = sender
        .prepare_preencoded_send(PreparedDistSend::new(
            from.clone(),
            PreparedDistSendTarget::Alias {
                alias: alias.clone(),
                priority: false,
            },
            None,
            preencoded(&message, Some(7)),
        ))
        .expect("prepared alias send frames");
    let bytes = frame_bytes(&frame);
    assert_eq!(&bytes[4..7], &[131, b'D', 0]);

    let mut receiver = Connection::establish(flags, 1, 1);
    let events = receiver.feed_bytes(&bytes);
    assert_eq!(events.len(), 1);
    let DistEvent::Message(decoded) = &events[0] else {
        panic!("expected prepared alias message, got {:?}", events[0]);
    };
    assert_eq!(
        decoded.as_ref(),
        &DistMessage::AliasSend {
            from,
            alias,
            message,
            trace_token: None,
        }
    );
}

#[test]
fn prepared_registered_send_round_trips_both_trace_shapes() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let name = Atom::known("registered_server");
    let message = Term::Tuple(vec![
        Term::Atom(Atom::known("hello")),
        Term::SmallInteger(42),
    ]);
    let token = Term::Tuple(vec![
        Term::SmallInteger(3),
        Term::Atom(Atom::known("label")),
        Term::SmallInteger(4),
    ]);
    let flags = DFlags::default();

    for trace_token in [None, Some(token.clone())] {
        let sender = Connection::establish(flags, 1, 1);
        let frame = sender
            .prepare_preencoded_send(PreparedDistSend::new(
                from.clone(),
                PreparedDistSendTarget::RegName {
                    name: name.clone(),
                    priority: false,
                },
                trace_token.as_ref().map(|token| preencoded(token, Some(2))),
                preencoded(&message, Some(3)),
            ))
            .expect("prepared registered send frames");
        let bytes = frame_bytes(&frame);
        assert_eq!(&bytes[4..7], &[131, b'D', 0]);

        let mut receiver = Connection::establish(flags, 1, 1);
        let events = receiver.feed_bytes(&bytes);
        assert_eq!(events.len(), 1);
        let DistEvent::Message(decoded) = &events[0] else {
            panic!("expected prepared registered message, got {:?}", events[0]);
        };
        assert_eq!(
            decoded.as_ref(),
            &DistMessage::RegSend {
                from: from.clone(),
                to_name: name.clone(),
                message: message.clone(),
                trace_token,
            }
        );
    }
}

#[test]
fn prepared_priority_alias_uses_altact_and_keeps_trace_token() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let alias = Ref::new(node, 1, &[11, 12, 0, 0, 0]).expect("alias ref");
    let message = Term::Binary(vec![0xa5; 17]);
    let token = Term::Tuple(vec![
        Term::SmallInteger(3),
        Term::Atom(Atom::known("label")),
        Term::SmallInteger(4),
    ]);
    let flags = DFlags::default().set(DFlag::AltactSig);
    let sender = Connection::establish(flags, 1, 1);
    let frame = sender
        .prepare_preencoded_send(PreparedDistSend::new(
            from.clone(),
            PreparedDistSendTarget::Alias {
                alias: alias.clone(),
                priority: true,
            },
            Some(
                PreencodedEtfTerm::try_from_wrapped_chunks(
                    vec![104, 3, 97, 3].into_boxed_slice(),
                    vec![vec![119, 5, b'l', b'a', b'b', b'e', b'l'].into_boxed_slice()],
                    vec![97, 4].into_boxed_slice(),
                )
                .expect("wrapped sequence token"),
            ),
            preencoded(&message, Some(7)),
        ))
        .expect("prepared priority alias send frames");

    let mut receiver = Connection::establish(flags, 1, 1);
    let events = receiver.feed_bytes(&frame_bytes(&frame));
    assert_eq!(events.len(), 1);
    let DistEvent::Message(decoded) = &events[0] else {
        panic!(
            "expected prepared altact alias message, got {:?}",
            events[0]
        );
    };
    assert_eq!(
        decoded.as_ref(),
        &DistMessage::AltactSigSend {
            from,
            to: erly_dist::AltactTarget::Alias(alias),
            is_exit: false,
            prio: true,
            payload: message,
            trace_token: Some(token),
        }
    );
}

#[test]
fn prepared_priority_pid_and_registered_name_use_altact() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let target_pid = pid(&node, 9);
    let target_name = Atom::known("registered_server");
    let message = Term::Tuple(vec![
        Term::Atom(Atom::known("hello")),
        Term::SmallInteger(42),
    ]);
    let token = Term::Tuple(vec![
        Term::SmallInteger(3),
        Term::Atom(Atom::known("label")),
        Term::SmallInteger(4),
    ]);
    let flags = DFlags::default().set(DFlag::AltactSig);

    for (target, expected) in [
        (
            PreparedDistSendTarget::Pid {
                pid: target_pid.clone(),
                priority: true,
            },
            erly_dist::AltactTarget::Pid(target_pid),
        ),
        (
            PreparedDistSendTarget::RegName {
                name: target_name.clone(),
                priority: true,
            },
            erly_dist::AltactTarget::Name(target_name),
        ),
    ] {
        let sender = Connection::establish(flags, 1, 1);
        let frame = sender
            .prepare_preencoded_send(PreparedDistSend::new(
                from.clone(),
                target,
                Some(preencoded(&token, Some(2))),
                preencoded(&message, Some(3)),
            ))
            .expect("prepared priority send frames");

        let mut receiver = Connection::establish(flags, 1, 1);
        let events = receiver.feed_bytes(&frame_bytes(&frame));
        assert_eq!(events.len(), 1);
        let DistEvent::Message(decoded) = &events[0] else {
            panic!("expected prepared altact message, got {:?}", events[0]);
        };
        assert_eq!(
            decoded.as_ref(),
            &DistMessage::AltactSigSend {
                from: from.clone(),
                to: expected,
                is_exit: false,
                prio: true,
                payload: message.clone(),
                trace_token: Some(token.clone()),
            }
        );
    }
}

#[test]
fn prepared_priority_pid_falls_back_without_altact() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let to = pid(&node, 9);
    let message = Term::Atom(Atom::known("payload"));
    let flags = DFlags::default().clear(DFlag::AltactSig);
    let sender = Connection::establish(flags, 1, 1);
    let frame = sender
        .prepare_preencoded_send(PreparedDistSend::new(
            from.clone(),
            PreparedDistSendTarget::Pid {
                pid: to.clone(),
                priority: true,
            },
            None,
            preencoded(&message, None),
        ))
        .expect("priority send falls back to the negotiated legacy form");

    let mut receiver = Connection::establish(flags, 1, 1);
    let events = receiver.feed_bytes(&frame_bytes(&frame));
    assert_eq!(events.len(), 1);
    let DistEvent::Message(decoded) = &events[0] else {
        panic!("expected legacy pid message, got {:?}", events[0]);
    };
    assert_eq!(
        decoded.as_ref(),
        &DistMessage::SendSender {
            from,
            to,
            message,
            trace_token: None,
        }
    );
}

#[test]
fn prepared_alias_rejection_returns_the_exact_source() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let alias = Ref::new(node, 1, &[11]).expect("alias ref");
    let message = Term::Atom(Atom::known("payload"));
    let flags = DFlags::default()
        .clear(DFlag::AltactSig)
        .clear(DFlag::Alias);
    let sender = Connection::establish(flags, 1, 1);
    let failure = sender
        .prepare_preencoded_send(PreparedDistSend::new(
            from,
            PreparedDistSendTarget::Alias {
                alias,
                priority: false,
            },
            None,
            preencoded(&message, None),
        ))
        .expect_err("alias capability is required");
    let (kind, send) = failure.into_parts();
    assert_eq!(
        kind,
        PreparedDistSendFailureKind::FeatureNotNegotiated(DFlag::Alias)
    );

    let enabled = Connection::establish(flags.set(DFlag::Alias), 1, 1);
    assert!(enabled.prepare_preencoded_send(send).is_ok());
}

#[test]
fn prepared_no_header_send_uses_otp_pass_through_shape() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let to = pid(&node, 9);
    let message = Term::Atom(Atom::known("payload"));
    let flags = DFlags::default()
        .clear(DFlag::DistHdrAtomCache)
        .clear(DFlag::Fragments);
    let sender = Connection::establish(flags, 1, 1);
    let frame = sender
        .prepare_preencoded_send(PreparedDistSend::new(
            from,
            PreparedDistSendTarget::Pid {
                pid: to,
                priority: false,
            },
            None,
            preencoded(&message, None),
        ))
        .expect("pass-through send frames");
    let bytes = frame_bytes(&frame);
    assert_eq!(&bytes[4..6], &[b'p', 131]);
    assert!(
        bytes[6..].windows(2).any(|window| window == [131, 119]),
        "payload receives its own ETF version byte"
    );
}

#[test]
fn prepared_budget_is_exact_for_negotiated_frame_shape() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let to = pid(&node, 9);
    let target = PreparedDistSendTarget::Pid {
        pid: to,
        priority: false,
    };
    let sender = Connection::establish(DFlags::default(), 1, 1);
    let budget = sender
        .prepared_send_term_budget(&from, &target)
        .expect("negotiated traced send has a budget");
    let token_len = 17;
    let message_len = 50;
    let token = PreencodedEtfTerm::try_from_chunks(vec![vec![97; token_len].into_boxed_slice()])
        .expect("non-empty token body");
    let message =
        PreencodedEtfTerm::try_from_chunks(vec![vec![97; message_len].into_boxed_slice()])
            .expect("non-empty message body");
    let frame = sender
        .prepare_preencoded_send(PreparedDistSend::new(from, target, Some(token), message))
        .expect("exact-budget send frames");
    let overhead = (u32::MAX as usize) - budget;
    assert_eq!(
        frame.remaining_len(),
        4 + overhead + token_len + message_len
    );
}

#[test]
fn prepared_registered_budget_is_exact_for_negotiated_frame_shape() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let target = PreparedDistSendTarget::RegName {
        name: Atom::known("registered_server"),
        priority: false,
    };
    let sender = Connection::establish(DFlags::default(), 1, 1);
    let budget = sender
        .prepared_send_term_budget(&from, &target)
        .expect("negotiated registered send has a budget");
    let token_len = 17;
    let message_len = 50;
    let token = PreencodedEtfTerm::try_from_chunks(vec![vec![97; token_len].into_boxed_slice()])
        .expect("non-empty token body");
    let message =
        PreencodedEtfTerm::try_from_chunks(vec![vec![97; message_len].into_boxed_slice()])
            .expect("non-empty message body");
    let frame = sender
        .prepare_preencoded_send(PreparedDistSend::new(from, target, Some(token), message))
        .expect("exact-budget registered send frames");
    let overhead = (u32::MAX as usize) - budget;
    assert_eq!(
        frame.remaining_len(),
        4 + overhead + token_len + message_len
    );
}

#[test]
fn prepared_spawn_request_retains_segmented_options_and_arguments() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let group_leader = pid(&node, 8);
    let request_id = Ref::new(node, 1, &[41, 42]).expect("request ref");
    let options = Term::List {
        elements: vec![
            Term::Atom(Atom::known("link")),
            Term::Atom(Atom::known("monitor")),
        ],
        tail: Box::new(Term::Nil),
    };
    let arguments = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::Nil),
    };
    let flags = DFlags::default().set(DFlag::Spawn);
    let sender = Connection::establish(flags, 1, 1);
    let frame = sender
        .prepare_preencoded_spawn_request(PreparedDistSpawnRequest::new(
            request_id.clone(),
            from.clone(),
            group_leader.clone(),
            Atom::known("worker"),
            Atom::known("start"),
            2,
            preencoded(&options, Some(3)),
            preencoded(&arguments, Some(4)),
        ))
        .expect("prepared spawn request frames");
    assert!(
        frame.chunks().count() >= 5,
        "options and arguments stay segmented"
    );

    let mut receiver = Connection::establish(flags, 1, 1);
    let events = receiver.feed_bytes(&frame_bytes(&frame));
    assert_eq!(events.len(), 1);
    let DistEvent::Message(decoded) = &events[0] else {
        panic!("expected prepared spawn request, got {:?}", events[0]);
    };
    let DistMessage::SpawnRequest {
        request_id: decoded_ref,
        from: decoded_from,
        group_leader: decoded_group_leader,
        module,
        function,
        arity,
        arg_list,
        options: decoded_options,
        trace_token,
    } = decoded.as_ref()
    else {
        panic!("expected prepared spawn request, got {decoded:?}");
    };
    assert_eq!(decoded_ref, &request_id);
    assert_eq!(decoded_from, &from);
    assert_eq!(decoded_group_leader, &group_leader);
    assert_eq!(module, &Atom::known("worker"));
    assert_eq!(function, &Atom::known("start"));
    assert_eq!(*arity, 2);
    assert_eq!(arg_list, &arguments);
    assert_eq!(
        decoded_options.options().expect("proper options"),
        &[SpawnOption::Link, SpawnOption::Monitor]
    );
    assert!(trace_token.is_none());
}

#[test]
fn prepared_spawn_rejection_returns_the_exact_source() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let group_leader = pid(&node, 8);
    let request_id = Ref::new(node, 1, &[41]).expect("request ref");
    let disabled_flags = DFlags::default().clear(DFlag::Spawn);
    let disabled = Connection::establish(disabled_flags, 1, 1);
    let failure = disabled
        .prepare_preencoded_spawn_request(PreparedDistSpawnRequest::new(
            request_id,
            from,
            group_leader,
            Atom::known("worker"),
            Atom::known("start"),
            0,
            preencoded(&Term::Nil, None),
            preencoded(&Term::Nil, None),
        ))
        .expect_err("spawn capability is required");
    let (kind, request) = failure.into_parts();
    assert_eq!(
        kind,
        PreparedDistSpawnRequestFailureKind::FeatureNotNegotiated(DFlag::Spawn)
    );

    let enabled = Connection::establish(disabled_flags.set(DFlag::Spawn), 1, 1);
    assert!(enabled.prepare_preencoded_spawn_request(request).is_ok());
}

#[test]
fn prepared_spawn_budget_is_exact_for_segmented_control_and_payload() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let group_leader = pid(&node, 8);
    let request_id = Ref::new(node, 1, &[41]).expect("request ref");
    let sender = Connection::establish(DFlags::default().set(DFlag::Spawn), 1, 1);
    let budget = sender
        .prepared_spawn_request_term_budget(
            &request_id,
            &from,
            &group_leader,
            &Atom::known("worker"),
            &Atom::known("start"),
            u32::MAX,
        )
        .expect("negotiated spawn request has a budget");
    let options_len = 17;
    let arguments_len = 50;
    let options =
        PreencodedEtfTerm::try_from_chunks(vec![vec![97; options_len].into_boxed_slice()])
            .expect("non-empty options body");
    let arguments =
        PreencodedEtfTerm::try_from_chunks(vec![vec![97; arguments_len].into_boxed_slice()])
            .expect("non-empty arguments body");
    let frame = sender
        .prepare_preencoded_spawn_request(PreparedDistSpawnRequest::new(
            request_id,
            from,
            group_leader,
            Atom::known("worker"),
            Atom::known("start"),
            u32::MAX,
            options,
            arguments,
        ))
        .expect("exact-budget spawn request frames");
    let overhead = (u32::MAX as usize) - budget;
    assert_eq!(
        frame.remaining_len(),
        4 + overhead + options_len + arguments_len
    );
}

#[test]
fn prepared_spawn_reply_budget_matches_its_exact_control_prefix() {
    let node = Atom::known("sender@host");
    let to = pid(&node, 7);
    let request_id = Ref::new(node, 1, &[41, 42]).expect("request ref");
    for header in [false, true] {
        let mut flags = DFlags::default().set(DFlag::Spawn);
        if !header {
            flags = flags.clear(DFlag::DistHdrAtomCache).clear(DFlag::Fragments);
        } else {
            flags = flags.set(DFlag::DistHdrAtomCache);
        }
        for result in [
            SpawnResult::Spawned(to.clone()),
            SpawnResult::Error(Atom::known("system_limit")),
        ] {
            let sender = Connection::establish(flags, 1, 1);
            let reply = PreparedDistSpawnReply::new(
                request_id.clone(),
                to.clone(),
                SpawnReplyFlags::from_raw(3),
                result,
            );
            let budget = sender
                .prepared_spawn_reply_term_budget(&reply)
                .expect("negotiated reply allowance");
            let token_len = 17;
            let token =
                PreencodedEtfTerm::try_from_chunks(vec![vec![97; token_len].into_boxed_slice()])
                    .expect("nonempty token segment");
            let frame = sender
                .prepare_preencoded_spawn_reply(reply.with_trace_token(token))
                .expect("exact allowance frames");
            let overhead = (u32::MAX as usize) - budget;
            assert_eq!(frame.remaining_len(), 4 + overhead + token_len);
        }
    }
    let disabled = Connection::establish(DFlags::default().clear(DFlag::Spawn), 1, 1);
    let reply = PreparedDistSpawnReply::new(
        request_id,
        to,
        SpawnReplyFlags::from_raw(0),
        SpawnResult::Error(Atom::known("badopt")),
    );
    assert_eq!(
        disabled.prepared_spawn_reply_term_budget(&reply),
        Err(PreparedDistSpawnReplyFailureKind::FeatureNotNegotiated(
            DFlag::Spawn
        ))
    );
}

#[test]
fn prepared_spawn_reply_is_a_control_only_round_trip() {
    let node = Atom::known("sender@host");
    let to = pid(&node, 7);
    let child = pid(&node, 9);
    let request_id = Ref::new(node, 1, &[41, 42]).expect("request ref");
    let flags = DFlags::default().set(DFlag::Spawn);
    let sender = Connection::establish(flags, 1, 1);
    let frame = sender
        .prepare_preencoded_spawn_reply(PreparedDistSpawnReply::new(
            request_id.clone(),
            to.clone(),
            SpawnReplyFlags::from_raw(3),
            SpawnResult::Spawned(child.clone()),
        ))
        .expect("prepared spawn reply frames");
    assert_eq!(frame.chunks().count(), 1, "reply is one control segment");

    let mut receiver = Connection::establish(flags, 1, 1);
    let events = receiver.feed_bytes(&frame_bytes(&frame));
    assert_eq!(events.len(), 1);
    let DistEvent::Message(decoded) = &events[0] else {
        panic!("expected prepared spawn reply, got {:?}", events[0]);
    };
    assert_eq!(
        decoded.as_ref(),
        &DistMessage::SpawnReply {
            request_id,
            to,
            flags: SpawnReplyFlags::from_raw(3),
            result: SpawnResult::Spawned(child),
            trace_token: None,
        }
    );
}

#[test]
fn prepared_spawn_reply_rejection_returns_the_exact_source() {
    let node = Atom::known("sender@host");
    let to = pid(&node, 7);
    let request_id = Ref::new(node, 1, &[41]).expect("request ref");
    let disabled_flags = DFlags::default().clear(DFlag::Spawn);
    let disabled = Connection::establish(disabled_flags, 1, 1);
    let failure = disabled
        .prepare_preencoded_spawn_reply(PreparedDistSpawnReply::new(
            request_id,
            to,
            SpawnReplyFlags::from_raw(0),
            SpawnResult::Error(Atom::known("system_limit")),
        ))
        .expect_err("spawn capability is required");
    let (kind, reply) = failure.into_parts();
    assert_eq!(
        kind,
        PreparedDistSpawnReplyFailureKind::FeatureNotNegotiated(DFlag::Spawn)
    );

    let enabled = Connection::establish(disabled_flags.set(DFlag::Spawn), 1, 1);
    assert!(enabled.prepare_preencoded_spawn_reply(reply).is_ok());
}

#[test]
fn prepared_traced_spawn_frames_preserve_segment_order_and_rejection() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let child = pid(&node, 9);
    let request_id = Ref::new(node, 1, &[41, 42]).expect("request ref");
    let token = Term::Tuple(vec![
        Term::SmallInteger(3),
        Term::SmallInteger(37),
        Term::SmallInteger(43),
        Term::Pid(from.clone()),
        Term::SmallInteger(7),
    ]);
    let options = Term::List {
        elements: vec![Term::Atom(Atom::known("monitor"))],
        tail: Box::new(Term::Nil),
    };
    let arguments = Term::List {
        elements: vec![Term::Pid(from.clone())],
        tail: Box::new(Term::Nil),
    };
    for flags in [
        DFlags::default().set(DFlag::Spawn),
        DFlags::default()
            .set(DFlag::Spawn)
            .clear(DFlag::DistHdrAtomCache)
            .clear(DFlag::Fragments),
    ] {
        let disabled = Connection::establish(flags.clear(DFlag::Spawn), 1, 1);
        let request = PreparedDistSpawnRequest::new(
            request_id.clone(),
            from.clone(),
            from.clone(),
            Atom::known("worker"),
            Atom::known("start"),
            1,
            preencoded(&options, Some(3)),
            preencoded(&arguments, Some(3)),
        )
        .with_trace_token(preencoded(&token, Some(4)));
        let (kind, request) = disabled
            .prepare_preencoded_spawn_request(request)
            .expect_err("disabled spawn retains every segment")
            .into_parts();
        assert_eq!(
            kind,
            PreparedDistSpawnRequestFailureKind::FeatureNotNegotiated(DFlag::Spawn)
        );
        let sender = Connection::establish(flags, 1, 1);
        let mut frame = sender
            .prepare_preencoded_spawn_request(request)
            .expect("recovered traced request frames");
        let expected = frame_bytes(&frame);
        let mut actual = Vec::new();
        while !frame.is_empty() {
            actual.push(frame.front_chunk()[0]);
            frame.advance_front(1);
        }
        assert_eq!(actual, expected);
        let mut receiver = Connection::establish(flags, 1, 1);
        let events = receiver.feed_bytes(&actual);
        let [DistEvent::Message(decoded)] = events.as_slice() else {
            panic!("expected one traced spawn request: {events:?}");
        };
        assert_eq!(
            decoded.as_ref(),
            &DistMessage::SpawnRequest {
                request_id: request_id.clone(),
                from: from.clone(),
                group_leader: from.clone(),
                module: Atom::known("worker"),
                function: Atom::known("start"),
                arity: 1,
                options: vec![SpawnOption::Monitor].into(),
                arg_list: arguments.clone(),
                trace_token: Some(token.clone()),
            }
        );
        for result in [
            SpawnResult::Spawned(child.clone()),
            SpawnResult::Error(Atom::known("badopt")),
        ] {
            let reply = PreparedDistSpawnReply::new(
                request_id.clone(),
                from.clone(),
                SpawnReplyFlags::from_raw(0),
                result.clone(),
            )
            .with_trace_token(preencoded(&token, Some(4)));
            let (kind, reply) = disabled
                .prepare_preencoded_spawn_reply(reply)
                .expect_err("disabled spawn retains reply token")
                .into_parts();
            assert_eq!(
                kind,
                PreparedDistSpawnReplyFailureKind::FeatureNotNegotiated(DFlag::Spawn)
            );
            let frame = sender
                .prepare_preencoded_spawn_reply(reply)
                .expect("recovered traced reply frames");
            let mut receiver = Connection::establish(flags, 1, 1);
            let events = receiver.feed_bytes(&frame_bytes(&frame));
            let [DistEvent::Message(decoded)] = events.as_slice() else {
                panic!("expected one traced spawn reply: {events:?}");
            };
            assert_eq!(
                decoded.as_ref(),
                &DistMessage::SpawnReply {
                    request_id: request_id.clone(),
                    to: from.clone(),
                    flags: SpawnReplyFlags::from_raw(0),
                    result,
                    trace_token: Some(token.clone()),
                }
            );
        }
    }
}

#[test]
fn borrowed_spawn_options_preserve_order_unknown_graphs_and_improper_heads() {
    use erly_dist::SpawnOptList;
    use erly_etf::decode_term;

    let unknown = Term::Tuple(vec![
        Term::Atom(Atom::known("custom")),
        Term::List {
            elements: vec![Term::Binary(vec![1, 2, 3])],
            tail: Box::new(Term::Nil),
        },
    ]);
    for tail in [Term::Nil, Term::Atom(Atom::known("bad_tail"))] {
        let source = SpawnOptList::improper(
            vec![
                SpawnOption::Link,
                SpawnOption::Other(unknown.clone()),
                SpawnOption::Link,
            ],
            tail.clone(),
        );
        let expected = Term::List {
            elements: vec![
                Term::Atom(Atom::known("link")),
                unknown.clone(),
                Term::Atom(Atom::known("link")),
            ],
            tail: Box::new(tail),
        };
        let mut first = Vec::new();
        source
            .encode_term(&mut first)
            .expect("original list fits ETF width");
        let mut second = Vec::new();
        source
            .encode_term(&mut second)
            .expect("retry retains the same source");
        assert_eq!(first, second);
        let (decoded, rest) = decode_term(&first).expect("encoded exact option list");
        assert!(rest.is_empty());
        assert_eq!(decoded, expected);
    }
    let source = SpawnOptList::improper(Vec::new(), Term::Atom(Atom::known("not_a_list")));
    let mut bytes = Vec::new();
    source
        .encode_term(&mut bytes)
        .expect("empty improper source has only its tail");
    assert_eq!(
        decode_term(&bytes).expect("tail decodes").0,
        Term::Atom(Atom::known("not_a_list"))
    );
}

#[test]
fn removing_unwritten_trace_token_preserves_exact_plain_frames_and_segments() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let child = pid(&node, 9);
    let reference = Ref::new(node, 1, &[41, 42]).expect("request ref");
    let token = Term::Tuple(vec![Term::SmallInteger(3), Term::SmallInteger(37)]);
    let payload = Term::Binary(vec![0xab; 4097]);
    let options = Term::List {
        elements: vec![Term::Atom(Atom::known("link"))],
        tail: Box::new(Term::Nil),
    };
    for header in [false, true] {
        for sender_flag in [false, true] {
            for altact in [false, true] {
                let mut flags = DFlags::default()
                    .set(DFlag::Spawn)
                    .set(DFlag::Alias)
                    .clear(DFlag::DistHdrAtomCache)
                    .clear(DFlag::Fragments)
                    .clear(DFlag::SendSender)
                    .clear(DFlag::AltactSig);
                if header {
                    flags = flags.set(DFlag::DistHdrAtomCache);
                }
                if sender_flag {
                    flags = flags.set(DFlag::SendSender);
                }
                if altact {
                    flags = flags.set(DFlag::AltactSig);
                }
                let connection = Connection::establish(flags, 1, 1);
                let mut pairs = Vec::new();
                for priority in [false, true] {
                    for target in [
                        PreparedDistSendTarget::Pid {
                            pid: child.clone(),
                            priority,
                        },
                        PreparedDistSendTarget::RegName {
                            name: Atom::known("server"),
                            priority,
                        },
                        PreparedDistSendTarget::Alias {
                            alias: reference.clone(),
                            priority,
                        },
                    ] {
                        let frame = |traced: bool| {
                            connection
                                .prepare_preencoded_send(PreparedDistSend::new(
                                    from.clone(),
                                    target.clone(),
                                    traced.then(|| preencoded(&token, Some(2))),
                                    preencoded(&payload, Some(17)),
                                ))
                                .expect("original prepared send")
                        };
                        pairs.push((frame(false), frame(true)));
                    }
                }
                let request = |traced: bool| {
                    let request = PreparedDistSpawnRequest::new(
                        reference.clone(),
                        from.clone(),
                        from.clone(),
                        Atom::known("worker"),
                        Atom::known("start"),
                        1,
                        preencoded(&options, Some(3)),
                        preencoded(&payload, Some(17)),
                    );
                    connection
                        .prepare_preencoded_spawn_request(if traced {
                            request.with_trace_token(preencoded(&token, Some(2)))
                        } else {
                            request
                        })
                        .expect("original request")
                };
                pairs.push((request(false), request(true)));
                let reply = |traced: bool| {
                    let reply = PreparedDistSpawnReply::new(
                        reference.clone(),
                        from.clone(),
                        SpawnReplyFlags::from_raw(3),
                        SpawnResult::Spawned(child.clone()),
                    );
                    connection
                        .prepare_preencoded_spawn_reply(if traced {
                            reply.with_trace_token(preencoded(&token, Some(2)))
                        } else {
                            reply
                        })
                        .expect("original reply")
                };
                pairs.push((reply(false), reply(true)));
                for (plain, mut traced) in pairs {
                    let originals = traced
                        .chunks()
                        .map(|part| (part.as_ptr(), part.len()))
                        .collect::<Vec<_>>();
                    let removed = traced
                        .take_trace_token_before_write()
                        .expect("the original unwritten token is returned");
                    assert_eq!(frame_bytes(&traced), frame_bytes(&plain));
                    for part in traced.chunks() {
                        assert!(
                            originals.contains(&(part.as_ptr(), part.len())),
                            "non-token segments keep their exact original byte owners"
                        );
                    }
                    assert!(traced.take_trace_token_before_write().is_none());
                    drop(removed);
                }
            }
        }
    }
}

#[test]
fn trace_token_removal_refuses_after_any_prefix_byte_is_written() {
    let node = Atom::known("sender@host");
    let from = pid(&node, 7);
    let connection = Connection::establish(DFlags::default(), 1, 1);
    let mut frame = connection
        .prepare_preencoded_send(PreparedDistSend::new(
            from.clone(),
            PreparedDistSendTarget::Pid {
                pid: from,
                priority: false,
            },
            Some(preencoded(&Term::SmallInteger(37), None)),
            preencoded(&Term::Nil, None),
        ))
        .expect("original traced send");
    frame.advance_front(1);
    let original = frame_bytes(&frame);
    let remaining = frame.remaining_len();
    assert!(frame.take_trace_token_before_write().is_none());
    assert_eq!(frame_bytes(&frame), original);
    assert_eq!(frame.remaining_len(), remaining);
    // The borrowed view above and the mutable write cursor must agree on the
    // same remaining bytes: drain the frame through the cursor and compare.
    let mut written = Vec::with_capacity(remaining);
    while !frame.is_empty() {
        let front = frame.front_chunk().to_vec();
        frame.advance_front(front.len());
        written.extend_from_slice(&front);
    }
    assert_eq!(written, original);
}
