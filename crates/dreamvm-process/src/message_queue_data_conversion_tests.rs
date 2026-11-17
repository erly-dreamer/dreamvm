use super::*;
use crate::InboxMessageDataMode;

struct ProcessAdmissionFixture {
    admission: ProcessAdmission,
    _term_owner: dreamvm_term::TermDomainOwner,
    _runtime_owner: dreamvm_term::VmIdentityRuntimeOwner,
    _lease: SchedulerTermLease,
}

impl ProcessAdmissionFixture {
    fn process_mut(&mut self) -> &mut Process {
        self.admission.process_mut()
    }
}

fn process_admission() -> ProcessAdmissionFixture {
    let domain = VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (term_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let pid = domain.mint_pid(1, 0).unwrap();
    ProcessAdmissionFixture {
        admission: Process::new_in_term_domain(domain, pid, SpawnOpts::default(), &lease).unwrap(),
        _term_owner: term_owner,
        _runtime_owner: runtime,
        _lease: lease,
    }
}

fn publish_priority_message(process: &mut Process, value: i64) -> dreamvm_term::ExecutionWord {
    let message = dreamvm_term::execution_word_proof()
        .small(value)
        .expect("fixture small");
    let reservation = process
        .inbox
        .reserve_message_insertion(crate::inbox::InboxMessageTokenPurpose::Preserve, true, 1)
        .expect("the post-marker priority message reserves its lane position");
    process
        .inbox
        .publish_reserved_messages(reservation, vec![message].into_boxed_slice());
    message
}

fn push_priority_alias(process: &mut Process, publication_epoch: u64, value: i64) {
    let alias = process
        .identity_domain
        .mint_ref([7, 0, 0])
        .expect("fixture alias belongs to the process domain");
    process.push_signal(Signal::AliasMsg {
        alias,
        from: dreamvm_resources::SelectedMessageFrom::Process(process.pid.clone()),
        msg: ResidentSignalRoot::unpublished(
            dreamvm_term::execution_word_proof()
                .small(value)
                .expect("fixture small"),
        ),
        token: ResidentInboxMsgToken::Undefined,
        message_data: crate::signal_queue::ResidentSignalMessageData::empty(
            InboxMessageDataMode::OnHeap,
        ),
        priority: true,
        publication_epoch: core::num::NonZeroU64::new(publication_epoch),
    });
}

fn commit_conversion(process: &mut Process, prepared: PreparedMessageQueueDataConversion) {
    process
        .try_commit_direct_message_queue_data_conversion(prepared, &mut || true)
        .unwrap_or_else(|_| panic!("the test admits the conversion control"));
    process.try_reserve_selected_internal_system_task().unwrap();
    assert!(process.commit_next_selected_internal_system_task(false));
}

fn conversion_raw_units_for_message_count(message_count: usize) -> u64 {
    let mut admission = process_admission();
    let process = admission.process_mut();
    for _ in 0..message_count {
        process
            .inbox
            .push_test_priority_message(dreamvm_term::execution_word_proof().nil());
    }
    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker and raw receipt are admitted together");
    commit_conversion(process, prepared);
    process.set_message_queue_data_requested(true);
    process.begin_signal_invocation(Some(SignalInvocationLimit {
        preferred_reductions: 1_000,
        absolute_reductions: 1_000,
        receive_fetch: false,
    }));

    loop {
        match process
            .next_message_queue_data_conversion_step(false)
            .expect("the original conversion marker remains selected")
        {
            MessageQueueDataConversionStep::Copy { candidate, .. } => {
                if process.commit_message_queue_data_conversion_candidate(candidate, 0)
                    == MessageQueueDataConversionStep::Finished
                {
                    break;
                }
            }
            MessageQueueDataConversionStep::Advanced => {
                unreachable!("nil messages use the atomic copy candidate path")
            }
            MessageQueueDataConversionStep::Finished => break,
            MessageQueueDataConversionStep::BudgetYield => {
                unreachable!("the test limit exceeds the handler's scanned work")
            }
            MessageQueueDataConversionStep::Retry => {
                panic!("constructed source rows remain installed and retryable")
            }
        }
    }
    process.rare_opt().unwrap().signal_count_units
}

#[test]
fn direct_conversion_control_waits_for_its_ordered_task_fold() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    let prepared = process.prepare_message_queue_data_conversion().unwrap();
    process
        .try_commit_direct_message_queue_data_conversion(prepared, &mut || true)
        .unwrap_or_else(|_| panic!("the empty private arrival frontier admits conversion"));
    assert!(process.has_pending_message_queue_data_conversion());
    assert!(process.message_queue_data_off_heap());
    assert!(process.message_queue_data_conversion_work(false).is_none());
    assert!(process.next_signal_is_selected_internal_system_task(false));
    process.try_reserve_selected_internal_system_task().unwrap();
    assert!(process.commit_next_selected_internal_system_task(false));
    assert!(process.message_queue_data_conversion_work(false).is_some());
    process.finish_message_queue_data_conversion();
    assert!(!process.has_pending_message_queue_data_conversion());
    assert!(process.message_queue_data_off_heap());
}

