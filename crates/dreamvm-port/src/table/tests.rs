use super::*;

#[test]
fn selected_trace_batch_rejects_another_vm_command_authority() {
    let mut first = PortTable::new(VmIdentityDomain::new());
    let mut second = PortTable::new(VmIdentityDomain::new());
    first.io_accounting = Arc::new(IoAccounting::new());
    second.io_accounting = Arc::new(IoAccounting::new());
    let first_owner = make_pid(&first, 1);
    let second_owner = make_pid(&second, 1);
    let first_port = first.register_ram_file(true, first_owner).unwrap();
    let second_port = second.register_ram_file(true, second_owner).unwrap();
    assert_eq!(
        first.require_local_port(&first_port).unwrap(),
        second.require_local_port(&second_port).unwrap()
    );
    let mut batch = first
        .prepare_selected_trace_port_batch(vec![(first_port, vec![131, 97, 1])])
        .unwrap();
    let first_io = Arc::clone(&first.io_accounting);
    let second_io = Arc::clone(&second.io_accounting);
    let command = [1, 0, 0, 0, 3];
    let mut prepared = second
        .prepare_ram_file_command(&second_port, &command)
        .unwrap()
        .unwrap();
    assert_eq!(
        batch.commit_next_in(&mut prepared.trace_commit_authority()),
        Some(false)
    );
    assert_eq!(first_io.totals(), (0, 0));
    assert_eq!(second_io.totals(), (0, 0));
    let (_, sources) = prepared.commit();
    sources
        .retire()
        .expect("original callback sources retire after the table loan");
    assert_eq!(first_io.totals(), (0, 0));
    assert_eq!(second_io.totals(), (0, command.len() as u64));
    assert_eq!(second.pending_messages.load(Ordering::Relaxed), 1);
}

#[test]
fn selected_ram_trace_precedes_prepared_command_without_publishing_it() {
    for commit_command in [false, true] {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port = table.register_ram_file(true, owner).expect("RAM port");
        let accounting = Arc::clone(&table.io_accounting);
        let baseline = accounting.totals().1;
        let mut traces = table
            .prepare_selected_trace_port_batch(vec![(port.clone(), vec![131, 97, 1])])
            .expect("admit same-driver trace");
        let command = [1, 0, 0, 0, 3];
        let mut prepared = table
            .prepare_ram_file_command(&port, &command)
            .expect("prepare open")
            .expect("RAM driver");
        assert_eq!(accounting.totals().1, baseline);
        assert_eq!(
            traces.commit_next_in(&mut prepared.trace_commit_authority()),
            Some(true)
        );
        assert_eq!(accounting.totals().1, baseline + 3);
        assert_eq!(prepared.table.pending_messages.load(Ordering::Relaxed), 0);
        assert_eq!(
            prepared.table.ram_files[&prepared.port_id].0.pending_len(),
            0
        );
        if commit_command {
            let (_, sources) = prepared.commit();
            sources
                .retire()
                .expect("original callback sources retire after the table loan");
            assert_eq!(accounting.totals().1, baseline + 3 + command.len() as u64);
            assert_eq!(table.pending_messages.load(Ordering::Relaxed), 1);
            assert_eq!(table.ram_files.values().next().unwrap().0.pending_len(), 1);
        } else {
            drop(prepared);
            assert_eq!(accounting.totals().1, baseline + 3);
            assert_eq!(table.pending_messages.load(Ordering::Relaxed), 0);
            assert_eq!(table.ram_files.values().next().unwrap().0.pending_len(), 0);
        }
    }
}

#[test]
fn selected_ram_command_profiles_only_committed_callback() {
    use std::sync::atomic::AtomicU64;

    let mut table = PortTable::new(VmIdentityDomain::new());
    let sequence = Arc::new(AtomicU64::new(0));
    table.bind_selected_port_profile_timestamp(
        Arc::new(move || {
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            ))
        }),
        Arc::new(|_| {}),
    );
    let journal = Arc::clone(&table.profile_activity);
    let owner = make_pid(&table, 1);
    let port = table
        .register_ram_file(true, owner)
        .expect("local RAM port");
    let command = [1, 0, 0, 0, 3];
    let abandoned = table
        .prepare_ram_file_command(&port, &command)
        .expect("prepare open command")
        .expect("RAM driver");
    assert!(journal.front().is_none());
    drop(abandoned);
    assert!(table.selected_port_profile_front().is_none());

    let prepared = table
        .prepare_ram_file_command(&port, &command)
        .expect("prepare command again")
        .expect("RAM driver");
    let (captured, sources) = prepared.commit();
    assert!(captured);
    sources
        .retire()
        .expect("callback sources retire after the table loan");
    let active = table.selected_port_profile_front().expect("active edge");
    assert_eq!(active.port, port);
    assert!(active.active);
    table.selected_port_profile_pop();
    let inactive = table.selected_port_profile_front().expect("inactive edge");
    assert_eq!(inactive.port, port);
    assert!(!inactive.active);
    assert!(active.sequence < inactive.sequence);
    table.selected_port_profile_pop();
    assert!(table.selected_port_profile_front().is_none());
}

fn local_handle() -> tokio::runtime::Handle {
    use std::sync::OnceLock;
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"));
    rt.handle().clone()
}

fn make_pid(table: &PortTable, n: u32) -> DreamPid {
    table
        .identity_domain()
        .mint_pid(n, 0)
        .expect("valid test pid")
}

#[test]
fn classic_pending_rollback_retains_original_authority_after_vm_sealing() {
    let domain = VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let mut table = PortTable::new(domain.clone());
    let monitors = Arc::new(dreamvm_bif_inet::InetMonitorRegistry::new_in_domain(
        domain.clone(),
    ));
    let deliveries =
        Arc::new(dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain.clone()));
    table.fail_next_port_data_reservation = true;
    assert!(matches!(
        table.prepare_classic_port_admission(
            make_pid(&table, 1),
            Arc::clone(&monitors),
            Arc::clone(&deliveries)
        ),
        Err(crate::ResidentPortOpenError::SystemLimit)
    ));
    assert!(table.classic_ports.is_empty());
    assert!(table.port_data.is_empty());
    let mut overlapping = table
        .prepare_classic_port_admission(
            make_pid(&table, 2),
            Arc::clone(&monitors),
            Arc::clone(&deliveries),
        )
        .expect("overlapping pending data seat");
    let mut admission = table
        .prepare_classic_port_admission(make_pid(&table, 1), monitors, deliveries)
        .expect("original pending seat");
    assert_eq!(table.classic_ports.len(), 2);
    assert!(
        table
            .classic_port_locator(admission.port())
            .unwrap()
            .is_none()
    );
    assert_eq!(table.port_data.len(), 2);
    assert!(
        table
            .selected_port_data_plan(admission.port())
            .unwrap()
            .is_none()
    );
    assert!(!table.remove_port(admission.port()).unwrap().removed);
    assert_eq!(table.port_data.len(), 2);
    drop(runtime);
    assert!(table.classic_admission_key(&admission).is_err());
    let mut foreign = PortTable::new(domain);
    assert!(
        foreign
            .rollback_classic_port_admission(&mut admission)
            .is_err()
    );
    assert_eq!(table.classic_ports.len(), 2);
    table
        .rollback_classic_port_admission(&mut admission)
        .unwrap();
    assert_eq!(table.classic_ports.len(), 1);
    assert_eq!(table.port_data.len(), 1);
    assert!(admission.retired_backend_data.is_some());
    table
        .rollback_classic_port_admission(&mut overlapping)
        .unwrap();
    assert!(table.classic_ports.is_empty());
    assert!(table.port_data.is_empty());
    overlapping.retire().unwrap();
    assert!(admission.live_reservation.is_none());
    assert!(
        table
            .rollback_classic_port_admission(&mut admission)
            .is_err()
    );
    admission.retire().unwrap();
}

fn echo_config() -> PortConfig {
    PortConfig {
        program: "/bin/echo".to_string(),
        args: vec!["hello".to_string()],
        binary_mode: true,
        ..Default::default()
    }
}

fn cat_config() -> PortConfig {
    PortConfig {
        program: "/bin/cat".to_string(),
        binary_mode: true,
        ..Default::default()
    }
}

fn make_ref(table: &PortTable, n: u32) -> DreamRef {
    table
        .identity_domain()
        .mint_ref([n, 0, 0])
        .expect("valid test ref")
}

fn take_test_monitor_downs(table: &mut PortTable) -> Vec<PortMonitorDown> {
    {
        let mut guard = table.guard_monitor_downs();
        let mut downs = Vec::new();
        while let Some(down) = guard.commit_front() {
            downs.push(down);
        }
        downs
    }
}

fn take_test_port_messages(table: &mut PortTable) -> Vec<(DreamPort, DreamPid, PortMessage)> {
    table
        .stage_selected_port_deliveries()
        .expect("test port-delivery staging");
    let mut messages = Vec::new();
    loop {
        let Some(mut delivery) = table.take_selected_port_delivery_front() else {
            break;
        };
        if delivery.is_read_episode() {
            loop {
                let live = table
                    .prepare_selected_read_episode(&mut delivery)
                    .expect("prepare original test read");
                if !live {
                    delivery
                        .retire()
                        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
                    break;
                }
                let (port, owner, _, _, message) = delivery.parts();
                if !matches!(message, PortMessage::ReadProgress) {
                    messages.push((
                        port.clone(),
                        owner.clone(),
                        message.clone_delivery().expect("actual prepared output"),
                    ));
                }
                if !delivery.advance_read_episode() {
                    delivery
                        .retire_completed()
                        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
                    break;
                }
            }
        } else {
            let (port, owner, _, _, message) = delivery.into_parts();
            messages.push((port, owner, message));
        }
    }
    messages
}

fn take_test_busy_suspends(table: &mut PortTable) -> Vec<(DreamPid, DreamPort)> {
    {
        let mut guard = table.guard_busy_suspends();
        let mut events = Vec::new();
        while guard.front().is_some() {
            if !guard.front_recipients_frozen() {
                guard.freeze_front_recipients(Vec::new());
            }
            while guard.next_front_recipient().is_some() {
                guard.mark_front_recipient_delivered();
            }
            let event = guard
                .commit_front()
                .expect("an empty frozen recipient set is complete");
            events.push(event);
        }
        events
    }
}

fn close_owned_fixture_ports(
    table: &mut PortTable,
    owner: &DreamPid,
) -> Result<Vec<(DreamPort, DreamPid)>, PortIdentityError> {
    let mut closed = Vec::new();
    while let Some(port) = table.shutdown_next_port(Some(owner))? {
        let prepared = table
            .prepare_port_close(&port)?
            .expect("original fixture Port");
        let (source, _) = prepared.commit(&normal_owned_down_reason());
        let (port, owner, data) = source.into_parts();
        data.retire().expect("original fixture data retires");
        closed.push((port, owner));
    }
    Ok(closed)
}

/// `add_port_monitor` records observers a live port; `port_monitored_by`
/// lists them in insertion order; `remove_port_monitor` drops one.
#[test]
fn port_monitor_add_readback_remove() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let port_id = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open_port");
    let (a, b) = (make_pid(&table, 2), make_pid(&table, 3));
    assert!(
        table
            .add_port_monitor(
                &port_id,
                PortMonitor {
                    mref: make_ref(&table, 1),
                    observer: a.clone(),
                    name: None
                }
            )
            .expect("local monitor")
    );
    assert!(
        table
            .add_port_monitor(
                &port_id,
                PortMonitor {
                    mref: make_ref(&table, 2),
                    observer: b.clone(),
                    name: None
                }
            )
            .expect("local monitor")
    );
    assert_eq!(
        table.port_monitored_by(&port_id).expect("local port"),
        vec![a.clone(), b.clone()]
    );

    assert!(
        table
            .remove_port_monitor(&port_id, &make_ref(&table, 1))
            .expect("local identities")
            .is_some()
    );
    assert_eq!(
        table.port_monitored_by(&port_id).expect("local port"),
        vec![b]
    );
    // Removing an unknown ref is a no-op.
    assert!(
        table
            .remove_port_monitor(&port_id, &make_ref(&table, 999))
            .expect("local identities")
            .is_none()
    );

    // Monitoring a dead port id is refused (caller then delivers noproc).
    let dead = table
        .identity_domain()
        .mint_port(9_999)
        .expect("valid test port");
    assert!(
        !table
            .add_port_monitor(
                &dead,
                PortMonitor {
                    mref: make_ref(&table, 5),
                    observer: a,
                    name: None
                }
            )
            .expect("local identities")
    );
    let _ = table.close_port(&port_id);
}

#[test]
fn selected_close_retains_one_reason_for_fifo_monitor_downs() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let port = table
        .open_port(&cat_config(), owner.clone(), &handle)
        .expect("open selected port");
    for ordinal in [7, 8] {
        table
            .add_port_monitor(
                &port,
                PortMonitor {
                    mref: make_ref(&table, ordinal),
                    observer: observer.clone(),
                    name: None,
                },
            )
            .expect("local monitor identities");
    }
    let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"));

    let prepared = table
        .prepare_port_close(&port)
        .expect("local Port")
        .expect("live original Port");
    let (closed, _) = prepared.commit(&reason);
    closed
        .retire_port_data()
        .expect("original close sources retire");
    drop(reason);
    let downs = take_test_monitor_downs(&mut table);
    assert_eq!(downs.len(), 2);
    assert_eq!(downs[0].mref, make_ref(&table, 7));
    assert_eq!(downs[1].mref, make_ref(&table, 8));
    for down in downs {
        assert_eq!(
            down.reason
                .as_portable_atom()
                .map(erly_symbols::Atom::as_str),
            Some("boom")
        );
    }
}

