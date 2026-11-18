//! Failure custody at the real fitting callback, with distinct resident homes.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug)]
enum Case {
    Pending,
    Literal,
    WakePanic,
}

#[test]
fn routed_fitting_send_retains_pending_and_literal_sources_after_refusal() {
    for case in [Case::Pending, Case::Literal] {
        exercise(case);
    }
}

#[test]
fn routed_fitting_send_wake_panic_keeps_one_message_and_monitor_prefix() {
    exercise(Case::WakePanic);
}

fn exercise(case: Case) {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(move || exercise_on_home(case))
        .unwrap()
        .join()
        .unwrap();
}

fn exercise_on_home(case: Case) {
    let primary =
        crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new()).unwrap();
    let mut schedulers = crate::SchedulerSet::build(primary, 2).into_schedulers();
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .unwrap();
    let lowered = dreamvm_ir::lower(
        &beam,
        schedulers[0].arc_environment().bifs.bif_table.as_ref(),
    )
    .unwrap();
    let module = schedulers[0]
        .activate_portable_module(Arc::new(lowered))
        .unwrap();
    let mut spawn = |home: usize| {
        let scheduler = &mut schedulers[home];
        let pid = scheduler.spawn_activated_module(
            Arc::clone(&module),
            crate::EntryPoint {
                function: scheduler
                    .atom_table()
                    .intern(if home == 1 {
                        "bang_after_receive"
                    } else {
                        "receive_one"
                    })
                    .unwrap(),
                args: if home == 1 {
                    vec![OwnedTerm::portable_nil(), OwnedTerm::portable_nil()]
                } else {
                    Vec::new()
                },
            },
            SpawnOpts::default(),
        );
        let mut waiting = false;
        for _ in 0..32 {
            if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref owner) if owner == &pid)
            {
                waiting = true;
                break;
            }
        }
        assert!(
            waiting,
            "the real receive fixture parks on its published home"
        );
        pid
    };
    let receiver = spawn(1);
    let sender = spawn(0);
    let kernel = &mut schedulers[0].kernel;
    assert_eq!(kernel.state.resolve_home(&receiver), Some(1));
    let wakes = Arc::new(AtomicUsize::new(0));
    if matches!(case, Case::WakePanic) {
        let wakes = Arc::clone(&wakes);
        kernel.state.set_cross_sched_waker(Box::new(move |home| {
            assert_eq!(home, 1);
            wakes.fetch_add(1, Ordering::SeqCst);
            panic!("post-acceptance routed wake");
        }));
    }
    let reference = kernel.state.mint_ref();
    let mut lease = kernel.residents.lease_pid(&sender).unwrap().unwrap();
    let retirement = std::cell::RefCell::new(None);
    let mut receipt = None;
    let mut cleanup_spare = Some(PreparedResidentTerminalCleanupOwner::try_new().unwrap());
    let mut original_source = None;
    let mut literal_image = None;
    let mut literal_custody = None;
    lease.with_active_beam(|scope| {
        let (_, mut source, _, resident) = scope.into_parts();
        let mut context = ResidentCallbackContext {
            state: &mut kernel.state,
            residents: ResidentAccess::Current(resident),
            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
            pending_selected_timer_delivery: None,
        };
        retire_empty_current_action(&mut context);
        assert!(!context.residents.has_required_inbox_prefix(), "fixture has no required prefix");
        context.residents.with_current_read(|current| {
            assert!(!current.has_current_pending_action(), "fixture has no pending Action");
            assert!(!current.process().has_selected_seq_trace_token());
        });
        assert!(context.state.prepare_resident_delivery_route(&receiver).unwrap().is_some(), "fixture has a published route");
        assert!(prepare_dispatcher_effect_containment(
            &mut context, &sender, &mut kernel.host_attachments, &mut kernel.fibers,
            &mut cleanup_spare, &mut receipt,
        ).is_some(), "fixture admits original terminal containment");
        let term_lease = context.state.term_domain_lease();
        let mut message = source.nil();
        let empty = source.observation();
        assert_eq!(empty.young_len, 0, "the fresh fixture has no heap-bearing roots");
        assert_eq!(empty.old_len, 0);
        assert_eq!(empty.cold_allocation_words, 0);
        match case {
            Case::Pending => {
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let seven = builder.small(7)?;
                    let tuple = builder.tuple(&vec![seven; 1024])?;
                    builder.select_result(tuple)
                }).unwrap();
                // The fresh task and resident contain only immediate nil roots.
                let (built, _, _, incident) = source.prepare_term_build(
                    term_lease, plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                ).unwrap().build().unwrap().into_parts();
                assert!(!incident);
                built.publish_into(&mut message);
            }
            Case::Literal => {
                use dreamvm_term::{ActivatedModuleLiteralSelection, ModuleLiteralActivationIdentity, ModuleLiteralInput};
                let value = erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(31)]);
                let image = term_lease.activate_module_literal_image(
                    &[ModuleLiteralInput::etf(&value)],
                    ModuleLiteralActivationIdentity::new(1.try_into().unwrap(), 1.try_into().unwrap()),
                    |atom| Ok::<_, core::convert::Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
                ).unwrap();
                image.resident_literal_area().unwrap().enable_admission().unwrap();
                let prepared = ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
                    vec![image.select_role(image.roles().first().unwrap()).unwrap()], term_lease,
                ).unwrap();
                let (built, _, incident) = source.prepare_same_vm_module_literal_batch_install(
                    term_lease, prepared,
                    |_| Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                ).unwrap().install().unwrap().into_parts();
                assert!(!incident);
                let (span, custody) = built.into_values().next().unwrap()
                    .publish_into_with_fragment_span(&mut message);
                assert!(span.is_none());
                literal_custody = Some(custody);
                literal_image = Some(image);
            }
            Case::WakePanic => {
                context.residents.with_current_scope(|current| {
                    let process = current.process_mut();
                    process.try_reserve_selected_process_monitor_origin().unwrap();
                    process.commit_selected_process_monitor_origin(reference.clone(), receiver.clone());
                    process.rare_mut().pending_local_monitor = Some(reference.clone());
                });
            }
        }
        original_source = Some(message);
        let before = source.observation();
        let mut debit = None;
        let outcome = try_dispatcher_owner_local_effect(
            &mut context, &mut source, &sender,
            dreamvm_process::FittingOwnerLocalEffect::Send {
                target: dreamvm_process::FittingOwnerLocalSendTarget::Pid(&receiver),
                message, priority: false, copy_debit: &mut debit,
            },
            &mut kernel.host_attachments, &mut kernel.fibers, None,
            &mut cleanup_spare, &mut receipt, &retirement,
        );
        assert_eq!(source.observation(), before, "bounded detach leaves the source owner unchanged");
        source.with_term_ref(message, |_| ()).unwrap();
        if matches!(case, Case::WakePanic) {
            assert_eq!(outcome, dreamvm_process::FittingOwnerLocalEffectResult::Published);
            assert!(debit.is_some());
            assert!(retirement.borrow().is_none());
            context.residents.with_current_read(|current| {
                assert!(current.process().rare_opt().unwrap().pending_local_monitor.is_none());
            });
        } else {
            assert_eq!(outcome, dreamvm_process::FittingOwnerLocalEffectResult::Miss, "{case:?}");
            assert!(debit.is_none());
            let bank = retirement.borrow();
            let (owner, held) = bank.as_ref().expect("refused ownership survives the source loan");
            assert_eq!(owner, &sender);
            assert!(held.active.is_none());
            match case {
                Case::Pending => assert!(held.cancellation.is_some()),
                Case::Literal => {
                    assert!(held.cohort.is_some());
                    assert!(held.observation.is_some());
                    assert!(held.cancellation.is_none());
                }
                Case::WakePanic => unreachable!(),
            }
        }
    }).unwrap();
    lease.finish_parked();
    if let Some((owner, held)) = retirement.borrow_mut().take() {
        assert_eq!(owner, sender);
        held.retire().unwrap();
    }
    // The caller's original root and literal custody outlive refused output
    // retirement. No collection or heap mutation occurs between these loans.
    let mut detach_retirement = None;
    let mut lease = kernel.residents.lease_pid(&sender).unwrap().unwrap();
    let original = lease
        .with_active_beam(|scope| {
            let (_, mut source, _, _) = scope.into_parts();
            source
                .detach_owned_term(
                    kernel.state.term_domain_lease(),
                    original_source.unwrap(),
                    &mut detach_retirement,
                )
                .result
                .unwrap()
        })
        .unwrap();
    lease.finish_parked();
    if let Some(cancellation) = detach_retirement {
        cancellation.retire().unwrap();
    }
    let expected = match case {
        Case::Pending => erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(7); 1024]),
        Case::Literal => erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(31)]),
        Case::WakePanic => erly_etf::Term::Nil,
    };
    assert_eq!(
        dreamvm_etf::owned_to_etf(original).unwrap(),
        expected,
        "original source survives refused-owner retirement"
    );
    drop((literal_custody, literal_image));
    drop(receipt);
    if matches!(case, Case::WakePanic) {
        // The callback panic leaves its durable notice for ordinary polling.
        // The selective fixture keeps nil unread while its owner folds MONITOR.
        for _ in 0..32 {
            let outcome = schedulers[1].run_one();
            assert!(!matches!(
                outcome,
                crate::RunResult::Exited(..) | crate::RunResult::Exception(..)
            ));
            if schedulers[1]
                .kernel
                .with_resident(&receiver, |process| process.inbox.message_len() == 1)
                .unwrap()
            {
                break;
            }
        }
    }
    let peer = &mut schedulers[1].kernel;
    peer.drain_native_process_signals(&receiver);
    let value = peer.test_take_mailbox_message(&receiver).unwrap();
    if matches!(case, Case::WakePanic) {
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(
            dreamvm_etf::owned_to_etf(value.unwrap()).unwrap(),
            erly_etf::Term::Nil
        );
        peer.with_resident(&receiver, |process| {
            assert_eq!(
                process.rare_opt().unwrap().monitors_in.get(&reference),
                Some(&sender)
            );
        })
        .unwrap();
    } else {
        assert!(
            value.is_none(),
            "a refused fitting attempt publishes nothing"
        );
    }
    assert!(
        peer.test_take_mailbox_message(&receiver).unwrap().is_none(),
        "no duplicate message"
    );
}