#[test]
fn requested_mode_terminal_preserves_conversion_and_refusal() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    let prepared = process.prepare_message_queue_data_conversion().unwrap();
    process
        .try_commit_direct_message_queue_data_conversion(prepared, &mut || true)
        .unwrap_or_else(|_| panic!("the empty private arrival frontier admits conversion"));

    assert!(!process.commit_message_queue_data_requested_with(false, || false));
    assert!(process.message_queue_data_off_heap());
    assert!(process.commit_message_queue_data_requested_with(false, || true));
    assert!(!process.message_queue_data_off_heap());
    assert!(process.effective_message_queue_data_off_heap());
    assert!(process.has_pending_message_queue_data_conversion());
}

#[test]
fn owner_exit_retires_queued_conversion_before_its_fifo_fold() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    let prepared = process.prepare_message_queue_data_conversion().unwrap();
    process
        .try_commit_direct_message_queue_data_conversion(prepared, &mut || true)
        .unwrap_or_else(|_| panic!("the empty private arrival frontier admits conversion"));
    assert!(process.commit_message_queue_data_requested_with(false, || true));
    assert!(process.effective_message_queue_data_off_heap());
    assert!(process.next_signal_is_selected_internal_system_task(false));
    assert!(process.cancel_message_queue_data_conversion_for_owner_exit());
    assert!(!process.next_signal_is_selected_internal_system_task(false));
    assert!(!process.has_pending_message_queue_data_conversion());
    assert!(process.effective_message_queue_data_off_heap());
    assert!(!process.cancel_message_queue_data_conversion_for_owner_exit());
}

#[test]
fn selected_owner_local_arrival_receipt_follows_committed_mode() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    let message = ResidentStagedMessage::try_from_selected_system_payload(
        OwnedTerm::portable_small(7).unwrap(),
        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
    )
    .unwrap();
    let message = crate::inbox::PreparedResidentMessageBatch::try_new(message)
        .ok()
        .unwrap();
    let batch = message.try_into_batch().ok().unwrap();
    let batch = crate::PreparedOwnerLocalArrivalBatch::from_batch(batch, 1, 0, 0, 0);
    let mut storage = Some(crate::PreparedOwnerLocalArrivalStorage::try_new().unwrap());
    let mut accepted = None;
    assert!(
        process
            .commit_selected_owner_local_message_with(
                batch,
                &mut storage,
                false,
                || Some(()),
                &mut accepted,
            )
            .is_ok()
    );
    assert_eq!(accepted, Some(crate::InboxMessageDataMode::OnHeap));
    assert!(process.has_staged_message_arrival());
}

