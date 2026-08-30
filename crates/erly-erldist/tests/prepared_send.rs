//! Prepared distribution send coverage.
//!
//! Constructed input is appropriate here: these tests pin segmented ownership,
//! cache-neutral framing, and source-preserving rejection. Real-OTP coverage
//! for the emitted send control shapes remains in `erldist_oracle.rs`.

use erly_erldist::{
    Connection, DFlag, DFlags, DistEvent, DistMessage, PreencodedEtfTerm, PreparedDistSend,
    PreparedDistSendFailureKind, PreparedDistSendTarget,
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

fn frame_bytes(frame: &erly_erldist::PreparedDistFrame) -> Vec<u8> {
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
        PreparedDistSendTarget::Pid(to.clone()),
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
            to: erly_erldist::AltactTarget::Alias(alias),
            is_exit: false,
            prio: true,
            payload: message,
            trace_token: Some(token),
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
            PreparedDistSendTarget::Pid(to),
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
    let target = PreparedDistSendTarget::Pid(to);
    let sender = Connection::establish(DFlags::default(), 1, 1);
    let budget = sender
        .prepared_send_term_budget(&from, &target, true, 4096)
        .expect("negotiated traced send has a budget");
    let token_len = 17;
    let message_len = budget - token_len;
    let token = PreencodedEtfTerm::try_from_chunks(vec![vec![97; token_len].into_boxed_slice()])
        .expect("non-empty token body");
    let message =
        PreencodedEtfTerm::try_from_chunks(vec![vec![97; message_len].into_boxed_slice()])
            .expect("non-empty message body");
    let frame = sender
        .prepare_preencoded_send(PreparedDistSend::new(from, target, Some(token), message))
        .expect("exact-budget send frames");
    assert_eq!(frame.remaining_len(), 4096);
}