#[test]
fn same_home_routed_copy_preserves_one_claim_behind_inbox_control() {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            for pending_control in [false, true] {
                exercise_same_home_pending_control(pending_control);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

fn exercise_same_home_pending_control(pending_control: bool) {
    let primary =
        crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new()).unwrap();
    let mut schedulers = crate::SchedulerSet::build(primary, 2).into_schedulers();
    let scheduler = &mut schedulers[0];
    let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "selected_send_destinations",
    ))
    .unwrap();
    let portable =
        dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = scheduler
        .activate_portable_module(Arc::new(portable))
        .unwrap();
    let mut spawn_waiting = || {
        let pid = scheduler.spawn_activated_module(
            Arc::clone(&module),
            crate::EntryPoint {
                function: scheduler.atom_table().intern("bang_after_receive").unwrap(),
                args: vec![OwnedTerm::portable_nil(), OwnedTerm::portable_nil()],
            },
            SpawnOpts::default(),
        );
        assert!(
            (0..32).any(|_| matches!(
                scheduler.run_one(), crate::RunResult::Waiting(ref waiting) if waiting == &pid
            )),
            "the real fixture parks before publication"
        );
        pid
    };
    let receiver = spawn_waiting();
    let sender = spawn_waiting();
    let kernel = &mut scheduler.kernel;
    assert_eq!(kernel.state.resolve_home(&receiver), Some(0));
    kernel
        .with_resident_mut(&receiver, |process| {
            assert!(!process.has_staged_arrival());
            if pending_control {
                process
                    .inbox
                    .push_signal(dreamvm_process::Signal::UnlinkAck {
                        from: receiver.clone(),
                        id: 1,
                    });
                assert!(process.has_pending_signals());
            }
        })
        .unwrap();
    let mut lease = kernel.residents.lease_pid(&sender).unwrap().unwrap();
    let retirement = std::cell::RefCell::new(None);
    let mut receipt = None;
    let mut cleanup_spare = Some(PreparedResidentTerminalCleanupOwner::try_new().unwrap());
    lease
        .with_active_beam(|scope| {
            let (_, mut source, _, resident) = scope.into_parts();
            let mut context = ResidentCallbackContext {
                state: &mut kernel.state,
                residents: ResidentAccess::Current(resident),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            retire_empty_current_action(&mut context);
            let mut debit = None;
            let message = source.nil();
            assert_eq!(
                try_dispatcher_owner_local_effect(
                    &mut context,
                    &mut source,
                    &sender,
                    dreamvm_process::FittingOwnerLocalEffect::Send {
                        target: dreamvm_process::FittingOwnerLocalSendTarget::Pid(&receiver),
                        message,
                        priority: false,
                        copy_debit: &mut debit,
                    },
                    &mut kernel.host_attachments,
                    &mut kernel.fibers,
                    None,
                    &mut cleanup_spare,
                    &mut receipt,
                    &retirement,
                ),
                dreamvm_process::FittingOwnerLocalEffectResult::Published
            );
            assert!(debit.is_some());
            assert!(retirement.borrow().is_none());
        })
        .unwrap();
    lease.finish_parked();
    drop(receipt);
    // The original Inbox control is still pending. This ordinary second send
    // must append to the same routed consumer, before either message is folded.
    assert!(kernel.test_deliver_owned_message(&receiver, OwnedTerm::portable_small(73).unwrap()));
    let mut ready = false;
    for _ in 0..64 {
        let step = scheduler.run_one();
        assert!(
            !matches!(
                step,
                crate::RunResult::Exited(..) | crate::RunResult::Exception(..)
            ),
            "the selective receiver retains both unmatched messages: {step:?}"
        );
        if scheduler.kernel.with_resident(&receiver, |process| {
            process.inbox.message_len() == 2
                && !process.has_staged_arrival()
                && !process.has_pending_signals()
        }) == Some(true)
        {
            ready = true;
            break;
        }
    }
    assert!(
        ready,
        "the original scheduler finishes deferred arrival and signal work"
    );
    let kernel = &mut scheduler.kernel;
    for expected in [erly_etf::Term::Nil, erly_etf::Term::SmallInteger(73)] {
        let message = kernel
            .test_take_mailbox_message(&receiver)
            .unwrap()
            .unwrap();
        assert_eq!(dreamvm_etf::owned_to_etf(message).unwrap(), expected);
    }
    assert!(
        kernel
            .test_take_mailbox_message(&receiver)
            .unwrap()
            .is_none(),
        "each accepted source is delivered once"
    );
    assert!(
        !kernel
            .with_resident(&receiver, |process| process.has_staged_arrival())
            .unwrap()
    );
}

