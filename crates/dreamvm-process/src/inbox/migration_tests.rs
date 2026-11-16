use super::*;
use crate::live_set::PublicationPhase;

#[test]
fn same_owner_arrival_preparation_retains_invisible_roots_and_rejects_stale_slots() {
    let proof = dreamvm_term::execution_word_proof();
    let from = dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
    let mut inbox = Inbox::new();
    let (first, first_batch) = inbox
        .prepare_same_owner_arrival(
            proof.nil(),
            false,
            from.clone(),
            InboxMessageDataMode::OnHeap,
        )
        .expect("the original root slot and queue batch preadmit together");
    assert_eq!(inbox.message_len(), 0);
    assert_eq!(inbox.resident_root_counts(), (1, 0));
    let mut roots = 0;
    inbox
        .visit_roots_mut(|kind, word| {
            assert_eq!(kind, InboxRootKind::Message);
            assert_eq!(*word, proof.nil());
            roots += 1;
        })
        .retain();
    assert_eq!(roots, 1);
    assert!(inbox.prepare_same_owner_arrival_install(&first).is_some());
    assert!(inbox.cancel_same_owner_arrival(&first));
    assert_eq!(inbox.resident_root_counts(), (0, 0));
    drop(first_batch);

    let (next, next_batch) = inbox
        .prepare_same_owner_arrival(
            proof.nil(),
            false,
            from.clone(),
            InboxMessageDataMode::OnHeap,
        )
        .expect("the original vacant slot can be reused");
    assert_eq!(first.slot, next.slot);
    assert_ne!(first.generation, next.generation);
    assert!(inbox.prepare_same_owner_arrival_install(&first).is_none());
    assert!(!inbox.cancel_same_owner_arrival(&first));

    let mut foreign = Inbox::new();
    let (foreign_first, foreign_first_batch) = foreign
        .prepare_same_owner_arrival(
            proof.nil(),
            false,
            from.clone(),
            InboxMessageDataMode::OnHeap,
        )
        .expect("another Inbox admits its own root slot");
    assert!(foreign.cancel_same_owner_arrival(&foreign_first));
    drop(foreign_first_batch);
    let (foreign_id, foreign_batch) = foreign
        .prepare_same_owner_arrival(proof.nil(), false, from, InboxMessageDataMode::OnHeap)
        .expect("the foreign Inbox reuses its own root slot");
    assert_eq!(next.slot, foreign_id.slot);
    assert_eq!(next.generation, foreign_id.generation);
    assert!(foreign.prepare_same_owner_arrival_install(&next).is_none());
    assert!(!foreign.cancel_same_owner_arrival(&next));
    assert!(
        inbox
            .prepare_same_owner_arrival_install(&foreign_id)
            .is_none()
    );
    assert!(inbox.cancel_same_owner_arrival(&next));
    assert!(foreign.cancel_same_owner_arrival(&foreign_id));
    drop((next_batch, foreign_batch));
}

#[test]
fn owner_local_same_owner_arrival_prepares_its_final_fifo_batch_first() {
    let proof = dreamvm_term::execution_word_proof();
    let from = dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
    let mut inbox = Inbox::new();
    let (arrival, mut batch) = inbox
        .prepare_owner_local_same_owner_arrival(
            proof.nil(),
            true,
            from,
            InboxMessageDataMode::OnHeap,
        )
        .expect("the queue slot and final owner-local batch are admitted together");

    assert_eq!(inbox.message_len(), 0);
    assert_eq!(inbox.resident_root_counts(), (1, 0));
    assert_eq!(batch.batch.len(), 1);
    assert_eq!(
        (
            batch.messages,
            batch.signals,
            batch.high_priority_signals,
            batch.staged_system_task_work,
        ),
        (1, 0, 0, 0)
    );
    let StagedEntry::ResidentMessage(message) = batch
        .batch
        .pop_prepared()
        .expect("the final FIFO batch retains its one message")
    else {
        panic!("the owner-local FIFO batch contains a user message");
    };
    assert!(batch.batch.is_empty());
    assert!(matches!(
        message.source,
        ResidentStagedMessageSource::SameOwner(ref queued)
            if queued.slot == arrival.slot
                && queued.generation == arrival.generation
                && std::sync::Weak::ptr_eq(&queued.inbox, &arrival.inbox)
    ));
    assert!(matches!(message.token, ResidentStagedSeqTrace::Reset));
    assert!(message.priority);
    assert!(inbox.cancel_same_owner_arrival(&arrival));
    assert_eq!(inbox.resident_root_counts(), (0, 0));
}

#[test]
fn selected_system_payload_preserves_the_destination_sequence_token() {
    let message = ResidentStagedMessage::try_from_selected_system_payload(
        OwnedTerm::portable_atom(erly_symbols::Atom::known("sigterm")),
        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
    )
    .expect("one selected system payload reserves its exact role");

    assert!(matches!(message.token, ResidentStagedSeqTrace::Preserve));
    assert!(
        matches!(message.source, ResidentStagedMessageSource::Owned(ref roles) if roles.len() == 1)
    );
    assert!(!message.priority);
}

fn owned_cohort(terms: Vec<OwnedTerm>) -> OwnedTermCohort {
    let mut storage =
        OwnedTermCohort::reserve_exact_storage(terms.len()).expect("fixture cohort storage");
    storage.extend(terms);
    OwnedTermCohort::from_preallocated(storage).expect("fixture roles share portable backing")
}

fn trace_metadata() -> ResidentSeqTraceMetadata {
    ResidentSeqTraceMetadata {
        generation: None,
        serial_prev: 17,
        serial_curr: 18,
        sender: None,
        send: true,
        recv: false,
        print: false,
        timestamp: false,
        monotonic_timestamp: false,
        strict_monotonic_timestamp: false,
    }
}

fn link_signal(from: dreamvm_term::Pid) -> Signal {
    Signal::link(from)
}

fn arrival_route_fixture() -> (
    Arc<crate::PidDirectory>,
    Arc<ArrivalIngress>,
    crate::ResolvedPidRoute,
    crate::ResidentGenerationClaim,
) {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let directory = crate::PidDirectory::new(domain, Arc::new(crate::PidGenerator::new()), 1);
    directory.enable_inbox_routes();
    let mut reservation = directory.reserve_fresh().expect("one fixture PID");
    let target = reservation.pid().clone();
    reservation
        .prepare_publication(Some(0), PublicationPhase::Active)
        .expect("one routed fixture publication");
    assert!(reservation.try_publish());
    let claim = reservation
        .take_published_generation_claim()
        .expect("routed publication mints one resident claim");
    let route = directory
        .resolve_route(&target)
        .expect("the active fixture route resolves");
    let ingress = route
        .open_arrival_ingress()
        .expect("the exact fixture route opens one ingress");
    (directory, ingress, route, claim)
}

fn owner_local_identity_batch(from: dreamvm_term::Pid) -> PreparedOwnerLocalArrivalBatch {
    let prepared = PreparedResidentSignalBatch::try_identity(link_signal(from))
        .expect("one owner-local identity signal prepares");
    let high_priority = usize::from(prepared.is_high_priority());
    let staged_system_task_work = usize::from(prepared.is_staged_system_task_work());
    let batch = prepared
        .try_into_batch()
        .unwrap_or_else(|_| panic!("one prepared local signal retains its exact slot"));
    PreparedOwnerLocalArrivalBatch::from_batch(batch, 0, 1, high_priority, staged_system_task_work)
}

#[test]
fn owner_local_arrival_revalidates_target_and_coalesces_fifo_batches() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let target = domain.mint_pid(61, 0).expect("target fixture pid");
    let stale_target = domain.mint_pid(62, 0).expect("stale target fixture pid");
    let first = domain.mint_pid(63, 0).expect("first source fixture pid");
    let second = domain.mint_pid(64, 0).expect("second source fixture pid");

    let first_batch = owner_local_identity_batch(first.clone());
    FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(|failure| failure.set(true));
    let first_batch = match ArrivalOwnerClaim::new_owner_local(target.clone(), first_batch) {
        Err(batch) => batch,
        Ok(_) => panic!("claim storage refusal must return the original unaccepted batch"),
    };
    assert!(
        !FAIL_NEXT_ARRIVAL_OWNER_CLAIM_RESERVATION.with(std::cell::Cell::get),
        "the single reservation refusal was consumed"
    );
    let mut owner = ArrivalOwnerClaim::new_owner_local(target.clone(), first_batch)
        .unwrap_or_else(|_| panic!("retry admits the same original owner-local batch"));
    assert_eq!(
        (owner.pending_message_len(), owner.pending_signal_len()),
        (0, 1)
    );
    owner.inspect_state(|state| {
        assert_eq!((state.accepted, state.observed, state.signals), (1, 0, 1));
        assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(1)));
    });

    let second_batch = owner
        .append_owner_local(&stale_target, owner_local_identity_batch(second.clone()))
        .expect_err("a stale target cannot mutate the local holder");
    owner.inspect_state(|state| {
        assert_eq!((state.accepted, state.observed, state.signals), (1, 0, 1));
    });
    if owner.append_owner_local(&target, second_batch).is_err() {
        panic!("the exact target coalesces behind the first batch");
    }
    assert_eq!(
        (owner.pending_message_len(), owner.pending_signal_len()),
        (0, 2)
    );

    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    for expected in [first, second] {
        let mut front = drain
            .claim_front()
            .expect("the next local FIFO front remains");
        let entry = front
            .entry
            .take()
            .expect("the local front retains its source");
        assert_eq!(staged_identity_pid(entry), expected);
        front.commit();
    }
    assert!(drain.claim_front().is_none());
}

#[test]
fn owner_transfer_preserves_posted_notice_and_fifo_during_movement() {
    let (directory, ingress, route, mut generation_claim) = arrival_route_fixture();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let first = domain.mint_pid(81, 0).unwrap();
    let second = domain.mint_pid(82, 0).unwrap();
    let wake = ingress
        .begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(first.clone())).unwrap(),
        )
        .unwrap_or_else(|_| panic!("open ingress"))
        .commit()
        .unwrap();
    let notice = wake
        .into_notice(
            route.clone(),
            PreparedArrivalOwnerAction::new(route.clone()),
            PreparedArrivalOwnerClaimStorage::try_new().unwrap(),
        )
        .unwrap();
    let fence = ingress.prepare_owner_transfer(None).unwrap();
    let (refusal, fence) =
        match directory.begin_owner_migration(&mut generation_claim, route.key().pid(), 0, fence) {
            Err(refusal) => refusal,
            Ok(_) => panic!("same-home refusal returns the unchanged source fence"),
        };
    assert_eq!(refusal, crate::PidMigrationError::SameDestination);
    let mut migration = directory
        .begin_owner_migration(&mut generation_claim, route.key().pid(), 1, fence)
        .unwrap_or_else(|_| panic!("exact fenced source"));
    let notice = notice
        .into_owner_claim_recover()
        .err()
        .expect("movement returns the original posted notice");
    assert!(
        ingress
            .begin_prepared_resident_signal_commit(
                PreparedResidentSignalBatch::try_identity(link_signal(second.clone())).unwrap(),
            )
            .unwrap_or_else(|_| panic!("producers remain admitted while moving"))
            .commit()
            .is_none()
    );
    migration.prepare_activation().unwrap().publish();
    migration
        .finish_arrival_transfer(None, &mut generation_claim)
        .unwrap();
    assert_eq!(generation_claim.home(), Some(1));
    let current = directory.resolve_route(route.key().pid()).unwrap();
    let notice = notice
        .restamp(current)
        .unwrap_or_else(|_| panic!("same canonical ingress"));
    let owner = notice
        .into_owner_claim_recover()
        .unwrap_or_else(|_| panic!("published owner"));
    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    for expected in [first, second] {
        let mut front = drain.claim_front().unwrap();
        let Signal::Link { from, .. } = front.take_rootless_identity_after_prevalidation() else {
            panic!("original link source");
        };
        assert_eq!(from, expected);
        front.commit();
    }
    assert!(drain.claim_front().is_none());
    let state = ingress.staged.lock().unwrap();
    assert_eq!(
        (state.accepted, state.observed, state.retained_len()),
        (2, 2, 0)
    );
}

#[test]
fn owner_transfer_requires_exact_claim_and_restamps_source_rollback() {
    let (directory, ingress, route, mut generation_claim) = arrival_route_fixture();
    let from = dreamvm_term::VmIdentityDomain::new()
        .mint_pid(83, 0)
        .unwrap();
    let wake = ingress
        .begin_prepared_resident_signal_commit(
            PreparedResidentSignalBatch::try_identity(link_signal(from)).unwrap(),
        )
        .unwrap_or_else(|_| panic!("open ingress"))
        .commit()
        .unwrap();
    let mut owner: ArrivalOwnerClaim = wake
        .into_notice(
            route.clone(),
            PreparedArrivalOwnerAction::new(route.clone()),
            PreparedArrivalOwnerClaimStorage::try_new().unwrap(),
        )
        .and_then(ArrivalWakeNotice::into_owner_claim)
        .unwrap()
        .into();
    assert!(ingress.prepare_owner_transfer(None).is_err());
    let fence = ingress.prepare_owner_transfer(Some(&owner)).unwrap();
    let mut migration = directory
        .begin_owner_migration(&mut generation_claim, route.key().pid(), 1, fence)
        .unwrap_or_else(|_| panic!("exact fenced owner"));
    migration.prepare_source_restoration().unwrap().publish();
    assert!(
        migration
            .finish_arrival_transfer(None, &mut generation_claim)
            .is_err()
    );
    migration
        .finish_arrival_transfer(Some(&mut owner), &mut generation_claim)
        .unwrap();
    assert_eq!(generation_claim.home(), Some(0));
    let ArrivalOwnerClaimKind::Routed(held) = owner.storage.0[0].as_ref().unwrap() else {
        panic!("retained routed owner");
    };
    assert_eq!(held.route.key().route_epoch(), migration.epoch());
    assert_eq!(held.action.route, held.route);
    let state = ingress.staged.lock().unwrap();
    assert_eq!(
        (state.accepted, state.observed, state.retained_len()),
        (1, 0, 1)
    );
    assert!(!state.owner_transfer);
}

#[test]
fn arrival_ingress_claim_notice_and_owner_drain_conserve_fifo_frontiers() {
    let (_directory, ingress, route, _claim) = arrival_route_fixture();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let first = domain.mint_pid(41, 0).expect("first fixture pid");
    let second = domain.mint_pid(42, 0).expect("second fixture pid");

    let first_commit = match ingress.begin_prepared_resident_signal_commit(
        PreparedResidentSignalBatch::try_identity(link_signal(first.clone()))
            .expect("the first identity signal prepares"),
    ) {
        Ok(commit) => commit,
        Err(_) => panic!("the open ingress admits the first signal"),
    };
    let wake = first_commit
        .commit()
        .expect("the quiet ingress mints one wake claim");
    let second_commit = match ingress.begin_prepared_resident_signal_commit(
        PreparedResidentSignalBatch::try_identity(link_signal(second.clone()))
            .expect("the second identity signal prepares"),
    ) {
        Ok(commit) => commit,
        Err(_) => panic!("the nonquiet ingress admits the second signal"),
    };
    assert!(
        second_commit.commit().is_none(),
        "one nonquiet generation publishes only one wake"
    );
    {
        let state = ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!((state.accepted, state.observed), (2, 0));
        assert_eq!((state.signals, state.retained_len()), (2, 2));
        assert!(matches!(state.wake, ArrivalWakeState::Claimed(1)));
    }

    let notice = wake
        .into_notice(
            route.clone(),
            PreparedArrivalOwnerAction::new(route.clone()),
            PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
        )
        .expect("the exact route accepts its sole wake notice");
    let owner = notice
        .into_owner_claim()
        .expect("the posted generation becomes one owner claim");
    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    for expected in [first, second] {
        let mut front = drain.claim_front().expect("the next FIFO signal remains");
        let Signal::Link { from, .. } = front.take_rootless_identity_after_prevalidation() else {
            panic!("the fixture retains one identity link")
        };
        assert_eq!(from, expected);
        front.commit();
    }
    assert!(drain.claim_front().is_none());
    let state = ingress
        .staged
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!((state.accepted, state.observed), (2, 2));
    assert_eq!((state.signals, state.retained_len()), (0, 0));
    assert!(matches!(state.wake, ArrivalWakeState::Quiet(1)));
    drop(state);

    // An owner may observe this empty frontier and skip idle service.
    // A later remote publisher must still post a fresh wake generation.
    let late = domain.mint_pid(43, 0).expect("late fixture pid");
    let producer = Arc::clone(&ingress);
    let signal = late.clone();
    let wake = std::thread::spawn(move || {
        producer
            .begin_prepared_resident_signal_commit(
                PreparedResidentSignalBatch::try_identity(link_signal(signal)).unwrap(),
            )
            .unwrap_or_else(|_| panic!("the quiet ingress remains open"))
            .commit()
            .expect("late publication rearms the quiet owner")
    })
    .join()
    .expect("remote signal producer completes");
    let notice = wake
        .into_notice(
            route.clone(),
            PreparedArrivalOwnerAction::new(route),
            PreparedArrivalOwnerClaimStorage::try_new().unwrap(),
        )
        .expect("the later exact route posts its wake");
    let mut drain =
        ArrivalIngress::begin_guarded_resident_drain(notice.into_owner_claim().unwrap());
    let mut front = drain.claim_front().expect("late work remains owned");
    assert!(matches!(front.take_rootless_identity_after_prevalidation(),
        Signal::Link { from, .. } if from == late));
    front.commit();
    assert!(drain.claim_front().is_none());
    let state = ingress.staged.lock().unwrap();
    assert_eq!((state.accepted, state.observed), (3, 3));
    assert!(matches!(state.wake, ArrivalWakeState::Quiet(2)));
}

