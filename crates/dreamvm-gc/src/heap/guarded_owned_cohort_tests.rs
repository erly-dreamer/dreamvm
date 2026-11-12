use core::convert::Infallible;

use dreamvm_term::{
    OwnedTerm, OwnedTermCohort, RegionSetIncomingMessageAllocation, VmIdentityDomain,
    VmIdentityRuntimeOwner,
};

use super::scope_detach::ProcessOwnedTermCohortDetachCore;
use super::*;

fn portable_small(value: i64) -> Option<OwnedTermCohort> {
    Some(
        OwnedTermCohort::new(vec![OwnedTerm::portable_small(value).unwrap()])
            .expect("one portable immediate is a valid cohort"),
    )
}

fn portable_batch() -> Option<Vec<OwnedTerm>> {
    Some(vec![
        OwnedTerm::portable_small(17).unwrap(),
        OwnedTerm::portable_small(29).unwrap(),
    ])
}

#[test]
fn persistent_write_detach_keeps_inline_and_literal_roles_in_order() {
    use core::num::NonZeroU64;
    use dreamvm_term::{
        ActivatedModuleLiteralSelection, ModuleLiteralActivationIdentity, ModuleLiteralInput,
    };
    use erly_etf::Term as EtfTerm;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(31)]);
    let literals = lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(1).unwrap(),
            ),
            |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let prepared =
        ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![
                literals
                    .select_role(literals.roles().first().unwrap())
                    .unwrap(),
            ],
            &lease,
        )
        .unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let compound = heap
        .region_set
        .install_prepared_same_vm_module_literal_batch(
            &lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let inline = heap.with_term_scope(|scope| scope.small(17).unwrap());
    for compound_first in [false, true] {
        let roots = if compound_first {
            [compound, inline]
        } else {
            [inline, compound]
        };
        let detached = heap.with_term_scope(|mut scope| {
            let session = scope
                .start_persistent_term_write_cohort_detach(&lease, roots.to_vec())
                .unwrap();
            assert!(core::mem::size_of::<ProcessOwnedTermCohortDetachSession>() <= 128);
            assert!(core::mem::size_of::<ProcessOwnedTermCohortDetachCancellation>() <= 128);
            let original_core = &session.core[0] as *const ProcessOwnedTermCohortDetachCore;
            let forward = session
                .prepare_owner_transfer_storage(&mut scope, &lease)
                .unwrap();
            let inverse = session
                .prepare_owner_rollback_storage(&mut scope, &lease)
                .unwrap();
            let transfer = session.into_prepared_owner_transfer(forward);
            assert_eq!(
                &transfer.core[0] as *const ProcessOwnedTermCohortDetachCore,
                original_core
            );
            let mut session = transfer.into_prepared_owner_restore(inverse);
            assert_eq!(
                &session.core[0] as *const ProcessOwnedTermCohortDetachCore,
                original_core
            );
            let initial =
                scope.advance_owned_term_cohort_detach_with_budget(&lease, &mut session, 0);
            assert_eq!(initial.work_performed, 0);
            assert!(matches!(
                initial.result.unwrap(),
                ProcessOwnedTermCohortDetachProgress::Pending
            ));
            let mut total_work = 0usize;
            let mut ready = false;
            let mut transferred_lower = false;
            for _ in 0..512 {
                let step =
                    scope.advance_owned_term_cohort_detach_with_budget(&lease, &mut session, 1);
                assert!(step.work_performed <= 1);
                scope
                    .with_term_ref(compound, |term| {
                        assert_eq!(
                            term.with_tuple_element(0, |field| field.as_small())
                                .unwrap(),
                            Some(Some(31))
                        );
                    })
                    .unwrap();
                scope
                    .with_term_ref(inline, |term| assert_eq!(term.as_small(), Some(17)))
                    .unwrap();
                total_work += step.work_performed;
                if session.detach.is_some() && !transferred_lower {
                    let root_count = session.root_count();
                    let forward = session
                        .prepare_owner_transfer_storage(&mut scope, &lease)
                        .unwrap();
                    let inverse = session
                        .prepare_owner_rollback_storage(&mut scope, &lease)
                        .unwrap();
                    let transfer = session.into_prepared_owner_transfer(forward);
                    assert_eq!(
                        &transfer.core[0] as *const ProcessOwnedTermCohortDetachCore,
                        original_core
                    );
                    session = transfer.into_prepared_owner_restore(inverse);
                    assert_eq!(session.root_count(), root_count);
                    transferred_lower = true;
                }
                match step.result.unwrap() {
                    ProcessOwnedTermCohortDetachProgress::Pending => {}
                    ProcessOwnedTermCohortDetachProgress::Ready => {
                        ready = true;
                        break;
                    }
                }
            }
            assert!(ready, "the bounded detach reaches Ready");
            assert!(
                transferred_lower,
                "the active lower detach transfers and restores"
            );
            assert!(total_work > 0, "the compound source is physically copied");
            scope
                .finish_owned_term_cohort_detach(&lease, &mut session)
                .result
                .unwrap()
        });
        let mut target = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut outputs = target.with_term_scope(|scope| [scope.nil(), scope.nil()]);
        target.with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_cohort_install(
                    &lease,
                    detached,
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    &mut outputs,
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install()
                .unwrap();
        });
        target.with_term_scope(|mut scope| {
            assert_eq!(
                scope
                    .with_term_ref(outputs[usize::from(compound_first)], |term| term.as_small())
                    .unwrap(),
                Some(17)
            );
            assert_eq!(
                scope
                    .with_term_ref(outputs[usize::from(!compound_first)], |term| term
                        .with_tuple_element(0, |field| field.as_small())
                        .unwrap())
                    .unwrap(),
                Some(Some(31))
            );
        });
    }
}

