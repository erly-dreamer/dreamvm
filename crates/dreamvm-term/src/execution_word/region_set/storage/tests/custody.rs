//! Session custody conversion tests.

use super::*;

#[test]
fn candidate_workspace_custody_refuses_foreign_owner_and_round_trips_across_threads() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let word = external_word(1);
    let qualification = ModuleLiteralSourceQualification::new();
    let workspace = custody_candidate_workspace(&owner, &domain.lease, word, &qualification, 1);

    assert_foreign_owner_refusal(workspace.prepare_owner_transfer_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(workspace.prepare_owner_rollback_storage(&sibling, &domain.lease));
    assert_eq!(
        workspace.candidate,
        Some(7),
        "refusal leaves the source intact"
    );

    let forward = workspace
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = workspace
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let inverse_buffers = candidate_storage_buffers(&inverse);
    let transfer = workspace.into_prepared_owner_transfer(forward);
    assert_foreign_owner_refusal(transfer.prepare_owner_restore_storage(&sibling, &domain.lease));
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let restored = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(
        candidate_workspace_buffers(&restored),
        inverse_buffers,
        "rollback reuses the preadmitted inverse buffers"
    );
    assert_restored_candidate_workspace(&restored, &owner, word, &qualification);

    let forward = restored
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = restored.into_prepared_owner_transfer(forward);
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let owner = std::thread::spawn(move || {
        let inverse = transfer
            .prepare_owner_restore_storage(&owner, &lease)
            .unwrap();
        let restored = transfer.into_prepared_owner_restore(inverse);
        assert_restored_candidate_workspace(&restored, &owner, word, &qualification);
        drop(restored);
        owner
    })
    .join()
    .unwrap();
    owner.close();
}

#[test]
fn candidate_workspace_custody_storage_must_match_the_converted_source() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let word = external_word(1);
    let qualification = ModuleLiteralSourceQualification::new();
    let two = custody_candidate_workspace(&owner, &domain.lease, word, &qualification, 2);
    let one = custody_candidate_workspace(&owner, &domain.lease, word, &qualification, 1);
    let storage_for_two = two
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(one.into_prepared_owner_transfer(storage_for_two));
    }));
    assert!(
        panicked.is_err(),
        "storage sized for another source must be refused"
    );
    drop(two);
    owner.close();
}

#[test]
fn selection_batch_custody_refuses_foreign_owner_and_round_trips_across_threads() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let word = external_word(1);
    let qualification = ModuleLiteralSourceQualification::new();
    let batch = custody_batch(&owner, &domain.lease, word, &qualification, 1);

    assert_foreign_owner_refusal(batch.prepare_owner_transfer_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(batch.prepare_owner_rollback_storage(&sibling, &domain.lease));
    assert_eq!(batch.values.len(), 2, "refusal leaves the source intact");

    let forward = batch
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = batch
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let inverse_values = inverse.0.as_ptr();
    let transfer = batch.into_prepared_owner_transfer(forward);
    assert_foreign_owner_refusal(transfer.prepare_owner_restore_storage(&sibling, &domain.lease));
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let restored = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(
        restored.values.as_ptr(),
        inverse_values,
        "rollback reuses the preadmitted inverse buffer"
    );
    assert_restored_batch(&restored, &owner, word, &qualification);

    let forward = restored
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = restored.into_prepared_owner_transfer(forward);
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let owner = std::thread::spawn(move || {
        let inverse = transfer
            .prepare_owner_restore_storage(&owner, &lease)
            .unwrap();
        let restored = transfer.into_prepared_owner_restore(inverse);
        assert_restored_batch(&restored, &owner, word, &qualification);
        drop(restored);
        owner
    })
    .join()
    .unwrap();
    owner.close();
}