#[test]
fn arrival_ingress_retry_drop_and_close_retire_exact_sources() {
    let (_directory, ingress, route, _claim) = arrival_route_fixture();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let first = domain.mint_pid(43, 0).expect("first fixture pid");
    let second = domain.mint_pid(44, 0).expect("second fixture pid");

    let first_commit = match ingress.begin_prepared_resident_signal_commit(
        PreparedResidentSignalBatch::try_identity(link_signal(first))
            .expect("the first identity signal prepares"),
    ) {
        Ok(commit) => commit,
        Err(_) => panic!("the first signal is admitted"),
    };
    let wake = first_commit
        .commit()
        .expect("the first signal mints one wake claim");
    let second_commit = match ingress.begin_prepared_resident_signal_commit(
        PreparedResidentSignalBatch::try_identity(link_signal(second))
            .expect("the second identity signal prepares"),
    ) {
        Ok(commit) => commit,
        Err(_) => panic!("the second signal is admitted"),
    };
    assert!(second_commit.commit().is_none());
    let owner = wake
        .into_notice(
            route.clone(),
            PreparedArrivalOwnerAction::new(route.clone()),
            PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
        )
        .and_then(ArrivalWakeNotice::into_owner_claim)
        .expect("the local route claims the ingress");
    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    drop(
        drain
            .claim_front()
            .expect("the first FIFO front is borrowed"),
    );
    let mut owner = drain.into_owner_claim();
    {
        let state = ingress
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!((state.accepted, state.observed, state.borrowed), (2, 0, 0));
        assert_eq!(state.retained_len(), 2);
        assert!(matches!(state.wake, ArrivalWakeState::OwnerClaimed(1)));
    }

    owner.seal_admission();
    let late = domain.mint_pid(45, 0).expect("late fixture pid");
    assert!(
        ingress
            .begin_prepared_resident_signal_commit(
                PreparedResidentSignalBatch::try_identity(link_signal(late))
                    .expect("the late identity signal prepares"),
            )
            .is_err(),
        "sealed admission returns the exact late source"
    );
    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    let retired = drain
        .claim_front()
        .expect("the restored first front remains exact")
        .seal_admission_and_retire();
    assert_eq!(retired.len(), 2);
    let state = ingress
        .staged
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!((state.accepted, state.observed), (2, 2));
    assert_eq!(state.retained_len(), 0);
    assert!(matches!(state.wake, ArrivalWakeState::Terminal(1)));
}

#[test]
fn dropping_an_unconsumed_arrival_notice_terminally_retires_its_batch() {
    let (_directory, ingress, route, _claim) = arrival_route_fixture();
    let source = dreamvm_term::VmIdentityDomain::new()
        .mint_pid(46, 0)
        .expect("fixture pid");
    let commit = match ingress.begin_prepared_resident_signal_commit(
        PreparedResidentSignalBatch::try_identity(link_signal(source))
            .expect("the identity signal prepares"),
    ) {
        Ok(commit) => commit,
        Err(_) => panic!("the open ingress admits one signal"),
    };
    let wake = commit
        .commit()
        .expect("the quiet ingress mints one wake claim");
    let notice = wake
        .into_notice(
            route.clone(),
            PreparedArrivalOwnerAction::new(route),
            PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
        )
        .expect("the exact route accepts its notice");
    drop(notice);

    let state = ingress
        .staged
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!((state.accepted, state.observed), (1, 1));
    assert_eq!(state.retained_len(), 0);
    assert!(matches!(state.wake, ArrivalWakeState::Terminal(1)));
}

#[test]
fn arrival_owner_tracks_literal_release_work_without_reordering() {
    let atoms = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
    let table = crate::ProcessTable::new(atoms);
    let (_version, area, _publisher) = live_persistent_literal_signal_source(&table);
    let (_directory, ingress, route, _generation_claim) = arrival_route_fixture();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let first = domain.mint_pid(45, 0).expect("first signal sender");
    let last = domain.mint_pid(46, 0).expect("last signal sender");

    let enqueue = |signal| {
        ingress
            .begin_prepared_resident_signal_commit(
                PreparedResidentSignalBatch::try_identity(signal).expect("the signal is rootless"),
            )
            .unwrap_or_else(|_| panic!("the live ingress admits its signal"))
            .commit()
    };
    let wake = enqueue(link_signal(first.clone())).expect("the first signal claims the wake");
    assert!(!ingress.has_staged_system_task_work());
    assert!(
        enqueue(Signal::LiteralRelease {
            area: area.clone(),
            kind: crate::RuntimeLiteralReleaseKind::PersistentTerm,
            frontier: None,
            completion: crate::LiteralReleaseCompletionReceipt::new(std::sync::Arc::new(
                std::sync::atomic::AtomicBool::new(false),
            )),
        })
        .is_none()
    );
    assert!(ingress.has_staged_system_task_work());
    assert!(enqueue(link_signal(last.clone())).is_none());

    let owner = wake
        .into_notice(
            route.clone(),
            PreparedArrivalOwnerAction::new(route),
            PreparedArrivalOwnerClaimStorage::try_new().expect("owner claim storage"),
        )
        .and_then(ArrivalWakeNotice::into_owner_claim)
        .map(ArrivalOwnerClaim::from)
        .expect("the exact route claims its staged FIFO");
    assert!(owner.has_staged_system_task_work());

    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    let front = drain.claim_front().expect("the ordinary prefix is first");
    assert!(ingress.has_staged_system_task_work());
    let owner = front.restore_and_take_owner_claim();
    drop(drain);
    assert!(owner.has_staged_system_task_work());

    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    let mut front = drain
        .claim_front()
        .expect("the restored prefix remains first");
    let prefix = front.take_rootless_identity_after_prevalidation();
    assert!(matches!(&prefix, Signal::Link { from, .. } if from == &first));
    let owner = front.commit_and_take_owner_claim();
    drop(prefix);
    assert!(owner.has_staged_system_task_work());
    assert_eq!(owner.pending_signal_len(), 2);

    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    let front = drain
        .claim_front()
        .expect("the literal release remains at its FIFO slot");
    assert!(ingress.has_staged_system_task_work());
    let owner = front.restore_and_take_owner_claim();
    drop(drain);
    assert!(owner.has_staged_system_task_work());

    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    let mut front = drain
        .claim_front()
        .expect("the restored release remains before its suffix");
    let release = front.take_rootless_identity_after_prevalidation();
    assert!(matches!(&release, Signal::LiteralRelease { .. }));
    let owner = front.commit_and_take_owner_claim();
    drop(release);
    assert!(!owner.has_staged_system_task_work());
    assert_eq!(owner.pending_signal_len(), 1);

    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    let mut front = drain
        .claim_front()
        .expect("the ordinary suffix remains after release");
    let suffix = front.take_rootless_identity_after_prevalidation();
    assert!(matches!(&suffix, Signal::Link { from, .. } if from == &last));
    let owner = front.commit_and_take_owner_claim();
    drop(suffix);
    assert!(!owner.has_staged_system_task_work());
    assert_eq!(owner.pending_signal_len(), 0);
    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    assert!(drain.claim_front().is_none());
}

#[test]
fn arrival_ingress_rootless_publication_preserves_relationship_and_liveness_order() {
    let (_directory, ingress, route, _claim) = arrival_route_fixture();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let linked = domain.mint_pid(47, 0).expect("fixture link pid");
    let (ack, mut wait) = dreamvm_resources::ProcessLivenessAck::channel();
    let batches = [
        PreparedResidentSignalBatch::try_identity(link_signal(linked.clone()))
            .expect("the relationship signal prepares"),
        PreparedResidentSignalBatch::try_identity(Signal::ProcessLivenessReply {
            fence: ack.into_reply_fence(),
        })
        .expect("the liveness reply prepares"),
    ];
    let mut wake = None;
    for batch in batches {
        let commit = match ingress.begin_prepared_resident_signal_commit(batch) {
            Ok(commit) => commit,
            Err(_) => panic!("the open ingress admits the prepared signal"),
        };
        let claim = commit.commit();
        assert!(
            wake.is_none() || claim.is_none(),
            "one nonquiet ingress generation has one wake claim"
        );
        wake = wake.or(claim);
    }
    let owner = wake
        .expect("the first admission mints one wake claim")
        .into_notice(
            route.clone(),
            PreparedArrivalOwnerAction::new(route),
            PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
        )
        .and_then(ArrivalWakeNotice::into_owner_claim)
        .expect("the exact local route claims the batch");
    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    let mut inbox = Inbox::new();
    while let Some(front) = drain.claim_front() {
        let prepared = inbox.prepare_selected_rootless_staged_publication(front);
        let ResidentRootlessStagedFrontPreparation::Prepared(publication) = prepared else {
            panic!("both fixture signals are rootless identity publications")
        };
        if publication.publish_into(&mut inbox).is_err() {
            panic!("the reserved rootless publication commits")
        }
    }

    let Some(Signal::Link { from, .. }) = inbox.next_signal(false) else {
        panic!("the relationship signal retains the first FIFO position")
    };
    assert_eq!(from, linked);
    assert_eq!(poll_liveness(&mut wait), std::task::Poll::Pending);
    let Some(Signal::ProcessLivenessReply { mut fence }) = inbox.next_signal(false) else {
        panic!("the liveness barrier retains the second FIFO position")
    };
    fence.mark_alive();
    fence.complete();
    assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
}

#[test]
fn arrival_ingress_message_and_trace_carriers_retain_one_fifo_generation() {
    use dreamvm_trace::message::TraceTimestampSnapshot;

    let (_directory, ingress, route, _claim) = arrival_route_fixture();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let tracee = domain.mint_pid(48, 0).expect("fixture tracee");
    let gc = SystemTaskKind::GarbageCollect {
        mode: crate::GcRequest::Major,
    };
    let reply = ingress
        .begin_prepared_entry_commit(
            system_task_reply_batch("arrival_request", &gc, true).try_into_batch(),
        )
        .expect("the open ingress admits the reply");
    let wake = reply
        .commit()
        .expect("the first message mints one wake claim");
    let trace = ingress
        .begin_prepared_entry_commit(
            exit_trace_batch(
                "arrival_reason",
                tracee.clone(),
                TraceTimestampSnapshot::Monotonic(49),
            )
            .try_into_batch(),
        )
        .expect("the nonquiet ingress admits the trace");
    assert!(trace.commit().is_none());

    let owner = wake
        .into_notice(
            route.clone(),
            PreparedArrivalOwnerAction::new(route),
            PreparedArrivalOwnerClaimStorage::try_new().expect("admit owner claim"),
        )
        .and_then(ArrivalWakeNotice::into_owner_claim)
        .expect("the exact local route claims the carrier batch");
    let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
    let mut front = drain.claim_front().expect("the reply is first");
    let reply = front.entry.take().expect("the front retains its reply");
    front.commit();
    assert_eq!(
        system_task_reply_parts(reply),
        (
            "garbage_collect".to_owned(),
            "arrival_request".to_owned(),
            true,
        )
    );
    let mut front = drain.claim_front().expect("the exit trace is second");
    let trace = front.entry.take().expect("the front retains its trace");
    front.commit();
    assert_eq!(
        exit_trace_parts(trace),
        (
            "arrival_reason".to_owned(),
            tracee,
            TraceTimestampSnapshot::Monotonic(49),
        )
    );
    assert!(drain.claim_front().is_none());
}

fn staged_identity_pid(entry: StagedEntry) -> dreamvm_term::Pid {
    let StagedEntry::Signal(signal) = entry else {
        panic!("the fixture stages only identity signals")
    };
    let ResidentStagedSignal::Identity(Signal::Link { from, .. }) = signal.into_resident_signal()
    else {
        panic!("the fixture stages only link signals")
    };
    from
}

fn scalar_signal_recipe() -> ResidentSignalPublicationRecipe {
    let domain = dreamvm_term::VmIdentityDomain::new();
    ResidentSignalPublicationRecipe::normal_port_exit(domain.mint_port(1).expect("fixture port"))
        .expect("a normal port exit has no resident roots")
}

#[test]
fn selected_alias_exit_is_direct_and_retains_qualified_priority() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let source = domain.mint_pid(50, 0).expect("source fixture pid");
    let alias = domain.mint_ref([51, 0, 0]).expect("fixture alias");
    let recipe = ResidentSignalPublicationRecipe::selected_inbound_dist_alias_exit(
        source,
        alias.clone(),
        SelectedInboundDistExitReasonKind::Normal,
        Vec::new(),
        None,
        true,
    )
    .expect("a scalar alias exit has no resident roots");

    let ResidentSignalRecipeKind::Exit {
        link_exit,
        priority,
        normal_kills,
        origin,
        ..
    } = recipe.kind
    else {
        panic!("the purpose constructor must bind one exit recipe")
    };
    assert_eq!(
        origin,
        ResidentSignalExitOrigin::ValidatedInboundAlias(alias)
    );
    assert!(!link_exit, "an ALTACT alias exit is direct");
    assert!(priority, "the qualified EEP-76 bit is retained");
    assert!(!normal_kills, "a remote direct exit is not self-exit");
}

#[test]
fn alias_kill_keeps_its_receiver_qualification_in_the_ordered_lane() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let source = domain.mint_pid(52, 0).expect("source fixture");
    let alias = domain.mint_ref([53, 0, 0]).expect("alias fixture");
    let recipe = ResidentSignalPublicationRecipe::selected_local_alias_exit(
        source.clone(),
        alias.clone(),
        SelectedInboundDistExitReasonKind::Kill,
        Vec::new(),
        true,
    )
    .expect("a kill has no reason root");
    assert!(!recipe.is_high_priority());
    let signal = Signal::Exit {
        from: source,
        origin: ResidentSignalExitOrigin::LocalAlias(alias),
        reason: ExitReason::Kill,
        link_exit: false,
        normal_kills: false,
        trace_token: None,
        priority: true,
    };
    assert!(!is_high_priority(&signal));
}

fn system_task_reply_batch(
    id: &'static str,
    kind: &SystemTaskKind,
    result: bool,
) -> PreparedResidentSystemTaskReplyBatch {
    PreparedResidentSystemTaskReplyBatch::try_new(
        OwnedTerm::portable_atom(erly_symbols::Atom::known(id)),
        kind,
        result,
    )
    .unwrap_or_else(|_| panic!("the fixed reply carrier preallocates"))
}

fn system_task_reply_parts(entry: StagedEntry) -> (String, String, bool) {
    let StagedEntry::ResidentSystemTaskReply(recipe) = entry else {
        panic!("the fixture stages only system-task replies")
    };
    let (mut request_ids, _plan, tag, result) = match (*recipe).into_prepared_parts() {
        Ok(parts) => parts,
        Err(_) => panic!("the fixed reply plan prepares"),
    };
    let request_id = request_ids
        .pop()
        .expect("one reply retains one request identifier");
    let request_id = request_id
        .as_portable_atom()
        .expect("the fixture identifier is portable")
        .as_str()
        .to_owned();
    let ResidentSystemTaskReplyResult::SystemTask(result) = result else {
        panic!("the fixture inspects only Boolean system-task replies")
    };
    (tag.as_str().to_owned(), request_id, result)
}

fn exit_trace_batch(
    reason: &'static str,
    tracee: dreamvm_term::Pid,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
) -> PreparedResidentExitTraceBatch {
    PreparedResidentExitTraceBatch::try_new(
        OwnedTerm::portable_atom(erly_symbols::Atom::known(reason)),
        tracee,
        timestamp,
    )
    .unwrap_or_else(|_| panic!("the fixed trace carrier preallocates"))
}

fn exit_trace_parts(
    entry: StagedEntry,
) -> (
    String,
    dreamvm_term::Pid,
    dreamvm_trace::message::TraceTimestampSnapshot,
) {
    let StagedEntry::ResidentExitTrace(recipe) = entry else {
        panic!("the fixture stages only exit traces")
    };
    let (mut reasons, _plan, tracee, timestamp) = match (*recipe).into_prepared_parts() {
        Ok(parts) => parts,
        Err(_) => panic!("the fixed exit-trace plan prepares"),
    };
    let reason = reasons
        .pop()
        .expect("one exit trace retains one reason")
        .as_portable_atom()
        .expect("the fixture reason is portable")
        .as_str()
        .to_owned();
    (reason, tracee, timestamp)
}