#[test]
fn guarded_source_survives_admission_and_scratch_rejection_then_moves_once() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());

    let mut admission_rejected = portable_small(17);
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_guarded_owned_term_cohort_install(
            &lease,
            &mut admission_rejected,
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("a portable small resolves no atom")
            },
            core::slice::from_mut(&mut output),
            |_admission| Err::<Rootset<'_>, _>("holder unavailable"),
        ) {
            Ok(_) => panic!("the rejected holder cannot prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        ProcessRegionOwnedTermCohortInstallPreparationFailure::Inventory("holder unavailable")
    ));
    assert!(admission_rejected.is_some());

    let mut scratch_rejected = portable_small(17);
    FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.set(true));
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_guarded_owned_term_cohort_install(
            &lease,
            &mut scratch_rejected,
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("a portable small resolves no atom")
            },
            core::slice::from_mut(&mut output),
            |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
        ) {
            Ok(_) => panic!("the rejected scratch cannot prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure
    ));
    assert!(scratch_rejected.is_some());

    let installed = heap.with_term_scope(|mut scope| {
        let installer = scope
            .prepare_guarded_owned_term_cohort_install(
                &lease,
                &mut scratch_rejected,
                |_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a portable small resolves no atom")
                },
                core::slice::from_mut(&mut output),
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .expect("the admitted retry prepares once");
        assert!(scratch_rejected.is_none());
        installer.install()
    });
    assert!(installed.is_ok());
    assert_eq!(
        heap.with_term_scope(|mut scope| {
            scope.with_term_ref(output, |term| term.as_small()).unwrap()
        }),
        Some(17)
    );
}