#[test]
fn selected_monitor_down_guard_restores_uncommitted_front() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let port = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open selected port");
    let mref = make_ref(&table, 17);
    table
        .add_port_monitor(
            &port,
            PortMonitor {
                mref: mref.clone(),
                observer: observer.clone(),
                name: None,
            },
        )
        .expect("local monitor identities");
    let receipt = PortOwnerExitReceipt::new(Arc::clone(table.data_notify()));
    receipt.bind_target(table.data_notify());
    let mut retained = table
        .prepare_trace_monitor_down_retention(&port)
        .expect("original close suffix storage");
    let checkpoint = table.monitor_down_checkpoint();
    table.close_port(&port).expect("local port");
    table.withdraw_trace_monitor_down_suffix(checkpoint, &mut retained);
    retained.fence_owner_exit(&receipt);
    assert_eq!(
        table.pending_monitor_down_credits.load(Ordering::Acquire),
        1
    );
    let original_capacity = table.pending_monitor_downs.capacity();
    let mut later_refs = Vec::new();
    // Consume all physically free seats and admit one further immediate
    // DOWN while the original close suffix still owns its queue credit.
    for index in 0..original_capacity {
        let later = make_ref(
            &table,
            100 + u32::try_from(index).expect("fixture queue coordinate"),
        );
        table
            .prepare_port_monitor_noproc(
                observer.clone(),
                later.clone(),
                PortDownObject::Handle(port.clone()),
            )
            .expect("later immediate DOWN admission")
            .commit();
        later_refs.push(later);
    }
    assert!(table.pending_monitor_downs.capacity() - table.pending_monitor_downs.len() >= 1);
    let capacity = table.pending_monitor_downs.capacity();
    table.restore_trace_monitor_down_suffix(&mut retained);
    assert_eq!(
        table.pending_monitor_downs.capacity(),
        capacity,
        "restoration never allocates"
    );
    assert_eq!(
        table.pending_monitor_down_credits.load(Ordering::Acquire),
        0
    );
    retained
        .retire()
        .expect("empty original suffix source retirement");
    // The immediate notifications retain their own refs and order; the
    // original close DOWN still retains its original owner-exit fence.
    for expected in later_refs {
        let down = table
            .guard_monitor_downs()
            .commit_front()
            .expect("later immediate DOWN");
        assert_eq!(down.mref, expected);
        down.retire().expect("immediate DOWN retirement");
    }
    receipt.settle();
    assert!(receipt.is_settled());
    assert_eq!(table.is_port_open(&port), Ok(false));

    {
        let guard = table.guard_monitor_downs();
        assert_eq!(guard.front().expect("queued DOWN").mref, mref);
        assert!(
            guard.publishable_front().is_none(),
            "target close acknowledgement cannot publish Port DOWN before process DOWN"
        );
    }
    assert!(
        table.guard_monitor_downs().publishable_front().is_none(),
        "dropping the borrowing guard preserves the same publication gate"
    );
    receipt.release_downs();
    let mut guard = table.guard_monitor_downs();
    assert_eq!(
        guard
            .publishable_front()
            .expect("released original DOWN")
            .mref,
        mref
    );
    assert_eq!(guard.commit_front().expect("commit exact front").mref, mref);
    assert!(guard.is_empty());
}

#[test]
fn selected_delivery_guard_reserves_before_withdrawal_and_keeps_fifo() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let port = table
        .register_ram_file(true, owner.clone())
        .expect("local owner");
    table.write(&port, &[2]).expect("queue ram-file reply");
    assert!(table.has_pending_messages());

    table.fail_next_port_delivery_reservation = true;
    assert!(matches!(
        table.guard_port_deliveries(),
        Err(PortIdentityError::Storage)
    ));
    assert!(
        table.has_pending_messages(),
        "reserve rejection must leave the ram-file reply installed"
    );

    {
        let guard = table.guard_port_deliveries().expect("stage exact reply");
        let (front_port, front_owner, _binary_mode, _owner_linked, message) =
            guard.front().expect("one guarded delivery").parts();
        assert_eq!(front_port, &port);
        assert_eq!(front_owner, &owner);
        assert!(matches!(message, PortMessage::RamReply(_)));
    }
    let delivery = {
        let mut guard = table
            .guard_port_deliveries()
            .expect("uncommitted front remains staged");
        let delivery = guard.commit_front().expect("commit exact front");
        assert_eq!(delivery.parts().0, &port);
        assert!(guard.is_empty());
        delivery
    };
    drop(delivery);
    assert!(!table.has_pending_messages());

    let next_owner = make_pid(&table, 2);
    let prepared = table
        .prepare_port_bang_connect(&port, &owner, next_owner)
        .expect("local original identities")
        .expect("live original owner");
    assert_eq!(
        table.pending_port_delivery_credits.load(Ordering::Acquire),
        1
    );
    let replies = table.pending_port_deliveries.capacity();
    for _ in 0..replies {
        table.write(&port, &[2]).expect("actual RAM callback reply");
    }
    {
        let _guard = table
            .guard_port_deliveries()
            .expect("admit replies without spending Connected capacity");
    }
    assert!(table.pending_port_deliveries.capacity() > table.pending_port_deliveries.len());
    let admitted_capacity = table.pending_port_deliveries.capacity();
    let _ = prepared
        .commit(&mut table)
        .unwrap_or_else(|_| panic!("live original owner"));
    assert_eq!(
        table.pending_port_deliveries.capacity(),
        admitted_capacity,
        "accepted Connected appends without growth"
    );
    assert_eq!(
        table.pending_port_delivery_credits.load(Ordering::Acquire),
        0
    );
    let mut retired = Vec::new();
    {
        let mut guard = table
            .guard_port_deliveries()
            .expect("same original delivery queue");
        for _ in 0..replies {
            let reply = guard.commit_front().expect("actual earlier RAM reply");
            assert!(matches!(reply.message, PortMessage::RamReply(_)));
            retired.push(reply);
        }
        let connected = guard
            .commit_front()
            .expect("accepted Connected follows staged replies");
        assert!(matches!(connected.message, PortMessage::Connected));
        retired.push(connected);
        assert!(guard.is_empty());
    }
    drop(retired);
    let current_owner = table.owner_snapshot(&port).unwrap().unwrap();
    let canceled = table
        .prepare_port_bang_connect(&port, &current_owner, owner.clone())
        .expect("local original identities")
        .expect("live current owner");
    assert_eq!(
        table.pending_port_delivery_credits.load(Ordering::Acquire),
        1
    );
    drop(canceled);
    assert_eq!(
        table.pending_port_delivery_credits.load(Ordering::Acquire),
        0
    );
    assert!(table.pending_port_deliveries.is_empty());

    let closed = table
        .close_port(&port)
        .expect("local port")
        .expect("ram-file port remains live");
    drop(closed);
}

#[test]
fn selected_close_reservation_failure_preserves_each_live_source() {
    enum CloseKind {
        Explicit,
        Natural,
    }

    let handle = local_handle();
    for kind in [CloseKind::Explicit, CloseKind::Natural] {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let port = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open selected port");
        let mref = make_ref(&table, 19);
        table
            .add_port_monitor(
                &port,
                PortMonitor {
                    mref: mref.clone(),
                    observer,
                    name: None,
                },
            )
            .expect("local monitor identities");
        table.fail_next_monitor_down_reservation = true;

        let error = match kind {
            CloseKind::Explicit => match table.close_port(&port) {
                Err(error) => error,
                Ok(_) => panic!("explicit close mutated despite reserve failure"),
            },
            CloseKind::Natural => match table.remove_port(&port) {
                Err(error) => error,
                Ok(_) => panic!("natural close mutated despite reserve failure"),
            },
        };
        assert_eq!(error, PortIdentityError::Storage);
        assert_eq!(table.is_port_open(&port), Ok(true));
        assert!(table.owner_linked(&port).expect("local live port"));
        assert_eq!(
            table.port_monitored_by(&port).expect("live monitor set"),
            vec![make_pid(&table, 2)]
        );
        assert!(table.guard_monitor_downs().is_empty());
    }
}

#[test]
fn selected_halt_retires_preexisting_and_new_close_downs() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let port = table
        .register_ram_file(true, owner.clone())
        .expect("open selected RAM-file port");
    table
        .add_port_monitor(
            &port,
            PortMonitor {
                mref: make_ref(&table, 61),
                observer: observer.clone(),
                name: None,
            },
        )
        .expect("install live selected port monitor");
    table.pending_monitor_downs.push_back(PortMonitorDown {
        owner_exit_receipt: None,
        observer,
        mref: make_ref(&table, 60),
        object: PortDownObject::Name(AtomIndex::pack(erly_symbols::Atom::known("old_port"), 0, 0)),
        reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("old_reason")),
    });

    let (closed, _) = table
        .prepare_port_close(&port)
        .expect("local Port")
        .expect("live fixture Port")
        .commit(&normal_owned_down_reason());
    closed
        .retire_port_data()
        .expect("original close sources retire");
    assert_eq!(table.pending_monitor_downs.len(), 2);

    assert!(table.shutdown_retire_monitor_downs().is_none());
    assert!(table.guard_monitor_downs().is_empty());
}

#[test]
fn selected_shutdown_owner_close_bypasses_refusal_and_retires_indexes() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let marker = std::env::temp_dir().join(format!(
        "dreamvm-owner-close-no-entered-runtime-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let os_config = PortConfig {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "read _ || :; printf closed > \"$DREAM_PORT_CLOSE_MARKER\"".to_string(),
        ],
        env: vec![(
            "DREAM_PORT_CLOSE_MARKER".to_string(),
            Some(marker.to_string_lossy().into_owned()),
        )],
        binary_mode: true,
        ..PortConfig::default()
    };
    let os_port = table
        .open_port(&os_config, owner.clone(), &handle)
        .expect("open selected shutdown OS port");
    let ram_port = table
        .register_ram_file(true, owner.clone())
        .expect("open selected shutdown RAM-file port");
    for (ordinal, port) in [(51, &os_port), (52, &ram_port)] {
        table
            .add_port_monitor(
                port,
                PortMonitor {
                    mref: make_ref(&table, ordinal),
                    observer: observer.clone(),
                    name: None,
                },
            )
            .expect("monitor selected shutdown port");
        let data = OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown_port_data"));
        match table
            .set_port_data_owned(port, data)
            .expect("install selected shutdown port data")
        {
            SelectedPortDataSet::Stored(update) => {
                update.retire().expect("empty displaced data retires")
            }
            SelectedPortDataSet::Missing(_) => {
                panic!("selected shutdown port remains live")
            }
        }
        table
            .drop_owner_link(port)
            .expect("selected shutdown owner link");
    }
    table.fail_next_monitor_down_reservation_for_test();
    assert!(
        tokio::runtime::Handle::try_current().is_err(),
        "the shutdown proof must run without an entered Tokio runtime"
    );

    let mut retired = 0_usize;
    let incident = table
        .shutdown_close_ports_for_owner(&owner, |closed| {
            retired += 1;
            assert!(closed.has_port_data());
            closed.finish().expect("original shutdown sources retire");
        })
        .expect("shutdown closes one exact local owner without reserving");

    assert!(incident.is_none());
    assert_eq!(retired, 2);
    for port in [&os_port, &ram_port] {
        assert_eq!(table.is_port_open(port), Ok(false));
        let key = port
            .local_parts(table.identity_domain())
            .expect("selected test port is local");
        assert!(!table.port_data.contains_key(&key));
        assert!(table.id_gen.selected_port_links(key).unwrap().is_empty());
        assert!(!table.monitored_by.contains_key(&key));
    }
    assert!(table.guard_monitor_downs().is_empty());
    assert!(
        table.fail_next_monitor_down_reservation,
        "shutdown must not spend ordinary DOWN reservation"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !marker.is_file() {
        assert!(
            std::time::Instant::now() < deadline,
            "admitting-runtime close left the OS child waiting for command EOF"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read_to_string(&marker).expect("read selected close marker"),
        "closed"
    );
    let _ = std::fs::remove_file(marker);
}

#[test]
fn selected_shutdown_finishes_later_ports_after_close_panic() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let first = table
        .open_port(&cat_config(), owner.clone(), &handle)
        .expect("open first selected OS port");
    let second = table
        .open_port(&cat_config(), owner.clone(), &handle)
        .expect("open second selected OS port");
    let ram = table
        .register_ram_file(true, owner.clone())
        .expect("open selected RAM-file port");
    for (ordinal, port) in [(61, &first), (62, &second), (63, &ram)] {
        table
            .add_port_monitor(
                port,
                PortMonitor {
                    mref: make_ref(&table, ordinal),
                    observer: observer.clone(),
                    name: None,
                },
            )
            .expect("monitor selected panic-completion port");
    }
    table.fail_next_shutdown_port_close_for_test();

    let mut retired = 0;
    let incident = table
        .shutdown_close_ports_for_owner(&owner, |closed| {
            closed.finish().expect("original shutdown sources retire");
            retired += 1;
        })
        .expect("exact local owner");
    assert!(incident.is_some());
    assert_eq!(retired, 3);
    for port in [&first, &second, &ram] {
        assert_eq!(table.is_port_open(port), Ok(false));
    }
    assert!(table.guard_monitor_downs().is_empty());
}

