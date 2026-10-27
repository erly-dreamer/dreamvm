use super::*;

fn publish(inbox: &mut Inbox, value: i64, priority: bool) {
    let word = dreamvm_term::execution_word_proof().small(value).unwrap();
    let reservation = inbox
        .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, priority, 1)
        .unwrap();
    inbox.publish_reserved_messages(reservation, Box::new([word]));
}

fn current(inbox: &Inbox) -> Option<i64> {
    inbox
        .current_beam_receive_candidate()
        .unwrap()
        .map(|candidate| {
            inbox
                .with_resident_receive_candidate_words(&candidate, |word, _| {
                    match dreamvm_term::execution_word_proof()
                        .classify_public(word)
                        .unwrap()
                    {
                        dreamvm_term::DecodedExecutionWord::Small(value) => value,
                        _ => panic!("the law publishes only small values"),
                    }
                })
                .unwrap()
        })
}

#[test]
fn normalized_suffix_needs_fetch_while_native_scan_keeps_whole_inbox() {
    let mut inbox = Inbox::new();
    publish(&mut inbox, 1, false);
    publish(&mut inbox, 2, false);
    assert_eq!(current(&inbox), None);
    assert!(inbox.next_resident_receive_candidate().unwrap().is_some());
    inbox.fetch_normalized_receive_prefix();
    assert_eq!(current(&inbox), Some(1));
    let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox.advance_resident_receive_candidate(&selected).unwrap();
    assert_eq!(current(&inbox), Some(2));
    let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox.advance_resident_receive_candidate(&selected).unwrap();
    publish(&mut inbox, 3, false);
    assert_eq!(current(&inbox), None);
    inbox.fetch_normalized_receive_prefix();
    assert_eq!(current(&inbox), Some(3));
}

#[test]
fn unfetched_priority_suffix_does_not_replace_a_private_ordinary_candidate() {
    let mut inbox = Inbox::new();
    publish(&mut inbox, 1, false);
    inbox.fetch_normalized_receive_prefix();
    publish(&mut inbox, 2, true);
    assert_eq!(current(&inbox), Some(1));
    let original = inbox.current_beam_receive_candidate().unwrap().unwrap();
    let native = inbox.next_resident_receive_candidate().unwrap().unwrap();
    assert_eq!(native.lane, ResidentReceiveLane::Priority);
    inbox.fetch_normalized_receive_prefix();
    assert_eq!(current(&inbox), Some(2));
    assert!(
        inbox.validate_resident_receive_candidate(&original).is_ok(),
        "retained BEAM match keeps its original lane"
    );
}

#[test]
fn removals_and_bulk_flush_preserve_the_private_partition_in_both_lanes() {
    let mut inbox = Inbox::new();
    for value in [1, 2] {
        publish(&mut inbox, value, false);
    }
    for value in [3, 4] {
        publish(&mut inbox, value, true);
    }
    inbox.fetch_normalized_receive_prefix();
    publish(&mut inbox, 5, false);
    publish(&mut inbox, 6, true);
    let prepared = inbox
        .prepare_resident_message_flush(|word| {
            let proof = dreamvm_term::execution_word_proof();
            Ok::<_, ()>(word == proof.small(1).unwrap() || word == proof.small(3).unwrap())
        })
        .unwrap();
    assert_eq!(inbox.commit_resident_message_flush(prepared), 2);
    assert_eq!(
        (
            inbox.receive_private_end,
            inbox.priority_receive_private_end
        ),
        (1, 1)
    );
    assert_eq!(
        (inbox.receive_inner_end, inbox.priority_receive_inner_end),
        (1, 1)
    );
    assert_eq!(current(&inbox), Some(4));
    let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox.commit_resident_receive_candidate(selected);
    assert_eq!(current(&inbox), Some(2));
    let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox.commit_resident_receive_candidate(selected);
    assert_eq!(current(&inbox), None);
    inbox.reset_save();
    assert_eq!(
        current(&inbox),
        None,
        "SaveFirst does not fetch outer messages"
    );
    inbox.fetch_normalized_receive_prefix();
    assert_eq!(current(&inbox), Some(6));
}