#[test]
fn selected_receive_trace_structure_change_rejects_stale_credit_and_retries_exact_recipe() {
    use dreamvm_trace::message::TraceTimestampSnapshot;

    let domain = dreamvm_term::VmIdentityDomain::new();
    let sender = domain.mint_pid(39, 0).expect("fixture sender");
    let receiver = domain.mint_pid(40, 0).expect("fixture receiver");
    let mut inbox = Inbox::new();
    let publication = inbox
        .prepare_resident_seq_trace_receive_publication(
            nil_word(),
            ResidentSeqTraceReceiveRecipe::new(
                OwnedTerm::portable_atom(erly_symbols::Atom::known("changed_message")),
                OwnedTerm::portable_atom(erly_symbols::Atom::known("changed_label")),
                37,
                38,
                Some(sender.clone().into()),
                receiver.clone(),
                TraceTimestampSnapshot::Monotonic(9),
            ),
            InboxMessageDataMode::OnHeap,
        )
        .unwrap_or_else(|_| panic!("the first destination snapshot prevalidates"));
    let PrevalidatedResidentSeqTraceReceivePublication {
        parts:
            ResidentSeqTraceReceiveParts {
                generation,
                last_count,
                serial,
                sender: observed_sender,
                receiver: observed_receiver,
                timestamp,
            },
        reservation,
        roots,
        plan,
        output: _,
        _thread_bound: _,
    } = publication;
    inbox.removals = inbox.removals.checked_add(1).expect("fixture mutation");
    assert_eq!(
        inbox
            .cancel_message_insertion(reservation)
            .expect_err("the stale destination snapshot cannot commit"),
        ResidentInboxPublicationCreditRejection::StructureChanged
    );
    drop(plan.expect("the stale publication retains its build plan"));
    let recipe = ResidentSeqTraceReceiveRecipe::from_prepared_parts(
        roots.expect("the stale publication retains both owned roles"),
        last_count,
        serial,
        observed_sender,
        observed_receiver,
        timestamp,
    )
    .with_generation(generation);

    let retried = inbox
        .prepare_resident_seq_trace_receive_publication(
            nil_word(),
            recipe,
            InboxMessageDataMode::OnHeap,
        )
        .unwrap_or_else(|_| {
            panic!("the exact recipe retries against the new destination snapshot")
        });
    let recipe = restore_prevalidated_seq_trace_receive(retried);
    let (roots, _plan, last_count, serial, observed_sender, observed_receiver, timestamp) = recipe
        .into_prepared_parts()
        .unwrap_or_else(|_| panic!("the recovered recipe prepares again"));
    assert_eq!(
        roots[0].as_portable_atom().unwrap().as_str(),
        "changed_message"
    );
    assert_eq!(
        roots[1].as_portable_atom().unwrap().as_str(),
        "changed_label"
    );
    assert_eq!(last_count, 37);
    assert_eq!(serial, 38);
    assert_eq!(observed_sender, Some(sender.into()));
    assert_eq!(
        observed_receiver,
        ResidentSeqTraceEventTarget::Receive(receiver.into())
    );
    assert_eq!(timestamp, TraceTimestampSnapshot::Monotonic(9));
}

#[test]
fn selected_exit_system_task_census_and_commit_preserve_exact_fifo() {
    let mut inbox = Inbox::new();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let requester = domain.mint_pid(43, 0).expect("requester fixture pid");
    let linked = domain.mint_pid(44, 0).expect("relationship fixture pid");
    let proof = dreamvm_term::execution_word_proof();
    let first = proof.small(71).expect("first request identifier");
    let second = proof.small(72).expect("second request identifier");
    inbox.push_signal(Signal::SystemTask {
        request_id: crate::signal_queue::ResidentSignalRoot::unpublished(first),
        requester: requester.clone(),
        kind: SystemTaskKind::GarbageCollect {
            mode: crate::GcRequest::Major,
        },
    });
    inbox.push_signal(Signal::link(linked.clone()));
    inbox.push_signal(Signal::SystemTask {
        request_id: crate::signal_queue::ResidentSignalRoot::unpublished(second),
        requester: requester.clone(),
        kind: SystemTaskKind::CheckProcessCode {
            module: dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("exit_fixture"), 0, 0),
        },
    });

    let prepared = inbox
        .prepare_selected_exit_system_tasks()
        .expect("the exact queued census preallocates");
    assert_eq!(
        prepared
            .iter()
            .map(|task| task.request_id)
            .collect::<Vec<_>>(),
        vec![first, second]
    );
    assert!(prepared.iter().all(|task| task.requester == requester));
    inbox.commit_selected_exit_system_tasks(&prepared);

    let Some(Signal::Link { from, .. }) = inbox.next_signal(false) else {
        panic!("system-task cleanup preserves unrelated signal order")
    };
    assert_eq!(from, linked);
    assert!(inbox.next_signal(false).is_none());
}

#[test]
fn deferred_exit_replacement_preserves_the_frozen_trace_label() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let source = domain.mint_pid(41, 0).expect("source fixture pid");
    let old_reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("old_reason"));
    let label = OwnedTerm::portable_atom(erly_symbols::Atom::known("trace_label"));
    let mut recipe = ResidentSignalPublicationRecipe::abnormal_exit(
        source,
        owned_cohort(vec![old_reason, label]),
        Some(trace_metadata()),
        true,
        false,
        false,
    )
    .expect("a traced abnormal exit retains reason then label");

    recipe.replace_selected_owner_exit_reason(owned_cohort(vec![OwnedTerm::portable_atom(
        erly_symbols::Atom::known("replacement"),
    )]));
    let (roots, target) = recipe.into_prepared_signal();
    assert_eq!(target.root_count(), 2);
    let Some(ResidentSignalOwnedRoots::ExitReasonAndTrace { reason, label }) = roots else {
        panic!("a replaced traced exit uses the mixed-backing purpose")
    };
    assert_eq!(
        reason.as_portable_atom().map(|atom| atom.as_str()),
        Some("replacement")
    );
    assert_eq!(
        label.as_portable_atom().map(|atom| atom.as_str()),
        Some("trace_label")
    );
}

#[test]
fn scalar_traced_exit_becomes_abnormal_without_advancing_trace_state() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let source = domain.mint_pid(42, 0).expect("source fixture pid");
    let metadata = trace_metadata();
    let mut recipe = ResidentSignalPublicationRecipe::normal_exit(
        source,
        Some(owned_cohort(vec![OwnedTerm::portable_atom(
            erly_symbols::Atom::known("trace_label"),
        )])),
        Some(metadata.clone()),
        true,
        false,
        false,
    )
    .expect("a scalar traced exit retains one label");

    recipe.replace_selected_owner_exit_reason(owned_cohort(vec![OwnedTerm::portable_atom(
        erly_symbols::Atom::known("replacement"),
    )]));
    let (_, target) = recipe.into_prepared_signal();
    let PreparedSignalTarget::Two {
        purpose:
            PreparedTwoRootSignal::ExitReasonAndTrace {
                metadata: observed, ..
            },
        ..
    } = target
    else {
        panic!("a scalar traced replacement becomes an abnormal two-role exit")
    };
    assert_eq!(observed.serial_prev, metadata.serial_prev);
    assert_eq!(observed.serial_curr, metadata.serial_curr);
}

#[test]
fn selected_exit_relationship_cleanup_is_preflighted_and_exact() {
    let mut inbox = Inbox::new();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let linked = domain.mint_pid(34, 0).expect("link fixture pid");
    let leader = domain.mint_pid(35, 0).expect("leader fixture pid");
    inbox.push_signal(Signal::link(linked.clone()));
    inbox.push_signal(Signal::SetGroupLeader {
        new_leader: leader.clone(),
    });

    let prepared = inbox
        .prepare_selected_exit_relationships()
        .expect("one rootless cleanup preflights");
    assert_eq!(
        prepared,
        vec![SelectedQueuedExitRelationship::Link { from: linked }]
    );
    inbox.commit_selected_exit_relationships(&prepared);

    let remaining: Vec<_> = inbox.signal_iter().collect();
    assert_eq!(remaining.len(), 1);
    assert!(matches!(
        remaining[0],
        Signal::SetGroupLeader { new_leader } if new_leader == &leader
    ));
}

#[test]
fn selected_system_limit_exit_stays_scalar_until_exact_atom_materialization() {
    let mut inbox = Inbox::new();
    let from = dreamvm_term::VmIdentityDomain::new()
        .mint_pid(24, 0)
        .expect("fixture pid");
    let recipe = ResidentSignalPublicationRecipe::system_limit_exit(
        from.clone(),
        None,
        None,
        true,
        false,
        false,
    )
    .expect("system_limit carries no resident root");
    let prepared = inbox
        .prepare_resident_signal_publication(nil_word(), recipe)
        .expect("reserve one scalar exit");
    let PrevalidatedResidentSignalPublication {
        mut credit,
        roots,
        target,
        _thread_bound: _,
    } = inbox
        .prevalidate_resident_signal_publication(prepared)
        .expect("the unchanged exit prevalidates");
    assert!(roots.is_none());
    let signal = target.install([nil_word(); 2]);
    credit.reservation.arm_postcommit();
    inbox
        .prepare_scheduler_resident_inbox_postcommit(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
            retirement_incident: false,
            _thread_bound: std::marker::PhantomData,
        })
        .publish();

    let Some(Signal::Exit {
        from: observed,
        reason,
        ..
    }) = inbox.next_signal(false)
    else {
        panic!("the exact exit signal is published")
    };
    assert_eq!(observed, from);
    assert_eq!(
        reason
            .selected_scalar_atom()
            .expect("system_limit is scalar")
            .as_str(),
        "system_limit"
    );
}

fn nil_word() -> ExecutionWord {
    dreamvm_term::execution_word_proof().nil()
}

#[test]
#[allow(
    clippy::result_large_err,
    reason = "refusal returns the original owned alias recipe without allocation"
)]
fn selected_alias_fragment_refusal_retains_source_and_accepted_mode() {
    use dreamvm_term::{OwnedTermCohort, PreparedTermBuildPlan, TermBuildRootMap};
    let atoms = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
    let table = crate::ProcessTable::new(std::sync::Arc::clone(&atoms));
    let lease = table.term_domain_lease();
    let mut source = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
    let mut retirement = None;
    let owned = source.with_term_scope(|mut scope| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let field = builder.small(7)?;
            let tuple = builder.tuple(&[field])?;
            builder.select_result(tuple)
        }).unwrap();
        let mut root = scope.nil();
        scope.prepare_term_build(
            lease, plan, TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            |_: erly_symbols::Atom| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
            |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
        ).unwrap().build().unwrap().into_parts().0.publish_into(&mut root);
        scope.detach_owned_term(lease, root, &mut retirement).result.unwrap()
    });
    if let Some(retirement) = retirement {
        retirement.retire().unwrap();
    }
    let alias = table.identity_domain().mint_ref([7, 0, 0]).unwrap();
    let mut recipe = ResidentSignalPublicationRecipe::alias_message(
        alias,
        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
        OwnedTermCohort::new(vec![owned]).unwrap(),
        ResidentStagedSeqTrace::Reset,
        false,
    )
    .unwrap();
    recipe.set_selected_alias_fragment_mode(InboxMessageDataMode::OnHeap);
    let mut inbox = Inbox::new();
    let mut destination = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
    let prepared = inbox
        .prepare_resident_signal_publication(nil_word(), recipe)
        .unwrap();
    let prepared = inbox
        .prevalidate_resident_signal_publication(prepared)
        .unwrap();
    let failed = destination.with_term_scope(|mut scope| {
        prepared.install_for_scheduler_terminal_with_fragment_slot(
            &mut scope,
            lease,
            atoms.as_ref(),
            |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            || Err(dreamvm_term::RegionSetTermBuildRejection::Allocation),
        )
    });
    let Err(ResidentInboxPublicationInstallFailure::RetrySignal { recipe, .. }) = failed else {
        panic!("a refused Fragment slot retains the original alias source");
    };
    assert_eq!(
        recipe.accepted_placement,
        Some(SelectedMessagePlacement::OnHeapFragment)
    );
    assert_eq!(inbox.signal_len(), 0);
    let prepared = inbox
        .prepare_resident_signal_publication(nil_word(), recipe)
        .unwrap();
    let prepared = inbox
        .prevalidate_resident_signal_publication(prepared)
        .unwrap();
    let committed = destination
        .with_term_scope(|mut scope| {
            prepared.install_for_scheduler_terminal_with_fragment_slot(
                &mut scope,
                lease,
                atoms.as_ref(),
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                || {
                    inbox
                        .try_reserve_next_matched_fragment_slot_with_pending(0)
                        .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
                },
            )
        })
        .unwrap_or_else(|_| panic!("the retained alias imports on retry"));
    inbox
        .prepare_scheduler_resident_inbox_postcommit(committed)
        .publish();
    let Some(Signal::AliasMsg { message_data, .. }) = inbox.next_signal(false) else {
        panic!("the original alias signal reaches its ordered position");
    };
    assert_eq!(message_data.data_mode, InboxMessageDataMode::OnHeap);
    assert!(message_data.fragment_words > 0);
    assert!(message_data.fragment_span.is_some());
}

fn live_persistent_literal_signal_source(
    table: &crate::ProcessTable,
) -> (
    dreamvm_term::ResidentPersistentTermStoreVersion,
    dreamvm_term::ResidentLiteralArea,
    crate::RuntimeLiteralPublisherGuard,
) {
    use dreamvm_term::{
        PreparedTermBuildPlan, ResidentPersistentTermStoreVersion, TermBuildRootMap,
    };

    let lease = table.term_domain_lease();
    let mut source_heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease)
        .expect("the source heap uses the table's term domain");
    let mut detach_retirement = None;
    let detached_value = source_heap.with_term_scope(|mut scope| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let field = builder.small(7)?;
            let value = builder.tuple(&[field])?;
            builder.select_result(value)
        })
        .expect("the tuple fixture is a valid resident build");
        let root_map = TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
            .expect("the tuple fixture has no imported roots");
        let mut root = scope.nil();
        scope
            .prepare_term_build(
                lease,
                plan,
                root_map,
                |atom: erly_symbols::Atom| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                    unreachable!("the literal-area fixture has no atoms: {atom}")
                },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .expect("the tuple fixture has no inventory roots")
            .build()
            .expect("the tuple fixture commits")
            .into_parts()
            .0
            .publish_into(&mut root);
        scope.detach_owned_term(lease, root, &mut detach_retirement)
    });
    if let Some(cancellation) = detach_retirement {
        cancellation
            .retire()
            .expect("tuple fixture detach cancellation retires");
    }
    let value = detached_value
        .result
        .expect("the tuple fixture detaches into one owned source");

    let mutation = ResidentPersistentTermStoreVersion::new(lease.fragment_publication_domain())
        .put(
            dreamvm_term::OwnedTerm::portable_small(1).expect("the key is a portable small"),
            value,
        )
        .expect("one Fragment-backed value creates an immutable Store version");
    let area = mutation
        .candidate_literal_area()
        .expect("the Fragment-backed value receives a literal area")
        .clone();
    let version = mutation
        .into_version()
        .expect("the Store mutation changes the empty version");

    let queue = crate::RuntimeLiteralReleaseQueue::new();
    let mut publisher = queue
        .reserve_publisher(
            area.clone(),
            crate::RuntimeLiteralReleaseKind::PersistentTerm,
        )
        .expect("the release queue reserves this area's publisher");
    publisher.publish();
    (version, area, publisher)
}