#[test]
fn selected_bang_close_preserves_then_retires_exact_terminal_sources() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let port = table
        .register_ram_file(true, owner.clone())
        .expect("register selected port");
    let monitor_ref = make_ref(&table, 41);
    table
        .add_port_monitor(
            &port,
            PortMonitor {
                mref: monitor_ref.clone(),
                observer: observer.clone(),
                name: None,
            },
        )
        .expect("monitor selected port");
    let data = OwnedTerm::portable_atom(erly_symbols::Atom::known("opaque_port_data"));
    match table
        .set_port_data_owned(&port, data)
        .expect("selected port data")
    {
        SelectedPortDataSet::Stored(update) => {
            update.retire().expect("empty displaced data retires")
        }
        SelectedPortDataSet::Missing(_) => panic!("registered port remains live"),
    }

    table.fail_next_monitor_down_reservation = true;
    assert!(matches!(
        table.prepare_port_bang_close(&port, &owner),
        Err(PortIdentityError::Storage)
    ));
    assert_eq!(table.is_port_open(&port), Ok(true));
    assert!(
        table
            .guard_port_deliveries()
            .expect("delivery guard")
            .is_empty()
    );
    assert!(table.guard_monitor_downs().is_empty());

    let prepared = table
        .prepare_port_bang_close(&port, &owner)
        .expect("local selected identities")
        .expect("selected port remains live");
    assert_eq!(prepared.port(), &port);
    assert_eq!(prepared.links(), std::slice::from_ref(&owner));
    drop(prepared);
    assert_eq!(table.is_port_open(&port), Ok(true));

    let normal = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
    let mut prepared = table
        .prepare_port_bang_close(&port, &owner)
        .expect("local selected identities")
        .expect("selected port remains live");
    let acknowledgement = prepared.defer_closed_delivery();
    let (closed, _profiled) = prepared.commit(&normal);
    assert!(table.pending_port_deliveries.is_empty());
    assert_eq!(
        table.pending_port_delivery_credits.load(Ordering::Acquire),
        1
    );
    let (closed_port, closed_owner, port_data) = closed.into_parts();
    assert_eq!(closed_port, port);
    assert_eq!(closed_owner, owner);
    assert_eq!(
        port_data
            .as_ref()
            .and_then(OwnedTerm::as_portable_atom)
            .map(erly_symbols::Atom::as_str),
        Some("opaque_port_data")
    );
    drop(port_data);
    assert_eq!(table.is_port_open(&port), Ok(false));
    assert!(
        table
            .prepare_port_bang_close(&port, &owner)
            .expect("local selected identities")
            .is_none(),
        "a disappeared port cannot replay its close"
    );

    acknowledgement.commit(&mut table);
    assert_eq!(
        table.pending_port_delivery_credits.load(Ordering::Acquire),
        0
    );
    {
        let mut deliveries = table.guard_port_deliveries().expect("delivery guard");
        let delivery = deliveries
            .commit_front()
            .expect("one close acknowledgement");
        let (delivery_port, delivery_owner, _, owner_linked, message) = delivery.into_parts();
        assert_eq!(delivery_port, port);
        assert_eq!(delivery_owner, owner);
        assert!(!owner_linked);
        assert!(matches!(message, PortMessage::Closed));
        assert!(deliveries.is_empty());
    }

    let mut downs = table.guard_monitor_downs();
    let down = downs.commit_front().expect("one exact monitor DOWN");
    assert_eq!(down.mref, monitor_ref);
    assert_eq!(down.observer, observer);
    assert_eq!(
        down.reason
            .as_portable_atom()
            .map(erly_symbols::Atom::as_str),
        Some("normal")
    );
    down.retire().expect("monitor reason retires contained");
    assert!(downs.is_empty());
}

#[test]
fn selected_nonbusy_send_returns_its_source_without_waiting_for_host_io() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let port = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open selected port");

    let write = {
        let _guard = handle.enter();
        table.write_owned_return(
            &port,
            b"accepted".to_vec(),
            crate::SelectedPortWriteReturn::Owned(OwnedTerm::portable_atom(
                erly_symbols::Atom::known("immediate_return"),
            )),
        )
    };
    let Ok(write) = write else {
        panic!("nonbusy selected send is accepted")
    };
    assert!(!write.suspended);
    let crate::SelectedPortWriteOutcome::Return(
        dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
            crate::SelectedPortWriteReturn::Owned(source),
        ),
    ) = write.outcome
    else {
        panic!("nonbusy selected send returns its source immediately")
    };
    assert_eq!(
        source.as_portable_atom().map(erly_symbols::Atom::as_str),
        Some("immediate_return")
    );
    assert!(take_test_busy_suspends(&mut table).is_empty());

    table
        .close_port(&port)
        .expect("selected port close")
        .expect("selected port remains live")
        .retire_port_data()
        .expect("selected port data retires contained");
}

#[test]
fn natural_removal_releases_senders_parked_on_a_busy_os_port() {
    use std::sync::atomic::Ordering;

    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let port = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open selected port");
    let (busy, busy_notify) = {
        let live = table
            .get_mut(&port)
            .expect("selected port identity")
            .expect("selected port remains live");
        live.busy.store(true, Ordering::Release);
        (Arc::clone(&live.busy), Arc::clone(&live.busy_notify))
    };

    // A sender parked in the busy loop is waiting on this notification.
    let released = handle.block_on(async {
        let notified = busy_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        table
            .remove_port(&port)
            .expect("local port")
            .retire_port_data()
            .expect("removed port sources retire contained");
        tokio::time::timeout(std::time::Duration::from_secs(5), notified)
            .await
            .is_ok()
    });
    assert!(
        released,
        "EOF removal must close the command side and wake parked senders, as explicit close does"
    );
    assert!(!busy.load(Ordering::Acquire));
}

#[test]
fn selected_busy_suspend_reservation_failure_preserves_the_return_source() {
    use std::sync::atomic::Ordering;

    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let sender = make_pid(&table, 2);
    let port = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open selected port");
    table
        .get_mut(&port)
        .expect("selected port identity")
        .expect("selected port remains live")
        .busy
        .store(true, Ordering::Release);
    table.fail_next_busy_suspend_reservation = true;
    dreamvm_resources::async_bif::set_current_pid(sender);
    let result = table.write_owned_return(
        &port,
        b"not-accepted".to_vec(),
        crate::SelectedPortWriteReturn::Owned(OwnedTerm::portable_atom(erly_symbols::Atom::known(
            "return_source",
        ))),
    );
    dreamvm_resources::async_bif::clear_current_pid();

    let Err((_error, crate::SelectedPortWriteReturn::Owned(source))) = result else {
        panic!("reservation rejection returns the exact selected source")
    };
    assert_eq!(
        source.as_portable_atom().map(erly_symbols::Atom::as_str),
        Some("return_source")
    );
    assert!(take_test_busy_suspends(&mut table).is_empty());
    assert_eq!(
        table
            .info_snapshot(&port)
            .expect("selected port identity")
            .expect("selected port remains live")
            .output_bytes,
        0,
        "the child-input write is not accepted before monitor storage exists"
    );
    table
        .close_port(&port)
        .expect("selected port close")
        .expect("selected port remains live")
        .retire_port_data()
        .expect("selected port data retires contained");
}

#[test]
fn selected_command_policy_samples_busy_once_and_preserves_nosuspend() {
    use std::sync::atomic::Ordering;

    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let sender = make_pid(&table, 2);
    let port = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open selected port");
    table
        .get_mut(&port)
        .expect("selected port identity")
        .expect("selected port remains live")
        .busy
        .store(true, Ordering::Release);

    let admission = table
        .write_owned_command_policy(
            &port,
            b"not-accepted".to_vec(),
            crate::ResidentPortCommandPolicy {
                force: false,
                nosuspend: true,
            },
        )
        .expect("nosuspend returns a scalar answer");
    assert!(matches!(
        admission,
        crate::ResidentPortCommandAdmission::Busy
    ));
    assert_eq!(
        table
            .info_snapshot(&port)
            .expect("selected port identity")
            .expect("selected port remains live")
            .output_bytes,
        0
    );
    assert!(take_test_busy_suspends(&mut table).is_empty());

    dreamvm_resources::async_bif::set_current_pid(sender.clone());
    let admission = {
        let _guard = handle.enter();
        table.write_owned_command_policy(
            &port,
            b"accepted-after-drain".to_vec(),
            crate::ResidentPortCommandPolicy::default(),
        )
    }
    .expect("ordinary busy command parks");
    dreamvm_resources::async_bif::clear_current_pid();
    let crate::ResidentPortCommandAdmission::Write(write) = admission else {
        panic!("ordinary busy command cannot return nosuspend")
    };
    assert!(write.suspended);
    assert!(matches!(
        write.outcome,
        crate::SelectedPortWriteOutcome::Command(
            dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(_)
        )
    ));
    assert_eq!(
        take_test_busy_suspends(&mut table),
        vec![(sender, port.clone())]
    );

    table
        .close_port(&port)
        .expect("selected port close")
        .expect("selected port remains live")
        .retire_port_data()
        .expect("selected port data retires contained");
}

#[test]
fn selected_command_force_distinguishes_live_driver_from_dead_port() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let port = table
        .register_ram_file(true, owner)
        .expect("register selected RAM-file port");
    let policy = crate::ResidentPortCommandPolicy {
        force: true,
        nosuspend: false,
    };

    assert!(matches!(
        table.write_owned_command_policy(&port, vec![2], policy),
        Err(crate::ResidentPortCommandError::Notsup)
    ));
    table
        .close_port(&port)
        .expect("selected port close")
        .expect("selected port remains live")
        .retire_port_data()
        .expect("selected port data retires contained");
    assert!(matches!(
        table.write_owned_command_policy(&port, vec![2], policy),
        Err(crate::ResidentPortCommandError::Badarg)
    ));
}

#[test]
fn selected_ram_command_rejection_returns_source_before_pending_accounting() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let port = table
        .register_ram_file(true, owner)
        .expect("register selected RAM-file port");
    let port_id = table
        .require_local_port(&port)
        .expect("selected RAM-file identity");
    table
        .ram_files
        .get_mut(&port_id)
        .expect("selected RAM-file remains live")
        .0
        .fail_next_prepare_for_test(crate::ram_file::RamFilePrepareFault::Buffer);
    let mut command = vec![1_u8];
    command.extend_from_slice(&2_u32.to_be_bytes());
    command.extend_from_slice(b"not-installed");

    let result = table.write_owned_return(
        &port,
        command,
        crate::SelectedPortWriteReturn::Owned(OwnedTerm::portable_atom(erly_symbols::Atom::known(
            "ram_return_source",
        ))),
    );
    let Err((_error, crate::SelectedPortWriteReturn::Owned(source))) = result else {
        panic!("selected RAM-file rejection returns its exact send source")
    };
    assert_eq!(
        source.as_portable_atom().map(erly_symbols::Atom::as_str),
        Some("ram_return_source")
    );
    assert!(!table.has_pending_messages());
    assert_eq!(
        table
            .ram_files
            .get(&port_id)
            .expect("selected RAM-file remains live")
            .0
            .pending_len(),
        0
    );
    table
        .close_port(&port)
        .expect("selected RAM-file close")
        .expect("selected RAM-file remains live")
        .retire_port_data()
        .expect("selected RAM-file data retires contained");
}

#[test]
fn selected_busy_suspend_guard_restores_the_uncommitted_front() {
    use std::sync::atomic::Ordering;

    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let sender = make_pid(&table, 2);
    let port = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open selected port");
    table
        .get_mut(&port)
        .expect("selected port identity")
        .expect("selected port remains live")
        .busy
        .store(true, Ordering::Release);
    dreamvm_resources::async_bif::set_current_pid(sender.clone());
    let write = {
        let _guard = handle.enter();
        table.write(&port, b"accepted")
    };
    dreamvm_resources::async_bif::clear_current_pid();
    assert!(write.expect("selected busy write").suspended);
    let monitor_a = make_pid(&table, 3);
    let monitor_b = make_pid(&table, 4);

    {
        let mut guard = table.guard_busy_suspends();
        assert_eq!(guard.front(), Some(&(sender.clone(), port.clone())));
        assert!(!guard.front_recipients_frozen());
        guard.freeze_front_recipients(vec![monitor_a.clone(), monitor_b.clone()]);
        assert_eq!(guard.next_front_recipient(), Some(&monitor_a));
        guard.mark_front_recipient_delivered();
        assert!(!guard.front_complete());
    }
    {
        let mut guard = table.guard_busy_suspends();
        assert!(guard.front_recipients_frozen());
        assert_eq!(guard.next_front_recipient(), Some(&monitor_b));
        assert_eq!(guard.commit_front(), None);
        guard.mark_front_recipient_delivered();
        assert!(guard.front_complete());
        assert_eq!(guard.commit_front(), Some((sender, port.clone())));
        assert!(guard.is_empty());
    }

    table
        .close_port(&port)
        .expect("selected port close")
        .expect("selected port remains live")
        .retire_port_data()
        .expect("selected port data retires contained");
}

#[test]
fn selected_unlink_reservation_failure_preserves_the_owner_link() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let port = table
        .register_ram_file(true, owner.clone())
        .expect("register selected port");

    table.fail_next_owner_unlink_reservation = true;
    assert!(matches!(
        table.prepare_port_unlink(&port, &owner),
        Err(PortIdentityError::Storage)
    ));
    assert!(table.owner_linked(&port).expect("selected port identity"));

    table
        .prepare_port_unlink(&port, &owner)
        .expect("reserved selected unlink")
        .commit();
    assert!(!table.owner_linked(&port).expect("selected port identity"));
    table
        .close_port(&port)
        .expect("selected port close")
        .expect("selected port remains live")
        .retire_port_data()
        .expect("selected port data retires contained");
}

#[test]
fn selected_owner_unlink_profiles_only_first_committed_removal() {
    use std::sync::atomic::AtomicU64;

    let mut table = PortTable::new(VmIdentityDomain::new());
    let sequence = Arc::new(AtomicU64::new(0));
    table.bind_selected_port_profile_timestamp(
        Arc::new(move || {
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            ))
        }),
        Arc::new(|_| {}),
    );
    let owner = make_pid(&table, 1);
    let other = make_pid(&table, 2);
    let port = table
        .register_ram_file(true, owner.clone())
        .expect("open selected RAM port");

    drop(
        table
            .prepare_port_unlink(&port, &owner)
            .expect("local identities"),
    );
    assert!(table.owner_linked(&port).expect("live port"));
    assert!(table.selected_port_profile_front().is_none());
    assert!(
        !table
            .prepare_port_unlink(&port, &other)
            .expect("local identities")
            .commit()
    );
    assert!(table.selected_port_profile_front().is_none());

    assert!(
        table
            .prepare_port_unlink(&port, &owner)
            .expect("local identities")
            .commit()
    );
    assert!(!table.owner_linked(&port).expect("live port"));
    for expected in [true, false] {
        let edge = table.selected_port_profile_front().expect("unlink edge");
        assert_eq!(edge.port, port);
        assert_eq!(edge.active, expected);
        table.selected_port_profile_pop();
    }
    assert!(
        !table
            .prepare_port_unlink(&port, &owner)
            .expect("local identities")
            .commit()
    );
    assert!(table.selected_port_profile_front().is_none());
}