#[test]
fn selection_batch_custody_storage_must_hold_the_converted_source() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let word = external_word(1);
    let qualification = ModuleLiteralSourceQualification::new();
    let small = custody_batch(&owner, &domain.lease, word, &qualification, 0);
    let large = custody_batch(&owner, &domain.lease, word, &qualification, 1);
    let storage_for_small = small
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(large.into_prepared_owner_transfer(storage_for_small));
    }));
    assert!(
        panicked.is_err(),
        "storage too small for the source must be refused"
    );
    drop(small);
    owner.close();
}

#[test]
fn detach_session_custody_refuses_foreign_owner_and_resumes_across_threads() {
    let domain = Domain::new();
    let (mut owner, root) = direct_detach_fixture(&domain);
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let session = start_midway_detach_session(&owner, &domain.lease, root);
    let marker = detach_progress_marker(&session);
    let core_address = &session.core[0] as *const RegionSetFragmentDetachCore as usize;
    assert_eq!(
        size_of::<RegionSetFragmentDetachSession>(),
        size_of::<ControlBox<[RegionSetFragmentDetachCore; 1], OriginAllocator>>()
    );
    assert_eq!(
        size_of::<RegionSetFragmentDetachCancellation>(),
        size_of::<RegionSetFragmentDetachSession>()
    );

    assert_foreign_owner_refusal(session.prepare_owner_transfer_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(session.prepare_owner_rollback_storage(&sibling, &domain.lease));
    assert_eq!(detach_progress_marker(&session), marker);

    let forward = session
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = session
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = session.into_prepared_owner_transfer(forward);
    assert_eq!(
        &transfer.core[0] as *const RegionSetFragmentDetachCore as usize,
        core_address
    );
    assert_foreign_owner_refusal(transfer.prepare_owner_restore_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(
        transfer
            .validate_owner_restore(&sibling, &domain.lease)
            .map(|()| 0),
    );
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let session = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(
        &session.core[0] as *const RegionSetFragmentDetachCore as usize,
        core_address
    );
    assert_eq!(detach_progress_marker(&session), marker);

    let forward = session
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = session.into_prepared_owner_transfer(forward);
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let (owner, detached) = std::thread::spawn(move || {
        let inverse = transfer
            .prepare_owner_restore_storage(&owner, &lease)
            .unwrap();
        let mut session = transfer.into_prepared_owner_restore(inverse);
        assert_eq!(detach_progress_marker(&session), marker);
        finish_fragment_detach_session_for_test(&owner, &lease, &mut session);
        let detached = owner
            .finish_fragment_root_batch_detach(&lease, &mut session)
            .result
            .unwrap();
        (owner, detached)
    })
    .join()
    .unwrap();
    assert_eq!(
        detached.report.exported_roots, 1,
        "only the final map root is published"
    );
    drop(detached);
    owner.close();
}

#[test]
fn detach_session_custody_receipt_matches_the_converted_owner() {
    let domain = Domain::new();
    let (owner, root) = direct_detach_fixture(&domain);
    let midway = start_midway_detach_session(&owner, &domain.lease, root);
    let (other_owner, other_root) = direct_detach_fixture(&domain);
    let fresh = other_owner
        .start_fragment_root_batch_detach(&domain.lease, vec![other_root])
        .unwrap();
    assert!(fresh.core[0].traversal.as_ref().unwrap().nodes.is_empty());
    let storage_for_midway = midway
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(fresh.into_prepared_owner_transfer(storage_for_midway));
    }));
    assert!(
        panicked.is_err(),
        "storage for one owner cannot convert another owner's session"
    );
    let same_owner = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    let storage_for_midway = midway
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = same_owner.into_prepared_owner_transfer(storage_for_midway);
    let inverse = transfer
        .prepare_owner_restore_storage(&owner, &domain.lease)
        .unwrap();
    let restored = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(restored.core[0].roots, vec![root]);
    restored.into_cancellation().retire().unwrap();
    let core_address = &midway.core[0] as *const RegionSetFragmentDetachCore;
    let cancellation = midway.into_cancellation();
    assert_eq!(
        &cancellation.core[0] as *const RegionSetFragmentDetachCore,
        core_address
    );
    cancellation
        .retire()
        .expect("midway detach cancellation retires after owner access ends");
    owner.close();
    other_owner.close();
}