#[allow(
    clippy::result_large_err,
    reason = "the test exercises the production retry carrier that retains the move-only source"
)]
#[test]
fn borrowed_literal_signal_claims_survive_close_until_each_inbox_append() {
    use dreamvm_term::{OwnedTerm, OwnedTermCohort};

    let atoms = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
    let table = crate::ProcessTable::new(std::sync::Arc::clone(&atoms));
    let lease = table.term_domain_lease();
    let (version, area, _publisher) = live_persistent_literal_signal_source(&table);
    let from = table
        .identity_domain()
        .mint_pid(41, 0)
        .expect("one fixture source pid");
    let borrow = || {
        version
            .lookup(OwnedTerm::portable_small(1).expect("the key is a portable small"))
            .expect("the fixture key resolves")
            .expect("the fixture binding has a value")
    };
    let abnormal = ResidentSignalPublicationRecipe::abnormal_exit(
        from.clone(),
        OwnedTermCohort::new(vec![borrow()]).expect("one borrowed reason forms a cohort"),
        None,
        true,
        false,
        false,
    )
    .expect("an abnormal exit retains exactly its borrowed reason");
    let down = ResidentSignalPublicationRecipe::down(
        table
            .identity_domain()
            .mint_ref([42, 0, 0])
            .expect("one fixture monitor ref"),
        MonitorObject::Pid(from.clone()),
        OwnedTermCohort::new(vec![borrow()]).expect("one borrowed DOWN reason forms a cohort"),
    )
    .expect("a DOWN signal retains exactly its borrowed reason");
    let selected_link =
        ResidentSignalPublicationRecipe::selected_link_failure(from, vec![borrow()])
            .expect("one selected link failure retains its borrowed reason");
    let mut replaced_traced_exit = ResidentSignalPublicationRecipe::abnormal_exit(
        table
            .identity_domain()
            .mint_pid(43, 0)
            .expect("one fixture traced source pid"),
        OwnedTermCohort::new(vec![borrow(), borrow()])
            .expect("the original reason and trace label share the literal source"),
        Some(trace_metadata()),
        true,
        false,
        false,
    )
    .expect("a traced abnormal exit retains reason then label");
    replaced_traced_exit.replace_selected_owner_exit_reason(
        OwnedTermCohort::new(vec![borrow()]).expect("the replacement reason shares the source"),
    );

    let mut inboxes = Vec::new();
    let mut heaps = Vec::new();
    let mut postcommits = Vec::new();
    for recipe in [abnormal, down, selected_link, replaced_traced_exit] {
        let mut inbox = Inbox::new();
        let prepared = inbox
            .prepare_resident_signal_publication(nil_word(), recipe)
            .expect("the original signal reserves its exact Inbox lane");
        let prevalidated = inbox
            .prevalidate_resident_signal_publication(prepared)
            .expect("the exact signal credit prevalidates");
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease)
            .expect("the destination heap uses the source VM domain");
        let postcommit = heap
            .with_term_scope(|mut scope| {
                prevalidated.install_for_scheduler_terminal(
                    &mut scope,
                    lease,
                    atoms.as_ref(),
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
            })
            .unwrap_or_else(|_| panic!("the exact prevalidated signal imports and commits"));
        postcommits.push(postcommit);
        inboxes.push(inbox);
        heaps.push(heap);
    }

    assert_eq!(area.outstanding_admissions(), 4);
    area.close_admission();
    assert!(area.is_retiring());
    for (index, (inbox, postcommit)) in inboxes.iter_mut().zip(postcommits).enumerate() {
        let result = inbox
            .prepare_scheduler_resident_inbox_postcommit(postcommit)
            .publish();
        assert_eq!(result, (false, 0));
        assert_eq!(inbox.signal_len(), 1);
        let mut signal_roots = 0;
        inbox.resident_signal_root_counts(|_| signal_roots += 1);
        assert_eq!(signal_roots, if index == 3 { 2 } else { 1 });
        assert_eq!(area.outstanding_admissions(), 3 - index);
    }
    drop(inboxes);
    drop(heaps);
}

fn scalar_postcommit(inbox: &mut Inbox) -> SchedulerResidentInboxPostcommitPublication {
    let prepared = inbox
        .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
        .expect("reserve one scalar signal");
    let PrevalidatedResidentSignalPublication {
        mut credit,
        roots,
        target,
        _thread_bound: _,
    } = inbox
        .prevalidate_resident_signal_publication(prepared)
        .expect("the exact unchanged inbox prevalidates");
    assert!(roots.is_none());
    assert_eq!(target.root_count(), 0);
    let signal = target.install([nil_word(); 2]);
    credit.reservation.arm_postcommit();
    SchedulerResidentInboxPostcommitPublication {
        kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
        retirement_incident: false,
        _thread_bound: std::marker::PhantomData,
    }
}

fn message_postcommit(
    inbox: &mut Inbox,
    value: i64,
    priority: bool,
) -> SchedulerResidentInboxPostcommitPublication {
    let reservation = inbox
        .publication_identity
        .reserve()
        .expect("reserve one message epoch");
    let destination = if priority {
        &mut inbox.priority_messages
    } else {
        &mut inbox.entries
    };
    destination
        .try_reserve(1)
        .expect("reserve the exact message lane");
    let snapshot = inbox.publication_snapshot();
    let mut reservation = reservation.seal(snapshot);
    reservation.arm_postcommit();
    let after_counts = inbox
        .message_counts
        .checked_add(1, 1)
        .expect("fixture count")
        .0;
    let final_state = snapshot
        .after_message(priority, after_counts)
        .expect("fixture final state");
    let priority_marker_scan = priority.then(|| inbox.prepare_priority_message_marker_scan());
    SchedulerResidentInboxPostcommitPublication {
        kind: SchedulerResidentInboxPostcommitKind::Message {
            credit: ResidentInboxPublicationCredit {
                reservation,
                after_counts,
                final_state,
                data_mode: InboxMessageDataMode::OnHeap,
                accepted_placement: None,
                priority_marker_scan,
                literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
            },
            entry: InboxEntry::Message {
                term: dreamvm_term::execution_word_proof()
                    .small(value)
                    .expect("fixture small"),
                token: ResidentInboxMsgToken::Nil,
                publication_epoch: None,
                source_signal_epoch: None,
                data_mode: InboxMessageDataMode::OnHeap,
                fragment_words: 0,
                fragment_span: None,
            },
            priority,
            from: None,
            event_generation: None,
            same_owner_arrival: None,
        },
        retirement_incident: false,
        _thread_bound: std::marker::PhantomData,
    }
}

fn monitor_ref(domain: &dreamvm_term::VmIdentityDomain, value: u32) -> Ref {
    domain
        .mint_ref([value, 0, 0])
        .expect("fixture reference belongs to the domain")
}

fn publish_reserved_message(inbox: &mut Inbox, value: i64, priority: bool) {
    publish_reserved_message_with_mode(inbox, value, priority, InboxMessageDataMode::OnHeap);
}

fn publish_reserved_message_with_mode(
    inbox: &mut Inbox,
    value: i64,
    priority: bool,
    data_mode: InboxMessageDataMode,
) {
    let reservation = inbox
        .reserve_message_insertion_with_mode(
            InboxMessageTokenPurpose::Preserve,
            priority,
            1,
            data_mode,
        )
        .expect("the fixture reserves one ordinary message");
    inbox.publish_reserved_messages(
        reservation,
        vec![
            dreamvm_term::execution_word_proof()
                .small(value)
                .expect("fixture small"),
        ]
        .into_boxed_slice(),
    );
}

#[test]
fn conversion_candidate_walks_each_frozen_lane_and_keeps_committed_modes() {
    let mut inbox = Inbox::new();
    publish_reserved_message_with_mode(&mut inbox, 10, false, InboxMessageDataMode::OnHeap);
    publish_reserved_message_with_mode(&mut inbox, 20, true, InboxMessageDataMode::OffHeap);
    publish_reserved_message_with_mode(&mut inbox, 30, false, InboxMessageDataMode::OnHeap);

    let frontier = inbox.literal_release_message_frontier();
    let mut cursors = [None; 3];
    let first = inbox
        .next_message_queue_conversion_candidate(frontier, cursors)
        .expect("the frozen priority lane is selected first");
    assert_eq!(
        first.lane,
        dreamvm_term::RegionSetLiteralMessageLane::Priority
    );
    assert_eq!(first.data_mode, InboxMessageDataMode::OffHeap);
    cursors[1] = Some(first.ordinal);

    let second = inbox
        .next_message_queue_conversion_candidate(frontier, cursors)
        .expect("the first ordinary row follows the completed priority lane");
    assert_eq!(
        second.lane,
        dreamvm_term::RegionSetLiteralMessageLane::Ordinary
    );
    assert_eq!(second.data_mode, InboxMessageDataMode::OnHeap);
    cursors[2] = Some(second.ordinal);

    let third = inbox
        .next_message_queue_conversion_candidate(frontier, cursors)
        .expect("the second ordinary row remains in the same frozen prefix");
    assert_eq!(
        third.lane,
        dreamvm_term::RegionSetLiteralMessageLane::Ordinary
    );
    assert!(third.ordinal.sequence() > second.ordinal.sequence());
    assert_eq!(third.data_mode, InboxMessageDataMode::OnHeap);
    cursors[2] = Some(third.ordinal);
    assert_eq!(
        inbox.next_message_queue_conversion_candidate(frontier, cursors),
        None,
        "all three original lane cursors have reached their frozen frontiers"
    );
}

#[test]
fn conversion_waits_for_an_accepted_same_owner_slot_to_install() {
    let mut inbox = Inbox::new();
    let (_locator, batch) = inbox
        .prepare_same_owner_arrival(
            dreamvm_term::execution_word_proof().nil(),
            false,
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
            InboxMessageDataMode::OnHeap,
        )
        .expect("the accepted same-owner arrival retains its original root slot");
    let frontier = inbox.literal_release_message_frontier();
    let candidate = inbox
        .next_message_queue_conversion_candidate(frontier, [None; 3])
        .expect("the reserved source remains inside the original prefix");
    assert_eq!(
        candidate.lane,
        dreamvm_term::RegionSetLiteralMessageLane::SameOwner
    );
    assert!(!candidate.installed);
    assert_eq!(
        candidate.ordinal.sequence(),
        frontier[0].unwrap().sequence()
    );
    assert_ne!(candidate.ordinal.sequence(), 0);
    drop(batch);
}

fn publish_monitor_down(
    inbox: &mut Inbox,
    monitor_ref: Ref,
    value: i64,
    priority: bool,
    traced: bool,
) {
    let token = if traced {
        InboxMessageTokenPurpose::Install(ResidentSeqTraceMetadata::new_unadmitted(
            1, 2, false, false, false, false, false, false, None,
        ))
    } else {
        InboxMessageTokenPurpose::Preserve
    };
    let root_count = if traced { 2 } else { 1 };
    let reservation = inbox
        .reserve_monitor_down_message_insertion(monitor_ref, token, priority, root_count)
        .expect("the fixture reserves one monitor DOWN");
    let proof = dreamvm_term::execution_word_proof();
    let mut roots = Vec::with_capacity(root_count);
    roots.push(proof.small(value).expect("fixture small"));
    if traced {
        roots.push(proof.small(value + 100).expect("fixture trace label"));
    }
    inbox.publish_reserved_messages(reservation, roots.into_boxed_slice());
}

#[test]
fn selected_mailbox_await_scan_is_independent_and_priority_first() {
    let proof = dreamvm_term::execution_word_proof();
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    publish_reserved_message(&mut inbox, 20, false);
    publish_reserved_message(&mut inbox, 5, true);
    inbox.save_ptr = inbox.entries.len();
    inbox.priority_save_ptr = inbox.priority_messages.len();
    let ordinary_save = inbox.save_ptr;

    let mut cursor = inbox
        .resident_mailbox_await_cursor()
        .expect("checked cursor generation");
    let priority = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("priority candidate")
        .expect("priority message exists");
    let observed = inbox
        .with_resident_mailbox_await_candidate_words(&priority, |message, _| message)
        .expect("priority candidate remains exact");
    assert_eq!(observed, proof.small(5).expect("fixture small"));
    assert_eq!(inbox.save_ptr, ordinary_save);
    assert_eq!(inbox.priority_save_ptr, 1);

    inbox
        .advance_resident_mailbox_await_candidate(&mut cursor, &priority)
        .expect("advance independent cursor");
    let ordinary = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("ordinary candidate")
        .expect("ordinary message exists");
    let observed = inbox
        .with_resident_mailbox_await_candidate_words(&ordinary, |message, _| message)
        .expect("ordinary candidate remains exact");
    assert_eq!(observed, proof.small(10).expect("fixture small"));
    assert_eq!(inbox.save_ptr, ordinary_save);
    assert_eq!(inbox.priority_save_ptr, 1);
}

#[test]
fn selected_mailbox_await_claim_and_commit_shift_but_never_reset_save_ptrs() {
    let proof = dreamvm_term::execution_word_proof();
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    publish_reserved_message(&mut inbox, 20, false);
    publish_reserved_message(&mut inbox, 30, false);
    publish_reserved_message(&mut inbox, 5, true);
    inbox.save_ptr = 2;
    inbox.priority_save_ptr = 1;

    let mut cursor = inbox
        .resident_mailbox_await_cursor()
        .expect("checked cursor generation");
    let priority = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("priority candidate")
        .expect("priority message exists");
    inbox
        .advance_resident_mailbox_await_candidate(&mut cursor, &priority)
        .expect("skip unmatched priority");
    let first = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("first ordinary candidate")
        .expect("ordinary message exists");
    inbox
        .advance_resident_mailbox_await_candidate(&mut cursor, &first)
        .expect("skip first ordinary");
    let matched = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("matched ordinary candidate")
        .expect("second ordinary message exists");
    let message = inbox
        .claim_resident_mailbox_await_candidate(&matched)
        .expect("claim matched message");
    assert_eq!(message, proof.small(20).expect("fixture small"));
    assert_eq!(inbox.save_ptr, 2, "claim does not change bytecode cursor");
    assert_eq!(inbox.priority_save_ptr, 1);

    assert!(matches!(
        inbox.commit_resident_mailbox_await_candidate(matched),
        ResidentInboxMsgToken::Undefined
    ));
    assert_eq!(
        inbox.save_ptr, 1,
        "ordinary cursor stays on the same logical third message"
    );
    assert_eq!(
        inbox.priority_save_ptr, 1,
        "an ordinary removal cannot reset the priority cursor"
    );
    let Some(InboxEntry::Message { term, .. }) = inbox.entries.get(1) else {
        panic!("the third message remains at the shifted save pointer")
    };
    assert_eq!(*term, proof.small(30).expect("fixture small"));
}

#[test]
fn selected_mailbox_await_priority_removal_shifts_only_the_priority_cursor() {
    let proof = dreamvm_term::execution_word_proof();
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    publish_reserved_message(&mut inbox, 20, false);
    publish_reserved_message(&mut inbox, 5, true);
    publish_reserved_message(&mut inbox, 6, true);
    inbox.save_ptr = 1;
    inbox.priority_save_ptr = 2;

    let mut cursor = inbox
        .resident_mailbox_await_cursor()
        .expect("checked cursor generation");
    let matched = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("priority candidate")
        .expect("priority message exists");
    let message = inbox
        .claim_resident_mailbox_await_candidate(&matched)
        .expect("claim priority message");
    assert_eq!(message, proof.small(5).expect("fixture small"));
    assert!(matches!(
        inbox.commit_resident_mailbox_await_candidate(matched),
        ResidentInboxMsgToken::Undefined
    ));

    assert_eq!(inbox.priority_save_ptr, 1);
    assert_eq!(
        inbox.save_ptr, 1,
        "a priority removal cannot disturb the ordinary bytecode cursor"
    );
    let Some(InboxEntry::Message { term, .. }) = inbox.priority_messages.front() else {
        panic!("the second priority message remains at the shifted cursor")
    };
    assert_eq!(*term, proof.small(6).expect("fixture small"));
}

#[test]
fn selected_mailbox_await_cursor_restarts_after_unrelated_removal() {
    let proof = dreamvm_term::execution_word_proof();
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    publish_reserved_message(&mut inbox, 20, false);
    let mut cursor = inbox
        .resident_mailbox_await_cursor()
        .expect("checked cursor generation");
    let first = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("first candidate")
        .expect("first message exists");
    inbox
        .advance_resident_mailbox_await_candidate(&mut cursor, &first)
        .expect("advance independent cursor");
    let _ = inbox.remove_entry(0);

    let restarted = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("cursor generation refreshes")
        .expect("remaining message is rescanned");
    let observed = inbox
        .with_resident_mailbox_await_candidate_words(&restarted, |message, _| message)
        .expect("restarted candidate remains exact");
    assert_eq!(observed, proof.small(20).expect("fixture small"));
}

#[test]
fn selected_monitor_down_carrier_keeps_one_cold_pointer() {
    assert_eq!(
        std::mem::size_of::<ResidentMonitorDownMessageBox>(),
        std::mem::size_of::<usize>()
    );
}

#[test]
fn selected_monitor_down_removal_preserves_wrong_ref_and_reconciles_ordinary_lane() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let target = monitor_ref(&domain, 41);
    let wrong = monitor_ref(&domain, 42);
    let from = domain.mint_pid(7, 0).expect("fixture pid");
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    publish_monitor_down(&mut inbox, target.clone(), 20, false, true);
    inbox.push_signal(Signal::link(from));
    publish_reserved_message(&mut inbox, 30, false);
    inbox.signal_floor = 2;
    inbox.save_ptr = inbox.entries.len();
    inbox.priority_save_ptr = inbox.priority_messages.len();

    assert!(inbox.has_delivered_monitor_down(&target));
    let before = inbox.publication_snapshot();
    assert!(!inbox.remove_delivered_monitor_down(&wrong));
    assert_eq!(inbox.publication_snapshot(), before);
    assert_eq!(inbox.resident_root_counts(), (3, 1));
    assert_eq!(inbox.signal_floor, 2);

    assert!(inbox.remove_delivered_monitor_down(&target));
    assert!(!inbox.has_delivered_monitor_down(&target));
    assert_eq!(inbox.resident_root_counts(), (2, 0));
    assert_eq!(inbox.signal_floor, 1);
    assert_eq!(inbox.removals, before.removals.wrapping_add(1));
    assert_eq!(inbox.save_ptr, 0);
    assert_eq!(inbox.priority_save_ptr, 0);

    let proof = dreamvm_term::execution_word_proof();
    let mut payloads = Vec::new();
    let authority = inbox.visit_roots_mut(|role, word| {
        if role == InboxRootKind::Message {
            payloads.push(*word);
        }
    });
    authority.retain();
    assert_eq!(
        payloads,
        [10, 30].map(|value| proof.small(value).expect("fixture small"))
    );
}