#[test]
fn private_signal_fold_stays_before_an_unfetched_priority_suffix() {
    let mut inbox = Inbox::new();
    let proof = dreamvm_term::execution_word_proof();
    let domain = dreamvm_term::VmIdentityDomain::new();
    inbox.push_signal(Signal::AliasMsg {
        alias: domain.mint_ref([1, 0, 0]).unwrap(),
        from: dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
        msg: crate::signal_queue::ResidentSignalRoot::unpublished(proof.small(1).unwrap()),
        token: ResidentInboxMsgToken::Undefined,
        message_data: crate::signal_queue::ResidentSignalMessageData::empty(
            crate::inbox::InboxMessageDataMode::OnHeap,
        ),
        priority: true,
        publication_epoch: None,
    });
    inbox.fetch_normalized_receive_prefix();
    publish(&mut inbox, 2, true);
    let generation = core::num::NonZeroU64::new(1).unwrap();
    assert!(
        inbox
            .install_resident_signal_fold_placeholder(false, generation)
            .is_some()
    );
    let reservation = inbox
        .reserve_resident_signal_fold_publication(generation, true, 1, None)
        .unwrap();
    inbox.publish_resident_signal_fold(
        reservation,
        proof.small(1).unwrap(),
        ResidentInboxMsgToken::Undefined,
        None,
    );
    assert_eq!(current(&inbox), Some(1));
    let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox.advance_resident_receive_candidate(&selected).unwrap();
    assert_eq!(current(&inbox), None);
    inbox.fetch_normalized_receive_prefix();
    assert_eq!(current(&inbox), Some(2));
}

#[test]
fn signal_visibility_revisits_a_native_cursor_past_the_original_slot() {
    for priority in [false, true] {
        for deferred in [false, true] {
            let mut inbox = Inbox::new();
            let proof = dreamvm_term::execution_word_proof();
            let domain = dreamvm_term::VmIdentityDomain::new();
            inbox.push_signal(Signal::AliasMsg {
                alias: domain.mint_ref([1, 0, 0]).unwrap(),
                from: dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                    "system",
                )),
                msg: crate::signal_queue::ResidentSignalRoot::unpublished(proof.small(1).unwrap()),
                token: ResidentInboxMsgToken::Undefined,
                message_data: crate::signal_queue::ResidentSignalMessageData::empty(
                    InboxMessageDataMode::OnHeap,
                ),
                priority,
                publication_epoch: None,
            });
            let generation = core::num::NonZeroU64::new(1).unwrap();
            let _source = inbox
                .install_resident_signal_fold_placeholder(false, generation)
                .unwrap();
            publish(&mut inbox, 2, false);
            let mut cursor = inbox.resident_mailbox_await_cursor().unwrap();
            let later = inbox
                .next_resident_mailbox_await_candidate(&mut cursor)
                .unwrap()
                .unwrap();
            assert_eq!(later.index, 1);
            inbox
                .advance_resident_mailbox_await_candidate(&mut cursor, &later)
                .unwrap();
            assert!(
                inbox
                    .next_resident_mailbox_await_candidate(&mut cursor)
                    .unwrap()
                    .is_none()
            );

            let reservation = inbox
                .reserve_resident_signal_fold_publication(generation, priority, 1, None)
                .unwrap();
            let before = inbox.publication_snapshot();
            inbox
                .cancel_resident_signal_fold_publication(reservation)
                .unwrap();
            assert_eq!(inbox.publication_snapshot(), before);
            let reservation = inbox
                .reserve_resident_signal_fold_publication(generation, priority, 1, None)
                .unwrap();
            if deferred {
                inbox.defer_resident_signal_fold(
                    reservation,
                    7,
                    DeferredSignalToken::Resident(ResidentInboxMsgToken::Undefined),
                    None,
                );
                assert!(
                    inbox
                        .next_resident_mailbox_await_candidate(&mut cursor)
                        .unwrap()
                        .is_none(),
                    "the newly installed barrier precedes the later message"
                );
                assert_eq!(cursor.ordinary, 0, "the skipped signal becomes a barrier");
                let reservation = inbox.reserve_deferred_message_publication(0, 7, 1).unwrap();
                let barrier = inbox.publication_snapshot();
                inbox
                    .cancel_deferred_message_publication(reservation)
                    .unwrap();
                assert_eq!(inbox.publication_snapshot(), barrier);
                let reservation = inbox.reserve_deferred_message_publication(0, 7, 1).unwrap();
                inbox.publish_deferred_signal_message(reservation, proof.small(1).unwrap(), None);
                assert_ne!(inbox.receive_generation().unwrap(), cursor.generation);
            } else {
                inbox.publish_resident_signal_fold(
                    reservation,
                    proof.small(1).unwrap(),
                    ResidentInboxMsgToken::Undefined,
                    None,
                );
            }
            let folded = inbox
                .next_resident_mailbox_await_candidate(&mut cursor)
                .unwrap()
                .expect("the folded message appears before the old watermark");
            assert_eq!(
                inbox
                    .with_resident_mailbox_await_candidate_words(&folded, |word, _| word)
                    .unwrap(),
                proof.small(1).unwrap()
            );
        }
    }
}

