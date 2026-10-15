use super::*;

#[test]
fn indexed_first_request_and_closing_are_ordered_by_original_admission_locks() {
    use std::sync::{atomic::AtomicBool, mpsc};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _enter = runtime.enter();
    let registry = Arc::new(PrimSocketRegistry::new(
        dreamvm_term::VmIdentityDomain::new(),
    ));
    let inbox = Arc::new(NativeMessageInbox::new());
    let controller = test_pid(&registry, 61);
    let requestor = test_pid(&registry, 62);
    let socket = selected_bound_udp(&registry, &inbox, &controller);
    let slot = registry.get(&selected_test_key(&socket)).unwrap();
    let alive = Arc::new(AtomicBool::new(true));
    let pause = Arc::new(AtomicBool::new(true));
    let (entered, observed) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel(1);
    registry.bind_process_liveness({
        let requestor = requestor.clone();
        let alive = Arc::clone(&alive);
        let pause = Arc::clone(&pause);
        let released = Mutex::new(released);
        Arc::new(move |pid| {
            let live = pid != &requestor || alive.load(Ordering::Acquire);
            if pid == &requestor && pause.swap(false, Ordering::AcqRel) {
                // Called inside the actual association/queue/pending locks.
                entered.send(()).unwrap();
                released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
            live
        })
    });
    let (handle, key) = selected_test_ref(&registry);
    let admission = std::thread::spawn({
        let slot = Arc::clone(&slot);
        let requestor = requestor.clone();
        move || admit_writer_ref(&slot, key, handle, requestor)
    });
    observed.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(slot.write_queue.try_lock().is_err());
    assert!(slot.pending_send.try_lock().is_err());
    // This models the canonical Closing publication before its observer.
    // LiveSet itself tests that its observer runs after its own locks release.
    alive.store(false, Ordering::Release);
    let cleanup = std::thread::spawn({
        let registry = Arc::clone(&registry);
        let requestor = requestor.clone();
        move || registry.close_owned_by(&requestor)
    });
    release.send(()).unwrap();
    let retained = match admission.join().unwrap() {
        QueueAdmission::Active(registration) => registration,
        _ => panic!("reservation that observed live must finish its admission"),
    };
    assert_eq!(cleanup.join().unwrap(), 0);
    assert!(slot.pending_send.lock().unwrap().is_empty());
    assert!(slot.write_queue.lock().unwrap().current.is_none());
    assert!(matches!(
        *retained.state.lock().unwrap(),
        SelectRegistrationState::Cancelled
    ));
    drop(retained);
    assert!(
        registry
            .exit_associations
            .try_keys(&requestor)
            .unwrap()
            .is_empty()
    );
    let (handle, key) = selected_test_ref(&registry);
    assert!(matches!(
        admit_writer_ref(&slot, key, handle, requestor),
        QueueAdmission::SystemLimit
    ));
    assert!(slot.pending_send.lock().unwrap().is_empty());
    assert_eq!(registry.close_owned_by(&controller), 1);
}

#[test]
fn indexed_controller_transfer_after_early_exit_snapshot_is_seen_by_second_lookup() {
    use std::sync::{atomic::AtomicBool, mpsc};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _enter = runtime.enter();
    let registry = Arc::new(PrimSocketRegistry::new(
        dreamvm_term::VmIdentityDomain::new(),
    ));
    let inbox = Arc::new(NativeMessageInbox::new());
    let controller = test_pid(&registry, 63);
    let target = test_pid(&registry, 64);
    let socket = selected_bound_udp(&registry, &inbox, &controller);
    let key = selected_test_key(&socket);
    let alive = Arc::new(AtomicBool::new(true));
    let pause = Arc::new(AtomicBool::new(true));
    let (entered, observed) = mpsc::sync_channel(1);
    let (release, released) = mpsc::sync_channel(1);
    registry.bind_process_liveness({
        let target = target.clone();
        let alive = Arc::clone(&alive);
        let pause = Arc::clone(&pause);
        let released = Mutex::new(released);
        Arc::new(move |pid| {
            let live = pid != &target || alive.load(Ordering::Acquire);
            if pid == &target && pause.swap(false, Ordering::AcqRel) {
                // selected_set_controller holds the actual slots/state/owner
                // locks while consulting this original liveness callback.
                entered.send(()).unwrap();
                released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
            live
        })
    });
    let (snapshotted, snapshot_observed) = mpsc::sync_channel(1);
    registry.exit_associations.set_requestor_snapshot_hook({
        let target = target.clone();
        Arc::new(move |pid| {
            if pid == &target {
                snapshotted.send(()).unwrap();
            }
        })
    });
    let transfer = std::thread::spawn({
        let registry = Arc::clone(&registry);
        let target = target.clone();
        move || {
            async_bif::set_current_pid(controller);
            set_current_prim_socket_registry(Arc::clone(&registry));
            let integer = |value| {
                PreparedTermBuildPlan::build(0, move |builder, _| {
                    let value = builder.small(value)?;
                    builder.select_result(value)
                })
                .unwrap()
            };
            let target = PreparedTermBuildPlan::build(0, move |builder, _| {
                let pid = builder.pid(target)?;
                builder.select_result(pid)
            })
            .unwrap();
            let result = selected_socket_test_call(
                &registry,
                vec![
                    socket_test_plan(socket),
                    socket_test_atom("otp"),
                    integer(1003),
                    target,
                    integer(0),
                ],
                bif_ps_nif_setopt_5_selected_shim,
            );
            async_bif::clear_current_pid();
            clear_current_prim_socket_registry();
            assert_eq!(result, SocketTestReply::Atom("ok".into()));
        }
    });
    observed.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(registry.slots.try_lock().is_err());
    assert!(
        registry
            .exit_associations
            .try_keys(&target)
            .unwrap()
            .is_empty()
    );
    alive.store(false, Ordering::Release);
    let cleanup = std::thread::spawn({
        let registry = Arc::clone(&registry);
        let target = target.clone();
        move || registry.close_owned_by(&target)
    });
    // Force the requestor snapshot to miss the not-yet-published controller.
    snapshot_observed
        .recv_timeout(Duration::from_secs(5))
        .unwrap();
    release.send(()).unwrap();
    transfer.join().unwrap();
    assert_eq!(cleanup.join().unwrap(), 1);
    assert!(registry.get(&key).is_none());
    assert!(registry.closed_info(&key).is_some());
    assert!(
        registry
            .exit_associations
            .try_keys(&target)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn indexed_reservation_refusal_preserves_previous_request_and_connect_descriptor() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _enter = runtime.enter();
    let registry = Arc::new(PrimSocketRegistry::new(
        dreamvm_term::VmIdentityDomain::new(),
    ));
    registry.bind_process_liveness(Arc::new(|_| true));
    let inbox = Arc::new(NativeMessageInbox::new());
    let owner = test_pid(&registry, 65);
    let socket = selected_bound_udp(&registry, &inbox, &owner);
    let slot = registry.get(&selected_test_key(&socket)).unwrap();
    let (handle, key) = selected_test_ref(&registry);
    let previous = match admit_writer_ref(&slot, key, handle, owner.clone()) {
        QueueAdmission::Active(registration) => registration,
        _ => panic!("initial writer admission"),
    };
    registry.exit_associations.fail_next_reservation();
    let (retry, retry_key) = selected_test_ref(&registry);
    assert!(matches!(
        admit_writer_ref(&slot, retry_key, retry, owner.clone()),
        QueueAdmission::SystemLimit
    ));
    assert_eq!(slot.write_queue.lock().unwrap().current, Some(key));
    assert!(Arc::ptr_eq(
        slot.pending_send.lock().unwrap().get(&key).unwrap(),
        &previous
    ));
    assert!(matches!(
        *previous.state.lock().unwrap(),
        SelectRegistrationState::Armed
    ));
    assert!(!slot.pending_send.lock().unwrap().contains_key(&retry_key));

    set_current_prim_socket_registry(Arc::clone(&registry));
    async_bif::set_current_pid(owner.clone());
    let connector = selected_test_open(&registry, false);
    let connector_slot = registry.get(&selected_test_key(&connector)).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (connect_handle, _) = selected_test_ref(&registry);
    registry.exit_associations.fail_next_reservation();
    assert_eq!(
        selected_test_connect(
            &registry,
            connector,
            connect_handle,
            listener.local_addr().unwrap()
        ),
        SocketTestReply::Error("system_limit".into(), None),
    );
    assert!(matches!(
        *connector_slot.state.lock().unwrap(),
        SockState::Raw(_)
    ));
    assert!(connector_slot.pending_connect.lock().unwrap().is_empty());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(registry.close_owned_by(&owner), 2);
    async_bif::clear_current_pid();
    clear_current_prim_socket_registry();
}

#[test]
fn indexed_snapshot_refusal_runs_complete_operation_and_controller_cleanup() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _enter = runtime.enter();
    let registry = Arc::new(PrimSocketRegistry::new(
        dreamvm_term::VmIdentityDomain::new(),
    ));
    registry.bind_process_liveness(Arc::new(|_| true));
    let inbox = Arc::new(NativeMessageInbox::new());
    let controller = test_pid(&registry, 66);
    let requestor = test_pid(&registry, 67);
    let socket = selected_bound_udp(&registry, &inbox, &controller);
    let key = selected_test_key(&socket);
    let slot = registry.get(&key).unwrap();
    let (handle, handle_key) = selected_test_ref(&registry);
    // Deliberately omit the derived ticket: index-only selection would miss
    // this actual pending reader and fail the following cleanup assertions.
    let retained = match admit_operation_ref(
        &slot.read_queue,
        &slot.pending_recv,
        handle_key,
        handle,
        requestor.clone(),
        None,
    ) {
        QueueAdmission::Active(registration) => registration,
        _ => panic!("first reader admission"),
    };
    assert!(
        registry
            .exit_associations
            .try_keys(&requestor)
            .unwrap()
            .is_empty()
    );
    registry.exit_associations.fail_next_snapshots(1);
    assert_eq!(registry.close_owned_by(&requestor), 0);
    assert!(slot.pending_recv.lock().unwrap().is_empty());
    assert!(slot.read_queue.lock().unwrap().current.is_none());
    assert!(matches!(
        *retained.state.lock().unwrap(),
        SelectRegistrationState::Cancelled
    ));
    registry.exit_associations.fail_next_snapshots(2);
    assert_eq!(registry.close_owned_by(&controller), 1);
    assert!(registry.get(&key).is_none());
    assert!(registry.closed_info(&key).is_some());
    // Both phase faults were consumed; no injected failure remains here.
    assert!(
        registry
            .exit_associations
            .try_keys(&controller)
            .unwrap()
            .is_empty()
    );
}
