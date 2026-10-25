use super::*;

fn process_admission() -> ProcessAdmission {
    let domain = VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let pid = domain.mint_pid(1, 0).unwrap();
    Process::new_in_term_domain(domain, pid, SpawnOpts::default(), &lease).unwrap()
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
    process.commit_message_queue_data_conversion(prepared);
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
fn prepared_conversion_keeps_the_requested_mode_and_admits_off_heap_senders() {
    let mut admission = process_admission();
    let process = admission.process_mut();

    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker and sole task seat are reserved together");
    assert!(!process.flags.message_queue_data_off_heap);
    assert!(!process.effective_message_queue_data_off_heap());

    process.commit_message_queue_data_conversion(prepared);
    assert!(!process.flags.message_queue_data_off_heap);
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
    process.commit_message_queue_data_conversion(prepared);

    // An on-heap request before the original marker is serviced cancels this
    // conversion without allowing any intervening sender to use heap mode.
    process.flags.message_queue_data_off_heap = false;
    assert!(process.effective_message_queue_data_off_heap());
    assert_eq!(
        process.message_queue_data_conversion_work(false),
        Some(MessageQueueDataConversionWork::Cancel)
    );
    process.finish_message_queue_data_conversion();
    assert!(!process.effective_message_queue_data_off_heap());
    assert!(!process.has_pending_message_queue_data_conversion());

    // A later off request starts one new marker. Reversing to on and then
    // back to off before service reuses that task and cannot expose a gap.
    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the settled transition releases its original task seat");
    process.commit_message_queue_data_conversion(prepared);
    process.flags.message_queue_data_off_heap = false;
    assert!(process.effective_message_queue_data_off_heap());
    process.flags.message_queue_data_off_heap = true;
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
    process.commit_message_queue_data_conversion(prepared);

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
        Some(Signal::Exit { reason: ExitReason::Normal, .. })
    ));
}

#[test]
fn conversion_following_entry_uses_marker_position_and_acceptance_cutoff() {
    let mut admission = process_admission();
    let process = admission.process_mut();

    let prepared = process
        .prepare_message_queue_data_conversion()
        .expect("the marker is preadmitted");
    process.commit_message_queue_data_conversion(prepared);
    assert!(!process.message_queue_data_conversion_has_following_entry());

    process
        .inbox
        .push_test_priority_message(dreamvm_term::execution_word_proof().nil());
    assert!(process.message_queue_data_conversion_has_following_entry());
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
    process.commit_message_queue_data_conversion(prepared);
    process.inbox.push_signal(Signal::LiteralReleaseContinuation);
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
    process.commit_message_queue_data_conversion(prepared);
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
    process.commit_message_queue_data_conversion(prepared);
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