#[test]
fn guarded_batch_preserves_originals_until_successful_publication() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut outputs = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);

    let mut admission_rejected = portable_batch();
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_guarded_owned_term_import_batch_install(
            &lease,
            &mut admission_rejected,
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("portable smalls resolve no atoms")
            },
            &mut outputs,
            |_admission| Err::<Rootset<'_>, _>("holder unavailable"),
        ) {
            Ok(_) => panic!("the rejected holder cannot prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory("holder unavailable")
    ));
    assert_eq!(admission_rejected.as_ref().map(Vec::len), Some(2));

    let mut scratch_rejected = portable_batch();
    let original_batch = scratch_rejected.as_ref().unwrap().as_ptr();
    FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.set(true));
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_guarded_owned_term_import_batch_install(
            &lease,
            &mut scratch_rejected,
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("portable smalls resolve no atoms")
            },
            &mut outputs,
            |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
        ) {
            Ok(_) => panic!("the rejected scratch cannot prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure
    ));
    assert_eq!(scratch_rejected.as_ref().map(Vec::len), Some(2));

    let installed = heap.with_term_scope(|mut scope| {
        let installer = scope
            .prepare_guarded_owned_term_import_batch_install(
                &lease,
                &mut scratch_rejected,
                |_| -> Result<AtomIndex, Infallible> {
                    unreachable!("portable smalls resolve no atoms")
                },
                &mut outputs,
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .expect("the admitted retry prepares once");
        assert_eq!(scratch_rejected.as_ref().unwrap().as_ptr(), original_batch);
        installer.install_import_batch()
    });
    assert!(installed.is_ok());
    // Borrowed qualification keeps the producer's originals through install.
    // Their owner retires them only after that publication has succeeded.
    let originals = scratch_rejected.take().unwrap();
    assert_eq!(originals.as_ptr(), original_batch);
    drop(originals);
    assert_eq!(
        heap.with_term_scope(|mut scope| {
            [
                scope
                    .with_term_ref(outputs[0], |term| term.as_small())
                    .unwrap(),
                scope
                    .with_term_ref(outputs[1], |term| term.as_small())
                    .unwrap(),
            ]
        }),
        [Some(17), Some(29)]
    );
}

#[test]
fn failed_detach_pin_keeps_publication_and_cohort_for_deferred_retirement() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let foreign_runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_foreign_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
        let child = builder.small(73)?;
        let tuple = builder.tuple(&[child])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let mut source = heap.with_term_scope(|scope| scope.nil());
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |_| -> Result<dreamvm_term::AtomIndex, Infallible> {
                    unreachable!("the tuple fixture contains no atoms")
                },
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut source);
    });
    let source_identity = heap.region_set.root_scan_identity(&lease).unwrap();
    let live_registrations = lease.fragment_lifecycle_snapshot().live_registrations;
    let mut session = heap.with_term_scope(|mut scope| {
        scope
            .start_owned_term_cohort_detach(&lease, vec![source])
            .unwrap()
    });
    let mut work_performed = 0_usize;
    loop {
        let step = heap.with_term_scope(|mut scope| {
            scope.advance_owned_term_cohort_detach(&lease, &mut session)
        });
        work_performed = work_performed.saturating_add(step.work_performed);
        match step.result.unwrap() {
            ProcessOwnedTermCohortDetachProgress::Pending => {}
            ProcessOwnedTermCohortDetachProgress::Ready => break,
        }
    }
    assert!(work_performed > 0);
    let retained_roots = session.root_count();
    assert!(retained_roots > 0);
    let mut visited = 0;
    session.visit_roots_mut(|_| visited += 1);
    assert_eq!(retained_roots, visited);
    assert_eq!(
        lease.fragment_lifecycle_snapshot().live_registrations,
        live_registrations + 1
    );

    // A different admitted term domain reaches the real final pin tail but
    // cannot qualify this publication. The refusal must leave both the source
    // epoch and the prepared Fragment cohort in their original custody.
    let cancellation = heap.with_term_scope(|mut scope| {
        let finish = scope.finish_owned_term_cohort_detach(&foreign_lease, &mut session);
        assert_eq!(finish.work_performed, 1, "lease qualification is one unit");
        assert!(matches!(
            finish.result,
            Err(ProcessOwnedTermCohortDetachFailure::Fragment(
                dreamvm_term::RegionSetFragmentDetachRejection::TermDomain(
                    dreamvm_term::TermDomainClockRejection::DomainMismatch
                )
            ))
        ));
        assert_eq!(session.root_count(), retained_roots);
        let mut visited = 0;
        session.visit_roots_mut(|_| visited += 1);
        assert_eq!(retained_roots, visited);
        session.into_cancellation()
    });
    let source_identity_after = heap.region_set.root_scan_identity(&lease).unwrap();
    assert!(source_identity.same_publication(&source_identity_after));
    assert_eq!(
        source_identity.owner_generation(),
        source_identity_after.owner_generation()
    );
    assert_eq!(
        source_identity.scope_epoch(),
        source_identity_after.scope_epoch()
    );
    assert_eq!(
        lease.fragment_lifecycle_snapshot().live_registrations,
        live_registrations + 1,
        "the failed pin leaves the prepared Fragment registered until retirement"
    );
    cancellation
        .retire()
        .expect("prepared detach owners retire after the loan ends");
    assert_eq!(
        lease.fragment_lifecycle_snapshot().live_registrations,
        live_registrations,
        "the cancellation retires its Fragment after the source loan ends"
    );
}