#[test]
fn direct_conversion_refuses_before_an_older_local_arrival() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    let message = ResidentStagedMessage::try_from_selected_system_payload(
        OwnedTerm::portable_small(7).unwrap(),
        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
    )
    .unwrap();
    let message = crate::inbox::PreparedResidentMessageBatch::try_new(message)
        .ok()
        .unwrap();
    let batch = message.try_into_batch().ok().unwrap();
    let batch = crate::PreparedOwnerLocalArrivalBatch::from_batch(batch, 1, 0, 0, 0);
    let mut storage = Some(crate::PreparedOwnerLocalArrivalStorage::try_new().unwrap());
    process
        .commit_owner_local_arrival_prepared(batch, &mut storage)
        .ok()
        .unwrap();
    let prepared = process.prepare_message_queue_data_conversion().unwrap();
    let mut completed = false;
    assert!(
        process
            .try_commit_direct_message_queue_data_conversion(prepared, &mut || {
                completed = true;
                true
            })
            .is_err()
    );
    assert!(!completed);
    assert!(!process.message_queue_data_off_heap());
    assert!(!process.has_pending_message_queue_data_conversion());
    assert!(process.has_staged_message_arrival());
}

#[test]
fn prepared_conversion_keeps_the_requested_mode_and_admits_off_heap_senders() {
    let mut admission = process_admission();
    let process = admission.process_mut();

    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker and sole task seat are reserved together");
    assert!(!process.message_queue_data_off_heap());
    assert!(!process.effective_message_queue_data_off_heap());

    commit_conversion(process, prepared);
    assert!(process.message_queue_data_off_heap());
    assert!(process.effective_message_queue_data_off_heap());
    assert!(process.has_pending_message_queue_data_conversion());
}

#[test]
fn latest_requested_mode_cancels_or_keeps_the_same_ordered_transition() {
    let mut admission = process_admission();
    let process = admission.process_mut();

    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the off-heap request reserves its transition");
    commit_conversion(process, prepared);

    // An on-heap request before the original marker is serviced cancels this
    // conversion without allowing any intervening sender to use heap mode.
    process.set_message_queue_data_requested(false);
    assert!(process.effective_message_queue_data_off_heap());
    assert_eq!(
        process.next_message_queue_data_conversion_step(false),
        Some(MessageQueueDataConversionStep::Finished)
    );
    assert!(!process.effective_message_queue_data_off_heap());
    assert!(!process.has_pending_message_queue_data_conversion());

    // A later off request starts one new marker. Reversing to on and then
    // back to off before service reuses that task and cannot expose a gap.
    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the settled transition releases its original task seat");
    commit_conversion(process, prepared);
    process.set_message_queue_data_requested(false);
    assert!(process.effective_message_queue_data_off_heap());
    process.set_message_queue_data_requested(true);
    let Some(MessageQueueDataConversionWork::Copy(scan)) =
        process.message_queue_data_conversion_work(false)
    else {
        panic!("the latest off-heap request services the retained marker");
    };
    assert_eq!(scan.frontier, [None; 3]);
    assert_eq!(scan.cursors, [None; 3]);
    assert!(process.effective_message_queue_data_off_heap());
}

#[test]
fn conversion_marker_stays_at_its_original_signal_position() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker is preadmitted");
    commit_conversion(process, prepared);

    let later_pid = process.identity_domain.mint_pid(2, 0).unwrap();
    process.inbox.push_signal(Signal::Exit {
        from: later_pid,
        origin: crate::ResidentSignalExitOrigin::LocalSource,
        reason: ExitReason::Normal,
        link_exit: false,
        normal_kills: false,
        trace_token: None,
        priority: false,
    });
    assert!(process.inbox.next_signal(false).is_none());
    assert_eq!(process.inbox.signal_len(), 2);

    process.finish_message_queue_data_conversion();
    assert_eq!(process.inbox.signal_len(), 1);
    assert!(matches!(
        process.inbox.next_signal(false),
        Some(Signal::Exit {
            reason: ExitReason::Normal,
            ..
        })
    ));
}

