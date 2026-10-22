use super::*;

#[test]
fn beam_match_keeps_original_ordinary_seat_across_signal_fold_and_priority_arrival() {
    let proof = dreamvm_term::execution_word_proof();
    let first = proof.small(1).unwrap();
    let second = proof.small(2).unwrap();
    let priority = proof.small(3).unwrap();
    let mut inbox = Inbox::new();
    inbox.push_test_message(first);
    inbox.push_test_message(second);
    let mut target = proof.nil();
    let mut candidate = inbox
        .install_current_resident_receive_candidate(&mut target)
        .unwrap()
        .unwrap();
    assert_eq!(target, first);
    inbox
        .validate_receive_candidate_before_self_signal_drain(&candidate)
        .unwrap();

    inbox.push_signal(Signal::UnlinkAck {
        from: test_pid(),
        id: 7,
    });
    assert!(inbox.next_signal(false).is_some());
    inbox.push_test_priority_message(priority);
    assert!(
        inbox
            .validate_resident_receive_candidate(&candidate)
            .is_err()
    );
    inbox
        .refresh_receive_candidate_after_self_signal_drain(&mut candidate)
        .unwrap();
    inbox.commit_resident_receive_candidate(candidate);

    assert_eq!(inbox.entries.len(), 1);
    assert!(
        matches!(inbox.entries.front(), Some(InboxEntry::Message { term, .. }) if *term == second)
    );
    let next = inbox
        .install_current_resident_receive_candidate(&mut target)
        .unwrap()
        .unwrap();
    assert_eq!(target, priority, "fresh selection is still priority-first");
    inbox.advance_resident_receive_candidate(&next).unwrap();
    assert!(
        inbox.validate_resident_receive_candidate(&next).is_err(),
        "advancing the original lane invalidates the borrowed token"
    );
}

#[test]
fn beam_match_restores_selected_priority_pointer_after_required_publication() {
    let proof = dreamvm_term::execution_word_proof();
    let mut inbox = Inbox::new();
    inbox.push_test_priority_message(proof.small(1).unwrap());
    inbox.push_test_priority_message(proof.small(2).unwrap());
    let mut target = proof.nil();
    let skipped = inbox
        .install_current_resident_receive_candidate(&mut target)
        .unwrap()
        .unwrap();
    inbox.advance_resident_receive_candidate(&skipped).unwrap();
    let mut selected = inbox
        .install_current_resident_receive_candidate(&mut target)
        .unwrap()
        .unwrap();
    inbox
        .validate_receive_candidate_before_self_signal_drain(&selected)
        .unwrap();
    assert_eq!(selected.index, 1);

    inbox.push_signal(Signal::UnlinkAck {
        from: test_pid(),
        id: 8,
    });
    assert!(inbox.next_signal(false).is_some());
    inbox.push_test_priority_message(proof.small(3).unwrap());
    // Signal-to-priority publication resets this existing scan pointer. The
    // required Service must restore its original held seat, not nominate zero.
    inbox.priority_save_ptr = 0;
    inbox
        .refresh_receive_candidate_after_self_signal_drain(&mut selected)
        .unwrap();
    assert_eq!(inbox.priority_save_ptr, 1);
    inbox.advance_resident_receive_candidate(&selected).unwrap();
    assert!(
        inbox
            .validate_resident_receive_candidate(&selected)
            .is_err()
    );
    inbox
        .install_current_resident_receive_candidate(&mut target)
        .unwrap()
        .unwrap();
    assert_eq!(target, proof.small(3).unwrap());
}

#[test]
fn native_scan_still_rejects_new_preferred_lane() {
    let proof = dreamvm_term::execution_word_proof();
    let mut inbox = Inbox::new();
    inbox.push_test_message(proof.nil());
    let mut candidate = inbox.next_resident_receive_candidate().unwrap().unwrap();
    inbox.push_test_priority_message(proof.nil());
    assert!(matches!(
        inbox.validate_resident_receive_candidate(&candidate),
        Err(ResidentReceiveCandidateRejection::Stale)
    ));
    assert_eq!(
        inbox.refresh_receive_candidate_after_self_signal_drain(&mut candidate),
        Err(ResidentReceiveCandidateRejection::Stale)
    );
}

#[test]
fn self_drain_does_not_requalify_a_message_removed_before_admission() {
    let proof = dreamvm_term::execution_word_proof();
    let mut inbox = Inbox::new();
    inbox.push_test_message(proof.nil());
    let mut target = proof.nil();
    let candidate = inbox
        .install_current_resident_receive_candidate(&mut target)
        .unwrap()
        .unwrap();
    let _ = inbox.remove_entry(0);
    assert_eq!(
        inbox.validate_receive_candidate_before_self_signal_drain(&candidate),
        Err(ResidentReceiveCandidateRejection::Stale)
    );
}

fn test_pid() -> dreamvm_term::Pid {
    let domain = dreamvm_term::VmIdentityDomain::new();
    domain.mint_pid(1, 0).unwrap()
}