#[test]
fn cross_home_send_yields_cleanly_when_sibling_seals_term_domain() {
    std::thread::Builder::new()
        .stack_size(crate::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let primary =
                crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                    .unwrap();
            let mut schedulers = crate::SchedulerSet::build(primary, 2).into_schedulers();
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "selected_send_destinations",
            ))
            .unwrap();
            let lowered = dreamvm_ir::lower(
                &beam,
                schedulers[0].arc_environment().bifs.bif_table.as_ref(),
            )
            .unwrap();
            let module = schedulers[0]
                .activate_portable_module(Arc::new(lowered))
                .unwrap();

            let receive_fn = schedulers[1].atom_table().intern("receive_one").unwrap();
            let receiver = schedulers[1].spawn_activated_module(
                Arc::clone(&module),
                crate::EntryPoint {
                    function: receive_fn,
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            );
            assert!(
                (0..32).any(|_| matches!(
                    schedulers[1].run_one(),
                    crate::RunResult::Waiting(ref pid) if pid == &receiver
                )),
                "receiver parks on the sibling scheduler"
            );

            // Exceed `PortableSmallMessage`'s node bound so cross-home send uses
            // `Fragment` detachment and hits the closing term-domain gate.
            let payload = erly_etf::Term::Tuple(
                (0_u8..32)
                    .map(erly_etf::Term::SmallInteger)
                    .collect(),
            );
            let send_fn = schedulers[0].atom_table().intern("bang").unwrap();
            let entry = schedulers[0]
                .prepare_selected_direct_entry(
                    send_fn,
                    &[erly_etf::Term::Pid(receiver.to_erly()), payload],
                )
                .unwrap();
            let sender = schedulers[0].spawn_activated_module(
                Arc::clone(&module),
                entry,
                SpawnOpts::default(),
            );
            assert_eq!(schedulers[0].kernel.state.resolve_home(&sender), Some(0));
            assert_eq!(schedulers[0].kernel.state.resolve_home(&receiver), Some(1));

            // Simulate a sibling scheduler sealing VM term publication via
            // `erlang:halt` while `schedulers[0]` still runs its active slot.
            schedulers[1].begin_vm_shutdown();

            let outcome = schedulers[0].run_one();
            assert!(
                matches!(outcome, crate::RunResult::Yielded(ref pid) if pid == &sender),
                "the running send yields its retained request cleanly under domain close: {outcome:?}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
