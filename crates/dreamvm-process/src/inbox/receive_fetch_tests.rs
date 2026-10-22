use super::*;

fn publish(inbox: &mut Inbox, value: i64, priority: bool) {
    let word = dreamvm_term::execution_word_proof().small(value).unwrap();
    let reservation = inbox.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, priority, 1).unwrap();
    inbox.publish_reserved_messages(reservation, Box::new([word]));
}

fn current(inbox: &Inbox) -> Option<i64> {
    inbox.current_beam_receive_candidate().unwrap().map(|candidate| {
        inbox.with_resident_receive_candidate_words(&candidate, |word, _| {
            match dreamvm_term::execution_word_proof().classify_public(word).unwrap() {
                dreamvm_term::DecodedExecutionWord::Small(value) => value,
                _ => panic!("the law publishes only small values"),
            }
        }).unwrap()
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
    assert!(inbox.validate_resident_receive_candidate(&original).is_ok(), "retained BEAM match keeps its original lane");
}

#[test]
fn removals_and_bulk_flush_preserve_the_private_partition_in_both_lanes() {
    let mut inbox = Inbox::new();
    for value in [1, 2] { publish(&mut inbox, value, false); }
    for value in [3, 4] { publish(&mut inbox, value, true); }
    inbox.fetch_normalized_receive_prefix();
    publish(&mut inbox, 5, false);
    publish(&mut inbox, 6, true);
    let prepared = inbox.prepare_resident_message_flush(|word| {
        let proof = dreamvm_term::execution_word_proof();
        Ok::<_, ()>(word == proof.small(1).unwrap() || word == proof.small(3).unwrap())
    }).unwrap();
    assert_eq!(inbox.commit_resident_message_flush(prepared), 2);
    assert_eq!((inbox.receive_private_end, inbox.priority_receive_private_end), (1, 1));
    assert_eq!(current(&inbox), Some(4));
    let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox.commit_resident_receive_candidate(selected);
    assert_eq!(current(&inbox), Some(2));
    let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox.commit_resident_receive_candidate(selected);
    assert_eq!(current(&inbox), None);
    inbox.reset_save();
    assert_eq!(current(&inbox), None, "SaveFirst does not fetch outer messages");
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
        priority: true,
    });
    inbox.fetch_normalized_receive_prefix();
    publish(&mut inbox, 2, true);
    let generation = core::num::NonZeroU64::new(1).unwrap();
    assert!(inbox.install_resident_signal_fold_placeholder(false, generation).is_some());
    let reservation = inbox.reserve_resident_signal_fold_publication(generation, true, 1, None).unwrap();
    inbox.publish_resident_signal_fold(reservation, proof.small(1).unwrap(), ResidentInboxMsgToken::Undefined);
    assert_eq!(current(&inbox), Some(1));
    let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox.advance_resident_receive_candidate(&selected).unwrap();
    assert_eq!(current(&inbox), None);
    inbox.fetch_normalized_receive_prefix();
    assert_eq!(current(&inbox), Some(2));
}


#[test]
fn receive_peeks_message_before_later_signal_and_stops_at_an_earlier_signal() {
    let mut inbox = Inbox::new();
    publish(&mut inbox, 1, false);
    inbox.push_signal(Signal::UnlinkAck { from: test_pid(), id: 7 });
    publish(&mut inbox, 2, false);
    inbox.fetch_normalized_receive_prefix();
    assert_eq!(current(&inbox), Some(1), "the earlier private message is inspected before signal service");
    let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
    inbox.advance_resident_receive_candidate(&selected).unwrap();
    assert_eq!(current(&inbox), None, "the cursor does not jump over an unprocessed signal");
    assert!(inbox.has_private_receive_signal());
    assert!(matches!(inbox.next_signal(false), Some(Signal::UnlinkAck { id: 7, .. })));
    assert_eq!(current(&inbox), Some(2));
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
        assert!(inbox.use_recv_marker(Some([9, 8, 7])));
        assert_eq!(current(&inbox), Some(2), "a front accepted after marker reservation stays visible at equality");
        let selected = inbox.current_beam_receive_candidate().unwrap().unwrap();
        inbox.advance_resident_receive_candidate(&selected).unwrap();
        assert_eq!(current(&inbox), None, "the direct suffix was not reclassified by this front's publication");
        inbox.fetch_normalized_receive_prefix();
        assert_eq!(current(&inbox), Some(3));
    }
}

#[test]
fn private_deferred_lookup_excludes_the_later_builder_placeholder() {
    let mut inbox = Inbox::new();
    inbox.push_signal(Signal::DeferredMessage { id: 1, publication: None });
    inbox.fetch_normalized_receive_prefix();
    inbox.push_signal(Signal::DeferredMessage { id: 2, publication: None });
    assert_eq!(inbox.next_private_deferred_message_signal(), Some((0, 1)));
    assert!(inbox.has_private_deferred_message());
    assert!(matches!(inbox.next_signal(false), Some(Signal::DeferredMessage { id: 1, .. })));
    assert_eq!(inbox.next_private_deferred_message_signal(), None);
    assert!(!inbox.has_private_deferred_message());
    assert_eq!(inbox.next_deferred_message_signal(), Some((0, 2)), "the later builder still has its exact original seat");
}