#[test]
fn selected_monitor_reserves_before_target_half_commit() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let port = table.register_ram_file(true, owner).expect("local owner");
    let mref = make_ref(&table, 7);

    table.fail_next_port_monitor_reservation = true;
    assert!(matches!(
        table.prepare_port_monitor(&port, &observer, &mref),
        Err(PortIdentityError::Storage)
    ));
    assert!(
        table
            .port_monitored_by(&port)
            .expect("local live port")
            .is_empty()
    );

    table
        .prepare_port_monitor(&port, &observer, &mref)
        .expect("local identities")
        .expect("live port")
        .commit(PortMonitor {
            mref: mref.clone(),
            observer: observer.clone(),
            name: None,
        });
    assert_eq!(
        table.port_monitored_by(&port).expect("local live port"),
        vec![observer]
    );
}

#[test]
fn selected_port_slot_reservation_precedes_registration() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    table.fail_next_port_slot_reservation = true;
    assert_eq!(
        table.register_ram_file(true, owner.clone()),
        Err(PortIdentityError::Storage)
    );
    assert!(table.is_empty());
    let port = table
        .register_ram_file(true, owner)
        .expect("retry after reservation succeeds");
    assert_eq!(table.is_port_open(&port), Ok(true));
}

#[test]
fn selected_open_identity_and_host_remain_private_until_commit() {
    let mut table = PortTable::with_vm_resources_and_id_generator_on_home(
        Arc::new(IoAccounting::new()),
        Arc::new(EnvStore::from_host()),
        PortIdGenerator::new(),
        VmIdentityDomain::new(),
        1,
    );
    let identity_domain = table.identity_domain.clone();
    let owner = make_pid(&table, 1);
    let live_on_sibling = table.id_generator();
    table.set_max_ports(1);
    assert_eq!(live_on_sibling.selected_max_ports(), 1);

    let identity = table
        .prepare_selected_port_open(
            crate::ResidentPortOpen::RamFile {
                parallelism: false,
                binary_mode: true,
                name: "ram_file_drv".to_owned(),
            },
            owner.clone(),
        )
        .expect("reserve selected open identity");
    let unpublished = identity.port().clone();
    let unpublished_key = unpublished
        .local_parts(&identity.table.identity_domain)
        .expect("reserved port is local");
    assert_eq!(identity.table.is_port_open(&unpublished), Ok(false));
    assert!(!live_on_sibling.selected_port_is_live(unpublished_key));
    assert_eq!(live_on_sibling.selected_port_count(), 0);
    assert!(
        live_on_sibling
            .selected_port_identities()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        live_on_sibling.selected_port_home(&unpublished, &identity.table.identity_domain),
        None
    );
    assert!(matches!(
        live_on_sibling.reserve_selected_port_live(0),
        Err(crate::ResidentPortOpenError::SystemLimit)
    ));
    let detached = identity.detach();
    let mut same_home_sibling = PortTable::with_vm_resources_and_id_generator_on_home(
        Arc::new(IoAccounting::new()),
        Arc::new(EnvStore::from_host()),
        table.id_generator(),
        identity_domain.clone(),
        1,
    );
    let detached = detached
        .attach(&mut same_home_sibling)
        .err()
        .expect("Home equality cannot consume another table's reservation");
    assert_eq!(
        table.open_slot_credits[SelectedPortSlotKind::Ram as usize].load(Ordering::Acquire),
        1
    );
    assert!(table.at_port_limit());
    drop(detached);
    assert_eq!(
        table.open_slot_credits[SelectedPortSlotKind::Ram as usize].load(Ordering::Acquire),
        0
    );
    assert_eq!(table.is_port_open(&unpublished), Ok(false));
    assert!(!live_on_sibling.selected_port_is_live(unpublished_key));
    assert_eq!(live_on_sibling.selected_port_count(), 0);
    assert!(
        live_on_sibling
            .selected_port_identities()
            .unwrap()
            .is_empty()
    );

    let identity = table
        .prepare_selected_port_open(
            crate::ResidentPortOpen::RamFile {
                parallelism: true,
                binary_mode: true,
                name: "ram_file_drv extra".to_owned(),
            },
            owner,
        )
        .expect("reserve retry identity");
    let port = identity.port().clone();
    let key = port
        .local_parts(&identity.table.identity_domain)
        .expect("prepared port is local");
    let prepared = identity
        .prepare_host(&local_handle())
        .expect("prepare in-VM host");
    assert_eq!(prepared.table.is_port_open(&port), Ok(false));
    assert!(!live_on_sibling.selected_port_is_live(key));
    assert_eq!(
        live_on_sibling.selected_port_home(&port, &identity_domain),
        None
    );
    assert_eq!(live_on_sibling.selected_port_count(), 0);
    assert!(
        live_on_sibling
            .selected_port_identities()
            .unwrap()
            .is_empty()
    );
    let completed = prepared.detach();
    let completed = completed
        .attach(&mut same_home_sibling)
        .err()
        .expect("the completed host remains attached to its exact table");
    let prepared = completed
        .attach(&mut table)
        .unwrap_or_else(|_| panic!("the original table rejoins its completed host"));
    assert_eq!(prepared.commit(), port);
    assert_eq!(
        table.open_slot_credits[SelectedPortSlotKind::Ram as usize].load(Ordering::Acquire),
        0
    );
    assert_eq!(table.is_port_open(&port), Ok(true));
    assert!(live_on_sibling.selected_port_is_live(key));
    assert_eq!(
        live_on_sibling.selected_port_home(&port, &identity_domain),
        Some(1)
    );
    let foreign_domain = VmIdentityDomain::new();
    let foreign = foreign_domain
        .mint_port(key)
        .expect("equal wire Port in another VM");
    assert_eq!(
        live_on_sibling.selected_port_home(&foreign, &table.identity_domain),
        None
    );
    assert_eq!(
        live_on_sibling.selected_port_home(&foreign, &foreign_domain),
        None
    );
    assert_eq!(live_on_sibling.selected_port_count(), 1);
    assert_eq!(
        live_on_sibling
            .selected_port_identities()
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&port)
    );
    assert_eq!(table.vm_port_count(), 1);
    assert!(matches!(
        live_on_sibling.reserve_selected_port_live(0),
        Err(crate::ResidentPortOpenError::SystemLimit)
    ));
    table.set_max_ports(0);
    assert_eq!(table.is_port_open(&port), Ok(true));
    let info = table
        .selected_info_snapshot(key, Some(crate::ResidentPortInfoItem::Name))
        .expect("port-info snapshot")
        .expect("committed RAM-file slot");
    assert_eq!(info.name.as_deref(), Some("ram_file_drv extra"));
    assert!(info.parallelism);
    assert_eq!(live_on_sibling.selected_port_parallelism(key), Some(true));
    let closed = table
        .close_port(&port)
        .expect("selected port close")
        .expect("live selected port");
    assert!(!live_on_sibling.selected_port_is_live(key));
    assert_eq!(live_on_sibling.selected_port_count(), 0);
    assert!(
        live_on_sibling
            .selected_port_identities()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        live_on_sibling.selected_port_home(&port, &table.identity_domain),
        None
    );
    assert_eq!(
        live_on_sibling.selected_port_name_home(&port, &table.identity_domain),
        Some(table.original_home())
    );
    assert!(
        live_on_sibling
            .selected_port_links(key)
            .expect("qualified Closing identity")
            .is_empty()
    );
    table.set_max_ports(1);
    assert!(matches!(
        live_on_sibling.reserve_selected_port_live(0),
        Err(crate::ResidentPortOpenError::SystemLimit)
    ));
    closed
        .retire_port_data()
        .expect("same exact cleanup token retires the Closing row");
    assert_eq!(
        live_on_sibling.selected_port_name_home(&port, &table.identity_domain),
        None
    );
    let reservation = live_on_sibling
        .reserve_selected_port_live(0)
        .expect("close releases the shared admission seat");
    drop(reservation);
}

#[test]
fn selected_inet_driver_slot_is_private_until_commit_and_closes_with_owner() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let identity = table
        .prepare_selected_port_open(
            crate::ResidentPortOpen::InetDriver {
                parallelism: false,
                protocol: dreamvm_bif_inet::InetDriverProtocol::Tcp,
                binary_mode: true,
                name: "tcp_inet extra".to_owned(),
            },
            owner.clone(),
        )
        .expect("reserve linked driver slot");
    let port = identity.port().clone();
    assert!(!identity.table.is_port_open(&port).expect("local port"));
    let prepared = identity
        .prepare_host(&local_handle())
        .expect("create unopened driver descriptor");
    assert!(
        !prepared
            .table
            .is_port_open(&port)
            .expect("unpublished port")
    );
    assert_eq!(prepared.commit(), port);
    let key = port
        .local_parts(&table.identity_domain)
        .expect("selected port belongs to its table");
    let info = table
        .selected_info_snapshot(key, Some(crate::ResidentPortInfoItem::Name))
        .expect("port-info snapshot")
        .expect("committed linked driver slot");
    assert_eq!(info.name.as_deref(), Some("tcp_inet extra"));
    assert!(table.is_port_open(&port).expect("local port"));
    let mut profile = table
        .prepare_selected_trace_port_batch(vec![(port.clone(), vec![131, 97, 1])])
        .expect("a live linked inet Port accepts one profile ETF route");
    assert_eq!(profile.commit_next(&mut table), Some(false));
    assert!(
        table.is_port_open(&port).expect("local port"),
        "unconnected driver output does not close the live Port"
    );

    let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
    let prepared = table
        .prepare_port_close(&port)
        .expect("local original Port")
        .expect("live original Port");
    let (closed, _) = prepared.commit(&reason);
    assert_eq!(closed.port, port);
    closed.retire_port_data().expect("original sources retire");
    assert!(!table.is_port_open(&port).expect("local port"));
}