#[test]
fn conversion_following_entry_uses_marker_position_and_acceptance_cutoff() {
    let mut admission = process_admission();
    let process = admission.process_mut();

    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker is preadmitted");
    commit_conversion(process, prepared);
    assert!(!process.message_queue_data_conversion_has_following_entry());

    process
        .inbox
        .push_test_priority_message(dreamvm_term::execution_word_proof().nil());
    assert!(process.message_queue_data_conversion_has_following_entry());
}

#[test]
fn conversion_following_priority_entry_stops_counting_after_removal() {
    let mut admission = process_admission();
    let process = admission.process_mut();

    process
        .inbox
        .push_test_priority_message(dreamvm_term::execution_word_proof().nil());
    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker is preadmitted");
    commit_conversion(process, prepared);
    process
        .inbox
        .push_test_priority_message(dreamvm_term::execution_word_proof().nil());
    assert!(process.message_queue_data_conversion_has_following_entry());

    let mut cursor = process.inbox.resident_mailbox_await_cursor().unwrap();
    let prior = process
        .inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .unwrap()
        .expect("the pre-marker priority message remains live");
    process
        .inbox
        .advance_resident_mailbox_await_candidate(&mut cursor, &prior)
        .unwrap();
    let successor = process
        .inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .unwrap()
        .expect("the post-marker priority message remains live");
    process
        .inbox
        .claim_resident_mailbox_await_candidate(&successor)
        .unwrap();
    process
        .inbox
        .commit_resident_mailbox_await_candidate(successor);

    assert!(!process.message_queue_data_conversion_has_following_entry());
}

#[test]
fn conversion_priority_successor_uses_alias_source_order_and_live_maximum() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    // The raw alias fixture below carries source epoch 1. Consume that first
    // publication epoch with an earlier priority row so the later lane
    // publication receives a distinct epoch beyond the conversion cutoff.
    publish_priority_message(process, 9);
    push_priority_alias(process, 1, 10);

    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the conversion captures the alias's original arrival epoch");
    process
        .try_commit_direct_message_queue_data_conversion(prepared, &mut || true)
        .unwrap_or_else(|_| panic!("the test admits the conversion control"));

    // This real lane publication is after the conversion marker. The earlier
    // alias folds only after it, so the priority lane tail is not the greatest
    // live source position.
    let later_message = publish_priority_message(process, 20);
    let ResidentSignalFoldAdmission::Accepted(request) =
        process.admit_next_resident_signal_fold(false)
    else {
        panic!("the original alias signal remains at the conversion marker's prefix");
    };
    process
        .publish_resident_alias_signal_fold(request, true)
        .expect("the resident alias folds into the priority lane");
    process.try_reserve_selected_internal_system_task().unwrap();
    assert!(process.commit_next_selected_internal_system_task(false));
    assert!(process.message_queue_data_conversion_has_following_entry());

    let mut cursor = process.inbox.resident_mailbox_await_cursor().unwrap();
    loop {
        let later = process
            .inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .unwrap()
            .expect("the post-marker priority publication remains live");
        let is_later = process
            .inbox
            .with_resident_mailbox_await_candidate_words(&later, |term, _| term == later_message)
            .unwrap();
        if is_later {
            process
                .inbox
                .claim_resident_mailbox_await_candidate(&later)
                .unwrap();
            process.inbox.commit_resident_mailbox_await_candidate(later);
            break;
        }
        process
            .inbox
            .advance_resident_mailbox_await_candidate(&mut cursor, &later)
            .unwrap();
    }

    assert!(
        !process.message_queue_data_conversion_has_following_entry(),
        "the folded pre-marker alias alone is not an ADJ_MSGQ successor"
    );
}

