use super::*;

#[test]
fn recv_marker_empty_inbox_returns_none() {
    let mut inbox = Inbox::new();
    assert_eq!(inbox.reserve_recv_marker(), None);
    assert!(!inbox.use_recv_marker(Some([1, 2, 3])));
    assert_eq!(inbox.save_ptr(), 0);
}

#[test]
fn recv_marker_prepopulated_inbox_skips_to_watermark_on_use() {
    let mut inbox = Inbox::new();
    let proof = dreamvm_term::execution_word_proof();

    for _ in 0..100 {
        inbox.push_test_message(proof.nil());
    }

    let token = inbox.reserve_recv_marker().expect("token reserved");
    assert_eq!(inbox.save_ptr(), 0);

    for _ in 0..50 {
        inbox.push_test_message(proof.nil());
    }

    inbox.bind_recv_marker(token, Some([10, 20, 30]));
    assert_eq!(inbox.save_ptr(), 0);

    assert!(inbox.use_recv_marker(Some([10, 20, 30])));
    assert_eq!(inbox.save_ptr(), 100);

    // Using an unknown reference resets save pointer and returns false.
    assert!(!inbox.use_recv_marker(Some([99, 99, 99])));
    assert_eq!(inbox.save_ptr(), 0);
}

#[test]
fn recv_marker_consuming_before_watermark_decrements_watermark() {
    let mut inbox = Inbox::new();
    let proof = dreamvm_term::execution_word_proof();

    for _ in 0..10 {
        inbox.push_test_message(proof.nil());
    }

    let token = inbox.reserve_recv_marker().expect("token reserved");
    inbox.bind_recv_marker(token, Some([10, 20, 30]));

    // Remove entry at index 3 (below watermark 10).
    let _ = inbox.remove_entry(3);
    assert!(inbox.use_recv_marker(Some([10, 20, 30])));
    assert_eq!(inbox.save_ptr(), 9);

    // Remove entry at index 0 (below watermark 9).
    let _ = inbox.remove_entry(0);
    assert!(inbox.use_recv_marker(Some([10, 20, 30])));
    assert_eq!(inbox.save_ptr(), 8);

    // Discard signal slot at index 2 (below watermark 8).
    inbox.discard_signal_slot(2);
    assert!(inbox.use_recv_marker(Some([10, 20, 30])));
    assert_eq!(inbox.save_ptr(), 7);
}

#[test]
fn priority_publication_counts_each_new_receive_marker_once() {
    let proof = dreamvm_term::execution_word_proof();
    let mut inbox = Inbox::new();
    inbox.push_test_message(proof.nil());

    let reference = [10, 20, 30];
    let token = inbox
        .reserve_recv_marker()
        .expect("the queued message admits a marker");
    inbox.bind_recv_marker(token, Some(reference));

    let mut reservation = inbox
        .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, true, 1)
        .expect("the priority message reserves its final slot");
    reservation.observe_priority_marker_reference(reference);
    reservation.observe_priority_marker_reference(reference);
    assert_eq!(
        inbox.publish_reserved_messages(reservation, Box::new([proof.small(1).unwrap()])),
        5,
        "one insertion plus one newly encountered marker is charged"
    );
    let marker = inbox
        .recv_markers
        .as_ref()
        .unwrap()
        .slots
        .iter()
        .find(|slot| {
            slot.state
                == (RecvMarkerState::Bound {
                    ref_words: reference,
                })
        })
        .unwrap();
    assert!(marker.in_priority_queue);

    let mut reservation = inbox
        .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, true, 1)
        .expect("the next priority message reserves its final slot");
    reservation.observe_priority_marker_reference(reference);
    assert_eq!(
        inbox.publish_reserved_messages(reservation, Box::new([proof.small(2).unwrap()])),
        1,
        "a marker already in the priority queue is not charged again"
    );
    let marker = inbox
        .recv_markers
        .as_ref()
        .unwrap()
        .slots
        .iter()
        .find(|slot| {
            slot.state
                == (RecvMarkerState::Bound {
                    ref_words: reference,
                })
        })
        .unwrap();
    assert!(marker.in_priority_queue);
}