#[test]
fn selected_inet_open_control_commits_only_after_reply_installation() {
    use std::sync::atomic::AtomicU64;

    let mut table = PortTable::new(VmIdentityDomain::new());
    let sequence = Arc::new(AtomicU64::new(0));
    table.bind_selected_port_profile_timestamp(
        Arc::new(move || {
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            ))
        }),
        Arc::new(|_| {}),
    );
    let journal = Arc::clone(&table.profile_activity);
    let owner = make_pid(&table, 1);
    let identity = table
        .prepare_selected_port_open(
            crate::ResidentPortOpen::InetDriver {
                parallelism: false,
                protocol: dreamvm_bif_inet::InetDriverProtocol::Tcp,
                binary_mode: true,
                name: "tcp_inet".to_owned(),
            },
            owner,
        )
        .expect("reserve linked driver");
    let port = identity.port().clone();
    identity
        .prepare_host(&local_handle())
        .expect("start unopened descriptor")
        .commit();
    let port_id = table.require_local_port(&port).expect("local port");
    let open = 0x03f1_a300 + 1;
    let name = 0x03f1_a300 + 5;
    let setopts = 0x03f1_a300 + 7;
    let gettype = 0x03f1_a300 + 15;
    let getstatus = 0x03f1_a300 + 16;

    let unopened_status = table
        .prepare_inet_driver_control(&port, getstatus, &[255])
        .expect("prepare unopened status")
        .expect("inet control");
    assert_eq!(unopened_status.reply_bytes(), &[1, 0, 0, 0, 0]);
    assert!(journal.front().is_none());
    assert!(unopened_status.commit());
    let active = table.selected_port_profile_front().expect("active edge");
    assert_eq!(active.port, port);
    assert!(active.active);
    table.selected_port_profile_pop();
    let inactive = table.selected_port_profile_front().expect("inactive edge");
    assert_eq!(inactive.port, port);
    assert!(!inactive.active);
    assert!(active.sequence < inactive.sequence);
    table.selected_port_profile_pop();

    let unopened_type = table
        .prepare_inet_driver_control(&port, gettype, &[255])
        .expect("prepare unopened type")
        .expect("inet control");
    assert_eq!(unopened_type.reply_bytes(), b"\0einval");
    unopened_type.commit();

    let unopened_name = table
        .prepare_inet_driver_control(&port, name, &[])
        .expect("prepare unopened name")
        .expect("inet control");
    assert_eq!(unopened_name.reply_bytes(), b"\0ebadf");
    unopened_name.commit();

    let options = [24, 0, 0, 0, 1, 20, 0, 0, 0, 0, 255];
    let dropped_options = table
        .prepare_inet_driver_control(&port, setopts, &options)
        .expect("prepare local options")
        .expect("inet control");
    assert_eq!(dropped_options.reply_bytes(), &[1]);
    drop(dropped_options);
    assert_eq!(table.inet_drivers[&port_id].0.local_options().mode, 0);
    let prepared_options = table
        .prepare_inet_driver_control(&port, setopts, &options)
        .expect("retry local options")
        .expect("inet control");
    assert_eq!(prepared_options.reply_bytes(), &[1]);
    prepared_options.commit();
    let installed_options = table.inet_drivers[&port_id].0.local_options();
    assert_eq!(installed_options.mode, 1);
    assert_eq!(installed_options.buffer, 1);

    let bad_later_option = [24, 0, 0, 0, 0, 255, 0, 0, 0, 0];
    let prepared_bad = table
        .prepare_inet_driver_control(&port, setopts, &bad_later_option)
        .expect("prepare prefix and invalid option")
        .expect("inet control");
    assert_eq!(prepared_bad.reply_bytes(), b"\0einval");
    prepared_bad.commit();
    assert_eq!(table.inet_drivers[&port_id].0.local_options().mode, 0);

    let getopts = 0x03f1_a300 + 8;
    let readback = table
        .prepare_inet_driver_control(&port, getopts, &[24, 20, 24])
        .expect("prepare local getopts")
        .expect("inet control");
    assert_eq!(
        readback.reply_bytes(),
        &[1, 24, 0, 0, 0, 0, 20, 0, 0, 0, 1, 24, 0, 0, 0, 0]
    );
    readback.commit();
    let invalid_getopts = table
        .prepare_inet_driver_control(&port, getopts, &[24, 255])
        .expect("prepare invalid getopts")
        .expect("inet control");
    assert_eq!(invalid_getopts.reply_bytes(), b"\0einval");
    invalid_getopts.commit();

    let unopened_bind = table
        .prepare_inet_bind_request(&port, &[3, 0, 0])
        .expect("local port")
        .expect("inet driver");
    assert!(matches!(
        &unopened_bind,
        Err(dreamvm_bif_inet::InetDriverBindError::BadPort)
    ));
    assert_eq!(
        selected_inet_bind_reply(unopened_bind.map(|_| 0)).expect("private bind reply"),
        b"\0exbadport"
    );
    assert!(matches!(
        table
            .prepare_inet_listen_request(&port, &[0, 5])
            .expect("local port")
            .expect("inet driver"),
        Err(InetDriverListenError::BadPort)
    ));
    let short_bind = table
        .prepare_inet_bind_request(&port, &[3])
        .expect("local port")
        .expect("inet driver");
    assert!(matches!(
        short_bind,
        Err(dreamvm_bif_inet::InetDriverBindError::Invalid)
    ));

    let malformed = table
        .prepare_inet_driver_control(&port, open, &[1])
        .expect("prepare malformed reply")
        .expect("inet control");
    assert_eq!(malformed.reply_bytes(), b"\0einval");
    malformed.commit();
    assert!(!table.inet_drivers[&port_id].0.has_socket());

    let dropped = table
        .prepare_inet_driver_control(&port, open, &[1, 1, 1])
        .expect("prepare socket")
        .expect("inet control");
    assert_eq!(dropped.reply_bytes(), &[1]);
    drop(dropped);
    assert!(!table.inet_drivers[&port_id].0.has_socket());
    let still_unopened_type = table
        .prepare_inet_driver_control(&port, gettype, &[])
        .expect("prepare type after dropped open")
        .expect("inet control");
    assert_eq!(still_unopened_type.reply_bytes(), b"\0einval");
    still_unopened_type.commit();

    let prepared = table
        .prepare_inet_driver_control(&port, open, &[1, 1, 1])
        .expect("retry socket")
        .expect("inet control");
    assert_eq!(prepared.reply_bytes(), &[1]);
    prepared.commit();
    assert!(table.inet_drivers[&port_id].0.has_socket());
    let open_status = table
        .prepare_inet_driver_control(&port, getstatus, &[])
        .expect("prepare opened status")
        .expect("inet control");
    assert_eq!(open_status.reply_bytes(), &[1, 0, 0, 0, 1]);
    open_status.commit();
    assert!(matches!(
        table
            .prepare_inet_listen_request(&port, &[])
            .expect("local port")
            .expect("inet driver"),
        Err(InetDriverListenError::Invalid)
    ));
    let open_type = table
        .prepare_inet_driver_control(&port, gettype, &[255])
        .expect("prepare opened type")
        .expect("inet control");
    assert_eq!(open_type.reply_bytes(), &[1, 0, 0, 0, 1, 0, 0, 0, 1]);
    open_type.commit();

    let unbound_name = table
        .prepare_inet_driver_control(&port, name, &[255])
        .expect("prepare unbound name")
        .expect("inet control");
    assert_eq!(unbound_name.reply_bytes(), &[1, 1, 0, 0, 0, 0, 0, 0]);
    unbound_name.commit();

    let parsed_bind = table
        .prepare_inet_bind_request(&port, &[3, 0, 0])
        .expect("local port")
        .expect("inet driver")
        .expect("valid bind address");
    assert_eq!(parsed_bind.requested_port(), 0);
    assert_eq!(parsed_bind.socket_generation(), 1);
    assert_eq!(
        parsed_bind.address().as_socket(),
        Some(std::net::SocketAddr::from(([0, 0, 0, 0], 0)))
    );
    assert_eq!(
        selected_inet_bind_reply(Ok(1234)).expect("bound-port reply"),
        &[1, 4, 210]
    );

    let repeated = table
        .prepare_inet_driver_control(&port, open, &[1, 1, 1])
        .expect("prepare repeated-open reply")
        .expect("inet control");
    assert_eq!(repeated.reply_bytes(), b"\0exbadseq");
    repeated.commit();
    let empty_options = table
        .prepare_inet_driver_control(&port, setopts, &[])
        .expect("prepare empty options")
        .expect("inet control");
    assert_eq!(empty_options.reply_bytes(), &[1]);
    empty_options.commit();

    let bound_port = match table
        .bind_inet_driver_after_admission(&port, &parsed_bind)
        .expect("same port identity")
        .expect("inet driver")
    {
        dreamvm_bif_inet::InetDriverBindEffectResult::Finished(Ok(port)) => port,
        _ => panic!("first bind of an open IPv4 socket must succeed"),
    };
    assert_ne!(bound_port, 0);
    let reply = selected_inet_bind_reply(Ok(bound_port)).expect("bound reply bytes");
    assert_eq!(&reply[..1], &[1]);
    assert_eq!(&reply[1..], &bound_port.to_be_bytes());
    assert_eq!(
        SelectedInetBindReply::from_result(Err(InetDriverBindError::Host(
            std::io::Error::from_raw_os_error(i32::MIN),
        )))
        .as_bytes(),
        b"\0errno_-2147483648",
    );
    let bound_name = table
        .prepare_inet_driver_control(&port, name, &[])
        .expect("prepare bound name")
        .expect("inet control");
    assert_eq!(
        bound_name.reply_bytes(),
        &[1, 1, reply[1], reply[2], 0, 0, 0, 0]
    );
    bound_name.commit();

    let listen = table
        .prepare_inet_listen_request(&port, &[0, 5])
        .expect("local port")
        .expect("inet driver")
        .expect("valid unsigned backlog");
    assert_eq!(listen.backlog(), 5);
    assert_eq!(listen.socket_generation(), 1);
    assert!(matches!(
        table
            .listen_inet_driver_after_admission(&port, &listen)
            .expect("local port"),
        Some(InetDriverListenEffectResult::Finished(Ok(())))
    ));
    let listening_status = table
        .prepare_inet_driver_control(&port, getstatus, &[])
        .expect("prepare listening status")
        .expect("inet control");
    assert_eq!(listening_status.reply_bytes(), &[1, 0, 0, 0, 9]);
    listening_status.commit();

    let mut udp_stream = dreamvm_bif_inet::InetDriverPort::new(
        dreamvm_bif_inet::InetDriverProtocol::Udp,
        "udp_inet".to_owned(),
        true,
    );
    assert_eq!(udp_stream.local_status_reply(), [1, 0, 0, 0, 0]);
    udp_stream
        .prepare_open(&[1, 1, 0])
        .expect("OTP udp driver permits a generic stream socket")
        .commit();
    assert_eq!(
        udp_stream.local_type_reply(),
        Some([1, 0, 0, 0, 1, 0, 0, 0, 1])
    );
    assert_eq!(udp_stream.local_status_reply(), [1, 0, 0, 0, 1]);
    assert!(matches!(
        udp_stream.prepare_listen_request(&[0, 5]),
        Err(InetDriverListenError::BadPort)
    ));
}

#[test]
fn selected_inet_admitted_callback_retains_activity_across_effect() {
    use std::sync::atomic::AtomicU64;

    let mut table = PortTable::new(VmIdentityDomain::new());
    let sequence = Arc::new(AtomicU64::new(0));
    table.bind_selected_port_profile_timestamp(
        Arc::new(move || {
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            ))
        }),
        Arc::new(|_| {}),
    );
    let owner = make_pid(&table, 1);
    let identity = table
        .prepare_selected_port_open(
            crate::ResidentPortOpen::InetDriver {
                parallelism: false,
                protocol: dreamvm_bif_inet::InetDriverProtocol::Tcp,
                binary_mode: true,
                name: "tcp_inet".to_owned(),
            },
            owner,
        )
        .expect("reserve linked inet driver");
    let port = identity.port().clone();
    identity
        .prepare_host(&local_handle())
        .expect("start unopened driver")
        .commit();

    drop(
        table
            .prepare_inet_driver_callback_activity(&port)
            .expect("live Port")
            .expect("inet driver"),
    );
    assert!(table.selected_port_profile_front().is_none());

    let admitted = table
        .prepare_inet_driver_callback_activity(&port)
        .expect("live Port")
        .expect("inet driver")
        .start();
    let active = table.selected_port_profile_front().expect("active edge");
    assert_eq!(active.port, port);
    assert!(active.active);
    table.selected_port_profile_pop();
    assert!(table.selected_port_profile_front().is_none());
    assert!(admitted.finish());
    let inactive = table.selected_port_profile_front().expect("inactive edge");
    assert_eq!(inactive.port, port);
    assert!(!inactive.active);
    assert!(active.sequence < inactive.sequence);
    table.selected_port_profile_pop();
    assert!(table.selected_port_profile_front().is_none());
}

#[test]
fn selected_link_publication_joins_caller_close_snapshot() {
    let domain = VmIdentityDomain::new();
    let mut processes = dreamvm_process::ProcessTable::new_in_domain(
        Arc::new(dreamvm_atom_table::AtomTable::new(1024)),
        domain.clone(),
    );
    let mut spawn = || {
        processes
            .reserve_direct_process(dreamvm_process::SpawnOpts::default())
            .expect("original process reservation")
            .publish(&mut processes)
    };
    let owner = spawn();
    let before_close = spawn();
    let after_close = spawn();
    let directory = processes.pid_directory_handle();
    let before_generation = directory.directory_generation(&before_close).unwrap();
    let after_generation = directory.directory_generation(&after_close).unwrap();
    let mut table = PortTable::new(domain);
    let port = table.register_ram_file(true, owner).unwrap();

    let prepared = table
        .prepare_port_link(&port, &before_close)
        .unwrap()
        .unwrap();
    assert!(
        directory
            .with_port_link_publication(&before_close, before_generation, || prepared.commit())
            .is_some()
    );
    let closing = directory
        .claim_resident_close(&before_close, before_generation)
        .unwrap()
        .expect("original close claim");
    assert_eq!(
        table.linked_ports_for_owner(&before_close).unwrap(),
        vec![port.clone()],
        "the original close snapshot includes an earlier accepted endpoint"
    );
    drop(closing);
    processes.remove_process_halted(&before_close);

    let mut prepared = Some(
        table
            .prepare_port_link(&port, &after_close)
            .unwrap()
            .unwrap(),
    );
    let closing = directory
        .claim_resident_close(&after_close, after_generation)
        .unwrap()
        .expect("original close precedes endpoint admission");
    assert!(
        directory
            .with_port_link_publication(&after_close, after_generation, || prepared
                .take()
                .unwrap()
                .commit())
            .is_none()
    );
    assert!(
        prepared.is_some(),
        "refusal preserves the original reserved source"
    );
    drop(prepared);
    assert!(
        table
            .linked_ports_for_owner(&after_close)
            .unwrap()
            .is_empty(),
        "Closing cannot acquire an endpoint after its terminal snapshot"
    );
    drop(closing);
    processes.remove_process_halted(&after_close);
}