#[test]
fn stale_seq_event_publication_releases_seat_without_queue_or_count_changes() {
    let service = crate::SeqTraceResetGeneration::new();
    let mut inbox = Inbox::new();
    let mut publication = message_postcommit(&mut inbox, 17, false);
    let before = inbox.publication_snapshot();
    let SchedulerResidentInboxPostcommitKind::Message {
        event_generation, ..
    } = &mut publication.kind
    else {
        unreachable!("the fixture prepares a message publication")
    };
    *event_generation = Some(service.stamp());
    service.advance().expect("one checked reset advances");
    inbox
        .prepare_scheduler_resident_inbox_postcommit(publication)
        .publish();
    assert_eq!(inbox.publication_snapshot(), before);
    assert_eq!(inbox.resident_root_counts(), (0, 0));
    let fresh = message_postcommit(&mut inbox, 23, false);
    inbox
        .prepare_scheduler_resident_inbox_postcommit(fresh)
        .publish();
    assert_eq!(inbox.resident_root_counts(), (1, 0));
}

#[test]
fn selected_seq_trace_stamp_rejects_another_vm_at_the_same_generation() {
    let source = crate::SeqTraceResetGeneration::new();
    let destination = crate::SeqTraceResetGeneration::new();
    let mut metadata = trace_metadata();
    metadata.admit_destination(&source);
    assert!(metadata.is_current());
    metadata.admit_destination(&destination);
    assert!(!metadata.is_current());
    destination.advance().expect("the destination can advance");
    assert!(!metadata.is_current());
}

#[test]
fn selected_seq_trace_stale_scrub_preserves_fresh_token_and_label_roots() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let service = crate::SeqTraceResetGeneration::new();
    let old_ref = monitor_ref(&domain, 73);
    let fresh_ref = monitor_ref(&domain, 74);
    let mut inbox = Inbox::new();
    inbox.bind_seq_trace_generation(service.clone());
    publish_monitor_down(&mut inbox, old_ref.clone(), 10, false, true);
    service.advance().expect("one checked reset advances");
    publish_monitor_down(&mut inbox, fresh_ref.clone(), 20, true, true);
    assert_eq!(inbox.resident_root_counts(), (2, 2));
    inbox.clear_stale_seq_trace_tokens();
    assert_eq!(inbox.resident_root_counts(), (2, 1));
    assert!(inbox.has_delivered_monitor_down(&old_ref));
    assert!(inbox.has_delivered_monitor_down(&fresh_ref));
    let mut labels = Vec::new();
    inbox
        .visit_roots_mut(|kind, word| {
            if kind == InboxRootKind::SeqTraceLabel {
                labels.push(*word);
            }
        })
        .retain();
    assert_eq!(
        labels,
        vec![
            dreamvm_term::execution_word_proof()
                .small(120)
                .expect("fresh label")
        ]
    );
    inbox.clear_stale_seq_trace_tokens();
    assert_eq!(inbox.resident_root_counts(), (2, 1));
}

#[test]
fn selected_seq_trace_reset_preserves_monitor_down_and_exact_message_roots() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let priority_ref = monitor_ref(&domain, 71);
    let ordinary_ref = monitor_ref(&domain, 72);
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    publish_monitor_down(&mut inbox, priority_ref.clone(), 1, true, true);
    publish_monitor_down(&mut inbox, ordinary_ref.clone(), 2, false, true);
    inbox.save_ptr = inbox.entries.len();
    inbox.priority_save_ptr = inbox.priority_messages.len();
    assert_eq!(inbox.resident_root_counts(), (3, 2));

    inbox.clear_message_tokens();
    assert_eq!(inbox.resident_root_counts(), (3, 0));
    assert_eq!(inbox.save_ptr, 2);
    assert_eq!(inbox.priority_save_ptr, 1);
    let mut roots = 0;
    inbox
        .visit_roots_mut(|kind, _| {
            assert_eq!(kind, InboxRootKind::Message);
            roots += 1;
        })
        .retain();
    assert_eq!(roots, 3);
    assert!(inbox.remove_delivered_monitor_down(&priority_ref));
    assert!(inbox.remove_delivered_monitor_down(&ordinary_ref));
    assert_eq!(inbox.resident_root_counts(), (1, 0));
    inbox.clear_message_tokens();
    assert_eq!(inbox.resident_root_counts(), (1, 0));
}

#[test]
fn selected_monitor_down_removal_is_priority_first_and_root_exact() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let target = monitor_ref(&domain, 51);
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    publish_monitor_down(&mut inbox, target.clone(), 1, true, true);
    publish_reserved_message(&mut inbox, 2, true);
    inbox.save_ptr = inbox.entries.len();
    inbox.priority_save_ptr = inbox.priority_messages.len();

    assert_eq!(inbox.resident_root_counts(), (3, 1));
    assert!(inbox.remove_delivered_monitor_down(&target));
    assert_eq!(inbox.priority_messages.len(), 1);
    assert_eq!(inbox.entries.len(), 1);
    assert_eq!(inbox.resident_root_counts(), (2, 0));
    assert_eq!(inbox.save_ptr, 0);
    assert_eq!(inbox.priority_save_ptr, 0);
    assert_eq!(inbox.removals, 1);

    let proof = dreamvm_term::execution_word_proof();
    let mut payloads = Vec::new();
    let authority = inbox.visit_roots_mut(|role, word| {
        if role == InboxRootKind::Message {
            payloads.push(*word);
        }
    });
    authority.retain();
    assert_eq!(
        payloads,
        [2, 10].map(|value| proof.small(value).expect("fixture small"))
    );
}

#[test]
fn selected_monitor_down_reservation_rejection_preserves_inbox() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let target = monitor_ref(&domain, 61);
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    inbox.save_ptr = inbox.entries.len();
    let before = inbox.publication_snapshot();

    let rejection = inbox.reserve_monitor_down_message_insertion(
        target,
        InboxMessageTokenPurpose::Preserve,
        false,
        2,
    );
    assert!(matches!(
        rejection,
        Err(InboxMessageInsertionReservationRejection::RootArity)
    ));
    assert_eq!(inbox.publication_snapshot(), before);
    assert_eq!(inbox.resident_root_counts(), (1, 0));
}

#[test]
fn empty_resident_inbox_has_no_hidden_root_or_staging_authority() {
    let mut inbox = Inbox::new();
    assert_eq!(inbox.resident_root_counts(), (0, 0));
    let mut signal_roles = Vec::new();
    inbox.resident_signal_root_counts(|role| signal_roles.push(role));
    assert!(signal_roles.is_empty());
    let mut roles = Vec::new();
    let authority = inbox.visit_roots_mut(|role, _slot| roles.push(role));
    authority.retain();
    assert!(roles.is_empty());
}

#[test]
fn selected_priority_lane_is_fifo_and_precedes_ordinary_roots() {
    let mut inbox = Inbox::new();
    for (value, priority) in [(10, false), (1, true), (2, true), (20, false)] {
        let publication = message_postcommit(&mut inbox, value, priority);
        let (retirement_incident, marker_count_units) = inbox
            .prepare_scheduler_resident_inbox_postcommit(publication)
            .publish();
        assert!(!retirement_incident);
        assert_eq!(marker_count_units, if priority { 1 } else { 0 });
    }

    let mut visited = Vec::new();
    inbox.visit_roots_mut(|role, word| {
        if role == InboxRootKind::Message {
            visited.push(*word);
        }
    });
    let proof = dreamvm_term::execution_word_proof();
    assert_eq!(
        visited,
        [1, 2, 10, 20].map(|value| proof.small(value).expect("fixture small"))
    );
    assert_eq!(inbox.priority_messages.len(), 2);
    assert_eq!(inbox.entries.len(), 2);
}

#[test]
fn mixed_signal_mutations_preserve_count_and_signal_free_prefix() {
    let reconcile = |inbox: &Inbox| {
        assert_eq!(inbox.signal_count, inbox.scan_signal_len());
        assert!(inbox.signal_floor <= inbox.entries.len());
        assert!(inbox.any_signal_floor.get() <= inbox.entries.len());
        assert!(
            inbox
                .entries
                .iter()
                .take(inbox.any_signal_floor.get())
                .all(|entry| matches!(entry, InboxEntry::Message { .. }))
        );
        let _ = inbox.next_deferred_message_signal();
        assert!(
            inbox
                .entries
                .iter()
                .take(inbox.signal_floor)
                .all(|entry| matches!(entry, InboxEntry::Message { .. }))
        );
        assert_eq!(inbox.signal_is_empty(), inbox.signal_count == 0);
        assert_eq!(inbox.signal_len(), inbox.scan_signal_len());
        let expected: Vec<_> = inbox
            .entries
            .iter()
            .filter_map(|entry| match entry {
                InboxEntry::Signal(signal) => Some(signal.as_ref()),
                InboxEntry::Message { .. } => None,
            })
            .collect();
        let observed: Vec<_> = inbox.signal_iter().collect();
        assert_eq!(observed.len(), expected.len());
        assert!(
            observed
                .iter()
                .zip(&expected)
                .all(|(left, right)| std::ptr::eq(*left, *right))
        );
        let mut expected_roles = Vec::new();
        for signal in expected {
            signal.execution_root_count(|role| {
                expected_roles.push(inbox_signal_root_kind(role));
            });
        }
        let mut observed_roles = Vec::new();
        inbox.resident_signal_root_counts(|role| observed_roles.push(role));
        assert_eq!(observed_roles, expected_roles);
    };
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    inbox.push_signal(Signal::DeferredMessage {
        id: 1,
        publication: None,
    });
    publish_reserved_message(&mut inbox, 20, false);
    inbox.push_signal(Signal::DeferredMessage {
        id: 2,
        publication: None,
    });
    publish_reserved_message(&mut inbox, 5, true);
    reconcile(&inbox);

    let (index, signal) = inbox.take_next_queued_signal(false).expect("first signal");
    assert_eq!(index, 1);
    assert!(matches!(
        signal,
        Signal::DeferredMessage {
            id: 1,
            publication: None
        }
    ));
    reconcile(&inbox);
    inbox.restore_signal_in_place(index, signal);
    reconcile(&inbox);

    assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
    assert_eq!(inbox.signal_floor, 0, "removal shifts the original floor");
    reconcile(&inbox);
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::DeferredMessage {
            id: 1,
            publication: None
        })
    ));
    reconcile(&inbox);

    let (index, id) = inbox
        .take_next_deferred_message_signal()
        .expect("second signal");
    assert_eq!((index, id), (1, 2));
    reconcile(&inbox);
    inbox.restore_signal_in_place(
        index,
        Signal::DeferredMessage {
            id,
            publication: None,
        },
    );
    reconcile(&inbox);
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::DeferredMessage {
            id: 2,
            publication: None
        })
    ));
    reconcile(&inbox);
    publish_reserved_message(&mut inbox, 30, false);
    inbox.push_signal(Signal::DeferredMessage {
        id: 3,
        publication: None,
    });
    reconcile(&inbox);
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::DeferredMessage {
            id: 3,
            publication: None
        })
    ));
    reconcile(&inbox);
    assert!(inbox.next_signal(false).is_none());
    reconcile(&inbox);
    assert_eq!(
        inbox.message_len(),
        3,
        "signal mutation preserves both message lanes"
    );
}