#[test]
fn conversion_same_owner_successor_tracks_slot_reuse_and_out_of_order_retirement() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    let proof = dreamvm_term::execution_word_proof();
    let from = dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
    let (cancelled, cancelled_batch) = process
        .inbox
        .prepare_same_owner_arrival(
            proof.nil(),
            false,
            from.clone(),
            InboxMessageDataMode::OnHeap,
        )
        .expect("the pre-marker same-owner slot is admitted");
    assert!(process.inbox.cancel_same_owner_arrival(&cancelled));
    drop(cancelled_batch);

    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker captures the accepted same-owner prefix");
    commit_conversion(process, prepared);
    let (reused, reused_batch) = process
        .inbox
        .prepare_same_owner_arrival(
            proof.nil(),
            false,
            from.clone(),
            InboxMessageDataMode::OnHeap,
        )
        .expect("the retired slot is reused for a later arrival");
    let (middle, middle_batch) = process
        .inbox
        .prepare_same_owner_arrival(
            proof.nil(),
            false,
            from.clone(),
            InboxMessageDataMode::OnHeap,
        )
        .expect("a second post-marker arrival remains independently live");
    let (latest, latest_batch) = process
        .inbox
        .prepare_same_owner_arrival(proof.nil(), false, from, InboxMessageDataMode::OnHeap)
        .expect("the newest post-marker arrival remains independently live");
    assert!(process.message_queue_data_conversion_has_following_entry());

    assert!(process.inbox.cancel_same_owner_arrival(&reused));
    assert!(process.message_queue_data_conversion_has_following_entry());
    assert!(process.inbox.cancel_same_owner_arrival(&latest));
    assert!(process.message_queue_data_conversion_has_following_entry());
    assert!(process.inbox.cancel_same_owner_arrival(&middle));
    assert!(!process.message_queue_data_conversion_has_following_entry());
    drop((reused_batch, middle_batch, latest_batch));
}

#[test]
fn conversion_scan_skips_reused_slot_beyond_frontier_before_live_later_slot() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    let proof = dreamvm_term::execution_word_proof();
    let from = dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
    let (retired, retired_batch) = process
        .inbox
        .prepare_same_owner_arrival(
            proof.nil(),
            false,
            from.clone(),
            InboxMessageDataMode::OnHeap,
        )
        .expect("the first same-owner slot is admitted");
    let (live, live_batch) = process
        .inbox
        .prepare_same_owner_arrival(
            proof.nil(),
            false,
            from.clone(),
            InboxMessageDataMode::OnHeap,
        )
        .expect("the later physical slot is admitted before the conversion");
    let frontier = process.inbox.literal_release_message_frontier();
    assert_ne!(
        frontier[0].unwrap().sequence(),
        0,
        "same-owner ordinals use the nonzero Inbox publication epoch"
    );

    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the conversion marker captures the current message prefix");
    commit_conversion(process, prepared);

    assert!(process.inbox.cancel_same_owner_arrival(&retired));
    drop(retired_batch);
    let (reused, reused_batch) = process
        .inbox
        .prepare_same_owner_arrival(proof.nil(), false, from, InboxMessageDataMode::OnHeap)
        .expect("the first physical slot is reused after the conversion frontier");
    assert!(process.message_queue_data_conversion_has_following_entry());

    let candidate = process
        .inbox
        .next_message_queue_conversion_candidate_from_positions(frontier, [None; 3], [0; 3])
        .expect("the still-live row beyond the reused slot remains in the frozen prefix");
    assert_eq!(
        candidate.lane(),
        dreamvm_term::RegionSetLiteralMessageLane::SameOwner
    );
    assert_eq!(candidate.row_index, 1);
    assert_eq!(
        candidate.ordinal().sequence(),
        frontier[0].unwrap().sequence()
    );
    drop((live, live_batch, reused, reused_batch));
}