#[test]
fn recv_marker_capacity_eviction_lru() {
    let mut inbox = Inbox::new();
    let proof = dreamvm_term::execution_word_proof();
    inbox.push_test_message(proof.nil());

    let t1 = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(t1, Some([1, 0, 0]));

    let t2 = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(t2, Some([2, 0, 0]));

    let t3 = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(t3, Some([3, 0, 0]));

    let t4 = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(t4, Some([4, 0, 0]));

    assert!(inbox.use_recv_marker(Some([1, 0, 0])));
    assert!(inbox.use_recv_marker(Some([2, 0, 0])));
    assert!(inbox.use_recv_marker(Some([3, 0, 0])));
    assert!(inbox.use_recv_marker(Some([4, 0, 0])));

    // 5th reservation evicts the oldest marker (slot 1 with ref [1, 0, 0]).
    let t5 = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(t5, Some([5, 0, 0]));

    assert!(!inbox.use_recv_marker(Some([1, 0, 0])));
    assert_eq!(inbox.save_ptr(), 0);

    assert!(inbox.use_recv_marker(Some([2, 0, 0])));
    assert!(inbox.use_recv_marker(Some([3, 0, 0])));
    assert!(inbox.use_recv_marker(Some([4, 0, 0])));
    assert!(inbox.use_recv_marker(Some([5, 0, 0])));
}

#[test]
fn recv_marker_clear_by_ref_and_token() {
    let mut inbox = Inbox::new();
    let proof = dreamvm_term::execution_word_proof();
    inbox.push_test_message(proof.nil());

    let t1 = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(t1, Some([42, 0, 0]));
    assert!(inbox.use_recv_marker(Some([42, 0, 0])));

    inbox.clear_recv_marker(Some([42, 0, 0]), None);
    assert!(!inbox.use_recv_marker(Some([42, 0, 0])));
    assert_eq!(inbox.save_ptr(), 0);

    let t2 = inbox.reserve_recv_marker().unwrap();
    assert_eq!(
        inbox
            .recv_markers
            .as_ref()
            .unwrap()
            .slots
            .iter()
            .filter(|s| s.state != RecvMarkerState::Free)
            .count(),
        1
    );
    inbox.clear_recv_marker(None, Some(t2));
    assert_eq!(
        inbox
            .recv_markers
            .as_ref()
            .unwrap()
            .slots
            .iter()
            .filter(|s| s.state != RecvMarkerState::Free)
            .count(),
        0
    );
}

#[test]
fn recv_marker_rebinding_clears_previous_slot() {
    let mut inbox = Inbox::new();
    let proof = dreamvm_term::execution_word_proof();
    inbox.push_test_message(proof.nil());

    let t1 = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(t1, Some([99, 0, 0]));

    let t2 = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(t2, Some([99, 0, 0]));

    assert_eq!(
        inbox.recv_markers.as_ref().unwrap().slots.iter().filter(|s| matches!(s.state, RecvMarkerState::Bound { ref_words } if ref_words == [99, 0, 0])).count(),
        1
    );
    assert_eq!(
        inbox
            .recv_markers
            .as_ref()
            .unwrap()
            .slots
            .iter()
            .filter(|s| s.state != RecvMarkerState::Free)
            .count(),
        1
    );
}

#[test]
fn recv_marker_priority_lane_watermark() {
    let mut inbox = Inbox::new();
    let proof = dreamvm_term::execution_word_proof();

    for _ in 0..3 {
        inbox.push_test_priority_message(proof.nil());
    }
    for _ in 0..5 {
        inbox.push_test_message(proof.nil());
    }

    let token = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(token, Some([7, 7, 7]));

    assert!(inbox.use_recv_marker(Some([7, 7, 7])));
    assert_eq!(inbox.save_ptr(), 5);
}

#[test]
fn recv_marker_preserved_and_adjusted_across_message_flush() {
    let mut inbox = Inbox::new();
    let proof = dreamvm_term::execution_word_proof();

    for i in 0..5 {
        let word = if i % 2 == 0 {
            proof.nil()
        } else {
            proof.non_value()
        };
        inbox.push_test_message(word);
    }

    let token = inbox.reserve_recv_marker().unwrap();
    inbox.bind_recv_marker(token, Some([11, 22, 33]));
    inbox.push_test_message(proof.non_value());

    // Flush the 3 `nil` messages (indices 0, 2, 4) below the watermark (5).
    let prepared = inbox
        .prepare_resident_message_flush(|word| Ok::<_, ()>(word == proof.nil()))
        .unwrap();
    assert_eq!(inbox.commit_resident_message_flush(prepared), 3);

    // Marker [11, 22, 33] remains bound and its ordinary watermark is reduced from 5 to 2.
    assert!(inbox.use_recv_marker(Some([11, 22, 33])));
    assert_eq!(inbox.save_ptr(), 2);
}