#[test]
fn signal_iterator_keeps_root_census_and_kill_order_after_a_cold_prefix() {
    for prefix in [0, 1, 1024] {
        let mut inbox = Inbox::new();
        for value in 0..prefix {
            publish_reserved_message(&mut inbox, value, false);
        }
        assert_eq!(inbox.signal_iter().count(), 0);
        assert!(!inbox.has_high_priority_signal());
        assert!(!inbox.has_pending_direct_kill());
        assert!(!inbox.has_system_task_signal());
        let mut roles = Vec::new();
        inbox.resident_signal_root_counts(|role| roles.push(role));
        assert!(roles.is_empty());

        let domain = dreamvm_term::VmIdentityDomain::new();
        let requester = domain.mint_pid(43, 0).expect("requester fixture pid");
        let request_id = dreamvm_term::execution_word_proof().small(71).unwrap();
        inbox.push_signal(Signal::SystemTask {
            request_id: crate::signal_queue::ResidentSignalRoot::unpublished(request_id),
            requester: requester.clone(),
            kind: SystemTaskKind::GarbageCollect {
                mode: crate::GcRequest::Major,
            },
        });
        // The sole rooted signal may be withdrawn while only ordinary
        // messages remain. Its root returns with the same restored source.
        let (index, signal) = inbox.take_next_queued_signal(false).unwrap();
        assert_eq!(inbox.signal_len(), 0);
        assert_eq!(inbox.signal_iter().count(), 0);
        inbox.resident_signal_root_counts(|role| roles.push(role));
        assert!(roles.is_empty());
        let mut signal_roots = 0;
        inbox
            .visit_roots_mut(|role, _| {
                signal_roots += usize::from(role != InboxRootKind::Message);
            })
            .retain();
        assert_eq!(signal_roots, 0);
        inbox.restore_signal_in_place(index, signal);
        inbox.resident_signal_root_counts(|role| roles.push(role));
        assert_eq!(roles, [InboxRootKind::SignalSystemTaskRequestId]);
        roles.clear();

        publish_reserved_message(&mut inbox, 2000, false);
        inbox.push_signal(Signal::Exit {
            from: requester,
            origin: ResidentSignalExitOrigin::LocalSource,
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
        assert!(
            !inbox.has_high_priority_signal(),
            "kill cannot pass the earlier request"
        );
        assert!(inbox.has_pending_direct_kill());
        assert!(inbox.has_system_task_signal());
        inbox.resident_signal_root_counts(|role| roles.push(role));
        assert_eq!(roles, [InboxRootKind::SignalSystemTaskRequestId]);
        let mut visited = Vec::new();
        inbox
            .visit_roots_mut(|role, word| {
                if role == InboxRootKind::SignalSystemTaskRequestId {
                    visited.push(*word);
                }
            })
            .retain();
        assert_eq!(visited, [request_id]);

        let (index, signal) = inbox.take_next_queued_signal(false).unwrap();
        assert_eq!(index, prefix as usize);
        assert!(inbox.signal_floor > 0 || prefix == 0);
        assert!(!inbox.has_system_task_signal());
        assert!(inbox.has_high_priority_signal());
        inbox.restore_signal_in_place(index, signal);
        assert!(!inbox.has_high_priority_signal());
        assert!(inbox.has_system_task_signal());
        if prefix != 0 {
            assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
        }
        let (index, signal) = inbox.take_next_queued_signal(false).unwrap();
        assert!(matches!(signal, Signal::SystemTask { .. }));
        inbox.discard_signal_slot(index);
        assert!(inbox.has_high_priority_signal());
        assert!(matches!(
            inbox.next_signal(false),
            Some(Signal::Exit {
                reason: ExitReason::Kill,
                ..
            })
        ));
        assert_eq!(inbox.signal_iter().count(), 0);
        assert!(!inbox.has_pending_direct_kill());
        let mut roles = Vec::new();
        inbox.resident_signal_root_counts(|role| roles.push(role));
        assert!(roles.is_empty());
    }
}

#[test]
fn selected_signal_fold_terminals_preserve_prefix_indices_and_late_kill() {
    for prefix in [0, 1, 1024] {
        for priority in [false, true] {
            let domain = dreamvm_term::VmIdentityDomain::new();
            let from = domain.mint_pid(71, 0).expect("fixture pid");
            let exit = || Signal::Exit {
                from: from.clone(),
                origin: ResidentSignalExitOrigin::LocalSource,
                reason: ExitReason::Normal,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            };
            let mut inbox = Inbox::new();
            for value in 0..prefix {
                publish_reserved_message(&mut inbox, value as i64, false);
            }
            // Advance the existing floor through real signal removal,
            // rather than assigning a guessed floor in this fixture.
            inbox.push_signal(Signal::DeferredMessage {
                id: 71,
                publication: None,
            });
            assert!(matches!(
                inbox.next_signal(false),
                Some(Signal::DeferredMessage {
                    id: 71,
                    publication: None
                })
            ));
            assert_eq!(inbox.signal_floor, prefix);
            inbox.push_signal(exit());
            let generation = core::num::NonZeroU64::new(71).unwrap();
            let wrong = core::num::NonZeroU64::new(72).unwrap();
            let source = inbox
                .install_resident_signal_fold_placeholder(false, generation)
                .expect("the real exit becomes the exact marker");
            let before = inbox.publication_snapshot();
            assert!(
                inbox
                    .reserve_resident_signal_fold_publication(wrong, priority, 1, None)
                    .is_err()
            );
            assert!(!inbox.discard_resident_signal_fold_placeholder(wrong));
            let source = inbox
                .restore_resident_signal_fold_placeholder(wrong, source)
                .expect_err("a stale generation returns the same source");
            assert_eq!(inbox.publication_snapshot(), before);
            let reservation = inbox
                .reserve_resident_signal_fold_publication(generation, priority, 1, None)
                .expect("the physical marker reserves its conversion");
            assert_eq!(reservation.index, prefix);
            let reserved = inbox.publication_snapshot();
            inbox
                .cancel_resident_signal_fold_publication(reservation)
                .unwrap();
            assert_eq!(inbox.publication_snapshot(), reserved);
            inbox
                .restore_resident_signal_fold_placeholder(generation, source)
                .expect("cancellation restores the original exit");
            assert!(matches!(&inbox.entries[prefix], InboxEntry::Signal(signal)
                if matches!(signal.as_ref(), Signal::Exit { from: actual, reason: ExitReason::Normal, .. } if actual == &from)));

            let source = inbox
                .install_resident_signal_fold_placeholder(false, wrong)
                .unwrap();
            assert!(matches!(
                source,
                Signal::Exit {
                    reason: ExitReason::Normal,
                    ..
                }
            ));
            let reservation = inbox
                .reserve_resident_signal_fold_publication(wrong, priority, 1, None)
                .unwrap();
            let folded = dreamvm_term::execution_word_proof().small(2001).unwrap();
            inbox.publish_resident_signal_fold(
                reservation,
                folded,
                ResidentInboxMsgToken::Nil,
                None,
            );
            assert_eq!(inbox.signal_count, 0);
            assert_eq!(inbox.message_len(), prefix + 1);
            assert_eq!(inbox.resident_root_counts(), (prefix + 1, 0));
            let mut payloads = Vec::new();
            inbox
                .visit_roots_mut(|role, word| {
                    if role == InboxRootKind::Message {
                        payloads.push(*word);
                    }
                })
                .retain();
            let mut expected = (0..prefix)
                .map(|value| {
                    dreamvm_term::execution_word_proof()
                        .small(value as i64)
                        .unwrap()
                })
                .collect::<Vec<_>>();
            if priority {
                expected.insert(0, folded);
            } else {
                expected.push(folded);
            }
            assert_eq!(
                payloads, expected,
                "conversion retains both original lane orders"
            );

            inbox.push_signal(exit());
            let discarded = core::num::NonZeroU64::new(73).unwrap();
            let source = inbox
                .install_resident_signal_fold_placeholder(false, discarded)
                .unwrap();
            assert!(matches!(
                source,
                Signal::Exit {
                    reason: ExitReason::Normal,
                    ..
                }
            ));
            inbox.push_signal(Signal::Exit {
                from: from.clone(),
                origin: ResidentSignalExitOrigin::LocalSource,
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
            let floor = inbox.signal_floor;
            if prefix > 0 {
                assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
                assert_eq!(inbox.signal_floor, floor - 1);
            }
            assert!(inbox.has_pending_direct_kill());
            assert!(
                !inbox.has_high_priority_signal(),
                "the late kill cannot overtake the marker"
            );
            assert_eq!(
                inbox.next_resident_signal_fold_placeholder(false),
                Some(discarded)
            );
            inbox
                .restore_resident_signal_fold_placeholder(discarded, source)
                .expect("the same source restores after a below-floor removal");
            let restored = inbox
                .install_resident_signal_fold_placeholder(false, discarded)
                .unwrap();
            assert!(matches!(
                restored,
                Signal::Exit {
                    reason: ExitReason::Normal,
                    ..
                }
            ));
            assert!(inbox.discard_resident_signal_fold_placeholder(discarded));
            assert_eq!(inbox.signal_count, 1);
            assert!(matches!(
                inbox.next_signal(false),
                Some(Signal::Exit {
                    reason: ExitReason::Kill,
                    ..
                })
            ));
            assert_eq!(inbox.signal_count, inbox.scan_signal_len());
            assert!(
                inbox
                    .entries
                    .iter()
                    .take(inbox.signal_floor)
                    .all(|entry| matches!(entry, InboxEntry::Message { .. }))
            );
        }
    }
}

#[test]
fn signal_fold_reservation_discard_and_restore_preserve_nonzero_signal_floor() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let from = domain.mint_pid(88, 0).expect("fixture pid");
    let exit = || Signal::Exit {
        from: from.clone(),
        origin: ResidentSignalExitOrigin::LocalSource,
        reason: ExitReason::Normal,
        link_exit: false,
        normal_kills: false,
        trace_token: None,
        priority: false,
    };

    let mut inbox = Inbox::new();
    for value in 0..5 {
        publish_reserved_message(&mut inbox, value, false);
    }
    inbox.push_signal(Signal::DeferredMessage {
        id: 88,
        publication: None,
    });
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::DeferredMessage {
            id: 88,
            publication: None
        })
    ));
    assert_eq!(
        inbox.signal_floor, 5,
        "signal_floor must match message prefix"
    );

    inbox.push_signal(exit());
    let generation = core::num::NonZeroU64::new(88).unwrap();
    let source = inbox
        .install_resident_signal_fold_placeholder(false, generation)
        .expect("the real exit becomes the exact marker");
    assert_eq!(
        inbox.signal_floor, 5,
        "placeholder install must preserve signal_floor"
    );

    let reservation = inbox
        .reserve_resident_signal_fold_publication(generation, false, 1, None)
        .expect("reserving placeholder succeeds");
    assert_eq!(reservation.index, 5, "reservation index matches position");
    assert_eq!(
        inbox.signal_floor, 5,
        "reservation must preserve signal_floor"
    );

    inbox
        .cancel_resident_signal_fold_publication(reservation)
        .unwrap();
    assert_eq!(
        inbox.signal_floor, 5,
        "cancellation must preserve signal_floor"
    );
    inbox
        .restore_resident_signal_fold_placeholder(generation, source)
        .expect("restoring placeholder succeeds");
    assert_eq!(
        inbox.signal_floor, 5,
        "restoring placeholder must preserve signal_floor"
    );

    let _source = inbox
        .install_resident_signal_fold_placeholder(false, generation)
        .expect("reinstalling placeholder succeeds");
    assert_eq!(inbox.signal_floor, 5);
    assert!(inbox.discard_resident_signal_fold_placeholder(generation));
    assert_eq!(
        inbox.signal_floor, 5,
        "discarding placeholder must preserve signal_floor"
    );
}

#[test]
fn selected_signal_fold_priority_publication_preserves_exact_lane_order() {
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 10, false);
    let generation = core::num::NonZeroU64::new(1).expect("nonzero generation");
    inbox.push_signal(Signal::ResidentSignalFold { generation });
    publish_reserved_message(&mut inbox, 20, false);

    let reservation = inbox
        .reserve_resident_signal_fold_publication(generation, true, 1, None)
        .expect("the unchanged marker reserves one priority terminal");
    let folded = dreamvm_term::execution_word_proof()
        .small(99)
        .expect("fixture folded message");
    inbox.publish_resident_signal_fold(reservation, folded, ResidentInboxMsgToken::Nil, None);

    let mut payloads = Vec::new();
    let authority = inbox.visit_roots_mut(|role, word| {
        if role == InboxRootKind::Message {
            payloads.push(*word);
        }
    });
    authority.retain();
    let proof = dreamvm_term::execution_word_proof();
    assert_eq!(
        payloads,
        [99, 10, 20].map(|value| proof.small(value).expect("fixture small")),
        "one priority fold precedes existing ordinary FIFO without reordering it"
    );
    assert_eq!(inbox.signal_len(), 0);
    assert_eq!(inbox.resident_root_counts(), (3, 0));
}

#[test]
fn selected_signal_fold_refusal_keeps_the_marker_and_counters_unchanged() {
    let mut inbox = Inbox::new();
    let generation = core::num::NonZeroU64::new(7).expect("nonzero generation");
    inbox.push_signal(Signal::ResidentSignalFold { generation });
    let before = inbox.publication_snapshot();
    let reservation = inbox
        .reserve_resident_signal_fold_publication(generation, false, 1, None)
        .expect("one exact terminal reservation");
    inbox
        .cancel_resident_signal_fold_publication(reservation)
        .expect("the unchanged marker cancels its terminal");
    let after = inbox.publication_snapshot();
    assert_eq!(after.entries_len, before.entries_len);
    assert_eq!(after.priority_messages_len, before.priority_messages_len);
    assert_eq!(after.message_counts, before.message_counts);
    assert_eq!(after.signal_count, before.signal_count);
    assert_eq!(after.save_ptr, before.save_ptr);
    assert_eq!(after.priority_save_ptr, before.priority_save_ptr);
    assert_eq!(after.signal_floor, before.signal_floor);
    assert_eq!(after.removals, before.removals);
    assert_eq!(
        inbox.next_resident_signal_fold_placeholder(false),
        Some(generation)
    );
}

#[test]
fn selected_priority_arrival_does_not_rewind_the_ordinary_save_cursor() {
    let mut inbox = Inbox::new();
    let ordinary = message_postcommit(&mut inbox, 10, false);
    inbox
        .prepare_scheduler_resident_inbox_postcommit(ordinary)
        .publish();
    inbox.save_ptr = inbox.entries.len();
    inbox.priority_save_ptr = inbox.priority_messages.len();

    let priority = message_postcommit(&mut inbox, 1, true);
    inbox
        .prepare_scheduler_resident_inbox_postcommit(priority)
        .publish();
    assert_eq!(inbox.save_ptr, 1);
    assert_eq!(inbox.priority_save_ptr, 0);
    assert!(inbox.has_unscanned_message());
    inbox.advance_save();
    assert!(!inbox.has_unscanned_message());
}

fn poll_liveness(wait: &mut dreamvm_resources::ProcessLivenessWait) -> std::task::Poll<bool> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    std::future::Future::poll(std::pin::Pin::new(wait), &mut context)
}

#[test]
fn pending_liveness_reply_is_owner_work() {
    let mut inbox = Inbox::new();
    let (ack, _wait) = dreamvm_resources::ProcessLivenessAck::channel();
    inbox.push_signal(Signal::ProcessLivenessReply {
        fence: ack.into_reply_fence(),
    });
    assert!(inbox.has_pending_process_liveness_barrier());
}

#[test]
fn hard_load_reply_preserves_fatal_and_unrelated_fifo_and_receive_cursor() {
    let mut inbox = Inbox::new();
    let from = dreamvm_term::VmIdentityDomain::new()
        .mint_pid(7, 0)
        .unwrap();
    inbox.push_signal(Signal::Exit {
        from: from.clone(),
        origin: ResidentSignalExitOrigin::LocalSource,
        reason: ExitReason::Kill,
        link_exit: false,
        normal_kills: false,
        trace_token: None,
        priority: false,
    });
    inbox.push_signal(Signal::link(from.clone()));
    let (other_ack, mut other_wait) = dreamvm_resources::ProcessLivenessAck::channel();
    inbox.push_signal(Signal::ProcessLivenessReply {
        fence: other_ack.into_reply_fence(),
    });
    let (ack, mut wait) = dreamvm_resources::ProcessLivenessAck::channel();
    let mut fence = ack.into_reply_fence();
    fence.mark_alive();
    assert!(fence.matches_wait(&wait));
    assert!(!fence.matches_wait(&other_wait));
    inbox.push_signal(Signal::ProcessLivenessReply { fence });
    inbox.save_ptr = inbox.entries.len();
    let before_save = inbox.save_ptr;
    let before_signals = inbox.signal_count;
    let selected = inbox.take_hard_load_liveness_reply(&wait).unwrap();
    assert_eq!(inbox.save_ptr, before_save - 1);
    assert_eq!(inbox.signal_count, before_signals - 1);
    assert!(poll_liveness(&mut wait).is_pending());
    selected.complete();
    assert_eq!(poll_liveness(&mut wait), std::task::Poll::Ready(true));
    assert!(poll_liveness(&mut other_wait).is_pending());
    assert!(inbox.take_hard_load_liveness_reply(&wait).is_none());
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::Exit {
            reason: ExitReason::Kill,
            ..
        })
    ));
    assert!(
        matches!(inbox.next_signal(false), Some(Signal::Link { from: actual, .. }) if actual == from)
    );
    assert!(matches!(
        inbox.next_signal(false),
        Some(Signal::ProcessLivenessReply { .. })
    ));
}

#[test]
fn non_liveness_retirement_preserves_the_exact_staged_signal() {
    let from = dreamvm_term::VmIdentityDomain::new()
        .mint_pid(7, 0)
        .expect("fixture pid");
    let entry = StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(Signal::link(
        from.clone(),
    ))));

    let entry = match entry.retire_selected_process_liveness_request() {
        Ok(_) => panic!("a relationship signal is not a liveness request"),
        Err(entry) => entry,
    };
    let StagedEntry::Signal(signal) = entry else {
        panic!("rejected retirement returns the original signal entry")
    };
    assert!(matches!(
        signal.into_resident_signal(),
        ResidentStagedSignal::Identity(Signal::Link { from: actual, .. }) if actual == from
    ));
}

#[test]
fn resident_publication_credit_rejects_foreign_and_changed_inboxes() {
    let mut first = Inbox::new();
    let second = Inbox::new();
    let prepared = first
        .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
        .expect("the first inbox reserves one scalar signal");
    assert_eq!(
        second
            .prevalidate_resident_signal_publication(prepared)
            .expect_err("a safe inbox identity rejects a foreign destination"),
        ResidentInboxPublicationCreditRejection::ForeignInbox
    );
    assert_eq!(
        first
            .publication_identity
            .brand
            .active_epoch
            .load(Ordering::Acquire),
        0,
        "foreign prevalidation drops and cancels only its original credit"
    );

    let prepared = first
        .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
        .expect("the original inbox reserves a fresh epoch");
    first
        .publication_identity
        .brand
        .active_epoch
        .store(0, Ordering::Release);
    assert_eq!(
        first
            .prevalidate_resident_signal_publication(prepared)
            .expect_err("a retired epoch is stale even for the same inbox"),
        ResidentInboxPublicationCreditRejection::StaleEpoch
    );

    let prepared = first
        .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
        .expect("the original inbox may reserve again");
    first.removals = 1;
    assert_eq!(
        first
            .prevalidate_resident_signal_publication(prepared)
            .expect_err("the complete structural snapshot detects mutation"),
        ResidentInboxPublicationCreditRejection::StructureChanged
    );
}

#[test]
fn resident_publication_credit_rejects_an_inexact_final_state() {
    let mut inbox = Inbox::new();
    let mut prepared = inbox
        .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
        .expect("reserve one scalar signal");
    prepared.credit.final_state.signal_count = prepared
        .credit
        .final_state
        .signal_count
        .checked_add(1)
        .expect("fixture signal count");
    assert_eq!(
        inbox
            .prevalidate_resident_signal_publication(prepared)
            .expect_err("the final state must be the exact reserved transition"),
        ResidentInboxPublicationCreditRejection::StructureChanged
    );
    assert_eq!(
        inbox
            .publication_identity
            .brand
            .active_epoch
            .load(Ordering::Acquire),
        0,
        "rejected final state drops and cancels its reservation"
    );
}

#[test]
fn candidate_drop_cancels_only_its_matching_nonwrapping_epoch() {
    let mut inbox = Inbox::new();
    let first = inbox
        .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
        .expect("reserve the first epoch");
    let first_epoch = first.credit.reservation.epoch;
    drop(first);
    assert_eq!(
        inbox
            .publication_identity
            .brand
            .active_epoch
            .load(Ordering::Acquire),
        0
    );
    assert!(inbox.entries.is_empty());
    assert_eq!(inbox.message_counts.0, 0);
    assert_eq!(inbox.signal_count, 0);
    assert_eq!(
        (inbox.save_ptr, inbox.priority_save_ptr, inbox.signal_floor),
        (0, 0, 0)
    );

    let second = inbox
        .prepare_resident_signal_publication(nil_word(), scalar_signal_recipe())
        .expect("cancellation permits one later reservation");
    let second_epoch = second.credit.reservation.epoch;
    assert!(
        second_epoch > first_epoch,
        "cancelled epochs are never reused"
    );
    let stale = InboxPublicationReservation {
        brand: Arc::clone(&inbox.publication_identity.brand),
        epoch: first_epoch,
        rollback: None,
        cancel_on_drop: true,
    };
    drop(stale);
    assert_eq!(
        inbox
            .publication_identity
            .brand
            .active_epoch
            .load(Ordering::Acquire),
        second_epoch.get(),
        "a stale Drop cannot cancel the newer reservation"
    );
    drop(second);

    inbox
        .publication_identity
        .brand
        .issued_epoch
        .store(u64::MAX, Ordering::Release);
    assert_eq!(
        inbox
            .publication_identity
            .reserve()
            .expect_err("epochs do not wrap"),
        ResidentInboxPublicationReservationRejection::EpochExhausted
    );
}

#[test]
fn abandoning_a_postcommit_token_cannot_unwind_and_blocks_overtaking() {
    let mut inbox = Inbox::new();
    let committed = scalar_postcommit(&mut inbox);
    let abandoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(committed);
    }));
    assert!(
        abandoned.is_ok(),
        "postcommit abandonment cannot unwind after the heap commit"
    );
    assert!(matches!(
        inbox.prepare_resident_signal_publication(nil_word(), scalar_signal_recipe()),
        Err(ResidentSignalPublicationPreparationError::Reservation {
            rejection: ResidentInboxPublicationReservationRejection::Busy,
            ..
        })
    ));
}