#[test]
fn existing_inner_message_and_mixed_fetched_cohort_have_distinct_visibility() {
    let mut inner = Inbox::new();
    publish(&mut inner, 1, false);
    inner.fetch_normalized_receive_prefix();
    inner.push_signal(Signal::UnlinkAck {
        from: test_pid(),
        id: 7,
    });
    inner.fetch_normalized_receive_prefix();
    assert_eq!(current(&inner), Some(1));
    assert_eq!(inner.inner_message_count(), 1);

    let mut mixed = Inbox::new();
    publish(&mut mixed, 1, false);
    mixed.push_signal(Signal::UnlinkAck {
        from: test_pid(),
        id: 7,
    });
    mixed.fetch_normalized_receive_prefix();
    assert_eq!(
        current(&mixed),
        None,
        "the whole mixed cohort enters middle"
    );
    assert_eq!(mixed.inner_message_count(), 0);
    assert_eq!(mixed.message_len(), inner.message_len());
    assert!(mixed.has_middle_receive_entries());
    assert!(matches!(
        mixed.next_signal(false),
        Some(Signal::UnlinkAck { id: 7, .. })
    ));
    mixed.promote_handled_receive_prefix();
    assert_eq!(current(&mixed), Some(1));
}

#[test]
fn captured_cohort_is_classified_only_after_its_final_arrival_front() {
    let mut inbox = Inbox::new();
    publish(&mut inbox, 1, false);
    let bypass = inbox.begin_normalized_receive_fetch();
    assert!(bypass);
    // A separately normalized late suffix does not join this captured cohort.
    publish(&mut inbox, 3, false);
    let append = inbox.receive_append_positions();
    inbox.push_signal(Signal::UnlinkAck {
        from: test_pid(),
        id: 2,
    });
    inbox.fetch_published_receive_front(append);
    inbox.finish_normalized_receive_fetch(bypass);
    assert_eq!(
        inbox.inner_message_count(),
        0,
        "the captured control keeps the earlier captured message in middle"
    );
    assert_eq!(inbox.receive_private_end, 2);
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::UnlinkAck { id: 2, .. })
    ));
    inbox.promote_handled_receive_prefix();
    assert_eq!(inbox.inner_message_count(), 1);
    assert_eq!(current(&inbox), Some(1));
}

#[test]
fn message_only_bypass_requires_empty_middle_and_receive_tracing_off() {
    let mut middle = Inbox::new();
    middle.push_signal(Signal::UnlinkAck {
        from: test_pid(),
        id: 1,
    });
    middle.fetch_normalized_receive_prefix();
    publish(&mut middle, 2, false);
    middle.fetch_normalized_receive_prefix();
    assert_eq!(middle.inner_message_count(), 0);
    assert_eq!(current(&middle), None);

    let mut traced = Inbox::new();
    publish(&mut traced, 3, false);
    assert!(traced.begin_normalized_receive_fetch());
    traced.finish_normalized_receive_fetch(false);
    assert_eq!(
        current(&traced),
        None,
        "receive tracing requires handler admission"
    );
    traced.promote_handled_receive_prefix();
    assert_eq!(current(&traced), Some(3));
}

#[test]
fn handler_return_promotes_only_the_prelude_before_the_next_control() {
    let mut inbox = Inbox::new();
    inbox.push_signal(Signal::UnlinkAck {
        from: test_pid(),
        id: 1,
    });
    publish(&mut inbox, 2, false);
    inbox.push_signal(Signal::UnlinkAck {
        from: test_pid(),
        id: 3,
    });
    publish(&mut inbox, 4, false);
    inbox.fetch_normalized_receive_prefix();
    publish(&mut inbox, 5, false);
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::UnlinkAck { id: 1, .. })
    ));
    inbox.promote_handled_receive_prefix();
    assert_eq!(current(&inbox), Some(2));
    assert_eq!(inbox.inner_message_count(), 1);
    let candidate = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox
        .advance_resident_receive_candidate(&candidate)
        .unwrap();
    assert_eq!(current(&inbox), None);
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::UnlinkAck { id: 3, .. })
    ));
    inbox.promote_handled_receive_prefix();
    assert_eq!(current(&inbox), Some(4));
    assert_eq!(
        inbox.inner_message_count(),
        2,
        "outer suffix remains unfetched"
    );
    let mut roots = Vec::new();
    inbox.visit_roots_mut(|kind, word| {
        if kind == InboxRootKind::Message {
            roots.push(*word);
        }
    });
    assert_eq!(
        roots.len(),
        3,
        "the collector retains inner, middle and outer roots"
    );
}