fn publish_required_marker(inbox: &mut Inbox, reference: Ref) {
    let words = reference.ids().try_into().unwrap();
    assert!(inbox.reserve_required_recv_marker(words));
    let signal = Signal::ImplicitReceiveMarker { reference };
    assert_eq!(signal.otp_selected_outer_count_units(), 0);
    assert!(!signal.is_otp_message_queue_entry());
    let entry = StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(signal)));
    let publication = inbox
        .prepare_selected_staged_publication(
            dreamvm_term::execution_word_proof().nil(),
            entry,
            InboxMessageDataMode::OnHeap,
        )
        .unwrap_or_else(|_| panic!("the rootless marker reserves its actual publication"));
    let PrevalidatedResidentStagedPublication::Identity(publication) = publication else {
        panic!("the implicit marker retains one identity signal");
    };
    let publication = publication
        .into_rootless_scheduler_postcommit()
        .unwrap_or_else(|_| panic!("the identity marker needs no heap roots"));
    assert_eq!(
        inbox
            .prepare_scheduler_resident_inbox_postcommit(publication)
            .publish(),
        (false, 0)
    );
}

fn apply_next_required_marker(inbox: &mut Inbox) {
    let Some(Signal::ImplicitReceiveMarker { reference }) = inbox.next_signal(false) else {
        panic!("the original FIFO marker folds first");
    };
    assert!(inbox.apply_required_recv_marker(reference.ids().try_into().unwrap()));
}

fn current_word(inbox: &Inbox) -> ExecutionWord {
    let candidate = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox
        .with_resident_receive_candidate_words(&candidate, |word, _| word)
        .unwrap()
}

fn publish_message(inbox: &mut Inbox, word: ExecutionWord) {
    let reservation = inbox
        .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1)
        .unwrap();
    inbox.publish_reserved_messages(reservation, Box::new([word]));
}

#[test]
fn required_recv_markers_reserve_empty_and_refuse_protected_capacity() {
    let mut inbox = Inbox::new();
    for value in 0..RECV_MARKER_BLOCK_SIZE {
        assert!(inbox.reserve_required_recv_marker([value as u32, 0, 0]));
    }
    assert!(!inbox.reserve_required_recv_marker([99, 0, 0]));
    inbox.push_test_message(dreamvm_term::execution_word_proof().nil());
    assert_eq!(
        inbox.reserve_recv_marker(),
        None,
        "compiler reuse cannot evict a required query binding"
    );
    for value in 0..RECV_MARKER_BLOCK_SIZE {
        assert!(inbox.recv_markers.as_ref().unwrap().slots.iter().any(|slot| {
            matches!(slot.state, RecvMarkerState::RequiredPending { ref_words } if ref_words == [value as u32, 0, 0])
        }));
    }
    inbox.clear_recv_marker(Some([0, 0, 0]), None);
    assert!(inbox.reserve_recv_marker().is_some());
}

