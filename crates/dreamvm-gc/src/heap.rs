//! Per-process heap and generational collection policy.
//!
//! The selected ProcessHeap owns one RegionSet and collects through a complete
//! mutable execution-word inventory.
//!
//! Heap sizing follows the pinned 64-bit OTP reference: a 233-word initial
//! young heap, OTP's Fibonacci-plus-growth table, a fixed old-space limit
//! between full sweeps, and `u16::MAX` minor collections by default. A major
//! collection discards old space and resizes young space to the survivor set.
//!
//! Resource retirement is part of the RegionSet owner transaction.

use std::time::Instant;

#[cfg(test)]
std::thread_local! {
    static FAIL_NEXT_GUARDED_ROOT_SCRATCH: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
    static REPLACEMENT_OWNER_EXIT_FANOUT_STORAGE_FAULT: std::cell::Cell<Option<ReplacementOwnerExitFanoutStorageFault>> = const {
        std::cell::Cell::new(None)
    };
}

#[cfg(feature = "test-observability")]
std::thread_local! {
    static TEST_NEXT_PROCESS_REGION_TERM_BUILD_RETIREMENT_INCIDENT: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(feature = "test-observability")]
fn take_test_process_region_term_build_retirement_incident() -> bool {
    TEST_NEXT_PROCESS_REGION_TERM_BUILD_RETIREMENT_INCIDENT.with(|armed| armed.replace(false))
}

/// Make the next committed RegionSet-replacing process term build report an
/// old-owner retirement incident.
///
/// This test-only observation seam changes only the incident bit returned
/// after the RegionSet replacement has committed. It does not bypass term
/// construction, root rewriting, heap accounting, or result publication.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub fn test_arm_process_region_term_build_retirement_incident() {
    TEST_NEXT_PROCESS_REGION_TERM_BUILD_RETIREMENT_INCIDENT.with(|armed| {
        assert!(
            !armed.replace(true),
            "a term-build retirement incident is already armed"
        );
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplacementOwnerExitFanoutStorageFault {
    Destinations,
    DestinationRole,
    Cohorts,
}

fn take_replacement_owner_exit_fanout_storage_fault(
    #[cfg_attr(not(test), allow(unused_variables))] point: ReplacementOwnerExitFanoutStorageFault,
) -> bool {
    #[cfg(test)]
    {
        REPLACEMENT_OWNER_EXIT_FANOUT_STORAGE_FAULT.with(|armed| {
            (armed.get() == Some(point))
                .then(|| armed.set(None))
                .is_some()
        })
    }
    #[cfg(not(test))]
    {
        false
    }
}

#[cfg(test)]
mod process_heap_owner_transfer_tests {
    use super::*;
    use dreamvm_term::{VmIdentityDomain, VmIdentityRuntimeOwner};

    #[test]
    fn refused_target_install_returns_exact_original_heap_without_new_admission() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, source_lease) = runtime.claim_term_domain_owner().unwrap();
        let target_lease = owner.acquire_scheduler_lease().unwrap();
        let heap = ProcessHeap::new_in_term_domain(&source_lease).unwrap();
        let original = heap.region_set.root_scan_identity(&source_lease).unwrap();
        let transfer = heap
            .prepare_owner_transfer(&source_lease, |_| Ok::<_, ()>(()))
            .unwrap_or_else(|_| panic!("the intact empty source inventory admits"));
        let transfer = std::thread::spawn(move || {
            let (heap, receipt) = transfer
                .install(&target_lease)
                .unwrap_or_else(|_| panic!("the exact heap installs for target preflight"));
            let sibling = ProcessHeap::new_in_term_domain(&target_lease).unwrap();
            let (error, sibling, receipt) = match receipt.undo_install(sibling, &target_lease) {
                Err(refusal) => refusal,
                Ok(_) => panic!("an unrelated heap cannot join original flight custody"),
            };
            assert!(matches!(
                error,
                ProcessHeapOwnerTransferFailure::PublicationChanged
            ));
            drop(sibling);
            receipt
                .undo_install(heap, &target_lease)
                .unwrap_or_else(|_| panic!("refused target preflight returns original custody"))
        })
        .join()
        .unwrap();
        let (mut heap, receipt) = transfer
            .install(&source_lease)
            .unwrap_or_else(|_| panic!("original heap returns to its source seat"));
        heap.with_term_scope(|scope| receipt.validate(&scope, &source_lease).unwrap());
        assert!(
            original.same_publication(&heap.region_set.root_scan_identity(&source_lease).unwrap())
        );
        drop(receipt);
    }

    #[test]
    fn original_heap_transfer_retains_refusals_and_joins_only_same_publication() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let foreign_runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_foreign_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let root = heap.with_term_scope(|scope| scope.nil());
        let original = heap.region_set.root_scan_identity(&lease).unwrap();

        let (error, heap) = match heap.prepare_owner_transfer(&foreign_lease, |_| Ok::<_, ()>(())) {
            Err(refusal) => refusal,
            Ok(_) => panic!("a foreign lease cannot withdraw the original heap"),
        };
        assert!(matches!(
            error,
            ProcessHeapOwnerTransferFailure::TermDomain(_)
        ));
        let (error, heap) = match heap.prepare_owner_transfer(&lease, |_| Err("unsealed holder")) {
            Err(refusal) => refusal,
            Ok(_) => panic!("failed complete inventory admission must retain the heap"),
        };
        assert!(matches!(
            error,
            ProcessHeapOwnerTransferFailure::Inventory("unsealed holder")
        ));
        assert!(original.same_publication(&heap.region_set.root_scan_identity(&lease).unwrap()));

        let transfer = heap
            .prepare_owner_transfer(&lease, |admission| admission.admit(root).map(|_| ()))
            .unwrap_or_else(|_| panic!("the original nil root qualifies"));
        let transfer = match transfer.install(&foreign_lease) {
            Err((ProcessHeapOwnerTransferFailure::TermDomain(_), transfer)) => transfer,
            _ => panic!("foreign installation must return intact custody"),
        };
        let worker_lease = owner.acquire_scheduler_lease().unwrap();
        let heap = std::thread::spawn(move || {
            let (mut heap, receipt) = transfer
                .install(&worker_lease)
                .unwrap_or_else(|_| panic!("the original heap installs on its destination"));
            let mut sibling = ProcessHeap::new_in_term_domain(&worker_lease).unwrap();
            sibling.with_term_scope(|scope| {
                assert!(matches!(
                    receipt.validate(&scope, &worker_lease),
                    Err(ProcessHeapOwnerTransferFailure::PublicationChanged)
                ));
            });
            heap.with_term_scope(|scope| receipt.validate(&scope, &worker_lease).unwrap());
            drop(receipt);
            heap
        })
        .join()
        .unwrap();
        assert!(original.same_publication(&heap.region_set.root_scan_identity(&lease).unwrap()));
        drop(heap);
    }
}

#[cfg(test)]
mod guarded_owned_cohort_tests {
    use core::convert::Infallible;

    use dreamvm_term::{OwnedTerm, OwnedTermCohort, VmIdentityDomain, VmIdentityRuntimeOwner};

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
    fn guarded_batch_survives_admission_and_scratch_rejection_then_moves_once() {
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
            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory(
                "holder unavailable"
            )
        ));
        assert_eq!(admission_rejected.as_ref().map(Vec::len), Some(2));

        let mut scratch_rejected = portable_batch();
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
            assert!(scratch_rejected.is_none());
            installer.install_import_batch()
        });
        assert!(installed.is_ok());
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
}

#[cfg(test)]
mod bounded_cons_process_facade_tests {
    use super::*;
    use core::convert::Infallible;

    fn cons_plan() -> PreparedTermBuildPlan {
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let mut tail = builder.existing(roots.get(0).unwrap())?;
            let head = builder.small(7)?;
            for _ in 0..64 {
                tail = builder.cons(head, tail)?;
            }
            builder.select_result(tail)
        })
        .unwrap()
    }

    #[test]
    fn rootless_pid_capacity_receipt_rejects_changed_publication() {
        let identity = dreamvm_term::VmIdentityDomain::new();
        let vm = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
        let (_domain, lease) = vm.claim_term_domain_owner().unwrap();
        let pid = identity.mint_pid(41, 7).unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        heap.with_term_scope(|mut scope| {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let pid = builder.pid(pid)?;
                builder.select_result(pid)
            })
            .unwrap();
            let pending = match scope
                .try_rootless_pid_build(&lease, plan, |_| -> Result<AtomIndex, Infallible> {
                    unreachable!()
                })
                .unwrap()
            {
                ProcessRegionRootlessPidBuildAttempt::NeedsInventory(pending) => pending,
                _ => panic!("empty heap retains the PID capacity receipt"),
            };
            let replacement = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(7)?;
                let tuple = builder.tuple(&[value])?;
                builder.select_result(tuple)
            })
            .unwrap();
            let _ = scope
                .prepare_term_build(
                    &lease,
                    replacement,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap();
            assert!(matches!(
                scope.prepare_rootless_pid_build_with_inventory(
                    &lease,
                    pending,
                    |_| -> Result<Rootset<'_>, Infallible> {
                        panic!("stale receipt refuses before root admission")
                    },
                ),
                Err(ProcessRegionRootlessPidBuildFailure::Build(
                    RegionSetTermBuildRejection::InvalidBuiltTerm,
                ))
            ));
        });
    }

    #[test]
    fn cons_inventory_refusal_retries_and_growth_preserves_unselected_roots() {
        let vm = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = vm.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut accumulator = heap.with_term_scope(|scope| scope.nil());
        let mut unrelated = accumulator;
        let initial = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(99)?;
            let tuple = builder.tuple(&[value])?;
            builder.select_result(tuple)
        })
        .unwrap();
        heap.with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    initial,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0
                .publish_into(&mut unrelated);
        });
        let mut appended = 0;
        let mut grew = 0;
        let mut refused = false;
        for _ in 0..4 {
            heap.with_term_scope(|mut scope| {
                let capture = |scope: &mut ProcessTermScope<'_>| {
                    let pin = scope
                        .with_term_ref(accumulator, |value| ProcessTermScope::pin_term_ref(&value))
                        .unwrap()
                        .unwrap();
                    scope
                        .try_bounded_cons_build(
                            &lease,
                            cons_plan(),
                            vec![pin],
                            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                        )
                        .unwrap()
                };
                let built = match capture(&mut scope) {
                    ProcessRegionConsBuildAttempt::Appended(built) => {
                        appended += 1;
                        built
                    }
                    ProcessRegionConsBuildAttempt::NeedsGrowth(mut pending) => {
                        let mut attempted_work = 0_usize;
                        if !refused {
                            scope
                                .charge_bounded_cons_growth_attempt(&lease, &pending, 2, |work| {
                                    attempted_work = attempted_work.saturating_add(work);
                                })
                                .unwrap();
                            assert!(attempted_work >= 64 * 8);
                            let before = [accumulator, unrelated];
                            let failure =
                                scope.grow_bounded_cons_build(&lease, pending, None, |_| {
                                    Err::<(Rootset<'_>, ProcessRegionPostCollection<'_>), _>(
                                        "inventory unavailable",
                                    )
                                });
                            assert!(matches!(
                                failure,
                                Err(ProcessRegionConsGrowthFailure::Inventory(
                                    "inventory unavailable"
                                ))
                            ));
                            assert_eq!([accumulator, unrelated], before);
                            refused = true;
                            pending = match capture(&mut scope) {
                                ProcessRegionConsBuildAttempt::NeedsGrowth(pending) => pending,
                                _ => panic!("refusal preserves the exhausted owner"),
                            };
                        }
                        // A refused attempt is still charged. Retrying its
                        // conserved owner receives a fresh prepublication charge.
                        let before_retry = attempted_work;
                        scope
                            .charge_bounded_cons_growth_attempt(&lease, &pending, 2, |work| {
                                attempted_work = attempted_work.saturating_add(work);
                            })
                            .unwrap();
                        assert!(attempted_work > before_retry);
                        let (built, work, retirement_incident) = scope
                            .grow_bounded_cons_build(&lease, pending, None, |admission| {
                                admission.admit(accumulator).unwrap();
                                admission.admit(unrelated).unwrap();
                                let mut roots = Rootset::with_capacity(2);
                                roots.push(&mut accumulator);
                                roots.push(&mut unrelated);
                                Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
                            })
                            .unwrap();
                        assert!(work > 0);
                        assert!(!retirement_incident);
                        grew += 1;
                        built
                    }
                };
                built.publish_into(&mut accumulator);
                scope
                    .with_term_ref(unrelated, |term| {
                        assert_eq!(
                            term.with_tuple_element(0, |child| child.as_small())
                                .unwrap(),
                            Some(Some(99))
                        );
                    })
                    .unwrap();
            });
        }
        assert!(refused && appended > 0 && grew > 0);
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(accumulator, |term| {
                    assert_eq!(
                        term.visit_list(256, |_| true).unwrap(),
                        RegionSetListVisit::Proper { elements: 256 }
                    );
                })
                .unwrap();
        });
    }
}

#[cfg(test)]
mod active_writable_process_facade_tests {
    use core::convert::Infallible;

    use dreamvm_term::{
        OwnedBitstringBytes, PreparedTermBuildPlan, RegionSetWritableAppendMode, TermBuildRootMap,
        VmIdentityDomain, VmIdentityRuntimeOwner,
    };

    use super::*;

    // Heaptrack observes allocations in the real facade, including populated
    // owner admission, successful append and source-preserving refusal paths.
    #[test]
    #[ignore = "fixed-work allocation profiling"]
    fn writable_pin_allocation_profile() {
        let case = std::env::var("DREAM_GC_PIN_CASE").unwrap_or_else(|_| "fit".into());
        let iterations = std::env::var("DREAM_GC_PIN_ITERS")
            .map_or(100, |value| value.parse::<usize>().unwrap());
        assert!(iterations > 0);
        assert!(matches!(case.as_str(), "fit" | "pinned" | "refuse"));
        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm);
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut digest = 0;
        for _ in 0..iterations {
            let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
            let mut source = heap.with_term_scope(|scope| scope.nil());
            let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
                let active = builder.active_writable_binary(64)?;
                let item = builder.small(7)?;
                let mut list = builder.nil()?;
                for _ in 0..16 {
                    list = builder.cons(item, list)?;
                }
                let tuple = builder.tuple(&[active, list])?;
                builder.select_result(tuple)
            })
            .unwrap();
            heap.with_term_scope(|mut scope| {
                let commit = scope
                    .prepare_term_build(
                        &lease,
                        plan,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .unwrap(),
                        |_atom| -> Result<AtomIndex, Infallible> { unreachable!() },
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .unwrap()
                    .build()
                    .unwrap();
                commit.into_parts().0.publish_into(&mut source);
            });
            if case == "pinned" {
                let mut active = heap.with_term_scope(|scope| scope.nil());
                heap.with_term_scope(|mut scope| {
                    assert!(
                        scope
                            .project_tuple_element_into(source, 0, &mut active)
                            .unwrap()
                    );
                });
                assert!(
                    heap.region_set
                        .pin_writable_binary_for_match_context(active)
                        .unwrap()
                );
            }
            let pin = heap.with_term_scope(|mut scope| {
                scope
                    .with_term_ref(source, |tuple| {
                        tuple
                            .with_tuple_element(if case == "refuse" { 1 } else { 0 }, |field| {
                                field.pin().unwrap()
                            })
                            .unwrap()
                            .unwrap()
                    })
                    .unwrap()
            });
            let tail = OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap();
            let result = heap.with_term_scope(|mut scope| {
                scope.try_active_writable_append(
                    &lease,
                    pin,
                    tail,
                    RegionSetWritableAppendMode::Checked,
                )
            });
            match result {
                Ok(Ok(commit)) => {
                    assert_eq!(case, "fit");
                    let (built, copied_bits, incident) = commit.into_parts();
                    assert_eq!(copied_bits, 0);
                    assert!(!incident);
                    let mut output = heap.with_term_scope(|scope| scope.nil());
                    built.publish_into(&mut output);
                    heap.with_term_scope(|mut scope| {
                        scope
                            .with_term_ref(output, |value| {
                                assert_eq!(value.as_binary_bytes().unwrap(), Some(vec![0x5a]))
                            })
                            .unwrap();
                    });
                    digest += 1;
                }
                Ok(Err(tail)) => {
                    assert_eq!(case, "pinned");
                    assert_eq!(tail.bit_len(), 8);
                    assert_eq!(tail.bytes(), &[0x5a]);
                    digest += 2;
                }
                Err(failure) => {
                    assert_eq!(case, "refuse");
                    assert_eq!(failure.tail.bit_len(), 8);
                    assert_eq!(failure.tail.bytes(), &[0x5a]);
                    digest += 3;
                }
            }
            heap.with_term_scope(|mut scope| {
                scope
                    .with_term_ref(source, |tuple| {
                        assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
                        tuple
                            .with_tuple_element(0, |value| {
                                assert_eq!(value.as_binary_bytes().unwrap(), Some(vec![]));
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap();
            });
            heap.with_term_scope(|mut scope| {
                let mut list = scope.nil();
                let mut head = scope.nil();
                assert!(
                    scope
                        .project_tuple_element_into(source, 1, &mut list)
                        .unwrap()
                );
                for _ in 0..16 {
                    assert!(matches!(
                        scope.project_list_cell_into(&mut list, &mut head).unwrap(),
                        dreamvm_term::RegionSetResidentListCell::Cons
                    ));
                    scope
                        .with_term_ref(head, |value| assert_eq!(value.as_small(), Some(7)))
                        .unwrap();
                }
                scope
                    .with_term_ref(list, |value| assert!(value.is_nil()))
                    .unwrap();
            });
            std::hint::black_box(heap);
        }
        println!("case={case} iterations={iterations} digest={digest}");
    }

    #[test]
    fn preparation_retains_tail_and_install_failure_returns_it_before_retry() {
        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm);
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut source = heap.with_term_scope(|scope| scope.nil());
        let mut output = source;
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let active = builder.active_writable_binary(64)?;
            builder.select_result(active)
        })
        .unwrap();
        heap.with_term_scope(|mut scope| {
            let commit = scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_atom| -> Result<AtomIndex, Infallible> {
                        unreachable!("the active builder contains no atoms")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap();
            commit.into_parts().0.publish_into(&mut source);
        });
        assert_eq!(
            heap.binary_vheap_policy.bin_vheap,
            64 / core::mem::size_of::<usize>()
        );

        let mut tail = Some(OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap());
        let preparation = heap.with_term_scope(|mut scope| {
            match scope.prepare_active_writable_append(
                &lease,
                1,
                &mut tail,
                RegionSetWritableAppendMode::Checked,
                |admission| {
                    admission.admit(source).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(&mut source);
                    Ok::<_, Infallible>(roots)
                },
            ) {
                Ok(_) => Ok(()),
                Err(failure) => Err(failure),
            }
        });
        assert!(matches!(
            preparation,
            Err(ProcessRegionWritableAppendPreparationFailure::SourceOrdinal)
        ));
        assert!(
            tail.is_some(),
            "preparation leaves the move-only tail present"
        );

        let source_before = source;
        heap.binary_vheap_policy = heap.binary_vheap_policy.with_imported_usage(0, 0);
        let policy_before_failure = heap.binary_vheap_policy;
        let failure = heap.with_term_scope(|mut scope| {
            scope
                .prepare_active_writable_append(
                    &lease,
                    0,
                    &mut tail,
                    RegionSetWritableAppendMode::Checked,
                    |admission| {
                        admission.admit(source).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut source);
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install()
                .unwrap_err()
        });
        assert_eq!(source, source_before);
        assert_eq!(heap.binary_vheap_policy, policy_before_failure);
        assert!(matches!(
            failure.rejection,
            RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Capacity)
        ));
        tail = Some(failure.tail);

        heap.binary_vheap_policy = heap
            .binary_vheap_policy
            .with_imported_usage(64 / core::mem::size_of::<usize>(), 0);
        let commit = heap.with_term_scope(|mut scope| {
            scope
                .prepare_active_writable_append(
                    &lease,
                    0,
                    &mut tail,
                    RegionSetWritableAppendMode::Checked,
                    |admission| {
                        admission.admit(source).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut source);
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install()
                .unwrap()
        });
        assert!(tail.is_none());
        let (built, copied_bits, retirement_incident) = commit.into_parts();
        assert_eq!(copied_bits, 0);
        assert!(!retirement_incident);
        built.publish_into(&mut output);
        assert_eq!(
            heap.with_term_scope(|mut scope| {
                scope
                    .with_term_ref(output, |binary| binary.as_binary_bytes().unwrap())
                    .unwrap()
            }),
            Some(vec![0x5a])
        );
    }
}

#[cfg(test)]
mod get_map_elements_selection_tests {
    use core::{convert::Infallible, num::NonZeroU64};

    use dreamvm_term::{
        ModuleLiteralActivationIdentity, ModuleLiteralInput, PreparedLexicalSemanticOperandRef,
        PreparedLexicalSemanticPurpose, PreparedLexicalSemanticResult,
        PreparedLexicalSemanticWorkspace, PreparedLexicalSemanticWorkspaceProgress,
        VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
    };
    use erly_etf::Term as EtfTerm;

    use super::*;

    #[test]
    fn retained_map_query_survives_unrelated_complete_inventory_install() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let literals = lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
                ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(1).unwrap(),
                ),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let capability = literals.lexical_semantic_capability();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let key_atom = erly_symbols::Atom::known("retained_map_query_key");
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(20)?;
            let map = builder.ordered_atom_map(&[(key_atom.clone(), value)])?;
            builder.select_result(map)
        })
        .unwrap();
        let mut map = heap.with_term_scope(|scope| scope.nil());
        heap.with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0
                .publish_into(&mut map);
        });
        let key = heap
            .with_term_scope(|scope| scope.atom(&atom_registry::intern_atom(&key_atom)).unwrap());
        let mut roots = [map, key, heap.with_term_scope(|scope| scope.nil())];
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let advance = |heap: &mut ProcessHeap,
                       workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
                       roots: &[ExecutionWord]| {
            heap.with_term_scope(|mut scope| {
                scope.start_or_resume_map_update_semantic_pair(
                    &lease,
                    9,
                    workspace,
                    dreamvm_term::PreparedMapUpdateResidentRootSet::new(&roots[..2], &[]),
                    &capability,
                    PreparedLexicalSemanticPurpose::GetMapElements,
                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                    Some(0),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                    Some(1),
                    None,
                    1,
                )
            })
        };
        assert!(matches!(
            advance(&mut heap, &mut workspace, &roots).unwrap(),
            dreamvm_term::PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity { .. }
        ));

        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(99)?;
            let tuple = builder.tuple(&[value])?;
            builder.select_result(tuple)
        })
        .unwrap();
        heap.with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(3, Box::new([])).unwrap(),
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |admission| {
                        let mut inventory = Rootset::with_capacity(3);
                        for word in &mut roots {
                            admission.admit(*word).unwrap();
                            inventory.push(word);
                        }
                        inventory.retain_post_rewrite(
                            ProcessRegionPostCollection::none().with_map_query(
                                9,
                                0,
                                3,
                                2,
                                0,
                                &mut workspace,
                            ),
                        );
                        Ok::<_, Infallible>(inventory)
                    },
                )
                .unwrap()
                .build()
                .unwrap();
        });

        workspace
            .try_reserve_pending_resident_identity_capacity()
            .unwrap();
        loop {
            use dreamvm_term::PreparedMapUpdateCandidateSemanticProgress as Progress;
            match advance(&mut heap, &mut workspace, &roots).unwrap() {
                Progress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap()
                }
                Progress::NeedResidentIdentityCapacity { .. } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                Progress::Pending { .. } => {}
                Progress::ReadyMembership {
                    selected: Some(0), ..
                } => break,
                other => panic!("retained query returned {other:?}"),
            }
        }
    }

    #[test]
    fn imported_selection_commits_one_opaque_cohort_after_complete_inventory() {
        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm);
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let literals = lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&EtfTerm::Map(vec![(
                    EtfTerm::SmallInteger(2),
                    EtfTerm::Tuple(vec![EtfTerm::SmallInteger(20), EtfTerm::SmallInteger(21)]),
                )]))],
                ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(1).unwrap(),
                ),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut workspace = PreparedLexicalSemanticWorkspace::new();
        workspace.try_reserve_pair_capacity(8, 4).unwrap();
        workspace
            .begin_instruction_barrier(7, PreparedLexicalSemanticPurpose::GetMapElements)
            .unwrap();
        workspace.begin_get_map_elements_selection(1).unwrap();
        workspace.begin_operand_sequence(1).unwrap();

        loop {
            let progress = heap.with_term_scope(|mut scope| {
                let key = scope.small(2).unwrap();
                let role = literals.roles().first().unwrap();
                let selected = literals.select_role(role).unwrap();
                let capability = literals.lexical_semantic_capability();
                selected
                    .with_term_ref(|map| {
                        scope.start_or_resume_lexical_semantic_pair(
                            &mut workspace,
                            &capability,
                            PreparedLexicalSemanticPurpose::GetMapElements,
                            PreparedLexicalSemanticOperandRef::Activated(&map),
                            PreparedLexicalSemanticOperandRef::Resident(key),
                            2,
                        )
                    })
                    .unwrap()
            });
            match progress.unwrap() {
                PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap();
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    result: PreparedLexicalSemanticResult::Membership(Some(0)),
                    ..
                } => break,
                other => panic!("GetMapElements selection returned {other:?}"),
            }
        }
        assert!(workspace.advance_operand_sequence().unwrap());
        let capability = literals.lexical_semantic_capability();
        let selected = heap
            .with_term_scope(|mut scope| {
                let role = literals.roles().first().unwrap();
                literals
                    .select_role(role)
                    .unwrap()
                    .with_term_ref(|map| {
                        scope.finish_get_map_elements_selection(
                            &mut workspace,
                            &capability,
                            PreparedLexicalSemanticOperandRef::Activated(&map),
                        )
                    })
                    .unwrap()
            })
            .unwrap();
        workspace.finish_instruction_barrier();

        let cohort = heap
            .with_term_scope(|mut scope| {
                scope.install_get_map_elements_selection(
                    &lease,
                    selected,
                    &capability,
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
            })
            .unwrap();
        assert_eq!(cohort.len(), 1);
        let mut output = heap.with_term_scope(|scope| scope.nil());
        cohort
            .into_values()
            .next()
            .unwrap()
            .publish_into(&mut output);
        assert_eq!(
            heap.with_term_scope(|mut scope| {
                scope
                    .with_term_ref(output, |term| term.tuple_arity())
                    .unwrap()
                    .unwrap()
            }),
            Some(2)
        );
    }
}

#[cfg(test)]
mod off_vm_owned_plan_tests {
    use core::convert::Infallible;

    use dreamvm_term::{
        PreparedTermBuildPlan, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner,
    };

    use super::*;

    fn lease() -> (VmIdentityRuntimeOwner, TermDomainOwner, SchedulerTermLease) {
        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm);
        let (owner, lease) = runtime
            .claim_term_domain_owner()
            .expect("one test runtime claims its term domain");
        (runtime, owner, lease)
    }

    #[test]
    fn foreign_owned_role_is_terminal_instead_of_retry() {
        let (_source_runtime, _source_owner, source_lease) = lease();
        let source_plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(42)?;
            let tuple = builder.tuple(&[value])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let (source, _) =
            ProcessHeap::build_off_vm_owned_plan(&source_lease, source_plan, |atom| {
                Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom))
            })
            .unwrap();
        let (_runtime, _owner, destination_lease) = lease();
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let value = builder.existing(roots.get(0).unwrap())?;
            builder.select_result(value)
        })
        .unwrap();
        let failure = ProcessHeap::build_off_vm_owned_plan_recoverable(
            &destination_lease,
            vec![source],
            plan,
            |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
        )
        .expect_err("foreign provenance cannot change on retry");
        assert!(matches!(
            failure,
            OffVmRecoverableOwnedTermBuildFailure::Fatal {
                retirement_incident: false,
            }
        ));
    }

    #[test]
    fn zero_root_plan_publishes_only_canonical_owned_value() {
        let (_runtime, _owner, lease) = lease();
        let expected = dreamvm_term::atom_registry::intern("off_vm_owned_plan_ok")
            .atom()
            .clone();
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let result = builder.atom(expected.clone())?;
            builder.select_result(result)
        })
        .expect("the zero-root atom plan is bounded");

        let (owned, retirement_incident) =
            ProcessHeap::build_off_vm_owned_plan(&lease, plan, |_| -> Result<_, Infallible> {
                Ok(dreamvm_term::atom_registry::intern("off_vm_owned_plan_ok"))
            })
            .expect("the private empty owner builds and publishes once");

        assert_eq!(owned.as_portable_atom(), Some(&expected));
        assert!(!retirement_incident);
    }

    #[test]
    fn local_root_plan_rejects_before_owner_commit() {
        let (_runtime, _owner, lease) = lease();
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let result = builder.existing(
                roots
                    .get(0)
                    .expect("the lexical plan owns its one local role"),
            )?;
            builder.select_result(result)
        })
        .expect("the lexical rooted plan is valid before destination admission");

        let failure =
            ProcessHeap::build_off_vm_owned_plan(&lease, plan, |_atom| -> Result<_, Infallible> {
                unreachable!("the rooted rejection resolves no atoms")
            })
            .expect_err("an off-VM transaction cannot admit a local owner role");

        assert!(matches!(
            failure,
            OffVmOwnedTermBuildFailure::Preparation(
                ProcessRegionTermBuildPreparationFailure::Plan(_)
            )
        ));
        assert!(!failure.is_postcommit());
    }
}

#[cfg(test)]
mod provided_stacktrace_normalization_tests {
    use core::convert::Infallible;

    use dreamvm_term::{
        PreparedTermBuildPlan, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner,
        atom_registry,
    };

    use super::*;

    #[test]
    fn normalization_preserves_source_and_caps_after_full_validation() {
        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm);
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let module = atom_registry::intern("raise_trace_module").atom().clone();
        let function = atom_registry::intern("raise_trace_function").atom().clone();
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let module = builder.atom(module.clone())?;
            let function = builder.atom(function.clone())?;
            let zero = builder.small(0)?;
            let one = builder.small(1)?;
            let nil = builder.nil()?;
            let modern = builder.tuple(&[module, function, zero, nil])?;
            let legacy = builder.tuple(&[module, function, one])?;
            let tail = builder.cons(legacy, nil)?;
            let trace = builder.cons(modern, tail)?;
            builder.select_result(trace)
        })
        .unwrap();
        let mut trace = heap.with_term_scope(|scope| scope.nil());
        heap.with_term_scope(|mut scope| {
            let commit = scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |atom: erly_symbols::Atom| {
                        Ok::<_, Infallible>(atom_registry::intern(atom.as_str()))
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap();
            commit.into_parts().0.publish_into(&mut trace);
        });

        for (depth, expected_count) in [(2, 2), (1, 1)] {
            let mut normalized = heap.with_term_scope(|scope| scope.nil());
            heap.with_term_scope(|mut scope| {
                let prepared = scope
                    .prepare_provided_stacktrace_normalization(trace, 2, true, depth)
                    .unwrap()
                    .expect("a legacy frame requires an OTP trace copy");
                let (plan, pins) = prepared.into_parts();
                let commit = scope
                    .prepare_term_build_with_pins(
                        &lease,
                        plan,
                        pins,
                        |atom: erly_symbols::Atom| {
                            Ok::<_, Infallible>(atom_registry::intern(atom.as_str()))
                        },
                        |admission| {
                            admission.admit(trace).unwrap();
                            let mut roots = Rootset::with_capacity(1);
                            roots.push(&mut trace);
                            Ok::<_, Infallible>(roots)
                        },
                    )
                    .unwrap()
                    .build()
                    .unwrap();
                commit.into_parts().0.publish_into(&mut normalized);
            });

            heap.with_term_scope(|mut scope| {
                let observed = scope
                    .with_term_ref(normalized, |list| {
                        let mut arities = Vec::new();
                        let visit = list
                            .visit_list(3, |item| {
                                let RegionSetListItem::Element(frame) = item else {
                                    panic!("normalized trace must be a proper list")
                                };
                                arities.push(frame.tuple_arity().unwrap().unwrap());
                                assert_eq!(
                                    frame
                                        .with_tuple_element(3, |location| location.class())
                                        .unwrap()
                                        .unwrap()
                                        .unwrap(),
                                    LexicalTermClass::Nil
                                );
                                true
                            })
                            .unwrap();
                        assert_eq!(
                            visit,
                            RegionSetListVisit::Proper {
                                elements: expected_count
                            }
                        );
                        arities
                    })
                    .unwrap();
                assert_eq!(observed, vec![4; expected_count]);
                let original_arities = scope
                    .with_term_ref(trace, |list| {
                        let mut arities = Vec::new();
                        list.visit_list(3, |item| {
                            if let RegionSetListItem::Element(frame) = item {
                                arities.push(frame.tuple_arity().unwrap().unwrap());
                            }
                            true
                        })
                        .unwrap();
                        arities
                    })
                    .unwrap();
                assert_eq!(original_arities, [4, 3]);
            });
        }
    }
}

#[cfg(test)]
mod replacement_owner_exit_fanout_tests {
    use core::num::NonZeroUsize;

    use dreamvm_term::{OwnedTerm, atom_registry};

    use super::*;

    fn reason() -> OwnedTerm {
        OwnedTerm::portable_atom(atom_registry::intern("rust_panic").atom().clone())
    }

    #[test]
    fn every_storage_fault_returns_the_intact_replacement_reason() {
        for point in [
            ReplacementOwnerExitFanoutStorageFault::Destinations,
            ReplacementOwnerExitFanoutStorageFault::DestinationRole,
            ReplacementOwnerExitFanoutStorageFault::Cohorts,
        ] {
            REPLACEMENT_OWNER_EXIT_FANOUT_STORAGE_FAULT.with(|armed| armed.set(Some(point)));
            let failure = match fanout_replacement_owner_exit_reason(
                reason(),
                &[NonZeroUsize::new(1).unwrap(), NonZeroUsize::new(1).unwrap()],
            ) {
                Ok(_) => panic!("the armed exact-storage fault must reject"),
                Err(failure) => failure,
            };
            let (reason, rejection) = failure.into_parts();
            assert_eq!(
                reason.as_portable_atom().map(|atom| atom.as_str()),
                Some("rust_panic")
            );
            assert_eq!(rejection, ReplacementOwnerExitFanoutRejection::Storage);

            let retry =
                fanout_replacement_owner_exit_reason(reason, &[NonZeroUsize::new(1).unwrap()])
                    .expect("the intact reason retries after the fault clears");
            assert_eq!(retry.len(), 1);
        }
    }
}

use dreamvm_term::{
    AtomIndex, DetachedTerm, ExecutionWord, ExecutionWordError, LexicalTermClass,
    ModuleLiteralTermBuildPreparationRejection, ModuleLiteralValueBatchPreparationRejection,
    OwnedBitstringBytes, OwnedTerm, OwnedTermAtomResolver, OwnedTermCohort,
    OwnedTermCohortAtomResolver, OwnedTermCohortPreparationRejection, OwnedTermCohortRejection,
    OwnedTermImportBatchPreparationRejection, OwnedTermInstallPreparationRejection,
    OwnedTermPublicationRejection, OwnedTermTermBuildPreparationRejection,
    PortableImmediateRejection, PreparedGetMapElementsSelectionBatch,
    PreparedMapUpdateCandidateSemanticWorkspace, PreparedMapUpdateResidentSemanticRootNeed,
    PreparedModuleLiteralTermBuild, PreparedModuleLiteralValueBatch, PreparedOwnedTerm,
    PreparedOwnedTermCohort, PreparedOwnedTermImportBatch, PreparedOwnedTermTermBuild,
    PreparedTermBuild, PreparedTermBuildPlan, RegionRootLocus, RegionRootScanIdentity,
    RegionRootValidationRejection, RegionSetCollectionExcludedReachability,
    RegionSetCollectionKind, RegionSetCollectionRejection, RegionSetCollectionRootRange,
    RegionSetDetachedMailboxCohort, RegionSetDetachedMessageCommit,
    RegionSetDetachedTermDetachRejection, RegionSetFragmentDetachCapacityNeed,
    RegionSetFragmentDetachProgress, RegionSetFragmentDetachRejection,
    RegionSetFragmentDetachReport, RegionSetFragmentDetachSession, RegionSetFragmentInstallFailure,
    RegionSetFragmentInstallReport, RegionSetFragmentInstallVHeapBase, RegionSetListItem,
    RegionSetListVisit, RegionSetModuleLiteralTermBuildCommit, RegionSetOwnedTermTermBuildCommit,
    RegionSetOwner, RegionSetOwnerBuildRejection, RegionSetPersistentMapPairFailure,
    RegionSetPersistentMapSnapshotCheckpoint, RegionSetPersistentMapSnapshotDirection,
    RegionSetPersistentMapSnapshotRole, RegionSetPersistentMapSnapshotStep,
    RegionSetPinnedRootScratch, RegionSetPinnedTerm, RegionSetPinnedTermBatchRejection,
    RegionSetResidentListCell, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
    RegionSetTermRef, RegionSetTermRefRejection, RegionSetWritableAppendMode,
    RegionSetWritableAppendRejection, RegionSetWritableTailFinishRejection, SchedulerTermLease,
    SealedUniqueFragment, TermBuildAtomResolver, TermBuildPlanPreparationRejection,
    TermBuildRootMap, TermBuildRootMapRejection, TermDomainClockRejection,
};

/// Irreversible production RegionSet collection outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetGcCommit {
    /// OTP generation-attributed collection counters.
    pub stats: GcStats,
    /// An unreachable contained payload panicked while retiring after commit.
    pub retirement_incident: bool,
    /// Graph reachability attributable only to the caller-selected root range.
    pub excluded: RegionSetCollectionExcludedReachability,
}

/// Owned scalar observation of one process heap.
///
/// The value carries no heap, RegionSet, root, word, or collection authority.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessHeapObservation {
    /// Exact requested extent of the sole published B5 backing allocation.
    /// Excludes external manifests and unpublished transaction candidates.
    pub allocated_backing_bytes: usize,
    pub young_limit: usize,
    /// Cold record words committed since the last successful collection.
    pub cold_allocation_words: usize,
    /// Whether new cold record storage exceeds the ordinary young limit.
    pub cold_allocation_pressure: bool,
    pub old_limit: usize,
    pub young_len: usize,
    pub old_len: usize,
    pub bin_vheap: usize,
    pub bin_vheap_size: usize,
    pub bin_old_vheap: usize,
    pub bin_old_vheap_size: usize,
    pub min_bin_vheap_size: usize,
    pub minor_gcs: u16,
    pub max_minor_gcs: u16,
    /// Whether this heap has completed any collection.
    pub has_collected: bool,
    /// BEAM-visible young heap capacity with selected off-heap mailbox-only
    /// storage removed from RegionSet's physical capacity history.
    pub max_heap_young_limit: usize,
    /// BEAM-visible old heap capacity paired with `max_heap_young_limit`.
    pub max_heap_old_limit: usize,
}

/// Why one process-owned execution value could not become an immutable owner.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTermDetachFailure {
    /// The source word is malformed, stale, foreign, or not a BEAM value.
    Source(RegionSetTermRefRejection),
    /// A source immediate could not project canonical identity.
    Projection(RegionSetTermProjectionRejection),
    /// A validated inline source could not enter the portable representation.
    PortableImmediate(PortableImmediateRejection),
    /// The compound source graph could not be copied into a unique Fragment.
    Fragment(RegionSetFragmentDetachRejection),
    /// The unique Fragment could not publish immutable root ownership.
    Publication(OwnedTermPublicationRejection),
    /// The one-root detach kernel returned a different exported-root cardinality.
    RootCardinality {
        /// Number of immutable roots published by the consumed Fragment.
        observed: usize,
    },
}

/// Why one process-owned value could not become a move-only detached value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessDetachedTermDetachFailure {
    /// RegionSet classification or inverse copy rejected before publication.
    Detach(RegionSetDetachedTermDetachRejection),
}

/// Why one prepared resident build could not publish a detached result.
///
/// `Build` is a prepublication rejection: every admitted source root remains
/// available for retry. `Detach` follows the resident owner swap but still
/// precedes reply publication; callers must contain it as a fatal target-side
/// settlement rather than retrying an unrooted constructed result.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessDetachedTermBuildFailure {
    /// Direct construction rejected before replacing the resident owner.
    Build(RegionSetTermBuildRejection),
    /// The committed resident result could not enter detached ownership.
    Detach(RegionSetDetachedTermDetachRejection),
}

/// A source-rooted build of OTP's normalized provided stacktrace prefix.
///
/// Pins are transaction-local roles. The supplied trace remains in the
/// scheduler's complete root inventory until the build commits.
#[doc(hidden)]
#[must_use = "the prepared trace must build or retire"]
pub struct PreparedProvidedStacktraceNormalization {
    plan: PreparedTermBuildPlan,
    pins: Vec<RegionSetPinnedTerm>,
}

impl PreparedProvidedStacktraceNormalization {
    /// Consume the prepared trace into the existing pin-aware build terminal.
    pub fn into_parts(self) -> (PreparedTermBuildPlan, Vec<RegionSetPinnedTerm>) {
        (self.plan, self.pins)
    }
}

/// Failure before any owner or root publication while normalizing a trace.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessProvidedStacktraceNormalizationFailure {
    /// The supplied root no longer validates against this process owner.
    Source(RegionSetTermRefRejection),
    /// One child or list spine could not be read or pinned.
    Projection(RegionSetTermProjectionRejection),
    /// The source differs from the previously validated full trace shape.
    SourceChanged,
    /// A bounded semantic plan could not be allocated or sealed.
    Build(RegionSetTermBuildRejection),
}

#[derive(Clone, Copy)]
enum ProvidedStacktraceFrame {
    Modern(usize),
    LegacyFun([usize; 2]),
    LegacyMfa([usize; 3]),
}

fn pin_provided_stacktrace_field(
    frame: &RegionSetTermRef<'_>,
    index: usize,
) -> Result<RegionSetPinnedTerm, ProcessProvidedStacktraceNormalizationFailure> {
    frame
        .with_tuple_element(index, |field| field.pin())
        .map_err(ProcessProvidedStacktraceNormalizationFailure::Projection)?
        .ok_or(ProcessProvidedStacktraceNormalizationFailure::SourceChanged)?
        .map_err(ProcessProvidedStacktraceNormalizationFailure::Projection)
}

fn prepare_provided_stacktrace_from_ref(
    trace: RegionSetTermRef<'_>,
    prefix_len: usize,
) -> Result<PreparedProvidedStacktraceNormalization, ProcessProvidedStacktraceNormalizationFailure>
{
    use ProcessProvidedStacktraceNormalizationFailure as Failure;

    let mut frames = Vec::new();
    let mut pins = Vec::new();
    let mut frame_failure = None;
    let visit = trace
        .visit_list(prefix_len, |item| {
            let read = (|| {
                let RegionSetListItem::Element(frame) = item else {
                    return Err(Failure::SourceChanged);
                };
                frames.try_reserve(1).map_err(|_| {
                    Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                })?;
                let arity = frame
                    .tuple_arity()
                    .map_err(Failure::Projection)?
                    .ok_or(Failure::SourceChanged)?;
                let first_class = frame
                    .with_tuple_element(0, |field| field.class())
                    .map_err(Failure::Projection)?
                    .ok_or(Failure::SourceChanged)?
                    .map_err(Failure::Projection)?;
                let shape = match arity {
                    2 if first_class == LexicalTermClass::Function => {
                        pins.try_reserve(2).map_err(|_| {
                            Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                        })?;
                        let fields = [pins.len(), pins.len() + 1];
                        for index in 0..2 {
                            pins.push(pin_provided_stacktrace_field(&frame, index)?);
                        }
                        ProvidedStacktraceFrame::LegacyFun(fields)
                    }
                    3 if first_class == LexicalTermClass::Atom => {
                        pins.try_reserve(3).map_err(|_| {
                            Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                        })?;
                        let fields = [pins.len(), pins.len() + 1, pins.len() + 2];
                        for index in 0..3 {
                            pins.push(pin_provided_stacktrace_field(&frame, index)?);
                        }
                        ProvidedStacktraceFrame::LegacyMfa(fields)
                    }
                    3 if first_class == LexicalTermClass::Function => {
                        pins.try_reserve(1).map_err(|_| {
                            Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                        })?;
                        let index = pins.len();
                        pins.push(frame.pin().map_err(Failure::Projection)?);
                        ProvidedStacktraceFrame::Modern(index)
                    }
                    4 if first_class == LexicalTermClass::Atom => {
                        pins.try_reserve(1).map_err(|_| {
                            Failure::Projection(RegionSetTermProjectionRejection::Allocation)
                        })?;
                        let index = pins.len();
                        pins.push(frame.pin().map_err(Failure::Projection)?);
                        ProvidedStacktraceFrame::Modern(index)
                    }
                    _ => return Err(Failure::SourceChanged),
                };
                frames.push(shape);
                Ok(())
            })();
            match read {
                Ok(()) => true,
                Err(failure) => {
                    frame_failure = Some(failure);
                    false
                }
            }
        })
        .map_err(Failure::Projection)?;
    if let Some(failure) = frame_failure {
        return Err(failure);
    }
    if frames.len() != prefix_len
        || !matches!(
            visit,
            RegionSetListVisit::Proper { .. } | RegionSetListVisit::Limit { .. }
        )
    {
        return Err(Failure::SourceChanged);
    }

    let plan = PreparedTermBuildPlan::build(pins.len(), |builder, roots| {
        let mut list = builder.nil()?;
        for frame in frames.iter().rev().copied() {
            let head = match frame {
                ProvidedStacktraceFrame::Modern(index) => builder.existing(
                    roots
                        .get(index)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?,
                ProvidedStacktraceFrame::LegacyFun([fun, args]) => {
                    let fun = builder.existing(
                        roots
                            .get(fun)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let args = builder.existing(
                        roots
                            .get(args)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let location = builder.nil()?;
                    builder.tuple(&[fun, args, location])?
                }
                ProvidedStacktraceFrame::LegacyMfa([module, function, arity]) => {
                    let module = builder.existing(
                        roots
                            .get(module)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let function = builder.existing(
                        roots
                            .get(function)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let arity = builder.existing(
                        roots
                            .get(arity)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let location = builder.nil()?;
                    builder.tuple(&[module, function, arity, location])?
                }
            };
            list = builder.cons(head, list)?;
        }
        builder.select_result(list)
    })
    .map_err(Failure::Build)?;
    Ok(PreparedProvidedStacktraceNormalization { plan, pins })
}

/// Preparation failure before one writable-binary purpose transaction.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessRegionWritableAppendPreparationFailure<InventoryError> {
    /// The scheduler lease does not name the destination process domain.
    TermDomain(TermDomainClockRejection),
    /// The caller's exact complete-root inventory rejected.
    Inventory(InventoryError),
    /// Exact root scratch could not be allocated.
    RootScratchAllocationFailure,
    /// The source ordinal is outside the complete root inventory.
    SourceOrdinal,
    /// The caller did not retain a writable payload for this attempt.
    MissingPayload,
}

/// Source-conserving prepublication writable-append failure.
#[doc(hidden)]
pub struct ProcessRegionWritableAppendFailure {
    /// Exact unconsumed tail for retry or terminal retirement.
    pub tail: OwnedBitstringBytes,
    /// Typed lower rejection before any root or heap-policy mutation.
    pub rejection: RegionSetWritableAppendRejection,
}

impl core::fmt::Debug for ProcessRegionWritableAppendFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ProcessRegionWritableAppendFailure")
            .field("rejection", &self.rejection)
            .finish_non_exhaustive()
    }
}

/// Why one zero-root off-VM build could not publish immutable ownership.
///
/// `Owner`, `RootMap`, `Preparation`, and `Build` precede the temporary owner
/// swap, so the caller may retry from its retained semantic source. `Detach`
/// and `Publication` follow that swap and are terminal. The temporary owner
/// never contains caller roots or arbitrary resource hooks, and no owner,
/// word, or root identity escapes this purpose transaction.
#[derive(Debug)]
#[doc(hidden)]
pub enum OffVmOwnedTermBuildFailure<ResolveError> {
    /// A fresh private RegionSet owner could not be created.
    Owner(RegionSetOwnerBuildRejection),
    /// The exact empty root map could not be represented.
    RootMap(TermBuildRootMapRejection),
    /// Semantic qualification or empty-inventory preparation rejected.
    Preparation(ProcessRegionTermBuildPreparationFailure<core::convert::Infallible, ResolveError>),
    /// Construction rejected before the temporary owner swap.
    Build(RegionSetTermBuildRejection),
    /// The committed temporary result could not detach.
    Detach(RegionSetDetachedTermDetachRejection),
    /// The detached result could not publish immutable ownership.
    Publication(OwnedTermPublicationRejection),
}

/// Source-conserving failure from one off-VM owned-role semantic build.
///
/// A retry carries the exact role vector and unconsumed plan. A fatal result
/// follows the private owner swap, so replay would duplicate that transition.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "failure returns the unconsumed plan without allocating"
)]
pub enum OffVmRecoverableOwnedTermBuildFailure {
    /// The private build rejected before publication.
    Retry {
        /// Exact canonical roles in their original order.
        owned: Vec<OwnedTerm>,
        /// Exact enclosing semantic plan.
        plan: PreparedTermBuildPlan,
    },
    /// The private owner committed before detach or publication rejected.
    Fatal {
        /// Whether retiring the committed retry copies observed a panic.
        retirement_incident: bool,
    },
}

/// Recoverable off-VM build failure with exact preparation classification.
#[doc(hidden)]
pub struct OffVmQualifiedOwnedTermBuildFailure<ResolveError> {
    /// Existing source-conserving or postcommit build outcome.
    pub outcome: OffVmRecoverableOwnedTermBuildFailure,
    /// Exact rejection before owner publication, when preparation rejected.
    pub preparation: Option<
        ProcessRegionOwnedTermTermBuildPreparationFailure<core::convert::Infallible, ResolveError>,
    >,
}

impl<ResolveError> OffVmOwnedTermBuildFailure<ResolveError> {
    /// Whether retry would replay a committed temporary-owner transition.
    #[must_use]
    pub fn is_postcommit(&self) -> bool {
        matches!(self, Self::Detach(_) | Self::Publication(_))
    }
}

/// Why one recoverable owned-role build could not publish an immutable result.
///
/// `Install` is prepublication and returns the exact original recipe. The
/// remaining variants follow the sole resident-owner swap and are fatal
/// settlement failures; retry would replay a committed heap transition.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "failure returns the unconsumed plan without allocating"
)]
pub enum ProcessRecoverableOwnedTermBuildFailure {
    /// Destination installation rejected before publication.
    Install {
        /// Exact caller-owned roles in original order.
        owned: Vec<OwnedTerm>,
        /// Exact unconsumed enclosing semantic plan.
        plan: PreparedTermBuildPlan,
        /// Typed destination rejection from the cloned preparation.
        failure: RegionSetFragmentInstallFailure,
    },
    /// The committed resident result could not detach.
    Detach {
        /// Exact detach rejection after resident installation committed.
        failure: RegionSetDetachedTermDetachRejection,
        /// Whether retirement reported a contained destructor panic.
        retirement_incident: bool,
    },
    /// The detached unique result could not publish immutable ownership.
    Publication {
        /// Exact immutable-owner publication rejection.
        failure: OwnedTermPublicationRejection,
        /// Whether retirement reported a contained destructor panic.
        retirement_incident: bool,
    },
}

/// Prepublication failure of one recoverable owned-role resident install.
///
/// The exact immutable source roles and semantic plan remain caller-owned so
/// an outer durable event can restore its original front without rebuilding
/// or replaying any source hook.
#[doc(hidden)]
pub struct ProcessRecoverableOwnedTermInstallFailure {
    /// Exact caller-owned roles in their original order.
    pub owned: Vec<OwnedTerm>,
    /// Exact unconsumed enclosing semantic plan.
    pub plan: PreparedTermBuildPlan,
    /// Typed destination rejection before the resident owner swap.
    pub failure: RegionSetFragmentInstallFailure,
}

impl core::fmt::Debug for ProcessRecoverableOwnedTermBuildFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Install { owned, failure, .. } => formatter
                .debug_struct("Install")
                .field("owned_count", &owned.len())
                .field("failure", failure)
                .finish_non_exhaustive(),
            Self::Detach {
                failure,
                retirement_incident,
            } => formatter
                .debug_struct("Detach")
                .field("failure", failure)
                .field("retirement_incident", retirement_incident)
                .finish(),
            Self::Publication {
                failure,
                retirement_incident,
            } => formatter
                .debug_struct("Publication")
                .field("failure", failure)
                .field("retirement_incident", retirement_incident)
                .finish(),
        }
    }
}

/// Why one tuple child could not become an immutable owner.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTupleElementDetachFailure {
    /// The source tuple or requested child could not be projected.
    Projection(RegionSetTermProjectionRejection),
    /// The source was not a tuple with the requested child.
    NotTuple,
    /// The projected child could not become an immutable owner.
    Detach(ProcessOwnedTermDetachFailure),
}

/// Why one exact process-owned root cohort could not become immutable.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTermCohortDetachFailure {
    /// A terminal cohort must contain at least one semantic role.
    Empty,
    /// Exact projection or output scratch could not be reserved.
    Scratch,
    /// One source word is malformed, stale, foreign, or not a BEAM value.
    Source {
        /// Caller-defined role ordinal.
        index: usize,
        /// Exact source-owner rejection.
        rejection: RegionSetTermRefRejection,
    },
    /// One source immediate could not project canonical identity.
    Projection {
        /// Caller-defined role ordinal.
        index: usize,
        /// Exact lexical projection rejection.
        rejection: RegionSetTermProjectionRejection,
    },
    /// A validated inline source could not enter the portable representation.
    PortableImmediate {
        /// Caller-defined role ordinal.
        index: usize,
        /// Exact portable-immediate rejection.
        rejection: PortableImmediateRejection,
    },
    /// The compound source cohort could not be copied into one unique Fragment.
    Fragment(RegionSetFragmentDetachRejection),
    /// The unique Fragment could not publish its complete immutable roots.
    Publication(OwnedTermPublicationRejection),
    /// The detach kernel did not publish the exact compound-role cardinality.
    RootCardinality {
        /// Number of compound roles selected from the source cohort.
        expected: usize,
        /// Number of immutable roots published by the consumed Fragment.
        observed: usize,
    },
    /// The final ordered roles could not publish as one exact cohort.
    Cohort(OwnedTermCohortRejection),
}

/// One bounded step of a process-owned cohort detach.
#[doc(hidden)]
pub enum ProcessOwnedTermCohortDetachProgress {
    /// One charged semantic unit completed without publication.
    Pending { work_charged: usize },
    /// The unchanged lower continuation needs one exact capacity family.
    NeedCapacity {
        work_charged: usize,
        need: RegionSetFragmentDetachCapacityNeed,
    },
    /// One rooted Hybrid descendant needs an inventoried placeholder or fill.
    NeedResidentSemanticRoot {
        work_charged: usize,
        need: PreparedMapUpdateResidentSemanticRootNeed,
        placeholder_prepared: bool,
    },
    /// A completed logical entry needs allocation-only retry.
    NeedEntryAllocation { work_charged: usize },
    /// Every logical compound root is ready for one final cohort publication.
    Ready { work_charged: usize },
}

/// Move-only process owner for one bounded immutable cohort detach.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachSession {
    roles: Vec<ProcessOwnedTermCohortProjection>,
    outputs: Vec<OwnedTerm>,
    compound_count: usize,
    detach: Option<RegionSetFragmentDetachSession>,
}

/// Inert custody of the original bounded source transaction and its outputs.
/// Moving this carrier grants no root projection or destination authority.
#[doc(hidden)]
#[must_use = "source transaction custody must restore or retire"]
pub struct ProcessOwnedTermCohortDetachSessionTransfer {
    roles: Vec<ProcessOwnedTermCohortProjection>,
    outputs: Vec<OwnedTerm>,
    compound_count: usize,
    detach: Option<dreamvm_term::RegionSetFragmentDetachSessionTransfer>,
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<ProcessOwnedTermCohortDetachSessionTransfer>();
};

impl ProcessOwnedTermCohortDetachSession {
    /// Preserve every original role, output and progress stage.
    ///
    /// # Errors
    /// Refusal retains the complete source without replaying prior work.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the complete source transaction"
    )]
    pub fn prepare_owner_transfer(
        self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnedTermCohortDetachSessionTransfer,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            Self,
        ),
    > {
        let storage = match self.prepare_owner_transfer_storage(scope, lease) {
            Ok(storage) => storage,
            Err(rejection) => return Err((rejection, self)),
        };
        Ok(self.into_prepared_owner_transfer(storage))
    }
}

impl ProcessOwnedTermCohortDetachSessionTransfer {
    /// Preserve every original role, output and progress stage.
    ///
    /// # Errors
    /// Refusal retains the complete source without replaying prior work.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the complete source transaction"
    )]
    pub fn restore_owner_transfer(
        self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnedTermCohortDetachSession,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            Self,
        ),
    > {
        let storage = match self.prepare_owner_restore_storage(scope, lease) {
            Ok(storage) => storage,
            Err(rejection) => return Err((rejection, self)),
        };
        Ok(self.into_prepared_owner_restore(storage))
    }
}

/// Immutable outputs withdrawn from a cancelled process cohort detach.
/// This owner has no execution seat or resume operation.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachCancellation {
    roles: Vec<ProcessOwnedTermCohortProjection>,
    outputs: Vec<OwnedTerm>,
    detach: Option<dreamvm_term::RegionSetFragmentDetachCancellation>,
}

impl ProcessOwnedTermCohortDetachCancellation {
    /// Retire all partial outputs, preserving the first cleanup incident.
    ///
    /// # Errors
    /// Returns the first panic after the remaining outputs retire.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            roles,
            outputs,
            detach,
        } = self;
        let mut incident = None;
        let mut record = |result: std::thread::Result<()>| {
            if let Err(error) = result {
                if incident.is_none() {
                    incident = Some(error);
                } else if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(error)))
                {
                    core::mem::forget(payload);
                }
            }
        };
        for role in roles {
            if let ProcessOwnedTermCohortProjection::Inline(owned) = role {
                record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(owned),
                )));
            }
        }
        for output in outputs {
            record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(output),
            )));
        }
        if let Some(detach) = detach {
            record(detach.retire());
        }
        incident.map_or(Ok(()), Err)
    }
}

impl ProcessOwnedTermCohortDetachSession {
    /// Consume execution seats locally and retain only immutable partial outputs.
    #[must_use]
    pub fn into_cancellation(self) -> ProcessOwnedTermCohortDetachCancellation {
        let Self {
            roles,
            outputs,
            compound_count: _,
            detach,
        } = self;
        ProcessOwnedTermCohortDetachCancellation {
            roles,
            outputs,
            detach: detach.map(RegionSetFragmentDetachSession::into_cancellation),
        }
    }

    /// Visit every source root retained by the suspended lower transaction.
    pub fn visit_roots_mut<'roots>(&'roots mut self, visit: impl FnMut(&'roots mut ExecutionWord)) {
        if let Some(detach) = &mut self.detach {
            detach.visit_roots_mut(visit);
        }
    }

    /// Exact number of roots exposed by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.detach
            .as_ref()
            .map_or(0, RegionSetFragmentDetachSession::root_count)
    }
}

/// Why one preallocated owner-exit fanout could not detach its source roles.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTermFanoutDetachFailure {
    /// At least one source role is required.
    EmptySources,
    /// At least one destination cohort is required.
    EmptyDestinations,
    /// One destination requested more ordered roles than the source provides.
    DestinationArity {
        /// Destination ordinal in caller-defined publication order.
        destination: usize,
        /// Requested prefix length for this destination.
        requested: usize,
        /// Available ordered source roles.
        available: usize,
    },
    /// Exact destination or outer fanout storage could not be reserved.
    Scratch,
    /// The one source cohort could not be detached.
    Detach(ProcessOwnedTermCohortDetachFailure),
    /// A preallocated destination failed the one-backing cohort law.
    Cohort {
        /// Destination ordinal in caller-defined publication order.
        destination: usize,
        /// Exact cohort rejection.
        rejection: OwnedTermCohortRejection,
    },
}

/// Why one replacement owner-exit reason could not enter its exact fanout.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ReplacementOwnerExitFanoutRejection {
    /// The mandatory external reason destination is absent.
    EmptyDestinations,
    /// A singular replacement reason cannot populate a multi-role cohort.
    DestinationArity {
        /// Destination ordinal in caller-defined publication order.
        destination: usize,
        /// Requested destination role count.
        requested: usize,
    },
    /// Exact destination or outer fanout storage could not be reserved.
    Storage,
}

/// Recoverable replacement owner-exit fanout failure.
///
/// The reason remains valid because every fallible allocation and schema
/// check completes before its sealed owner is duplicated or moved.
#[derive(Debug)]
#[doc(hidden)]
pub struct ReplacementOwnerExitFanoutFailure {
    reason: OwnedTerm,
    rejection: ReplacementOwnerExitFanoutRejection,
}

impl ReplacementOwnerExitFanoutFailure {
    /// Borrow the exact pre-consumption rejection.
    #[must_use]
    pub fn rejection(&self) -> &ReplacementOwnerExitFanoutRejection {
        &self.rejection
    }

    /// Recover the intact replacement reason and exact rejection.
    pub fn into_parts(self) -> (OwnedTerm, ReplacementOwnerExitFanoutRejection) {
        (self.reason, self.rejection)
    }
}

/// One exact destination-ordered fanout of immutable owned-term cohorts.
#[doc(hidden)]
#[must_use = "every owned-term cohort must publish or retire"]
pub struct OwnedTermFanout {
    cohorts: Box<[OwnedTermCohort]>,
}

/// Allocation-free consuming iteration over an owner-exit fanout.
#[doc(hidden)]
pub struct OwnedTermFanoutIntoIter {
    cohorts: std::vec::IntoIter<OwnedTermCohort>,
}

impl OwnedTermFanout {
    /// Number of destination cohorts in exact publication order.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cohorts.len()
    }

    /// The constructor rejects an empty destination set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Consume the fanout in exact caller-defined destination order.
    #[must_use]
    pub fn into_cohorts(self) -> OwnedTermFanoutIntoIter {
        OwnedTermFanoutIntoIter {
            cohorts: self.cohorts.into_vec().into_iter(),
        }
    }
}

impl Iterator for OwnedTermFanoutIntoIter {
    type Item = OwnedTermCohort;

    fn next(&mut self) -> Option<Self::Item> {
        self.cohorts.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.cohorts.size_hint()
    }
}

impl DoubleEndedIterator for OwnedTermFanoutIntoIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.cohorts.next_back()
    }
}

impl ExactSizeIterator for OwnedTermFanoutIntoIter {}

impl std::iter::FusedIterator for OwnedTermFanoutIntoIter {}

/// Duplicate one sealed replacement reason into exact one-role exit cohorts.
///
/// Deferred Rust-host terminal producers can replace a previously prepared
/// owner-exit reason after the source process heap is no longer available.
/// This purpose-bound boundary accepts only one role per destination. Existing
/// trace-label roles remain owned by the prepared transaction and are not
/// detached or cloned again.
///
/// Every destination vector and the outer fanout vector are reserved before
/// the source reason is consumed. The terminal phase clones only the opaque
/// immutable owner capability and moves the original into the final cohort;
/// it performs no allocation and exposes no term view or process heap.
/// Resource owners remain valid local carriers through the shared backing.
/// Match contexts and non-values cannot enter [`OwnedTerm`].
///
/// # Errors
///
/// Returns the intact reason with an empty-destination, non-singular arity, or
/// exact-storage rejection. No error publishes a destination cohort.
#[doc(hidden)]
pub fn fanout_replacement_owner_exit_reason(
    reason: OwnedTerm,
    destination_arities: &[core::num::NonZeroUsize],
) -> Result<OwnedTermFanout, ReplacementOwnerExitFanoutFailure> {
    let reject = |reason, rejection| ReplacementOwnerExitFanoutFailure { reason, rejection };
    if destination_arities.is_empty() {
        return Err(reject(
            reason,
            ReplacementOwnerExitFanoutRejection::EmptyDestinations,
        ));
    }
    for (destination, arity) in destination_arities.iter().copied().enumerate() {
        if arity.get() != 1 {
            return Err(reject(
                reason,
                ReplacementOwnerExitFanoutRejection::DestinationArity {
                    destination,
                    requested: arity.get(),
                },
            ));
        }
    }

    if take_replacement_owner_exit_fanout_storage_fault(
        ReplacementOwnerExitFanoutStorageFault::Destinations,
    ) {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }
    let mut destinations = Vec::new();
    if destinations
        .try_reserve_exact(destination_arities.len())
        .is_err()
        || destinations.capacity() != destination_arities.len()
    {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }
    for _ in destination_arities {
        if take_replacement_owner_exit_fanout_storage_fault(
            ReplacementOwnerExitFanoutStorageFault::DestinationRole,
        ) {
            return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
        }
        let storage = match OwnedTermCohort::reserve_exact_storage(1) {
            Ok(storage) => storage,
            Err(_) => {
                return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
            }
        };
        destinations.push(storage);
    }

    if take_replacement_owner_exit_fanout_storage_fault(
        ReplacementOwnerExitFanoutStorageFault::Cohorts,
    ) {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }
    let mut cohorts = Vec::new();
    if cohorts
        .try_reserve_exact(destination_arities.len())
        .is_err()
        || cohorts.capacity() != destination_arities.len()
    {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }

    // All fallible work ends above this line. Clone only the sealed owner and
    // move the original into the final preallocated one-role destination.
    let mut source = Some(reason);
    let last = destinations.len() - 1;
    for (destination, mut storage) in destinations.into_iter().enumerate() {
        let role = if destination == last {
            source
                .take()
                .expect("the final replacement destination owns the source")
        } else {
            source
                .as_ref()
                .expect("the replacement source lives through the final destination")
                .clone()
        };
        storage.push(role);
        let cohort = OwnedTermCohort::from_preallocated(storage)
            .expect("one preallocated role from one sealed owner is one cohort");
        cohorts.push(cohort);
    }
    debug_assert!(source.is_none());
    debug_assert_eq!(cohorts.len(), destination_arities.len());
    Ok(OwnedTermFanout {
        cohorts: cohorts.into_boxed_slice(),
    })
}

enum ProcessOwnedTermProjection {
    Inline(Result<OwnedTerm, PortableImmediateRejection>),
    Compound,
}

enum ProcessOwnedTermCohortProjection {
    Inline(OwnedTerm),
    Compound,
}

/// One nonescaping controller for a process's exact heap.
///
/// Holder fields retain inert [`ExecutionWord`] values. Construction and
/// semantic projection, scalar policy updates, and stopped collection require
/// this scope, so no bare word can recover heap authority and no second owner
/// or ambient process lookup is introduced. Named operations never return the
/// heap or its RegionSet owner.
#[doc(hidden)]
pub struct ProcessTermScope<'scope> {
    heap: &'scope mut ProcessHeap,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl ProcessTermScope<'_> {
    /// Lend one immutable process-owned source across several lexical reads.
    ///
    /// The loan lazily opens the source on the first owner-backed word and
    /// qualifies every word independently. It cannot outlive this callback,
    /// which must finish before mutation, collection, or resident handoff.
    #[doc(hidden)]
    pub fn with_term_read_loan<R>(
        &mut self,
        visit: impl for<'loan> FnOnce(&dreamvm_term::RegionSetTermReadLoan<'loan>) -> R,
    ) -> R {
        self.heap.region_set.with_owner_term_read_loan(visit)
    }

    /// Lend one immutable RegionSet source through a bounded yielding
    /// semantic pair operation and its nonmoving descendant fulfillment.
    #[doc(hidden)]
    pub fn with_yielding_semantic_pair_loan<R>(
        &mut self,
        visit: impl for<'loan> FnOnce(&mut dreamvm_term::RegionSetSemanticPairLoan<'loan>) -> R,
    ) -> R {
        self.heap.region_set.with_yielding_semantic_pair_loan(visit)
    }

    /// Collect this process through one complete scheduler-admitted root set.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        self.heap
            .collect_with_region_root_inventory_and_min_heap_size(
                lease,
                kind,
                INITIAL_HEAP_SIZE,
                build,
            )
    }

    /// Collect with the current process-local ordinary-GC heap floor.
    ///
    /// The process flag owner supplies the already OTP-rounded floor. It is an
    /// input to ordinary collection sizing, not an immediate heap growth when
    /// the flag changes. Hibernate deliberately uses the floorless entry point
    /// above because OTP may compact below `min_heap_size` there.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_min_heap_size<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        self.heap
            .collect_with_region_root_inventory_and_min_heap_size(lease, kind, min_heap_size, build)
    }

    /// Collect while preserving the BEAM-semantic capacity history that
    /// excludes graph reachability private to one selected root range.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_max_heap_semantics<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        reserved_young_words: usize,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        self.heap
            .collect_with_region_root_inventory_and_max_heap_semantics(
                lease,
                kind,
                min_heap_size,
                reserved_young_words,
                build,
            )
    }

    /// Collect a running process while retaining current lexical authority
    /// through yielding-map postcollection refresh.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_max_heap_semantics_lexical<
        'roots,
        InventoryError,
    >(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        reserved_young_words: usize,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        self.heap
            .collect_with_region_root_inventory_and_max_heap_semantics_lexical(
                lease,
                capability,
                kind,
                min_heap_size,
                reserved_young_words,
                build,
            )
    }

    /// Construct the nil immediate in this process scope.
    #[must_use]
    pub const fn nil(&self) -> ExecutionWord {
        self.heap.region_set.nil_word()
    }

    /// Construct the interpreter-private non-value sentinel in this process
    /// scope.
    ///
    /// The sentinel is for interpreter control slots such as X0 during catch
    /// transfer. It remains invalid as a BEAM term.
    #[must_use]
    pub const fn non_value(&self) -> ExecutionWord {
        self.heap.region_set.non_value_word()
    }

    /// Observe whether one exact owner-local control slot holds non-value.
    ///
    /// Every non-sentinel input is validated as a BEAM value in this process
    /// owner before returning `false`.
    ///
    /// # Errors
    ///
    /// Returns the exact malformed, stale, or foreign root rejection.
    pub fn is_non_value(&self, word: ExecutionWord) -> Result<bool, RegionSetTermRefRejection> {
        self.heap.region_set.is_owner_non_value(word)
    }

    /// Construct one signed small immediate in this process scope.
    ///
    /// # Errors
    ///
    /// Rejects values outside the signed i61 immediate range.
    pub fn small(&self, value: i64) -> Result<ExecutionWord, ExecutionWordError> {
        self.heap.region_set.small_word(value)
    }

    /// Construct one canonical atom immediate in this process scope.
    ///
    /// # Errors
    ///
    /// Rejects an atom index outside the execution-word payload.
    pub fn atom(&self, atom: &AtomIndex) -> Result<ExecutionWord, ExecutionWordError> {
        self.heap.region_set.atom_word(atom)
    }

    /// Read owned callable metadata without retaining an owner view.
    ///
    /// # Errors
    /// Root admission precedes callable descriptor projection.
    #[doc(hidden)]
    pub fn fun_metadata(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<
            Option<dreamvm_term::RegionSetFunMetadata>,
            dreamvm_term::RegionSetTermProjectionRejection,
        >,
        RegionSetTermRefRejection,
    > {
        self.heap.region_set.owner_fun_metadata(word)
    }

    /// Lend one exact owner-joined term to a lexical read callback.
    ///
    /// Nested tuple and cons children remain inside this callback family. No
    /// borrowed view, raw word, owner, or storage projection is returned.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, owner-root, or non-value rejection
    /// before the callback runs.
    pub fn with_term_ref<R>(
        &mut self,
        word: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.heap.region_set.with_owner_term_ref(word, read)
    }

    /// Project the existing scalar lexical class decision without lending a
    /// general term view to the caller.
    #[doc(hidden)]
    pub fn owner_lexical_class(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::LexicalTermClass, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        self.heap.region_set.owner_lexical_class(word)
    }

    /// Project the existing resident Small ordering guard result.
    #[doc(hidden)]
    pub fn owner_lexical_small(
        &mut self,
        word: ExecutionWord,
    ) -> Result<Option<i64>, RegionSetTermRefRejection> {
        self.heap.region_set.owner_lexical_small(word)
    }

    /// Complete the existing resident exact-equality scalar probe.
    #[doc(hidden)]
    pub fn owner_lexical_exact_probe(
        &mut self,
        word: ExecutionWord,
    ) -> Result<
        Result<dreamvm_term::RegionSetExactProbe, dreamvm_term::RegionSetTermProjectionRejection>,
        RegionSetTermRefRejection,
    > {
        self.heap.region_set.owner_lexical_exact_probe(word)
    }

    /// Lend two sibling holder words through this exact heap scope.
    ///
    /// The pair is validated against one owner before the higher-ranked
    /// callback runs. Neither view nor either raw word is returned.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, owner-root, or non-value rejection
    /// before the callback runs.
    pub fn with_term_ref_pair<R>(
        &mut self,
        left: ExecutionWord,
        right: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.heap
            .region_set
            .with_owner_term_ref_pair(left, right, read)
    }

    /// Start or resume one operand-local semantic comparison.
    ///
    /// The caller re-resolves both holder coordinates for every invocation.
    /// A capacity request ends this lexical read before host-only workspace
    /// reservation and the next RunLease revalidates both owner receipts.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_pair(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    > {
        self.heap.region_set.start_or_resume_lexical_semantic_pair(
            workspace,
            capability,
            purpose,
            left,
            right,
            work_budget,
        )
    }

    /// Start or resume one operand-local exact semantic hash.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_hash(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceProgress,
        dreamvm_term::PreparedLexicalSemanticWorkspaceFailure,
    > {
        self.heap.region_set.start_or_resume_lexical_semantic_hash(
            workspace,
            capability,
            operand,
            work_budget,
        )
    }

    /// Retain the payload-owner-free semantic plan for one current map update.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_plan_receipt(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.heap
            .region_set
            .prepare_map_update_semantic_plan_receipt(lease, source, update_generation, source_role)
    }

    /// Classify one current resident map source.
    #[doc(hidden)]
    pub fn map_update_source_kind(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateSourceKind,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.heap.region_set.map_update_source_kind(lease, source)
    }

    /// Return one current resident Flat map's exact pair count.
    #[doc(hidden)]
    pub fn map_update_flat_pair_count(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.heap
            .region_set
            .map_update_flat_pair_count(lease, source)
    }

    /// Prepare a Flat point-order key root under the current owner.
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_root_need(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        source: ExecutionWord,
        pair: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.heap.region_set.prepare_map_update_flat_key_root_need(
            lease,
            update_generation,
            source_role,
            source,
            pair,
            workspace,
        )
    }

    /// Compare a scoped Flat insertion candidate or prepare its ordinary root.
    #[allow(
        clippy::too_many_arguments,
        reason = "the point-order loan keeps exact source/key roles, operation capability, and charged work"
    )]
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_order(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        pair: usize,
        incoming_role: usize,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.heap.region_set.prepare_map_update_flat_key_order(
            lease,
            update_generation,
            source_role,
            pair,
            incoming_role,
            roots,
            capability,
            workspace,
            work_budget,
        )
    }

    /// Count one exact overlay-first candidate route under this owner.
    #[doc(hidden)]
    pub fn map_update_candidate_count(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<usize, dreamvm_term::PreparedMapUpdateSemanticPlanRejection> {
        self.heap.region_set.map_update_candidate_count(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    /// Report exact overlay and immutable-base route counts.
    #[doc(hidden)]
    pub fn map_update_candidate_route_report(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateRouteReport,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.heap.region_set.map_update_candidate_route_report(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
            hash,
        )
    }

    /// Prepare one source-free current-overlay candidate-root need.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_map_update_resident_semantic_root_need(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
        candidate: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        dreamvm_term::PreparedMapUpdateSemanticPlanRejection,
    > {
        self.heap
            .region_set
            .prepare_map_update_resident_semantic_root_need(
                lease,
                receipt,
                source,
                update_generation,
                source_role,
                hash,
                candidate,
            )
    }

    /// Resume one bounded selected map-update collision comparison.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_candidate_equality(
        &mut self,
        lease: &SchedulerTermLease,
        receipt: &dreamvm_term::PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
        candidate: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        resident_roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        incoming: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        incoming_role: Option<usize>,
        resident_candidate: Option<ExecutionWord>,
        resident_candidate_role: Option<usize>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.heap
            .region_set
            .start_or_resume_map_update_candidate_equality(
                lease,
                receipt,
                source,
                update_generation,
                source_role,
                hash,
                candidate,
                workspace,
                Some(resident_roots),
                capability,
                incoming,
                incoming_role,
                resident_candidate,
                resident_candidate_role,
                work_budget,
            )
    }

    /// Resume one bounded rooted map-update operand hash.
    #[allow(
        clippy::too_many_arguments,
        reason = "the coordinator keeps owner, root geometry, workspace, and work budget explicit"
    )]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_rooted_hash(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        root_role: usize,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.heap.region_set.start_or_resume_map_update_rooted_hash(
            lease,
            update_generation,
            root_role,
            roots,
            workspace,
            capability,
            work_budget,
        )
    }

    /// Start one portable-hash cursor over an exact process-resident root.
    #[doc(hidden)]
    pub fn start_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        algorithm: dreamvm_term::RegionSetPortableHashAlgorithm,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSession,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.heap
            .region_set
            .start_portable_hash_session(lease, source, algorithm)
    }

    /// Refresh one inventoried portable-hash cursor after collection.
    #[doc(hidden)]
    pub fn refresh_portable_hash_session_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<usize, dreamvm_term::RegionSetPortableHashRejection> {
        self.heap
            .region_set
            .refresh_portable_hash_session_after_collection(lease, session)
    }

    /// Fill and bind the session's exact pending resident child without moving storage.
    ///
    /// # Errors
    /// Returns the original lower rejection; refused projection leaves the pending need.
    #[doc(hidden)]
    pub fn fulfill_portable_hash_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
        frame: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), dreamvm_term::RegionSetPortableHashRejection> {
        self.heap
            .region_set
            .fulfill_portable_hash_resident_semantic_root(lease, session, frame, need)
    }

    /// Advance one bounded portable-hash cursor slice.
    #[doc(hidden)]
    pub fn advance_portable_hash_session(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut dreamvm_term::RegionSetPortableHashSession,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashProgress,
        dreamvm_term::RegionSetPortableHashRejection,
    > {
        self.heap
            .region_set
            .advance_portable_hash_session(lease, session, work_budget)
    }

    /// Resume one bounded pair over exact map-update operand loci.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_semantic_pair(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.heap
            .region_set
            .start_or_resume_map_update_semantic_pair(
                lease,
                update_generation,
                workspace,
                roots,
                capability,
                purpose,
                left,
                left_resident_role,
                left_activated_ordinal,
                right,
                right_resident_role,
                right_activated_ordinal,
                work_budget,
            )
    }

    /// Resume one yielding semantic pair with paired descendant-root admission.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_yielding_map_update_semantic_pair(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: dreamvm_term::PreparedLexicalSemanticPurpose,
        left: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.heap
            .region_set
            .start_or_resume_yielding_map_update_semantic_pair(
                lease,
                update_generation,
                workspace,
                roots,
                capability,
                purpose,
                left,
                left_resident_role,
                left_activated_ordinal,
                right,
                right_resident_role,
                right_activated_ordinal,
                work_budget,
            )
    }

    /// Advance one bounded process-resident map snapshot schedule.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn start_or_resume_resident_map_snapshot(
        &mut self,
        lease: &SchedulerTermLease,
        snapshot_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        source_role: usize,
        position: usize,
        direction: dreamvm_term::RegionSetPersistentMapSnapshotDirection,
        role: dreamvm_term::RegionSetPersistentMapSnapshotRole,
        order: dreamvm_term::PreparedResidentMapSnapshotOrder,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedResidentMapSnapshotProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.heap.region_set.start_or_resume_resident_map_snapshot(
            lease,
            snapshot_generation,
            workspace,
            roots,
            capability,
            source_role,
            position,
            direction,
            role,
            order,
            work_budget,
        )
    }

    /// Reproject one completed rooted GetMapElements selection.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn finish_map_update_get_map_elements_selection(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        roots: dreamvm_term::PreparedMapUpdateResidentRootSet<'_>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
        map_resident_role: Option<usize>,
        map_activated_ordinal: Option<usize>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.heap
            .region_set
            .finish_map_update_get_map_elements_selection(
                lease,
                update_generation,
                workspace,
                roots,
                capability,
                map,
                map_resident_role,
                map_activated_ordinal,
            )
    }

    /// Resume one bounded activated map-update operand hash.
    #[allow(
        clippy::too_many_arguments,
        reason = "the coordinator keeps activation, operand, workspace, and work budget explicit"
    )]
    #[doc(hidden)]
    pub fn start_or_resume_map_update_activated_hash(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        activated_ordinal: usize,
        workspace: &mut dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: &dreamvm_term::ActivatedModuleLiteralTermRef<'_>,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_term::PreparedMapUpdateCandidateSemanticFailure,
    > {
        self.heap
            .region_set
            .start_or_resume_map_update_activated_hash(
                lease,
                update_generation,
                activated_ordinal,
                workspace,
                capability,
                operand,
                work_budget,
            )
    }

    /// Resolve one logical resident map child into an inventoried placeholder.
    ///
    /// The scheduler supplies the complete running rootset plus exact global
    /// source and target ordinals. The source word is copied only inside this
    /// stopped owner scope, and the term crate can publish the resolved child
    /// only into the staged target slot. Neither word escapes this call.
    #[doc(hidden)]
    pub fn fulfill_map_update_resident_semantic_root<'roots, Retained, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, Retained, usize, usize),
            InventoryError,
        >,
    ) -> Result<Retained, ProcessRegionMapUpdateSemanticRootFailure<InventoryError>> {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let (mut roots, retained, source_ordinal, target_ordinal) =
            build(&mut admission).map_err(ProcessRegionMapUpdateSemanticRootFailure::Inventory)?;
        drop(admission);
        if source_ordinal == target_ordinal {
            return Err(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal);
        }
        let source = roots
            .copied_word(source_ordinal)
            .ok_or(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal)?;
        let target = roots
            .slot_mut(target_ordinal)
            .ok_or(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal)?;
        self.heap
            .region_set
            .fulfill_map_update_resident_semantic_root(
                lease,
                source,
                update_generation,
                source_role,
                need,
                target,
            )
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::Resolve)?;
        drop(roots);
        Ok(retained)
    }

    /// Fill one exact holder slot through the existing nonmoving projection.
    ///
    /// The caller lends its purpose-qualified source and nil destination under
    /// one stopped turn; the lower owner requalifies the source and logical need.
    ///
    /// # Errors
    /// Domain, role, route or source refusal leaves the destination unchanged.
    #[doc(hidden)]
    pub fn fulfill_nonmoving_map_update_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        target: &mut ExecutionWord,
    ) -> Result<(), ProcessRegionMapUpdateSemanticRootFailure<core::convert::Infallible>> {
        self.heap
            .region_set
            .fulfill_map_update_resident_semantic_root(
                lease,
                source,
                update_generation,
                source_role,
                need,
                target,
            )
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::Resolve)
    }

    /// Project one lexical child into an exact holder-owned nil tail.
    /// The stopped lease and current module capability qualify the source;
    /// existing storage, publication and semantic roles remain unchanged.
    ///
    /// # Errors
    /// Domain, capability, role or source refusal leaves the tail unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "fulfillment qualifies each exact source and pending role"
    )]
    pub fn fulfill_nonmoving_lexical_map_update_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        target: &mut ExecutionWord,
    ) -> Result<(), ProcessRegionMapUpdateSemanticRootFailure<core::convert::Infallible>> {
        self.heap
            .region_set
            .fulfill_lexical_map_update_resident_semantic_root(
                lease,
                capability,
                source,
                update_generation,
                source_role,
                need,
                target,
            )
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::Resolve)
    }

    /// Resolve one lexical resident-map child through the complete stopped
    /// root inventory and exact current activated-module authority.
    #[doc(hidden)]
    pub fn fulfill_lexical_map_update_resident_semantic_root<'roots, Retained, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        update_generation: u64,
        source_role: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, Retained, usize, usize),
            InventoryError,
        >,
    ) -> Result<Retained, ProcessRegionMapUpdateSemanticRootFailure<InventoryError>> {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let (mut roots, retained, source_ordinal, target_ordinal) =
            build(&mut admission).map_err(ProcessRegionMapUpdateSemanticRootFailure::Inventory)?;
        drop(admission);
        if source_ordinal == target_ordinal {
            return Err(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal);
        }
        let source = roots
            .copied_word(source_ordinal)
            .ok_or(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal)?;
        let target = roots
            .slot_mut(target_ordinal)
            .ok_or(ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal)?;
        self.heap
            .region_set
            .fulfill_lexical_map_update_resident_semantic_root(
                lease,
                capability,
                source,
                update_generation,
                source_role,
                need,
                target,
            )
            .map_err(ProcessRegionMapUpdateSemanticRootFailure::Resolve)?;
        drop(roots);
        Ok(retained)
    }

    /// Try a map point using only its exact stopped local source roles.
    ///
    /// # Errors
    /// Refusal leaves every supplied slot unchanged and retains promotion data.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    pub fn try_install_nonmoving_map_update_point(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map: &mut ExecutionWord,
        key: ExecutionWord,
        value: ExecutionWord,
        hash: u64,
        route: dreamvm_term::PreparedMapUpdatePointRoute,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    ) -> Result<
        ProcessRegionMapUpdatePointAttempt,
        ProcessRegionMapUpdatePointFailure<core::convert::Infallible>,
    > {
        let identity = match self.heap.region_set.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                return Err(ProcessRegionMapUpdatePointFailure::TermDomain {
                    rejection,
                    promotion,
                });
            }
        };
        let mut local_roots = Vec::new();
        if local_roots.try_reserve_exact(3).is_err() || local_roots.capacity() != 3 {
            return Err(
                ProcessRegionMapUpdatePointFailure::RootScratchAllocationFailure { promotion },
            );
        }
        local_roots.extend([*current_map, key, value]);
        let receipt = match self.heap.region_set.prepare_map_update_point_receipt(
            lease,
            update_generation,
            0,
            *current_map,
            1,
            key,
            2,
            value,
            hash,
            route,
        ) {
            Ok(receipt) => receipt,
            Err(rejection) => {
                return Err(ProcessRegionMapUpdatePointFailure::Prepare {
                    rejection,
                    promotion,
                });
            }
        };
        let baseline = self.heap.region_set_binary_vheap_base();
        let commit = match self
            .heap
            .region_set
            .try_install_prepared_nonmoving_map_update_point(
                lease,
                update_generation,
                local_roots.into_boxed_slice(),
                receipt,
                promotion,
                baseline,
            )
            .map_err(ProcessRegionMapUpdatePointFailure::Install)?
        {
            Ok(commit) => commit,
            Err((local_roots, receipt)) => {
                return Ok(ProcessRegionMapUpdatePointAttempt::NeedsInventory(
                    PreparedProcessRegionMapUpdatePoint {
                        identity,
                        local_roots,
                        receipt,
                        update_generation,
                    },
                ));
            }
        };
        let (roots, changed, totals, retirement_incident) = match commit {
            dreamvm_term::RegionSetMapUpdatePointCommit::NoOp {
                rewritten_existing_roots,
                ..
            } => (rewritten_existing_roots, false, None, false),
            dreamvm_term::RegionSetMapUpdatePointCommit::Changed {
                rewritten_existing_roots,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement_incident,
                ..
            } => (
                rewritten_existing_roots,
                true,
                Some((replacement_young_binary_words, replacement_old_binary_words)),
                retirement_incident,
            ),
        };
        assert_eq!(
            roots.len(),
            3,
            "a nonmoving point preserves its exact local role cohort"
        );
        *current_map = roots[0];
        if let Some((young, old)) = totals {
            self.heap.settle_region_set_binary_usage(young, old);
        }
        Ok(ProcessRegionMapUpdatePointAttempt::Committed(
            ProcessRegionMapUpdatePointCommit {
                changed,
                retirement_incident,
            },
        ))
    }

    /// Attempt a qualified removal with only its exact map and key roles.
    ///
    /// # Errors
    /// Refusal preserves the holder; a miss retains the same receipt.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    pub fn try_install_nonmoving_map_remove_point(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map: &mut ExecutionWord,
        key: ExecutionWord,
        hash: u64,
        route: dreamvm_term::PreparedMapUpdatePointRoute,
    ) -> Result<
        ProcessRegionMapUpdatePointAttempt,
        ProcessRegionMapUpdatePointFailure<core::convert::Infallible>,
    > {
        let promotion = None;
        let identity = match self.heap.region_set.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                return Err(ProcessRegionMapUpdatePointFailure::TermDomain {
                    rejection,
                    promotion,
                });
            }
        };
        let mut local_roots = Vec::new();
        if local_roots.try_reserve_exact(2).is_err() || local_roots.capacity() != 2 {
            return Err(
                ProcessRegionMapUpdatePointFailure::RootScratchAllocationFailure { promotion },
            );
        }
        local_roots.extend([*current_map, key]);
        let receipt = match self.heap.region_set.prepare_map_remove_point_receipt(
            lease,
            update_generation,
            0,
            *current_map,
            1,
            key,
            hash,
            route,
        ) {
            Ok(receipt) => receipt,
            Err(rejection) => {
                return Err(ProcessRegionMapUpdatePointFailure::Prepare {
                    rejection,
                    promotion,
                });
            }
        };
        let baseline = self.heap.region_set_binary_vheap_base();
        let commit = match self
            .heap
            .region_set
            .try_install_prepared_nonmoving_map_update_point(
                lease,
                update_generation,
                local_roots.into_boxed_slice(),
                receipt,
                promotion,
                baseline,
            )
            .map_err(ProcessRegionMapUpdatePointFailure::Install)?
        {
            Ok(commit) => commit,
            Err((local_roots, receipt)) => {
                return Ok(ProcessRegionMapUpdatePointAttempt::NeedsInventory(
                    PreparedProcessRegionMapUpdatePoint {
                        identity,
                        local_roots,
                        receipt,
                        update_generation,
                    },
                ));
            }
        };
        let (roots, changed, totals, retirement_incident) = match commit {
            dreamvm_term::RegionSetMapUpdatePointCommit::NoOp {
                rewritten_existing_roots,
                ..
            } => (rewritten_existing_roots, false, None, false),
            dreamvm_term::RegionSetMapUpdatePointCommit::Changed {
                rewritten_existing_roots,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement_incident,
                ..
            } => (
                rewritten_existing_roots,
                true,
                Some((replacement_young_binary_words, replacement_old_binary_words)),
                retirement_incident,
            ),
        };
        assert_eq!(
            roots.len(),
            2,
            "a nonmoving point preserves its exact local role cohort"
        );
        *current_map = roots[0];
        if let Some((young, old)) = totals {
            self.heap.settle_region_set_binary_usage(young, old);
        }
        Ok(ProcessRegionMapUpdatePointAttempt::Committed(
            ProcessRegionMapUpdatePointCommit {
                changed,
                retirement_incident,
            },
        ))
    }

    /// Admit complete roots for the original same-publication point miss.
    ///
    /// # Errors
    /// Refusal preserves promotion ownership and leaves the holder unchanged.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn install_prepared_map_update_point<'roots, Retained, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        mut pending: PreparedProcessRegionMapUpdatePoint,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, Retained, usize, usize, usize),
            InventoryError,
        >,
    ) -> Result<
        (Retained, ProcessRegionMapUpdatePointCommit),
        ProcessRegionMapUpdatePointFailure<InventoryError>,
    > {
        let promotion = pending.receipt.take_flat_promotion();
        let identity = match self.heap.region_set.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                return Err(ProcessRegionMapUpdatePointFailure::TermDomain {
                    rejection,
                    promotion,
                });
            }
        };
        if !identity.same_publication(&pending.identity) {
            return Err(ProcessRegionMapUpdatePointFailure::Prepare {
                rejection: dreamvm_term::RegionSetMapUpdatePointRejection::SourceChanged,
                promotion,
            });
        }
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let (mut roots, retained, current_map_ordinal, key_ordinal, value_ordinal) =
            match build(&mut admission) {
                Ok(parts) => parts,
                Err(rejection) => {
                    return Err(ProcessRegionMapUpdatePointFailure::Inventory {
                        rejection,
                        promotion,
                    });
                }
            };
        drop(admission);
        if current_map_ordinal == key_ordinal || current_map_ordinal == value_ordinal {
            return Err(ProcessRegionMapUpdatePointFailure::CommitInvariant { promotion });
        }
        let mut root_words = Vec::new();
        if root_words.try_reserve_exact(roots.len()).is_err() {
            return Err(
                ProcessRegionMapUpdatePointFailure::RootScratchAllocationFailure { promotion },
            );
        }
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionMapUpdatePointFailure::RootScratchAllocationFailure { promotion },
            );
        }
        if [current_map_ordinal, key_ordinal, value_ordinal]
            .into_iter()
            .any(|ordinal| ordinal >= root_words.len())
        {
            return Err(ProcessRegionMapUpdatePointFailure::CommitInvariant { promotion });
        }
        if let Err(rejection) = pending.receipt.rebind_root_roles(
            &pending.local_roots,
            &root_words,
            [current_map_ordinal, key_ordinal, value_ordinal],
        ) {
            return Err(ProcessRegionMapUpdatePointFailure::Prepare {
                rejection,
                promotion,
            });
        }
        drop(pending.local_roots);
        let receipt = pending.receipt;
        let update_generation = pending.update_generation;
        let binary_baseline = self.heap.region_set_binary_vheap_base();
        let commit = self
            .heap
            .region_set
            .install_prepared_map_update_point_with_binary_baseline(
                lease,
                update_generation,
                root_words.into_boxed_slice(),
                receipt,
                promotion,
                binary_baseline,
            )
            .map_err(ProcessRegionMapUpdatePointFailure::Install)?;
        let (rewritten_existing_roots, changed, totals, retirement_incident) = match commit {
            dreamvm_term::RegionSetMapUpdatePointCommit::NoOp {
                rewritten_existing_roots,
                ..
            } => (rewritten_existing_roots, false, None, false),
            dreamvm_term::RegionSetMapUpdatePointCommit::Changed {
                rewritten_existing_roots,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement_incident,
                ..
            } => (
                rewritten_existing_roots,
                true,
                Some((replacement_young_binary_words, replacement_old_binary_words)),
                retirement_incident,
            ),
        };
        roots.publish_rewritten(&self.heap.region_set, lease, &rewritten_existing_roots);
        if let Some((young, old)) = totals {
            self.heap.settle_region_set_binary_usage(young, old);
        }
        drop(roots);
        Ok((
            retained,
            ProcessRegionMapUpdatePointCommit {
                changed,
                retirement_incident,
            },
        ))
    }
    /// Complete one GetMapElements selection without retaining a pin across
    /// its yielding semantic slices.
    #[doc(hidden)]
    pub fn finish_get_map_elements_selection(
        &mut self,
        workspace: &mut dreamvm_term::PreparedLexicalSemanticWorkspace,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        map: dreamvm_term::PreparedLexicalSemanticOperandRef<'_>,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_term::PreparedLexicalSemanticWorkspaceRejection,
    > {
        self.heap
            .region_set
            .finish_get_map_elements_selection(workspace, capability, map)
    }

    /// Lend one retained build pin beside one current-process word.
    ///
    /// The pin stays opaque and remains available for the eventual atomic
    /// build. This purpose-specific read is the process-info dictionary lookup
    /// seam for list-form and direct keys.
    ///
    /// # Errors
    ///
    /// Returns a rejection if either source does not belong to this owner or
    /// cannot be projected in its current state.
    pub fn with_pinned_term_ref_pair<R>(
        &mut self,
        pinned: &RegionSetPinnedTerm,
        sibling: ExecutionWord,
        read: impl for<'view> FnOnce(RegionSetTermRef<'view>, RegionSetTermRef<'view>) -> R,
    ) -> Result<R, RegionSetTermRefRejection> {
        self.heap
            .region_set
            .with_owner_pinned_term_ref_pair(pinned, sibling, read)
    }

    /// Prepare inert pin custody for the complete resident-owner handoff.
    ///
    /// # Errors
    /// Returns exact owner or lease refusal with the original unchanged pin.
    #[doc(hidden)]
    #[allow(clippy::result_large_err, reason = "refusal retains the original pin")]
    pub fn prepare_pinned_term_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        pin: RegionSetPinnedTerm,
    ) -> Result<
        dreamvm_term::RegionSetPinnedTermTransfer,
        (
            dreamvm_term::RegionSetPinnedTermTransferRejection,
            RegionSetPinnedTerm,
        ),
    > {
        self.heap
            .region_set
            .prepare_pinned_term_owner_transfer(lease, pin)
    }

    /// Rejoin original pin custody after the same heap is seated.
    ///
    /// # Errors
    /// Returns exact refusal with the original unchanged transfer carrier.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original carrier"
    )]
    pub fn restore_pinned_term_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        transfer: dreamvm_term::RegionSetPinnedTermTransfer,
    ) -> Result<
        RegionSetPinnedTerm,
        (
            dreamvm_term::RegionSetPinnedTermTransferRejection,
            dreamvm_term::RegionSetPinnedTermTransfer,
        ),
    > {
        self.heap
            .region_set
            .restore_pinned_term_owner_transfer(lease, transfer)
    }

    /// Capture one lexical resident value for this call's terminal build.
    ///
    /// The returned pin is opaque, move-only, and accepted only by
    /// [`Self::prepare_term_build_with_pins`] against this exact owner state.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the joined owner's marker is
    /// unexpectedly unavailable.
    pub fn pin_term_ref(
        value: &RegionSetTermRef<'_>,
    ) -> Result<RegionSetPinnedTerm, RegionSetTermProjectionRejection> {
        value.pin()
    }

    /// Prepare OTP's supplied-stacktrace prefix after the lexical BIF has
    /// validated the complete proper list and every frame.
    ///
    /// A short trace containing only modern frames returns `None`, preserving
    /// the exact supplied root. Otherwise the result pins source frames or
    /// legacy fields and prepares one normalized list build. The caller keeps
    /// the supplied trace in the complete root inventory until that build
    /// commits, then publishes its opaque result into the provided-trace
    /// holder. This method does not mutate the heap or any root.
    ///
    /// OTP source: `erts/emulator/beam/bif.c::raise_3`.
    ///
    /// # Errors
    ///
    /// Returns a source, projection, shape, or plan rejection before heap
    /// mutation. A changed shape is an internal invariant failure because the
    /// caller has already validated the full trace under this process owner.
    pub fn prepare_provided_stacktrace_normalization(
        &mut self,
        trace: ExecutionWord,
        frame_count: usize,
        has_legacy_frames: bool,
        backtrace_depth: usize,
    ) -> Result<
        Option<PreparedProvidedStacktraceNormalization>,
        ProcessProvidedStacktraceNormalizationFailure,
    > {
        let prefix_len = frame_count.min(backtrace_depth.max(1));
        if !has_legacy_frames && frame_count <= prefix_len {
            return Ok(None);
        }
        self.with_term_ref(trace, |trace| {
            prepare_provided_stacktrace_from_ref(trace, prefix_len)
        })
        .map_err(ProcessProvidedStacktraceNormalizationFailure::Source)?
        .map(Some)
    }

    /// Classify one resident list cursor and atomically advance a cons into the
    /// caller's pre-reserved head slot.
    ///
    /// The owner projects both children before either slot changes. Nil,
    /// improper values, and rejection leave both slots unchanged. No child
    /// execution word crosses this scope.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the source is malformed, stale, or
    /// not joined to this heap owner.
    pub fn project_list_cell_into(
        &mut self,
        source_slot: &mut ExecutionWord,
        head_slot: &mut ExecutionWord,
    ) -> Result<RegionSetResidentListCell, RegionSetTermProjectionRejection> {
        self.heap
            .region_set
            .project_owner_list_cell_into(source_slot, head_slot)
    }

    /// Copy one resident tuple element into a pre-reserved output slot.
    ///
    /// Returns `Ok(false)` for a non-tuple. Rejection and a non-tuple leave the
    /// output slot unchanged. The child word never escapes this scope.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when the tuple is malformed, stale, not
    /// joined to this owner, or `index` exceeds its arity.
    pub fn project_tuple_element_into(
        &mut self,
        tuple: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.heap
            .region_set
            .project_owner_tuple_element_into(tuple, index, output_slot)
    }

    /// Copy one resident fun's complete captured environment into pre-sized
    /// caller-owned roots.
    ///
    /// A non-fun returns `Ok(false)`. Rejection and non-fun classification
    /// leave every output slot unchanged.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for an invalid source or output geometry.
    pub fn project_fun_environment_into(
        &mut self,
        fun: ExecutionWord,
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.heap
            .region_set
            .project_owner_fun_environment_into(fun, output_slots)
    }

    /// Copy named resident native-record fields into pre-reserved outputs.
    ///
    /// The owner validates the complete field cohort before changing any
    /// output. A non-record or missing field returns `Ok(false)` with every
    /// slot untouched.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for an invalid source or output geometry.
    pub fn project_native_record_fields_into(
        &mut self,
        record: ExecutionWord,
        fields: &[AtomIndex],
        output_slots: &mut [ExecutionWord],
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.heap
            .region_set
            .project_owner_native_record_fields_into(record, fields, output_slots)
    }

    /// Copy one definition-order native-record value into a caller-owned root.
    /// Non-record and out-of-range sources leave the root unchanged.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for an invalid source or child.
    pub fn project_native_record_value_into(
        &mut self,
        record: ExecutionWord,
        index: usize,
        output_slot: &mut ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.heap
            .region_set
            .project_owner_native_record_value_into(record, index, output_slot)
    }

    /// Classify and copy one resident native-record field atomically.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection if the source or field identity is invalid.
    pub fn project_native_record_field_into(
        &mut self,
        record: ExecutionWord,
        identity: &dreamvm_term::RegionSetNativeRecordFieldIdentity,
        field: &AtomIndex,
        output_slot: &mut ExecutionWord,
    ) -> Result<dreamvm_term::RegionSetNativeRecordFieldProjection, RegionSetTermProjectionRejection>
    {
        self.heap.region_set.project_owner_native_record_field_into(
            record,
            identity,
            field,
            output_slot,
        )
    }

    /// Atomically unpack one newly built tuple into caller-owned unpublished
    /// output slots.
    ///
    /// The built root remains opaque. Every child first enters fixed stack
    /// scratch, so a shape, arity, or projection rejection leaves every
    /// output slot unchanged. Success copies the complete cohort without
    /// allocation. This is the lower publication partition used by a resident
    /// exception role transaction after its single RegionSet commit.
    ///
    /// # Errors
    ///
    /// Returns a typed source, shape, arity, or child-projection rejection.
    pub fn unpack_built_tuple_into<const N: usize>(
        &mut self,
        built: ProcessBuiltTerm,
        output_slots: &mut [ExecutionWord; N],
    ) -> Result<(), ProcessBuiltTupleProjectionRejection> {
        if built.cohort_outputs.is_some() {
            return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
        }
        let mut scratch = [self.nil(); N];
        self.heap
            .region_set
            .with_owner_term_ref(built.word, |term| {
                let arity = term
                    .tuple_arity()
                    .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
                    .ok_or(ProcessBuiltTupleProjectionRejection::NotTuple)?;
                if arity != N {
                    return Err(ProcessBuiltTupleProjectionRejection::Arity {
                        expected: N,
                        observed: arity,
                    });
                }
                for (index, slot) in scratch.iter_mut().enumerate() {
                    if !term
                        .project_tuple_element_into(index, slot)
                        .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
                    {
                        return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
                    }
                }
                Ok(())
            })
            .map_err(ProcessBuiltTupleProjectionRejection::Source)??;
        *output_slots = scratch;
        Ok(())
    }

    /// Split a newly built pair into opaque publication handles.
    ///
    /// Both children remain bound to this process owner. A rejected shape
    /// leaves no caller publication slot changed.
    ///
    /// # Errors
    ///
    /// Returns a typed source, shape, arity, or projection rejection.
    pub fn split_built_pair(
        &mut self,
        built: ProcessBuiltTerm,
    ) -> Result<[ProcessBuiltTerm; 2], ProcessBuiltTupleProjectionRejection> {
        let mut words = [self.nil(); 2];
        self.unpack_built_tuple_into(built, &mut words)?;
        Ok(words.map(|word| ProcessBuiltTerm {
            cohort_outputs: None,
            word,
            _thread_bound: core::marker::PhantomData,
        }))
    }

    /// Unpack one newly built tuple into a dynamic unpublished root suffix.
    ///
    /// The caller must keep the output suffix private until this method
    /// succeeds. Shape and arity are validated before any slot changes. Once
    /// validated, every indexed child is guaranteed by the sealed tuple
    /// representation; a projection rejection is an invariant terminal, not
    /// an allocation retry.
    ///
    /// # Errors
    ///
    /// Returns a source, tuple-shape, arity, or child-projection rejection.
    pub fn unpack_built_tuple_into_slice(
        &mut self,
        built: ProcessBuiltTerm,
        output_slots: &mut [ExecutionWord],
    ) -> Result<(), ProcessBuiltTupleProjectionRejection> {
        if built.cohort_outputs.is_some() {
            return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
        }
        self.heap
            .region_set
            .with_owner_term_ref(built.word, |term| {
                let arity = term
                    .tuple_arity()
                    .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
                    .ok_or(ProcessBuiltTupleProjectionRejection::NotTuple)?;
                if arity != output_slots.len() {
                    return Err(ProcessBuiltTupleProjectionRejection::Arity {
                        expected: output_slots.len(),
                        observed: arity,
                    });
                }
                for (index, slot) in output_slots.iter_mut().enumerate() {
                    if !term
                        .project_tuple_element_into(index, slot)
                        .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
                    {
                        return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
                    }
                }
                Ok(())
            })
            .map_err(ProcessBuiltTupleProjectionRejection::Source)?
    }

    /// Read the sole heap's cumulative committed construction quantity.
    #[must_use]
    pub fn committed_allocation_words(&self) -> u64 {
        self.heap.committed_allocation_words()
    }

    /// Read the current young limit and occupied words for slot admission.
    ///
    /// This projection checks the original heap's published direct-word extent
    /// without opening cold records or projecting unrelated collection policy.
    ///
    /// # Panics
    ///
    /// Panics if the current heap's published physical header is malformed.
    #[doc(hidden)]
    #[must_use]
    pub fn young_allocation_pressure_base(&self) -> (usize, usize) {
        (self.heap.young_limit(), self.heap.young_len())
    }

    /// Snapshot heap-only scalar state without exposing its owner.
    ///
    /// # Panics
    /// Panics if the published B5 allocation header cannot be qualified.
    #[must_use]
    pub fn observation(&self) -> ProcessHeapObservation {
        self.heap.observation()
    }

    /// Replace the full-sweep threshold on this exact heap.
    pub fn set_max_minor_gcs(&mut self, value: u16) {
        self.heap.set_max_minor_gcs(value);
    }

    /// Replace the binary virtual-heap floor on this exact heap.
    ///
    /// Returns the prior process-owned floor.
    pub fn set_min_bin_vheap_size(&mut self, value: usize) -> usize {
        self.heap.set_min_bin_vheap_size(value)
    }

    /// Detach one mailbox payload and its optional live trace label together.
    ///
    /// The two-root form is one Fragment graph, so aliases and lease loci
    /// shared by the payload and label remain shared. The source heap and both
    /// source words remain valid after this read-only operation. The returned
    /// owner is move-only and carries no source heap or root authority.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, source-root, allocation, representation,
    /// structural, or Fragment publication rejection.
    pub fn detach_message_root_batch(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        live_label: Option<ExecutionWord>,
        io_reply_tag: &AtomIndex,
    ) -> Result<ProcessDetachedMessageRootBatch, RegionSetFragmentDetachRejection> {
        let commit = self.heap.region_set.detach_process_message_root_batch(
            lease,
            payload,
            live_label,
            io_reply_tag,
        )?;
        Ok(ProcessDetachedMessageRootBatch { commit })
    }

    /// Detach one exact process-owned value into immutable ownership.
    ///
    /// Canonical atom, small, and nil immediates become portable values. A
    /// compound source uses the RegionSet root-batch detach and complete
    /// immutable publication path. Neither branch exposes the source word,
    /// heap owner, Fragment coordinate, or a legacy term representation.
    ///
    /// # Errors
    ///
    /// Returns a typed source, projection, portable-immediate, Fragment,
    /// publication, or exact-cardinality failure. Every failure leaves the
    /// source heap and source value valid.
    pub fn detach_owned_term(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
    ) -> Result<OwnedTerm, ProcessOwnedTermDetachFailure> {
        let projection = self
            .heap
            .region_set
            .with_owner_term_ref(root, |term| {
                if let Some(value) = term.as_small() {
                    return Ok(ProcessOwnedTermProjection::Inline(
                        OwnedTerm::portable_small(value),
                    ));
                }
                if let Some(atom) = term.as_atom()? {
                    return Ok(ProcessOwnedTermProjection::Inline(Ok(
                        OwnedTerm::portable_atom(atom),
                    )));
                }
                if term.is_nil() {
                    return Ok(ProcessOwnedTermProjection::Inline(Ok(
                        OwnedTerm::portable_nil(),
                    )));
                }
                Ok(ProcessOwnedTermProjection::Compound)
            })
            .map_err(ProcessOwnedTermDetachFailure::Source)?
            .map_err(ProcessOwnedTermDetachFailure::Projection)?;
        match projection {
            ProcessOwnedTermProjection::Inline(owned) => {
                owned.map_err(ProcessOwnedTermDetachFailure::PortableImmediate)
            }
            ProcessOwnedTermProjection::Compound => {
                let detached = self
                    .heap
                    .region_set
                    .detach_fragment_root_batch(lease, &[root])
                    .map_err(ProcessOwnedTermDetachFailure::Fragment)?;
                let roots = detached
                    .fragment
                    .into_owned_roots()
                    .map_err(ProcessOwnedTermDetachFailure::Publication)?;
                let mut terms = roots.into_terms();
                let observed = terms.len();
                if observed != 1 {
                    return Err(ProcessOwnedTermDetachFailure::RootCardinality { observed });
                }
                terms
                    .next()
                    .ok_or(ProcessOwnedTermDetachFailure::RootCardinality { observed })
            }
        }
    }

    /// Detach one exact process-owned value into a move-only result.
    ///
    /// Classification, immediate minting, unique Fragment construction, and
    /// exact-one root selection remain below this process scope. No raw word,
    /// storage coordinate, or shared owner crosses the boundary.
    ///
    /// # Errors
    ///
    /// Returns a typed detach rejection if the lease, source, or immutable
    /// destination preparation cannot be admitted.
    pub fn detach_term(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
    ) -> Result<DetachedTerm, ProcessDetachedTermDetachFailure> {
        self.heap
            .region_set
            .detach_term(lease, root)
            .map_err(ProcessDetachedTermDetachFailure::Detach)
    }

    /// Detach one tuple child without exposing its execution word.
    ///
    /// Projection and immutable detachment remain inside this exact process
    /// scope. The caller receives only the move-only child owner; neither the
    /// intermediate word nor a pin can cross the authority boundary.
    ///
    /// # Errors
    ///
    /// Returns a typed projection, tuple-shape, or immutable-detach failure.
    /// Every failure leaves the tuple and its child rooted in the source
    /// process.
    pub fn detach_owned_tuple_element(
        &mut self,
        lease: &SchedulerTermLease,
        tuple: ExecutionWord,
        index: usize,
    ) -> Result<OwnedTerm, ProcessOwnedTupleElementDetachFailure> {
        let mut child = self.nil();
        if !self
            .project_tuple_element_into(tuple, index, &mut child)
            .map_err(ProcessOwnedTupleElementDetachFailure::Projection)?
        {
            return Err(ProcessOwnedTupleElementDetachFailure::NotTuple);
        }
        self.detach_owned_term(lease, child)
            .map_err(ProcessOwnedTupleElementDetachFailure::Detach)
    }

    /// Preadmit one exact ordered cohort for bounded immutable detachment.
    #[doc(hidden)]
    pub fn start_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<ProcessOwnedTermCohortDetachSession, ProcessOwnedTermCohortDetachFailure> {
        if roots.is_empty() {
            return Err(ProcessOwnedTermCohortDetachFailure::Empty);
        }
        let root_count = roots.len();
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(root_count)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        let mut compound_roots = Vec::new();
        compound_roots
            .try_reserve_exact(root_count)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        let outputs = OwnedTermCohort::reserve_exact_storage(root_count)
            .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)?;
        for (index, root) in roots.iter().copied().enumerate() {
            let projection = self
                .heap
                .region_set
                .with_owner_term_ref(root, |term| {
                    if let Some(value) = term.as_small() {
                        return OwnedTerm::portable_small(value)
                            .map(ProcessOwnedTermCohortProjection::Inline)
                            .map_err(|rejection| {
                                ProcessOwnedTermCohortDetachFailure::PortableImmediate {
                                    index,
                                    rejection,
                                }
                            });
                    }
                    if let Some(atom) = term.as_atom().map_err(|rejection| {
                        ProcessOwnedTermCohortDetachFailure::Projection { index, rejection }
                    })? {
                        return Ok(ProcessOwnedTermCohortProjection::Inline(
                            OwnedTerm::portable_atom(atom),
                        ));
                    }
                    if term.is_nil() {
                        return Ok(ProcessOwnedTermCohortProjection::Inline(
                            OwnedTerm::portable_nil(),
                        ));
                    }
                    Ok(ProcessOwnedTermCohortProjection::Compound)
                })
                .map_err(|rejection| ProcessOwnedTermCohortDetachFailure::Source {
                    index,
                    rejection,
                })??;
            if matches!(projection, ProcessOwnedTermCohortProjection::Compound) {
                compound_roots.push(root);
            }
            roles.push(projection);
        }
        let compound_count = compound_roots.len();
        let detach = if compound_roots.is_empty() {
            None
        } else {
            Some(
                self.heap
                    .region_set
                    .start_fragment_root_batch_detach(lease, compound_roots)
                    .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?,
            )
        };
        Ok(ProcessOwnedTermCohortDetachSession {
            roles,
            outputs,
            compound_count,
            detach,
        })
    }

    /// Advance at most one charged unit of a bounded cohort detach.
    #[doc(hidden)]
    pub fn advance_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
    ) -> Result<ProcessOwnedTermCohortDetachProgress, ProcessOwnedTermCohortDetachFailure> {
        let Some(detach) = &mut session.detach else {
            return Ok(ProcessOwnedTermCohortDetachProgress::Ready { work_charged: 0 });
        };
        self.heap
            .region_set
            .advance_fragment_root_batch_detach(lease, detach)
            .map(|progress| match progress {
                RegionSetFragmentDetachProgress::Pending { work_charged } => {
                    ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
                }
                RegionSetFragmentDetachProgress::NeedCapacity { work_charged, need } => {
                    ProcessOwnedTermCohortDetachProgress::NeedCapacity { work_charged, need }
                }
                RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                    placeholder_prepared,
                } => ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                    placeholder_prepared,
                },
                RegionSetFragmentDetachProgress::NeedEntryAllocation { work_charged } => {
                    ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation { work_charged }
                }
                RegionSetFragmentDetachProgress::Ready { work_charged } => {
                    ProcessOwnedTermCohortDetachProgress::Ready { work_charged }
                }
            })
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Reserve the unchanged lower capacity Need without advancing it.
    #[doc(hidden)]
    pub fn reserve_owned_term_cohort_detach_capacity(
        &mut self,
        session: &mut ProcessOwnedTermCohortDetachSession,
        need: RegionSetFragmentDetachCapacityNeed,
    ) -> Result<(), ProcessOwnedTermCohortDetachFailure> {
        let detach =
            session
                .detach
                .as_mut()
                .ok_or(ProcessOwnedTermCohortDetachFailure::Fragment(
                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                ))?;
        self.heap
            .region_set
            .try_reserve_fragment_root_batch_detach_capacity(detach, need)
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Add one nil placeholder for an unchanged resident semantic Need.
    #[doc(hidden)]
    pub fn prepare_owned_term_cohort_detach_semantic_root(
        &mut self,
        session: &mut ProcessOwnedTermCohortDetachSession,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), ProcessOwnedTermCohortDetachFailure> {
        let detach =
            session
                .detach
                .as_mut()
                .ok_or(ProcessOwnedTermCohortDetachFailure::Fragment(
                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                ))?;
        self.heap
            .region_set
            .prepare_fragment_root_batch_detach_semantic_root(detach, need)
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Fill and bind one already inventoried resident semantic placeholder.
    #[doc(hidden)]
    pub fn fulfill_owned_term_cohort_detach_semantic_root(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), ProcessOwnedTermCohortDetachFailure> {
        let detach =
            session
                .detach
                .as_mut()
                .ok_or(ProcessOwnedTermCohortDetachFailure::Fragment(
                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                ))?;
        self.heap
            .region_set
            .fulfill_fragment_root_batch_detach_semantic_root(lease, detach, need)
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Rebind every source-relative receipt after a complete collection.
    #[doc(hidden)]
    pub fn refresh_owned_term_cohort_detach_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
    ) -> Result<usize, ProcessOwnedTermCohortDetachFailure> {
        let Some(detach) = &mut session.detach else {
            return Ok(0);
        };
        self.heap
            .region_set
            .refresh_fragment_root_batch_detach_after_collection(lease, detach)
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)
    }

    /// Consume one ready lower transaction into its exact ordered cohort.
    #[doc(hidden)]
    pub fn finish_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: ProcessOwnedTermCohortDetachSession,
    ) -> Result<OwnedTermCohort, ProcessOwnedTermCohortDetachFailure> {
        let ProcessOwnedTermCohortDetachSession {
            roles,
            mut outputs,
            compound_count,
            detach,
        } = session;
        let mut compounds = match detach {
            None if compound_count == 0 => None,
            None => {
                return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                    expected: compound_count,
                    observed: 0,
                });
            }
            Some(detach) => {
                let detached = self
                    .heap
                    .region_set
                    .finish_fragment_root_batch_detach(lease, detach)
                    .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?;
                let group = detached
                    .fragment
                    .into_owned_roots()
                    .map_err(ProcessOwnedTermCohortDetachFailure::Publication)?;
                let observed = group.len();
                if observed != compound_count {
                    return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                        expected: compound_count,
                        observed,
                    });
                }
                Some(group.into_terms())
            }
        };
        for role in roles {
            outputs.push(match role {
                ProcessOwnedTermCohortProjection::Inline(owned) => owned,
                ProcessOwnedTermCohortProjection::Compound => compounds
                    .as_mut()
                    .and_then(Iterator::next)
                    .ok_or(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                        expected: compound_count,
                        observed: 0,
                    })?,
            });
        }
        if compounds
            .as_mut()
            .is_some_and(|terms| terms.next().is_some())
        {
            return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                expected: compound_count,
                observed: compound_count.saturating_add(1),
            });
        }
        OwnedTermCohort::from_preallocated(outputs)
            .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)
    }

    /// Detach one ordered process-owned cohort into immutable ownership.
    ///
    /// Inline atom, small, and nil roles remain portable. Every compound role
    /// is copied by one RegionSet root-batch detach and therefore retains one
    /// shared Fragment backing and cross-role aliases. Projection and exact
    /// output scratch are prepared before the compound detach begins. No
    /// source word, heap owner, or Fragment coordinate is exposed.
    ///
    /// # Errors
    ///
    /// Returns the exact empty, scratch, source, projection, portable,
    /// Fragment, publication, cardinality, or final-cohort rejection. Every
    /// failure leaves the source heap and every source value valid.
    pub fn detach_owned_term_cohort(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
    ) -> Result<OwnedTermCohort, ProcessOwnedTermCohortDetachFailure> {
        if roots.is_empty() {
            return Err(ProcessOwnedTermCohortDetachFailure::Empty);
        }
        let root_count = roots.len();
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(root_count)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        let mut compound_roots = Vec::new();
        compound_roots
            .try_reserve_exact(root_count)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        let mut outputs = OwnedTermCohort::reserve_exact_storage(root_count)
            .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)?;
        for (index, root) in roots.iter().copied().enumerate() {
            let projection = self
                .heap
                .region_set
                .with_owner_term_ref(root, |term| {
                    if let Some(value) = term.as_small() {
                        return OwnedTerm::portable_small(value)
                            .map(ProcessOwnedTermCohortProjection::Inline)
                            .map_err(|rejection| {
                                ProcessOwnedTermCohortDetachFailure::PortableImmediate {
                                    index,
                                    rejection,
                                }
                            });
                    }
                    if let Some(atom) = term.as_atom().map_err(|rejection| {
                        ProcessOwnedTermCohortDetachFailure::Projection { index, rejection }
                    })? {
                        return Ok(ProcessOwnedTermCohortProjection::Inline(
                            OwnedTerm::portable_atom(atom),
                        ));
                    }
                    if term.is_nil() {
                        return Ok(ProcessOwnedTermCohortProjection::Inline(
                            OwnedTerm::portable_nil(),
                        ));
                    }
                    Ok(ProcessOwnedTermCohortProjection::Compound)
                })
                .map_err(|rejection| ProcessOwnedTermCohortDetachFailure::Source {
                    index,
                    rejection,
                })??;
            if matches!(projection, ProcessOwnedTermCohortProjection::Compound) {
                compound_roots.push(root);
            }
            roles.push(projection);
        }
        let expected = compound_roots.len();
        let mut compounds = if compound_roots.is_empty() {
            None
        } else {
            let detached = self
                .heap
                .region_set
                .detach_fragment_root_batch(lease, &compound_roots)
                .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?;
            let group = detached
                .fragment
                .into_owned_roots()
                .map_err(ProcessOwnedTermCohortDetachFailure::Publication)?;
            let observed = group.len();
            if observed != expected {
                return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                    expected,
                    observed,
                });
            }
            Some(group.into_terms())
        };
        for role in roles {
            let owned = match role {
                ProcessOwnedTermCohortProjection::Inline(owned) => owned,
                ProcessOwnedTermCohortProjection::Compound => compounds
                    .as_mut()
                    .and_then(Iterator::next)
                    .ok_or(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                        expected,
                        observed: 0,
                    })?,
            };
            outputs.push(owned);
        }
        if compounds
            .as_mut()
            .is_some_and(|terms| terms.next().is_some())
        {
            return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                expected,
                observed: expected.saturating_add(1),
            });
        }
        OwnedTermCohort::from_preallocated(outputs)
            .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)
    }

    /// Detach ordered source roles once into preallocated destination cohorts.
    /// Earlier destinations clone their immutable owners; the final destination
    /// consumes its selected original roles.
    ///
    /// Each destination arity selects the prefix `roots[..arity]`. This makes
    /// `[reason, trace_label]` serve reason-only and reason-plus-trace exit
    /// destinations without a second source detach. Repeated roots remain
    /// distinct semantic roles. Destination order is caller-defined and is
    /// preserved by [`OwnedTermFanout::into_cohorts`].
    ///
    /// Every destination vector and the outer fanout vector are reserved
    /// before the source cohort detaches. Any error leaves every source word
    /// valid and publishes no destination carrier.
    ///
    /// # Panics
    ///
    /// Panics if internal destination storage contradicts the admitted
    /// nonempty destination census.
    ///
    /// # Errors
    ///
    /// Returns an empty-source, empty-destination, arity, scratch, source
    /// detach, or cohort validation failure.
    pub fn detach_owned_term_fanout(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        destination_arities: &[core::num::NonZeroUsize],
    ) -> Result<OwnedTermFanout, ProcessOwnedTermFanoutDetachFailure> {
        if roots.is_empty() {
            return Err(ProcessOwnedTermFanoutDetachFailure::EmptySources);
        }
        if destination_arities.is_empty() {
            return Err(ProcessOwnedTermFanoutDetachFailure::EmptyDestinations);
        }

        let mut destinations = Vec::new();
        destinations
            .try_reserve_exact(destination_arities.len())
            .map_err(|_| ProcessOwnedTermFanoutDetachFailure::Scratch)?;
        if destinations.capacity() != destination_arities.len() {
            return Err(ProcessOwnedTermFanoutDetachFailure::Scratch);
        }
        for (destination, arity) in destination_arities.iter().copied().enumerate() {
            let requested = arity.get();
            if requested > roots.len() {
                return Err(ProcessOwnedTermFanoutDetachFailure::DestinationArity {
                    destination,
                    requested,
                    available: roots.len(),
                });
            }
            let storage =
                OwnedTermCohort::reserve_exact_storage(requested).map_err(|rejection| {
                    ProcessOwnedTermFanoutDetachFailure::Cohort {
                        destination,
                        rejection,
                    }
                })?;
            destinations.push(storage);
        }

        let mut cohorts = Vec::new();
        cohorts
            .try_reserve_exact(destination_arities.len())
            .map_err(|_| ProcessOwnedTermFanoutDetachFailure::Scratch)?;
        if cohorts.capacity() != destination_arities.len() {
            return Err(ProcessOwnedTermFanoutDetachFailure::Scratch);
        }

        let source = self
            .detach_owned_term_cohort(lease, roots)
            .map_err(ProcessOwnedTermFanoutDetachFailure::Detach)?
            .into_exact_terms();
        let seal = |destination, storage| {
            OwnedTermCohort::from_preallocated(storage).map_err(|rejection| {
                ProcessOwnedTermFanoutDetachFailure::Cohort {
                    destination,
                    rejection,
                }
            })
        };
        let mut destinations = destination_arities
            .iter()
            .copied()
            .zip(destinations)
            .enumerate();
        let (last_destination, (last_arity, mut last_storage)) = destinations
            .next_back()
            .expect("nonempty destination census was admitted");
        for (destination, (arity, mut storage)) in destinations {
            storage.extend(source[..arity.get()].iter().cloned());
            cohorts.push(seal(destination, storage)?);
        }
        // Keep any unused suffix until the operation retires its source roles.
        let mut source = source.into_iter();
        last_storage.extend(source.by_ref().take(last_arity.get()));
        cohorts.push(seal(last_destination, last_storage)?);
        debug_assert_eq!(cohorts.len(), destination_arities.len());
        Ok(OwnedTermFanout {
            cohorts: cohorts.into_boxed_slice(),
        })
    }

    /// Prepare one complete stopped root inventory for atomic Fragment import.
    ///
    /// Preparation consumes no Fragment. The caller retains its staged source
    /// until this method has validated the exact owner-bound inventory and
    /// reserved all root-value scratch. The returned move-only installer is
    /// the sole ProcessHeap path to the RegionSet batch-import kernel.
    ///
    /// # Errors
    ///
    /// Returns a term-domain, inventory, or scratch-allocation failure before
    /// any staged Fragment source is consumed.
    pub fn prepare_fragment_root_install<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionFragmentInstaller<'heap, 'roots>,
        ProcessRegionFragmentInstallPreparationFailure<InventoryError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionFragmentInstallPreparationFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionFragmentInstallPreparationFailure::Inventory)?;
        drop(admission);

        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionFragmentInstallPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionFragmentInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }
        Ok(ProcessRegionFragmentInstaller {
            heap: self.heap,
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one complete-root active-writable append transaction.
    ///
    /// Root admission and exact scratch allocation finish before this method
    /// consumes `tail`. A preparation failure therefore leaves the caller's
    /// move-only payload available for an unchanged-IP retry.
    #[doc(hidden)]
    pub fn prepare_active_writable_append<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        source_root_ordinal: usize,
        tail: &mut Option<OwnedBitstringBytes>,
        mode: RegionSetWritableAppendMode,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionWritableAppendInstaller<'heap, 'roots>,
        ProcessRegionWritableAppendPreparationFailure<InventoryError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionWritableAppendPreparationFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionWritableAppendPreparationFailure::Inventory)?;
        drop(admission);
        if source_root_ordinal >= roots.len() {
            return Err(ProcessRegionWritableAppendPreparationFailure::SourceOrdinal);
        }
        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionWritableAppendPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionWritableAppendPreparationFailure::RootScratchAllocationFailure,
            );
        }
        let tail = tail
            .take()
            .ok_or(ProcessRegionWritableAppendPreparationFailure::MissingPayload)?;
        Ok(ProcessRegionWritableAppendInstaller {
            heap: self.heap,
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            source_root_ordinal,
            tail,
            mode,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Try a nonmoving append using one exact lexical source pin.
    /// A miss retains the payload for the canonical complete inventory.
    ///
    /// # Errors
    ///
    /// Returns a qualification, allocation or append rejection with the
    /// original payload retained for restoration.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact append payload"
    )]
    pub fn try_active_writable_append(
        &mut self,
        lease: &SchedulerTermLease,
        pin: RegionSetPinnedTerm,
        tail: OwnedBitstringBytes,
        mode: RegionSetWritableAppendMode,
    ) -> Result<
        Result<ProcessRegionWritableAppendCommit, OwnedBitstringBytes>,
        ProcessRegionWritableAppendFailure,
    > {
        let reject = |tail, rejection| ProcessRegionWritableAppendFailure { tail, rejection };
        let identity = match self.heap.region_set.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(error) => {
                return Err(reject(
                    tail,
                    dreamvm_term::RegionSetWritableAppendRejection::Build(
                        RegionSetTermBuildRejection::TermDomain(error),
                    ),
                ));
            }
        };
        let roots = match self.heap.region_set.combine_complete_roots_and_pin(
            &identity,
            0,
            core::iter::empty(),
            pin,
        ) {
            Ok(roots) => roots,
            Err(error) => {
                return Err(reject(
                    tail,
                    dreamvm_term::RegionSetWritableAppendRejection::Build(match error {
                        RegionSetPinnedTermBatchRejection::Allocation => {
                            RegionSetTermBuildRejection::Allocation
                        }
                        _ => RegionSetTermBuildRejection::OwnerStorageInvariant,
                    }),
                ));
            }
        };
        let base = self.heap.region_set_binary_vheap_base();
        let commit = match self
            .heap
            .region_set
            .try_install_nonmoving_active_writable_append(lease, roots, 0, tail, mode, base)
        {
            Ok(Ok(commit)) => commit,
            Ok(Err((_roots, tail))) => return Ok(Err(tail)),
            Err(failure) => return Err(reject(failure.tail, failure.rejection)),
        };
        assert!(commit.rewritten_existing_roots.is_none());
        self.heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(Ok(ProcessRegionWritableAppendCommit {
            built_result: ProcessBuiltTerm {
                cohort_outputs: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            copied_bits: commit.copied_bits,
            retirement_incident: commit.retirement_incident,
        }))
    }

    /// Prepare writable append from one already sealed complete rootset.
    ///
    /// The scheduler's typed root inventory uses this object-safe forwarding
    /// seam. The RegionSet transaction independently validates every root
    /// before publication, while this layer preserves the exact mutable slots
    /// for the eventual infallible rewrite.
    #[doc(hidden)]
    pub fn prepare_active_writable_append_from_roots<'heap, 'roots>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        source_root_ordinal: usize,
        tail: &mut Option<OwnedBitstringBytes>,
        mode: RegionSetWritableAppendMode,
        roots: Rootset<'roots>,
    ) -> Result<
        ProcessRegionWritableAppendInstaller<'heap, 'roots>,
        ProcessRegionWritableAppendPreparationFailure<core::convert::Infallible>,
    > {
        self.heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionWritableAppendPreparationFailure::TermDomain)?;
        if source_root_ordinal >= roots.len() {
            return Err(ProcessRegionWritableAppendPreparationFailure::SourceOrdinal);
        }
        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionWritableAppendPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionWritableAppendPreparationFailure::RootScratchAllocationFailure,
            );
        }
        let tail = tail
            .take()
            .ok_or(ProcessRegionWritableAppendPreparationFailure::MissingPayload)?;
        Ok(ProcessRegionWritableAppendInstaller {
            heap: self.heap,
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            source_root_ordinal,
            tail,
            mode,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Fill one already-committed unpublished active-writable suffix.
    ///
    /// Phase one has already installed and rooted `writer`. The process stays
    /// stopped across this allocation-free finish, so success may be followed
    /// directly by destination publication and any rejection is an internal
    /// transaction invariant rather than a retryable BEAM effect.
    #[doc(hidden)]
    pub fn finish_active_writable_tail(
        &mut self,
        writer: ExecutionWord,
        tail_start: u64,
        tail: OwnedBitstringBytes,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.heap
            .region_set
            .finish_active_writable_tail(writer, tail_start, tail)
    }

    /// Retire one exact-capacity temporary writer before ordinary publication.
    #[doc(hidden)]
    pub fn finalize_fresh_writable_binary(
        &mut self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        self.heap.region_set.finalize_fresh_writable_binary(writer)
    }

    /// Prepare the complete destination inventory for one direct term build.
    ///
    /// The returned move-only transaction owns exact root scratch but no
    /// result word. Its later branded builder callback may link new nodes to
    /// admitted resident values, and its sole terminal installs into one
    /// caller-owned unpublished holder slot.
    ///
    /// # Errors
    ///
    /// Returns a typed preparation failure for semantic-plan qualification,
    /// root inventory construction, root validation, or exact scratch
    /// allocation before heap mutation.
    pub fn prepare_term_build<'heap, 'roots, InventoryError, ResolveError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        root_map: TermBuildRootMap,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionTermBuildPreparationFailure::TermDomain)?;
        let prepared = plan
            .prepare_same_vm_process_term_build(resolve_atom, root_map)
            .map_err(ProcessRegionTermBuildPreparationFailure::Plan)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots =
            build(&mut admission).map_err(ProcessRegionTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let mut root_words = Vec::new();
        root_words
            .try_reserve_exact(roots.len())
            .map_err(|_| ProcessRegionTermBuildPreparationFailure::RootScratchAllocationFailure)?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(ProcessRegionTermBuildPreparationFailure::RootScratchAllocationFailure);
        }
        Ok(ProcessRegionTermBuilder {
            heap: self.heap,
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Charge the physical work of a stopped selected build before admission.
    ///
    /// # Errors
    ///
    /// Rejects an unavailable owner or malformed retained descriptor metadata.
    #[doc(hidden)]
    pub fn charge_term_build_attempt(
        &self,
        lease: &SchedulerTermLease,
        complete_root_count: usize,
        plan: &PreparedTermBuildPlan,
        charge: impl FnMut(usize),
    ) -> Result<(), RegionSetTermBuildRejection> {
        self.heap
            .region_set
            .charge_term_build_attempt(lease, complete_root_count, plan, charge)
    }

    /// Charge a bounded local tuple/cons attempt before its nonmoving installer.
    ///
    /// Ineligible plans return `false` without charging and retain the ordinary
    /// complete moving precharge requirement.
    ///
    /// # Errors
    /// Returns an exact owner-lease or sealed-plan rejection before mutation.
    #[doc(hidden)]
    pub fn charge_bounded_term_tail_attempt(
        &self,
        lease: &SchedulerTermLease,
        pin_count: usize,
        plan: &PreparedTermBuildPlan,
        charge: impl FnMut(usize),
    ) -> Result<bool, RegionSetTermBuildRejection> {
        self.heap
            .region_set
            .charge_bounded_term_tail_attempt(lease, pin_count, plan, charge)
    }

    /// Charge a retained tail miss before admitting its complete moving roots.
    ///
    /// The pending plan and local cohort remain borrowed and unchanged.
    ///
    /// # Errors
    /// Rejects stale publication, root-count overflow or malformed source
    /// payloads before inventory admission or owner withdrawal.
    #[doc(hidden)]
    pub fn charge_pending_term_tail_build_attempt(
        &self,
        lease: &SchedulerTermLease,
        complete_root_count: usize,
        pending: &PreparedProcessRegionTermTailBuild,
        charge: impl FnMut(usize),
    ) -> Result<(), RegionSetTermBuildRejection> {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        if !identity.same_publication(&pending.identity) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let root_count = complete_root_count
            .checked_add(pending.local_roots.len())
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        self.heap.region_set.charge_prepared_term_build_attempt(
            lease,
            root_count,
            &pending.plan,
            charge,
        )
    }

    /// Try a rootless PID before enumerating complete moving roots.
    ///
    /// # Errors
    /// Rejects an ineligible plan, unavailable owner, or invalid PID source.
    #[doc(hidden)]
    pub fn try_rootless_pid_build<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
    ) -> Result<
        ProcessRegionRootlessPidBuildAttempt,
        ProcessRegionRootlessPidBuildFailure<core::convert::Infallible, ResolveError>,
    > {
        use ProcessRegionTermBuildPreparationFailure as Failure;
        if !plan.is_rootless_pid_build() {
            return Err(ProcessRegionRootlessPidBuildFailure::Build(
                RegionSetTermBuildRejection::InvalidBuiltTerm,
            ));
        }
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(Failure::TermDomain)?;
        let prepared = plan
            .prepare_same_vm_process_term_build_with_transient_pins(resolve_atom, 0, 0)
            .map_err(Failure::Plan)?;
        let base = self.heap.region_set_binary_vheap_base();
        match self
            .heap
            .region_set
            .try_install_prepared_rootless_pid_build(lease, prepared, base)
        {
            Ok(Ok(commit)) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                debug_assert_eq!(
                    commit.replacement_young_binary_words,
                    base.young_binary_words
                );
                debug_assert_eq!(commit.replacement_old_binary_words, base.old_binary_words);
                self.heap.account_constructed_words(commit.allocation_words);
                self.heap.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(ProcessRegionRootlessPidBuildAttempt::Appended(
                    ProcessBuiltTerm {
                        cohort_outputs: None,
                        word: commit.exported_root,
                        _thread_bound: core::marker::PhantomData,
                    },
                ))
            }
            Ok(Err(plan)) => Ok(ProcessRegionRootlessPidBuildAttempt::NeedsInventory(
                PreparedProcessRegionRootlessPidBuild { identity, plan },
            )),
            Err((_plan, rejection)) => Err(ProcessRegionRootlessPidBuildFailure::Build(rejection)),
        }
    }

    /// Admit complete roots for an unchanged rootless PID capacity miss.
    ///
    /// # Errors
    /// Rejects stale source publication or inventory and scratch refusal.
    #[doc(hidden)]
    pub fn prepare_rootless_pid_build_with_inventory<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        pending: PreparedProcessRegionRootlessPidBuild,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        ProcessRegionRootlessPidBuildFailure<InventoryError, core::convert::Infallible>,
    > {
        use ProcessRegionTermBuildPreparationFailure as Failure;
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(Failure::TermDomain)?;
        if !identity.same_publication(&pending.identity) {
            return Err(ProcessRegionRootlessPidBuildFailure::Build(
                RegionSetTermBuildRejection::InvalidBuiltTerm,
            ));
        }
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity: identity.clone(),
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission).map_err(Failure::Inventory)?;
        drop(admission);
        let root_words = self
            .heap
            .region_set
            .combine_complete_roots_and_pins(
                &identity,
                roots.len(),
                roots.iter().copied(),
                Vec::new(),
            )
            .map_err(Failure::Pins)?;
        Ok(ProcessRegionTermBuilder {
            heap: self.heap,
            lease,
            roots,
            root_words,
            prepared: pending.plan,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Append one ordinary cons without a portable plan or transient pins.
    /// # Errors
    /// Source, preparation and publication failures precede mutation.
    #[doc(hidden)]
    pub fn try_rooted_cons_build<E>(
        &mut self,
        lease: &SchedulerTermLease,
        prepare: impl FnOnce(
            &mut dreamvm_term::RegionSetConsBuildLoan<'_>,
        ) -> Result<[ExecutionWord; 2], E>,
    ) -> Result<Result<Option<ProcessBuiltTerm>, E>, RegionSetTermBuildRejection> {
        let base = self.heap.region_set_binary_vheap_base();
        let commit = match self
            .heap
            .region_set
            .try_rooted_cons_build(lease, base, prepare)?
        {
            Ok(Some(commit)) => commit,
            Ok(None) => return Ok(Ok(None)),
            Err(error) => return Ok(Err(error)),
        };
        self.heap.account_constructed_words(commit.allocation_words);
        self.heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(Ok(Some(ProcessBuiltTerm {
            cohort_outputs: None,
            word: commit.exported_root,
            _thread_bound: core::marker::PhantomData,
        })))
    }

    /// Copy an original stopped peer's complete lexical graph cohort without
    /// intermediate Fragment backing or collection of either owner.
    /// The receiver must root the returned cohort before its body loan ends.
    /// # Errors
    /// Returns domain, source graph, allocation or vacant-tail refusal.
    #[doc(hidden)]
    pub fn with_prepared_resident_graph_copy<R>(
        &mut self,
        source: &ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        callback: impl for<'loan> FnOnce(Option<ProcessGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        let base = self.heap.region_set_binary_vheap_base();
        let ProcessHeap {
            region_set,
            committed_allocation_words,
            binary_vheap_policy,
            ..
        } = self.heap;
        region_set.with_prepared_resident_graph_copy(
            &source.heap.region_set,
            lease,
            roots,
            base,
            |loan| {
                callback(loan.map(|term| ProcessGraphCopyCommitLoan {
                    term,
                    committed_allocation_words,
                    binary_vheap_policy,
                }))
            },
        )
    }

    /// Publish one original tuple using its single lexical field buffer.
    /// # Errors
    /// Qualification, preparation and capacity checks precede mutation.
    #[doc(hidden)]
    pub fn try_rooted_tuple_build<E>(
        &mut self,
        lease: &SchedulerTermLease,
        prepare: impl FnOnce(&mut dreamvm_term::RegionSetTupleBuildLoan<'_>) -> Result<(), E>,
    ) -> Result<Result<Option<ProcessBuiltTerm>, E>, RegionSetTermBuildRejection> {
        let base = self.heap.region_set_binary_vheap_base();
        let commit = match self
            .heap
            .region_set
            .try_rooted_tuple_build(lease, base, prepare)?
        {
            Ok(Some(commit)) => commit,
            Ok(None) => return Ok(Ok(None)),
            Err(error) => return Ok(Err(error)),
        };
        self.heap.account_constructed_words(commit.allocation_words);
        self.heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(Ok(Some(ProcessBuiltTerm {
            cohort_outputs: None,
            word: commit.exported_root,
            _thread_bound: core::marker::PhantomData,
        })))
    }

    /// Try a bounded rooted-cons plan before enumerating complete roots.
    ///
    /// Sources stay in the caller's selected slab. Transient pins validate the
    /// exact publication; only vacant nonmoving capacity can commit here.
    /// `NeedsGrowth` is consumed immediately through the complete-root sibling.
    ///
    /// # Errors
    ///
    /// Every typed rejection precedes direct-word or owner publication.
    #[doc(hidden)]
    pub fn try_bounded_cons_build<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
    ) -> Result<ProcessRegionConsBuildAttempt, ProcessRegionConsBuildFailure<ResolveError>> {
        use ProcessRegionConsBuildFailure::{Build, Preparation};
        use ProcessRegionTermBuildPreparationFailure as Failure;
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(|error| Preparation(Failure::TermDomain(error)))?;
        let pin_count = pins.len();
        let prepared = plan
            .prepare_same_vm_process_term_build_with_transient_pins(resolve_atom, 0, pin_count)
            .map_err(|error| Preparation(Failure::Plan(error)))?;
        let local_roots = self
            .heap
            .region_set
            .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), pins)
            .map_err(|error| Preparation(Failure::Pins(error)))?;
        let base = self.heap.region_set_binary_vheap_base();
        match self
            .heap
            .region_set
            .try_install_prepared_cons_build(lease, &local_roots, &prepared, base)
            .map_err(Build)?
        {
            Some(commit) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                self.heap.account_constructed_words(commit.allocation_words);
                self.heap.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(ProcessRegionConsBuildAttempt::Appended(ProcessBuiltTerm {
                    cohort_outputs: None,
                    word: commit.exported_root,
                    _thread_bound: core::marker::PhantomData,
                }))
            }
            None => Ok(ProcessRegionConsBuildAttempt::NeedsGrowth(
                PreparedProcessRegionConsBuild {
                    identity,
                    local_roots,
                    plan: prepared,
                },
            )),
        }
    }

    /// Precharge the complete conservative moving-growth attempt.
    ///
    /// The receipt remains borrowed and the owner remains installed. Fixed
    /// extents are charged before the cold metadata scan; deep payload extents
    /// are charged before any copying, even when later admission refuses.
    ///
    /// # Errors
    ///
    /// Rejects stale receipts, unavailable sources, or impossible growth.
    #[doc(hidden)]
    pub fn charge_bounded_cons_growth_attempt(
        &self,
        lease: &SchedulerTermLease,
        pending: &PreparedProcessRegionConsBuild,
        complete_root_count: usize,
        charge: impl FnMut(usize),
    ) -> Result<(), RegionSetTermBuildRejection> {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        if !identity.same_publication(&pending.identity) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        self.heap.region_set.charge_prepared_cons_growth_attempt(
            lease,
            complete_root_count.saturating_add(pending.local_roots.len()),
            &pending.plan,
            charge,
        )
    }

    /// Consume a cons growth receipt under the complete selected root authority.
    ///
    /// The source stamp, all scratch, and ordinal arithmetic precede growth.
    /// Its single replacement rewrites complete roots and bounded transient
    /// inputs together. Only the complete prefix is published back to holders;
    /// postcollection semantic refresh finishes before the opaque result leaves.
    /// The returned extent is diagnostic; scheduler work is precharged by
    /// `charge_bounded_cons_growth_attempt` before admission or copying.
    ///
    /// # Errors
    ///
    /// Every rejection conserves the original owner and caller root slots.
    #[doc(hidden)]
    pub fn grow_bounded_cons_build<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        mut pending: PreparedProcessRegionConsBuild,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<(ProcessBuiltTerm, usize, bool), ProcessRegionConsGrowthFailure<InventoryError>>
    {
        use ProcessRegionConsGrowthFailure::{Allocation, Build, Inventory};
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(|error| Build(RegionSetTermBuildRejection::TermDomain(error)))?;
        if !identity.same_publication(&pending.identity) {
            return Err(Build(RegionSetTermBuildRejection::InvalidBuiltTerm));
        }
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let (mut roots, refresh) = build(&mut admission).map_err(Inventory)?;
        drop(admission);
        let complete_count = roots.len();
        let combined_count = complete_count
            .checked_add(pending.local_roots.len())
            .ok_or(Allocation)?;
        let mut words = Vec::new();
        words
            .try_reserve_exact(combined_count)
            .map_err(|_| Allocation)?;
        words.extend(roots.iter().copied());
        words.extend(pending.local_roots.iter().copied());
        pending
            .plan
            .prepend_existing_root_prefix(complete_count)
            .map_err(Build)?;
        let base = self.heap.region_set_binary_vheap_base();
        let (commit, work) = self
            .heap
            .region_set
            .install_prepared_cons_build_growing(
                lease,
                words.into_boxed_slice(),
                &pending.plan,
                base,
            )
            .map_err(Build)?;
        let rewritten = commit
            .rewritten_existing_roots
            .as_ref()
            .expect("cons growth returns its complete rewritten root prefix");
        roots.publish_rewritten(&self.heap.region_set, lease, &rewritten[..complete_count]);
        refresh.run(
            &self.heap.region_set,
            lease,
            capability,
            &rewritten[..complete_count],
        );
        self.heap.account_constructed_words(commit.allocation_words);
        self.heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok((
            ProcessBuiltTerm {
                cohort_outputs: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            work,
            commit.retirement_incident,
        ))
    }
    /// Try the existing nonmoving result writer before complete-root admission.
    ///
    /// # Errors
    /// Qualification and preparation reject before mutation; a prepared refusal
    /// retains its exact source-publication receipt and local input cohort.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the prepared source cohort"
    )]
    pub fn try_term_tail_build<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
        mut resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
    ) -> Result<ProcessRegionTermTailBuildAttempt, ProcessRegionTermTailBuildFailure<ResolveError>>
    {
        use ProcessRegionTermBuildPreparationFailure as Failure;
        let identity = match self.heap.region_set.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(error) => {
                return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                    plan,
                    failure: Failure::TermDomain(error),
                });
            }
        };
        if pins.is_empty() {
            match plan.prepare_rootless_scalar(|atom| resolve_atom.resolve(atom)) {
                Ok(Some(word)) => {
                    // Atom resolution can close the domain through its callback.
                    // Match the ordinary installer's post-resolution admission.
                    if let Err(error) = self.heap.region_set.validate_term_publication(lease) {
                        return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                            plan,
                            failure: Failure::TermDomain(error),
                        });
                    }
                    return Ok(ProcessRegionTermTailBuildAttempt::Appended(
                        ProcessBuiltTerm {
                            cohort_outputs: None,
                            word,
                            _thread_bound: core::marker::PhantomData,
                        },
                    ));
                }
                Ok(None) => {}
                Err(error) => {
                    return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                        plan,
                        failure: Failure::Plan(error),
                    });
                }
            }
        }
        let pin_count = pins.len();
        let local_roots = match self
            .heap
            .region_set
            .combine_complete_roots_and_pins_retained(&identity, 0, core::iter::empty(), pins)
        {
            Ok(roots) => roots,
            Err(error) => {
                return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                    plan,
                    failure: Failure::Pins(error),
                });
            }
        };
        let plan = match plan.prepare_same_vm_process_term_build_with_transient_pins_recovering(
            resolve_atom,
            0,
            pin_count,
        ) {
            Ok(plan) => plan,
            Err((plan, error)) => {
                return Err(ProcessRegionTermTailBuildFailure::Unprepared {
                    plan,
                    failure: Failure::Plan(error),
                });
            }
        };
        let base = self.heap.region_set_binary_vheap_base();
        match self.heap.region_set.try_install_prepared_term_tail_build(
            lease,
            &local_roots,
            plan,
            base,
        ) {
            Ok(Ok(commit)) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                self.heap.account_constructed_words(commit.allocation_words);
                self.heap.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(ProcessRegionTermTailBuildAttempt::Appended(
                    ProcessBuiltTerm {
                        cohort_outputs: commit.cohort_outputs,
                        word: commit.exported_root,
                        _thread_bound: core::marker::PhantomData,
                    },
                ))
            }
            Ok(Err(plan)) => Ok(ProcessRegionTermTailBuildAttempt::NeedsInventory(
                PreparedProcessRegionTermTailBuild {
                    identity,
                    local_roots,
                    plan,
                },
            )),
            Err((plan, rejection)) => Err(ProcessRegionTermTailBuildFailure::Refused {
                pending: PreparedProcessRegionTermTailBuild {
                    identity,
                    local_roots,
                    plan,
                },
                rejection,
            }),
        }
    }

    /// Rebind a tail miss under complete roots using the original prepared plan.
    ///
    /// # Errors
    /// Stale publication, inventory, scratch and ordinal refusal retain the
    /// original pending receipt without changing any resident holder.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the prepared source cohort"
    )]
    pub fn prepare_term_tail_build_with_inventory<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        mut pending: PreparedProcessRegionTermTailBuild,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        (
            PreparedProcessRegionTermTailBuild,
            ProcessRegionTermTailInventoryFailure<InventoryError>,
        ),
    > {
        use ProcessRegionTermBuildPreparationFailure as Failure;
        let preparation = (|| {
            let identity = self
                .heap
                .region_set
                .root_scan_identity(lease)
                .map_err(Failure::TermDomain)?;
            if !identity.same_publication(&pending.identity) {
                return Err(ProcessRegionTermTailInventoryFailure::Build(
                    RegionSetTermBuildRejection::InvalidBuiltTerm,
                ));
            }
            let mut admission = ProcessRegionRootAdmission {
                view: self.heap.region_set.root_admission_view(),
                identity,
                _thread_bound: core::marker::PhantomData,
            };
            let roots = build(&mut admission).map_err(Failure::Inventory)?;
            drop(admission);
            let count = roots
                .len()
                .checked_add(pending.local_roots.len())
                .ok_or(Failure::RootScratchAllocationFailure)?;
            let mut words = Vec::new();
            words
                .try_reserve_exact(count)
                .map_err(|_| Failure::RootScratchAllocationFailure)?;
            words.extend(roots.iter().copied());
            words.extend(pending.local_roots.iter().copied());
            pending
                .plan
                .prepend_existing_root_prefix(roots.len())
                .map_err(ProcessRegionTermTailInventoryFailure::Build)?;
            Ok((roots, words.into_boxed_slice()))
        })();
        match preparation {
            Ok((roots, root_words)) => Ok(ProcessRegionTermBuilder {
                heap: self.heap,
                lease,
                roots,
                root_words,
                prepared: pending.plan,
                _thread_bound: core::marker::PhantomData,
            }),
            Err(failure) => Err((pending, failure)),
        }
    }

    /// Prepare one direct term build over transaction-local resident pins.
    ///
    /// The complete process root inventory remains the published prefix. Pins
    /// are requalified and appended only to private replacement scratch, then
    /// discarded after the result graph has linked their rewritten values.
    ///
    /// # Errors
    ///
    /// Returns a typed domain, inventory, pin, semantic-plan, or exact
    /// scratch-allocation rejection before heap mutation.
    pub fn prepare_term_build_with_pins<'heap, 'roots, InventoryError, ResolveError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionTermBuildPreparationFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity: identity.clone(),
            _thread_bound: core::marker::PhantomData,
        };
        let roots =
            build(&mut admission).map_err(ProcessRegionTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let complete_root_count = roots.len();
        let pin_count = pins.len();
        let prepared = plan
            .prepare_same_vm_process_term_build_with_transient_pins(
                resolve_atom,
                complete_root_count,
                pin_count,
            )
            .map_err(ProcessRegionTermBuildPreparationFailure::Plan)?;
        let root_words = self
            .heap
            .region_set
            .combine_complete_roots_and_pins(
                &identity,
                complete_root_count,
                roots.iter().copied(),
                pins,
            )
            .map_err(ProcessRegionTermBuildPreparationFailure::Pins)?;
        Ok(ProcessRegionTermBuilder {
            heap: self.heap,
            lease,
            roots,
            root_words,
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one rootless build while preserving its portable plan when the
    /// complete process inventory refuses admission.
    ///
    /// This is the retry boundary for callback-complete selected native
    /// terminals. The plan is returned only for the inventory refusal that is
    /// safe to retry. Exact-domain, plan-resolution, scratch, pin, and later
    /// build failures remain terminal and retire the plan normally.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "inventory refusal preserves the exact move-only plan without allocating"
    )]
    pub fn prepare_rootless_term_build_recovering_inventory<
        'heap,
        'roots,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionTermBuilder<'heap, 'roots>,
        ProcessRegionRootlessTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionRootlessTermBuildPreparationFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity: identity.clone(),
            _thread_bound: core::marker::PhantomData,
        };
        let roots = match build(&mut admission) {
            Ok(roots) => roots,
            Err(rejection) => {
                return Err(
                    ProcessRegionRootlessTermBuildPreparationFailure::Inventory { rejection, plan },
                );
            }
        };
        drop(admission);

        let complete_root_count = roots.len();
        let prepared = plan
            .prepare_same_vm_process_term_build_with_transient_pins(
                resolve_atom,
                complete_root_count,
                0,
            )
            .map_err(ProcessRegionRootlessTermBuildPreparationFailure::Plan)?;
        let root_words = self
            .heap
            .region_set
            .combine_complete_roots_and_pins(
                &identity,
                complete_root_count,
                roots.iter().copied(),
                Vec::new(),
            )
            .map_err(ProcessRegionRootlessTermBuildPreparationFailure::Roots)?;
        Ok(ProcessRegionTermBuilder {
            heap: self.heap,
            lease,
            roots,
            root_words,
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one fused activated-literal import and enclosing term build.
    ///
    /// Zero, one, or two ordered literal roles become the builder's exact
    /// local root cohort. Literal qualification, atom resolution, complete
    /// root inventory construction, validation, and scratch allocation all
    /// finish before the returned installer may enter RegionSet mutation.
    /// No imported role is exposed as a resident holder.
    ///
    /// # Errors
    ///
    /// Returns a typed domain, literal/build preparation, inventory, or exact
    /// root-scratch rejection before destination mutation.
    pub fn prepare_same_vm_module_literal_term_build<
        'heap,
        'roots,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        imported: PreparedModuleLiteralValueBatch,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionModuleLiteralTermBuildInstaller<'heap, 'roots>,
        ProcessRegionModuleLiteralTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::TermDomain)?;
        let prepared = plan
            .prepare_same_vm_module_literal_term_build(imported, resolve_atom)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::Build)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionModuleLiteralTermBuildPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionModuleLiteralTermBuildPreparationFailure::RootScratchAllocationFailure,
            );
        }
        Ok(ProcessRegionModuleLiteralTermBuildInstaller {
            heap: self.heap,
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Try a qualified shallow record append before complete-root enumeration.
    ///
    /// # Errors
    /// Returns the exact preparation or append refusal before owner mutation.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains its exact cohort without another allocation"
    )]
    pub fn try_native_record_term_build<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        imported: PreparedModuleLiteralValueBatch,
        plan: PreparedTermBuildPlan,
        pins: Vec<RegionSetPinnedTerm>,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
        charge: impl FnMut(usize),
    ) -> Result<ProcessRegionRecordBuildAttempt, ProcessRegionRecordBuildFailure<ResolveError>>
    {
        let qualification = (|| {
            let identity = self
                .heap
                .region_set
                .root_scan_identity(lease)
                .map_err(ProcessRegionRecordBuildFailure::TermDomain)?;
            let count = pins.len();
            let local_roots = self
                .heap
                .region_set
                .combine_complete_roots_and_pins(&identity, 0, core::iter::empty(), pins)
                .map_err(ProcessRegionRecordBuildFailure::Pins)?;
            let mut ordinals = Vec::new();
            ordinals.try_reserve_exact(count).map_err(|_| {
                ProcessRegionRecordBuildFailure::Pins(RegionSetPinnedTermBatchRejection::Allocation)
            })?;
            if ordinals.capacity() != count {
                return Err(ProcessRegionRecordBuildFailure::Pins(
                    RegionSetPinnedTermBatchRejection::Allocation,
                ));
            }
            ordinals.extend(0..count);
            let map = TermBuildRootMap::from_complete_inventory_ordinals(
                count,
                ordinals.into_boxed_slice(),
            )
            .expect("identity local record ordinals are unique and in range");
            Ok((identity, local_roots, map))
        })();
        let (identity, local_roots, map) = match qualification {
            Ok(qualified) => qualified,
            Err(failure) => {
                return Err(if imported.retire_contained() {
                    ProcessRegionRecordBuildFailure::Retirement
                } else {
                    failure
                });
            }
        };
        let prepared = plan
            .prepare_same_vm_native_record_term_build(imported, resolve_atom, map)
            .map_err(ProcessRegionRecordBuildFailure::Build)?;
        let base = self.heap.region_set_binary_vheap_base();
        match self.heap.region_set.try_install_prepared_record_build(
            lease,
            &local_roots,
            prepared,
            base,
            charge,
        ) {
            Ok(Ok(commit)) => {
                self.heap.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(ProcessRegionRecordBuildAttempt::Appended(
                    ProcessBuiltTerm {
                        cohort_outputs: None,
                        word: commit.exported_root,
                        _thread_bound: core::marker::PhantomData,
                    },
                ))
            }
            Ok(Err(prepared)) => Ok(ProcessRegionRecordBuildAttempt::NeedsInventory(
                PreparedProcessRegionRecordBuild {
                    identity,
                    local_roots,
                    prepared,
                },
            )),
            Err((prepared, rejection)) => Err(ProcessRegionRecordBuildFailure::Install {
                pending: PreparedProcessRegionRecordBuild {
                    identity,
                    local_roots,
                    prepared,
                },
                rejection,
            }),
        }
    }

    /// Rebind the same record cohort after admitting complete moving roots.
    ///
    /// # Errors
    /// A stale publication, root word, or mapping returns the retained cohort unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact prepared cohort"
    )]
    pub fn prepare_native_record_build_with_inventory<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        mut pending: PreparedProcessRegionRecordBuild,
        root_map: TermBuildRootMap,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionModuleLiteralTermBuildInstaller<'heap, 'roots>,
        (
            PreparedProcessRegionRecordBuild,
            ProcessRegionTermTailInventoryFailure<InventoryError>,
        ),
    > {
        let preparation = (|| {
            let identity = self
                .heap
                .region_set
                .root_scan_identity(lease)
                .map_err(ProcessRegionTermBuildPreparationFailure::TermDomain)?;
            if !identity.same_publication(&pending.identity) {
                return Err(ProcessRegionTermTailInventoryFailure::Build(
                    RegionSetTermBuildRejection::InvalidBuiltTerm,
                ));
            }
            let mut admission = ProcessRegionRootAdmission {
                view: self.heap.region_set.root_admission_view(),
                identity,
                _thread_bound: core::marker::PhantomData,
            };
            let roots = build(&mut admission)
                .map_err(ProcessRegionTermBuildPreparationFailure::Inventory)?;
            drop(admission);
            let mut words = Vec::new();
            words.try_reserve_exact(roots.len()).map_err(|_| {
                ProcessRegionTermBuildPreparationFailure::RootScratchAllocationFailure
            })?;
            if words.capacity() != roots.len() {
                return Err(
                    ProcessRegionTermBuildPreparationFailure::RootScratchAllocationFailure.into(),
                );
            }
            words.extend(roots.iter().copied());
            pending
                .prepared
                .rebind_record_roots(&pending.local_roots, &words, root_map)
                .map_err(ProcessRegionTermTailInventoryFailure::Build)?;
            Ok((roots, words.into_boxed_slice()))
        })();
        match preparation {
            Ok((roots, root_words)) => Ok(ProcessRegionModuleLiteralTermBuildInstaller {
                heap: self.heap,
                lease,
                roots,
                root_words,
                prepared: pending.prepared,
                _thread_bound: core::marker::PhantomData,
            }),
            Err(failure) => Err((pending, failure)),
        }
    }

    /// Prepare one fused resident-root and activated-default record build.
    #[doc(hidden)]
    pub fn prepare_same_vm_native_record_term_build<'heap, 'roots, InventoryError, ResolveError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        imported: PreparedModuleLiteralValueBatch,
        plan: PreparedTermBuildPlan,
        root_map: TermBuildRootMap,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionModuleLiteralTermBuildInstaller<'heap, 'roots>,
        ProcessRegionModuleLiteralTermBuildPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::TermDomain)?;
        let prepared = plan
            .prepare_same_vm_native_record_term_build(imported, resolve_atom, root_map)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::Build)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionModuleLiteralTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionModuleLiteralTermBuildPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionModuleLiteralTermBuildPreparationFailure::RootScratchAllocationFailure,
            );
        }
        Ok(ProcessRegionModuleLiteralTermBuildInstaller {
            heap: self.heap,
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one fused OwnedTerm import and enclosing semantic build.
    ///
    /// Ordered owned values become the builder's exact local root cohort.
    /// Portable and compound role qualification, atom admission, complete
    /// root inventory construction, validation, and scratch allocation all
    /// finish before the returned installer may mutate the RegionSet. No
    /// imported role becomes a process holder.
    ///
    /// # Errors
    ///
    /// Returns a typed domain, owned/build preparation, inventory, or exact
    /// root-scratch rejection before destination mutation.
    pub fn prepare_same_vm_owned_term_term_build<
        'heap,
        'roots,
        InventoryError,
        Resolve,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
        resolve_atom: Resolve,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermTermBuildInstaller<'heap, 'roots>,
        ProcessRegionOwnedTermTermBuildPreparationFailure<InventoryError, ResolveError>,
    >
    where
        Resolve: TermBuildAtomResolver<Error = ResolveError>
            + OwnedTermCohortAtomResolver<Error = ResolveError>,
    {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain)?;
        let prepared = plan
            .prepare_same_vm_owned_term_term_build(owned, resolve_atom)
            .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::Build)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            );
        }
        Ok(ProcessRegionOwnedTermTermBuildInstaller {
            heap: self.heap,
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one guarded staged-message build over owned source roles.
    ///
    /// Holder admission and exact root scratch complete while both the owned
    /// roles and semantic plan remain in caller-owned options. A temporary
    /// holder or scratch rejection can therefore restore the exact stable
    /// producer front. Source qualification consumes both inputs only after
    /// those retryable gates, so a later build rejection is a permanent
    /// source failure.
    #[doc(hidden)]
    pub fn prepare_guarded_owned_term_term_build<
        'heap,
        'roots,
        InventoryError,
        Resolve,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        plan: &mut Option<PreparedTermBuildPlan>,
        resolve_atom: Resolve,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionRecoverableOwnedTermTermBuildInstaller<'heap, 'roots>,
        ProcessRegionOwnedTermTermBuildPreparationFailure<InventoryError, ResolveError>,
    >
    where
        Resolve: TermBuildAtomResolver<Error = ResolveError>
            + OwnedTermCohortAtomResolver<Error = ResolveError>,
    {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory)?;
        drop(admission);

        #[cfg(test)]
        if FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.replace(false)) {
            return Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            );
        }
        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure,
            );
        }

        let source_plan = plan
            .take()
            .expect("a guarded message source retains its semantic plan until admission");
        let source_owned = owned
            .take()
            .expect("a guarded message source remains owned until admission");
        let recoverable = match source_plan
            .prepare_same_vm_owned_term_term_build_recoverable(source_owned, resolve_atom)
        {
            Ok(prepared) => prepared,
            Err(failure) => {
                *owned = Some(failure.owned);
                *plan = Some(failure.plan);
                return Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Build(
                    failure.rejection,
                ));
            }
        };
        let (prepared, retry_owned, retry_plan) = recoverable.into_parts();
        Ok(ProcessRegionRecoverableOwnedTermTermBuildInstaller {
            heap: self.heap,
            lease,
            roots,
            root_words: root_words.into_boxed_slice(),
            prepared,
            retry_owned,
            retry_plan,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Execute one bounded persistent-map snapshot step against the complete
    /// process root inventory.
    ///
    /// The RegionSet replacement and role-specific result cons commit together.
    /// Only the two physical binary usage totals are projected into the term
    /// transaction. After its swap, the complete private binary-vheap policy is
    /// settled from the commit report without allocation. The returned value is
    /// opaque and must publish into a reserved holder.
    ///
    /// # Errors
    ///
    /// Returns a typed pair, atom-resolution, inventory, or RegionSet
    /// transaction failure before any rejected state is published.
    ///
    /// # Panics
    ///
    /// Panics if a successful lower install omits its validated accumulator root.
    #[allow(
        clippy::too_many_arguments,
        reason = "the destination operation keeps the exact inventory, pair roles, and atom authority explicit"
    )]
    pub fn install_persistent_map_snapshot_step<'roots, InventoryError, ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        checkpoint: RegionSetPersistentMapSnapshotCheckpoint,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionPersistentMapSnapshotStep,
        ProcessRegionPersistentMapPairFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionPersistentMapPairFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let mut roots =
            build(&mut admission).map_err(ProcessRegionPersistentMapPairFailure::Inventory)?;
        drop(admission);
        let mut root_words = Vec::new();
        root_words
            .try_reserve_exact(roots.len())
            .map_err(|_| ProcessRegionPersistentMapPairFailure::RootScratchAllocationFailure)?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(ProcessRegionPersistentMapPairFailure::RootScratchAllocationFailure);
        }

        let base = self.heap.region_set_binary_vheap_base();
        let step = self
            .heap
            .region_set
            .install_persistent_map_snapshot_step(
                lease,
                root_words.into_boxed_slice(),
                map_root_ordinal,
                accumulator_root_ordinal,
                checkpoint,
                direction,
                role,
                resolve_atom,
                base,
            )
            .map_err(ProcessRegionPersistentMapPairFailure::Install)?;
        let RegionSetPersistentMapSnapshotStep::Advanced {
            commit,
            next_checkpoint,
            has_more,
        } = step
        else {
            let RegionSetPersistentMapSnapshotStep::End = step else {
                unreachable!("persistent snapshot step variants are exhaustive")
            };
            return Ok(ProcessRegionPersistentMapSnapshotStep::End);
        };
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            roots.publish_rewritten(&self.heap.region_set, lease, rewritten);
        }
        self.heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        *roots
            .slot_mut(accumulator_root_ordinal)
            .expect("a successful snapshot install validated its accumulator root") =
            commit.exported_root;
        Ok(ProcessRegionPersistentMapSnapshotStep::Advanced {
            next_checkpoint,
            has_more,
            retirement_incident: commit.retirement_incident,
        })
    }

    /// Commit a bounded immediate overlay-key prefix under one complete root
    /// admission. `None` leaves the owner and snapshot cursor unchanged so the
    /// ordinary per-entry terminal can handle the first non-scalar key.
    ///
    /// # Errors
    ///
    /// Returns an inventory, root admission, allocation, or snapshot-install rejection.
    #[allow(clippy::too_many_arguments)]
    pub fn install_scalar_overlay_snapshot_batch<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        batch: dreamvm_term::PreparedResidentScalarOverlaySnapshotBatch,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<
        Option<(ProcessBuiltTerm, usize, bool)>,
        ProcessRegionResidentMapSnapshotFailure<InventoryError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionResidentMapSnapshotFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let (mut roots, post_rewrite) =
            build(&mut admission).map_err(ProcessRegionResidentMapSnapshotFailure::Inventory)?;
        drop(admission);
        let mut root_words = Vec::new();
        root_words
            .try_reserve_exact(roots.len())
            .map_err(|_| ProcessRegionResidentMapSnapshotFailure::RootScratchAllocationFailure)?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(ProcessRegionResidentMapSnapshotFailure::RootScratchAllocationFailure);
        }
        let base = self.heap.region_set_binary_vheap_base();
        let Some(committed) = self
            .heap
            .region_set
            .install_scalar_overlay_snapshot_batch(
                lease,
                root_words.into_boxed_slice(),
                map_root_ordinal,
                accumulator_root_ordinal,
                batch,
                base,
            )
            .map_err(ProcessRegionResidentMapSnapshotFailure::Build)?
        else {
            return Ok(None);
        };
        let commit = committed.commit;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            roots.publish_rewritten(&self.heap.region_set, lease, rewritten);
            post_rewrite.run(&self.heap.region_set, lease, Some(capability), rewritten);
        }
        self.heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(Some((
            ProcessBuiltTerm {
                cohort_outputs: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            committed.associations,
            committed.has_more,
        )))
    }

    /// Publish qualified resident map values without collecting or moving storage.
    ///
    /// # Errors
    ///
    /// Retains the selection on activation, publication, pin, or allocation refusal.
    #[allow(
        clippy::type_complexity,
        reason = "nested results distinguish ready output, unchanged fallback batch, and refusal retaining the original batch"
    )]
    pub fn try_install_resident_get_map_elements_selection(
        &self,
        lease: &SchedulerTermLease,
        selection: PreparedGetMapElementsSelectionBatch,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
    ) -> Result<
        Result<ProcessBuiltTermCohort, PreparedGetMapElementsSelectionBatch>,
        (
            PreparedGetMapElementsSelectionBatch,
            RegionSetPersistentMapPairFailure<core::convert::Infallible>,
        ),
    > {
        if !selection.matches_activated_qualification(capability) {
            return Err((
                selection,
                RegionSetPersistentMapPairFailure {
                    rejection: dreamvm_term::RegionSetPersistentMapPairRejection::InvalidSource,
                    retirement_incident: false,
                },
            ));
        }
        self.heap
            .region_set
            .try_install_resident_get_map_elements_selection(lease, selection)
            .map(|result| {
                result.map(|words| ProcessBuiltTermCohort {
                    words,
                    _thread_bound: core::marker::PhantomData,
                })
            })
    }

    /// Install the current GetMapElements value as one opaque cohort.
    ///
    /// The lexical selection, complete holder inventory, transient resident
    /// pins, persistent imports, and the current output enter one stopped
    /// RegionSet replacement. Only the complete inventory prefix is published
    /// back to process holders. The transient suffix is retired inside this
    /// call and the result remains opaque until the opcode commits its current
    /// destination.
    ///
    /// # Errors
    ///
    /// Returns an activation, inventory, atom-resolution, or install rejection.
    #[allow(
        clippy::too_many_arguments,
        reason = "the opcode transaction keeps activation, inventory, atom resolution, and selected values explicit"
    )]
    pub fn install_get_map_elements_selection<'roots, InventoryError, ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        selection: PreparedGetMapElementsSelectionBatch,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessBuiltTermCohort,
        ProcessRegionPersistentMapPairFailure<InventoryError, ResolveError>,
    > {
        if !selection.matches_activated_qualification(capability) {
            return Err(ProcessRegionPersistentMapPairFailure::Install(
                RegionSetPersistentMapPairFailure {
                    rejection: dreamvm_term::RegionSetPersistentMapPairRejection::InvalidSource,
                    retirement_incident: false,
                },
            ));
        }
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionPersistentMapPairFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let mut roots =
            build(&mut admission).map_err(ProcessRegionPersistentMapPairFailure::Inventory)?;
        drop(admission);
        let complete_root_count = roots.len();

        let base = self.heap.region_set_binary_vheap_base();
        let commit = self
            .heap
            .region_set
            .install_get_map_elements_selection(
                lease,
                complete_root_count,
                roots.iter().copied(),
                selection,
                resolve_atom,
                base,
            )
            .map_err(ProcessRegionPersistentMapPairFailure::Install)?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            debug_assert!(rewritten.len() >= complete_root_count);
            roots.publish_rewritten(&self.heap.region_set, lease, rewritten);
        }
        self.heap.settle_region_set_install_report(&commit.report);
        Ok(ProcessBuiltTermCohort {
            words: commit.exported_roots,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Prepare one same-VM owned value and the complete destination roots.
    ///
    /// The destination atom resolver is called exactly once for an atom and
    /// never for a small integer, nil, or shared Fragment root. Resolution,
    /// root validation, and all root scratch allocation finish before the
    /// returned installer may enter Fragment heap-copy transit.
    ///
    /// # Errors
    ///
    /// Returns a typed source-preparation, inventory, root-validation, or
    /// scratch-allocation failure before Fragment transit begins.
    pub fn prepare_same_vm_owned_term_install<'heap, 'roots, InventoryError, ResolveError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: OwnedTerm,
        resolve_atom: impl OwnedTermAtomResolver<Error = ResolveError>,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermInstaller<'heap, 'roots>,
        ProcessRegionOwnedTermInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermInstallPreparationFailure::TermDomain)?;
        let prepared = owned
            .prepare_same_vm_process_install(resolve_atom)
            .map_err(ProcessRegionOwnedTermInstallPreparationFailure::OwnedTerm)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermInstallPreparationFailure::Inventory)?;
        drop(admission);

        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionOwnedTermInstallPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionOwnedTermInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }
        Ok(ProcessRegionOwnedTermInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.heap,
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
        })
    }

    /// Consume qualified immediate literals without constructing a root inventory.
    ///
    /// `Ok(Ok(cohort))` retains only nonmoving immediate results. A compound
    /// batch returns as `Ok(Err(batch))` for the complete-inventory installer.
    /// Heap storage, binary accounting, and every existing root stay unchanged.
    ///
    /// # Errors
    ///
    /// Returns the original immediate batch beside its typed refusal.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "nested results distinguish ready output, unchanged fallback batch, and refusal retaining the original batch"
    )]
    pub fn try_install_inline_module_literal_batch(
        &self,
        lease: &SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
    ) -> Result<
        Result<ProcessBuiltTermCohort, PreparedModuleLiteralValueBatch>,
        (
            PreparedModuleLiteralValueBatch,
            RegionSetFragmentInstallFailure,
        ),
    > {
        self.heap
            .region_set
            .try_install_prepared_inline_module_literal_batch(lease, prepared)
            .map(|result| {
                result.map(|words| ProcessBuiltTermCohort {
                    words,
                    _thread_bound: core::marker::PhantomData,
                })
            })
    }

    /// Reuse ordered borrowed activated literals without preparing import owners.
    ///
    /// `select` must lend the same ordered selection on every call.
    ///
    /// # Errors
    /// Returns an unchanged-owner qualification, publication or storage refusal.
    #[doc(hidden)]
    pub fn try_reuse_activated_module_literals<'activation>(
        &self,
        lease: &SchedulerTermLease,
        count: usize,
        select: impl FnMut(
            usize,
        ) -> Result<
            dreamvm_term::ActivatedModuleLiteralSelection<'activation>,
            dreamvm_term::ModuleLiteralValueBatchPreparationRejection,
        >,
        charge: impl FnMut(usize),
    ) -> Result<Option<ProcessBuiltTermCohort>, RegionSetFragmentInstallFailure> {
        self.heap
            .region_set
            .try_reuse_activated_module_literals(lease, count, select, charge)
            .map(|words| {
                words.map(|words| ProcessBuiltTermCohort {
                    words,
                    _thread_bound: core::marker::PhantomData,
                })
            })
    }

    /// Install a fitting tuple/cons and empty-map literal cohort without moving roots.
    ///
    /// The exact prepared batch is returned on a shape or capacity miss. Only
    /// its complete-root fallback may move storage; ready values retain the
    /// ordinary opaque, thread-bound publication cohort.
    /// The callback charges sealed source extents before graph preparation.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "ready, fallback, and retained refusal carry distinct ownership"
    )]
    pub fn try_install_direct_module_literal_batch(
        &mut self,
        lease: &SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
        charge: impl FnMut(usize),
    ) -> Result<
        Result<ProcessBuiltTermCohort, PreparedModuleLiteralValueBatch>,
        (
            PreparedModuleLiteralValueBatch,
            RegionSetFragmentInstallFailure,
        ),
    > {
        let base = self.heap.region_set_binary_vheap_base();
        let commit = self
            .heap
            .region_set
            .try_install_prepared_direct_module_literal_batch(lease, prepared, base, charge)?;
        match commit {
            Ok(commit) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                self.heap.settle_region_set_install_report(&commit.report);
                Ok(Ok(ProcessBuiltTermCohort {
                    words: commit.exported_roots,
                    _thread_bound: core::marker::PhantomData,
                }))
            }
            Err(prepared) => Ok(Err(prepared)),
        }
    }

    /// Prepare one ordered activated-module value batch and the complete
    /// destination root inventory.
    ///
    /// VM qualification, exact activation/backing/root grouping, map-lineage
    /// validation, and root scratch allocation all finish before the returned
    /// installer may enter Fragment transit. The installer owns its output
    /// cohort and accepts no caller-provided word slots.
    ///
    /// # Errors
    ///
    /// Returns a typed batch qualification, lineage, inventory,
    /// root-validation, or scratch-allocation failure before transit begins.
    pub fn prepare_same_vm_module_literal_batch_install<'heap, 'roots, InventoryError>(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        prepared: PreparedModuleLiteralValueBatch,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionModuleLiteralBatchInstaller<'heap, 'roots>,
        ProcessRegionModuleLiteralBatchInstallPreparationFailure<InventoryError>,
    > {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionModuleLiteralBatchInstallPreparationFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionModuleLiteralBatchInstallPreparationFailure::Inventory)?;
        drop(admission);

        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionModuleLiteralBatchInstallPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionModuleLiteralBatchInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }
        Ok(ProcessRegionModuleLiteralBatchInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.heap,
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
        })
    }

    /// Prepare one ordered owned-value cohort and its complete destination roots.
    ///
    /// The unpublished output slots are joined during preparation, so arity,
    /// atom resolution, root validation, and root scratch allocation all
    /// complete before the optional shared Fragment enters transit. Compound
    /// values must share one backing and commit through one copy plan.
    ///
    /// # Errors
    ///
    /// Returns a typed cohort, atom-resolution, output-arity, inventory,
    /// root-validation, or scratch-allocation failure before transit begins.
    pub fn prepare_same_vm_owned_term_cohort_install<
        'heap,
        'roots,
        'outputs,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: OwnedTermCohort,
        resolve_atom: impl OwnedTermCohortAtomResolver<Error = ResolveError>,
        output_slots: &'outputs mut [ExecutionWord],
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermCohortInstaller<'heap, 'roots, 'outputs>,
        ProcessRegionOwnedTermCohortInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        if owned.len() != output_slots.len() {
            return Err(
                ProcessRegionOwnedTermCohortInstallPreparationFailure::OutputArity {
                    expected: owned.len(),
                    observed: output_slots.len(),
                },
            );
        }
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::TermDomain)?;
        let prepared = owned
            .prepare_same_vm_process_cohort_install(resolve_atom)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::OwnedTerm)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::Inventory)?;
        drop(admission);

        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }
        Ok(ProcessRegionOwnedTermCohortInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.heap,
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
            output_slots,
        })
    }

    /// Prepare one guarded staged-signal cohort after complete root admission.
    ///
    /// Unlike the general owned-cohort entry point, this purpose-specific
    /// scheduler seam leaves `owned` in its caller-owned option until holder
    /// admission and exact root scratch have succeeded. A temporary holder or
    /// allocation failure can therefore restore the same move-only signal at
    /// the stable producer front. Qualification consumes the source only after
    /// those retryable steps, so its failures remain one-way source failures.
    #[doc(hidden)]
    pub fn prepare_guarded_owned_term_cohort_install<
        'heap,
        'roots,
        'outputs,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: &mut Option<OwnedTermCohort>,
        resolve_atom: impl OwnedTermCohortAtomResolver<Error = ResolveError>,
        output_slots: &'outputs mut [ExecutionWord],
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermCohortInstaller<'heap, 'roots, 'outputs>,
        ProcessRegionOwnedTermCohortInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        let expected = owned.as_ref().map_or(0, OwnedTermCohort::len);
        if expected != output_slots.len() {
            return Err(
                ProcessRegionOwnedTermCohortInstallPreparationFailure::OutputArity {
                    expected,
                    observed: output_slots.len(),
                },
            );
        }
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::Inventory)?;
        drop(admission);

        #[cfg(test)]
        if FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.replace(false)) {
            return Err(
                ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }
        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }

        let prepared = owned
            .take()
            .expect("a guarded signal source remains owned until admission")
            .prepare_same_vm_process_cohort_install(resolve_atom)
            .map_err(ProcessRegionOwnedTermCohortInstallPreparationFailure::OwnedTerm)?;
        Ok(ProcessRegionOwnedTermCohortInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.heap,
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
            output_slots,
        })
    }

    /// Attempt an ordinary owned inbox batch using only nonmoving tail storage.
    ///
    /// A miss retains the original batch for complete-root guarded installation.
    /// Ready results have committed the tail, but remain unpublished inbox values.
    ///
    /// # Errors
    ///
    /// Source qualification and copy refusals preserve the original batch.
    ///
    /// # Panics
    ///
    /// Panics if `owned` lacks its original batch and `output_slots` is empty.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "source qualification and copy refusal preserve distinct original errors"
    )]
    pub fn try_install_nonmoving_owned_inbox_batch<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl OwnedTermCohortAtomResolver<Error = ResolveError>,
        output_slots: &mut [ExecutionWord],
    ) -> Result<
        Result<Option<ProcessRegionOwnedTermCohortInstallCommit>, RegionSetFragmentInstallFailure>,
        dreamvm_term::OwnedTermImportBatchPreparationRejection<ResolveError>,
    > {
        if owned.as_ref().map_or(0, Vec::len) != output_slots.len() {
            return Ok(Ok(None));
        }
        let base = self.heap.region_set_binary_vheap_base();
        match self
            .heap
            .region_set
            .try_install_same_vm_owned_term_import_batch(lease, owned, resolve_atom, base)?
        {
            Ok(Some(commit)) => {
                debug_assert!(commit.rewritten_existing_roots.is_none());
                self.heap.settle_region_set_install_report(&commit.report);
                output_slots.copy_from_slice(&commit.exported_roots);
                Ok(Ok(Some(ProcessRegionOwnedTermCohortInstallCommit {
                    installed_values: output_slots.len(),
                    report: commit.report,
                    retirement_incident: commit.retirement_incident,
                })))
            }
            Ok(None) => Ok(Ok(None)),
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// Prepare one guarded independently backed owned-value import batch.
    ///
    /// Holder admission and exact root scratch complete while `owned` remains
    /// in caller-owned storage. A temporary holder or scratch-allocation
    /// failure can therefore restore the same move-only values at the stable
    /// producer front. Batch qualification consumes the sources only after
    /// those retryable steps, so its failures remain one-way source failures.
    #[doc(hidden)]
    pub fn prepare_guarded_owned_term_import_batch_install<
        'heap,
        'roots,
        'outputs,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: &mut Option<Vec<OwnedTerm>>,
        resolve_atom: impl OwnedTermCohortAtomResolver<Error = ResolveError>,
        output_slots: &'outputs mut [ExecutionWord],
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermImportBatchInstaller<'heap, 'roots, 'outputs>,
        ProcessRegionOwnedTermImportBatchInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        let expected = owned.as_ref().map_or(0, Vec::len);
        if expected != output_slots.len() {
            return Err(
                ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OutputArity {
                    expected,
                    observed: output_slots.len(),
                },
            );
        }
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory)?;
        drop(admission);

        #[cfg(test)]
        if FAIL_NEXT_GUARDED_ROOT_SCRATCH.with(|fail| fail.replace(false)) {
            return Err(
                ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }
        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }

        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            owned
                .take()
                .expect("a guarded import batch remains owned until admission"),
            resolve_atom,
        )
        .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm)?;
        Ok(ProcessRegionOwnedTermImportBatchInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.heap,
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
            output_slots,
        })
    }

    /// Admit complete roots for one rootless resident-inbox publication.
    ///
    /// This purpose-bound seam performs no collection, allocation, or source
    /// transit. It exists so an identity signal retains the same complete
    /// owner-qualified inventory through its allocation-free publication as a
    /// rooted message or signal installation.
    #[doc(hidden)]
    pub fn admit_guarded_resident_inbox_roots<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<Rootset<'roots>, ProcessRegionFragmentInstallPreparationFailure<InventoryError>>
    {
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionFragmentInstallPreparationFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        build(&mut admission).map_err(ProcessRegionFragmentInstallPreparationFailure::Inventory)
    }

    /// Prepare one independently backed owned-value import batch and complete
    /// destination inventory.
    ///
    /// The output slots are unpublished and excluded from `build`. Atom
    /// resolution, source grouping, output arity, root validation, and exact
    /// root scratch all complete before any Fragment source enters transit.
    ///
    /// # Errors
    ///
    /// Returns a typed batch grouping, atom-resolution, output-arity,
    /// inventory, root-validation, or allocation failure before transit.
    pub fn prepare_same_vm_owned_term_import_batch_install<
        'heap,
        'roots,
        'outputs,
        InventoryError,
        ResolveError,
    >(
        &'heap mut self,
        lease: &'heap SchedulerTermLease,
        owned: Vec<OwnedTerm>,
        resolve_atom: impl OwnedTermCohortAtomResolver<Error = ResolveError>,
        output_slots: &'outputs mut [ExecutionWord],
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        ProcessRegionOwnedTermImportBatchInstaller<'heap, 'roots, 'outputs>,
        ProcessRegionOwnedTermImportBatchInstallPreparationFailure<InventoryError, ResolveError>,
    > {
        if owned.len() != output_slots.len() {
            return Err(
                ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OutputArity {
                    expected: owned.len(),
                    observed: output_slots.len(),
                },
            );
        }
        let identity = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::TermDomain)?;
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(owned, resolve_atom)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.heap.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let roots = build(&mut admission)
            .map_err(ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory)?;
        drop(admission);

        let mut root_words = Vec::new();
        root_words.try_reserve_exact(roots.len()).map_err(|_| {
            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure
        })?;
        root_words.extend(roots.iter().copied());
        if root_words.capacity() != roots.len() {
            return Err(
                ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure,
            );
        }
        Ok(ProcessRegionOwnedTermImportBatchInstaller {
            inner: ProcessRegionFragmentInstaller {
                heap: self.heap,
                lease,
                roots,
                root_words: root_words.into_boxed_slice(),
                _thread_bound: core::marker::PhantomData,
            },
            prepared,
            output_slots,
        })
    }
}

/// One move-only payload plus optional live-label Fragment transit.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessDetachedMessageRootBatch {
    commit: RegionSetDetachedMessageCommit,
}

/// Source-resident scalar classification for one selected I/O reply body.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessDetachedIoReplyShape {
    /// The body is an integer strictly greater than zero.
    PositiveInteger,
    /// The body is every other valid BEAM value.
    Other,
}

impl ProcessDetachedMessageRootBatch {
    /// Borrow the same-VM Internal ReplyAs identity, when classified.
    #[must_use]
    pub fn io_reply_as(&self) -> Option<&dreamvm_term::Ref> {
        self.commit.io_reply_as()
    }

    /// Consume a classified io reply into its sole selected detached value.
    #[must_use]
    pub fn into_selected_reply(
        self,
    ) -> Option<(
        dreamvm_term::Ref,
        DetachedTerm,
        ProcessDetachedIoReplyShape,
        Option<RegionSetFragmentDetachReport>,
    )> {
        self.commit.into_selected_reply().map(|reply| {
            let (reply_as, detached, positive_integer, report) = reply.into_parts();
            let shape = if positive_integer {
                ProcessDetachedIoReplyShape::PositiveInteger
            } else {
                ProcessDetachedIoReplyShape::Other
            };
            (reply_as, detached, shape, report)
        })
    }

    /// Consume the whole typed Payload and SeqTraceLabel cohort for ordinary
    /// mailbox installation.
    #[must_use]
    pub fn into_mailbox(self) -> RegionSetDetachedMailboxCohort {
        self.commit.into_mailbox()
    }
}

/// Narrow owner-bound validator for one process root enumeration.
///
/// The admission carries no projection, construction, collection, import,
/// retirement, or raw owner access. It exists only while preparing one exact
/// collection or Fragment-import root inventory.
#[doc(hidden)]
pub struct ProcessRegionRootAdmission<'scan> {
    view: dreamvm_term::RegionSetRootAdmissionView<'scan>,
    identity: RegionRootScanIdentity,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One collection-only post-rewrite operation over verified root geometry.
///
/// The scheduler constructs this value from its sealed category ranges. It
/// retains no root slot or RegionSet owner. The collector consumes it against
/// the already rewritten word buffer before finalizing the pass accounting.
#[doc(hidden)]
pub struct ProcessRegionPostCollection<'roots> {
    map_update: Option<ProcessRegionMapUpdatePostCollection<'roots>>,
    map_query: Option<ProcessRegionMapQueryPostCollection<'roots>>,
    lexical_semantic: Option<ProcessRegionLexicalSemanticPostCollection<'roots>>,
    yielding_map_snapshots: Vec<ProcessRegionYieldingMapSnapshotPostCollection<'roots>>,
    yielding_semantic_pair: Option<ProcessRegionYieldingSemanticPairPostCollection<'roots>>,
}

struct ProcessRegionMapUpdatePostCollection<'roots> {
    update_generation: u64,
    category_start: usize,
    roots_len: usize,
    semantic_roots_len: usize,
    pending_point_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

struct ProcessRegionMapQueryPostCollection<'roots> {
    update_generation: u64,
    category_start: usize,
    roots_len: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

struct ProcessRegionLexicalSemanticPostCollection<'roots> {
    update_generation: u64,
    category_start: usize,
    roots_len: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

/// One yielding snapshot workspace bound to exact `YieldingBif` category
/// coordinates for allocation-free postcollection refresh.
#[doc(hidden)]
pub struct ProcessRegionYieldingMapSnapshotPostCollection<'roots> {
    snapshot_generation: u64,
    source_category_ordinal: usize,
    semantic_category_start: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

/// One yielding semantic-pair workspace bound to `YieldingBif` coordinates.
#[doc(hidden)]
pub struct ProcessRegionYieldingSemanticPairPostCollection<'roots> {
    generation: u64,
    left_category_ordinal: usize,
    right_category_ordinal: usize,
    semantic_category_start: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

impl<'roots> ProcessRegionYieldingSemanticPairPostCollection<'roots> {
    #[must_use]
    pub fn new(
        generation: u64,
        left_category_ordinal: usize,
        right_category_ordinal: usize,
        semantic_category_start: usize,
        semantic_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        Self {
            generation,
            left_category_ordinal,
            right_category_ordinal,
            semantic_category_start,
            semantic_roots_len,
            workspace,
        }
    }
}

impl<'roots> ProcessRegionYieldingMapSnapshotPostCollection<'roots> {
    #[must_use]
    pub fn new(
        snapshot_generation: u64,
        source_category_ordinal: usize,
        semantic_category_start: usize,
        semantic_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        Self {
            snapshot_generation,
            source_category_ordinal,
            semantic_category_start,
            semantic_roots_len,
            workspace,
        }
    }
}

impl<'roots> ProcessRegionPostCollection<'roots> {
    /// Construct an empty post-rewrite operation for a taskless or hibernate
    /// inventory.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            map_update: None,
            map_query: None,
            lexical_semantic: None,
            yielding_map_snapshots: Vec::new(),
            yielding_semantic_pair: None,
        }
    }

    /// Bind one running map-update workspace to its verified category range.
    ///
    /// # Panics
    ///
    /// Panics if root counts overflow or do not match the category length.
    #[must_use]
    pub fn map_update(
        update_generation: u64,
        category_start: usize,
        category_len: usize,
        roots_len: usize,
        semantic_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        Self::map_update_with_pending_point_roots(
            update_generation,
            category_start,
            category_len,
            roots_len,
            semantic_roots_len,
            0,
            workspace,
        )
    }

    /// Bind the original map workspace and its unpublished point-root suffix.
    ///
    /// The suffix contains only the original local current-map, key and value
    /// slots; semantic workspace ordinals still name the unchanged prefix.
    ///
    /// # Panics
    /// Panics if the suffix is neither empty nor one complete point, or if
    /// checked category geometry disagrees with the original holder inventory.
    #[must_use]
    pub fn map_update_with_pending_point_roots(
        update_generation: u64,
        category_start: usize,
        category_len: usize,
        roots_len: usize,
        semantic_roots_len: usize,
        pending_point_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        assert!(
            matches!(pending_point_roots_len, 0 | 3),
            "one pending point retains exactly its original local root cohort"
        );
        let expected = roots_len
            .checked_add(semantic_roots_len)
            .and_then(|count| count.checked_add(1))
            .and_then(|count| count.checked_add(pending_point_roots_len))
            .expect("map-update collection category length fits usize");
        assert_eq!(
            category_len, expected,
            "map-update collection category matches holder root geometry"
        );
        Self {
            map_update: Some(ProcessRegionMapUpdatePostCollection {
                update_generation,
                category_start,
                roots_len,
                semantic_roots_len,
                pending_point_roots_len,
                workspace,
            }),
            map_query: None,
            lexical_semantic: None,
            yielding_map_snapshots: Vec::new(),
            yielding_semantic_pair: None,
        }
    }

    /// Add one running resident map-query workspace to the collection hook.
    ///
    /// # Panics
    ///
    /// Panics if root counts overflow, category geometry disagrees, or a
    /// map-query workspace is already bound.
    #[must_use]
    pub fn with_map_query(
        mut self,
        update_generation: u64,
        category_start: usize,
        category_len: usize,
        roots_len: usize,
        semantic_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        let expected = roots_len
            .checked_add(semantic_roots_len)
            .and_then(|count| count.checked_add(1))
            .expect("map-query collection category length fits usize");
        assert_eq!(
            category_len, expected,
            "map-query collection category matches holder root geometry"
        );
        assert!(
            self.map_query.is_none(),
            "one process owns at most one resident map-query workspace"
        );
        self.map_query = Some(ProcessRegionMapQueryPostCollection {
            update_generation,
            category_start,
            roots_len,
            semantic_roots_len,
            workspace,
        });
        self
    }

    /// Add one running lexical semantic workspace to the collection hook.
    ///
    /// # Panics
    ///
    /// Panics if root counts overflow, category geometry disagrees, or a
    /// lexical semantic workspace is already bound.
    #[must_use]
    pub fn with_lexical_semantic(
        mut self,
        update_generation: u64,
        category_start: usize,
        category_len: usize,
        roots_len: usize,
        semantic_roots_len: usize,
        workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Self {
        let expected = roots_len
            .checked_add(semantic_roots_len)
            .expect("lexical semantic collection category length fits usize");
        assert_eq!(
            category_len, expected,
            "lexical semantic collection category matches holder root geometry"
        );
        assert!(
            self.lexical_semantic.is_none(),
            "one process owns at most one lexical semantic workspace"
        );
        self.lexical_semantic = Some(ProcessRegionLexicalSemanticPostCollection {
            update_generation,
            category_start,
            roots_len,
            semantic_roots_len,
            workspace,
        });
        self
    }

    /// Add every active yielding snapshot workspace under the verified
    /// `YieldingBif` category geometry.
    ///
    /// # Panics
    ///
    /// Panics if a snapshot lies outside its category, global ordinals overflow,
    /// or snapshot workspaces are already bound.
    #[must_use]
    pub fn with_yielding_map_snapshots(
        mut self,
        category_start: usize,
        category_len: usize,
        mut snapshots: Vec<ProcessRegionYieldingMapSnapshotPostCollection<'roots>>,
    ) -> Self {
        for snapshot in &mut snapshots {
            assert!(
                snapshot.source_category_ordinal < category_len,
                "yielding snapshot source belongs to its category"
            );
            assert!(
                snapshot
                    .semantic_category_start
                    .checked_add(snapshot.semantic_roots_len)
                    .is_some_and(|end| end <= category_len),
                "yielding snapshot semantic roots belong to its category"
            );
            snapshot.source_category_ordinal = category_start
                .checked_add(snapshot.source_category_ordinal)
                .expect("yielding snapshot source global ordinal fits usize");
            snapshot.semantic_category_start = category_start
                .checked_add(snapshot.semantic_category_start)
                .expect("yielding snapshot semantic global ordinal fits usize");
        }
        assert!(
            self.yielding_map_snapshots.is_empty(),
            "yielding snapshot postcollection authority installs once"
        );
        self.yielding_map_snapshots = snapshots;
        self
    }

    /// Add the active yielding semantic pair under verified category geometry.
    ///
    /// # Panics
    ///
    /// Panics if pair roots lie outside the category, global ordinals overflow,
    /// or a semantic pair is already bound.
    #[must_use]
    pub fn with_yielding_semantic_pair(
        mut self,
        category_start: usize,
        category_len: usize,
        mut pair: Option<ProcessRegionYieldingSemanticPairPostCollection<'roots>>,
    ) -> Self {
        if let Some(pair) = pair.as_mut() {
            assert!(pair.left_category_ordinal < category_len);
            assert!(pair.right_category_ordinal < category_len);
            assert!(
                pair.semantic_category_start
                    .checked_add(pair.semantic_roots_len)
                    .is_some_and(|end| end <= category_len)
            );
            pair.left_category_ordinal = category_start
                .checked_add(pair.left_category_ordinal)
                .expect("yielding semantic left ordinal fits usize");
            pair.right_category_ordinal = category_start
                .checked_add(pair.right_category_ordinal)
                .expect("yielding semantic right ordinal fits usize");
            pair.semantic_category_start = category_start
                .checked_add(pair.semantic_category_start)
                .expect("yielding semantic root start fits usize");
        }
        assert!(self.yielding_semantic_pair.is_none());
        self.yielding_semantic_pair = pair;
        self
    }

    pub(crate) fn run(
        self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
        yielding_map_capability: Option<
            &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        >,
        rewritten: &[ExecutionWord],
    ) {
        if let Some(map_update) = self.map_update {
            let category_len = map_update
                .roots_len
                .checked_add(map_update.semantic_roots_len)
                .and_then(|count| count.checked_add(1))
                .and_then(|count| count.checked_add(map_update.pending_point_roots_len))
                .expect("map-update collection category length fits usize");
            let category_end = map_update
                .category_start
                .checked_add(category_len)
                .expect("map-update collection range end fits usize");
            let category = rewritten
                .get(map_update.category_start..category_end)
                .expect("verified map-update category remains in rewritten roots");
            let (roots, tail) = category.split_at(map_update.roots_len);
            let (semantic_roots, tail) = tail.split_at(map_update.semantic_roots_len);
            let (result, pending_point_roots) = tail.split_at(1);
            assert_eq!(
                pending_point_roots.len(),
                map_update.pending_point_roots_len,
                "the original pending point remains a distinct root suffix"
            );
            assert_eq!(
                result.len(),
                1,
                "map-update collection category retains one separate result slot"
            );
            owner
                .refresh_map_update_candidate_semantics_after_collection(
                    lease,
                    map_update.update_generation,
                    map_update.workspace,
                    roots,
                    semantic_roots,
                )
                .expect("postcollection map-update identity refresh is allocation-free");
        }
        if let Some(map_query) = self.map_query {
            let category_len = map_query
                .roots_len
                .checked_add(map_query.semantic_roots_len)
                .and_then(|count| count.checked_add(1))
                .expect("map-query collection category length fits usize");
            let category_end = map_query
                .category_start
                .checked_add(category_len)
                .expect("map-query collection range end fits usize");
            let category = rewritten
                .get(map_query.category_start..category_end)
                .expect("verified map-query category remains in rewritten roots");
            let (roots, tail) = category.split_at(map_query.roots_len);
            let (semantic_roots, result) = tail.split_at(map_query.semantic_roots_len);
            assert_eq!(
                result.len(),
                1,
                "map-query collection category retains one separate result slot"
            );
            owner
                .refresh_map_update_candidate_semantics_after_collection(
                    lease,
                    map_query.update_generation,
                    map_query.workspace,
                    roots,
                    semantic_roots,
                )
                .expect("postcollection map-query identity refresh is allocation-free");
        }
        if let Some(lexical_semantic) = self.lexical_semantic {
            let category_len = lexical_semantic
                .roots_len
                .checked_add(lexical_semantic.semantic_roots_len)
                .expect("lexical semantic collection category length fits usize");
            let category_end = lexical_semantic
                .category_start
                .checked_add(category_len)
                .expect("lexical semantic collection range end fits usize");
            let category = rewritten
                .get(lexical_semantic.category_start..category_end)
                .expect("verified lexical semantic category remains in rewritten roots");
            let (roots, semantic_roots) = category.split_at(lexical_semantic.roots_len);
            owner
                .refresh_map_update_candidate_semantics_after_collection(
                    lease,
                    lexical_semantic.update_generation,
                    lexical_semantic.workspace,
                    roots,
                    semantic_roots,
                )
                .expect("postcollection lexical semantic refresh is allocation-free");
        }
        for snapshot in self.yielding_map_snapshots {
            let source = rewritten
                .get(snapshot.source_category_ordinal)
                .copied()
                .expect("verified yielding snapshot source remains in rewritten roots");
            let semantic_end = snapshot
                .semantic_category_start
                .checked_add(snapshot.semantic_roots_len)
                .expect("yielding snapshot semantic range fits usize");
            let semantic_roots = rewritten
                .get(snapshot.semantic_category_start..semantic_end)
                .expect("verified yielding snapshot semantics remain in rewritten roots");
            let refreshed = match yielding_map_capability {
                Some(capability) => owner
                    .refresh_lexical_map_update_candidate_semantics_after_collection(
                        lease,
                        capability,
                        snapshot.snapshot_generation,
                        snapshot.workspace,
                        core::slice::from_ref(&source),
                        semantic_roots,
                    ),
                None => owner.refresh_map_update_candidate_semantics_after_collection(
                    lease,
                    snapshot.snapshot_generation,
                    snapshot.workspace,
                    core::slice::from_ref(&source),
                    semantic_roots,
                ),
            };
            refreshed.expect("post-rewrite yielding snapshot refresh is allocation-free");
        }
        if let Some(pair) = self.yielding_semantic_pair {
            let left = rewritten
                .get(pair.left_category_ordinal)
                .copied()
                .expect("verified yielding semantic left root remains rewritten");
            let right = rewritten
                .get(pair.right_category_ordinal)
                .copied()
                .expect("verified yielding semantic right root remains rewritten");
            let semantic_end = pair
                .semantic_category_start
                .checked_add(pair.semantic_roots_len)
                .expect("yielding semantic range fits usize");
            let semantic_roots = rewritten
                .get(pair.semantic_category_start..semantic_end)
                .expect("verified yielding semantic roots remain rewritten");
            owner
                .refresh_map_update_candidate_semantics_after_collection(
                    lease,
                    pair.generation,
                    pair.workspace,
                    &[left, right],
                    semantic_roots,
                )
                .expect("postcollection yielding semantic refresh is allocation-free");
        }
    }
}

#[allow(
    dead_code,
    reason = "the body is a compile-time negative capability proof"
)]
fn assert_process_region_capabilities_are_move_only_and_thread_bound() {
    struct InvalidClone;
    trait AmbiguousIfClone<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfClone<()> for T {}
    impl<T: Clone> AmbiguousIfClone<InvalidClone> for T {}
    let _ = <ProcessTermScope<'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessDetachedMessageRootBatch as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionRootAdmission<'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionFragmentInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionTermBuilder<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionWritableAppendInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionModuleLiteralTermBuildInstaller<'static, 'static> as AmbiguousIfClone<
        _,
    >>::check;
    let _ =
        <ProcessRegionOwnedTermTermBuildInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessBuiltTerm as AmbiguousIfClone<_>>::check;
    let _ = <ProcessBuiltTermCohort as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionOwnedTermInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ =
        <ProcessRegionModuleLiteralBatchInstaller<'static, 'static> as AmbiguousIfClone<_>>::check;
    let _ = <ProcessRegionOwnedTermCohortInstaller<'static, 'static, 'static> as AmbiguousIfClone<
        _,
    >>::check;
    let _ = <ProcessRegionOwnedTermImportBatchInstaller<
        'static,
        'static,
        'static,
    > as AmbiguousIfClone<_>>::check;

    struct InvalidSend;
    trait AmbiguousIfSend<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<InvalidSend> for T {}
    let _ = <ProcessTermScope<'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionRootAdmission<'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionFragmentInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionTermBuilder<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionWritableAppendInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionModuleLiteralTermBuildInstaller<'static, 'static> as AmbiguousIfSend<
        _,
    >>::check;
    let _ =
        <ProcessRegionOwnedTermTermBuildInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessBuiltTerm as AmbiguousIfSend<_>>::check;
    let _ = <ProcessBuiltTermCohort as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionOwnedTermInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ =
        <ProcessRegionModuleLiteralBatchInstaller<'static, 'static> as AmbiguousIfSend<_>>::check;
    let _ = <ProcessRegionOwnedTermCohortInstaller<'static, 'static, 'static> as AmbiguousIfSend<
        _,
    >>::check;
    let _ = <ProcessRegionOwnedTermImportBatchInstaller<
        'static,
        'static,
        'static,
    > as AmbiguousIfSend<_>>::check;

    struct InvalidSync;
    trait AmbiguousIfSync<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    impl<T: ?Sized + Sync> AmbiguousIfSync<InvalidSync> for T {}
    let _ = <ProcessTermScope<'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionRootAdmission<'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionFragmentInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionTermBuilder<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionWritableAppendInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionModuleLiteralTermBuildInstaller<'static, 'static> as AmbiguousIfSync<
        _,
    >>::check;
    let _ =
        <ProcessRegionOwnedTermTermBuildInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessBuiltTerm as AmbiguousIfSync<_>>::check;
    let _ = <ProcessBuiltTermCohort as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionOwnedTermInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ =
        <ProcessRegionModuleLiteralBatchInstaller<'static, 'static> as AmbiguousIfSync<_>>::check;
    let _ = <ProcessRegionOwnedTermCohortInstaller<'static, 'static, 'static> as AmbiguousIfSync<
        _,
    >>::check;
    let _ = <ProcessRegionOwnedTermImportBatchInstaller<
        'static,
        'static,
        'static,
    > as AmbiguousIfSync<_>>::check;
}

impl ProcessRegionRootAdmission<'_> {
    /// Validate one root word against the exact process owner.
    ///
    /// # Errors
    ///
    /// Returns the exact malformed, stale, foreign, or missing-locus
    /// rejection before the root inventory can seal.
    pub fn admit(
        &mut self,
        word: ExecutionWord,
    ) -> Result<RegionRootLocus, RegionRootValidationRejection> {
        self.view.admit(&self.identity, word)
    }
}

/// Terminal of one process root-inventory collection operation.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionCollectionFailure<InventoryError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// The exact holder inventory rejected before collection.
    Inventory(InventoryError),
    /// The RegionSet collector rejected before publication.
    Collection(RegionSetCollectionRejection),
}

/// Preparation failure before a staged Fragment message is consumed.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionFragmentInstallPreparationFailure<InventoryError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// The exact holder inventory rejected before source consumption.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before source consumption.
    RootScratchAllocationFailure,
}

/// Preparation failure before one direct destination build.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Semantic-plan atom or local-root preparation rejected before mutation.
    Plan(TermBuildPlanPreparationRejection<ResolveError>),
    /// The transaction-local pin cohort rejected exact owner requalification.
    Pins(RegionSetPinnedTermBatchRejection),
    /// The exact holder inventory rejected before builder construction.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before builder construction.
    RootScratchAllocationFailure,
}

/// Preparation failure for a callback-complete rootless term build.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "inventory refusal returns the unconsumed plan without allocating"
)]
pub enum ProcessRegionRootlessTermBuildPreparationFailure<InventoryError, ResolveError> {
    /// The term lease no longer names the exact destination owner.
    TermDomain(TermDomainClockRejection),
    /// The complete process inventory refused before consuming the plan.
    Inventory {
        /// Exact inventory rejection.
        rejection: InventoryError,
        /// Unchanged portable plan retained for the next attempt.
        plan: PreparedTermBuildPlan,
    },
    /// Atom resolution or portable-plan validation failed terminally.
    Plan(TermBuildPlanPreparationRejection<ResolveError>),
    /// Complete-root scratch construction failed terminally.
    Roots(RegionSetPinnedTermBatchRejection),
}

/// Preparation failure before a fused module-literal build may mutate B5.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionModuleLiteralTermBuildPreparationFailure<InventoryError, ResolveError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Literal qualification or enclosing plan preparation rejected.
    Build(ModuleLiteralTermBuildPreparationRejection<ResolveError>),
    /// The exact holder inventory rejected before source transit.
    Inventory(InventoryError),
    /// Exact root-value scratch could not be reserved before source transit.
    RootScratchAllocationFailure,
}

/// Preparation failure before a fused OwnedTerm build may mutate B5.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionOwnedTermTermBuildPreparationFailure<InventoryError, ResolveError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Owned-role qualification or enclosing plan preparation rejected.
    Build(OwnedTermTermBuildPreparationRejection<ResolveError>),
    /// The exact holder inventory rejected before source transit.
    Inventory(InventoryError),
    /// Exact root-value scratch could not be reserved before source transit.
    RootScratchAllocationFailure,
}

/// Failure before one persistent-map pair result becomes publishable.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionPersistentMapPairFailure<InventoryError, ResolveError> {
    /// The scheduler lease cannot operate on this process term domain.
    TermDomain(TermDomainClockRejection),
    /// The complete holder inventory could not be produced.
    Inventory(InventoryError),
    /// Exact root scratch could not be reserved before mutation.
    RootScratchAllocationFailure,
    /// The purpose-bound RegionSet transaction rejected before publication.
    Install(RegionSetPersistentMapPairFailure<ResolveError>),
}

/// Failure before a resident map snapshot cons becomes publishable.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionResidentMapSnapshotFailure<InventoryError> {
    TermDomain(TermDomainClockRejection),
    Inventory(InventoryError),
    RootScratchAllocationFailure,
    Build(RegionSetTermBuildRejection),
}

/// Failure before one dynamic map-semantic root joins its holder inventory.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionMapUpdateSemanticRootFailure<InventoryError> {
    /// The scheduler lease cannot operate on this process term domain.
    TermDomain(TermDomainClockRejection),
    /// The complete holder inventory could not be produced.
    Inventory(InventoryError),
    /// Source or placeholder ordinal lies outside the exact rootset.
    RootOrdinal,
    /// Current source, route, plan, or origin qualification changed.
    Resolve(dreamvm_term::PreparedMapUpdateSemanticPlanRejection),
}

/// Failure before one logical map-update point joins the complete inventory.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionMapUpdatePointFailure<InventoryError> {
    /// The scheduler lease cannot operate on this process term domain.
    TermDomain {
        rejection: TermDomainClockRejection,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
    /// The complete holder inventory could not be produced.
    Inventory {
        rejection: InventoryError,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
    /// Exact complete-root scratch could not be reserved before mutation.
    RootScratchAllocationFailure {
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
    /// Current roots no longer qualify the source-free logical point.
    Prepare {
        rejection: dreamvm_term::RegionSetMapUpdatePointRejection,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
    /// The stopped RegionSet transaction rejected before publication.
    Install(dreamvm_term::RegionSetMapUpdatePointFailure),
    /// A private point commit returned an impossible result shape.
    CommitInvariant {
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    },
}

/// A nonmoving point commit or its exact transient moving handoff.
#[doc(hidden)]
#[must_use = "a local point must publish or admit its complete moving roots"]
pub enum ProcessRegionMapUpdatePointAttempt {
    Committed(ProcessRegionMapUpdatePointCommit),
    NeedsInventory(PreparedProcessRegionMapUpdatePoint),
}

/// Same-publication source-free receipt for a local point miss.
#[doc(hidden)]
#[must_use = "the original point must install or return its promotion"]
pub struct PreparedProcessRegionMapUpdatePoint {
    identity: RegionRootScanIdentity,
    local_roots: Box<[ExecutionWord]>,
    receipt: dreamvm_term::PreparedMapUpdatePointReceipt,
    update_generation: u64,
}

impl PreparedProcessRegionMapUpdatePoint {
    /// Observe whether this receipt still names the original heap publication.
    ///
    /// A false observation grants no access. The caller must recover the
    /// original promotion and prepare again against its current rooted slots.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_publication(
        &self,
        scope: &ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> bool {
        scope
            .heap
            .region_set
            .root_scan_identity(lease)
            .is_ok_and(|identity| identity.same_publication(&self.identity))
    }

    /// Count the original local roots retained by this unpublished point.
    #[doc(hidden)]
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.local_roots.len()
    }

    /// Visit the original point roots as part of its owning holder inventory.
    ///
    /// The publication receipt remains unchanged. Collection can rewrite these
    /// slots, but installing the receipt still requires fresh publication
    /// qualification; a stale receipt must return its original promotion.
    #[doc(hidden)]
    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ExecutionWord),
    ) {
        for root in &mut self.local_roots {
            visit(root);
        }
    }

    /// Recover the move-only promotion if complete inventory cannot open.
    pub fn take_flat_promotion(&mut self) -> Option<dreamvm_term::PreparedMapUpdateFlatPromotion> {
        self.receipt.take_flat_promotion()
    }
}

/// Postcommit status for one holder-private map-update result point.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessRegionMapUpdatePointCommit {
    pub changed: bool,
    pub retirement_incident: bool,
}

/// Opaque result and scalar progress from one persistent-map snapshot step.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionPersistentMapSnapshotStep {
    End,
    Advanced {
        next_checkpoint: RegionSetPersistentMapSnapshotCheckpoint,
        has_more: bool,
        retirement_incident: bool,
    },
}

/// Preparation failure before a same-VM owned value can enter a process.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionOwnedTermInstallPreparationFailure<InventoryError, ResolveError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Portable atom preparation rejected before root inventory construction.
    OwnedTerm(OwnedTermInstallPreparationRejection<ResolveError>),
    /// The exact holder inventory rejected before heap-copy transit.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before heap-copy transit.
    RootScratchAllocationFailure,
}

/// Preparation failure before an activated-literal batch can enter one
/// process transaction.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionModuleLiteralBatchInstallPreparationFailure<InventoryError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Exact value qualification, grouping, or map lineage rejected.
    Literal(ModuleLiteralValueBatchPreparationRejection),
    /// The exact holder inventory rejected before heap-copy transit.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before heap-copy transit.
    RootScratchAllocationFailure,
}

/// Preparation failure before an owned-value cohort enters one process.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionOwnedTermCohortInstallPreparationFailure<InventoryError, ResolveError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Owned-value preparation rejected before root inventory construction.
    OwnedTerm(OwnedTermCohortPreparationRejection<ResolveError>),
    /// The unpublished destination slot cohort has a different arity.
    OutputArity {
        /// Number of values supplied by the completion.
        expected: usize,
        /// Number of unpublished destination slots supplied by the caller.
        observed: usize,
    },
    /// The exact holder inventory rejected before heap-copy transit.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before heap-copy transit.
    RootScratchAllocationFailure,
}

/// Preparation failure before an independently backed owned-value batch enters
/// one process transaction.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionOwnedTermImportBatchInstallPreparationFailure<InventoryError, ResolveError> {
    /// The scheduler lease does not name the process owner domain.
    TermDomain(TermDomainClockRejection),
    /// Owned-value source preparation rejected before root enumeration.
    OwnedTerm(OwnedTermImportBatchPreparationRejection<ResolveError>),
    /// The unpublished destination slot cohort has a different arity.
    OutputArity { expected: usize, observed: usize },
    /// The exact holder inventory rejected before source transit.
    Inventory(InventoryError),
    /// Root-value scratch allocation failed before source transit.
    RootScratchAllocationFailure,
}

/// Irreversible process-heap publication of one Fragment root cohort.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessRegionFragmentInstallCommit {
    /// Imported graph and binary virtual-heap accounting.
    pub report: RegionSetFragmentInstallReport,
    /// A contained owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Prepared sole-owner transaction for one complete process root inventory.
#[doc(hidden)]
pub struct ProcessRegionFragmentInstaller<'heap, 'roots> {
    heap: &'heap mut ProcessHeap,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Prepared one-shot direct construction under a complete process inventory.
#[doc(hidden)]
pub struct ProcessRegionTermBuilder<'heap, 'roots> {
    heap: &'heap mut ProcessHeap,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    prepared: PreparedTermBuild,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Refusal before a rootless PID result publishes.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionRootlessPidBuildFailure<InventoryError, ResolveError> {
    /// Existing owner, plan, scratch, or complete-inventory preparation failed.
    Preparation(ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>),
    /// Exact source qualification or nonmoving construction failed.
    Build(RegionSetTermBuildRejection),
}

impl<InventoryError, ResolveError>
    From<ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>>
    for ProcessRegionRootlessPidBuildFailure<InventoryError, ResolveError>
{
    fn from(
        failure: ProcessRegionTermBuildPreparationFailure<InventoryError, ResolveError>,
    ) -> Self {
        Self::Preparation(failure)
    }
}

/// A rootless PID result or its unchanged capacity-miss receipt.
#[doc(hidden)]
#[must_use = "a PID result must publish or its inventory receipt must settle"]
#[allow(
    clippy::large_enum_variant,
    reason = "retaining the original prepared plan needs no allocation on a capacity miss"
)]
pub enum ProcessRegionRootlessPidBuildAttempt {
    /// Existing vacant record capacity committed without moving roots.
    Appended(ProcessBuiltTerm),
    /// The same prepared result needs a complete moving-root inventory.
    NeedsInventory(PreparedProcessRegionRootlessPidBuild),
}

/// Exact-publication receipt for a rootless PID capacity miss.
#[doc(hidden)]
#[must_use = "a retained PID plan must install under complete roots or retire"]
pub struct PreparedProcessRegionRootlessPidBuild {
    identity: RegionRootScanIdentity,
    plan: PreparedTermBuild,
}

/// A nonmoving result or the exact prepared full-inventory fallback.
#[doc(hidden)]
#[must_use = "a tail result must publish or its pending receipt must settle"]
#[allow(
    clippy::large_enum_variant,
    reason = "the capacity miss retains its exact prepared cohort without another allocation"
)]
pub enum ProcessRegionTermTailBuildAttempt {
    /// Vacant capacity committed without moving existing roots.
    Appended(ProcessBuiltTerm),
    /// The original plan requires the complete moving-root inventory.
    NeedsInventory(PreparedProcessRegionTermTailBuild),
}

/// A qualified record append result or its unchanged moving fallback.
#[doc(hidden)]
#[must_use = "a record attempt must publish or retire"]
#[allow(
    clippy::large_enum_variant,
    reason = "the miss retains its exact cohort without another allocation"
)]
pub enum ProcessRegionRecordBuildAttempt {
    /// The same owner appended the result without moving roots.
    Appended(ProcessBuiltTerm),
    /// The unchanged prepared cohort requires complete moving roots.
    NeedsInventory(PreparedProcessRegionRecordBuild),
}

/// Exact publication and local input receipt for a record append miss.
#[doc(hidden)]
#[must_use = "the retained record cohort must install or retire"]
pub struct PreparedProcessRegionRecordBuild {
    identity: RegionRootScanIdentity,
    local_roots: Box<[ExecutionWord]>,
    prepared: PreparedModuleLiteralTermBuild,
}

impl PreparedProcessRegionRecordBuild {
    /// Retire the unpublished cohort through its existing contained source owners.
    #[doc(hidden)]
    pub fn retire_contained(self) -> bool {
        self.prepared.retire_contained()
    }
}

/// A record attempt refused before mutation.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "refusal retains its exact cohort without another allocation"
)]
pub enum ProcessRegionRecordBuildFailure<ResolveError> {
    /// A retained literal source panicked while retiring under containment.
    Retirement,
    /// The exact owner lease rejected.
    TermDomain(TermDomainClockRejection),
    /// Local input pin qualification or scratch allocation rejected.
    Pins(RegionSetPinnedTermBatchRejection),
    /// The enclosing literal recipe rejected before mutation.
    Build(ModuleLiteralTermBuildPreparationRejection<ResolveError>),
    /// The append refused with every prepared source retained.
    Install {
        /// Original unpublished source cohort.
        pending: PreparedProcessRegionRecordBuild,
        /// Exact lower prepublication refusal.
        rejection: dreamvm_term::RegionSetFragmentInstallRejection,
    },
}

/// Same-publication transient-input preparation for one term-tail miss.
#[doc(hidden)]
#[must_use = "the prepared source cohort must install or retire"]
pub struct PreparedProcessRegionTermTailBuild {
    identity: RegionRootScanIdentity,
    local_roots: RegionSetPinnedRootScratch,
    plan: PreparedTermBuild,
}

/// Inert custody of the original pending tail and its exact local inputs.
/// It cannot publish or project words and retains no heap authority.
#[doc(hidden)]
#[must_use = "a pending tail must restore or retire"]
pub struct PreparedProcessRegionTermTailBuildTransfer {
    identity: RegionRootScanIdentity,
    local_roots: RegionSetPinnedRootScratch,
    plan: dreamvm_term::PreparedTermBuildTransfer,
}

impl PreparedProcessRegionTermTailBuild {
    /// Qualify every original transient root before whole-owner withdrawal.
    ///
    /// # Errors
    /// Rejects a foreign or stale publication without consuming the receipt.
    #[doc(hidden)]
    pub fn validate_owner_transfer(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        scope.validate_pending_term_tail_custody(lease, &self.identity, &self.local_roots)
    }
    /// Consume the exact receipt after complete-holder preflight.
    #[doc(hidden)]
    pub fn into_owner_transfer(self) -> PreparedProcessRegionTermTailBuildTransfer {
        let Self {
            identity,
            local_roots,
            plan,
        } = self;
        PreparedProcessRegionTermTailBuildTransfer {
            identity,
            local_roots,
            plan: plan.into_owner_transfer(),
        }
    }
}
impl PreparedProcessRegionTermTailBuildTransfer {
    /// Requalify the original publication before restoring any holder.
    ///
    /// # Errors
    /// Rejects a foreign or stale publication with all flight custody intact.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        scope.validate_pending_term_tail_custody(lease, &self.identity, &self.local_roots)
    }
    /// Restore after all holders qualify, without intervening execution or collection.
    #[doc(hidden)]
    pub fn restore(self) -> PreparedProcessRegionTermTailBuild {
        let Self {
            identity,
            local_roots,
            plan,
        } = self;
        PreparedProcessRegionTermTailBuild {
            identity,
            local_roots,
            plan: plan.restore(),
        }
    }
}
impl ProcessTermScope<'_> {
    fn validate_pending_term_tail_custody(
        &mut self,
        lease: &SchedulerTermLease,
        original: &RegionRootScanIdentity,
        roots: &RegionSetPinnedRootScratch,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        use dreamvm_term::RegionSetSemanticWorkspaceTransferRejection as Refusal;
        let observed = self
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(Refusal::TermDomain)?;
        for word in roots.iter().copied().chain(core::iter::once(self.nil())) {
            self.heap
                .region_set
                .shallow_validate_root_word(original, word)
                .map_err(Refusal::Root)?;
        }
        // The canonical root validator checks the original stamp against this
        // owner. Compare the fresh lease-qualified publication as well.
        if !original.same_publication(&observed) {
            return Err(Refusal::Root(
                dreamvm_term::RegionRootValidationRejection::ScopeEpochMismatch {
                    owner: observed.scope_epoch(),
                    admitted: original.scope_epoch(),
                },
            ));
        }
        Ok(())
    }
}

/// A term-tail attempt refused before resident mutation.
#[doc(hidden)]
pub enum ProcessRegionTermTailBuildFailure<ResolveError> {
    /// Qualification or preparation retains every original move-only payload.
    Unprepared {
        /// Original portable semantic plan.
        plan: PreparedTermBuildPlan,
        /// First source or semantic preparation rejection.
        failure: ProcessRegionTermBuildPreparationFailure<core::convert::Infallible, ResolveError>,
    },
    /// The original prepared receipt remains available for retirement.
    Refused {
        /// Exact prepared source cohort.
        pending: PreparedProcessRegionTermTailBuild,
        /// First lower construction rejection.
        rejection: RegionSetTermBuildRejection,
    },
}

/// Complete-root admission refused before consuming a term-tail receipt.
#[doc(hidden)]
pub enum ProcessRegionTermTailInventoryFailure<InventoryError> {
    /// Domain, inventory or scratch preparation failed.
    Preparation(
        ProcessRegionTermBuildPreparationFailure<InventoryError, core::convert::Infallible>,
    ),
    /// Source publication or ordinal rebinding failed.
    Build(RegionSetTermBuildRejection),
}

impl<InventoryError>
    From<ProcessRegionTermBuildPreparationFailure<InventoryError, core::convert::Infallible>>
    for ProcessRegionTermTailInventoryFailure<InventoryError>
{
    fn from(
        failure: ProcessRegionTermBuildPreparationFailure<
            InventoryError,
            core::convert::Infallible,
        >,
    ) -> Self {
        Self::Preparation(failure)
    }
}

/// Result of a bounded cons build before any moving-root admission.
#[doc(hidden)]
#[must_use = "a cons result must publish or its growth receipt must be consumed"]
#[allow(
    clippy::large_enum_variant,
    reason = "the capacity miss retains its exact prepared cohort without another allocation"
)]
pub enum ProcessRegionConsBuildAttempt {
    /// Vacant direct capacity committed without moving existing roots.
    Appended(ProcessBuiltTerm),
    /// The same semantic plan needs complete roots for geometric growth.
    NeedsGrowth(PreparedProcessRegionConsBuild),
}

/// Move-only owner-stamped cons preparation consumed in the same stopped turn.
///
/// Its bounded transient inputs expose no word or owner projection. The caller
/// keeps the original sources in its resident root slab until publication.
#[doc(hidden)]
#[must_use = "prepared cons growth must settle under complete resident roots"]
pub struct PreparedProcessRegionConsBuild {
    identity: RegionRootScanIdentity,
    local_roots: Box<[ExecutionWord]>,
    plan: PreparedTermBuild,
}

/// A bounded cons attempt rejected before its first owner mutation.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionConsBuildFailure<ResolveError> {
    /// Owner, semantic-plan, or transient-pin preparation failed.
    Preparation(ProcessRegionTermBuildPreparationFailure<core::convert::Infallible, ResolveError>),
    /// Direct capacity or construction validation failed.
    Build(RegionSetTermBuildRejection),
}

/// A complete-root cons growth rejected without publishing a result.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessRegionConsGrowthFailure<InventoryError> {
    /// The selected complete holder inventory refused admission.
    Inventory(InventoryError),
    /// Complete-root scratch could not be reserved.
    Allocation,
    /// The exact owner, source stamp, or geometric growth rejected.
    Build(RegionSetTermBuildRejection),
}

/// Prepared fused literal import and enclosing build under one root inventory.
#[doc(hidden)]
pub struct ProcessRegionModuleLiteralTermBuildInstaller<'heap, 'roots> {
    heap: &'heap mut ProcessHeap,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    prepared: PreparedModuleLiteralTermBuild,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Prepared fused OwnedTerm import and build under one root inventory.
#[doc(hidden)]
pub struct ProcessRegionOwnedTermTermBuildInstaller<'heap, 'roots> {
    heap: &'heap mut ProcessHeap,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    prepared: PreparedOwnedTermTermBuild,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Recoverable prepared owned-role build under one complete root inventory.
#[doc(hidden)]
pub struct ProcessRegionRecoverableOwnedTermTermBuildInstaller<'heap, 'roots> {
    heap: &'heap mut ProcessHeap,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    prepared: PreparedOwnedTermTermBuild,
    retry_owned: Vec<OwnedTerm>,
    retry_plan: PreparedTermBuildPlan,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Opaque destination-owned result of one committed direct term build.
///
/// The value grants no execution-word projection. Its sole production
/// consumer is the interpreter's holder-aware trap-result publisher, which
/// validates either a saved direct process-BIF X0 continuation or the generic
/// native/fiber X0 destination.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a built process term must publish into its reserved holder"]
pub struct ProcessBuiltTerm {
    word: ExecutionWord,
    cohort_outputs: Option<Box<[ExecutionWord]>>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Why one opaque built tuple could not fill its unpublished output cohort.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessBuiltTupleProjectionRejection {
    /// The built root did not remain a valid value in this process owner.
    Source(RegionSetTermRefRejection),
    /// The built root is not a direct tuple.
    NotTuple,
    /// The tuple does not have the exact prepared output arity.
    Arity {
        /// Exact number of caller-owned output slots.
        expected: usize,
        /// Tuple arity observed under the owner borrow.
        observed: usize,
    },
    /// One tuple child failed checked projection before publication.
    Projection(RegionSetTermProjectionRejection),
}

impl ProcessBuiltTerm {
    /// Inspect the ordered output count before consuming its publication seat.
    #[doc(hidden)]
    #[must_use]
    pub fn cohort_len(&self) -> Option<usize> {
        self.cohort_outputs.as_ref().map(|words| words.len())
    }

    /// Transfer every ordered output of the same completed graph transaction.
    ///
    /// # Errors
    /// A single-result transaction returns its original unpublished result.
    #[doc(hidden)]
    pub fn into_cohort(mut self) -> Result<ProcessBuiltTermCohort, Self> {
        let Some(words) = self.cohort_outputs.take() else {
            return Err(self);
        };
        Ok(ProcessBuiltTermCohort {
            words,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Fill the exact private holder slot owned by a scheduler publication
    /// partition.
    ///
    /// This method is guarded to the sole scheduler partition implementation
    /// and focused authority tests. It exposes no word by value.
    ///
    /// # Panics
    /// Panics if an ordered graph result bypasses its cohort consumer.
    #[doc(hidden)]
    pub fn publish_into(self, slot: &mut ExecutionWord) {
        assert!(
            self.cohort_outputs.is_none(),
            "ordered results must publish through their cohort"
        );
        *slot = self.word;
    }
}

/// Opaque ordered destination-owned results from one heap transaction.
///
/// The cohort is move-only and exposes no word, root identity, Fragment
/// owner, Store, or caller output slot. Consuming traversal retains the exact
/// input role order.
#[doc(hidden)]
#[must_use = "a built process term cohort must publish every ordered role"]
pub struct ProcessBuiltTermCohort {
    words: Box<[ExecutionWord]>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Allocation-free consuming traversal of one built process-term cohort.
#[doc(hidden)]
pub struct ProcessBuiltTermCohortIter {
    words: std::vec::IntoIter<ExecutionWord>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl ProcessBuiltTermCohort {
    /// Number of ordered roles produced by the atomic transaction.
    #[must_use]
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// Whether the committed cohort contains no roles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Consume the cohort into opaque destination-owned values in exact role
    /// order.
    #[must_use]
    pub fn into_values(self) -> ProcessBuiltTermCohortIter {
        ProcessBuiltTermCohortIter {
            words: self.words.into_vec().into_iter(),
            _thread_bound: core::marker::PhantomData,
        }
    }
}

impl Iterator for ProcessBuiltTermCohortIter {
    type Item = ProcessBuiltTerm;

    fn next(&mut self) -> Option<Self::Item> {
        self.words.next().map(|word| ProcessBuiltTerm {
            cohort_outputs: None,
            word,
            _thread_bound: core::marker::PhantomData,
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.words.size_hint()
    }
}

impl ExactSizeIterator for ProcessBuiltTermCohortIter {}

impl core::fmt::Debug for ProcessBuiltTermCohort {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ProcessBuiltTermCohort")
            .field("len", &self.words.len())
            .finish_non_exhaustive()
    }
}

/// Irreversible publication of one directly constructed resident value.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionTermBuildCommit {
    built_result: ProcessBuiltTerm,
    /// Number of direct objects constructed by the transaction.
    pub constructed_objects: usize,
    /// Number of direct words constructed by the transaction.
    pub constructed_words: usize,
    /// A contained old owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Irreversible publication of one active-writable result.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionWritableAppendCommit {
    built_result: ProcessBuiltTerm,
    /// Source bits copied by a stale, pinned, or grown fallback.
    pub copied_bits: u64,
    /// A contained old owner panicked after publication.
    pub retirement_incident: bool,
}

impl ProcessRegionWritableAppendCommit {
    /// Consume the commit into its unpublished result and scalar observations.
    #[doc(hidden)]
    pub fn into_parts(self) -> (ProcessBuiltTerm, u64, bool) {
        (
            self.built_result,
            self.copied_bits,
            self.retirement_incident,
        )
    }
}

/// Irreversible fused activated-literal import and enclosing construction.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionModuleLiteralTermBuildCommit {
    built_result: ProcessBuiltTerm,
    /// Exact imported literal graph and vheap observation.
    pub report: RegionSetFragmentInstallReport,
    /// Number of direct objects constructed around the imported roles.
    pub constructed_objects: usize,
    /// Number of direct words constructed around the imported roles.
    pub constructed_words: usize,
    /// A contained old or literal-source owner panicked after publication.
    pub retirement_incident: bool,
}

impl ProcessRegionModuleLiteralTermBuildCommit {
    /// Consume the committed transaction into its unpublished result and report.
    pub fn into_parts(
        self,
    ) -> (
        ProcessBuiltTerm,
        RegionSetFragmentInstallReport,
        usize,
        usize,
        bool,
    ) {
        (
            self.built_result,
            self.report,
            self.constructed_objects,
            self.constructed_words,
            self.retirement_incident,
        )
    }
}

/// Irreversible publication of one ordered activated-module value cohort.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionModuleLiteralBatchInstallCommit {
    built_results: ProcessBuiltTermCohort,
    /// Exact imported graph and binary virtual-heap observation.
    pub report: RegionSetFragmentInstallReport,
    /// A contained old or source owner panicked while retiring after commit.
    pub retirement_incident: bool,
}

impl ProcessRegionModuleLiteralBatchInstallCommit {
    /// Consume the commit into its opaque ordered values and observations.
    pub fn into_parts(self) -> (ProcessBuiltTermCohort, RegionSetFragmentInstallReport, bool) {
        (self.built_results, self.report, self.retirement_incident)
    }
}

impl ProcessRegionTermBuildCommit {
    /// Consume the committed heap transaction into its unpublished result and
    /// scalar report.
    ///
    /// The scheduler is the sole production caller. It drops the complete root
    /// inventory first, then gives `built_result` to its private one-shot X0
    /// partition before making the resident runnable.
    #[doc(hidden)]
    pub fn into_parts(self) -> (ProcessBuiltTerm, usize, usize, bool) {
        (
            self.built_result,
            self.constructed_objects,
            self.constructed_words,
            self.retirement_incident,
        )
    }
}

impl ProcessRegionWritableAppendInstaller<'_, '_> {
    /// Publish one active-writable result and rewrite every admitted root.
    ///
    /// Every rejection returns the exact unconsumed tail. Root slots and all
    /// binary-vheap policy words remain unchanged until the RegionSet commits.
    ///
    /// # Errors
    ///
    /// Returns the exact unconsumed tail with its append-install rejection.
    pub fn install(
        self,
    ) -> Result<ProcessRegionWritableAppendCommit, ProcessRegionWritableAppendFailure> {
        let Self {
            heap,
            lease,
            mut roots,
            root_words,
            source_root_ordinal,
            tail,
            mode,
            _thread_bound: _,
        } = self;
        let base = heap.region_set_binary_vheap_base();
        let commit = heap
            .region_set
            .install_active_writable_append(
                lease,
                root_words,
                source_root_ordinal,
                tail,
                mode,
                base,
            )
            .map_err(|failure| ProcessRegionWritableAppendFailure {
                tail: failure.tail,
                rejection: failure.rejection,
            })?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            debug_assert_eq!(rewritten.len(), roots.len());
            roots.publish_rewritten(&heap.region_set, lease, rewritten);
        }
        heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(ProcessRegionWritableAppendCommit {
            built_result: ProcessBuiltTerm {
                cohort_outputs: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            copied_bits: commit.copied_bits,
            retirement_incident: commit.retirement_incident,
        })
    }
}

/// Prepared same-VM owned-value installation under one complete root cohort.
#[doc(hidden)]
pub struct ProcessRegionOwnedTermInstaller<'heap, 'roots> {
    inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    prepared: PreparedOwnedTerm,
}

/// Prepared complete-root writable append under one process heap borrow.
#[doc(hidden)]
pub struct ProcessRegionWritableAppendInstaller<'heap, 'roots> {
    heap: &'heap mut ProcessHeap,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    source_root_ordinal: usize,
    tail: OwnedBitstringBytes,
    mode: RegionSetWritableAppendMode,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Prepared ordered activated-literal batch under one complete root inventory.
#[doc(hidden)]
pub struct ProcessRegionModuleLiteralBatchInstaller<'heap, 'roots> {
    inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    prepared: PreparedModuleLiteralValueBatch,
}

/// Prepared same-VM owned-value cohort under one complete root inventory.
#[doc(hidden)]
pub struct ProcessRegionOwnedTermCohortInstaller<'heap, 'roots, 'outputs> {
    inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    prepared: PreparedOwnedTermCohort,
    output_slots: &'outputs mut [ExecutionWord],
}

/// Prepared multi-backing owned import under one complete root inventory.
#[doc(hidden)]
pub struct ProcessRegionOwnedTermImportBatchInstaller<'heap, 'roots, 'outputs> {
    inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    prepared: PreparedOwnedTermImportBatch,
    output_slots: &'outputs mut [ExecutionWord],
}

/// Irreversible process-heap publication of one owned-value cohort.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessRegionOwnedTermCohortInstallCommit {
    /// Number of resident holder slots installed atomically.
    pub installed_values: usize,
    /// Imported graph and binary virtual-heap accounting.
    pub report: RegionSetFragmentInstallReport,
    /// A contained owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

impl<'heap, 'roots> ProcessRegionTermBuilder<'heap, 'roots> {
    /// Publish one prepared value into an unpublished resident slot.
    ///
    /// Semantic construction and atom resolution completed during preparation.
    /// A successful RegionSet swap is followed only by infallible old-root,
    /// policy, and result-slot assignments. Every rejection leaves all holder
    /// slots and all five binary-vheap policy words unchanged.
    ///
    /// # Errors
    ///
    /// Returns the exact term-build rejection before the RegionSet replacement
    /// is published; roots and all five policy words remain unchanged.
    pub fn build(self) -> Result<ProcessRegionTermBuildCommit, RegionSetTermBuildRejection> {
        self.build_inner(None)
    }

    /// Publish one prepared value and refresh active yielding-map semantics.
    ///
    /// This purpose-private sibling is used only when the complete admitted
    /// root inventory retains a lexical yielding-map snapshot. The refresh
    /// runs after a successful owner replacement and after every admitted root
    /// slot has been rewritten. A rejected build publishes nothing and never
    /// consumes the post-rewrite semantic authority.
    #[doc(hidden)]
    pub fn build_with_lexical_yielding_map_refresh(
        self,
        post_rewrite: ProcessRegionPostCollection<'roots>,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetTermBuildRejection> {
        self.build_inner(Some((post_rewrite, capability)))
    }

    fn build_inner(
        self,
        post_rewrite: Option<(
            ProcessRegionPostCollection<'roots>,
            &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        )>,
    ) -> Result<ProcessRegionTermBuildCommit, RegionSetTermBuildRejection> {
        let Self {
            heap,
            lease,
            mut roots,
            root_words,
            prepared,
            _thread_bound: _,
        } = self;
        let base = heap.region_set_binary_vheap_base();
        let commit = heap
            .region_set
            .install_prepared_term_build(lease, root_words, base, prepared)?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            let complete_root_count = roots.len();
            debug_assert!(rewritten.len() >= complete_root_count);
            roots.publish_rewritten(&heap.region_set, lease, rewritten);
            if let Some((post_rewrite, capability)) = post_rewrite {
                post_rewrite.run(
                    &heap.region_set,
                    lease,
                    Some(capability),
                    &rewritten[..complete_root_count],
                );
            }
        }
        heap.account_constructed_words(commit.allocation_words);
        heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        #[cfg(feature = "test-observability")]
        let injected_retirement_incident = commit.rewritten_existing_roots.is_some()
            && take_test_process_region_term_build_retirement_incident();
        #[cfg(not(feature = "test-observability"))]
        let injected_retirement_incident = false;
        let retirement_incident = commit.retirement_incident || injected_retirement_incident;
        Ok(ProcessRegionTermBuildCommit {
            built_result: ProcessBuiltTerm {
                cohort_outputs: commit.cohort_outputs,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            constructed_objects: commit.constructed_objects,
            constructed_words: commit.constructed_words,
            retirement_incident,
        })
    }

    /// Construct one result and immediately transfer it to detached ownership.
    ///
    /// The built word never crosses this lower transaction as a raw word or an
    /// intermediate [`ProcessBuiltTerm`]. Complete-root rewrites and heap
    /// policy publication happen exactly once under the admitted inventory and
    /// scheduler lease. Reply publication remains the caller's later terminal.
    ///
    /// # Errors
    ///
    /// A `Build` rejection is source-conserving and retryable. A `Detach`
    /// rejection happens after the resident owner swap and therefore requires
    /// fatal containment by the scheduler; no detached result was published.
    pub fn build_detached(
        self,
    ) -> Result<(DetachedTerm, usize, usize, bool), ProcessDetachedTermBuildFailure> {
        let Self {
            heap,
            lease,
            mut roots,
            root_words,
            prepared,
            _thread_bound: _,
        } = self;
        let base = heap.region_set_binary_vheap_base();
        let commit = heap
            .region_set
            .install_prepared_term_build(lease, root_words, base, prepared)
            .map_err(ProcessDetachedTermBuildFailure::Build)?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            let complete_root_count = roots.len();
            debug_assert!(rewritten.len() >= complete_root_count);
            roots.publish_rewritten(&heap.region_set, lease, rewritten);
        }
        heap.account_constructed_words(commit.allocation_words);
        heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        let detached = heap
            .region_set
            .detach_term(lease, commit.exported_root)
            .map_err(ProcessDetachedTermBuildFailure::Detach)?;
        Ok((
            detached,
            commit.constructed_objects,
            commit.constructed_words,
            commit.retirement_incident,
        ))
    }
}

impl ProcessRegionModuleLiteralTermBuildInstaller<'_, '_> {
    /// Commit the literal import and enclosing result through one owner swap.
    ///
    /// All failures occur before publication. After the term kernel commits,
    /// complete-root rewrites, all five binary-vheap policy assignments, and
    /// construction of the opaque result are allocation-free and infallible.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication literal-import or build failure while
    /// every root and all five policy words remain unchanged.
    pub fn install(
        self,
    ) -> Result<ProcessRegionModuleLiteralTermBuildCommit, RegionSetFragmentInstallFailure> {
        let Self {
            heap,
            lease,
            mut roots,
            root_words,
            prepared,
            _thread_bound: _,
        } = self;
        let base = heap.region_set_binary_vheap_base();
        let RegionSetModuleLiteralTermBuildCommit {
            rewritten_existing_roots,
            exported_root,
            report,
            constructed_objects,
            constructed_words,
            allocation_words,
            retirement_incident,
        } = heap
            .region_set
            .install_prepared_same_vm_module_literal_term_build(
                lease, root_words, prepared, base,
            )?;
        roots.publish_rewritten(&heap.region_set, lease, &rewritten_existing_roots);
        heap.account_constructed_words(allocation_words);
        heap.settle_region_set_install_report(&report);
        Ok(ProcessRegionModuleLiteralTermBuildCommit {
            built_result: ProcessBuiltTerm {
                cohort_outputs: None,
                word: exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            report,
            constructed_objects,
            constructed_words,
            retirement_incident,
        })
    }
}

impl ProcessRegionOwnedTermTermBuildInstaller<'_, '_> {
    /// Commit the owned-role import and enclosing result through one swap.
    ///
    /// After the term kernel commits, complete-root rewrites, all five
    /// binary-vheap policy assignments, and construction of the opaque result
    /// are allocation-free and infallible.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication import or build failure while every
    /// root and all five policy words remain unchanged.
    pub fn install(self) -> Result<ProcessRegionTermBuildCommit, RegionSetFragmentInstallFailure> {
        let Self {
            heap,
            lease,
            mut roots,
            root_words,
            prepared,
            _thread_bound: _,
        } = self;
        let base = heap.region_set_binary_vheap_base();
        let RegionSetOwnedTermTermBuildCommit {
            rewritten_existing_roots,
            exported_root,
            report,
            constructed_objects,
            constructed_words,
            allocation_words,
            retirement_incident,
        } = heap
            .region_set
            .install_prepared_same_vm_owned_term_term_build(lease, root_words, prepared, base)?;
        roots.publish_rewritten(&heap.region_set, lease, &rewritten_existing_roots);
        heap.account_constructed_words(allocation_words);
        heap.settle_region_set_install_report(&report);
        Ok(ProcessRegionTermBuildCommit {
            built_result: ProcessBuiltTerm {
                cohort_outputs: None,
                word: exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            constructed_objects,
            constructed_words,
            retirement_incident,
        })
    }
}

impl ProcessRegionRecoverableOwnedTermTermBuildInstaller<'_, '_> {
    /// Commit one cloned destination preparation into an unpublished result.
    ///
    /// An install rejection returns the exact original roles and plan. A
    /// successful swap retires those retry copies under panic containment and
    /// folds that observation into the commit's retirement incident.
    ///
    /// # Errors
    ///
    /// Returns the original roles and plan with the destination-install rejection.
    #[allow(
        clippy::result_large_err,
        reason = "rejection retains the exact move-only roles and plan without allocating"
    )]
    pub fn install_recoverable(
        self,
    ) -> Result<ProcessRegionTermBuildCommit, ProcessRecoverableOwnedTermInstallFailure> {
        let (mut commit, owned, plan) = self.install_retaining_recipe()?;
        let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop((owned, plan));
        }))
        .err();
        if let Some(incident) = incident {
            core::mem::forget(incident);
            commit.retirement_incident = true;
        }
        Ok(commit)
    }

    /// Commit while returning the unchanged original recipe for caller cleanup.
    /// The caller must retire these source owners after its lease ends.
    ///
    /// # Errors
    /// Returns the unchanged recipe with the destination-install rejection.
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the exact move-only recipe"
    )]
    pub fn install_retaining_recipe(
        self,
    ) -> Result<
        (
            ProcessRegionTermBuildCommit,
            Vec<OwnedTerm>,
            PreparedTermBuildPlan,
        ),
        ProcessRecoverableOwnedTermInstallFailure,
    > {
        let Self {
            heap,
            lease,
            mut roots,
            root_words,
            prepared,
            retry_owned,
            retry_plan,
            _thread_bound: _,
        } = self;
        let base = heap.region_set_binary_vheap_base();
        let RegionSetOwnedTermTermBuildCommit {
            rewritten_existing_roots,
            exported_root,
            report,
            constructed_objects,
            constructed_words,
            allocation_words,
            retirement_incident,
        } = match heap
            .region_set
            .install_prepared_same_vm_owned_term_term_build(lease, root_words, prepared, base)
        {
            Ok(commit) => commit,
            Err(failure) => {
                return Err(ProcessRecoverableOwnedTermInstallFailure {
                    owned: retry_owned,
                    plan: retry_plan,
                    failure,
                });
            }
        };
        roots.publish_rewritten(&heap.region_set, lease, &rewritten_existing_roots);
        heap.account_constructed_words(allocation_words);
        heap.settle_region_set_install_report(&report);
        Ok((
            ProcessRegionTermBuildCommit {
                built_result: ProcessBuiltTerm {
                    cohort_outputs: None,
                    word: exported_root,
                    _thread_bound: core::marker::PhantomData,
                },
                constructed_objects,
                constructed_words,
                retirement_incident,
            },
            retry_owned,
            retry_plan,
        ))
    }

    /// Commit one cloned destination preparation, detach its enclosing result,
    /// and publish exact immutable ownership.
    ///
    /// The caller's original owned roles and semantic plan remain untouched
    /// until the RegionSet swap succeeds. An install rejection therefore
    /// returns that exact recipe. Once the swap commits, detach or immutable
    /// publication failure is terminal and the recipe is retired rather than
    /// offered for a replay.
    ///
    /// # Errors
    ///
    /// Returns `Install` with the exact retry recipe before publication, or a
    /// postcommit `Detach`/`Publication` failure requiring fatal containment.
    #[allow(
        clippy::result_large_err,
        reason = "precommit rejection retains the exact move-only roles and plan without allocating"
    )]
    pub fn build_owned(
        self,
    ) -> Result<(OwnedTerm, usize, usize, bool), ProcessRecoverableOwnedTermBuildFailure> {
        let Self {
            heap,
            lease,
            mut roots,
            root_words,
            prepared,
            retry_owned,
            retry_plan,
            _thread_bound: _,
        } = self;
        let base = heap.region_set_binary_vheap_base();
        let RegionSetOwnedTermTermBuildCommit {
            rewritten_existing_roots,
            exported_root,
            report,
            constructed_objects,
            constructed_words,
            allocation_words,
            retirement_incident,
        } = match heap
            .region_set
            .install_prepared_same_vm_owned_term_term_build(lease, root_words, prepared, base)
        {
            Ok(commit) => commit,
            Err(failure) => {
                return Err(ProcessRecoverableOwnedTermBuildFailure::Install {
                    owned: retry_owned,
                    plan: retry_plan,
                    failure,
                });
            }
        };
        roots.publish_rewritten(&heap.region_set, lease, &rewritten_existing_roots);
        heap.account_constructed_words(allocation_words);
        heap.settle_region_set_install_report(&report);
        drop((retry_owned, retry_plan));
        let detached = heap
            .region_set
            .detach_term(lease, exported_root)
            .map_err(|failure| ProcessRecoverableOwnedTermBuildFailure::Detach {
                failure,
                retirement_incident,
            })?;
        let owned = detached.into_owned().map_err(|failure| {
            ProcessRecoverableOwnedTermBuildFailure::Publication {
                failure,
                retirement_incident,
            }
        })?;
        Ok((
            owned,
            constructed_objects,
            constructed_words,
            retirement_incident,
        ))
    }

    /// Commit while deliberately retiring the retry recipe after publication.
    ///
    /// Existing process-owned recipe terminals use this compatibility shape.
    /// New move-only send sources use [`Self::build_owned`] so installation
    /// capacity failures can return the exact recipe.
    ///
    /// # Errors
    ///
    /// Returns a destination-install rejection before publishing the result.
    pub fn install(self) -> Result<ProcessRegionTermBuildCommit, RegionSetFragmentInstallFailure> {
        let Self {
            heap,
            lease,
            roots,
            root_words,
            prepared,
            retry_owned,
            retry_plan,
            _thread_bound: _,
        } = self;
        drop((retry_owned, retry_plan));
        ProcessRegionOwnedTermTermBuildInstaller {
            heap,
            lease,
            roots,
            root_words,
            prepared,
            _thread_bound: core::marker::PhantomData,
        }
        .install()
    }
}

impl ProcessRegionOwnedTermInstaller<'_, '_> {
    /// Consume the prepared source and fill one unpublished resident slot.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots, the output slot, and every heap-policy word remain unchanged.
    pub fn install(
        self,
        exported_slot: &mut ExecutionWord,
    ) -> Result<ProcessRegionFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut inner,
            prepared,
        } = self;
        let base = inner.heap.region_set_binary_vheap_base();
        let commit = inner.heap.region_set.install_prepared_same_vm_owned_term(
            inner.lease,
            inner.root_words,
            prepared,
            base,
        )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            inner
                .roots
                .publish_rewritten(&inner.heap.region_set, inner.lease, rewritten);
        }
        inner.heap.settle_region_set_install_report(&commit.report);
        *exported_slot = commit.exported_root;
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}

impl ProcessRegionModuleLiteralBatchInstaller<'_, '_> {
    /// Commit all activated values and return their opaque ordered cohort.
    ///
    /// The RegionSet swap is the sole irreversible point. After it succeeds,
    /// existing-root rewrites, all five binary-vheap policy assignments, and
    /// cohort construction are allocation-free and infallible.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots and every heap-policy word remain unchanged.
    pub fn install(
        self,
    ) -> Result<ProcessRegionModuleLiteralBatchInstallCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut inner,
            prepared,
        } = self;
        let base = inner.heap.region_set_binary_vheap_base();
        let commit = inner
            .heap
            .region_set
            .install_prepared_same_vm_module_literal_batch(
                inner.lease,
                inner.root_words,
                prepared,
                base,
            )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            inner
                .roots
                .publish_rewritten(&inner.heap.region_set, inner.lease, rewritten);
        }
        inner.heap.settle_region_set_install_report(&commit.report);
        Ok(ProcessRegionModuleLiteralBatchInstallCommit {
            built_results: ProcessBuiltTermCohort {
                words: commit.exported_roots,
                _thread_bound: core::marker::PhantomData,
            },
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}

impl ProcessRegionOwnedTermCohortInstaller<'_, '_, '_> {
    /// Commit every owned field and fill the prepared unpublished slots.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots, output slots, and every heap-policy word remain unchanged.
    pub fn install(
        self,
    ) -> Result<ProcessRegionOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut inner,
            prepared,
            output_slots,
        } = self;
        let base = inner.heap.region_set_binary_vheap_base();
        let commit = inner
            .heap
            .region_set
            .install_prepared_same_vm_owned_term_cohort(
                inner.lease,
                inner.root_words,
                prepared,
                base,
            )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            inner
                .roots
                .publish_rewritten(&inner.heap.region_set, inner.lease, rewritten);
        }
        inner.heap.settle_region_set_install_report(&commit.report);
        debug_assert_eq!(output_slots.len(), commit.exported_roots.len());
        output_slots.copy_from_slice(&commit.exported_roots);
        Ok(ProcessRegionOwnedTermCohortInstallCommit {
            installed_values: output_slots.len(),
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}

impl ProcessRegionOwnedTermImportBatchInstaller<'_, '_, '_> {
    /// Commit all imported sources and fill the unpublished output cohort.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots, output slots, and every heap-policy word remain unchanged.
    pub fn install_import_batch(
        self,
    ) -> Result<ProcessRegionOwnedTermCohortInstallCommit, RegionSetFragmentInstallFailure> {
        let Self {
            mut inner,
            prepared,
            output_slots,
        } = self;
        let base = inner.heap.region_set_binary_vheap_base();
        let commit = inner
            .heap
            .region_set
            .install_prepared_same_vm_owned_term_import_batch(
                inner.lease,
                inner.root_words,
                prepared,
                base,
            )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            inner
                .roots
                .publish_rewritten(&inner.heap.region_set, inner.lease, rewritten);
        }
        inner.heap.settle_region_set_install_report(&commit.report);
        debug_assert_eq!(output_slots.len(), commit.exported_roots.len());
        output_slots.copy_from_slice(&commit.exported_roots);
        Ok(ProcessRegionOwnedTermCohortInstallCommit {
            installed_values: output_slots.len(),
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}

impl ProcessRegionFragmentInstaller<'_, '_> {
    /// Install one whole heap-only mailbox payload and optional live label.
    ///
    /// The caller supplies unpublished holder slots whose shape was reserved
    /// from this exact cohort before root-inventory preparation. After the
    /// RegionSet commit, every holder, root, and policy assignment is
    /// infallible.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication Fragment install failure. Existing
    /// roots, output slots, and every heap-policy word remain unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the supplied live-label slot shape differs from the prepared
    /// cohort, which violates the caller's reservation invariant.
    pub fn install_prepared_mailbox_cohort(
        mut self,
        cohort: RegionSetDetachedMailboxCohort,
        payload_slot: &mut ExecutionWord,
        mut live_label_slot: Option<&mut ExecutionWord>,
    ) -> Result<ProcessRegionFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        assert_eq!(
            cohort.has_live_label(),
            live_label_slot.is_some(),
            "a prepared mailbox publication reserves the exact typed role slots"
        );
        let base = self.heap.region_set_binary_vheap_base();
        let commit = self.heap.region_set.install_detached_mailbox_cohort(
            self.lease,
            self.root_words,
            cohort,
            base,
        )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            self.roots
                .publish_rewritten(&self.heap.region_set, self.lease, rewritten);
        }
        self.heap.settle_region_set_install_report(&commit.report);
        *payload_slot = commit.payload_root;
        if let Some(slot) = live_label_slot.as_mut() {
            **slot = commit
                .live_label_root
                .expect("the prepared live-label role has one destination root");
        }
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }

    /// Install one move-only detached value into one unpublished holder slot.
    ///
    /// Inline values mint directly in the already validated owner. A selected
    /// Fragment installs only its reachable graph. Fitting tuple and cons
    /// graphs preserve the backing; other imports replace it atomically.
    /// Rejection preserves the complete existing root inventory and all five
    /// binary-vheap policy words.
    ///
    /// # Errors
    ///
    /// Returns the exact detached-value or Fragment install failure before a
    /// rejected state is published.
    pub fn install_prepared_detached_term(
        mut self,
        detached: DetachedTerm,
        exported_slot: &mut ExecutionWord,
    ) -> Result<ProcessRegionFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let base = self.heap.region_set_binary_vheap_base();
        let commit = self.heap.region_set.install_detached_term(
            self.lease,
            self.root_words,
            detached,
            base,
        )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            self.roots
                .publish_rewritten(&self.heap.region_set, self.lease, rewritten);
        }
        self.heap.settle_region_set_install_report(&commit.report);
        *exported_slot = commit.exported_root;
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }

    /// Install one detached value and return its opaque unpublished result.
    ///
    /// This purpose-specific trap-resume terminal keeps the installed execution
    /// word below the process heap boundary. The scheduler may consume the
    /// returned [`ProcessBuiltTerm`] only through its private result partition.
    ///
    /// # Errors
    ///
    /// Returns a detached-source or destination-install rejection before publication.
    pub fn install_prepared_detached_term_built(
        mut self,
        detached: DetachedTerm,
    ) -> Result<
        (ProcessBuiltTerm, ProcessRegionFragmentInstallCommit),
        RegionSetFragmentInstallFailure,
    > {
        let base = self.heap.region_set_binary_vheap_base();
        let commit = self.heap.region_set.install_detached_term(
            self.lease,
            self.root_words,
            detached,
            base,
        )?;
        if let Some(rewritten) = &commit.rewritten_existing_roots {
            self.roots
                .publish_rewritten(&self.heap.region_set, self.lease, rewritten);
        }
        self.heap.settle_region_set_install_report(&commit.report);
        Ok((
            ProcessBuiltTerm {
                cohort_outputs: None,
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            ProcessRegionFragmentInstallCommit {
                report: commit.report,
                retirement_incident: commit.retirement_incident,
            },
        ))
    }

    /// Consume one unique Fragment and atomically install all declared roots.
    ///
    /// `exported_slots` must be the already reserved, unpublished holder
    /// cohort. Its length is checked by the RegionSet planner before owner
    /// publication. After that publication every assignment here is
    /// infallible: the complete old inventory is rewritten, both binary
    /// virtual-heap totals are replaced, and every exported slot is filled.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication RegionSet failure. Existing roots,
    /// exported slots, and every heap-policy word remain unchanged.
    ///
    /// # Panics
    ///
    /// Panics only if a successful RegionSet plan returns a different export
    /// arity than it validated before publication.
    pub fn install_prepared_fragment(
        mut self,
        fragment: SealedUniqueFragment,
        exported_slots: &mut [ExecutionWord],
    ) -> Result<ProcessRegionFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let base = self.heap.region_set_binary_vheap_base();
        let commit = self.heap.region_set.install_fragment_root_batch(
            self.lease,
            self.root_words,
            fragment,
            exported_slots.len(),
            base,
        )?;
        assert_eq!(
            commit.exported_roots.len(),
            exported_slots.len(),
            "the RegionSet planner validates the reserved export arity before publication"
        );
        self.roots.publish_rewritten(
            &self.heap.region_set,
            self.lease,
            &commit.rewritten_existing_roots,
        );
        self.heap.settle_region_set_install_report(&commit.report);
        exported_slots.copy_from_slice(&commit.exported_roots);
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}

use crate::rootset::Rootset;
use crate::stats::GcStats;

// ---------------------------------------------------------------------------
// Constants (BEAM defaults)
// ---------------------------------------------------------------------------

/// Initial young-generation collection threshold.
///
/// Matches BEAM's `H_DEFAULT_SIZE = 233`. The value is in BEAM words. Both
/// collectors compare it with physical BEAM-word occupancy.
pub const INITIAL_HEAP_SIZE: usize = 233;

#[inline]
fn young_binary_vheap_is_full(used: usize, limit: usize) -> bool {
    used > limit
}

#[inline]
fn old_binary_vheap_is_full(used: usize, limit: usize) -> bool {
    used >= limit
}

fn hibernate_region_set_young_limit(live_words: usize) -> usize {
    INITIAL_HEAP_SIZE.max(live_words.saturating_add(1))
}

/// Resize a binary virtual heap after a collection has measured what survived.
///
/// This is OTP's `do_next_vheap_size`, a three-band hysteresis rather than the
/// Fibonacci table that [`next_bin_vheap_size`] applies. The distinction is
/// load-bearing and easy to get wrong: the table rounds the *floor* a user
/// requests through `process_flag(min_bin_vheap_size, N)`, while a collection
/// resizes the live limit by ratio.
///
/// - Above 75% occupancy (`vheap / 3 > vheap_sz / 4`), grow by the golden ratio
///   repeatedly until the band clears.
/// - Below 25%, halve.
/// - Between, hold.
///
/// The growth loop keeps OTP's overflow guard: a multiplication that fails to
/// increase the value returns the current size rather than spinning.
///
/// Differentially verified against OTP 29.0.5: a process holding 65536 words of
/// binary payload reports `bin_vheap_block_size == 75110` (`46422 * 1.618`),
/// not the neighbouring table entry `75113`.
fn do_next_bin_vheap_size(vheap: usize, vheap_sz: usize) -> usize {
    if vheap / 3 > vheap_sz / 4 {
        let mut vheap_sz = vheap_sz;
        while vheap / 3 > vheap_sz / 4 {
            // OTP performs this in `double` and truncates back, so the same
            // rounding has to happen here for the reported block sizes to match.
            let grown = (vheap_sz as f64 * 1.618) as usize;
            if grown <= vheap_sz {
                return vheap_sz;
            }
            vheap_sz = grown;
        }
        return vheap_sz;
    }
    if vheap < vheap_sz / 4 {
        return vheap_sz >> 1;
    }
    vheap_sz
}

/// Minimum binary virtual heap size for a fresh process.
///
/// Matches BEAM's `BIN_VH_MIN_SIZE`, defined as
/// `erts_next_heap_size(VH_DEFAULT_SIZE, 0)` where `VH_DEFAULT_SIZE = 32768`;
/// the Fibonacci-rounded result is 46422 on 64-bit OTP 29.
///
/// This is the floor that `process_flag(min_bin_vheap_size, N)` enforces:
/// any requested value below this constant is clamped to `BIN_VH_MIN_SIZE`.
/// Verified differentially against OTP 29: setting `min_bin_vheap_size` to 100
/// stores 46422, and a fresh process reports `{min_bin_vheap_size, 46422}`
/// before any explicit flag set.
pub const BIN_VH_MIN_SIZE: usize = 46422;

/// Maximum heap size (words) for the 64-bit BEAM, mirroring OTP's runtime
/// computation in `erts_init_gc`:
///   `max_heap_size = ((Uint64)1 << 53) / sizeof(Eterm)`
/// On 64-bit `sizeof(Eterm) = 8`, so `(1u64 << 53) / 8 = (1u64 << 50)`.
///
/// `build_heap_sizes` stops adding stage-2 entries when the next value
/// would exceed this limit (identical to OTP's `heap_sizes[i] > max_heap_size`
/// check). This gives 137 entries on 64-bit OTP 29.
const HEAP_SIZE_MAX_WORDS: usize = (1u64 << 53) as usize / 8;

/// Number of entries in `HEAP_SIZES` on a 64-bit target.
///
/// OTP computes `num_heap_sizes` at startup by filling `heap_sizes[]` until
/// the next 20%-growth entry would exceed `max_heap_size`
/// (`((Uint64)1 << 53) / sizeof(Eterm)` words). This yields 137 entries on
/// OTP 29 64-bit.
///
/// Differential oracle: `erlang:system_info(heap_sizes)` on OTP 29 returns a
/// 137-element list. DREAM must match.
const NUM_HEAP_SIZES: usize = 137;

/// OTP's precomputed heap-size growth table (`heap_sizes[]`).
///
/// Mirrors the 64-bit BEAM table:
/// - `s[0] = 12`, `s[1] = 38` (seeds).
/// - indices 2..=22: Fibonacci+1 (`s[i] = s[i-1] + s[i-2] + 1`).
/// - indices 23..: 20% growth, stopping when the next entry would exceed
///   `HEAP_SIZE_MAX_WORDS` (identical to OTP's break condition).
///
/// The interpreter's `process_info(heap_size)` / `total_heap_size` results
/// are read straight off these sizes, so the sequence must match C BEAM
/// exactly.
const HEAP_SIZES: [usize; NUM_HEAP_SIZES] = build_heap_sizes();

/// Build [`HEAP_SIZES`] at compile time.
const fn build_heap_sizes() -> [usize; NUM_HEAP_SIZES] {
    let mut sizes = [0usize; NUM_HEAP_SIZES];
    sizes[0] = 12;
    sizes[1] = 38;

    // Stage 1 (indices 2..=22): Fibonacci + 1.
    let mut i = 2;
    while i < 23 {
        sizes[i] = sizes[i - 1] + sizes[i - 2] + 1;
        i += 1;
    }

    // Stage 2 (indices 23..): 20% growth, stopping (and NOT including)
    // any entry that would exceed HEAP_SIZE_MAX_WORDS. This mirrors OTP's
    // `if (heap_sizes[i] > max_heap_size) { i--; break; }` in erl_gc.c:285.
    while i < NUM_HEAP_SIZES {
        let next = sizes[i - 1] + sizes[i - 1] / 5;
        // Compile-time assert: if `next` would exceed the limit we have
        // computed NUM_HEAP_SIZES incorrectly. The const-eval panic catches
        // this at build time.
        assert!(
            next <= HEAP_SIZE_MAX_WORDS,
            "heap_sizes entry exceeds OTP max"
        );
        sizes[i] = next;
        i += 1;
    }

    sizes
}

/// Maximum number of minor GCs before a major GC is forced.
///
/// OTP default: `u16::MAX` (initialised as `(erts_aint32_t) ((Uint16) -1)`).
/// In practice, OTP forces a full sweep on heap pressure rather than hitting
/// this counter. DREAM keeps the same high default.
pub const DEFAULT_MAX_MINOR_GCS: u16 = u16::MAX;

/// The OTP heap-size growth table as a slice, for `erlang:system_info(heap_sizes)`.
///
/// Backed by OTP's `heap_sizes[]` table and the `erts_next_heap_size/1`
/// search. `system_info(heap_sizes)` returns this table as a list of
/// integers.
///
/// OTP 29 (64-bit): 137 entries, starting `[12, 38, 51, 90, 142, ...]`.
pub fn heap_sizes_slice() -> &'static [usize] {
    &HEAP_SIZES
}

/// Round a requested `min_bin_vheap_size` to OTP's stored value: floor at
/// [`BIN_VH_MIN_SIZE`], then round UP to the next heap-size table entry.
///
/// This convenience uses the boot default. VM-local control paths whose
/// `system_flag/2` floor may have changed use
/// [`next_bin_vheap_size_with_floor`] instead. OTP runs the requested value
/// through `erts_next_heap_size`, which returns the smallest internal heap-size
/// table entry `>= N`: the same Fibonacci/20% growth table that backs
/// `system_info(heap_sizes)`. Combined with the boot `BIN_VH_MIN_SIZE` floor
/// (itself a table entry, `46422`), the stored value is the smallest table entry
/// `>= max(N, BIN_VH_MIN_SIZE)`.
///
/// Differential oracle (OTP 29): `process_flag(min_bin_vheap_size, 50000)`
/// stores `75113` (50000 falls between the `46422` and `75113` entries);
/// `46422` stays `46422`; any value below the floor stores `46422`.
///
/// Requests larger than every bounded table entry saturate at the last entry.
/// C BEAM terminates when `erts_next_heap_size` cannot find a successor;
/// DREAM uses the same fail-closed saturation as its generation sizing rather
/// than publishing a value outside the supported heap geometry.
pub fn next_bin_vheap_size(requested: usize) -> usize {
    next_bin_vheap_size_with_floor(requested, BIN_VH_MIN_SIZE)
}

/// Round a binary-vheap request against an explicit VM-local floor.
///
/// OTP's mutable `BIN_VH_MIN_SIZE` is the floor for process and spawn options,
/// while `system_flag(min_bin_vheap_size, N)` replaces that global with the
/// heap-table ceiling of `N` itself. Passing zero as `floor` models the system
/// flag; passing the current VM default models a process-local update.
///
/// OTP 29.0.5 source: `erts/emulator/beam/bif.c`, the
/// `am_min_bin_vheap_size` arms of `process_flag_2` and `system_flag_2`.
pub fn next_bin_vheap_size_with_floor(requested: usize, floor: usize) -> usize {
    let floored = requested.max(floor);
    next_heap_size(floored, 0)
}

// ---------------------------------------------------------------------------
// ProcessHeap
// ---------------------------------------------------------------------------

/// Complete per-process binary virtual-heap policy.
///
/// OTP stores these five words on `Process`. DREAM keeps them behind one
/// private value so a heap transaction can publish usage, limits, and floor
/// with one assignment. Physical RegionSet reports remain the two usage
/// totals; they are inputs to this process-owned policy, not partial policy
/// authorities.
///
/// OTP 29.0.5 source: `erts/emulator/beam/erl_process.h` (`Process` and
/// `ErtsMessage` off-heap state), `erts/emulator/beam/erl_gc.h`
/// (`ERTS_IS_GC_DESIRED_INTERNAL`), and `erts/emulator/beam/erl_gc.c`
/// (`sweep_off_heap` and `do_next_vheap_size`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessBinaryVHeapPolicy {
    /// Young off-heap binary payload, in BEAM words (`MSO(p).overhead`).
    bin_vheap: usize,
    /// Young virtual-heap limit (`bin_vheap_sz`).
    bin_vheap_sz: usize,
    /// Promoted off-heap binary payload, in BEAM words (`bin_old_vheap`).
    bin_old_vheap: usize,
    /// Promoted virtual-heap limit (`bin_old_vheap_sz`).
    bin_old_vheap_sz: usize,
    /// Process-local floor for both virtual-heap limits (`min_vheap_size`).
    min_bin_vheap_size: usize,
}

impl ProcessBinaryVHeapPolicy {
    fn new(min_bin_vheap_size: usize) -> Self {
        Self {
            bin_vheap: 0,
            bin_vheap_sz: min_bin_vheap_size,
            bin_old_vheap: 0,
            bin_old_vheap_sz: min_bin_vheap_size,
            min_bin_vheap_size,
        }
    }

    /// Replace physical young and old usage while preserving policy limits.
    fn with_imported_usage(self, bin_vheap: usize, bin_old_vheap: usize) -> Self {
        Self {
            bin_vheap,
            bin_old_vheap,
            ..self
        }
    }

    /// Settle one minor collection from its complete physical usage report.
    fn after_minor(self, bin_vheap: usize, bin_old_vheap: usize) -> Self {
        Self {
            bin_vheap,
            bin_vheap_sz: do_next_bin_vheap_size(bin_vheap, self.bin_vheap_sz)
                .max(self.min_bin_vheap_size),
            bin_old_vheap,
            ..self
        }
    }

    /// Settle one full or hibernate collection.
    ///
    /// OTP resizes the old limit from the young usage observed before the
    /// sweep, resets old usage, and resizes the young limit from survivors.
    fn after_full_sweep(self, young_before: usize, surviving_young: usize) -> Self {
        Self {
            bin_vheap: surviving_young,
            bin_vheap_sz: do_next_bin_vheap_size(surviving_young, self.bin_vheap_sz)
                .max(self.min_bin_vheap_size),
            bin_old_vheap: 0,
            bin_old_vheap_sz: do_next_bin_vheap_size(young_before, self.bin_old_vheap_sz)
                .max(self.min_bin_vheap_size),
            min_bin_vheap_size: self.min_bin_vheap_size,
        }
    }

    /// Replace only the floor, matching OTP `process_flag/2`.
    fn with_minimum(self, min_bin_vheap_size: usize) -> Self {
        Self {
            min_bin_vheap_size,
            ..self
        }
    }
}

/// Per-process heap with a young and an old generation.
///
/// Each DREAM process owns exactly one `ProcessHeap`. Allocation always
/// lands in the young generation. The GC runs synchronously in the
/// process's scheduler slot (stop-the-world for the individual process;
/// other processes on other schedulers continue running).
///
/// # Ownership
///
/// The heap is owned and accessed exclusively by its process while that
/// process holds a scheduler slot. Cross-process value transfer uses detached
/// ownership. A complete resident handoff may move the unique original heap
/// under its admitted holder inventory; the heap itself is never shared.
pub struct ProcessHeap {
    /// Sole owner of both direct generations and every cold descriptor.
    region_set: RegionSetOwner,
    /// Capacity limit for the young generation before triggering GC.
    young_limit: usize,
    /// Capacity limit for the old generation before triggering a major GC.
    old_limit: usize,
    /// Parallel BEAM-semantic young capacity used by max-heap accounting.
    ///
    /// RegionSet physically contains selected off-heap mailbox graphs. This
    /// limit follows the same sizing transitions while excluding storage that
    /// OTP keeps in message fragments.
    max_heap_limits: MaxHeapSizeLimits,
    /// Atomic owner of young/old binary usage, their limits, and their floor.
    binary_vheap_policy: ProcessBinaryVHeapPolicy,
    /// Number of minor GCs performed since the last major GC.
    minor_gc_count: u16,
    /// Maximum minor GCs before a major GC is forced.
    ///
    /// OTP default: `u16::MAX`. See `DEFAULT_MAX_MINOR_GCS`.
    max_minor_gcs: u16,
    /// Fresh copied arguments have not yet crossed a collection boundary.
    has_collected: bool,
    /// Cumulative semantic words committed by selected construction.
    committed_allocation_words: u64,
    cold_collection_baseline_words: usize,
}

#[cfg(target_pointer_width = "64")]
const _: [(); 104] = [(); core::mem::size_of::<ProcessHeap>()];

/// A preflighted receiver tail lent inside the original arrival transaction.
/// No current words are available until the original staged commit is consumed.
#[doc(hidden)]
pub struct ProcessGraphCopyCommitLoan<'a> {
    term: dreamvm_term::RegionSetGraphCopyCommitLoan<'a>,
    committed_allocation_words: &'a mut u64,
    binary_vheap_policy: &'a mut ProcessBinaryVHeapPolicy,
}

impl ProcessGraphCopyCommitLoan<'_> {
    /// Commit and account the staged receiver graph without allocating.
    /// # Errors
    /// Returns original publication refusal before writing any destination word.
    pub fn commit(self) -> Result<ProcessBuiltTerm, RegionSetTermBuildRejection> {
        let commit = self.term.commit()?;
        *self.committed_allocation_words = self
            .committed_allocation_words
            .saturating_add(u64::try_from(commit.allocation_words).unwrap_or(u64::MAX));
        *self.binary_vheap_policy = self.binary_vheap_policy.with_imported_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(ProcessBuiltTerm {
            word: commit.exported_root,
            cohort_outputs: commit.cohort_outputs,
            _thread_bound: core::marker::PhantomData,
        })
    }
}

/// Inert custody of the exact heap admitted for a complete resident handoff.
///
/// The scheduler seals all holder categories through the preparation callback
/// before withdrawing the resident. This carrier owns the original heap, not
/// a copy, and exposes no projection, collection or mutation operation.
#[doc(hidden)]
#[must_use = "the original heap must install or retire"]
pub struct ProcessHeapOwnerTransfer {
    heap: ProcessHeap,
    identity: RegionRootScanIdentity,
}

/// Exact original-heap join produced only by consuming transfer custody.
///
/// This nonclone receipt is not a complete interpreter or destination-seat
/// certificate. The upper resident installer must combine it with the whole
/// original interpreter transfer and consume it after validating all holders.
#[doc(hidden)]
#[must_use = "consume the heap join with the complete resident installation"]
pub struct ProcessHeapOwnerInstallReceipt {
    identity: RegionRootScanIdentity,
}

/// Refusal before the original heap or its transfer custody is consumed.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessHeapOwnerTransferFailure<InventoryError> {
    /// The lease cannot qualify the original heap.
    TermDomain(TermDomainClockRejection),
    /// The scheduler's complete holder admission refuses.
    Inventory(InventoryError),
    /// The installed scope no longer names the original publication.
    PublicationChanged,
}

impl ProcessHeapOwnerTransfer {
    /// Install the same unique heap under a destination scheduler lease.
    ///
    /// # Errors
    /// Returns the entire unchanged carrier on lease or publication refusal.
    #[allow(clippy::result_large_err, reason = "refusal preserves the unique heap")]
    pub fn install(
        self,
        lease: &SchedulerTermLease,
    ) -> Result<
        (ProcessHeap, ProcessHeapOwnerInstallReceipt),
        (
            ProcessHeapOwnerTransferFailure<core::convert::Infallible>,
            Self,
        ),
    > {
        let identity = match self.heap.region_set.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(error) => return Err((ProcessHeapOwnerTransferFailure::TermDomain(error), self)),
        };
        if !self.identity.same_publication(&identity) {
            return Err((ProcessHeapOwnerTransferFailure::PublicationChanged, self));
        }
        Ok((
            self.heap,
            ProcessHeapOwnerInstallReceipt {
                identity: self.identity,
            },
        ))
    }
}

impl ProcessHeapOwnerInstallReceipt {
    /// Return an unpublished installation to its original admitted flight.
    ///
    /// Target holder preflight may refuse after the heap installs. Before any
    /// execution or collection, the unchanged receipt rejoins that exact heap
    /// without rescanning an interpreter that is still inert transfer custody.
    /// The source retains its complete inventory and rollback seat separately.
    ///
    /// # Errors
    /// Refusal preserves both original heap and unique installation receipt.
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves exact rollback custody"
    )]
    pub fn undo_install(
        self,
        heap: ProcessHeap,
        lease: &SchedulerTermLease,
    ) -> Result<
        ProcessHeapOwnerTransfer,
        (
            ProcessHeapOwnerTransferFailure<core::convert::Infallible>,
            ProcessHeap,
            Self,
        ),
    > {
        let identity = match heap.region_set.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(error) => {
                return Err((
                    ProcessHeapOwnerTransferFailure::TermDomain(error),
                    heap,
                    self,
                ));
            }
        };
        if !self.identity.same_publication(&identity) {
            return Err((
                ProcessHeapOwnerTransferFailure::PublicationChanged,
                heap,
                self,
            ));
        }
        Ok(ProcessHeapOwnerTransfer {
            heap,
            identity: self.identity,
        })
    }

    /// Requalify this original-heap join against the actual installed scope.
    ///
    /// The upper installer validates every retained holder before consuming
    /// this receipt. A failure preserves both receipt and whole interpreter
    /// custody; a successful complete restore consumes the receipt once.
    ///
    /// # Errors
    /// Returns exact lease refusal or changed original publication.
    pub fn validate(
        &self,
        scope: &ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), ProcessHeapOwnerTransferFailure<core::convert::Infallible>> {
        let identity = scope
            .heap
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessHeapOwnerTransferFailure::TermDomain)?;
        if !self.identity.same_publication(&identity) {
            return Err(ProcessHeapOwnerTransferFailure::PublicationChanged);
        }
        Ok(())
    }
}

struct MaxHeapSizeLimits {
    young: usize,
    old: usize,
}

struct MaxHeapCollectionSizing {
    kind: RegionSetCollectionKind,
    young_before: usize,
    young_kept: usize,
    old_before: usize,
    young_after: usize,
    old_after: usize,
    min_heap_size: usize,
    reserved_young_words: usize,
}

struct RegionSetCollectionPolicy {
    kind: RegionSetCollectionKind,
    min_heap_size: usize,
    reserved_young_words: usize,
    excluded_roots: Option<RegionSetCollectionRootRange>,
}

impl ProcessHeap {
    /// Cumulative committed construction words, excluding collection relocation.
    #[must_use]
    pub fn committed_allocation_words(&self) -> u64 {
        self.committed_allocation_words
    }

    fn account_constructed_words(&mut self, words: usize) {
        self.committed_allocation_words = self
            .committed_allocation_words
            .saturating_add(u64::try_from(words).unwrap_or(u64::MAX));
    }

    /// Build one owned-role semantic plan through a private zero-root owner.
    ///
    /// The source remains recoverable through every allocation, qualification,
    /// and install rejection before the temporary RegionSet commits. Success
    /// returns only canonical immutable ownership. No process root inventory or
    /// compatibility `Term` crosses this transaction.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "retry returns the exact move-only source roles and plan without allocating"
    )]
    pub fn build_off_vm_owned_plan_recoverable<ResolveError>(
        lease: &SchedulerTermLease,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>
        + OwnedTermCohortAtomResolver<Error = ResolveError>,
    ) -> Result<(OwnedTerm, bool), OffVmRecoverableOwnedTermBuildFailure> {
        Self::build_off_vm_owned_plan_qualified_recoverable(lease, owned, plan, resolve_atom)
            .map_err(|failure| failure.outcome)
    }

    /// Build recoverably while retaining the exact prepublication rejection.
    ///
    /// The caller may distinguish permanent resolver refusal from storage
    /// pressure without losing the unchanged source roles and plan.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "the function and its transaction closure retain exact rejected owners without allocating"
    )]
    pub fn build_off_vm_owned_plan_qualified_recoverable<ResolveError>(
        lease: &SchedulerTermLease,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>
        + OwnedTermCohortAtomResolver<Error = ResolveError>,
    ) -> Result<(OwnedTerm, bool), OffVmQualifiedOwnedTermBuildFailure<ResolveError>> {
        use core::convert::Infallible;

        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let mut heap = match Self::new_in_term_domain(lease) {
            Ok(heap) => heap,
            Err(_) => {
                return Err(OffVmQualifiedOwnedTermBuildFailure {
                    preparation: None,
                    outcome: OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned: owned.take().expect("the rejected source retains its roles"),
                        plan: plan.take().expect("the rejected source retains its plan"),
                    },
                });
            }
        };
        heap.with_term_scope(|mut scope| {
            let installer = match scope.prepare_guarded_owned_term_term_build(
                lease,
                &mut owned,
                &mut plan,
                resolve_atom,
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            ) {
                Ok(installer) => installer,
                Err(failure) => {
                    return Err(OffVmQualifiedOwnedTermBuildFailure {
                        preparation: Some(failure),
                        outcome: OffVmRecoverableOwnedTermBuildFailure::Retry {
                            owned: owned
                                .take()
                                .expect("precommit rejection restores exact roles"),
                            plan: plan
                                .take()
                                .expect("precommit rejection restores the exact plan"),
                        },
                    });
                }
            };
            match installer.build_owned() {
                Ok((built, _objects, _words, retirement_incident)) => {
                    Ok((built, retirement_incident))
                }
                Err(ProcessRecoverableOwnedTermBuildFailure::Install {
                    owned,
                    plan,
                    failure,
                }) => {
                    if matches!(
                        failure.rejection,
                        dreamvm_term::RegionSetFragmentInstallRejection::SourceVmMismatch
                            | dreamvm_term::RegionSetFragmentInstallRejection::InvalidSource
                    ) {
                        // Retrying an unchanged foreign or invalid source cannot
                        // repair its provenance or semantic plan. Retire the
                        // original roles only at this consuming terminal, with
                        // destructor panic containment.
                        let mut retirement_incident = failure.retirement_incident;
                        for owner in owned {
                            if let Err(incident) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop(owner)
                                }))
                            {
                                core::mem::forget(incident);
                                retirement_incident = true;
                            }
                        }
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(plan)))
                        {
                            core::mem::forget(incident);
                            retirement_incident = true;
                        }
                        Err(OffVmQualifiedOwnedTermBuildFailure {
                            preparation: None,
                            outcome: OffVmRecoverableOwnedTermBuildFailure::Fatal {
                                retirement_incident,
                            },
                        })
                    } else {
                        Err(OffVmQualifiedOwnedTermBuildFailure {
                            preparation: None,
                            outcome: OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan },
                        })
                    }
                }
                Err(
                    ProcessRecoverableOwnedTermBuildFailure::Detach {
                        retirement_incident,
                        ..
                    }
                    | ProcessRecoverableOwnedTermBuildFailure::Publication {
                        retirement_incident,
                        ..
                    },
                ) => Err(OffVmQualifiedOwnedTermBuildFailure {
                    preparation: None,
                    outcome: OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    },
                }),
            }
        })
    }

    /// Build one zero-root semantic plan for an off-VM selected destination.
    ///
    /// The temporary RegionSet and its empty root inventory remain private to
    /// this call. Success returns only an immutable canonical owner plus the
    /// contained retirement bit from the owner swap. The caller must retain
    /// its higher-level semantic source until this function succeeds so every
    /// precommit rejection can be retried without reconstructing a term.
    ///
    /// # Errors
    ///
    /// Returns a typed phase-aware rejection. A postcommit rejection must be
    /// contained as terminal destination failure rather than retried.
    #[doc(hidden)]
    pub fn build_off_vm_owned_plan<ResolveError>(
        lease: &SchedulerTermLease,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>,
    ) -> Result<(OwnedTerm, bool), OffVmOwnedTermBuildFailure<ResolveError>> {
        let mut heap =
            Self::new_in_term_domain(lease).map_err(OffVmOwnedTermBuildFailure::Owner)?;
        let root_map = TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
            .map_err(OffVmOwnedTermBuildFailure::RootMap)?;
        let (detached, _objects, _words, retirement_incident) =
            heap.with_term_scope(|mut scope| {
                scope
                    .prepare_term_build(lease, plan, root_map, resolve_atom, |_admission| {
                        Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                    })
                    .map_err(OffVmOwnedTermBuildFailure::Preparation)?
                    .build_detached()
                    .map_err(|failure| match failure {
                        ProcessDetachedTermBuildFailure::Build(failure) => {
                            OffVmOwnedTermBuildFailure::Build(failure)
                        }
                        ProcessDetachedTermBuildFailure::Detach(failure) => {
                            OffVmOwnedTermBuildFailure::Detach(failure)
                        }
                    })
            })?;
        let owned = detached
            .into_owned()
            .map_err(OffVmOwnedTermBuildFailure::Publication)?;
        Ok((owned, retirement_incident))
    }

    /// Snapshot heap-only scalar state without exposing its owner.
    ///
    /// # Panics
    /// Panics if the published B5 allocation header cannot be qualified.
    #[doc(hidden)]
    #[must_use]
    pub fn observation(&self) -> ProcessHeapObservation {
        Self::observe_fields(self)
    }

    fn observe_fields(&self) -> ProcessHeapObservation {
        let (young_len, old_len) = self.region_set.generation_word_lens();
        let cold_words = self.region_set.occupied_cold_record_words();
        let cold_allocation_words = cold_words.saturating_sub(self.cold_collection_baseline_words);
        ProcessHeapObservation {
            allocated_backing_bytes: self.region_set.published_backing_requested_bytes(),
            young_limit: self.young_limit(),
            cold_allocation_words,
            cold_allocation_pressure: cold_allocation_words > self.young_limit(),
            old_limit: self.old_limit(),
            young_len,
            old_len,
            bin_vheap: self.bin_vheap(),
            bin_vheap_size: self.bin_vheap_size(),
            bin_old_vheap: self.bin_old_vheap(),
            bin_old_vheap_size: self.bin_old_vheap_size(),
            min_bin_vheap_size: self.binary_vheap_policy.min_bin_vheap_size,
            minor_gcs: self.minor_gc_count(),
            max_minor_gcs: self.max_minor_gcs(),
            has_collected: self.has_collected,
            max_heap_young_limit: self.max_heap_limits.young,
            max_heap_old_limit: self.max_heap_limits.old,
        }
    }

    /// Project the two physical RegionSet usage totals from the whole process
    /// policy. The term layer neither owns nor reconstructs the three limit
    /// words.
    fn region_set_binary_vheap_base(&self) -> RegionSetFragmentInstallVHeapBase {
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: self.binary_vheap_policy.bin_vheap,
            old_binary_words: self.binary_vheap_policy.bin_old_vheap,
        }
    }

    /// Publish one RegionSet replacement's physical usage into the complete
    /// process policy while preserving its limits and floor.
    fn settle_region_set_binary_usage(&mut self, young: usize, old: usize) {
        self.binary_vheap_policy = self.binary_vheap_policy.with_imported_usage(young, old);
    }

    fn settle_region_set_install_report(&mut self, report: &RegionSetFragmentInstallReport) {
        self.account_constructed_words(report.imported_allocation_words);
        self.settle_region_set_binary_usage(
            report.replacement_young_binary_words,
            report.replacement_old_binary_words,
        );
    }

    /// Create the sole process heap inside one scheduler term domain.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, allocation, or RegionSet layout
    /// rejection before publishing a process heap.
    pub fn new_in_term_domain(
        lease: &SchedulerTermLease,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        Self::with_capacity_in_term_domain(lease, INITIAL_HEAP_SIZE)
    }

    /// Create a process heap with an exact young-generation policy limit.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, allocation, or RegionSet layout
    /// rejection before publishing a process heap.
    pub fn with_capacity_in_term_domain(
        lease: &SchedulerTermLease,
        initial_young: usize,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        Self::with_capacity_and_min_bin_vheap_size_in_term_domain(
            lease,
            initial_young,
            BIN_VH_MIN_SIZE,
            BIN_VH_MIN_SIZE,
        )
    }

    /// Create a fresh RegionSet-backed heap with binary virtual-heap policy.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, allocation, or RegionSet layout
    /// rejection before publishing a process heap.
    pub fn with_capacity_and_min_bin_vheap_size_in_term_domain(
        lease: &SchedulerTermLease,
        initial_young: usize,
        requested_min_bin_vheap_size: usize,
        vm_min_bin_vheap_size: usize,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        let min_bin_vheap_size =
            next_bin_vheap_size_with_floor(requested_min_bin_vheap_size, vm_min_bin_vheap_size);
        Ok(Self {
            region_set: RegionSetOwner::new_empty(lease)?,
            young_limit: initial_young,
            old_limit: 0,
            max_heap_limits: MaxHeapSizeLimits {
                young: initial_young,
                old: 0,
            },
            binary_vheap_policy: ProcessBinaryVHeapPolicy::new(min_bin_vheap_size),
            minor_gc_count: 0,
            max_minor_gcs: DEFAULT_MAX_MINOR_GCS,
            has_collected: false,
            committed_allocation_words: 0,
            cold_collection_baseline_words: 0,
        })
    }

    /// Admit all original holders before entering unique heap transfer custody.
    ///
    /// The scheduler callback seals its canonical complete RootInventory.
    /// Admission cannot mutate the heap or mint a destination execution seat.
    /// The source keeps its original resident rollback seat separately.
    ///
    /// # Errors
    /// Returns the unchanged original heap on lease or inventory refusal.
    #[doc(hidden)]
    #[allow(clippy::result_large_err, reason = "refusal preserves the unique heap")]
    pub fn prepare_owner_transfer<InventoryError>(
        self,
        lease: &SchedulerTermLease,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<(), InventoryError>,
    ) -> Result<ProcessHeapOwnerTransfer, (ProcessHeapOwnerTransferFailure<InventoryError>, Self)>
    {
        let identity = match self.region_set.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(error) => return Err((ProcessHeapOwnerTransferFailure::TermDomain(error), self)),
        };
        let result = {
            let mut admission = ProcessRegionRootAdmission {
                view: self.region_set.root_admission_view(),
                identity: identity.clone(),
                _thread_bound: core::marker::PhantomData,
            };
            admit(&mut admission)
        };
        if let Err(error) = result {
            return Err((ProcessHeapOwnerTransferFailure::Inventory(error), self));
        }
        Ok(ProcessHeapOwnerTransfer {
            heap: self,
            identity,
        })
    }

    /// Run one operation under the sole process term scope.
    ///
    /// The higher-ranked callback prevents the owner borrow from escaping or
    /// coexisting with collection. The scope exposes value operations, never
    /// the raw RegionSet owner.
    #[doc(hidden)]
    pub fn with_term_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(ProcessTermScope<'scope>) -> R,
    ) -> R {
        run(ProcessTermScope {
            heap: self,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Compact the selected RegionSet from one complete mutable root view.
    ///
    /// This is the stopped collector boundary used while the holder inventory
    /// moves to execution words. It rewrites the caller's exact slots only
    /// after the replacement RegionSet publishes.
    ///
    /// # Errors
    ///
    /// Returns the exact prepublication RegionSet domain, root, allocation,
    /// or storage rejection with the original heap authority restored.
    #[doc(hidden)]
    fn collect_region_set_roots(
        &mut self,
        lease: &SchedulerTermLease,
        policy: RegionSetCollectionPolicy,
        roots: &mut Rootset<'_>,
        post_collection: ProcessRegionPostCollection<'_>,
        yielding_map_capability: Option<
            &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        >,
    ) -> Result<RegionSetGcCommit, RegionSetCollectionRejection> {
        let RegionSetCollectionPolicy {
            kind,
            min_heap_size,
            reserved_young_words,
            excluded_roots,
        } = policy;
        #[cfg(feature = "test-observability")]
        self.region_set.record_collection_allocation_phase(
            kind,
            dreamvm_term::collection_allocation_observation::CollectionAllocationPhase::Begin,
        );
        let started = Instant::now();
        let (young_before, old_before) = self.region_set.generation_word_lens();
        let binary_young_before = self.binary_vheap_policy.bin_vheap;
        let mut words = Vec::<ExecutionWord>::new();
        words
            .try_reserve_exact(roots.len())
            .map_err(|_| RegionSetCollectionRejection::AllocationFailure)?;
        words.extend(roots.iter().copied());
        let commit = self.region_set.compact_stopped_roots_with_excluded_range(
            lease,
            kind,
            &mut words,
            excluded_roots,
        )?;
        self.cold_collection_baseline_words = self.region_set.occupied_cold_record_words();
        self.has_collected = true;
        roots.publish_rewritten(&self.region_set, lease, &words);
        post_collection.run(&self.region_set, lease, yielding_map_capability, &words);
        let report = commit.report;
        let semantic_young_before = young_before
            .checked_sub(report.excluded.young_direct_words_before)
            .expect("exclusive young roots cannot exceed physical young occupancy");
        let semantic_old_before = old_before
            .checked_sub(report.excluded.old_direct_words_before)
            .expect("exclusive old roots cannot exceed physical old occupancy");
        let (young_after, old_after) = self.region_set.generation_word_lens();
        let semantic_young_after = young_after
            .checked_sub(report.excluded.young_direct_words_after)
            .expect("exclusive young roots cannot exceed post-GC young occupancy");
        let semantic_old_after = old_after
            .checked_sub(report.excluded.old_direct_words_after)
            .expect("exclusive old roots cannot exceed post-GC old occupancy");
        match kind {
            RegionSetCollectionKind::Minor => {
                size_limits_after_minor(
                    young_before,
                    &mut self.young_limit,
                    &mut self.old_limit,
                    report.reachable_young_words,
                    old_before,
                    old_after,
                    min_heap_size,
                );
                self.binary_vheap_policy = self
                    .binary_vheap_policy
                    .after_minor(report.young_binary_words, report.old_binary_words);
                self.minor_gc_count = self.minor_gc_count.saturating_add(1);
            }
            RegionSetCollectionKind::Full | RegionSetCollectionKind::Hibernate => {
                self.old_limit = 0;
                self.young_limit = if kind == RegionSetCollectionKind::Hibernate {
                    hibernate_region_set_young_limit(young_after)
                } else {
                    adjust_after_fullsweep(self.young_limit, young_after, min_heap_size)
                };
                self.binary_vheap_policy = self
                    .binary_vheap_policy
                    .after_full_sweep(binary_young_before, report.young_binary_words);
                self.minor_gc_count = 0;
            }
        }
        let semantic_young_kept = report
            .reachable_young_words
            .checked_sub(report.excluded.young_direct_words_before)
            .expect("exclusive roots are a subset of reachable young roots");
        size_max_heap_limits_after_region_collection(
            &mut self.max_heap_limits,
            MaxHeapCollectionSizing {
                kind,
                young_before: semantic_young_before,
                young_kept: semantic_young_kept,
                old_before: semantic_old_before,
                young_after: semantic_young_after,
                old_after: semantic_old_after,
                min_heap_size,
                reserved_young_words,
            },
        );
        let physical_required = young_after.saturating_add(reserved_young_words);
        if physical_required > self.young_limit {
            self.young_limit = grow_to_fit(self.young_limit, physical_required);
        }
        let (old_kept, old_dropped) = if kind == RegionSetCollectionKind::Minor {
            (0, 0)
        } else {
            (
                report.reachable_old_words,
                old_before.saturating_sub(report.reachable_old_words),
            )
        };
        let result = RegionSetGcCommit {
            stats: GcStats {
                young_kept: report.reachable_young_words,
                young_dropped: young_before.saturating_sub(report.reachable_young_words),
                old_kept,
                old_dropped,
                elapsed: started.elapsed(),
            },
            retirement_incident: commit.retirement_incident,
            excluded: report.excluded,
        };
        #[cfg(feature = "test-observability")]
        crate::observability::record_completed_collection(kind, roots.len(), &result.stats);
        #[cfg(feature = "test-observability")]
        self.region_set.record_collection_allocation_phase(
            kind,
            dreamvm_term::collection_allocation_observation::CollectionAllocationPhase::Settled,
        );
        Ok(result)
    }

    /// Validate, seal, and collect one complete process root inventory.
    ///
    /// The builder runs while the exact RegionSet owner is borrowed only for
    /// shallow root admission. Returning the finished rootset ends that borrow
    /// before collection begins. The private scheduler sink is the sole caller
    /// and couples each admission to one category placement. The collector
    /// independently revalidates every returned slot before publication. No
    /// caller can obtain the owner, root-scan identity, or collector
    /// independently.
    ///
    /// # Errors
    ///
    /// Returns a term-domain failure, the caller's typed inventory failure, or
    /// the exact prepublication collection rejection.
    #[doc(hidden)]
    pub fn collect_with_region_root_inventory<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        self.collect_with_region_root_inventory_and_min_heap_size(
            lease,
            kind,
            INITIAL_HEAP_SIZE,
            build,
        )
    }

    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_min_heap_size<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (Rootset<'roots>, ProcessRegionPostCollection<'roots>),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        let identity = self
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionCollectionFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let (mut roots, post_collection) =
            build(&mut admission).map_err(ProcessRegionCollectionFailure::Inventory)?;
        drop(admission);
        self.collect_region_set_roots(
            lease,
            RegionSetCollectionPolicy {
                kind,
                min_heap_size,
                reserved_young_words: 0,
                excluded_roots: None,
            },
            &mut roots,
            post_collection,
            None,
        )
        .map_err(ProcessRegionCollectionFailure::Collection)
    }

    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_max_heap_semantics<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        reserved_young_words: usize,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        self.collect_with_region_root_inventory_and_max_heap_semantics_inner(
            lease,
            kind,
            min_heap_size,
            reserved_young_words,
            None,
            build,
        )
    }

    #[doc(hidden)]
    pub fn collect_with_region_root_inventory_and_max_heap_semantics_lexical<
        'roots,
        InventoryError,
    >(
        &mut self,
        lease: &SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        reserved_young_words: usize,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        self.collect_with_region_root_inventory_and_max_heap_semantics_inner(
            lease,
            kind,
            min_heap_size,
            reserved_young_words,
            Some(capability),
            build,
        )
    }

    fn collect_with_region_root_inventory_and_max_heap_semantics_inner<'roots, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        min_heap_size: usize,
        reserved_young_words: usize,
        yielding_map_capability: Option<
            &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        >,
        build: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<
            (
                Rootset<'roots>,
                ProcessRegionPostCollection<'roots>,
                Option<RegionSetCollectionRootRange>,
            ),
            InventoryError,
        >,
    ) -> Result<RegionSetGcCommit, ProcessRegionCollectionFailure<InventoryError>> {
        let identity = self
            .region_set
            .root_scan_identity(lease)
            .map_err(ProcessRegionCollectionFailure::TermDomain)?;
        let mut admission = ProcessRegionRootAdmission {
            view: self.region_set.root_admission_view(),
            identity,
            _thread_bound: core::marker::PhantomData,
        };
        let (mut roots, post_collection, excluded_roots) =
            build(&mut admission).map_err(ProcessRegionCollectionFailure::Inventory)?;
        drop(admission);
        self.collect_region_set_roots(
            lease,
            RegionSetCollectionPolicy {
                kind,
                min_heap_size,
                reserved_young_words,
                excluded_roots,
            },
            &mut roots,
            post_collection,
            yielding_map_capability,
        )
        .map_err(ProcessRegionCollectionFailure::Collection)
    }

    /// Override the maximum minor GC count before a forced major GC.
    ///
    /// Useful in tests or to replicate specific OTP spawn options
    /// (`{fullsweep_after, N}`). Normal callers leave this at the
    /// BEAM default (`u16::MAX`).
    ///
    /// Setting `max_minor_gcs = 0` makes every `gc_minor` call escalate to a
    /// full major sweep -- equivalent to "always full-sweep" mode.
    pub fn set_max_minor_gcs(&mut self, n: u16) {
        self.max_minor_gcs = n;
    }

    /// Whether the young generation has reached its current size limit.
    ///
    /// The scheduler consults this to decide when to trigger a minor GC.
    pub fn young_full(&self) -> bool {
        self.region_set.young_word_len() > self.young_limit
    }

    /// Whether accumulated off-heap binary payload has passed its limit.
    ///
    /// The scheduler ORs this with [`Self::young_full`] exactly as OTP ORs
    /// `off_heap.overhead > bin_vheap_sz` into `ERTS_IS_GC_DESIRED_INTERNAL`.
    /// Strict comparison matches OTP.
    pub fn binary_vheap_full(&self) -> bool {
        young_binary_vheap_is_full(self.bin_vheap(), self.binary_vheap_policy.bin_vheap_sz)
    }

    /// Whether promoted binary payload has reached its limit, forcing the next
    /// collection to be major rather than minor.
    ///
    /// OTP expresses this as the `bin_old_vheap_sz > bin_old_vheap` term of its
    /// minor-collection condition; a minor cannot reclaim promoted payload, so
    /// once the old virtual heap is full only a fullsweep frees it.
    pub fn binary_old_vheap_full(&self) -> bool {
        old_binary_vheap_is_full(
            self.bin_old_vheap(),
            self.binary_vheap_policy.bin_old_vheap_sz,
        )
    }

    /// Accumulated young off-heap binary payload, in words (`bin_vheap_size`).
    ///
    /// The process-owned binary virtual-heap policy carries this counter.
    pub fn bin_vheap(&self) -> usize {
        self.binary_vheap_policy.bin_vheap
    }

    /// Young binary virtual-heap limit, in words (`bin_vheap_block_size`).
    pub fn bin_vheap_size(&self) -> usize {
        self.binary_vheap_policy.bin_vheap_sz
    }

    /// Promoted off-heap binary payload, in words (`bin_old_vheap_size`).
    ///
    /// See [`bin_vheap`][Self::bin_vheap] for the process-owned policy.
    pub fn bin_old_vheap(&self) -> usize {
        self.binary_vheap_policy.bin_old_vheap
    }

    /// Promoted binary virtual-heap limit, in words
    /// (`bin_old_vheap_block_size`).
    pub fn bin_old_vheap_size(&self) -> usize {
        self.binary_vheap_policy.bin_old_vheap_sz
    }

    /// Apply the process's `min_bin_vheap_size` floor.
    ///
    /// This changes only the floor used by later collection transitions.
    /// `process_flag(min_bin_vheap_size, N)` has already rounded `N` through
    /// [`next_bin_vheap_size`]. OTP does not rewrite either live limit in the
    /// flag BIF; the next minor or full sweep applies the new floor while
    /// resizing the corresponding limit. Returns the prior process-owned floor.
    ///
    /// OTP 29.0.5 source: `erts/emulator/beam/bif.c`, the
    /// `am_min_bin_vheap_size` arm of `process_flag_2`.
    pub fn set_min_bin_vheap_size(&mut self, words: usize) -> usize {
        let prior = self.binary_vheap_policy.min_bin_vheap_size;
        self.binary_vheap_policy = self.binary_vheap_policy.with_minimum(words);
        prior
    }

    /// Whether the old generation has reached its current size limit.
    ///
    /// When true, the next collection should be a major GC regardless of
    /// the minor-GC counter.
    ///
    /// `old_limit == 0` means the old heap is unallocated (OTP's `OLD_HEAP ==
    /// NULL` at spawn, before any tenuring); an unallocated old gen is never
    /// "full" -- the first minor GC allocates and sizes it. Without this guard
    /// a fresh heap with no old generation would read `0 >= 0` as full
    /// and wrongly escalate the very first collection to a major.
    pub fn old_full(&self) -> bool {
        self.old_limit != 0 && self.region_set.old_word_len() >= self.old_limit
    }

    /// Whether a requested minor collection would run a full sweep.
    ///
    /// Decidable from heap state alone, before any collection begins: the minor
    /// entry points consult exactly this predicate as their first act. That is
    /// what lets a caller commit to the collection KIND up front -- OTP tests
    /// `GEN_GCS(p) < MAX_GEN_GCS(p) && !(FLAGS(p) & F_NEED_FULLSWEEP)` before it
    /// emits `am_gc_minor_start` / `am_gc_major_start` (`erl_gc.c:800`), so a
    /// trace consumer never sees a start event whose tag the sweep then
    /// contradicts.
    ///
    /// The binary term mirrors OTP's `bin_old_vheap_sz > bin_old_vheap` minor
    /// precondition: a minor pass cannot reclaim promoted payload, so once the
    /// promoted virtual heap is full only a fullsweep releases it.
    pub fn minor_escalates_to_major(&self) -> bool {
        self.minor_gc_count >= self.max_minor_gcs || self.old_full() || self.binary_old_vheap_full()
    }

    /// Current young-generation occupancy.
    ///
    /// Occupancy counts physical BEAM words.
    pub fn young_len(&self) -> usize {
        self.region_set.young_word_len()
    }

    /// Current old-generation occupancy; see [`young_len`](Self::young_len).
    pub fn old_len(&self) -> usize {
        self.region_set.old_word_len()
    }

    /// Number of minor GCs performed since the last major GC.
    ///
    /// Exposed for `process_info(Pid, garbage_collection)` which returns
    /// `[{minor_gcs, N}, ...]`. Resets to zero after every major (full-sweep)
    /// collection, matching OTP's `GEN_GCS` counter.
    pub fn minor_gc_count(&self) -> u16 {
        self.minor_gc_count
    }

    /// The maximum number of minor GCs before a forced major sweep.
    ///
    /// Exposed for `process_info(Pid, garbage_collection)` `fullsweep_after`
    /// key. Matches the value written by `set_max_minor_gcs` / the
    /// `fullsweep_after` process flag. Default is `u16::MAX`.
    pub fn max_minor_gcs(&self) -> u16 {
        self.max_minor_gcs
    }

    /// The current young-generation capacity limit in BEAM heap words.
    ///
    /// Closest analogue to OTP's `HEAP_SIZE(rp)` = `rp->hend - rp->heap`:
    /// the allocated capacity of the young heap. Exposed for
    /// `process_info(Pid, heap_size)`.
    pub fn young_limit(&self) -> usize {
        self.young_limit
    }

    /// Ensure the young generation can hold `required_words` BEAM heap words.
    ///
    /// Heap-check instructions call this after collection with the remaining
    /// live occupancy plus their requested allocation. Growth snaps directly
    /// to the pinned OTP heap-size table; requests that already fit are a
    /// no-op. This changes the logical process heap limit, not a Rust `Vec`
    /// capacity.
    pub fn ensure_young_capacity(&mut self, required_words: usize) {
        if required_words > self.young_limit {
            self.young_limit = grow_to_fit(self.young_limit, required_words);
        }
    }

    /// The current old-generation capacity limit in BEAM heap words.
    ///
    /// Together with `young_limit`, gives `total_heap_size` for
    /// `process_info(Pid, total_heap_size)`.
    pub fn old_limit(&self) -> usize {
        self.old_limit
    }
}

/// Round the prospective young block for a full max-heap check.
///
/// The caller supplies the stopped stack, precollection young and old usage,
/// and reserved stack/heap words. This does not select destination capacity.
#[doc(hidden)]
#[must_use]
pub fn full_collection_max_heap_block(words: usize, min_heap_size: usize) -> usize {
    next_heap_size(words.max(min_heap_size), 0)
}

/// Find the next heap size equal to or greater than `size`.
///
/// Mirrors OTP's `erts_next_heap_size`:
/// - `offset == 0` returns the smallest table entry `>= size`.
/// - `offset == 1` returns the entry one step beyond that (the next
///   strictly-larger size; used when a full generation must grow).
///
/// Sizes above the largest table entry saturate at the top of the table
/// rather than panicking as C BEAM's `erts_exit` does. DREAM degrades
/// gracefully on user-supplied bytecode.
fn next_heap_size(size: usize, offset: usize) -> usize {
    if size < HEAP_SIZES[0] {
        return HEAP_SIZES[0];
    }

    // Binary search mirroring the C pointer walk over `heap_sizes`.
    let mut low = 0usize;
    let mut high = NUM_HEAP_SIZES;
    while low < high {
        let mid = low + (high - low) / 2;
        if size < HEAP_SIZES[mid] {
            high = mid;
        } else if size == HEAP_SIZES[mid] {
            return HEAP_SIZES[(mid + offset).min(NUM_HEAP_SIZES - 1)];
        } else if mid + 1 < NUM_HEAP_SIZES && size < HEAP_SIZES[mid + 1] {
            // HEAP_SIZES[mid] < size <= HEAP_SIZES[mid + 1].
            return HEAP_SIZES[(mid + offset + 1).min(NUM_HEAP_SIZES - 1)];
        } else {
            low = mid + 1;
        }
    }

    // size exceeds the largest table entry: saturate at the top.
    HEAP_SIZES[NUM_HEAP_SIZES - 1]
}

/// Grow a generation limit so it fits an allocation `need` in a single snap:
/// the DREAM analogue of OTP's `need` parameter to `erts_garbage_collect`.
///
/// When one slot allocates a live set larger than the current limit by more
/// than one table step (e.g. `lists:seq(1, 100000)` building 100k cells before
/// the slot yields), a single `grow` step undershoots: the limit would have
/// to be grown once per table entry to clear the live set. OTP instead sizes
/// the post-GC heap directly to `next_heap_size(MAX(size_before, need), 0)`
/// (the minor and `adjust_after_fullsweep` fullsweep sizing), snapping to the
/// smallest table entry that holds the whole live set in one shot.
///
/// `need` is the post-sweep generation occupancy (the live survivors that must
/// fit). The returned limit is the smallest OTP table entry greater than or
/// equal to `need`, never below `current`. An exact table-size fit is usable:
/// both OTP's `erts_next_heap_size(size, 0)` and DREAM's pressure trigger use
/// a strict overflow comparison.
fn grow_to_fit(current: usize, need: usize) -> usize {
    next_heap_size(need, 0).max(current)
}

/// Resize the young and old generation limits after a minor collection using
/// the OTP sizing policy.
///
/// # The young limit: size to survivors
///
/// `kept` is this collection's promotion count (the survivors). OTP sizes the
/// post-minor young heap to the live set after the sweep (`need_after`) and
/// shrinks it when survivors collapse below a quarter of it, so a slot that
/// allocates a burst of short-lived garbage and keeps almost nothing must NOT
/// inflate the young limit to fit the garbage. In DREAM every survivor tenures
/// straight to old, so `kept` is the live count to size to. [`grow_to_fit`] is
/// monotonic, so a slot whose survivors fit the current limit leaves it
/// untouched.
///
/// # The old limit: fixed between full sweeps
///
/// C BEAM's old generation is a fixed-size region between fullsweeps: it is
/// sized once when first allocated (to `erts_next_heap_size(size_before, 1)`,
/// the young occupancy being promoted), then tenuring bumps `OLD_HTOP` toward
/// the fixed `OLD_HEND` until the next minor's mature set will not fit, which
/// forces a fullsweep. The fullsweep, and only the fullsweep, resizes old via
/// `adjust_after_fullsweep`.
///
/// So a minor grows `old_limit` ONLY when old was empty before this collection:
/// the OTP "allocate the old heap" case, sizing it to
/// `next_heap_size(size_before, 1)` (the young occupancy being promoted). After
/// that the limit stays fixed: subsequent minors tenure into the headroom, and
/// when cumulative old reaches the limit, `old_full()` trips on the next
/// `gc_minor` call, escalating to a fullsweep that reclaims any dead promoted
/// terms and (via `adjust_after_fullsweep`) re-sizes old to the true survivors.
///
/// Keeping the limit fixed lets cumulative promotion reach `old_full()` and
/// trigger the full sweep that reclaims dead promoted data. Growing the limit
/// after every minor collection would let old space chase its occupancy and
/// accumulate dead promoted terms without bound.
fn size_limits_after_minor(
    size_before: usize,
    young_limit: &mut usize,
    old_limit: &mut usize,
    kept: usize,
    old_before: usize,
    old_after: usize,
    min_heap_size: usize,
) {
    *young_limit = (*young_limit).max(min_heap_size);
    if kept >= *young_limit {
        *young_limit = grow_to_fit(*young_limit, kept);
    }
    // First tenure into a previously-empty old generation is where OTP ALLOCATES
    // the old heap (`OLD_HEAP == NULL && mature_size != 0`, erl_gc.c:1429), sizing
    // it to `erts_next_heap_size(size_before, 1)` -- the young occupancy being
    // promoted, one table entry beyond, for fullsweep-reducing headroom
    // (erl_gc.c:1440). `old_after > 0` is DREAM's `mature_size != 0`: nothing
    // promoted means no old heap (old_limit stays 0). After the first tenure the
    // limit stays fixed so cumulative tenuring fills it and the next minor
    // escalates to a full sweep.
    if old_before == 0 && old_after > 0 {
        *old_limit = next_heap_size(size_before, 1);
    }
}

/// Advance the capacity limits used only for BEAM max-heap accounting after
/// one RegionSet collection.
///
/// The RegionSet physically owns selected off-heap mailbox graphs, while OTP
/// keeps those graphs in message fragments. Callers therefore pass occupancy
/// with the mailbox-exclusive reachability removed. The sizing transitions
/// deliberately remain identical to the physical heap policy; only their
/// inputs differ. `reserved_young_words` covers the allocation that caused the
/// collection, so the semantic limit is ready for the instruction to retry.
fn size_max_heap_limits_after_region_collection(
    limits: &mut MaxHeapSizeLimits,
    sizing: MaxHeapCollectionSizing,
) {
    let MaxHeapCollectionSizing {
        kind,
        young_before,
        young_kept,
        old_before,
        young_after,
        old_after,
        min_heap_size,
        reserved_young_words,
    } = sizing;
    match kind {
        RegionSetCollectionKind::Minor => size_limits_after_minor(
            young_before,
            &mut limits.young,
            &mut limits.old,
            young_kept,
            old_before,
            old_after,
            min_heap_size,
        ),
        RegionSetCollectionKind::Full => {
            limits.old = 0;
            limits.young = adjust_after_fullsweep(limits.young, young_after, min_heap_size);
        }
        RegionSetCollectionKind::Hibernate => {
            limits.old = 0;
            limits.young = hibernate_region_set_young_limit(young_after);
        }
    }

    let required = young_after.saturating_add(reserved_young_words);
    if required > limits.young {
        limits.young = grow_to_fit(limits.young, required);
    }
}

/// Resize the young (new) heap after a major (fullsweep) collection, mirroring
/// OTP's `adjust_after_fullsweep`. Shared by the snapshot and arena major
/// paths.
///
/// OTP's `major_collection` ("Major collection. DISCARD the old heap") sweeps
/// all live data, both young and old, into a single fresh young heap and frees
/// the old heap outright (`OLD_HEAP = OLD_HTOP = OLD_HEND = NULL`). So the
/// post-fullsweep survivors live in the young heap, and it is `HEAP_SIZE(p)`
/// (the young block) that `adjust_after_fullsweep` grows or shrinks.
/// `heap_size` here is DREAM's `young_limit` (the OTP `HEAP_SIZE` analogue);
/// `need_after` is the post-sweep young occupancy (the true live survivors).
///
/// OTP's function has three branches. DREAM matches one exactly, deviates on
/// one, and omits one:
///
/// - **Grow** when survivors meet or exceed the limit. **DREAM deviates here.**
///   OTP snaps to `next_heap_size(p, need_after, 0)` -- the survivor count
///   *undoubled*. DREAM snaps to `next_heap_size(2 * need_after, 0)`, so it
///   reserves roughly double OTP's post-fullsweep headroom. The reason on
///   record is that a tight one-table-step grow made a monotonically-growing
///   live structure thrash major collections; that observation has not been
///   measured against OTP's exact rule, and OTP itself does not thrash on the
///   same shape. Tracked as a DEFERRED row in `docs/reference/otp-parity-gaps.md`:
///   heap sizing is an allocation strategy rather than observable-contract
///   surface, and whether this constant is right is a process-density question
///   owned by the runtime architecture program, not a parity question.
/// - **Postpone** when survivors need more than 75% of the current limit
///   (`3 * HEAP_SIZE(p) < 4 * need_after`): OTP sets `F_HEAP_GROW` so the *next*
///   collection grows instead. **DREAM has no analogue** and simply leaves the
///   limit alone in that band, which shifts when growth happens rather than
///   whether it does.
/// - **Shrink** when survivors need under 25% of the limit, toward
///   `2 * need_after` snapped to a table entry, floored at `INITIAL_HEAP_SIZE`
///   (OTP's `H_MIN_SIZE`), committed only when it actually reduces the limit.
///   **This matches OTP exactly.** (OTP's own comment notes the pre-rewrite
///   collector used `4 * need_after` here.) It collapses the young limit back
///   after a long-running garbage allocator's fullsweep reclaims its promoted
///   garbage.
fn adjust_after_fullsweep(heap_size: usize, need_after: usize, min_heap_size: usize) -> usize {
    // Saturate rather than wrap. The multipliers are compared against a heap
    // limit, so a saturated product reads as "far larger than the limit" and
    // picks the same branch an infinitely-wide product would; wrapping would
    // read as "far smaller" and shrink the limit below the live survivors.
    let double = need_after.saturating_mul(2);
    let quadruple = need_after.saturating_mul(4);
    let adjusted = if need_after >= heap_size {
        // DEVIATION from OTP, which passes `need_after` undoubled here. DREAM
        // grows with ~2x headroom so a still-growing live set runs minor GCs
        // between fullsweeps instead of escalating to a major almost every slot.
        // Unmeasured against OTP's exact rule; see the doc comment above and the
        // DEFERRED row in the parity register before changing this.
        // `grow_to_fit` guarantees the result fits the occupancy and never drops
        // below the current limit.
        grow_to_fit(heap_size, double)
    } else if quadruple < heap_size && heap_size > min_heap_size {
        // Survivors need under 25% of capacity: shrink toward `2 * need_after`,
        // snapped to a table entry, floored at the minimum heap size. OTP only
        // commits the shrink when it actually reduces the limit.
        let wanted = double;
        let shrunk = if wanted < min_heap_size {
            min_heap_size
        } else {
            next_heap_size(wanted, 0)
        };
        if shrunk < heap_size {
            shrunk
        } else {
            heap_size
        }
    } else {
        heap_size
    };
    adjusted.max(min_heap_size)
}

#[cfg(test)]
mod selected_max_heap_limit_tests {
    use super::*;

    #[test]
    fn semantic_minor_sizes_first_old_heap_from_exclusive_free_occupancy() {
        let mut limits = MaxHeapSizeLimits {
            young: INITIAL_HEAP_SIZE,
            old: 0,
        };

        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Minor,
                young_before: 100,
                young_kept: 2,
                old_before: 0,
                young_after: 0,
                old_after: 2,
                min_heap_size: INITIAL_HEAP_SIZE,
                reserved_young_words: 0,
            },
        );

        assert_eq!(limits.young, INITIAL_HEAP_SIZE);
        assert_eq!(limits.old, next_heap_size(100, 1));
        assert_ne!(
            limits.old,
            next_heap_size(1_000, 1),
            "mailbox-only physical occupancy must not inflate semantic old capacity"
        );
    }

    #[test]
    fn semantic_full_and_hibernate_reset_old_and_follow_live_words() {
        let mut limits = MaxHeapSizeLimits {
            young: 2_586,
            old: 1_598,
        };

        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Full,
                young_before: 1_000,
                young_kept: 1,
                old_before: 400,
                young_after: 1,
                old_after: 0,
                min_heap_size: INITIAL_HEAP_SIZE,
                reserved_young_words: 0,
            },
        );
        assert_eq!(limits.young, INITIAL_HEAP_SIZE);
        assert_eq!(limits.old, 0);

        limits.old = 987;
        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Hibernate,
                young_before: 1,
                young_kept: 400,
                old_before: 1,
                young_after: 400,
                old_after: 0,
                min_heap_size: INITIAL_HEAP_SIZE,
                reserved_young_words: 0,
            },
        );
        assert_eq!(limits.young, 401);
        assert_eq!(limits.old, 0);
    }

    #[test]
    fn semantic_limit_reserves_the_allocation_that_triggered_collection() {
        let mut limits = MaxHeapSizeLimits {
            young: INITIAL_HEAP_SIZE,
            old: 0,
        };

        size_max_heap_limits_after_region_collection(
            &mut limits,
            MaxHeapCollectionSizing {
                kind: RegionSetCollectionKind::Full,
                young_before: 100,
                young_kept: 100,
                old_before: 0,
                young_after: 100,
                old_after: 0,
                min_heap_size: INITIAL_HEAP_SIZE,
                reserved_young_words: 510,
            },
        );

        assert_eq!(limits.young, grow_to_fit(INITIAL_HEAP_SIZE, 610));
        assert_eq!(limits.old, 0);
        assert!(limits.young >= 610);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

impl ProcessTermScope<'_> {
    /// Join exact semantic custody to this seated process heap.
    /// Refusal preserves the complete supplied source without publication.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal with the source.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete semantic source"
    )]
    pub fn prepare_lexical_semantic_workspace_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::PreparedLexicalSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceTransfer,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::PreparedLexicalSemanticWorkspace,
        ),
    > {
        source.prepare_owner_transfer(&self.heap.region_set, lease)
    }

    /// Join exact semantic custody to this seated process heap.
    /// Refusal preserves the complete supplied source without publication.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal with the source.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete semantic source"
    )]
    pub fn restore_lexical_semantic_workspace_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::PreparedLexicalSemanticWorkspaceTransfer,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspace,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::PreparedLexicalSemanticWorkspaceTransfer,
        ),
    > {
        source.restore_owner_transfer(&self.heap.region_set, lease)
    }

    /// Join exact semantic custody to this seated process heap.
    /// Refusal preserves the complete supplied source without publication.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal with the source.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete semantic source"
    )]
    pub fn prepare_map_update_semantic_workspace_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceTransfer,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        ),
    > {
        source.prepare_owner_transfer(&self.heap.region_set, lease)
    }

    /// Join exact semantic custody to this seated process heap.
    /// Refusal preserves the complete supplied source without publication.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal with the source.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete semantic source"
    )]
    pub fn restore_map_update_semantic_workspace_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceTransfer,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceTransfer,
        ),
    > {
        source.restore_owner_transfer(&self.heap.region_set, lease)
    }

    /// Join exact semantic custody to this seated process heap.
    /// Refusal preserves the complete supplied source without publication.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal with the source.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete semantic source"
    )]
    pub fn prepare_fragment_detach_session_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::RegionSetFragmentDetachSession,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionTransfer,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::RegionSetFragmentDetachSession,
        ),
    > {
        source.prepare_owner_transfer(&self.heap.region_set, lease)
    }

    /// Join exact semantic custody to this seated process heap.
    /// Refusal preserves the complete supplied source without publication.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal with the source.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete semantic source"
    )]
    pub fn restore_fragment_detach_session_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::RegionSetFragmentDetachSessionTransfer,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSession,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::RegionSetFragmentDetachSessionTransfer,
        ),
    > {
        source.restore_owner_transfer(&self.heap.region_set, lease)
    }
}

impl ProcessTermScope<'_> {
    /// Join the exact portable-hash transaction to this seated process heap.
    ///
    /// # Errors
    /// Refusal returns the complete source without publication.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete hash transaction"
    )]
    pub fn prepare_portable_hash_session_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSessionTransfer,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::RegionSetPortableHashSession,
        ),
    > {
        source.prepare_owner_transfer(&self.heap.region_set, lease)
    }
    /// Join the exact portable-hash transaction to this seated process heap.
    ///
    /// # Errors
    /// Refusal returns the complete source without publication.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete hash transaction"
    )]
    pub fn restore_portable_hash_session_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::RegionSetPortableHashSessionTransfer,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSession,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::RegionSetPortableHashSessionTransfer,
        ),
    > {
        source.restore_owner_transfer(&self.heap.region_set, lease)
    }
}

impl ProcessTermScope<'_> {
    /// Join the completed selected-value cohort to this seated heap.
    ///
    /// # Errors
    /// Refusal returns the complete original cohort without publication.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the complete selection"
    )]
    pub fn prepare_get_map_elements_selection_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::PreparedGetMapElementsSelectionBatch,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatchTransfer,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::PreparedGetMapElementsSelectionBatch,
        ),
    > {
        source.prepare_owner_transfer(&self.heap.region_set, lease)
    }
    /// Join the completed selected-value cohort to this seated heap.
    ///
    /// # Errors
    /// Refusal returns the complete original cohort without publication.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the complete selection"
    )]
    pub fn restore_get_map_elements_selection_owner_transfer(
        &mut self,
        lease: &SchedulerTermLease,
        source: dreamvm_term::PreparedGetMapElementsSelectionBatchTransfer,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            dreamvm_term::PreparedGetMapElementsSelectionBatchTransfer,
        ),
    > {
        source.restore_owner_transfer(&self.heap.region_set, lease)
    }
}

impl ProcessTermScope<'_> {
    /// Preadmit exact custody storage while the whole original state stays intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_lexical_semantic_workspace_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedLexicalSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(&self.heap.region_set, lease)
    }
    /// Preadmit exact custody storage while the whole original state stays intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_lexical_semantic_workspace_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedLexicalSemanticWorkspaceTransfer,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(&self.heap.region_set, lease)
    }
    /// Preadmit exact custody storage while the whole original state stays intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_workspace_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(&self.heap.region_set, lease)
    }
    /// Preadmit exact custody storage while the whole original state stays intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_workspace_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceTransfer,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(&self.heap.region_set, lease)
    }
}

impl ProcessTermScope<'_> {
    /// Qualify exact custody against this original heap without consuming it.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_lexical_semantic_workspace_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedLexicalSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody against this original heap without consuming it.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_lexical_semantic_workspace_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedLexicalSemanticWorkspaceTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(&self.heap.region_set, lease)
    }
    /// Qualify exact custody against this original heap without consuming it.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_workspace_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody against this original heap without consuming it.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_map_update_semantic_workspace_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(&self.heap.region_set, lease)
    }
}

impl ProcessTermScope<'_> {
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_portable_hash_session_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSessionOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_portable_hash_session_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetPortableHashSessionTransfer,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_portable_hash_session_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_portable_hash_session_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetPortableHashSessionTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_fragment_detach_session_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetFragmentDetachSession,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_fragment_detach_session_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetFragmentDetachSessionTransfer,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_fragment_detach_session_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetFragmentDetachSession,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_fragment_detach_session_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetFragmentDetachSessionTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_get_map_elements_selection_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedGetMapElementsSelectionBatch,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatchOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_get_map_elements_selection_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedGetMapElementsSelectionBatchTransfer,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_get_map_elements_selection_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedGetMapElementsSelectionBatch,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(&self.heap.region_set, lease)
    }
    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_get_map_elements_selection_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedGetMapElementsSelectionBatchTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(&self.heap.region_set, lease)
    }
}

/// Empty nested custody storage, with no roots or heap ownership.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachSessionOwnerTransferStorage(
    Option<dreamvm_term::RegionSetFragmentDetachSessionOwnerTransferStorage>,
);

/// Empty nested custody storage, with no roots or heap ownership.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage(
    Option<dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage>,
);

impl ProcessOwnedTermCohortDetachSession {
    /// Admit conversion buffers before consuming the unchanged transaction.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnedTermCohortDetachSessionOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.detach
            .as_ref()
            .map(|detach| {
                scope.prepare_fragment_detach_session_owner_transfer_storage(lease, detach)
            })
            .transpose()
            .map(ProcessOwnedTermCohortDetachSessionOwnerTransferStorage)
    }
    /// Convert the unchanged transaction using its admitted buffers.
    ///
    /// # Panics
    /// Panics if the storage does not match the unchanged transaction shape.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: ProcessOwnedTermCohortDetachSessionOwnerTransferStorage,
    ) -> ProcessOwnedTermCohortDetachSessionTransfer {
        let Self {
            detach,
            roles,
            outputs,
            compound_count,
        } = self;
        let detach = match (detach, storage.0) {
            (None, None) => None,
            (Some(detach), Some(storage)) => Some(detach.into_prepared_owner_transfer(storage)),
            _ => panic!("custody storage must match its unchanged source"),
        };
        ProcessOwnedTermCohortDetachSessionTransfer {
            detach,
            roles,
            outputs,
            compound_count,
        }
    }
}

impl ProcessOwnedTermCohortDetachSessionTransfer {
    /// Admit conversion buffers before consuming the unchanged transaction.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.detach
            .as_ref()
            .map(|detach| {
                scope.prepare_fragment_detach_session_owner_restore_storage(lease, detach)
            })
            .transpose()
            .map(ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage)
    }
    /// Convert the unchanged transaction using its admitted buffers.
    ///
    /// # Panics
    /// Panics if the storage does not match the unchanged transaction shape.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
    ) -> ProcessOwnedTermCohortDetachSession {
        let Self {
            detach,
            roles,
            outputs,
            compound_count,
        } = self;
        let detach = match (detach, storage.0) {
            (None, None) => None,
            (Some(detach), Some(storage)) => Some(detach.into_prepared_owner_restore(storage)),
            _ => panic!("custody storage must match its unchanged source"),
        };
        ProcessOwnedTermCohortDetachSession {
            detach,
            roles,
            outputs,
            compound_count,
        }
    }
}

impl ProcessOwnedTermCohortDetachSession {
    /// Admit empty inverse buffers while the complete source remains intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_owner_rollback_storage(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.detach
            .as_ref()
            .map(|detach| {
                scope.prepare_fragment_detach_session_owner_rollback_storage(lease, detach)
            })
            .transpose()
            .map(ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage)
    }
}
impl ProcessOwnedTermCohortDetachSessionTransfer {
    /// Revalidate exact custody without allocating inverse buffers.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        if let Some(detach) = &self.detach {
            scope.validate_fragment_detach_session_owner_restore(lease, detach)?;
        }
        Ok(())
    }
}

impl ProcessTermScope<'_> {
    /// Qualify exact original pin custody for complete resident-owner transfer.
    ///
    /// # Errors
    /// Returns canonical owner, publication or lease refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_pinned_term_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        pin: &RegionSetPinnedTerm,
    ) -> Result<
        (
            dreamvm_term::RegionSetPinnedTermOwnerTransferStorage,
            dreamvm_term::RegionSetPinnedTermOwnerRestoreStorage,
        ),
        dreamvm_term::RegionSetPinnedTermTransferRejection,
    > {
        self.heap
            .region_set
            .prepare_pinned_term_owner_transfer_storage(lease, pin)
    }
    /// Qualify exact original pin custody for complete resident-owner transfer.
    ///
    /// # Errors
    /// Returns canonical owner, publication or lease refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_pinned_term_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        flight: &dreamvm_term::RegionSetPinnedTermTransfer,
    ) -> Result<
        dreamvm_term::RegionSetPinnedTermOwnerRestoreStorage,
        dreamvm_term::RegionSetPinnedTermTransferRejection,
    > {
        self.heap
            .region_set
            .prepare_pinned_term_owner_restore_storage(lease, flight)
    }
    /// Qualify exact original pin custody for complete resident-owner transfer.
    ///
    /// # Errors
    /// Returns canonical owner, publication or lease refusal without consumption.
    #[doc(hidden)]
    pub fn validate_pinned_term_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        flight: &dreamvm_term::RegionSetPinnedTermTransfer,
    ) -> Result<(), dreamvm_term::RegionSetPinnedTermTransferRejection> {
        self.heap
            .region_set
            .validate_pinned_term_owner_restore(lease, flight)
    }
}

impl ProcessTermScope<'_> {
    /// Prepare one binary-match cohort while borrowing its exact original source.
    ///
    /// # Errors
    /// Rejects source or tail preparation before heap mutation. The inner error
    /// retains the original command refusal; a capacity miss retains its plan.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "the original prepared capacity miss remains move-only and inline"
    )]
    pub fn try_binary_match_source_tail_build<E>(
        &mut self,
        lease: &SchedulerTermLease,
        word: dreamvm_term::ExecutionWord,
        prepare: impl for<'source> FnOnce(
            Result<
                Option<dreamvm_term::ResidentBinaryMatchSource<'source>>,
                dreamvm_term::RegionSetTermBuildRejection,
            >,
        ) -> Result<
            dreamvm_term::PreparedResidentBinaryMatchCompletion,
            E,
        >,
    ) -> Result<
        Result<Option<ProcessRegionTermTailBuildAttempt>, E>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        let base = self.heap.region_set_binary_vheap_base();
        match self
            .heap
            .region_set
            .try_binary_match_source_tail_build(lease, word, base, prepare)?
        {
            Err(error) => Ok(Err(error)),
            Ok(None) => Ok(Ok(None)),
            Ok(Some(Err((identity, plan, local_roots)))) => {
                Ok(Ok(Some(ProcessRegionTermTailBuildAttempt::NeedsInventory(
                    PreparedProcessRegionTermTailBuild {
                        identity,
                        local_roots,
                        plan,
                    },
                ))))
            }
            Ok(Some(Ok(commit))) => {
                self.heap.account_constructed_words(commit.allocation_words);
                self.heap.settle_region_set_binary_usage(
                    commit.replacement_young_binary_words,
                    commit.replacement_old_binary_words,
                );
                Ok(Ok(Some(ProcessRegionTermTailBuildAttempt::Appended(
                    ProcessBuiltTerm {
                        cohort_outputs: commit.cohort_outputs,
                        word: commit.exported_root,
                        _thread_bound: core::marker::PhantomData,
                    },
                ))))
            }
        }
    }
}