#[test]
fn bare_float_off_heap_incoming_message_reports_fragment_words() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut source_heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let number = builder.float(42.5)?;
        builder.select_result(number)
    })
    .unwrap();
    let mut float_word = source_heap.with_term_scope(|scope| scope.nil());
    source_heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut float_word);
    });

    let owned_float =
        crate::heap::with_term_scope_retiring_detach(&mut source_heap, |mut scope, retirement| {
            scope.detach_owned_term(&lease, float_word, retirement)
        })
        .result
        .unwrap();

    let mut target_heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut outputs = target_heap.with_term_scope(|scope| [scope.nil()]);
    let mut batch = Some(vec![owned_float]);

    let commit = target_heap.with_term_scope(|mut scope| {
        let installer = scope
            .prepare_guarded_owned_term_import_batch_install(
                &lease,
                &mut batch,
                |_| -> Result<AtomIndex, Infallible> { unreachable!("floats resolve no atoms") },
                &mut outputs,
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .expect("the installer prepares");
        installer
            .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(0)))
            .install_import_batch()
            .unwrap()
    });

    assert!(commit.report.placed_in_fragment);
    assert!(commit.fragment_words > 0);
    assert_eq!(
        commit.fragment_words,
        commit.report.imported_allocation_words
    );
}

#[test]
fn cohort_core_admission_refusal_preserves_source_for_retry() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let root = heap.with_term_scope(|scope| scope.small(17).unwrap());
    let cancellation = heap.with_term_scope(|mut scope| {
        scope_detach::reject_next_cohort_core_admission();
        assert!(matches!(
            scope.start_owned_term_cohort_detach(&lease, vec![root]),
            Err(ProcessOwnedTermCohortDetachFailure::Scratch)
        ));
        scope
            .with_term_ref(root, |term| assert_eq!(term.as_small(), Some(17)))
            .unwrap();
        let session = scope
            .start_owned_term_cohort_detach(&lease, vec![root])
            .unwrap();
        session.into_cancellation()
    });
    cancellation.retire().unwrap();
}

#[test]
fn selected_send_observation_keeps_original_roles_after_inline_projection() {
    use dreamvm_term::SelectedSendCopyRole::{Ignore, Ordinary, PayloadLitopt};
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
        let child = builder.small(73)?;
        let leaf = builder.tuple(&[child])?;
        let tuple = builder.tuple(&[leaf, leaf])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let mut source = heap.with_term_scope(|scope| scope.nil());
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                plan,
                dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                    .unwrap(),
                |_| -> Result<dreamvm_term::AtomIndex, Infallible> { unreachable!() },
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut source);
    });
    let inline = heap.with_term_scope(|scope| scope.nil());
    let mut session = heap.with_term_scope(|mut scope| {
        scope
            .start_selected_send_cohort_detach(
                &lease,
                vec![inline, source, inline, source, source],
                vec![Ignore, PayloadLitopt, Ignore, Ordinary, Ignore],
            )
            .unwrap()
    });
    let mut pending = 0;
    loop {
        let step = heap.with_term_scope(|mut scope| {
            scope.advance_owned_term_cohort_detach_with_budget(&lease, &mut session, 1)
        });
        assert!(step.work_performed <= 1);
        match step.result.unwrap() {
            ProcessOwnedTermCohortDetachProgress::Pending => pending += 1,
            ProcessOwnedTermCohortDetachProgress::Ready => break,
        }
    }
    assert!(pending > 5);
    let output = heap.with_term_scope(|mut scope| {
        scope
            .finish_owned_term_cohort_detach(&lease, &mut session)
            .result
            .unwrap()
    });
    assert_eq!(output.len(), 5);
    let mut copy = session.take_selected_send_copy_observation().unwrap();
    assert_eq!(copy.role_purpose(0), Some(Ignore));
    assert_eq!(copy.role_purpose(1), Some(PayloadLitopt));
    assert_eq!(copy.role_purpose(3), Some(Ordinary));
    assert_eq!(copy.role_purpose(5), None);
    assert_eq!(
        (0..5).map(|role| copy.role_words(role)).collect::<Vec<_>>(),
        vec![Some(0), Some(7), Some(0), Some(7), Some(0)]
    );
    drop(copy.try_admit_literal_areas().unwrap());
    assert!(session.take_selected_send_copy_observation().is_none());
    let mut single = heap.with_term_scope(|mut scope| {
        scope
            .start_selected_send_cohort_detach(&lease, vec![source], vec![PayloadLitopt])
            .unwrap()
    });
    loop {
        let step = heap.with_term_scope(|mut scope| {
            scope.advance_owned_term_cohort_detach_with_budget(&lease, &mut single, 128)
        });
        if matches!(
            step.result.unwrap(),
            ProcessOwnedTermCohortDetachProgress::Ready
        ) {
            break;
        }
    }
    let output = heap.with_term_scope(|mut scope| {
        scope
            .finish_owned_term_cohort_detach(&lease, &mut single)
            .result
            .unwrap()
    });
    assert_eq!(output.len(), 1);
    assert_eq!(
        single
            .take_selected_send_copy_observation()
            .unwrap()
            .try_into_unretained_copy_words()
            .unwrap(),
        (7, None)
    );
}