#[test]
fn inner_builder_materializes_without_folding_control_or_exposing_a_hidden_builder() {
    let mut inbox = Inbox::new();
    inbox.push_signal(Signal::DeferredMessage {
        id: 1,
        publication: None,
    });
    inbox.fetch_normalized_receive_prefix();
    inbox.push_signal(Signal::UnlinkAck {
        from: test_pid(),
        id: 2,
    });
    inbox.push_signal(Signal::DeferredMessage {
        id: 3,
        publication: None,
    });
    inbox.fetch_normalized_receive_prefix();
    assert!(inbox.has_inner_deferred_message());
    let (index, id) = inbox.next_inner_deferred_message_signal().unwrap();
    let reservation = inbox
        .reserve_deferred_message_publication(index, id, 1)
        .unwrap();
    let before = inbox.publication_snapshot();
    inbox
        .cancel_deferred_message_publication(reservation)
        .unwrap();
    assert_eq!(
        inbox.publication_snapshot(),
        before,
        "refusal preserves both visibility ends"
    );
    let reservation = inbox
        .reserve_deferred_message_publication(index, id, 1)
        .unwrap();
    inbox.publish_deferred_messages(
        reservation,
        &[dreamvm_term::execution_word_proof().small(1).unwrap()],
    );
    assert_eq!(inbox.inner_message_count(), 1);
    assert!(
        !inbox.has_inner_deferred_message(),
        "a behind-control builder cannot block self inspection"
    );
    assert_eq!(inbox.next_inner_deferred_message_signal(), None);
    assert!(matches!(
        inbox.signal_iter().next(),
        Some(Signal::UnlinkAck { id: 2, .. })
    ));
    assert!(inbox.has_private_deferred_message());
    let mut words = Vec::new();
    inbox.visit_inner_message_words(|word| words.push(word));
    assert_eq!(words.len(), inbox.inner_message_count());
}

#[test]
fn publication_reservation_qualifies_both_inner_boundaries() {
    for priority in [false, true] {
        let mut inbox = Inbox::new();
        publish(&mut inbox, 1, priority);
        inbox.fetch_normalized_receive_prefix();
        let reservation = inbox
            .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, priority, 1)
            .unwrap();
        if priority {
            inbox.priority_receive_inner_end = 0;
        } else {
            inbox.receive_inner_end = 0;
        }
        assert_eq!(
            inbox.cancel_message_insertion(reservation).unwrap_err(),
            ResidentInboxPublicationCreditRejection::StructureChanged
        );
    }
}

#[test]
fn captured_front_insertion_keeps_direct_suffix_outer_and_bound_marker_visible() {
    for priority in [false, true] {
        let mut inbox = Inbox::new();
        publish(&mut inbox, 1, priority);
        inbox.fetch_normalized_receive_prefix();
        let marker = inbox.reserve_recv_marker().unwrap();
        inbox.bind_recv_marker(marker, Some([9, 8, 7]));
        publish(&mut inbox, 3, priority);
        let append = inbox.receive_append_positions();
        publish(&mut inbox, 2, priority);
        inbox.fetch_published_receive_front(append);
        inbox.finish_normalized_receive_fetch(true);
        assert!(inbox.use_recv_marker(Some([9, 8, 7])));
        assert_eq!(
            current(&inbox),
            Some(2),
            "a front accepted after marker reservation stays visible at equality"
        );
        let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
        inbox.advance_resident_receive_candidate(&selected).unwrap();
        assert_eq!(
            current(&inbox),
            None,
            "the direct suffix was not reclassified by this front's publication"
        );
        inbox.fetch_normalized_receive_prefix();
        assert_eq!(current(&inbox), Some(3));
    }
}

#[test]
fn private_deferred_lookup_excludes_the_later_builder_placeholder() {
    let mut inbox = Inbox::new();
    inbox.push_signal(Signal::DeferredMessage {
        id: 1,
        publication: None,
    });
    inbox.fetch_normalized_receive_prefix();
    inbox.push_signal(Signal::DeferredMessage {
        id: 2,
        publication: None,
    });
    assert_eq!(inbox.next_private_deferred_message_signal(), Some((0, 1)));
    assert!(inbox.has_private_deferred_message());
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::DeferredMessage { id: 1, .. })
    ));
    assert_eq!(inbox.next_private_deferred_message_signal(), None);
    assert!(!inbox.has_private_deferred_message());
    assert_eq!(
        inbox.next_deferred_message_signal(),
        Some((0, 2)),
        "the later builder still has its exact original seat"
    );
}

fn test_pid() -> dreamvm_term::Pid {
    let domain = dreamvm_term::VmIdentityDomain::new();
    domain.mint_pid(1, 0).unwrap()
}