#[test]
fn selected_port_connect_profiles_only_committed_owner_changes() {
    use std::sync::atomic::AtomicU64;

    let mut table = PortTable::new(VmIdentityDomain::new());
    let sessions = Arc::new(std::sync::RwLock::new(
        dreamvm_trace::registry::SessionMap::default(),
    ));
    let observer_sessions = Arc::clone(&sessions);
    let sequence = Arc::new(AtomicU64::new(0));
    table.bind_selected_port_profile_timestamp(
        Arc::new(move || {
            assert!(
                observer_sessions.try_write().is_ok(),
                "connect observer runs outside trace guard"
            );
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            ))
        }),
        Arc::new(|_| {}),
    );
    let first = make_pid(&table, 1);
    let second = make_pid(&table, 2);
    let port = table
        .register_ram_file(true, first.clone())
        .expect("open selected RAM port");

    drop(
        table
            .prepare_port_connect(&port, second.clone())
            .expect("local identities")
            .expect("live port"),
    );
    assert_eq!(table.owner_snapshot(&port), Ok(Some(first.clone())));
    assert_eq!(table.linked_processes(&port).unwrap(), vec![first.clone()]);
    assert!(table.selected_port_profile_front().is_none());

    let prepared = table
        .prepare_port_connect(&port, second.clone())
        .expect("local identities")
        .expect("live port");
    let guard = sessions.write().expect("original trace association guard");
    let committed = prepared
        .commit_canonical(&mut table)
        .unwrap_or_else(|_| panic!("live RAM owner commit"));
    assert!(table.selected_port_profile_front().is_none());
    drop(guard);
    let outcome = committed.finish_callbacks();
    assert!(outcome.accepted && outcome.linked && outcome.profiled);
    assert!(outcome.incident.is_none());
    assert_eq!(table.owner_snapshot(&port), Ok(Some(second.clone())));
    assert_eq!(
        table.linked_processes(&port).unwrap(),
        vec![first.clone(), second.clone()]
    );
    assert_eq!(
        table.linked_ports_for_owner(&first).unwrap(),
        vec![port.clone()]
    );
    assert_eq!(
        table.linked_ports_for_owner(&second).unwrap(),
        vec![port.clone()]
    );
    for expected in [true, false] {
        let edge = table.selected_port_profile_front().expect("connect edge");
        assert_eq!(edge.port, port);
        assert_eq!(edge.active, expected);
        table.selected_port_profile_pop();
    }

    let prepared = table
        .prepare_port_bang_connect(&port, &second, first.clone())
        .expect("local identities")
        .expect("live old owner");
    let outcome = prepared
        .commit_canonical(&mut table)
        .unwrap_or_else(|_| panic!("live RAM owner commit"))
        .finish_callbacks();
    assert!(outcome.accepted && !outcome.linked && outcome.profiled);
    assert!(outcome.incident.is_none());
    assert_eq!(table.owner_snapshot(&port), Ok(Some(first.clone())));
    for expected in [true, false] {
        let edge = table
            .selected_port_profile_front()
            .expect("bang connect edge");
        assert_eq!(edge.port, port);
        assert_eq!(edge.active, expected);
        table.selected_port_profile_pop();
    }
    assert!(table.selected_port_profile_front().is_none());
    assert_eq!(table.pending_port_deliveries.len(), 1);
    assert_eq!(
        table.linked_processes(&port).unwrap(),
        vec![first.clone(), second.clone()]
    );
    let third = make_pid(&table, 3);
    let key = port.local_parts(&table.identity_domain).unwrap();
    table
        .id_gen
        .prepare_selected_port_link(key, &port, &third)
        .unwrap()
        .commit();
    let mut transfer = table
        .prepare_classic_owner_link_transfer(&port, &first, &second)
        .unwrap();
    assert!(!transfer.commit_with_owner(&mut || false));
    assert_eq!(table.owner_snapshot(&port), Ok(Some(first.clone())));
    assert_eq!(
        table.linked_processes(&port).unwrap(),
        vec![first.clone(), second.clone(), third.clone()]
    );
    assert!(transfer.commit_with_owner(&mut || {
        table.ram_files.get_mut(&key).unwrap().2 = second.clone();
        true
    }));
    drop(transfer);
    assert_eq!(table.owner_snapshot(&port), Ok(Some(second.clone())));
    assert_eq!(
        table.linked_processes(&port).unwrap(),
        vec![second.clone(), third.clone()]
    );
    table
        .id_gen
        .prepare_selected_port_link(key, &port, &first)
        .unwrap()
        .commit();
    table.prepare_port_unlink(&port, &second).unwrap().commit();
    table.prepare_port_unlink(&port, &third).unwrap().commit();
    assert_eq!(table.linked_processes(&port).unwrap(), vec![first.clone()]);
    let sibling = PortTable::with_vm_resources_and_id_generator(
        Arc::clone(&table.io_accounting),
        Arc::clone(&table.environment),
        table.id_generator(),
        table.identity_domain.clone(),
    );
    assert_eq!(sibling.linked_ports_for_owner(&first).unwrap(), vec![port]);
    assert!(sibling.linked_ports_for_owner(&second).unwrap().is_empty());
}

#[test]
fn selected_port_info_activity_requires_live_port_and_terminal_commit() {
    use std::sync::atomic::AtomicU64;

    let mut table = PortTable::new(VmIdentityDomain::new());
    let sequence = Arc::new(AtomicU64::new(0));
    table.bind_selected_port_profile_timestamp(
        Arc::new(move || {
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            ))
        }),
        Arc::new(|_| {}),
    );
    let owner = make_pid(&table, 1);
    let port = table
        .register_ram_file(true, owner)
        .expect("open selected RAM port");
    drop(
        table
            .prepare_port_info_activity(&port)
            .expect("local port")
            .expect("live port"),
    );
    assert!(table.selected_port_profile_front().is_none());

    let activity = table
        .prepare_port_info_activity(&port)
        .expect("local port")
        .expect("live port");
    assert!(activity.commit());
    for expected in [true, false] {
        let edge = table.selected_port_profile_front().expect("info edge");
        assert_eq!(edge.port, port);
        assert_eq!(edge.active, expected);
        table.selected_port_profile_pop();
    }

    let closed = table
        .close_port(&port)
        .expect("local port")
        .expect("live port");
    closed.retire_port_data().expect("empty port data retires");
    while table.selected_port_profile_front().is_some() {
        table.selected_port_profile_pop();
    }
    assert!(
        table
            .prepare_port_info_activity(&port)
            .expect("local port")
            .is_none()
    );
    assert!(table.selected_port_profile_front().is_none());
}

#[test]
fn selected_port_close_profiles_only_committed_driver_exit() {
    use std::sync::atomic::AtomicU64;

    let mut table = PortTable::new(VmIdentityDomain::new());
    let sequence = Arc::new(AtomicU64::new(0));
    table.bind_selected_port_profile_timestamp(
        Arc::new(move || {
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            ))
        }),
        Arc::new(|_| {}),
    );
    let owner = make_pid(&table, 1);
    let port = table
        .register_ram_file(true, owner.clone())
        .expect("open selected RAM port");
    let normal = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));

    drop(
        table
            .prepare_port_close(&port)
            .expect("local port")
            .expect("live port"),
    );
    assert_eq!(table.is_port_open(&port), Ok(true));
    assert!(table.selected_port_profile_front().is_none());

    let (closed, captured) = table
        .prepare_port_close(&port)
        .expect("local port")
        .expect("live port")
        .commit(&normal);
    assert!(captured);
    closed.retire_port_data().expect("empty port data retires");
    for expected in [true, false] {
        let edge = table.selected_port_profile_front().expect("close edge");
        assert_eq!(edge.port, port);
        assert_eq!(edge.active, expected);
        table.selected_port_profile_pop();
    }

    let bang_port = table
        .register_ram_file(true, owner.clone())
        .expect("open second RAM port");
    let (closed, captured) = table
        .prepare_port_bang_close(&bang_port, &owner)
        .expect("local port and pid")
        .expect("live owner")
        .commit(&normal);
    assert!(captured);
    closed.retire_port_data().expect("empty port data retires");
    for expected in [true, false] {
        let edge = table
            .selected_port_profile_front()
            .expect("bang close edge");
        assert_eq!(edge.port, bang_port);
        assert_eq!(edge.active, expected);
        table.selected_port_profile_pop();
    }
    assert_eq!(table.pending_port_deliveries.len(), 1);

    // Both notifications unwind after their actual journal publication.
    // Close must still withdraw the port, and inactive notification must
    // wait for explicit source retirement after the table loan has ended.
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    struct PanickingWake(
        Arc<AtomicUsize>,
        Arc<std::sync::RwLock<dreamvm_trace::registry::SessionMap>>,
    );
    impl std::task::Wake for PanickingWake {
        fn wake(self: Arc<Self>) {
            assert!(
                self.1.try_write().is_ok(),
                "close observer runs after the original trace guard ends"
            );
            let phase = self.0.fetch_add(1, Ordering::SeqCst);
            std::panic::panic_any(if phase == 0 {
                "activation"
            } else {
                "retirement"
            });
        }
    }
    let sessions = Arc::new(std::sync::RwLock::new(
        dreamvm_trace::registry::SessionMap::default(),
    ));
    let waker = std::task::Waker::from(Arc::new(PanickingWake(
        Arc::clone(&wakes),
        Arc::clone(&sessions),
    )));
    let mut context = std::task::Context::from_waker(&waker);
    let live_observers = Arc::new(AtomicUsize::new(0));
    table.id_generator().bind_selected_port_close_observer({
        let live_observers = Arc::clone(&live_observers);
        let sessions = Arc::clone(&sessions);
        Arc::new(move |_| {
            assert!(
                sessions.try_write().is_ok(),
                "Live close observer runs after the original trace guard ends"
            );
            live_observers.fetch_add(1, Ordering::SeqCst);
            std::panic::panic_any("live_observer");
        })
    });
    table.bind_selected_port_profile_timestamp(
        Arc::new(|| Some((0, dreamvm_trace::message::TraceTimestampSnapshot::None))),
        Arc::new(|_| {}),
    );
    let handle = local_handle();
    let failing_port = table
        .open_port(&cat_config(), owner, &handle)
        .expect("observer OS port");
    let key = failing_port.local_parts(table.identity_domain()).unwrap();
    table.port_data.insert(
        key,
        OwnedTerm::portable_atom(erly_symbols::Atom::known("retained")),
    );
    let notify = Arc::clone(table.data_notify());
    let mut activation = Box::pin(Arc::clone(&notify).notified_owned());
    assert!(std::future::Future::poll(activation.as_mut(), &mut context).is_pending());
    let guard = sessions.write().expect("original trace guard");
    let mut closed = table
        .prepare_port_close(&failing_port)
        .unwrap()
        .unwrap()
        .commit_canonical(&normal);
    assert_eq!(table.is_port_open(&failing_port), Ok(false));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert_eq!(live_observers.load(Ordering::SeqCst), 0);
    assert!(table.selected_port_profile_front().is_none());
    assert!(
        !closed
            .deferred_os_port
            .as_ref()
            .expect("same original driver retained")
            .closed
    );
    drop(guard);
    assert!(closed.finish_close_callbacks(&normal));
    assert!(closed.deferred_os_port.is_none());
    assert_eq!(
        live_observers.load(Ordering::SeqCst),
        1,
        "observer panic cannot skip the physical callback"
    );
    assert!(closed.finish_close_callbacks(&normal));
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        1,
        "completed callbacks never replay"
    );
    assert_eq!(table.is_port_open(&failing_port), Ok(false));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(
        live_observers.load(Ordering::SeqCst),
        1,
        "Live observer never replays"
    );
    drop(activation);
    // Canonical withdrawal can leave a data-drain wake permit after the
    // activation waiter has already fired. Consume that completed wake.
    let mut retirement = Box::pin(Arc::clone(&notify).notified_owned());
    if std::future::Future::poll(retirement.as_mut(), &mut context).is_ready() {
        retirement = Box::pin(notify.notified_owned());
    }
    assert!(std::future::Future::poll(retirement.as_mut(), &mut context).is_pending());
    let (_, _, sources) = closed.into_parts();
    assert!(sources.as_ref().is_some());
    let incident = sources
        .retire()
        .expect_err("first observer incident retained");
    assert_eq!(incident.downcast_ref::<&str>(), Some(&"activation"));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert_eq!(live_observers.load(Ordering::SeqCst), 1);
    for expected in [true, false] {
        let edge = table
            .selected_port_profile_front()
            .expect("published despite wake panic");
        assert_eq!(edge.port, failing_port);
        assert_eq!(edge.active, expected);
        table.selected_port_profile_pop();
    }
}

#[test]
fn selected_ip_tracer_open_delivery_and_close_share_one_port_identity() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let identity = table
        .prepare_selected_port_open(
            crate::ResidentPortOpen::IpTracer {
                parallelism: false,
                listen_port: 0,
                queue_size: 1,
                fill_always: true,
                name: "trace_ip_drv 0 1 2".to_string(),
            },
            owner.clone(),
        )
        .expect("reserve tracer identity");
    let port = identity.port().clone();
    let prepared = identity
        .prepare_host(&local_handle())
        .expect("bind selected listener");
    assert_eq!(prepared.table.is_port_open(&port), Ok(false));
    assert_eq!(prepared.commit(), port);
    assert_eq!(table.owner_snapshot(&port), Ok(Some(owner.clone())));
    assert!(table.ip_tracer_local_port(&port).unwrap().unwrap() > 0);
    assert_eq!(table.port_ids().collect::<Vec<_>>(), vec![port.clone()]);

    let encoded = vec![131, 97, 7];
    assert!(
        table
            .prepare_selected_encoded_ip_trace(&port, encoded)
            .unwrap()
            .expect("live selected tracer")
            .commit()
    );
    let skipped = table
        .identity_domain
        .mint_port(table.id_gen.next())
        .expect("unused local port identity");
    let rejected = vec![
        (port.clone(), vec![97, 9]),
        (skipped.clone(), vec![131, 97, 10]),
        (port.clone(), vec![131, 97, 8]),
    ];
    let (_error, restored) = match table.prepare_selected_encoded_ip_trace_batch(rejected.clone()) {
        Ok(_) => panic!("one invalid ETF frame rejects the full fanout"),
        Err(failure) => failure,
    };
    assert_eq!(restored, rejected);
    let queued = table
        .ip_tracers
        .values()
        .next()
        .expect("selected tracer remains open")
        .0
        .queued_record_count();
    assert_eq!(queued, 1, "refusal must not publish a prefix");
    let mut admitted = table
        .prepare_selected_encoded_ip_trace_batch(vec![
            (skipped, vec![131, 97, 10]),
            (port.clone(), vec![131, 97, 8]),
            (port.clone(), vec![131, 97, 9]),
        ])
        .expect("admit the complete valid batch");
    assert_eq!(admitted.commit_next(&mut table), Some(false));
    assert!(admitted.commit_next(&mut table).is_some());
    assert!(admitted.commit_next(&mut table).is_some());
    assert_eq!(admitted.commit_next(&mut table), None);
    let closed = table
        .close_port(&port)
        .expect("local selected close")
        .expect("live selected tracer");
    let (closed_port, closed_owner, data) = closed.into_parts();
    assert_eq!(closed_port, port);
    assert_eq!(closed_owner, owner);
    assert!(data.as_ref().is_none(), "no opaque port data was installed");
    assert!(
        data.is_some(),
        "the withdrawn IP driver remains owned until retirement"
    );
    data.retire()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
    assert!(table.is_empty());
}