#[test]
fn portable_hash_session_custody_refuses_foreign_owner_and_resumes_across_threads() {
    let domain = Domain::new();
    let (owner, source) = portable_hash_fixture(&domain);
    let sibling = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let session = start_midway_portable_hash_session(&owner, &domain.lease, source);
    let marker = portable_hash_progress_marker(&session);

    assert_foreign_owner_refusal(session.prepare_owner_transfer_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(session.prepare_owner_rollback_storage(&sibling, &domain.lease));
    assert_eq!(portable_hash_progress_marker(&session), marker);

    let forward = session
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let inverse = session
        .prepare_owner_rollback_storage(&owner, &domain.lease)
        .unwrap();
    let inverse_buffers = portable_hash_storage_buffers(&inverse);
    let transfer = session.into_prepared_owner_transfer(forward);
    assert_foreign_owner_refusal(transfer.prepare_owner_restore_storage(&sibling, &domain.lease));
    assert_foreign_owner_refusal(
        transfer
            .validate_owner_restore(&sibling, &domain.lease)
            .map(|()| 0),
    );
    transfer
        .validate_owner_restore(&owner, &domain.lease)
        .unwrap();
    let session = transfer.into_prepared_owner_restore(inverse);
    assert_eq!(portable_hash_progress_marker(&session), marker);
    assert_eq!(
        portable_hash_session_buffers(&session),
        inverse_buffers,
        "rollback reuses the preadmitted inverse buffers"
    );

    let forward = session
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let transfer = session.into_prepared_owner_transfer(forward);
    sibling.close();
    let lease = domain.owner.acquire_scheduler_lease().unwrap();
    let (owner, actual) = std::thread::spawn(move || {
        let inverse = transfer
            .prepare_owner_restore_storage(&owner, &lease)
            .unwrap();
        let mut session = transfer.into_prepared_owner_restore(inverse);
        assert_eq!(portable_hash_progress_marker(&session), marker);
        let actual = finish_resident_portable_hash_for_test(&owner, &lease, &mut session);
        (owner, actual)
    })
    .join()
    .unwrap();
    let expected = expected_portable_hash(
        PortableHashAlgorithm::Hash2,
        [
            PortableHashEvent::BeginMap { pair_count: 2 },
            PortableHashEvent::Integer(1),
            PortableHashEvent::Integer(10),
            PortableHashEvent::Integer(8),
            PortableHashEvent::Integer(80),
            PortableHashEvent::End,
        ],
    );
    assert_eq!(
        actual, expected,
        "the resumed hash equals an uninterrupted one"
    );
    owner.close();
}

#[test]
fn portable_hash_session_custody_storage_must_match_the_converted_source() {
    let domain = Domain::new();
    let (owner, source) = portable_hash_fixture(&domain);
    let midway = start_midway_portable_hash_session(&owner, &domain.lease, source);
    let fresh = owner
        .start_portable_hash_session(&domain.lease, source, RegionSetPortableHashAlgorithm::Hash2)
        .unwrap();
    let storage_for_midway = midway
        .prepare_owner_transfer_storage(&owner, &domain.lease)
        .unwrap();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(fresh.into_prepared_owner_transfer(storage_for_midway));
    }));
    assert!(
        panicked.is_err(),
        "storage for one map frame cannot convert zero frames"
    );
    drop(midway);
    owner.close();
}

#[test]
fn detach_core_admission_refusal_preserves_source_for_retry() {
    let domain = Domain::new();
    let (owner, root) = direct_detach_fixture(&domain);
    let before = owner_projection_state(&owner);
    owner_fragment::reject_next_detach_core_admission();
    assert!(matches!(
        owner.start_fragment_root_batch_detach(&domain.lease, vec![root]),
        Err(RegionSetFragmentDetachRejection::AllocationFailure)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let session = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    session.into_cancellation().retire().unwrap();
    owner.close();
}
