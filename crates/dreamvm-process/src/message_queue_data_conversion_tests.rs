use super::*;

fn process_admission() -> ProcessAdmission {
    let domain = VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let pid = domain.mint_pid(1, 0).unwrap();
    Process::new_in_term_domain(domain, pid, SpawnOpts::default(), &lease).unwrap()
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
        origin: ResidentSignalExitOrigin::LocalSource,
        reason: ExitReason::Normal,
        link_exit: false,
        normal_kills: false,
        trace_token: None,
        priority: false,
    });
    assert!(process.inbox.next_signal(false).is_none());
    assert_eq!(process.inbox.signal_count, 2);

    process.finish_message_queue_data_conversion();
    assert_eq!(process.inbox.signal_count, 1);
    assert!(matches!(
        process.inbox.next_signal(false),
        Some(Signal::Exit { reason: ExitReason::Normal, .. })
    ));
}