#[test]
fn selected_ip_tracer_control_profiles_only_installed_reply() {
    use std::sync::atomic::AtomicU64;

    let mut table = PortTable::new(VmIdentityDomain::new());
    let sequence = Arc::new(AtomicU64::new(0));
    table.bind_selected_port_profile_timestamp(
        Arc::new(move || {
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            ))
        }),
        Arc::new(|_| {}),
    );
    let owner = make_pid(&table, 1);
    let identity = table
        .prepare_selected_port_open(
            crate::ResidentPortOpen::IpTracer {
                parallelism: false,
                listen_port: 0,
                queue_size: 1,
                fill_always: true,
                name: "trace_ip_drv 0 1 2".to_owned(),
            },
            owner,
        )
        .expect("reserve selected tracer");
    let port = identity.port().clone();
    identity
        .prepare_host(&local_handle())
        .expect("bind selected listener")
        .commit();

    let rejected = table
        .prepare_tracer_control(&port, u32::from(b'p'))
        .expect("prepare live tracer")
        .expect("IP tracer control");
    assert_eq!(rejected.reply_bytes()[0], 0);
    drop(rejected);
    assert!(table.selected_port_profile_front().is_none());

    let prepared = table
        .prepare_tracer_control(&port, u32::from(b'p'))
        .expect("prepare live tracer")
        .expect("IP tracer control");
    assert_eq!(prepared.reply_bytes().len(), 3);
    assert!(prepared.commit());
    let active = table.selected_port_profile_front().expect("active edge");
    assert_eq!(active.port, port);
    assert!(active.active);
    table.selected_port_profile_pop();
    let inactive = table.selected_port_profile_front().expect("inactive edge");
    assert_eq!(inactive.port, port);
    assert!(!inactive.active);
    assert!(active.sequence < inactive.sequence);
    table.selected_port_profile_pop();
    assert!(table.selected_port_profile_front().is_none());

    let policy = crate::ResidentPortCommandPolicy {
        force: false,
        nosuspend: false,
    };
    let rejected = table
        .prepare_port_command_owned(&port, vec![1], policy)
        .expect("prepare arbitrary driver bytes");
    assert!(matches!(
        &rejected,
        SelectedPortCommandPreparation::Tracer(_)
    ));
    drop(rejected);
    assert!(table.selected_port_profile_front().is_none());
    assert_eq!(
        table
            .ip_tracers
            .values()
            .next()
            .unwrap()
            .0
            .queued_record_count(),
        0
    );

    let SelectedPortCommandPreparation::Tracer(prepared) = table
        .prepare_port_command_owned(&port, vec![1], policy)
        .expect("prepare arbitrary driver bytes")
    else {
        panic!("live IP tracer accepts arbitrary direct command bytes");
    };
    let (captured, sources) = prepared.commit(&mut table);
    assert!(captured);
    sources
        .retire()
        .expect("callback sources retire after the table loan");
    let active = table
        .selected_port_profile_front()
        .expect("output active edge");
    assert_eq!(active.port, port);
    assert!(active.active);
    table.selected_port_profile_pop();
    let inactive = table
        .selected_port_profile_front()
        .expect("output inactive edge");
    assert_eq!(inactive.port, port);
    assert!(!inactive.active);
    table.selected_port_profile_pop();
    assert_eq!(
        table
            .ip_tracers
            .values()
            .next()
            .unwrap()
            .0
            .queued_record_count(),
        1
    );
}

#[test]
fn selected_mixed_trace_port_batch_restores_sources_and_orders_os_output() {
    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant};

    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let sequence = Arc::new(AtomicU64::new(0));
    table.bind_selected_port_profile_timestamp(
        Arc::new(move || {
            Some((
                sequence.fetch_add(1, Ordering::Relaxed),
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            ))
        }),
        Arc::new(|_| {}),
    );
    let owner = make_pid(&table, 1);
    let mut config = cat_config();
    config.packet = crate::port::PacketMode::N1;
    let os = table
        .open_port(&config, owner.clone(), &handle)
        .expect("open packet-framed OS trace sink");
    let ram = table
        .register_ram_file(true, owner.clone())
        .expect("open RAM trace sink");
    let identity = table
        .prepare_selected_port_open(
            crate::ResidentPortOpen::IpTracer {
                parallelism: false,
                listen_port: 0,
                queue_size: 4,
                fill_always: true,
                name: "trace_ip_drv 0 4 2".to_string(),
            },
            owner,
        )
        .expect("reserve IP trace sink");
    let ip = identity.port().clone();
    identity
        .prepare_host(&handle)
        .expect("bind IP trace sink")
        .commit();

    let too_large = vec![131; 256];
    let rejected = vec![
        (os.clone(), too_large),
        (ram.clone(), vec![131, 97, 1]),
        (ip.clone(), vec![131, 97, 2]),
    ];
    let (error, restored) = match table.prepare_selected_trace_port_batch(rejected.clone()) {
        Ok(_) => panic!("packet-one output length refuses the complete batch"),
        Err(failure) => failure,
    };
    assert_eq!(error, SelectedTracePortBatchError::InvalidPayload);
    assert_eq!(
        restored, rejected,
        "framed OS, RAM, and IP sources restore exactly"
    );
    assert_eq!(table.get(&os).unwrap().unwrap().queue_size(), 0);
    assert!(table.selected_port_profile_front().is_none());
    assert_eq!(
        table
            .ip_tracers
            .values()
            .next()
            .unwrap()
            .0
            .queued_record_count(),
        0
    );

    let mut batch = table
        .prepare_selected_trace_port_batch(vec![
            (os.clone(), vec![131, 97, 3]),
            (ram.clone(), vec![131, 97, 4]),
            (ip.clone(), vec![131, 97, 5]),
            (os.clone(), vec![131, 97, 6]),
        ])
        .expect("admit OS, RAM, and IP before any publication");
    assert!(table.selected_port_profile_front().is_none());
    assert_eq!(batch.commit_next(&mut table), Some(true));
    assert!(
        table
            .selected_port_profile_front()
            .is_some_and(|edge| edge.port == os && edge.active)
    );
    assert_eq!(batch.commit_next(&mut table), Some(true));
    assert_eq!(batch.commit_next(&mut table), Some(true));
    assert_eq!(batch.commit_next(&mut table), Some(true));
    assert_eq!(batch.commit_next(&mut table), None);
    assert_eq!(
        table
            .ip_tracers
            .values()
            .next()
            .unwrap()
            .0
            .queued_record_count(),
        1
    );

    let deadline = Instant::now() + Duration::from_millis(500);
    let mut os_output = Vec::new();
    while os_output.len() < 2 && Instant::now() < deadline {
        for (port, _, message) in take_test_port_messages(&mut table) {
            assert_ne!(port, ram, "RAM unknown command replies to no one");
            if port == os
                && let PortMessage::Data(bytes) = message
            {
                os_output.push(bytes);
            }
        }
        if os_output.len() < 2 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert_eq!(os_output, vec![vec![131, 97, 3], vec![131, 97, 6]]);

    let deadline = Instant::now() + Duration::from_millis(500);
    let mut activity = Vec::new();
    let mut ram_activity = Vec::new();
    let mut ip_activity = Vec::new();
    while Instant::now() < deadline {
        while let Some(edge) = table.selected_port_profile_front() {
            if edge.port == os {
                activity.push(edge.active);
            } else if edge.port == ram {
                ram_activity.push(edge.active);
            } else if edge.port == ip {
                ip_activity.push(edge.active);
            }
            table.selected_port_profile_pop();
        }
        if activity.last() == Some(&false)
            && ram_activity.last() == Some(&false)
            && ip_activity.last() == Some(&false)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(activity.first(), Some(&true));
    assert_eq!(activity.last(), Some(&false));
    assert_eq!(ram_activity, vec![true, false]);
    assert_eq!(ip_activity, vec![true, false]);

    for port in [os, ram, ip] {
        table
            .close_port(&port)
            .expect("local trace sink")
            .expect("live trace sink")
            .retire_port_data()
            .expect("retire selected port data");
    }
}

#[test]
fn selected_port_data_conserves_immutable_sources() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let port = table
        .register_ram_file(true, make_pid(&table, 1))
        .expect("local owner");
    assert!(matches!(
        table.get_port_data_owned(&port).expect("local port"),
        Some(SelectedPortDataSnapshot::Undefined)
    ));

    table.fail_next_port_data_reservation = true;
    let rejected = OwnedTerm::portable_atom(erly_symbols::Atom::known("reserved"));
    let Err((PortIdentityError::Storage, rejected)) = table.set_port_data_owned(&port, rejected)
    else {
        panic!("first selected data insert must reserve before consuming its source");
    };
    assert_eq!(
        rejected.as_portable_atom().map(erly_symbols::Atom::as_str),
        Some("reserved")
    );
    assert!(matches!(
        table.get_port_data_owned(&port).expect("local port"),
        Some(SelectedPortDataSnapshot::Undefined)
    ));

    let first = OwnedTerm::portable_atom(erly_symbols::Atom::known("inet_tcp"));
    let update = match table.set_port_data_owned(&port, first).expect("local port") {
        SelectedPortDataSet::Stored(update) => update,
        SelectedPortDataSet::Missing(_) => panic!("live port rejected selected data"),
    };
    update.retire().expect("no displaced source");
    let SelectedPortDataSnapshot::Value(snapshot) = table
        .get_port_data_owned(&port)
        .expect("local port")
        .expect("live port")
    else {
        panic!("installed selected data became undefined");
    };
    assert_eq!(
        snapshot.as_portable_atom().map(erly_symbols::Atom::as_str),
        Some("inet_tcp")
    );

    let second = OwnedTerm::portable_atom(erly_symbols::Atom::known("inet_udp"));
    let update = match table
        .set_port_data_owned(&port, second)
        .expect("local port")
    {
        SelectedPortDataSet::Stored(update) => update,
        SelectedPortDataSet::Missing(_) => panic!("live port rejected replacement"),
    };
    update.retire().expect("displaced source retires contained");

    let missing = table
        .identity_domain()
        .mint_port(999_999)
        .expect("valid missing port");
    let source = OwnedTerm::portable_atom(erly_symbols::Atom::known("retained"));
    let SelectedPortDataSet::Missing(source) = table
        .set_port_data_owned(&missing, source)
        .expect("local missing identity")
    else {
        panic!("missing port consumed selected data");
    };
    assert_eq!(
        source.as_portable_atom().map(erly_symbols::Atom::as_str),
        Some("retained")
    );

    let closed = table
        .close_port(&port)
        .expect("local port")
        .expect("live port");
    let (closed_port, _owner, port_data) = closed.into_parts();
    assert_eq!(closed_port, port);
    assert_eq!(
        port_data
            .as_ref()
            .and_then(OwnedTerm::as_portable_atom)
            .map(erly_symbols::Atom::as_str),
        Some("inet_udp"),
        "close returns the exact opaque source for contained retirement"
    );
    drop(port_data);
}

#[test]
fn selected_info_plan_owns_the_exact_monitored_by_cohort() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let first = make_pid(&table, 2);
    let second = make_pid(&table, 3);
    let port = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open selected port");
    for (sequence, observer) in [(10, first.clone()), (11, second.clone())] {
        table
            .add_port_monitor(
                &port,
                PortMonitor {
                    mref: make_ref(&table, sequence),
                    observer,
                    name: None,
                },
            )
            .expect("selected monitor identity");
    }

    let crate::ResidentPortBuildPlan::Info {
        snapshot,
        item,
        registered_name,
        monitored_by,
    } = table
        .selected_port_info_plan(&port, Some(crate::ResidentPortInfoItem::MonitoredBy), None)
        .expect("selected info plan")
    else {
        panic!("port info selects its destination build plan")
    };
    let snapshot = snapshot.expect("live selected info target");
    assert!(snapshot.name.is_none(), "unrequested name is not copied");
    assert_eq!(item, Some(crate::ResidentPortInfoItem::MonitoredBy));
    assert!(registered_name.is_none());
    assert_eq!(monitored_by, vec![first, second]);

    let crate::ResidentPortBuildPlan::Info {
        snapshot,
        monitored_by,
        ..
    } = table
        .selected_port_info_plan(&port, Some(crate::ResidentPortInfoItem::Name), None)
        .expect("selected name plan")
    else {
        panic!("port name selects its destination build plan")
    };
    assert_eq!(
        snapshot.expect("live selected name target").name.as_deref(),
        Some("/bin/cat")
    );
    assert!(
        monitored_by.is_empty(),
        "unrequested monitor identities are not copied"
    );

    drop(table.close_port(&port));
}

/// `demonitor(Ref, [flush])` must reach a DOWN that has already left the
/// monitor set but has not yet been delivered: the window between the port's
/// death and the scheduler's drain, where the DOWN is in neither the monitor
/// set nor the observer's mailbox.
#[test]
fn flush_discards_a_queued_but_undelivered_down() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let mref = make_ref(&table, 1);
    let p = table
        .open_port(&cat_config(), owner.clone(), &handle)
        .expect("open");
    table
        .add_port_monitor(
            &p,
            PortMonitor {
                mref: mref.clone(),
                observer,
                name: None,
            },
        )
        .expect("local identities");
    let _ = table.close_port(&p);

    // The monitor set is already empty, so the live-monitor teardown is a
    // no-op -- only the pending-queue sweep can catch this DOWN.
    assert!(
        table
            .remove_port_monitor(&p, &mref)
            .expect("local identities")
            .is_none()
    );
    assert!(
        table
            .discard_pending_monitor_down(&mref)
            .expect("local ref")
    );
    assert!(take_test_monitor_downs(&mut table).is_empty());
    assert!(
        !table
            .discard_pending_monitor_down(&mref)
            .expect("local ref"),
        "a second flush finds nothing left to discard"
    );
}

#[test]
fn selected_flush_returns_the_exact_queued_down_source() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let first_ref = make_ref(&table, 1);
    let second_ref = make_ref(&table, 2);
    let port = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open selected port");
    for mref in [first_ref.clone(), second_ref.clone()] {
        table
            .add_port_monitor(
                &port,
                PortMonitor {
                    mref,
                    observer: observer.clone(),
                    name: None,
                },
            )
            .expect("selected monitor identity");
    }
    let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"));
    table
        .close_port_with_owned_reason(&port, &reason)
        .expect("local selected port")
        .expect("live selected port")
        .retire_port_data()
        .expect("closed port data retires contained");

    let removed = table
        .take_pending_monitor_down(&first_ref)
        .expect("local selected ref")
        .expect("queued selected DOWN");
    assert_eq!(removed.mref, first_ref);
    assert_eq!(
        removed
            .reason
            .as_portable_atom()
            .map(erly_symbols::Atom::as_str),
        Some("boom")
    );
    removed.retire().expect("selected DOWN retires contained");

    let mut remaining = table.guard_monitor_downs();
    let remaining = remaining.commit_front().expect("later DOWN remains");
    assert_eq!(remaining.mref, second_ref);
    remaining
        .retire()
        .expect("remaining DOWN retires contained");
    assert!(table.guard_monitor_downs().is_empty());
}