#[test]
fn literal_carrier_projection_keeps_alias_and_deferred_signal_root_roles_separate() {
    let proof = dreamvm_term::execution_word_proof();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let mut inbox = Inbox::new();
    let off_heap = InboxMessageDataMode::OffHeap;

    inbox.push_signal(Signal::DeferredMessage {
        id: 17,
        publication: Some(DeferredSignalMessage {
            priority: false,
            token: DeferredSignalToken::Resident(ResidentInboxMsgToken::Token(
                ResidentSeqTraceToken::fixture(proof.small(21).unwrap(), 0, 0),
            )),
            epoch: core::num::NonZeroU64::new(1).unwrap(),
            message_data: crate::signal_queue::ResidentSignalMessageData::empty(off_heap),
        }),
    });
    inbox.push_signal(Signal::AliasMsg {
        alias: domain.mint_ref([22, 0, 0]).unwrap(),
        from: dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
        msg: crate::signal_queue::ResidentSignalRoot::unpublished(proof.small(23).unwrap()),
        token: ResidentInboxMsgToken::Token(ResidentSeqTraceToken::fixture(
            proof.small(24).unwrap(),
            0,
            0,
        )),
        message_data: crate::signal_queue::ResidentSignalMessageData::empty(off_heap),
        priority: false,
        publication_epoch: None,
    });

    let mut deferred = None;
    let mut alias = None;
    inbox.visit_roots_and_literal_message_carriers_mut(
        |_, _| {},
        |carrier| match carrier {
            InboxLiteralMessageCarrier::DeferredSignal {
                signal_ordinal,
                deferred_id,
                payload_root_index,
                label_root_index,
                data_mode,
                fragment_words,
                fragment_span,
            } => {
                deferred = Some((
                    signal_ordinal,
                    deferred_id,
                    payload_root_index,
                    label_root_index,
                    data_mode,
                    *fragment_words,
                    fragment_span.is_some(),
                ));
            }
            InboxLiteralMessageCarrier::AliasSignal {
                signal_ordinal,
                payload_root_index,
                label_root_index,
                data_mode,
                fragment_words,
                fragment_span,
            } => {
                alias = Some((
                    signal_ordinal,
                    payload_root_index,
                    label_root_index,
                    data_mode,
                    *fragment_words,
                    fragment_span.is_some(),
                ));
            }
            _ => {}
        },
    );
    assert_eq!(
        deferred,
        Some((0, 17, None, Some(0), off_heap, 0, false)),
        "the deferred token label keeps the generic signal-label category"
    );
    assert_eq!(
        alias,
        Some((1, 0, Some(0), off_heap, 0, false)),
        "the alias payload and label use their own root categories"
    );
}

#[test]
fn required_recv_marker_leaves_later_alias_at_exact_boundary_visible() {
    let proof = dreamvm_term::execution_word_proof();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let mut inbox = Inbox::new();
    publish_message(&mut inbox, proof.small(10).unwrap());
    publish_required_marker(&mut inbox, domain.mint_ref([11, 0, 0]).unwrap());
    let alias_value = proof.small(20).unwrap();
    inbox.push_signal(Signal::AliasMsg {
        alias: domain.mint_ref([12, 0, 0]).unwrap(),
        from: dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
        msg: crate::signal_queue::ResidentSignalRoot::unpublished(alias_value),
        token: ResidentInboxMsgToken::Undefined,
        message_data: crate::signal_queue::ResidentSignalMessageData::empty(
            crate::inbox::InboxMessageDataMode::OnHeap,
        ),
        priority: false,
        publication_epoch: None,
    });
    publish_message(&mut inbox, proof.small(30).unwrap());
    apply_next_required_marker(&mut inbox);
    // The marker's handler return promotes its recorded prefix, before any
    // later alias fold. Applying the marker alone changes only the cursor.
    inbox.promote_handled_receive_prefix();
    assert_eq!(inbox.inner_message_count(), 1);
    assert!(!inbox.has_private_receive_candidate());
    assert_eq!(
        inbox.save_ptr(),
        1,
        "the marker's own seat is removed exactly once"
    );
    let generation = core::num::NonZeroU64::new(1).unwrap();
    assert!(matches!(
        inbox.install_resident_signal_fold_placeholder(false, generation),
        Some(Signal::AliasMsg { .. })
    ));
    let reservation = inbox
        .reserve_resident_signal_fold_publication(generation, false, 1, None)
        .unwrap();
    inbox.publish_resident_signal_fold(
        reservation,
        alias_value,
        ResidentInboxMsgToken::Undefined,
        None,
    );
    assert!(
        !inbox.has_private_receive_candidate(),
        "SaveEnd does not fetch its later suffix"
    );
    inbox.fetch_normalized_receive_prefix();
    assert_eq!(
        current_word(&inbox),
        alias_value,
        "the later alias is visible at the recorded boundary"
    );
    let candidate = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox
        .advance_resident_receive_candidate(&candidate)
        .unwrap();
    assert_eq!(
        current_word(&inbox),
        proof.small(30).unwrap(),
        "the later reply retains its original order"
    );
    assert_eq!(inbox.signal_len(), 0);
    assert_eq!(inbox.message_len(), 3);
}