#[test]
fn postcommit_publication_finishes_before_reporting_its_incident() {
    let mut inbox = Inbox::new();
    let mut committed = scalar_postcommit(&mut inbox);
    committed.retirement_incident = true;
    assert_eq!(
        inbox
            .prepare_scheduler_resident_inbox_postcommit(committed)
            .publish(),
        (true, 0)
    );
    assert_eq!(inbox.signal_count, 1);
    assert_eq!(inbox.entries.len(), 1);
    assert_eq!(
        inbox
            .publication_identity
            .brand
            .active_epoch
            .load(Ordering::Acquire),
        0,
        "publication releases the epoch only after queue membership exists"
    );
}

#[test]
fn owned_authored_send_target_reserves_one_message_root_and_recovers_both_build_roots() {
    for tagged in [false, true] {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let recipe = ResidentSendTraceRecipe::with_owned_target(
            OwnedTerm::portable_small(41).expect("portable message"),
            domain.mint_pid(1, 0).expect("fixture tracee"),
            OwnedTerm::portable_small(99).expect("portable authored target"),
            ResidentSendTraceOperation::Send,
            dreamvm_trace::message::TraceTimestampSnapshot::None,
        );
        let recipe = recipe.with_match_spec_result(
            tagged.then(|| OwnedTerm::portable_small(73).expect("portable match result")),
        );
        let expected_roots = if tagged { 3 } else { 2 };
        let mut inbox = Inbox::new();
        let publication = inbox
            .prepare_resident_send_trace_publication(
                nil_word(),
                recipe,
                InboxMessageDataMode::OnHeap,
            )
            .unwrap_or_else(|_| panic!("the owned-target recipe prevalidates"));
        assert_eq!(
            publication.reservation.root_count, 1,
            "immutable build inputs collapse into one resident trace-message root",
        );
        assert_eq!(
            publication.roots.as_ref().map(Vec::len),
            Some(expected_roots),
            "the retry carrier keeps each original source distinct",
        );
        let recipe = restore_prevalidated_send_trace(publication);
        assert_eq!(
            inbox.message_counts.0, 0,
            "restoring a prepublication refusal leaves mailbox accounting unchanged",
        );

        let (roots, plan, tracee, target, operation, timestamp) = recipe
            .into_prepared_parts()
            .unwrap_or_else(|_| panic!("the recovered owned-target recipe prepares"));
        assert_eq!(roots.len(), expected_roots);
        assert_eq!(roots[0].as_portable_small(), Some(41));
        assert_eq!(roots[1].as_portable_small(), Some(99));
        if tagged {
            assert_eq!(roots[2].as_portable_small(), Some(73));
        }
        assert!(target.is_none());
        drop(plan);

        let restored = ResidentSendTraceRecipe::from_prepared_parts(
            roots, tracee, target, operation, timestamp,
        );
        let (roots, plan, _, target, _, _) = restored
            .into_prepared_parts()
            .unwrap_or_else(|_| panic!("one rejected publication recovers the exact recipe"));
        assert_eq!(roots.len(), expected_roots);
        assert_eq!(roots[0].as_portable_small(), Some(41));
        assert_eq!(roots[1].as_portable_small(), Some(99));
        if tagged {
            assert_eq!(roots[2].as_portable_small(), Some(73));
        }
        assert!(target.is_none());
        drop(plan);
    }
}

#[test]
fn empty_fragment_owner_stays_lazy_for_nil_message_receive_and_collection() {
    let mut inbox = Inbox::new();
    inbox.push_test_message(dreamvm_term::execution_word_proof().nil());
    assert!(inbox.fragment_state.is_none());

    let mut cursor = inbox
        .resident_mailbox_await_cursor()
        .expect("checked cursor generation");
    let candidate = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("receive candidate scan")
        .expect("the nil message is queued");
    inbox
        .claim_resident_mailbox_await_candidate(&candidate)
        .expect("claim the nil message");
    inbox.commit_resident_mailbox_await_candidate(candidate);
    assert!(inbox.fragment_state.is_none());

    inbox.collection_completed(false);
    assert!(inbox.fragment_state.is_none());
}

#[test]
fn a_message_fragment_counts_once_received_and_not_after_a_collection() {
    let mut inbox = Inbox::new();
    for (value, words) in [(10, 40), (20, 7), (30, 100)] {
        publish_reserved_message(&mut inbox, value, false);
        set_test_message_fragment_words(&mut inbox, words);
    }
    assert_eq!(inbox.received_fragment_words(), 0, "queued fragments wait");

    let mut cursor = inbox
        .resident_mailbox_await_cursor()
        .expect("checked cursor generation");
    let first = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("first candidate")
        .expect("first message exists");
    inbox
        .claim_resident_mailbox_await_candidate(&first)
        .expect("claim the first message");
    inbox.commit_resident_mailbox_await_candidate(first);
    assert_eq!(inbox.received_fragment_words(), 40);

    inbox.collection_completed(false);
    assert_eq!(inbox.received_fragment_words(), 0);
    let queued: Vec<u32> = inbox
        .entries
        .iter()
        .map(|entry| match entry {
            InboxEntry::Message { fragment_words, .. } => *fragment_words,
            InboxEntry::Signal(_) => unreachable!("only messages were queued"),
        })
        .collect();
    assert_eq!(
        queued,
        [0, 0],
        "the collection absorbed the queued fragments"
    );
}

#[test]
fn collection_completed_preserves_queued_off_heap_fragments() {
    let mut inbox = Inbox::new();
    for (value, words) in [(10, 40), (20, 7), (30, 100)] {
        publish_reserved_message_with_mode(&mut inbox, value, false, InboxMessageDataMode::OffHeap);
        set_test_message_fragment_words(&mut inbox, words);
    }
    assert_eq!(inbox.received_fragment_words(), 0, "queued fragments wait");

    let mut cursor = inbox
        .resident_mailbox_await_cursor()
        .expect("checked cursor generation");
    let first = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("first candidate")
        .expect("first message exists");
    inbox
        .claim_resident_mailbox_await_candidate(&first)
        .expect("claim the first message");
    inbox.commit_resident_mailbox_await_candidate(first);
    assert_eq!(inbox.received_fragment_words(), 40);

    inbox.collection_completed(true);
    assert_eq!(inbox.received_fragment_words(), 0);
    let queued: Vec<u32> = inbox
        .entries
        .iter()
        .map(|entry| match entry {
            InboxEntry::Message { fragment_words, .. } => *fragment_words,
            InboxEntry::Signal(_) => unreachable!("only messages were queued"),
        })
        .collect();
    assert_eq!(
        queued,
        [7, 100],
        "the collection preserved the queued off-heap fragments"
    );

    let second = inbox
        .next_resident_mailbox_await_candidate(&mut cursor)
        .expect("second candidate")
        .expect("second message exists");
    inbox
        .claim_resident_mailbox_await_candidate(&second)
        .expect("claim the second message");
    inbox.commit_resident_mailbox_await_candidate(second);
    assert_eq!(inbox.received_fragment_words(), 7);
}

#[test]
fn requested_on_heap_collection_incorporates_prior_off_heap_rows() {
    let mut inbox = Inbox::new();
    for (value, words) in [(10, 40), (20, 7)] {
        publish_reserved_message_with_mode(&mut inbox, value, false, InboxMessageDataMode::OffHeap);
        set_test_message_fragment_words(&mut inbox, words);
    }

    inbox.collection_completed(false);

    assert_eq!(inbox.mbuf_words(), 0);
    let modes_and_words: Vec<_> = inbox
        .entries
        .iter()
        .map(|entry| match entry {
            InboxEntry::Message {
                data_mode,
                fragment_words,
                ..
            } => (*data_mode, *fragment_words),
            InboxEntry::Signal(_) => unreachable!("only messages were queued"),
        })
        .collect();
    assert_eq!(
        modes_and_words,
        [
            (InboxMessageDataMode::OnHeap, 0),
            (InboxMessageDataMode::OnHeap, 0),
        ],
        "the committed collection incorporates the retained off-heap source"
    );
}

/// Update the synthetic semantic fragment accounting used by these Inbox
/// aggregate tests. The fixture has no RegionSet owner, so it deliberately
/// models words without minting a source span.
fn set_test_message_fragment_words(inbox: &mut Inbox, words: u32) {
    let data_mode = {
        let Some(InboxEntry::Message {
            fragment_words,
            data_mode,
            ..
        }) = inbox.entries.back_mut()
        else {
            panic!("the fixture queued one message");
        };
        *fragment_words = words;
        *data_mode
    };
    if words != 0 {
        let state = Inbox::ensure_fragment_state(&mut inbox.fragment_state)
            .expect("test fragment accounting owner can be admitted");
        state.queued_fragment_words = state
            .queued_fragment_words
            .checked_add(words)
            .expect("fixture fragment words fit the Inbox aggregate");
        state.queued_fragment_span_count = state
            .queued_fragment_span_count
            .checked_add(1)
            .expect("fixture fragment count fits the Inbox length");
        if data_mode == InboxMessageDataMode::OnHeap {
            state.queued_on_heap_fragment_words = state
                .queued_on_heap_fragment_words
                .checked_add(words)
                .expect("fixture on-heap words fit the Inbox aggregate");
        }
    }
}

#[test]
fn resident_claim_observes_remote_first_ingress_install_and_staging() {
    use std::sync::mpsc;
    use std::time::Duration;

    let domain = dreamvm_term::VmIdentityDomain::new();
    let directory = crate::PidDirectory::new(domain, Arc::new(crate::PidGenerator::new()), 1);
    directory.enable_inbox_routes();
    let mut reservation = directory.reserve_fresh().expect("one routed resident");
    let target = reservation.pid().clone();
    reservation
        .prepare_publication(Some(0), PublicationPhase::Active)
        .expect("the resident publishes active on its original owner");
    assert!(reservation.try_publish());
    let claim = reservation
        .take_published_generation_claim()
        .expect("the original owner retains its unique claim");
    let route = directory.resolve_route(&target).unwrap();
    let generation = claim.generation();
    let epoch = claim.route_epoch();
    let home = claim.home();
    let phase = route.state();
    assert!(!claim.has_staged_arrival());
    assert!(!route.has_staged_arrival().unwrap());

    // Both producers race first ingress installation using the real OnceLock
    // and route lock. Neither can stage until the owner observes installation.
    let (installed_tx, installed_rx) = mpsc::channel();
    let mut starts = Vec::new();
    let mut stages = Vec::new();
    let mut producers = Vec::new();
    for _ in 0..2 {
        let (start_tx, start_rx) = mpsc::sync_channel(1);
        let (stage_tx, stage_rx) = mpsc::sync_channel(1);
        starts.push(start_tx);
        stages.push(stage_tx);
        let installed_tx = installed_tx.clone();
        let route = route.clone();
        let from = target.clone();
        producers.push(std::thread::spawn(move || {
            start_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let ingress = route.open_arrival_ingress().unwrap();
            installed_tx.send(Arc::clone(&ingress)).unwrap();
            stage_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let wake = ingress
                .begin_prepared_resident_signal_commit(
                    PreparedResidentSignalBatch::try_identity(link_signal(from)).unwrap(),
                )
                .unwrap_or_else(|_| panic!("the retained live generation admits its signal"))
                .commit();
            (ingress, wake)
        }));
    }
    drop(installed_tx);
    for start in starts {
        start.send(()).unwrap();
    }
    // These owner observations may overlap either producer's installation.
    // Installation alone cannot make accepted work visible.
    for _ in 0..64 {
        assert!(!claim.has_staged_arrival());
    }
    let first = installed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let second = installed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(route.same_arrival_ingress(&first));
    assert!(!claim.has_staged_arrival());
    assert_eq!(directory.directory_generation(&target), Some(generation));
    assert_eq!(route.state(), phase);
    assert!(matches!(
        directory.re_resolve_route(&route),
        crate::PidRouteRelation::Current
    ));
    for stage in stages {
        stage.send(()).unwrap();
    }
    // Keep the real wake owners alive while checking staged visibility.
    let published = producers
        .into_iter()
        .map(|producer| producer.join().expect("the bounded producer completes"))
        .collect::<Vec<_>>();
    assert_eq!(
        published.iter().filter(|(_, wake)| wake.is_some()).count(),
        1
    );
    assert!(claim.has_staged_arrival());
    assert!(route.has_staged_arrival().unwrap());
    assert_eq!(claim.generation(), generation);
    assert_eq!(claim.route_epoch(), epoch);
    assert_eq!(claim.home(), home);
    assert_eq!(directory.directory_generation(&target), Some(generation));
    assert_eq!(route.state(), phase);
    assert!(matches!(
        directory.re_resolve_route(&route),
        crate::PidRouteRelation::Current
    ));
}

#[test]
fn deferred_signal_conversion_preserves_count_token_roots_and_later_control() {
    for priority in [false, true] {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let from = domain.mint_pid(303, 0).unwrap();
        let reference = monitor_ref(&domain, 304);
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        if priority {
            publish_reserved_message(&mut inbox, 5, true);
        }
        let generation = core::num::NonZeroU64::new(1).unwrap();
        inbox.push_signal(Signal::ResidentSignalFold { generation });
        let reservation = inbox
            .reserve_resident_signal_fold_publication(
                generation,
                priority,
                2,
                Some(reference.clone()),
            )
            .unwrap();
        inbox.defer_resident_signal_fold(
            reservation,
            7,
            DeferredSignalToken::Resident(ResidentInboxMsgToken::Token(ResidentSeqTraceToken {
                label: proof.small(77).unwrap(),
                metadata: trace_metadata(),
            })),
            None,
        );
        let deferred_epoch = inbox
            .entries
            .iter()
            .find_map(|entry| match entry {
                InboxEntry::Signal(signal) => match signal.as_ref() {
                    Signal::DeferredMessage {
                        publication: Some(message),
                        ..
                    } => Some((message.priority, message.epoch.get())),
                    _ => None,
                },
                InboxEntry::Message { .. } => None,
            })
            .expect("the accepted deferred publication retains its original epoch");
        let frozen_frontier = inbox.literal_release_message_frontier();
        let lane = if deferred_epoch.0 { 1 } else { 2 };
        assert_eq!(
            frozen_frontier[lane].map(|ordinal| ordinal.sequence()),
            Some(deferred_epoch.1),
            "a pending builder remains in the original accepted message prefix"
        );
        assert_eq!(inbox.message_len(), 2 + usize::from(priority));
        assert_eq!(inbox.deferred_message_count, 1);
        assert_eq!(inbox.resident_root_counts(), (1 + usize::from(priority), 0));
        let mut roles = Vec::new();
        inbox.resident_signal_root_counts(|role| roles.push(role));
        assert_eq!(
            roles.len(),
            1,
            "only the original token label is a signal root"
        );
        publish_reserved_message(&mut inbox, 20, priority);
        assert_eq!(
            frozen_frontier[lane].map(|ordinal| ordinal.sequence()),
            Some(deferred_epoch.1),
            "the captured cutoff stays fixed after a later same-lane arrival"
        );
        assert!(
            inbox.literal_release_message_frontier()[lane]
                .is_some_and(|ordinal| ordinal.sequence() > deferred_epoch.1),
            "a later same-lane arrival advances only the live frontier"
        );
        inbox.push_signal(Signal::link(from));
        let (index, signal) = inbox
            .take_next_queued_signal(false)
            .expect("later control passes converted data");
        assert!(matches!(signal, Signal::Link { .. }));
        inbox.discard_signal_slot(index);
        assert!(!inbox.has_pending_control_signals());
        let (index, id) = inbox.next_deferred_message_signal().unwrap();
        let publication = inbox
            .reserve_deferred_message_publication(index, id, 1)
            .unwrap();
        let before_cancel = inbox.publication_snapshot();
        inbox
            .cancel_deferred_message_publication(publication)
            .unwrap();
        assert_eq!(inbox.publication_snapshot(), before_cancel);
        let publication = inbox
            .reserve_deferred_message_publication(index, id, 1)
            .unwrap();
        inbox.publish_deferred_messages(publication, &[proof.small(99).unwrap()]);
        assert_eq!(inbox.message_len(), 3 + usize::from(priority));
        assert_eq!(inbox.deferred_message_count, 0);
        assert_eq!(inbox.resident_root_counts(), (3 + usize::from(priority), 1));
        assert!(inbox.has_delivered_monitor_down(&reference));
        let mut payloads = Vec::new();
        let mut labels = Vec::new();
        inbox
            .visit_roots_mut(|role, word| {
                if role == InboxRootKind::Message {
                    payloads.push(*word);
                }
                if role == InboxRootKind::SeqTraceLabel {
                    labels.push(*word);
                }
            })
            .retain();
        let expected = if priority {
            vec![5, 99, 20, 10]
        } else {
            vec![10, 99, 20]
        };
        assert_eq!(
            payloads,
            expected
                .into_iter()
                .map(|value| proof.small(value).unwrap())
                .collect::<Vec<_>>()
        );
        assert_eq!(labels, vec![proof.small(77).unwrap()]);
        assert_eq!(inbox.signal_len(), 0);
    }
}