#[test]
fn selected_demonitor_guard_distinguishes_active_and_pending_down() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let observer = make_pid(&table, 2);
    let port = table
        .register_ram_file(true, owner)
        .expect("selected ram port");
    let active_ref = make_ref(&table, 31);
    table
        .prepare_port_monitor(&port, &observer, &active_ref)
        .expect("local selected identities")
        .expect("selected port remains live")
        .commit(PortMonitor {
            mref: active_ref.clone(),
            observer: observer.clone(),
            name: None,
        });

    let active = table
        .prepare_port_demonitor(Some(&port), &active_ref, false)
        .expect("prepare active selected demonitor");
    assert!(active.was_active());
    assert!(active.commit().is_none());
    assert!(
        table
            .port_monitored_by(&port)
            .expect("selected port remains live")
            .is_empty()
    );

    let pending_ref = make_ref(&table, 32);
    table
        .prepare_port_monitor(&port, &observer, &pending_ref)
        .expect("local selected identities")
        .expect("selected port remains live")
        .commit(PortMonitor {
            mref: pending_ref.clone(),
            observer,
            name: None,
        });
    table
        .close_port_with_owned_reason(
            &port,
            &OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
        )
        .expect("local selected port")
        .expect("selected port remains live")
        .retire_port_data()
        .expect("selected port data retires contained");
    assert!(
        table
            .has_pending_monitor_down(&pending_ref)
            .expect("selected ref remains local")
    );

    let pending = table
        .prepare_port_demonitor(None, &pending_ref, true)
        .expect("prepare queued selected demonitor");
    assert!(!pending.was_active());
    let down = pending.commit().expect("flush recovers exact queued DOWN");
    assert_eq!(down.mref, pending_ref);
    down.retire()
        .expect("selected queued DOWN retires contained");
    assert!(table.guard_monitor_downs().is_empty());
}

/// A demonitored observer is not drained on the subsequent port death.
#[test]
fn demonitored_observer_fires_no_down() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let p = table
        .open_port(&cat_config(), make_pid(&table, 1), &handle)
        .expect("open");
    table
        .add_port_monitor(
            &p,
            PortMonitor {
                mref: make_ref(&table, 1),
                observer: make_pid(&table, 2),
                name: None,
            },
        )
        .expect("local identities");
    assert!(
        table
            .remove_port_monitor(&p, &make_ref(&table, 1))
            .expect("local identities")
            .is_some()
    );
    assert!(take_test_monitor_downs(&mut table).is_empty());
}

#[test]
fn open_and_close_port() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    assert!(table.is_empty());

    let port_id = table
        .open_port(&cat_config(), owner.clone(), &handle)
        .expect("open_port");
    assert_eq!(table.len(), 1);

    let result = table.close_port(&port_id);
    let result = result.expect("local port");
    assert!(result.is_some(), "close_port must return Some");

    let (returned_id, returned_owner) = {
        let (port, owner, port_data) = result.unwrap().into_parts();
        drop(port_data);
        (port, owner)
    };
    assert_eq!(returned_id, port_id);
    assert_eq!(returned_owner, owner);
    assert!(table.is_empty());
}

#[test]
fn close_port_unknown_id_returns_none() {
    let mut table = PortTable::new(VmIdentityDomain::new());
    let unknown = table
        .identity_domain()
        .mint_port(9999)
        .expect("valid test port");
    let result = table.close_port(&unknown).expect("local port");
    assert!(result.is_none());
}

#[test]
fn opening_rejects_nonlocal_owner_without_allocating_a_port() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let local = make_pid(&table, 1);
    let external = DreamPid::external(local.to_erly());
    let other_domain = VmIdentityDomain::new();
    let wrong_domain = other_domain.mint_pid(1, 0).expect("valid test pid");

    for owner in [external, wrong_domain] {
        let error = table
            .open_port(&cat_config(), owner, &handle)
            .expect_err("nonlocal owner must be rejected before spawn");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(table.is_empty(), "rejection must not allocate a port slot");
    }
}

#[test]
fn rights_bearing_operations_reject_same_number_nonlocal_identities() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 1);
    let port = table
        .open_port(&cat_config(), owner.clone(), &handle)
        .expect("open local port");
    let local_ref = make_ref(&table, 7);
    table
        .add_port_monitor(
            &port,
            PortMonitor {
                mref: local_ref.clone(),
                observer: owner.clone(),
                name: None,
            },
        )
        .expect("local monitor");

    let other_domain = VmIdentityDomain::new();
    let wrong_port = other_domain
        .mint_port(port.id())
        .expect("valid same-number port");
    let wrong_pid = other_domain
        .mint_pid(owner.id(), owner.serial())
        .expect("valid same-number pid");
    let ids = local_ref.ids();
    let wrong_ref = other_domain
        .mint_ref([ids[0], ids[1], ids[2]])
        .expect("valid same-number ref");
    let external_port = DreamPort::external(port.to_erly());
    let external_ref = DreamRef::external(local_ref.to_erly());

    assert_eq!(
        table.is_port_open(&wrong_port),
        Err(PortIdentityError::NonLocalPort)
    );
    assert_eq!(
        table.is_port_open(&external_port),
        Err(PortIdentityError::NonLocalPort)
    );
    assert_eq!(
        table.connect_port(&port, wrong_pid),
        Err(PortIdentityError::NonLocalPid)
    );
    assert_eq!(
        table.remove_port_monitor(&port, &wrong_ref),
        Err(PortIdentityError::NonLocalRef)
    );
    assert_eq!(
        table.remove_port_monitor(&port, &external_ref),
        Err(PortIdentityError::NonLocalRef)
    );
    assert_eq!(
        table
            .info_snapshot(&port)
            .expect("local port")
            .expect("port remains open")
            .owner,
        owner
    );
    assert_eq!(
        table.port_monitored_by(&port).expect("local port").len(),
        1,
        "rejected monitor removals must not mutate the monitor set"
    );

    let _ = table.close_port(&port);
}

/// `port_snapshot` captures the crash-dump fields for a real spawn port and
/// an in-VM ram_file port, and omits the ownerless IP tracers.
#[test]
fn port_snapshot_captures_spawn_and_ram_file() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());

    let spawn_owner = make_pid(&table, 1);
    let spawn_id = table
        .open_port(&cat_config(), spawn_owner.clone(), &handle)
        .expect("open spawn port");

    let ram_owner = make_pid(&table, 2);
    let ram_id = table
        .register_ram_file(false, ram_owner.clone())
        .expect("local owner");

    let snap = table.port_snapshot();
    assert_eq!(snap.len(), 2, "both owned ports must be snapshotted");

    let spawn = snap
        .iter()
        .find(|s| s.id == spawn_id.to_string())
        .expect("spawn port in snapshot");
    assert_eq!(spawn.slot, spawn_id.id());
    assert_eq!(spawn.connected_pid, spawn_owner.to_string());
    assert_eq!(spawn.name, "/bin/cat", "spawn port name is the program");
    assert!(spawn.binary_mode, "cat_config opens in binary mode");
    // The byte counters are present (Some) even at zero: a live host-driven
    // port always tracks them.
    assert!(spawn.input_bytes.is_some(), "spawn port tracks Input");
    assert!(spawn.output_bytes.is_some(), "spawn port tracks Output");
    assert!(spawn.queue_bytes.is_some(), "spawn port tracks Queue");

    let ram = snap
        .iter()
        .find(|s| s.id == ram_id.to_string())
        .expect("ram_file port in snapshot");
    assert_eq!(ram.connected_pid, ram_owner.to_string());
    assert_eq!(ram.name, "ram_file_drv", "ram_file driver name");
    // A ram_file port keeps an in-memory buffer, not a host byte stream, so
    // it reports no Input/Output/Queue counters (honest absence).
    assert_eq!(ram.input_bytes, None);
    assert_eq!(ram.output_bytes, None);
    assert_eq!(ram.queue_bytes, None);

    let _ = table.close_port(&spawn_id);
}

#[test]
fn close_ports_for_owner_removes_owned_ports() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner_a = make_pid(&table, 10);
    let owner_b = make_pid(&table, 99);
    let _p1 = table
        .open_port(&cat_config(), owner_a.clone(), &handle)
        .expect("open 1");
    let _p2 = table
        .open_port(&cat_config(), owner_a.clone(), &handle)
        .expect("open 2");
    let _p3 = table
        .open_port(&cat_config(), owner_b.clone(), &handle)
        .expect("open 3");

    assert_eq!(table.len(), 3);

    let closed = close_owned_fixture_ports(&mut table, &owner_a).expect("local owner");
    assert_eq!(closed.len(), 2, "owner_a has 2 ports");
    assert_eq!(table.len(), 1, "owner_b port remains");
}

#[test]
fn echo_port_drains_data() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let port_id = table
        .open_port(&echo_config(), make_pid(&table, 1), &handle)
        .expect("open_port");

    // Give the reader task time to receive output.
    handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

    let msgs = take_test_port_messages(&mut table);
    let data_msgs: Vec<_> = msgs
        .iter()
        .filter(|(id, _, _)| *id == port_id)
        .filter(|(_, _, m)| matches!(m, PortMessage::Data(_)))
        .collect();
    assert!(
        !data_msgs.is_empty(),
        "/bin/echo must deliver at least one Data message"
    );

    let _ = table.close_port(&port_id);
}

#[test]
fn connect_port_changes_owner() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner_a = make_pid(&table, 1);
    let owner_b = make_pid(&table, 2);
    let port_id = table
        .open_port(&cat_config(), owner_a.clone(), &handle)
        .expect("open_port");

    assert!(
        table
            .connect_port(&port_id, owner_b.clone())
            .expect("local identities")
    );
    let port = table
        .get(&port_id)
        .expect("local port")
        .expect("port must exist");
    assert_eq!(
        port.owner_pid, owner_b,
        "owner must have changed to owner_b"
    );

    // Closing for owner_b should now find the port; owner_a should find none.
    let closed_a = close_owned_fixture_ports(&mut table, &owner_a).expect("local owner");
    assert!(closed_a.is_empty(), "owner_a no longer owns any ports");
}

#[test]
fn port_ids_returns_all_open_port_ids() {
    // Local iteration remains available for the original table owner;
    // node-wide erlang:ports/0 uses the shared committed identity index.
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    assert_eq!(table.port_ids().count(), 0, "empty table must yield no IDs");

    let p1 = table
        .open_port(&cat_config(), make_pid(&table, 1), &handle)
        .expect("open port 1");
    let p2 = table
        .open_port(&cat_config(), make_pid(&table, 2), &handle)
        .expect("open port 2");

    let ids: Vec<_> = table.port_ids().collect();
    assert_eq!(ids.len(), 2, "two open ports must yield two IDs");
    assert!(ids.contains(&p1), "port_ids must include port 1 ID");
    assert!(ids.contains(&p2), "port_ids must include port 2 ID");

    let _ = table.close_port(&p1);
    assert_eq!(
        table.port_ids().count(),
        1,
        "after closing one port, one ID remains"
    );
}

// -----------------------------------------------------------------------
// Busy-port suspend event recording for system_monitor (chunk 3)
// -----------------------------------------------------------------------

#[test]
fn busy_port_command_records_suspend_event() {
    use std::sync::atomic::Ordering;
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 7);
    let port_id = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open cat");

    // Force the port busy (simulate a full output queue from a prior sender).
    table
        .get_mut(&port_id)
        .expect("local port")
        .expect("port present")
        .busy
        .store(true, Ordering::Release);

    // A `port_command` on the busy port records the suspending sender so the
    // scheduler can emit `{monitor, SusPid, busy_port, Port}`.
    let sender = make_pid(&table, 8);
    dreamvm_resources::async_bif::set_current_pid(sender.clone());
    let write = {
        let _g = handle.enter();
        table.write(&port_id, b"x")
    };
    dreamvm_resources::async_bif::clear_current_pid();

    // The monitor record and the sender's suspend answer come from the SAME
    // busy read: the write reports it, and the table records from that
    // report rather than from a second `port.is_busy()` of its own.
    assert!(
        write.expect("busy write must not fail").suspended,
        "a write to a busy port must report OTP's ERTS_PORT_OP_BUSY"
    );
    assert_eq!(
        take_test_busy_suspends(&mut table),
        vec![(sender, port_id)],
        "a busy port_command must record (SusPid, Port)"
    );
    // The drain is one-shot.
    assert!(
        take_test_busy_suspends(&mut table).is_empty(),
        "take_busy_suspends must clear the queue"
    );
}

#[test]
fn non_busy_port_command_records_no_suspend_event() {
    let handle = local_handle();
    let mut table = PortTable::new(VmIdentityDomain::new());
    let owner = make_pid(&table, 9);
    let port_id = table
        .open_port(&cat_config(), owner, &handle)
        .expect("open cat");

    let sender = make_pid(&table, 10);
    dreamvm_resources::async_bif::set_current_pid(sender);
    let write = {
        let _g = handle.enter();
        table.write(&port_id, b"x")
    };
    dreamvm_resources::async_bif::clear_current_pid();

    assert!(
        !write.expect("write must not fail").suspended,
        "a write to a non-busy port must report OTP's ERTS_PORT_OP_DONE"
    );
    assert!(
        take_test_busy_suspends(&mut table).is_empty(),
        "a non-busy port_command must not record a suspend event"
    );
}