#[test]
fn selected_send_invalidated_label_refuses_the_complete_paid_observation() {
    use core::num::NonZeroU64;
    use dreamvm_term::{
        ActivatedModuleLiteralSelection, ModuleLiteralActivationIdentity, ModuleLiteralInput,
        SelectedSendCopyRole::{Ordinary, PayloadLitopt},
        SelectedSendLiteralAdmissionFailure,
    };
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let value = erly_etf::Term::Tuple(vec![erly_etf::Term::SmallInteger(31)]);
    let literals = lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&value)],
            ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(1).unwrap(),
            ),
            |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = literals.resident_literal_area().unwrap().clone();
    area.enable_admission().unwrap();
    let prepared =
        ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![
                literals
                    .select_role(literals.roles().first().unwrap())
                    .unwrap(),
            ],
            &lease,
        )
        .unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let label = heap
        .region_set
        .install_prepared_same_vm_module_literal_batch(
            &lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let payload = heap.with_term_scope(|scope| scope.nil());
    let mut session = heap.with_term_scope(|mut scope| {
        scope
            .start_selected_send_cohort_detach(
                &lease,
                vec![payload, label],
                vec![PayloadLitopt, Ordinary],
            )
            .unwrap()
    });
    loop {
        let step = heap.with_term_scope(|mut scope| {
            scope.advance_owned_term_cohort_detach_with_budget(&lease, &mut session, 1)
        });
        assert!(step.work_performed <= 1);
        assert_eq!(area.outstanding_admissions(), 0);
        if matches!(
            step.result.unwrap(),
            ProcessOwnedTermCohortDetachProgress::Ready
        ) {
            break;
        }
    }
    let output = heap.with_term_scope(|mut scope| {
        scope
            .finish_owned_term_cohort_detach(&lease, &mut session)
            .result
            .unwrap()
    });
    let copy = session.take_selected_send_copy_observation().unwrap();
    assert_eq!(copy.paid_copy_words(), Some((0, Some(2))));
    let mut copy = copy
        .try_into_unretained_copy_words()
        .expect_err("retained literal ownership requires the original final admission transaction");
    assert_eq!(copy.paid_copy_words(), Some((0, Some(2))));
    area.close_admission();
    assert!(matches!(
        copy.try_admit_literal_areas(),
        Err(SelectedSendLiteralAdmissionFailure::NeedsReprice)
    ));
    assert_eq!(
        copy.role_words(0),
        None,
        "inline payload is not a complete ready receipt"
    );
    assert_eq!(copy.role_words(1), None);
    assert_eq!(copy.paid_copy_words(), None);
    assert_eq!(
        copy.role_purpose(1),
        Some(Ordinary),
        "captured token purpose survives invalidation"
    );
    assert_eq!(area.outstanding_admissions(), 0);
    assert_eq!(output.len(), 2);
    assert_eq!(
        heap.with_term_scope(|mut scope| scope
            .with_term_ref(label, |term| {
                term.with_tuple_element(0, |child| child.as_small())
                    .unwrap()
                    .unwrap()
            })
            .unwrap()),
        Some(31)
    );
}