#[test]
fn required_recv_marker_preserves_priority_alias_suffix_and_save_first_terminal() {
    let proof = dreamvm_term::execution_word_proof();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let mut inbox = Inbox::new();
    publish_message(&mut inbox, proof.small(20).unwrap());
    let alias = |value, priority| Signal::AliasMsg {
        alias: domain.mint_ref([value as u32, 0, 0]).unwrap(),
        from: dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
        msg: crate::signal_queue::ResidentSignalRoot::unpublished(proof.small(value).unwrap()),
        token: ResidentInboxMsgToken::Undefined,
        message_data: crate::signal_queue::ResidentSignalMessageData::empty(
            crate::inbox::InboxMessageDataMode::OnHeap,
        ),
        priority,
        publication_epoch: None,
    };
    inbox.push_signal(alias(10, true));
    publish_required_marker(&mut inbox, domain.mint_ref([21, 0, 0]).unwrap());
    inbox.push_signal(alias(30, true));
    publish_message(&mut inbox, proof.small(40).unwrap());
    let first = core::num::NonZeroU64::new(1).unwrap();
    assert!(matches!(
        inbox.install_resident_signal_fold_placeholder(false, first),
        Some(Signal::AliasMsg { priority: true, .. })
    ));
    let reservation = inbox
        .reserve_resident_signal_fold_publication(first, true, 1, None)
        .unwrap();
    inbox.publish_resident_signal_fold(
        reservation,
        proof.small(10).unwrap(),
        ResidentInboxMsgToken::Undefined,
        None,
    );
    apply_next_required_marker(&mut inbox);
    // The marker's handler return promotes its recorded prefix, before any
    // later alias fold. Applying the marker alone changes only the cursor.
    inbox.promote_handled_receive_prefix();
    assert_eq!(inbox.inner_message_count(), 1);
    assert!(!inbox.has_private_receive_candidate());
    let later = core::num::NonZeroU64::new(2).unwrap();
    assert!(matches!(
        inbox.install_resident_signal_fold_placeholder(false, later),
        Some(Signal::AliasMsg { priority: true, .. })
    ));
    let reservation = inbox
        .reserve_resident_signal_fold_publication(later, true, 1, None)
        .unwrap();
    inbox.publish_resident_signal_fold(
        reservation,
        proof.small(30).unwrap(),
        ResidentInboxMsgToken::Undefined,
        None,
    );
    inbox.fetch_normalized_receive_prefix();
    // The helper may rescan an unmatched priority prefix. Neither that prefix
    // nor the newly materialized suffix may disappear behind its save cursor.
    for value in [10, 30] {
        assert_eq!(current_word(&inbox), proof.small(value).unwrap());
        let candidate = inbox.current_beam_receive_candidate().unwrap().unwrap();
        inbox
            .advance_resident_receive_candidate(&candidate)
            .unwrap();
    }
    assert_eq!(current_word(&inbox), proof.small(40).unwrap());
    let reply = inbox.current_beam_receive_candidate().unwrap().unwrap();
    let _ = inbox.commit_resident_receive_candidate(reply);
    assert_eq!(
        current_word(&inbox),
        proof.small(10).unwrap(),
        "successful reply removal resets to the actual preferred lane"
    );
    assert_eq!(inbox.message_len(), 3);
    assert_eq!(inbox.signal_len(), 0);
}

#[test]
fn canceled_required_recv_marker_is_cursor_inert() {
    let proof = dreamvm_term::execution_word_proof();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let mut inbox = Inbox::new();
    publish_message(&mut inbox, proof.small(10).unwrap());
    let reference = domain.mint_ref([31, 0, 0]).unwrap();
    publish_required_marker(&mut inbox, reference.clone());
    publish_message(&mut inbox, proof.small(20).unwrap());
    inbox.clear_recv_marker(Some(reference.ids().try_into().unwrap()), None);
    inbox.fetch_normalized_receive_prefix();
    let candidate = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox
        .advance_resident_receive_candidate(&candidate)
        .unwrap();
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::ImplicitReceiveMarker { .. })
    ));
    let save = inbox.save_ptr();
    assert!(!inbox.apply_required_recv_marker(reference.ids().try_into().unwrap()));
    assert_eq!(
        inbox.save_ptr(),
        save,
        "cleared admission cannot reset the current cursor"
    );
    assert_eq!(current_word(&inbox), proof.small(20).unwrap());
}