#[test]
fn literal_release_anchor_ignores_itself_and_counts_only_later_otp_entries() {
    let proof = dreamvm_term::execution_word_proof();
    let mut inbox = Inbox::new();
    inbox.push_signal(Signal::LiteralReleaseContinuation);
    assert!(
        !inbox.literal_release_has_following_otp_entry([None; 3]),
        "the retained rootless continuation is not its own successor"
    );
    inbox.push_test_message(proof.small(1).unwrap());
    assert!(
        inbox.literal_release_has_following_otp_entry([None; 3]),
        "an ordinary mailbox message after the original signal is a successor"
    );

    let domain = dreamvm_term::VmIdentityDomain::new();
    let peer = domain.mint_pid(1, 0).unwrap();
    let mut inbox = Inbox::new();
    inbox.push_signal(Signal::LiteralReleaseContinuation);
    inbox.push_signal(Signal::link(peer));
    assert!(
        inbox.literal_release_has_following_otp_entry([None; 3]),
        "a real queued relationship signal after the anchor is a successor"
    );

    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 2, true);
    let frontier = inbox.literal_release_message_frontier();
    inbox.push_signal(Signal::LiteralReleaseContinuation);
    assert!(
        !inbox.literal_release_has_following_otp_entry(frontier),
        "the original priority prefix precedes the retained signal"
    );
    publish_reserved_message(&mut inbox, 3, true);
    assert!(
        inbox.literal_release_has_following_otp_entry(frontier),
        "a later priority publication remains a live OTP successor"
    );
    assert!(
        inbox.literal_release_has_following_otp_entry([None; 3]),
        "an empty original cutoff makes every later priority message a successor"
    );
}

#[test]
fn fused_monitor_flush_preserves_selected_reply_token_and_other_fifo_positions() {
    for priority in [false, true] {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let reference = monitor_ref(&domain, 401);
        let proof = dreamvm_term::execution_word_proof();
        let mut inbox = Inbox::new();
        publish_reserved_message(&mut inbox, 10, false);
        publish_monitor_down(&mut inbox, reference, 20, priority, true);
        for (generation, id) in [(1, 7), (2, 8)] {
            let generation = core::num::NonZeroU64::new(generation).unwrap();
            inbox.push_signal(Signal::ResidentSignalFold { generation });
            let reservation = inbox
                .reserve_resident_signal_fold_publication(generation, false, 1, None)
                .unwrap();
            inbox.defer_resident_signal_fold(
                reservation,
                id,
                DeferredSignalToken::Resident(ResidentInboxMsgToken::Undefined),
                None,
            );
        }
        publish_reserved_message(&mut inbox, 30, false);
        if !priority {
            inbox.advance_save();
        }
        let candidate = inbox.next_resident_receive_candidate().unwrap().unwrap();
        let prepared = inbox
            .prepare_deferred_monitor_flush(
                |id| [7, 8].contains(&id),
                Some(DeferredMonitorReceive::Fiber(candidate)),
            )
            .unwrap()
            .unwrap();
        let mut retired = Vec::with_capacity(2);
        let token = inbox
            .commit_deferred_monitor_flush(prepared, |id, signal| retired.push((id, signal)))
            .unwrap();
        let ResidentInboxMsgToken::Token(token) = token else {
            panic!("the original selected reply keeps its trace label");
        };
        assert_eq!(token.label, proof.small(120).unwrap());
        assert_eq!(
            retired.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [8, 7]
        );
        assert_eq!(inbox.message_len(), 2);
        assert_eq!(inbox.signal_len(), 0);
        assert_eq!(inbox.deferred_message_count, 0);
        assert_eq!(inbox.resident_root_counts(), (2, 0));
        assert_eq!(
            inbox
                .entries
                .iter()
                .filter_map(|entry| match entry {
                    InboxEntry::Message { term, .. } => Some(*term),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [proof.small(10).unwrap(), proof.small(30).unwrap()]
        );
    }
}

#[test]
fn fused_mailbox_await_without_canceled_sources_preserves_independent_cursors() {
    for priority in [false, true] {
        let mut inbox = Inbox::new();
        for value in 1..=4 {
            publish_reserved_message(&mut inbox, value, false);
        }
        if priority {
            for value in 5..=6 {
                publish_reserved_message(&mut inbox, value, true);
            }
        }
        inbox.save_ptr = inbox.entries.len();
        inbox.priority_save_ptr = inbox.priority_messages.len();
        let before = (inbox.save_ptr, inbox.priority_save_ptr);
        let mut cursor = inbox.resident_mailbox_await_cursor().unwrap();
        let candidate = inbox
            .next_resident_mailbox_await_candidate(&mut cursor)
            .unwrap()
            .unwrap();
        let original = inbox
            .claim_resident_mailbox_await_candidate(&candidate)
            .unwrap();
        assert_eq!(
            original,
            dreamvm_term::execution_word_proof()
                .small(if priority { 5 } else { 1 })
                .unwrap()
        );
        let selected = inbox
            .monitor_flush_mailbox_await_receive(&candidate)
            .unwrap();
        let prepared = inbox
            .prepare_deferred_monitor_flush(|_| false, Some(selected))
            .unwrap()
            .unwrap();
        assert_eq!(prepared.len(), 0);
        let token =
            inbox.commit_deferred_monitor_flush(prepared, |_, _| panic!("no source was selected"));
        assert!(token.is_some());
        assert_eq!(
            (inbox.save_ptr, inbox.priority_save_ptr),
            if priority {
                (before.0, before.1 - 1)
            } else {
                (before.0 - 1, before.1)
            }
        );
        assert_eq!(inbox.message_len(), if priority { 5 } else { 3 });
    }
}
#[test]
fn fragment_root_authority_retries_refused_owner_admission() {
    let mut inbox = Inbox::new();
    let mut authority = inbox.visit_roots_mut(|_, _| unreachable!("the inbox is empty"));
    REFUSE_FRAGMENT_STATE_ALLOCATION.set(true);
    assert_eq!(authority.try_reserve_matched_fragment_slot(), Err(()));
    assert_eq!(authority.try_reserve_matched_fragment_slot(), Ok(()));
    assert_eq!(
        authority.try_reserve_literal_release_matched_fragment_slot(),
        Ok(())
    );
}

#[test]
fn scalar_tuple_copy_retains_fragment_through_each_inbox_publication() {
    use dreamvm_term::{
        AtomIndex, PreparedTermBuildPlan, RegionSetTermBuildRejection, TermBuildRootMap,
    };
    let atoms = std::sync::Arc::new(dreamvm_atom_table::AtomTable::default());
    let table = crate::ProcessTable::new(atoms);
    let lease = table.term_domain_lease();
    let from = dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system"));
    let mut source = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
    let mut root = nil_word();
    source.with_term_scope(|mut scope| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let field = builder.small(7)?;
            let tuple = builder.tuple(&[field])?;
            builder.select_result(tuple)
        })
        .unwrap();
        scope
            .prepare_term_build(
                lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_: erly_symbols::Atom| -> Result<AtomIndex, core::convert::Infallible> {
                    unreachable!()
                },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut root);
    });
    let mut destination = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
    destination.with_term_scope(|mut scope| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let field = builder.small(1)?;
            let tuple = builder.tuple(&[field])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let mut discarded = scope.nil();
        scope
            .prepare_term_build(
                lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_: erly_symbols::Atom| -> Result<AtomIndex, core::convert::Infallible> {
                    unreachable!()
                },
                |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut discarded);
    });
    let mut direct = Inbox::new();
    let mut prepared = direct
        .prepare_owner_local_direct_message(nil_word(), false, InboxMessageDataMode::OnHeap)
        .unwrap();
    source.with_term_scope(|source| {
        destination.with_term_scope(|mut target| {
            target
                .with_prepared_resident_message_copy(&source, lease, &[root], None, |loan| {
                    let loan = loan.unwrap();
                    assert_eq!(loan.fragment_words(), 2);
                    let built = loan
                        .commit_with_fragment_slot(|| {
                            direct
                                .try_reserve_next_matched_fragment_slot_with_pending(0)
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)
                        })
                        .unwrap();
                    assert!(built.cohort_len().is_none());
                    prepared
                        .install(built)
                        .unwrap_or_else(|_| panic!("one scalar copy installs"));
                })
                .unwrap();
        })
    });
    direct.publish_owner_local_direct_message(prepared);
    assert_eq!(direct.literal_area_fragment_span_counts().0, 1);
    let mut copied = nil_word();
    direct.visit_roots_mut(|_, word| copied = *word).retain();
    destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(copied, |tuple| {
                assert_eq!(
                    tuple
                        .with_tuple_element(0, |field| field.as_small())
                        .unwrap(),
                    Some(Some(7))
                );
            })
            .unwrap();
    });
    assert_ne!(copied, root);

    let mut alias_inbox = Inbox::new();
    let alias = table.identity_domain().mint_ref([7, 0, 0]).unwrap();
    let mut prepared = alias_inbox
        .prepare_owner_local_alias_signal(
            alias,
            from.clone(),
            false,
            InboxMessageDataMode::OnHeap,
            0,
        )
        .unwrap();
    source.with_term_scope(|source| {
        destination.with_term_scope(|mut target| {
            target
                .with_prepared_resident_message_copy(&source, lease, &[root], None, |loan| {
                    let loan = loan.unwrap();
                    let words = loan.fragment_words();
                    let built = loan
                        .commit_with_fragment_slot(|| {
                            prepared
                                .try_reserve_fragment_slot(words)
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)
                        })
                        .unwrap();
                    prepared
                        .publish(built)
                        .unwrap_or_else(|_| panic!("one scalar alias copy installs"));
                })
                .unwrap();
        })
    });
    let Some(Signal::AliasMsg { message_data, .. }) = alias_inbox.next_signal(false) else {
        panic!("alias signal publishes")
    };
    assert_eq!(message_data.fragment_words, 2);
    assert!(message_data.fragment_span.is_some());

    let mut same = Inbox::new();
    let (arrival, batch) = same
        .prepare_same_owner_arrival(nil_word(), false, from, InboxMessageDataMode::OnHeap)
        .unwrap();
    let mut prepared = same.prepare_same_owner_arrival_install(&arrival).unwrap();
    source.with_term_scope(|mut scope| {
        scope
            .with_prepared_same_owner_message_copy(lease, root, None, 32, &mut 0, |loan| {
                let loan = loan.unwrap();
                let words = loan.fragment_words();
                let built = loan
                    .commit_with_fragment_slot(|| {
                        prepared
                            .try_reserve_fragment_slot(words)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)
                    })
                    .unwrap();
                prepared
                    .install(built)
                    .unwrap_or_else(|_| panic!("one same-owner scalar copy installs"));
            })
            .unwrap();
    });
    assert_eq!(same.same_owner_arrivals[arrival.slot].fragment_words, 2);
    assert!(
        same.same_owner_arrivals[arrival.slot]
            .fragment_span
            .is_some()
    );
    assert_ne!(same.same_owner_arrivals[arrival.slot].payload, Some(root));
    drop(batch);
}

#[test]
fn deferred_message_fifo_scans_are_linear_through_control_and_message_removals() {
    const COUNT: usize = 10_000;
    let proof = dreamvm_term::execution_word_proof();
    let domain = dreamvm_term::VmIdentityDomain::new();
    let from = domain.mint_pid(731, 0).unwrap();
    let mut inbox = Inbox::new();
    for id in 0..COUNT {
        let publication = inbox
            .prepare_deferred_owned_arrival(id as u64, false, InboxMessageDataMode::OnHeap)
            .unwrap();
        inbox.publish_deferred_owned_arrival(publication, ResidentStagedSeqTrace::Preserve);
        if id % 1000 == 999 {
            inbox.push_signal(Signal::link(from.clone()));
        }
    }
    // Selected control scanning can skip converted builders, unlike the new
    // all-signal floor. Draining controls must not hide those original slots.
    while let Some((index, signal)) = inbox.take_next_queued_signal(false) {
        assert!(matches!(signal, Signal::Link { .. }));
        inbox.discard_signal_slot(index);
    }
    assert_eq!(inbox.signal_len(), COUNT);
    publication::DEFERRED_SCAN_STEPS.with(|steps| steps.set(0));
    let mut removed = Vec::new();
    for id in 0..COUNT {
        let (index, found) = inbox.next_deferred_message_signal().unwrap();
        assert_eq!(found, id as u64);
        let reservation = inbox
            .reserve_deferred_message_publication(index, found, 1)
            .unwrap();
        // Immutable scans during a reservation are only cache changes. They
        // cannot invalidate its structural snapshot or cancellation receipt.
        assert_eq!(inbox.next_deferred_message_signal(), Some((index, found)));
        if id % 1000 == 0 {
            inbox
                .cancel_deferred_message_publication(reservation)
                .unwrap();
            let reservation = inbox
                .reserve_deferred_message_publication(index, found, 1)
                .unwrap();
            inbox.publish_deferred_messages(reservation, &[proof.small(id as i64).unwrap()]);
        } else {
            inbox.publish_deferred_messages(reservation, &[proof.small(id as i64).unwrap()]);
        }
        if id % 1000 == 999 {
            // Remove below the cached bound, and restore a control at that
            // exact bound before the next deferred placeholder.
            let entry = inbox.remove_entry(0);
            let InboxEntry::Message { term, .. } = entry else {
                panic!("FIFO message")
            };
            removed.push(term);
            let (next, _) = inbox
                .next_deferred_message_signal()
                .unwrap_or((inbox.entries.len(), 0));
            inbox.restore_signal_in_place(next, Signal::link(from.clone()));
            assert_eq!(inbox.next_deferred_message_signal(), None);
            let (index, signal) = inbox.take_next_queued_signal(false).unwrap();
            assert!(matches!(signal, Signal::Link { .. }));
            inbox.discard_signal_slot(index);
            publish_reserved_message(&mut inbox, -1, true);
        }
    }
    assert!(inbox.next_deferred_message_signal().is_none());
    let scans = publication::DEFERRED_SCAN_STEPS.with(Cell::get);
    assert!(
        scans <= COUNT * 6,
        "FIFO materialization inspected {scans} entries"
    );
    let mut observed = removed;
    observed.extend(inbox.entries.iter().map(|entry| match entry {
        InboxEntry::Message { term, .. } => *term,
        InboxEntry::Signal(_) => panic!("all controls and builders settled"),
    }));
    assert_eq!(
        observed,
        (0..COUNT)
            .map(|id| proof.small(id as i64).unwrap())
            .collect::<Vec<_>>()
    );
    assert_eq!(inbox.priority_messages.len(), COUNT / 1000);
    assert_eq!(inbox.deferred_message_count, 0);
}

#[test]
fn any_signal_floor_tracks_older_fetched_front_and_priority_materialization() {
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 1, false);
    inbox.any_signal_floor.set(inbox.entries.len());
    let before = inbox.receive_append_positions();
    let publication = inbox
        .prepare_deferred_owned_arrival(17, true, InboxMessageDataMode::OnHeap)
        .unwrap();
    inbox.publish_deferred_owned_arrival(publication, ResidentStagedSeqTrace::Preserve);
    inbox.fetch_published_receive_front(before);
    assert_eq!(inbox.any_signal_floor.get(), 0);
    let (index, id) = inbox.next_deferred_message_signal().unwrap();
    assert_eq!((index, id), (0, 17));
    let reservation = inbox
        .reserve_deferred_message_publication(index, id, 1)
        .unwrap();
    inbox.publish_deferred_messages(reservation, &[dreamvm_term::execution_word_proof().nil()]);
    assert!(inbox.next_deferred_message_signal().is_none());
    assert_eq!(inbox.priority_messages.len(), 1);
    assert_eq!(inbox.entries.len(), 1);
    inbox.debug_assert_signal_floor();
}

#[test]
fn immutable_signal_floor_progress_does_not_invalidate_publication_reservations() {
    let mut inbox = Inbox::new();
    publish_reserved_message(&mut inbox, 1, false);
    inbox.push_signal(Signal::DeferredMessage {
        id: 19,
        publication: None,
    });
    let reservation = inbox
        .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1)
        .unwrap();
    assert_eq!(inbox.any_signal_floor.get(), 0);
    assert_eq!(inbox.next_deferred_message_signal(), Some((1, 19)));
    assert_eq!(inbox.any_signal_floor.get(), 1);
    inbox.cancel_message_insertion(reservation).unwrap();
    // Dropping a sealed reservation only cancels its epoch, never the deque.
    // The advanced cache therefore remains sound across both cancel and Drop.
    let reservation = inbox
        .reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1)
        .unwrap();
    drop(reservation);
    assert_eq!(inbox.next_deferred_message_signal(), Some((1, 19)));
    assert!(matches!(inbox.remove_entry(0), InboxEntry::Message { .. }));
    assert_eq!(inbox.any_signal_floor.get(), 0);
    assert_eq!(inbox.next_deferred_message_signal(), Some((0, 19)));
}