#[test]
fn selected_owned_send_preserves_inline_roles_and_transfer_custody() {
    use dreamvm_term::SelectedSendCopyRole::{Ignore, Ordinary, PayloadLitopt};

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut roots = vec![
        OwnedTerm::portable_nil(),
        OwnedTerm::portable_small(73).unwrap(),
    ];
    let mut preparation = heap.with_term_scope(|mut scope| {
        assert!(
            scope
                .start_selected_owned_send_preparation(&lease, &mut roots, vec![Ignore, Ordinary])
                .is_err()
        );
        assert_eq!(roots.len(), 2);
        assert!(roots[0].is_portable_nil());
        assert_eq!(roots[1].as_portable_small(), Some(73));
        scope
            .start_selected_owned_send_preparation(
                &lease,
                &mut roots,
                vec![PayloadLitopt, Ordinary],
            )
            .unwrap()
    });
    assert!(roots.is_empty());
    assert!(core::mem::size_of::<ProcessSelectedOwnedSendPreparation>() <= 128);
    assert!(core::mem::size_of::<ProcessOwnedTermCohortDetachCancellation>() <= 128);
    let cancellation = heap.with_term_scope(|mut scope| {
        let zero =
            scope.advance_selected_owned_send_preparation_with_budget(&lease, &mut preparation, 0);
        assert_eq!(zero.work_performed, 0);
        assert!(matches!(
            zero.result.unwrap(),
            ProcessOwnedTermCohortDetachProgress::Pending
        ));

        let forward = preparation
            .prepare_owner_transfer_storage(&mut scope, &lease)
            .unwrap();
        let inverse = preparation
            .prepare_owner_rollback_storage(&mut scope, &lease)
            .unwrap();
        let transfer = preparation.into_prepared_owner_transfer(forward);
        transfer.validate_owner_restore(&mut scope, &lease).unwrap();
        preparation = transfer.into_prepared_owner_restore(inverse);

        let mut ready = false;
        for _ in 0..512 {
            let step = scope.advance_selected_owned_send_preparation_with_budget(
                &lease,
                &mut preparation,
                1,
            );
            assert!(step.work_performed <= 1);
            if matches!(
                step.result.unwrap(),
                ProcessOwnedTermCohortDetachProgress::Ready
            ) {
                ready = true;
                break;
            }
        }
        assert!(
            ready,
            "an all-inline paid prefix completes without a compound root"
        );
        let (outputs, mut copy) = scope
            .finish_selected_owned_send_preparation(&lease, &mut preparation)
            .result
            .unwrap();
        assert_eq!(outputs.len(), 2);
        assert!(outputs[0].is_portable_nil());
        assert_eq!(outputs[1].as_portable_small(), Some(73));
        assert_eq!(copy.paid_copy_words(), Some((0, Some(0))));
        drop(copy.try_admit_literal_areas().unwrap());
        let original = preparation.into_cancellation();
        let mut retry_inputs = outputs;
        let mut retry = scope
            .start_selected_owned_send_preparation(
                &lease,
                &mut retry_inputs,
                vec![PayloadLitopt, Ordinary],
            )
            .unwrap();
        retry.retain_previous_observation(copy);
        let (sources, previous, partial) = retry.into_retry();
        assert!(sources[0].is_portable_nil());
        assert_eq!(sources[1].as_portable_small(), Some(73));
        let mut previous = previous.unwrap();
        assert_eq!(previous.paid_copy_words(), None);
        assert!(matches!(
            previous.try_admit_literal_areas(),
            Err(dreamvm_term::SelectedSendLiteralAdmissionFailure::NeedsReprice)
        ));
        (original, partial)
    });
    cancellation.0.retire().unwrap();
    cancellation.1.retire().unwrap();
}
