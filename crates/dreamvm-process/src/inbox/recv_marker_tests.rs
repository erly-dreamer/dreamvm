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