#[test]
fn conversion_following_entry_ignores_prior_lane_rows_and_internal_markers() {
    let mut admission = process_admission();
    let process = admission.process_mut();

    // A priority row already present at the flag's marker admission is before
    // the ADJ_MSGQ continuation, even though it lives in a separate lane.
    process
        .inbox
        .push_test_priority_message(dreamvm_term::execution_word_proof().nil());
    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker is preadmitted");
    commit_conversion(process, prepared);
    process
        .inbox
        .push_signal(Signal::LiteralReleaseContinuation);
    assert!(!process.message_queue_data_conversion_has_following_entry());

    let pid = process.identity_domain.mint_pid(3, 0).unwrap();
    process.inbox.push_signal(Signal::Exit {
        from: pid,
        origin: crate::ResidentSignalExitOrigin::LocalSource,
        reason: ExitReason::Normal,
        link_exit: false,
        normal_kills: false,
        trace_token: None,
        priority: false,
    });
    assert!(process.message_queue_data_conversion_has_following_entry());
}

#[test]
fn adjustment_physical_retry_keeps_one_entry_and_message_cadence() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    process
        .inbox
        .push_test_priority_message(dreamvm_term::execution_word_proof().nil());
    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker and raw receipt are admitted together");
    commit_conversion(process, prepared);
    process.set_message_queue_data_requested(true);
    process.begin_signal_invocation(Some(SignalInvocationLimit {
        preferred_reductions: 10,
        absolute_reductions: 10,
        receive_fetch: false,
    }));

    let Some(MessageQueueDataConversionStep::Copy { candidate, .. }) =
        process.next_message_queue_data_conversion_step(false)
    else {
        panic!("the original on-heap row needs its same-owner copy");
    };
    let raw_after_first_attempt = process.rare_opt().unwrap().signal_count_units;
    assert_eq!(raw_after_first_attempt, 2, "outer and handler entry");
    let request = match process
        .rare_opt()
        .unwrap()
        .pending_internal_system_tasks
        .first()
        .unwrap()
    {
        PendingInternalSystemTask::MessageQueueDataConversion(request) => request,
        _ => panic!("the conversion task remains the original FIFO owner"),
    };
    assert_eq!(request.adjustment_slice_messages, 1);
    assert_eq!(request.adjustment_slice_raw_units, 1);
    assert_eq!(
        request.adjustment_active_candidate,
        Some((candidate.lane, candidate.ordinal))
    );

    let Some(MessageQueueDataConversionStep::Copy {
        candidate: retried, ..
    }) = process.next_message_queue_data_conversion_step(false)
    else {
        panic!("physical refusal retains the same source candidate");
    };
    assert_eq!(retried, candidate);
    assert_eq!(
        process.rare_opt().unwrap().signal_count_units,
        raw_after_first_attempt
    );
    assert_eq!(
        process.commit_message_queue_data_conversion_candidate(candidate, 0),
        MessageQueueDataConversionStep::Finished
    );
    assert_eq!(
        process
            .take_signal_count_reductions()
            .unwrap()
            .visible_reductions,
        1,
        "the handler and outer arm round once after completion"
    );
}

#[test]
fn adjustment_true_budget_yield_reopens_with_fresh_handler_cadence() {
    let mut admission = process_admission();
    let process = admission.process_mut();
    process
        .inbox
        .push_test_priority_message(dreamvm_term::execution_word_proof().nil());
    process
        .inbox
        .push_test_priority_message(dreamvm_term::execution_word_proof().nil());
    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker and raw receipt are admitted together");
    commit_conversion(process, prepared);
    process.set_message_queue_data_requested(true);
    let limit = SignalInvocationLimit {
        preferred_reductions: 1,
        absolute_reductions: 1,
        receive_fetch: false,
    };
    process.begin_signal_invocation(Some(limit));

    let Some(MessageQueueDataConversionStep::Copy { candidate, .. }) =
        process.next_message_queue_data_conversion_step(false)
    else {
        panic!("the first on-heap row needs its same-owner copy");
    };
    assert_eq!(
        process.commit_message_queue_data_conversion_candidate(candidate, 50_000),
        MessageQueueDataConversionStep::BudgetYield
    );
    assert!(process.signal_invocation_yield(true, false));
    assert_eq!(process.rare_opt().unwrap().signal_count_units, 3_127);
    assert_eq!(
        process
            .take_signal_count_reductions()
            .unwrap()
            .visible_reductions,
        782
    );

    process.begin_signal_invocation(Some(limit));
    let Some(MessageQueueDataConversionStep::Copy {
        candidate: next, ..
    }) = process.next_message_queue_data_conversion_step(false)
    else {
        panic!("the retained cursor starts a new handler on the next row");
    };
    assert_ne!(next.ordinal, candidate.ordinal);
    assert_eq!(process.rare_opt().unwrap().signal_count_units, 2);
    let request = match process
        .rare_opt()
        .unwrap()
        .pending_internal_system_tasks
        .first()
        .unwrap()
    {
        PendingInternalSystemTask::MessageQueueDataConversion(request) => request,
        _ => panic!("the original conversion task remains in the FIFO"),
    };
    assert_eq!(request.adjustment_slice_messages, 1);
    assert_eq!(request.adjustment_slice_raw_units, 1);
    assert_eq!(
        process.commit_message_queue_data_conversion_candidate(next, 0),
        MessageQueueDataConversionStep::Finished
    );
}

#[test]
fn adjustment_cadence_charges_only_each_twenty_fifth_message() {
    assert_eq!(conversion_raw_units_for_message_count(24), 2);
    assert_eq!(conversion_raw_units_for_message_count(25), 3);
    assert_eq!(conversion_raw_units_for_message_count(26), 3);
}

#[test]
fn scalar_arrival_cancels_conversion_before_an_already_pending_direct_kill() {
    for rootless in [false, true] {
        let mut admission = process_admission();
        let process = admission.process_mut();
        let prepared = process.prepare_message_queue_data_conversion().unwrap();
        commit_conversion(process, prepared);
        process.set_message_queue_data_requested(true);
        assert!(process.has_pending_message_queue_data_conversion());
        process.push_signal(Signal::Exit {
            from: process.pid.clone(),
            origin: crate::ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        assert!(process.inbox.has_pending_direct_kill());
        let reference = process.identity_domain.mint_ref([83, 0, 0]).unwrap();
        let batch = crate::inbox::PreparedResidentSignalBatch::try_identity(Signal::Demonitor {
            ref_id: reference,
        })
        .unwrap_or_else(|_| panic!("one scalar relationship reserves its source"))
        .try_into_batch()
        .unwrap_or_else(|_| panic!("the source retains its prepared batch"));
        let batch = crate::PreparedOwnerLocalArrivalBatch::from_batch(batch, 0, 1, 0, 0);
        process
            .commit_owner_local_arrival(batch)
            .unwrap_or_else(|_| panic!("the live target admits the scalar front"));
        let owner = process.take_arrival_owner_claim().unwrap();
        let mut drain = crate::ArrivalIngress::begin_guarded_resident_drain(owner);
        let front = drain.claim_front().unwrap();
        assert!(front.is_scalar_relationship());
        if rootless {
            let prepared = process.prepare_running_rootless_resident_inbox(front);
            assert!(matches!(
                &prepared,
                crate::ResidentRootlessStagedFrontPreparation::Prepared(_)
            ));
            assert!(
                !process.has_pending_message_queue_data_conversion(),
                "rootless admission shares the direct-kill preflight"
            );
            drop(prepared);
        } else {
            let prepared = process
                .prepare_running_resident_inbox(dreamvm_term::execution_word_proof().nil(), front);
            assert!(matches!(
                &prepared,
                crate::ResidentStagedFrontPreparation::Prepared(_)
            ));
            assert!(!process.has_pending_message_queue_data_conversion());
            drop(prepared);
        }
        assert!(process.inbox.has_pending_direct_kill());
    }
}
