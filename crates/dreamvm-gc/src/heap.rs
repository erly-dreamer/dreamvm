//! Per-process heap and generational collection policy.
//!
//! The safe configuration stores top-level term snapshots in young and old
//! vectors. With `unsafe-arena`, process-owned cons cells live in bump regions
//! and collection evacuates reachable cells while rewriting mutable roots. Both
//! configurations share generation limits, minor-to-major escalation, resource
//! hooks, and collection statistics.
//!
//! Heap sizing follows the pinned 64-bit OTP reference: a 233-word initial
//! young heap, OTP's Fibonacci-plus-growth table, a fixed old-space limit
//! between full sweeps, and `u16::MAX` minor collections by default. A major
//! collection discards old space and resizes young space to the survivor set.
//!
//! Before releasing a dead resource term, the collector invokes the optional
//! [`ResourceDropHook`]. Production call sites install
//! `ForceCloseResourceDropHook`; focused tests may pass `None`.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::collections::HashMap;
// FxHash over the internal set of heap addresses: keys are `usize` box
// addresses, never adversarial, so the cheap non-crypto hash beats SipHash.
// Matches `collector.rs`, which already keys its scan scratch on FxHash.
#[cfg(feature = "unsafe-arena")]
use rustc_hash::FxHashSet as HashSet;
use std::time::Instant;

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
std::thread_local! {
    static FAIL_NEXT_GUARDED_ROOT_SCRATCH: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
    static REPLACEMENT_OWNER_EXIT_FANOUT_STORAGE_FAULT: std::cell::Cell<Option<ReplacementOwnerExitFanoutStorageFault>> = const {
        std::cell::Cell::new(None)
    };
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
std::thread_local! {
    static TEST_NEXT_PROCESS_REGION_TERM_BUILD_RETIREMENT_INCIDENT: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn take_test_process_region_term_build_retirement_incident() -> bool {
    TEST_NEXT_PROCESS_REGION_TERM_BUILD_RETIREMENT_INCIDENT.with(|armed| armed.replace(false))
}

/// Make the next committed RegionSet-replacing process term build report an
/// old-owner retirement incident.
///
/// This test-only observation seam changes only the incident bit returned
/// after the RegionSet replacement has committed. It does not bypass term
/// construction, root rewriting, heap accounting, or result publication.
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[doc(hidden)]
pub fn test_arm_process_region_term_build_retirement_incident() {
    TEST_NEXT_PROCESS_REGION_TERM_BUILD_RETIREMENT_INCIDENT.with(|armed| {
        assert!(
            !armed.replace(true),
            "a term-build retirement incident is already armed"
        );
    });
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplacementOwnerExitFanoutStorageFault {
    Destinations,
    DestinationRole,
    Cohorts,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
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

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod active_writable_process_facade_tests {
    use core::convert::Infallible;

    use dreamvm_term::{
        OwnedBitstringBytes, PreparedTermBuildPlan, RegionSetWritableAppendMode, TermBuildRootMap,
        VmIdentityDomain, VmIdentityRuntimeOwner,
    };

    use super::*;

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

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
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

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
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

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    AtomIndex, DetachedTerm, ExecutionWord, ExecutionWordError,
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
    RegionSetFragmentInstallReport, RegionSetFragmentInstallVHeapBase,
    RegionSetModuleLiteralTermBuildCommit, RegionSetOwnedTermTermBuildCommit, RegionSetOwner,
    RegionSetOwnerBuildRejection, RegionSetPersistentMapPairFailure,
    RegionSetPersistentMapSnapshotCheckpoint, RegionSetPersistentMapSnapshotDirection,
    RegionSetPersistentMapSnapshotRole, RegionSetPersistentMapSnapshotStep, RegionSetPinnedTerm,
    RegionSetPinnedTermBatchRejection, RegionSetResidentListCell, RegionSetTermBuildRejection,
    RegionSetTermProjectionRejection, RegionSetTermRef, RegionSetTermRefRejection,
    RegionSetWritableAppendMode, RegionSetWritableAppendRejection,
    RegionSetWritableTailFinishRejection, SchedulerTermLease, SealedUniqueFragment,
    TermBuildAtomResolver, TermBuildPlanPreparationRejection, TermBuildRootMap,
    TermBuildRootMapRejection, TermDomainClockRejection,
};

/// Irreversible production RegionSet collection outcome.
#[cfg(feature = "term-heap-kernel-migration")]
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
    pub young_limit: usize,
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
    /// BEAM-visible young heap capacity with selected off-heap mailbox-only
    /// storage removed from RegionSet's physical capacity history.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub max_heap_young_limit: usize,
    /// BEAM-visible old heap capacity paired with `max_heap_young_limit`.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub max_heap_old_limit: usize,
}

/// Why one process-owned execution value could not become an immutable owner.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessDetachedTermBuildFailure {
    /// Direct construction rejected before replacing the resident owner.
    Build(RegionSetTermBuildRejection),
    /// The committed resident result could not enter detached ownership.
    Detach(RegionSetDetachedTermDetachRejection),
}

/// Preparation failure before one writable-binary purpose transaction.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionWritableAppendFailure {
    /// Exact unconsumed tail for retry or terminal retirement.
    pub tail: OwnedBitstringBytes,
    /// Typed lower rejection before any root or heap-policy mutation.
    pub rejection: RegionSetWritableAppendRejection,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRecoverableOwnedTermInstallFailure {
    /// Exact caller-owned roles in their original order.
    pub owned: Vec<OwnedTerm>,
    /// Exact unconsumed enclosing semantic plan.
    pub plan: PreparedTermBuildPlan,
    /// Typed destination rejection before the resident owner swap.
    pub failure: RegionSetFragmentInstallFailure,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachSession {
    roles: Vec<ProcessOwnedTermCohortProjection>,
    outputs: Vec<OwnedTerm>,
    compound_count: usize,
    detach: Option<RegionSetFragmentDetachSession>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessOwnedTermCohortDetachSession {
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
pub struct ReplacementOwnerExitFanoutFailure {
    reason: OwnedTerm,
    rejection: ReplacementOwnerExitFanoutRejection,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "every owned-term cohort must publish or retire"]
pub struct OwnedTermFanout {
    cohorts: Box<[OwnedTermCohort]>,
}

/// Allocation-free consuming iteration over an owner-exit fanout.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct OwnedTermFanoutIntoIter {
    cohorts: std::vec::IntoIter<OwnedTermCohort>,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
impl Iterator for OwnedTermFanoutIntoIter {
    type Item = OwnedTermCohort;

    fn next(&mut self) -> Option<Self::Item> {
        self.cohorts.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.cohorts.size_hint()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl DoubleEndedIterator for OwnedTermFanoutIntoIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.cohorts.next_back()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ExactSizeIterator for OwnedTermFanoutIntoIter {}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
enum ProcessOwnedTermProjection {
    Inline(Result<OwnedTerm, PortableImmediateRejection>),
    Compound,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessTermScope<'scope> {
    heap: &'scope mut ProcessHeap,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessTermScope<'_> {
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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

    /// Install one logical map-update point through the complete rootset.
    ///
    /// Category ordinals are translated by the scheduler inventory closure.
    /// This facade copies the exact root words, prepares and consumes the
    /// source-free term receipt inside one stopped scope, then publishes the
    /// rewritten slots and absolute binary virtual-heap totals together.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn install_map_update_point<'roots, Retained, InventoryError>(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        hash: u64,
        route: dreamvm_term::PreparedMapUpdatePointRoute,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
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
        let identity = match self.heap.region_set.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                return Err(ProcessRegionMapUpdatePointFailure::TermDomain {
                    rejection,
                    promotion,
                });
            }
        };
        let mut admission = ProcessRegionRootAdmission {
            owner: &mut self.heap.region_set,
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
        let current_map = root_words[current_map_ordinal];
        let key = root_words[key_ordinal];
        let value = root_words[value_ordinal];
        let receipt = match self.heap.region_set.prepare_map_update_point_receipt(
            lease,
            update_generation,
            current_map_ordinal,
            current_map,
            key_ordinal,
            key,
            value_ordinal,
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
        let commit = self
            .heap
            .region_set
            .install_prepared_map_update_point_with_flat_promotion(
                lease,
                update_generation,
                root_words.into_boxed_slice(),
                receipt,
                promotion,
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
        for (slot, word) in roots
            .slots_mut()
            .zip(rewritten_existing_roots.iter().copied())
        {
            **slot = word;
        }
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

    /// Classify and copy one resident native-record field atomically.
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
        let arity = self
            .heap
            .region_set
            .with_owner_term_ref(built.word, |term| term.tuple_arity())
            .map_err(ProcessBuiltTupleProjectionRejection::Source)?
            .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
            .ok_or(ProcessBuiltTupleProjectionRejection::NotTuple)?;
        if arity != N {
            return Err(ProcessBuiltTupleProjectionRejection::Arity {
                expected: N,
                observed: arity,
            });
        }
        let mut scratch = [self.nil(); N];
        for (index, slot) in scratch.iter_mut().enumerate() {
            if !self
                .heap
                .region_set
                .project_owner_tuple_element_into(built.word, index, slot)
                .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
            {
                return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
            }
        }
        *output_slots = scratch;
        Ok(())
    }

    /// Unpack one newly built tuple into a dynamic unpublished root suffix.
    ///
    /// The caller must keep the output suffix private until this method
    /// succeeds. Shape and arity are validated before any slot changes. Once
    /// validated, every indexed child is guaranteed by the sealed tuple
    /// representation; a projection rejection is an invariant terminal, not
    /// an allocation retry.
    pub fn unpack_built_tuple_into_slice(
        &mut self,
        built: ProcessBuiltTerm,
        output_slots: &mut [ExecutionWord],
    ) -> Result<(), ProcessBuiltTupleProjectionRejection> {
        let arity = self
            .heap
            .region_set
            .with_owner_term_ref(built.word, |term| term.tuple_arity())
            .map_err(ProcessBuiltTupleProjectionRejection::Source)?
            .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
            .ok_or(ProcessBuiltTupleProjectionRejection::NotTuple)?;
        if arity != output_slots.len() {
            return Err(ProcessBuiltTupleProjectionRejection::Arity {
                expected: output_slots.len(),
                observed: arity,
            });
        }
        for (index, slot) in output_slots.iter_mut().enumerate() {
            if !self
                .heap
                .region_set
                .project_owner_tuple_element_into(built.word, index, slot)
                .map_err(ProcessBuiltTupleProjectionRejection::Projection)?
            {
                return Err(ProcessBuiltTupleProjectionRejection::NotTuple);
            }
        }
        Ok(())
    }

    /// Snapshot heap-only scalar state without exposing its owner.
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
                    .start_fragment_root_batch_detach(lease, &compound_roots)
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

    /// Detach ordered source roles once and clone their immutable owners into
    /// preallocated destination cohorts.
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
        for (destination, (arity, mut storage)) in destination_arities
            .iter()
            .copied()
            .zip(destinations)
            .enumerate()
        {
            storage.extend(source[..arity.get()].iter().cloned());
            let cohort = OwnedTermCohort::from_preallocated(storage).map_err(|rejection| {
                ProcessOwnedTermFanoutDetachFailure::Cohort {
                    destination,
                    rejection,
                }
            })?;
            cohorts.push(cohort);
        }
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            for (slot, word) in roots.slots_mut().zip(rewritten.iter().copied()) {
                **slot = word;
            }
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

    /// Install the current GetMapElements value as one opaque cohort.
    ///
    /// The lexical selection, complete holder inventory, transient resident
    /// pins, persistent imports, and the current output enter one stopped
    /// RegionSet replacement. Only the complete inventory prefix is published
    /// back to process holders. The transient suffix is retired inside this
    /// call and the result remains opaque until the opcode commits its current
    /// destination.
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
            owner: &mut self.heap.region_set,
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
            for (slot, word) in roots
                .slots_mut()
                .zip(rewritten.iter().take(complete_root_count).copied())
            {
                **slot = word;
            }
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
            owner: &mut self.heap.region_set,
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessDetachedMessageRootBatch {
    commit: RegionSetDetachedMessageCommit,
}

/// Source-resident scalar classification for one selected I/O reply body.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessDetachedIoReplyShape {
    /// The body is an integer strictly greater than zero.
    PositiveInteger,
    /// The body is every other valid BEAM value.
    Other,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionRootAdmission<'scan> {
    owner: &'scan mut RegionSetOwner,
    identity: RegionRootScanIdentity,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One collection-only post-rewrite operation over verified root geometry.
///
/// The scheduler constructs this value from its sealed category ranges. It
/// retains no root slot or RegionSet owner. The collector consumes it against
/// the already rewritten word buffer before finalizing the pass accounting.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionPostCollection<'roots> {
    map_update: Option<ProcessRegionMapUpdatePostCollection<'roots>>,
    map_query: Option<ProcessRegionMapQueryPostCollection<'roots>>,
    lexical_semantic: Option<ProcessRegionLexicalSemanticPostCollection<'roots>>,
    yielding_map_snapshots: Vec<ProcessRegionYieldingMapSnapshotPostCollection<'roots>>,
    yielding_semantic_pair: Option<ProcessRegionYieldingSemanticPairPostCollection<'roots>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ProcessRegionMapUpdatePostCollection<'roots> {
    update_generation: u64,
    category_start: usize,
    roots_len: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ProcessRegionMapQueryPostCollection<'roots> {
    update_generation: u64,
    category_start: usize,
    roots_len: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ProcessRegionLexicalSemanticPostCollection<'roots> {
    update_generation: u64,
    category_start: usize,
    roots_len: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

/// One yielding snapshot workspace bound to exact `YieldingBif` category
/// coordinates for allocation-free postcollection refresh.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionYieldingMapSnapshotPostCollection<'roots> {
    snapshot_generation: u64,
    source_category_ordinal: usize,
    semantic_category_start: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

/// One yielding semantic-pair workspace bound to `YieldingBif` coordinates.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionYieldingSemanticPairPostCollection<'roots> {
    generation: u64,
    left_category_ordinal: usize,
    right_category_ordinal: usize,
    semantic_category_start: usize,
    semantic_roots_len: usize,
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
    #[must_use]
    pub fn map_update(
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
                workspace,
            }),
            map_query: None,
            lexical_semantic: None,
            yielding_map_snapshots: Vec::new(),
            yielding_semantic_pair: None,
        }
    }

    /// Add one running resident map-query workspace to the collection hook.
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

    fn run(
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
                .expect("map-update collection category length fits usize");
            let category_end = map_update
                .category_start
                .checked_add(category_len)
                .expect("map-update collection range end fits usize");
            let category = rewritten
                .get(map_update.category_start..category_end)
                .expect("verified map-update category remains in rewritten roots");
            let (roots, tail) = category.split_at(map_update.roots_len);
            let (semantic_roots, result) = tail.split_at(map_update.semantic_roots_len);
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
                .expect("map-query collection category length fits usize");
            let category_end = map_query
                .category_start
                .checked_add(category_len)
                .expect("map-query collection range end fits usize");
            let category = rewritten
                .get(map_query.category_start..category_end)
                .expect("verified map-query category remains in rewritten roots");
            let (roots, semantic_roots) = category.split_at(map_query.roots_len);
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
        let yielding_map_capability = if self.yielding_map_snapshots.is_empty() {
            None
        } else {
            Some(
                yielding_map_capability
                    .expect("a yielding map snapshot retains current lexical authority"),
            )
        };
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
            owner
                .refresh_lexical_map_update_candidate_semantics_after_collection(
                    lease,
                    yielding_map_capability
                        .expect("a yielding map snapshot retains current lexical authority"),
                    snapshot.snapshot_generation,
                    snapshot.workspace,
                    core::slice::from_ref(&source),
                    semantic_roots,
                )
                .expect("postcollection yielding snapshot refresh is allocation-free");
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
        self.owner.shallow_validate_root_word(&self.identity, word)
    }
}

/// Terminal of one process root-inventory collection operation.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

/// Failure before one dynamic map-semantic root joins its holder inventory.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

/// Postcommit status for one holder-private map-update result point.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessRegionMapUpdatePointCommit {
    pub changed: bool,
    pub retirement_incident: bool,
}

/// Opaque result and scalar progress from one persistent-map snapshot step.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessRegionFragmentInstallCommit {
    /// Imported graph and binary virtual-heap accounting.
    pub report: RegionSetFragmentInstallReport,
    /// A contained owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Prepared sole-owner transaction for one complete process root inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionFragmentInstaller<'heap, 'roots> {
    heap: &'heap mut ProcessHeap,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Prepared one-shot direct construction under a complete process inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionTermBuilder<'heap, 'roots> {
    heap: &'heap mut ProcessHeap,
    lease: &'heap SchedulerTermLease,
    roots: Rootset<'roots>,
    root_words: Box<[ExecutionWord]>,
    prepared: PreparedTermBuild,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Prepared fused literal import and enclosing build under one root inventory.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a built process term must publish into its reserved holder"]
pub struct ProcessBuiltTerm {
    word: ExecutionWord,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Why one opaque built tuple could not fill its unpublished output cohort.
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessBuiltTerm {
    /// Fill the exact private holder slot owned by a scheduler publication
    /// partition.
    ///
    /// This method is guarded to the sole scheduler partition implementation
    /// and focused authority tests. It exposes no word by value.
    #[doc(hidden)]
    pub fn publish_into(self, slot: &mut ExecutionWord) {
        *slot = self.word;
    }
}

/// Opaque ordered destination-owned results from one module-literal commit.
///
/// The cohort is move-only and exposes no word, root identity, Fragment
/// owner, Store, or caller output slot. Consuming traversal retains the exact
/// input role order.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use = "a built process term cohort must publish every ordered role"]
pub struct ProcessBuiltTermCohort {
    words: Box<[ExecutionWord]>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Allocation-free consuming traversal of one built process-term cohort.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessBuiltTermCohortIter {
    words: std::vec::IntoIter<ExecutionWord>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessBuiltTermCohort {
    /// Number of ordered roles produced by the atomic import.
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

#[cfg(feature = "term-heap-kernel-migration")]
impl Iterator for ProcessBuiltTermCohortIter {
    type Item = ProcessBuiltTerm;

    fn next(&mut self) -> Option<Self::Item> {
        self.words.next().map(|word| ProcessBuiltTerm {
            word,
            _thread_bound: core::marker::PhantomData,
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.words.size_hint()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ExactSizeIterator for ProcessBuiltTermCohortIter {}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for ProcessBuiltTermCohort {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ProcessBuiltTermCohort")
            .field("len", &self.words.len())
            .finish_non_exhaustive()
    }
}

/// Irreversible publication of one directly constructed resident value.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionWritableAppendCommit {
    built_result: ProcessBuiltTerm,
    /// Source bits copied by a stale, pinned, or grown fallback.
    pub copied_bits: u64,
    /// A contained old owner panicked after publication.
    pub retirement_incident: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRegionModuleLiteralBatchInstallCommit {
    built_results: ProcessBuiltTermCohort,
    /// Exact imported graph and binary virtual-heap observation.
    pub report: RegionSetFragmentInstallReport,
    /// A contained old or source owner panicked while retiring after commit.
    pub retirement_incident: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessRegionModuleLiteralBatchInstallCommit {
    /// Consume the commit into its opaque ordered values and observations.
    pub fn into_parts(self) -> (ProcessBuiltTermCohort, RegionSetFragmentInstallReport, bool) {
        (self.built_results, self.report, self.retirement_incident)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessRegionWritableAppendInstaller<'_, '_> {
    /// Publish one active-writable result and rewrite every admitted root.
    ///
    /// Every rejection returns the exact unconsumed tail. Root slots and all
    /// binary-vheap policy words remain unchanged until the RegionSet commits.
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
            for (slot, word) in roots.slots_mut().zip(rewritten.iter().copied()) {
                **slot = word;
            }
        }
        heap.settle_region_set_binary_usage(
            commit.replacement_young_binary_words,
            commit.replacement_old_binary_words,
        );
        Ok(ProcessRegionWritableAppendCommit {
            built_result: ProcessBuiltTerm {
                word: commit.exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            copied_bits: commit.copied_bits,
            retirement_incident: commit.retirement_incident,
        })
    }
}

/// Prepared same-VM owned-value installation under one complete root cohort.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionOwnedTermInstaller<'heap, 'roots> {
    inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    prepared: PreparedOwnedTerm,
}

/// Prepared complete-root writable append under one process heap borrow.
#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionModuleLiteralBatchInstaller<'heap, 'roots> {
    inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    prepared: PreparedModuleLiteralValueBatch,
}

/// Prepared same-VM owned-value cohort under one complete root inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionOwnedTermCohortInstaller<'heap, 'roots, 'outputs> {
    inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    prepared: PreparedOwnedTermCohort,
    output_slots: &'outputs mut [ExecutionWord],
}

/// Prepared multi-backing owned import under one complete root inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ProcessRegionOwnedTermImportBatchInstaller<'heap, 'roots, 'outputs> {
    inner: ProcessRegionFragmentInstaller<'heap, 'roots>,
    prepared: PreparedOwnedTermImportBatch,
    output_slots: &'outputs mut [ExecutionWord],
}

/// Irreversible process-heap publication of one owned-value cohort.
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
            for (slot, word) in roots
                .slots_mut()
                .zip(rewritten.iter().take(complete_root_count).copied())
            {
                **slot = word;
            }
            if let Some((post_rewrite, capability)) = post_rewrite {
                post_rewrite.run(
                    &heap.region_set,
                    lease,
                    Some(capability),
                    &rewritten[..complete_root_count],
                );
            }
        }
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
            for (slot, word) in roots
                .slots_mut()
                .zip(rewritten.iter().take(complete_root_count).copied())
            {
                **slot = word;
            }
        }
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

#[cfg(feature = "term-heap-kernel-migration")]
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
            retirement_incident,
        } = heap
            .region_set
            .install_prepared_same_vm_module_literal_term_build(
                lease, root_words, prepared, base,
            )?;
        for (slot, word) in roots
            .slots_mut()
            .zip(rewritten_existing_roots.iter().copied())
        {
            **slot = word;
        }
        heap.settle_region_set_install_report(&report);
        Ok(ProcessRegionModuleLiteralTermBuildCommit {
            built_result: ProcessBuiltTerm {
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

#[cfg(feature = "term-heap-kernel-migration")]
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
            retirement_incident,
        } = heap
            .region_set
            .install_prepared_same_vm_owned_term_term_build(lease, root_words, prepared, base)?;
        for (slot, word) in roots
            .slots_mut()
            .zip(rewritten_existing_roots.iter().copied())
        {
            **slot = word;
        }
        heap.settle_region_set_install_report(&report);
        Ok(ProcessRegionTermBuildCommit {
            built_result: ProcessBuiltTerm {
                word: exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            constructed_objects,
            constructed_words,
            retirement_incident,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ProcessRegionRecoverableOwnedTermTermBuildInstaller<'_, '_> {
    /// Commit one cloned destination preparation into an unpublished result.
    ///
    /// An install rejection returns the exact original roles and plan. A
    /// successful swap retires those retry copies under panic containment and
    /// folds that observation into the commit's retirement incident.
    pub fn install_recoverable(
        self,
    ) -> Result<ProcessRegionTermBuildCommit, ProcessRecoverableOwnedTermInstallFailure> {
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
        for (slot, word) in roots
            .slots_mut()
            .zip(rewritten_existing_roots.iter().copied())
        {
            **slot = word;
        }
        heap.settle_region_set_install_report(&report);
        let retry_retirement_incident =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop((retry_owned, retry_plan))
            })) {
                Ok(()) => false,
                Err(payload) => {
                    core::mem::forget(payload);
                    true
                }
            };
        Ok(ProcessRegionTermBuildCommit {
            built_result: ProcessBuiltTerm {
                word: exported_root,
                _thread_bound: core::marker::PhantomData,
            },
            constructed_objects,
            constructed_words,
            retirement_incident: retirement_incident || retry_retirement_incident,
        })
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
        for (slot, word) in roots
            .slots_mut()
            .zip(rewritten_existing_roots.iter().copied())
        {
            **slot = word;
        }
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

#[cfg(feature = "term-heap-kernel-migration")]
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
            for (slot, word) in inner.roots.slots_mut().zip(rewritten.iter().copied()) {
                **slot = word;
            }
        }
        inner.heap.settle_region_set_install_report(&commit.report);
        *exported_slot = commit.exported_root;
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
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
            for (slot, word) in inner.roots.slots_mut().zip(rewritten.iter().copied()) {
                **slot = word;
            }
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

#[cfg(feature = "term-heap-kernel-migration")]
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
            for (slot, word) in inner.roots.slots_mut().zip(rewritten.iter().copied()) {
                **slot = word;
            }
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

#[cfg(feature = "term-heap-kernel-migration")]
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
            for (slot, word) in inner.roots.slots_mut().zip(rewritten.iter().copied()) {
                **slot = word;
            }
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

#[cfg(feature = "term-heap-kernel-migration")]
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
            for (slot, word) in self.roots.slots_mut().zip(rewritten.iter().copied()) {
                **slot = word;
            }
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
    /// Fragment value replaces the owner atomically while traversing only its
    /// selected reachable graph. Both arms preserve the complete existing
    /// root inventory and all five binary-vheap policy words on rejection.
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
            for (slot, word) in self.roots.slots_mut().zip(rewritten.iter().copied()) {
                **slot = word;
            }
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
            for (slot, word) in self.roots.slots_mut().zip(rewritten.iter().copied()) {
                **slot = word;
            }
        }
        self.heap.settle_region_set_install_report(&commit.report);
        Ok((
            ProcessBuiltTerm {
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
        for (slot, word) in self
            .roots
            .slots_mut()
            .zip(commit.rewritten_existing_roots.iter().copied())
        {
            **slot = word;
        }
        self.heap.settle_region_set_install_report(&commit.report);
        exported_slots.copy_from_slice(&commit.exported_roots);
        Ok(ProcessRegionFragmentInstallCommit {
            report: commit.report,
            retirement_incident: commit.retirement_incident,
        })
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::hook::ResourceDropHook;
use crate::rootset::Rootset;
use crate::stats::GcStats;
#[cfg(feature = "unsafe-arena")]
use dreamvm_term::arena_kernel::Region;

// ---------------------------------------------------------------------------
// Constants (BEAM defaults)
// ---------------------------------------------------------------------------

/// Initial young-generation collection threshold.
///
/// Matches BEAM's `H_DEFAULT_SIZE = 233`. The value is in BEAM words. Both
/// collectors compare it with physical BEAM-word occupancy.
pub const INITIAL_HEAP_SIZE: usize = 233;

/// Bytes per BEAM word on the supported 64-bit targets, matching the
/// `sizeof(Eterm)` divisor OTP applies when charging binary overhead.
#[cfg(not(feature = "term-heap-kernel-migration"))]
const BEAM_WORD_BYTES: usize = 8;

/// Off-heap binary payload reachable from `term`, in BEAM words.
///
/// Mirrors OTP's `MSO(p).overhead` contribution for one heap value: each
/// refcounted binary header contributes `orig_size / sizeof(Eterm)`, the *whole
/// retained allocation* rather than the visible subrange, because that is what
/// a collection would release. Values under OTP's on-heap threshold contribute
/// nothing; they live in the heap proper and are already charged there.
///
/// Repeated references are counted repeatedly. Two sub-binaries retaining one
/// allocation are two off-heap headers on OTP's list and are charged twice, so
/// the sum tracks header count rather than unique allocations.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn binary_overhead_words(term: &Term) -> usize {
    let mut words = 0usize;
    term.for_each_refc_binary(|info| {
        words = words.saturating_add(info.size / BEAM_WORD_BYTES);
    });
    words
}

#[inline]
fn young_binary_vheap_is_full(used: usize, limit: usize) -> bool {
    used > limit
}

#[inline]
fn old_binary_vheap_is_full(used: usize, limit: usize) -> bool {
    used >= limit
}

#[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn with_young_credit(self, words: usize) -> Self {
        Self {
            bin_vheap: self.bin_vheap.saturating_add(words),
            ..self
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
/// # Examples
///
/// ```
/// use dreamvm_gc::ProcessHeap;
/// use dreamvm_term::Term;
///
/// let mut heap = ProcessHeap::new();
/// let keep = Term::cons(Term::from(42_i64), Term::nil());
/// heap.alloc(keep.clone());
/// heap.alloc(Term::from(1.0_f64));
///
/// // Roots are the terms the interpreter is currently live on (registers,
/// // stack slots). Here we keep only the integer alive.
/// let roots = vec![keep];
/// let stats = heap.gc_minor(&roots, None);
/// assert_eq!(stats.young_kept, 2);
/// assert_eq!(stats.young_dropped, 2);
/// ```
///
/// # Ownership
///
/// The heap is owned and accessed exclusively by its process while that
/// process holds a scheduler slot. Cross-process and cross-thread transfer
/// detaches into `OffHeapTerm` or copies into the destination process; the heap
/// itself is never shared.
pub struct ProcessHeap {
    /// Terms allocated since the last minor GC (new-space).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    young: Vec<Term>,
    /// Terms that have survived at least one minor GC.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    old: Vec<Term>,
    /// Sole owner of both direct generations and every cold descriptor.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
    max_heap_limits: MaxHeapSizeLimits,
    /// Atomic owner of young/old binary usage, their limits, and their floor.
    binary_vheap_policy: ProcessBinaryVHeapPolicy,
    /// Number of minor GCs performed since the last major GC.
    minor_gc_count: u16,
    /// Maximum minor GCs before a major GC is forced.
    ///
    /// OTP default: `u16::MAX`. See `DEFAULT_MAX_MINOR_GCS`.
    max_minor_gcs: u16,
    /// The process-owned young and old cons regions. The scheduler installs a
    /// pointer to young space in thread-local state while this process runs.
    ///
    /// # Why the regions live in one `Box`
    ///
    /// The regions are heap-indirected so their addresses stay stable across
    /// any `Process` move. Production keeps `Process` in one boxed resident
    /// body. `RunLease` withdraws and restores that same box while exclusively
    /// borrowing `ResidentStore`, so a slot never relocates the live body.
    /// Lower-layer standalone `ProcessTable` composition may still move a
    /// `Process` value as its map grows. In either composition, boxing the
    /// regions keeps the arena allocation unchanged: the `Box` pointer may
    /// move, while its pointee stays put.
    ///
    /// Production residency is currently fixed. A future owner-granted
    /// transfer must first consume `RunLease` after context-out, so it cannot
    /// move the boxed resident while this pointer is installed. Moving the
    /// resident box later still leaves the separately boxed `Region` at its
    /// stable address.
    ///
    /// The fields do not exist without `unsafe-arena`; that configuration uses
    /// the snapshot vectors above.
    #[cfg(feature = "unsafe-arena")]
    regions: Box<HeapRegions>,
}

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
const _: [(); 88] = [(); core::mem::size_of::<ProcessHeap>()];

#[cfg(feature = "term-heap-kernel-migration")]
struct MaxHeapSizeLimits {
    young: usize,
    old: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
struct RegionSetCollectionPolicy {
    kind: RegionSetCollectionKind,
    min_heap_size: usize,
    reserved_young_words: usize,
    excluded_roots: Option<RegionSetCollectionRootRange>,
}

#[cfg(feature = "unsafe-arena")]
struct HeapRegions {
    young: Region,
    old: Region,
    /// Liveness identity for the scheduler TLS pointer. Keeping it beside the
    /// boxed regions preserves the hot `ProcessHeap` record's size.
    arena_owner: dreamvm_term::ArenaOwner,
}

#[cfg(feature = "unsafe-arena")]
impl HeapRegions {
    fn new() -> Self {
        Self {
            young: Region::new(),
            old: Region::new(),
            arena_owner: dreamvm_term::ArenaOwner::new(),
        }
    }
}

#[cfg(feature = "unsafe-arena")]
impl Drop for ProcessHeap {
    fn drop(&mut self) {
        // Fail closed if an unsafe caller leaked the context guard: clear TLS
        // before `regions` is reclaimed. A nested context owned by another heap
        // is left alone; its guard will refuse to restore this dead owner.
        dreamvm_term::invalidate_current_arena(&self.regions.arena_owner);
    }
}

impl ProcessHeap {
    /// Build one owned-role semantic plan through a private zero-root owner.
    ///
    /// The source remains recoverable through every allocation, qualification,
    /// and install rejection before the temporary RegionSet commits. Success
    /// returns only canonical immutable ownership. No process root inventory or
    /// compatibility `Term` crosses this transaction.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn build_off_vm_owned_plan_recoverable<ResolveError>(
        lease: &SchedulerTermLease,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl TermBuildAtomResolver<Error = ResolveError>
        + OwnedTermCohortAtomResolver<Error = ResolveError>,
    ) -> Result<(OwnedTerm, bool), OffVmRecoverableOwnedTermBuildFailure> {
        use core::convert::Infallible;

        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let mut heap = match Self::new_in_term_domain(lease) {
            Ok(heap) => heap,
            Err(_) => {
                return Err(OffVmRecoverableOwnedTermBuildFailure::Retry {
                    owned: owned.take().expect("the rejected source retains its roles"),
                    plan: plan.take().expect("the rejected source retains its plan"),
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
                Err(_) => {
                    return Err(OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned: owned
                            .take()
                            .expect("precommit rejection restores exact roles"),
                        plan: plan
                            .take()
                            .expect("precommit rejection restores the exact plan"),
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
                    failure: _,
                }) => Err(OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }),
                Err(
                    ProcessRecoverableOwnedTermBuildFailure::Detach {
                        retirement_incident,
                        ..
                    }
                    | ProcessRecoverableOwnedTermBuildFailure::Publication {
                        retirement_incident,
                        ..
                    },
                ) => Err(OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[doc(hidden)]
    #[must_use]
    pub fn observation(&self) -> ProcessHeapObservation {
        Self::observe_fields(self)
    }

    fn observe_fields(&self) -> ProcessHeapObservation {
        ProcessHeapObservation {
            young_limit: self.young_limit(),
            old_limit: self.old_limit(),
            young_len: self.young_len(),
            old_len: self.old_len(),
            bin_vheap: self.bin_vheap(),
            bin_vheap_size: self.bin_vheap_size(),
            bin_old_vheap: self.bin_old_vheap(),
            bin_old_vheap_size: self.bin_old_vheap_size(),
            min_bin_vheap_size: self.binary_vheap_policy.min_bin_vheap_size,
            minor_gcs: self.minor_gc_count(),
            max_minor_gcs: self.max_minor_gcs(),
            #[cfg(feature = "term-heap-kernel-migration")]
            max_heap_young_limit: self.max_heap_limits.young,
            #[cfg(feature = "term-heap-kernel-migration")]
            max_heap_old_limit: self.max_heap_limits.old,
        }
    }

    /// Project the two physical RegionSet usage totals from the whole process
    /// policy. The term layer neither owns nor reconstructs the three limit
    /// words.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn region_set_binary_vheap_base(&self) -> RegionSetFragmentInstallVHeapBase {
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: self.binary_vheap_policy.bin_vheap,
            old_binary_words: self.binary_vheap_policy.bin_old_vheap,
        }
    }

    /// Publish one RegionSet replacement's physical usage into the complete
    /// process policy while preserving its limits and floor.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn settle_region_set_binary_usage(&mut self, young: usize, old: usize) {
        self.binary_vheap_policy = self.binary_vheap_policy.with_imported_usage(young, old);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn settle_region_set_install_report(&mut self, report: &RegionSetFragmentInstallReport) {
        self.settle_region_set_binary_usage(
            report.replacement_young_binary_words,
            report.replacement_old_binary_words,
        );
    }

    /// Create a new `ProcessHeap` with BEAM-default initial limits.
    ///
    /// Young-generation limit: `INITIAL_HEAP_SIZE` (233 slots). The young
    /// backing `Vec` itself starts empty and grows on demand (see
    /// [`with_capacity`][ProcessHeap::with_capacity]). Old-generation limit:
    /// `0` -- the old heap is unallocated at spawn (matching OTP's
    /// `OLD_HEAP(p) == NULL`), sized on the first tenuring minor GC.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn new() -> Self {
        Self::with_capacity(INITIAL_HEAP_SIZE)
    }

    /// Create the sole process heap inside one scheduler term domain.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, allocation, or RegionSet layout
    /// rejection before publishing a process heap.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn new_in_term_domain(
        lease: &SchedulerTermLease,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        Self::with_capacity_in_term_domain(lease, INITIAL_HEAP_SIZE)
    }

    /// Create a heap with the given initial young-generation limit.
    ///
    /// The old-generation limit starts at `0`: OTP allocates no old heap until
    /// the first minor GC finds mature data to promote, so a freshly spawned
    /// process reports `process_info(total_heap_size) == heap_size` and
    /// `old_heap_block_size == 0`.
    ///
    /// Snapshot backing vectors start empty and grow on demand. The configured
    /// limit remains the value reported through process introspection; it is not
    /// a Rust allocation capacity.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn with_capacity(initial_young: usize) -> Self {
        Self::with_capacity_and_min_bin_vheap_size(initial_young, BIN_VH_MIN_SIZE, BIN_VH_MIN_SIZE)
    }

    /// Create a process heap with an exact young-generation policy limit.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, allocation, or RegionSet layout
    /// rejection before publishing a process heap.
    #[cfg(feature = "term-heap-kernel-migration")]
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

    /// Create a fresh heap with a requested binary virtual-heap floor.
    ///
    /// OTP rounds the spawn option through its heap-size table after applying
    /// the current VM-local floor, then initializes `min_vheap_size`,
    /// `bin_vheap_sz`, and `bin_old_vheap_sz` to that same value. Runtime
    /// `process_flag/2` updates use
    /// [`set_min_bin_vheap_size`][Self::set_min_bin_vheap_size] instead and do
    /// not rewrite the two live limits.
    ///
    /// OTP 29.0.5 source: `erts/emulator/beam/erl_process.c`, process
    /// initialization of `min_vheap_size`, `bin_vheap_sz`, and
    /// `bin_old_vheap_sz`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn with_capacity_and_min_bin_vheap_size(
        initial_young: usize,
        requested_min_bin_vheap_size: usize,
        vm_min_bin_vheap_size: usize,
    ) -> Self {
        let min_bin_vheap_size =
            next_bin_vheap_size_with_floor(requested_min_bin_vheap_size, vm_min_bin_vheap_size);
        Self {
            young: Vec::new(),
            old: Vec::new(),
            young_limit: initial_young,
            // Old heap unallocated until the first tenuring minor GC (OTP
            // `OLD_HEAP == NULL`). Sized then to `next_heap_size(size_before, 1)`
            // in `size_limits_after_minor`.
            old_limit: 0,
            // Both virtual heaps start empty at the OTP floor. A process that
            // never touches an off-heap binary never moves these.
            binary_vheap_policy: ProcessBinaryVHeapPolicy::new(min_bin_vheap_size),
            minor_gc_count: 0,
            max_minor_gcs: DEFAULT_MAX_MINOR_GCS,
            // Fresh regions share one box so their scheduler-visible addresses
            // remain stable if the containing Process moves.
            #[cfg(feature = "unsafe-arena")]
            regions: Box::new(HeapRegions::new()),
        }
    }

    /// Create a fresh RegionSet-backed heap with binary virtual-heap policy.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, allocation, or RegionSet layout
    /// rejection before publishing a process heap.
    #[cfg(feature = "term-heap-kernel-migration")]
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
        })
    }

    /// Run one operation under the sole process term scope.
    ///
    /// The higher-ranked callback prevents the owner borrow from escaping or
    /// coexisting with collection. The scope exposes value operations, never
    /// the raw RegionSet owner.
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
        let started = Instant::now();
        let young_before = self.region_set.young_word_len();
        let old_before = self.region_set.old_word_len();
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
        for (slot, word) in roots.slots_mut().zip(words.iter().copied()) {
            **slot = word;
        }
        post_collection.run(&self.region_set, lease, yielding_map_capability, &words);
        let report = commit.report;
        let semantic_young_before = young_before
            .checked_sub(report.excluded.young_direct_words_before)
            .expect("exclusive young roots cannot exceed physical young occupancy");
        let semantic_old_before = old_before
            .checked_sub(report.excluded.old_direct_words_before)
            .expect("exclusive old roots cannot exceed physical old occupancy");
        let semantic_young_after = self
            .region_set
            .young_word_len()
            .checked_sub(report.excluded.young_direct_words_after)
            .expect("exclusive young roots cannot exceed post-GC young occupancy");
        let semantic_old_after = self
            .region_set
            .old_word_len()
            .checked_sub(report.excluded.old_direct_words_after)
            .expect("exclusive old roots cannot exceed post-GC old occupancy");
        match kind {
            RegionSetCollectionKind::Minor => {
                let old_after = self.region_set.old_word_len();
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
                    hibernate_region_set_young_limit(self.region_set.young_word_len())
                } else {
                    adjust_after_fullsweep(
                        self.young_limit,
                        self.region_set.young_word_len(),
                        min_heap_size,
                    )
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
        let physical_required = self
            .region_set
            .young_word_len()
            .saturating_add(reserved_young_words);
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
        Ok(RegionSetGcCommit {
            stats: GcStats {
                young_kept: report.reachable_young_words,
                young_dropped: young_before.saturating_sub(report.reachable_young_words),
                old_kept,
                old_dropped,
                elapsed: started.elapsed(),
            },
            retirement_incident: commit.retirement_incident,
            excluded: report.excluded,
        })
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
    #[cfg(feature = "term-heap-kernel-migration")]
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

    #[cfg(feature = "term-heap-kernel-migration")]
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
            owner: &mut self.region_set,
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

    #[cfg(feature = "term-heap-kernel-migration")]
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

    #[cfg(feature = "term-heap-kernel-migration")]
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

    #[cfg(feature = "term-heap-kernel-migration")]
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
            owner: &mut self.region_set,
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

    /// Run with the safe heap's exclusive temporary family-migration authority.
    ///
    /// Each invocation creates a fresh invariant brand. Admitted legacy owners
    /// cannot escape the callback or enter a different heap's scope. The scope
    /// exposes no migrated-word constructor and keeps every other mutable heap
    /// operation borrowed out until the callback ends.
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

    /// The address of this process's young cons [`Region`], type-erased to
    /// `*mut ()` for the scheduler arena handoff.
    ///
    /// [`Self::install_arena`] passes this pointer to the term allocator so every
    /// `Term::cons` during the guarded process slot bumps this region.
    ///
    /// # Slot-stable by construction
    ///
    /// The returned pointer addresses the *heap* `Region` the `Box` owns
    /// (`&raw mut self.regions.young`), not an inline field. It therefore
    /// survives Store slot bookkeeping, lease withdrawal and restoration, and
    /// lower-layer standalone table growth: moving an outer owner moves only
    /// the `Box` pointer and leaves the boxed `Region` where it was allocated.
    /// Cons allocation may safely dereference the installed pointer for the
    /// duration of the scheduler slot.
    ///
    /// The scheduler's thread-local arena slot uses `*mut ()` because it also
    /// represents the current and off-heap destination states. Bounded term
    /// copies should use [`Self::young_arena`] instead; it retains the region's
    /// exclusive borrow in the type system.
    #[cfg(feature = "unsafe-arena")]
    pub fn young_region_ptr(&mut self) -> *mut () {
        // `&raw mut self.regions.young` is the address of the `Region` inside
        // the boxed pair, not the address of the `Box` field inside
        // `ProcessHeap`. The heap allocation is move-stable across a `Process`
        // relocation, which is what makes this pointer slot-stable.
        (&raw mut self.regions.young) as *mut ()
    }

    /// Borrow this process's young region as a destination for a term copy.
    ///
    /// The returned arena keeps the region exclusively borrowed for as long as
    /// the copy destination exists. The raw [`Self::young_region_ptr`] handoff
    /// is reserved for scheduler context installation, whose slot lifetime is
    /// enforced by the context-in/context-out protocol instead of a lexical
    /// Rust borrow.
    ///
    /// # Safety
    ///
    /// Every heap term copied through the returned arena may become resident in
    /// this heap's young region. The caller must place those terms in roots
    /// owned by this same process before the heap can collect, and must not
    /// inspect them across a collection unless the collector traced and rewrote
    /// them. See [`dreamvm_term::Arena::for_region`] for the complete reclaim
    /// contract.
    #[cfg(feature = "unsafe-arena")]
    #[allow(unsafe_code)]
    pub unsafe fn young_arena(&mut self) -> dreamvm_term::Arena<'_> {
        // SAFETY: this method forwards the same caller obligation documented
        // above; the exclusive borrow is retained by the returned Arena.
        unsafe { dreamvm_term::Arena::for_region(&mut self.regions.young) }
    }

    /// Install this process's young cons `Region` as the calling thread's
    /// current arena until the returned guard drops. Arena context and its
    /// allocation-pressure counters move together; nested guards restore both.
    ///
    /// This is the scheduler context-in entry point. Context-out is RAII:
    /// dropping the guard restores the previous arena even during unwinding.
    ///
    /// Safe Rust cannot express the full contract. Production already holds
    /// the exact boxed resident and the whole `ResidentStore` through
    /// `RunLease`. Holding a lexical `&mut ProcessHeap` borrow for the slot
    /// would overlap the process mutation and exact root inventory that lease
    /// must expose, while omitting the borrow would let a nominally safe caller
    /// dispose the lease and drop the heap first. Moreover, `Term` does not
    /// carry a region lifetime. The operation is therefore explicitly unsafe
    /// rather than presenting a guard whose type cannot enforce its promise.
    ///
    /// Safe code cannot install the raw process arena:
    ///
    /// ```compile_fail
    /// use dreamvm_gc::ProcessHeap;
    ///
    /// let mut heap = ProcessHeap::new();
    /// let _installed = heap.install_arena();
    /// ```
    ///
    /// # Safety
    ///
    /// The owning `ProcessHeap` must remain alive and exclusively scheduler-
    /// owned until the guard drops on this thread. Guards must be strictly
    /// nested, dropped in reverse order, and never forgotten. The guard must
    /// drop before process exit, migration, or any other operation that can
    /// reclaim the region. Terms allocated during the scope must remain in
    /// this process's complete GC root set until collection rewrites or
    /// reclaims them. Heap teardown invalidates a leaked TLS pointer as a
    /// fail-closed backstop, but does not make violating these obligations
    /// sound.
    #[cfg(feature = "unsafe-arena")]
    #[inline]
    #[allow(unsafe_code)]
    pub unsafe fn install_arena(&mut self) -> crate::ProcessArenaGuard {
        let region = self.young_region_ptr();
        let young_limit = self.young_limit();
        // SAFETY: the caller accepts the heap-liveness, thread, and rooting
        // obligations above; the pointer names this heap's move-stable boxed
        // young Region.
        crate::ProcessArenaGuard::new(unsafe {
            dreamvm_term::enter_current_arena(region, &self.regions.arena_owner, young_limit)
        })
    }

    /// Register this process's region ranges for foreign-pointer diagnostics.
    ///
    /// The scheduler calls this at context-in only when
    /// `DREAMVM_GC_LEAK_POISON` is enabled.
    #[cfg(feature = "unsafe-arena")]
    pub fn record_region_ranges(&self, owner_id: u64) {
        let mut ranges = self.regions.young.slab_ranges();
        ranges.extend(self.regions.old.slab_ranges());
        dreamvm_term::record_owner_ranges(owner_id, &ranges);
    }

    /// Find the first old-generation pointer owned by another process or an
    /// already-freed region.
    ///
    /// Returns `(owner, freed, address)`. This diagnostic can find an omitted
    /// root whose interior pointer was not rewritten during collection.
    #[cfg(feature = "unsafe-arena")]
    pub fn scan_old_for_foreign(&self, self_id: u64) -> Option<(u64, bool, usize)> {
        crate::collector::scan_region_for_foreign(&self.regions.old, self_id)
    }

    /// Allocate a term in the young generation.
    ///
    /// The term is pushed onto the young-generation `Vec`. If the young
    /// generation has reached its limit, the caller is expected to run
    /// `gc_minor` before the next allocation (the scheduler handles this
    /// decision; `ProcessHeap` does not auto-collect).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn alloc(&mut self, term: Term) {
        // The snapshot model's allocation unit is a whole value, so the payload
        // it brings is charged here. The walk costs what this collector already
        // pays per term in `heap_word_size`, and short-circuits on leaves. The
        // arena build charges per box at its own allocation point instead.
        self.credit_binary_overhead(binary_overhead_words(&term));
        self.young.push(term);
    }

    /// Whether the young generation has reached its current size limit.
    ///
    /// The scheduler consults this to decide when to trigger a minor GC.
    pub fn young_full(&self) -> bool {
        // The arena collector counts physical BEAM words in its young region.
        // The snapshot collector counts stored values for its compatibility
        // model; collection statistics still report those values' word sizes.
        #[cfg(feature = "unsafe-arena")]
        {
            self.regions.young.word_len() > self.young_limit
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                self.young.len() > self.young_limit
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                self.region_set.young_word_len() > self.young_limit
            }
        }
    }

    /// Credit newly owned off-heap binary payload to the young virtual heap.
    ///
    /// `words` is the payload's retained size in BEAM words, matching OTP's
    /// `orig_size / sizeof(Eterm)`. Call this when a process takes ownership of
    /// a *newly allocated* refc payload, not when an existing payload's handle
    /// is cloned: OTP charges the allocation once, and a refcount bump adds no
    /// new bytes to reclaim.
    ///
    /// This is the snapshot model's crediting point, reached from
    /// [`alloc`][Self::alloc]. The arena build charges per box at its own
    /// allocation point (`boxed_alloc` -> the young `Region`'s ledger) and
    /// reads the region back through [`bin_vheap`][Self::bin_vheap].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn credit_binary_overhead(&mut self, words: usize) {
        self.binary_vheap_policy = self.binary_vheap_policy.with_young_credit(words);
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
    /// The authority differs by collector, because the two models charge the
    /// payload at different allocation points. The snapshot model charges whole
    /// values in [`alloc`][Self::alloc] and accumulates into the field; the
    /// arena charges per box into the young `Region`'s ledger, where a
    /// collection's promotions and drops already move the figure for free. Both
    /// agree immediately after a collection, which the arena paths assert.
    pub fn bin_vheap(&self) -> usize {
        #[cfg(feature = "unsafe-arena")]
        {
            self.regions.young.boxed_binary_words()
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            self.binary_vheap_policy.bin_vheap
        }
    }

    /// Young binary virtual-heap limit, in words (`bin_vheap_block_size`).
    pub fn bin_vheap_size(&self) -> usize {
        self.binary_vheap_policy.bin_vheap_sz
    }

    /// Promoted off-heap binary payload, in words (`bin_old_vheap_size`).
    ///
    /// See [`bin_vheap`][Self::bin_vheap] for why the arena reads its old
    /// `Region`'s ledger rather than the field.
    pub fn bin_old_vheap(&self) -> usize {
        #[cfg(feature = "unsafe-arena")]
        {
            self.regions.old.boxed_binary_words()
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            self.binary_vheap_policy.bin_old_vheap
        }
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

    /// Apply the binary-vheap transition after a minor collection.
    ///
    /// Every surviving young BinRef becomes old, so the young usage resets and
    /// promoted usage accumulates. The young limit follows the ratio policy.
    /// OTP deliberately leaves `bin_old_vheap_sz` unchanged between full
    /// sweeps.
    ///
    /// OTP 29.0.5 source: `erts/emulator/beam/erl_gc.c`,
    /// `minor_collection` and `sweep_off_heap`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn binary_vheaps_after_minor(&mut self, promoted: usize) {
        self.binary_vheap_policy = self.binary_vheap_policy.after_minor(0, promoted);
    }

    /// Apply the binary-vheap transition after a full sweep.
    ///
    /// `young_before` is the process's young off-heap overhead before sweeping.
    /// OTP uses that value to resize the old limit, then resets old usage and
    /// sizes the young limit from the surviving BinRefs. Keeping these inputs
    /// distinct is observable through `garbage_collection_info`.
    ///
    /// OTP 29.0.5 source: `erts/emulator/beam/erl_gc.c`,
    /// `major_collection` around the `do_next_vheap_size` calls, and
    /// `sweep_off_heap`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn binary_vheaps_after_full_sweep(&mut self, young_before: usize, surviving_young: usize) {
        self.binary_vheap_policy = self
            .binary_vheap_policy
            .after_full_sweep(young_before, surviving_young);
    }

    /// Whether the old generation has reached its current size limit.
    ///
    /// When true, the next collection should be a major GC regardless of
    /// the minor-GC counter.
    ///
    /// `old_limit == 0` means the old heap is unallocated (OTP's `OLD_HEAP ==
    /// NULL` at spawn, before any tenuring); an unallocated old gen is never
    /// "full" -- the first minor GC allocates and sizes it. Without this guard
    /// a fresh heap (`old_limit == 0`, `old` empty) would read `0 >= 0` as full
    /// and wrongly escalate the very first collection to a major.
    pub fn old_full(&self) -> bool {
        if self.old_limit == 0 {
            return false;
        }
        #[cfg(feature = "unsafe-arena")]
        {
            self.regions.old.word_len() >= self.old_limit
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                self.old.len() >= self.old_limit
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                self.region_set.old_word_len() >= self.old_limit
            }
        }
    }

    /// Whether the next [`gc_minor_roots`](Self::gc_minor_roots) would run a
    /// full sweep instead of a minor pass.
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
    /// The arena collector returns physical BEAM heap words. The safe snapshot
    /// model returns stored top-level values because it has no physical region.
    pub fn young_len(&self) -> usize {
        #[cfg(feature = "unsafe-arena")]
        {
            self.regions.young.word_len()
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                self.young.len()
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                self.region_set.young_word_len()
            }
        }
    }

    /// Current old-generation occupancy; see [`young_len`](Self::young_len).
    pub fn old_len(&self) -> usize {
        #[cfg(feature = "unsafe-arena")]
        {
            self.regions.old.word_len()
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                self.old.len()
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                self.region_set.old_word_len()
            }
        }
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

    /// Collect the snapshot young generation and promote surviving values.
    ///
    /// This convenience entry point is for the safe snapshot model and focused
    /// tests. Each root occurrence retains at most one structurally equal
    /// snapshot entry. Runtime integration uses
    /// [`gc_minor_roots`](Self::gc_minor_roots), which rewrites the arena
    /// collector's actual pointers.
    ///
    /// The optional hook runs before each dead term is dropped. Collection
    /// escalates to a major sweep when old space is full or the configured minor
    /// count has been reached.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn gc_minor(&mut self, roots: &[Term], hook: Option<&dyn ResourceDropHook>) -> GcStats {
        #[cfg(feature = "test-observability")]
        crate::observability::record_request(
            crate::observability::GcRequestKind::Minor,
            roots.len(),
        );
        // Adapt the value-slice convenience API to the borrowed-slot core.
        // Used by the standalone heap tests and benches, which build roots as
        // owned `Vec<Term>` / array literals. The live VM path uses
        // [`gc_minor_roots`] with `&mut Term` slots and no value snapshot.
        let refs: Vec<&Term> = roots.iter().collect();
        self.gc_minor_refs(&refs, hook)
    }

    /// Minor GC from the complete `&mut`-slot [`Rootset`].
    ///
    /// This is the live-VM entry point: roots are reached as
    /// in-place-rewritable slots, not cloned into a value snapshot. The
    /// snapshot collector reads them through `roots.iter()`; the arena
    /// collector rewrites them through `roots.slots_mut()`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn gc_minor_roots(
        &mut self,
        roots: &mut Rootset<'_>,
        hook: Option<&dyn ResourceDropHook>,
    ) -> GcStats {
        #[cfg(feature = "test-observability")]
        crate::observability::record_request(
            crate::observability::GcRequestKind::Minor,
            roots.len(),
        );
        #[cfg(feature = "unsafe-arena")]
        {
            self.gc_minor_arena(roots, hook)
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            let refs: Vec<&Term> = roots.iter().collect();
            self.gc_minor_refs(&refs, hook)
        }
    }

    /// Minor Cheney collection over the process's young region. Survivors move
    /// to old space, root slots and interior pointers are rewritten, and dead
    /// boxed resources pass through the drop hook before from-space is reclaimed.
    #[cfg(feature = "unsafe-arena")]
    fn gc_minor_arena(
        &mut self,
        roots: &mut Rootset<'_>,
        hook: Option<&dyn ResourceDropHook>,
    ) -> GcStats {
        use dreamvm_term::arena_kernel::Region;

        let start = Instant::now();

        // Escalate to major on counter saturation, old-gen pressure, or a full
        // promoted binary virtual heap -- the EXACT trigger the snapshot model
        // used, so `process_info` stays lockstep (the sizes/triggers are
        // unchanged; only the mechanism moves to a Cheney scan). Shared with
        // `minor_escalates_to_major` so a caller that must name the collection
        // kind before it starts (the scheduler's `gc_*_start` trace tag) cannot
        // disagree with what actually runs.
        if self.minor_escalates_to_major() {
            #[cfg(feature = "test-observability")]
            crate::observability::record_minor_escalation();
            let mut stats = self.gc_major_arena(roots, hook);
            stats.elapsed = start.elapsed();
            return stats;
        }

        let regions = self.regions.as_mut();
        let young_before = regions.young.word_len();
        let old_before = regions.old.word_len();

        // Young from-space -> old to-space. Only the young region's cells are
        // from-space; cells already in old stay put (scanned in place for
        // interior young pointers). `young_region` (shared) and `old_region`
        // (&mut) are distinct fields, so the borrows do not conflict.
        let from_regions: [&Region; 1] = [&regions.young];
        let scan_words = crate::collector::cheney_collect_regions(
            roots.slots_mut().map(|s| &mut **s),
            &from_regions,
            &mut regions.old,
        );

        // Before reclaiming from-space, optionally assert no root's closure
        // still points into the young region the scan just relocated out of
        // (DREAMVM_GC_VERIFY-gated; the inets_probe dangling-pointer tripwire).
        crate::collector::verify_no_dangling_young(roots.iter(), &regions.young);
        // Stronger check: scan the ENTIRE old (to-space) region for any cell whose
        // head/tail still points into the freed young region. This catches a cell
        // reachable at runtime from a root the rootset MISSED. If the trace
        // never visited it, its interior young pointer was never rewritten, so
        // the root-walk above cannot see it.
        crate::collector::verify_region_has_no_young_pointers(&regions.old, &regions.young);

        // Dead young cells' boxed heads reach the drop hook strictly after
        // the scan). Then discard from-space wholesale.
        crate::collector::reclaim_dead(&regions.young, hook);
        let mut live_boxes: HashSet<usize> = scan_words.live_box_addrs.into_iter().collect();
        let boxed = regions
            .young
            .relocate_live_boxes_to(&mut live_boxes, &mut regions.old);
        let old_after = regions.old.word_len();
        let survivors = old_after.saturating_sub(old_before);
        let young_kept = scan_words.forwarded_words[0].saturating_add(boxed.kept);
        let young_dropped = young_before.saturating_sub(young_kept);
        debug_assert_eq!(young_kept, survivors);
        debug_assert_eq!(scan_words.forwarded_words[1], 0);
        debug_assert_eq!(
            young_dropped,
            boxed.dropped.saturating_add(
                regions
                    .young
                    .len()
                    .saturating_mul(2)
                    .saturating_sub(scan_words.forwarded_words[0])
            )
        );

        // Every survivor of a minor tenures into old here, so this minor's
        // binary payload leaves the young virtual heap entirely and joins the
        // promoted one -- the same accounting the snapshot path does over its
        // survivor terms. The box records carry the figure with them, so no
        // term re-walk is needed.
        let promoted_total = self
            .binary_vheap_policy
            .bin_old_vheap
            .saturating_add(boxed.kept_binary);

        // Reset the young region to a fresh, empty value (bulk-discard
        // from-space). The installed arena points at the move-stable field in
        // the boxed pair, so replacing the field's value does not invalidate or
        // require re-installing that pointer.
        let dead = std::mem::replace(&mut regions.young, Region::new());
        dead.bulk_reclaim();

        // Shared OTP-faithful sizing (see `size_limits_after_minor`): young to
        // the survivors, old fixed between fullsweeps. `survivors` is the arena
        // analogue of the snapshot path's `kept`; `young_before` is the young
        // occupancy pre-GC (OTP's `size_before`), the first-tenure old sizing.
        size_limits_after_minor(
            young_before,
            &mut self.young_limit,
            &mut self.old_limit,
            survivors,
            old_before,
            old_after,
            INITIAL_HEAP_SIZE,
        );
        self.binary_vheaps_after_minor(promoted_total);
        debug_assert_eq!(
            self.binary_vheap_policy.bin_vheap,
            self.regions.young.boxed_binary_words(),
            "the fresh young region and the young virtual heap must agree"
        );
        debug_assert_eq!(
            self.binary_vheap_policy.bin_old_vheap,
            self.regions.old.boxed_binary_words(),
            "the promoted box records and the old virtual heap must agree"
        );
        self.minor_gc_count = self.minor_gc_count.saturating_add(1);

        let stats = GcStats {
            young_kept,
            young_dropped,
            old_kept: 0,
            old_dropped: 0,
            elapsed: start.elapsed(),
        };
        #[cfg(feature = "test-observability")]
        crate::observability::record_completed_pass(
            crate::observability::GcPassKind::Minor,
            &stats,
        );
        stats
    }

    /// Minor-GC core over borrowed root references.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn gc_minor_refs(&mut self, roots: &[&Term], hook: Option<&dyn ResourceDropHook>) -> GcStats {
        let start = Instant::now();

        if self.minor_escalates_to_major() {
            // Escalate to major GC, on the shared predicate the scheduler also
            // reads to pick the `gc_*_start` trace tag before the sweep begins.
            #[cfg(feature = "test-observability")]
            crate::observability::record_minor_escalation();
            let mut stats = self.gc_major_refs(roots, hook);
            stats.elapsed = start.elapsed();
            return stats;
        }

        let young_before = self.young.len();
        let old_before = self.old.len();
        let drained: Vec<Term> = self.young.drain(..).collect();
        let mut kept = 0usize;
        let mut dropped = 0usize;
        let mut kept_words = 0usize;
        let mut dropped_words = 0usize;

        // The snapshot model has value-owned terms rather than arena pointers,
        // so it represents allocation identity by occurrence: one root claims
        // one equal candidate. A set is not enough here. It would let one root
        // retain every separately allocated `=:=` candidate, delaying resource
        // cleanup and inflating the snapshot heap. The count map keeps average
        // O(1) lookup while consuming each root occurrence at most once.
        let mut live = root_occurrences(roots);

        // Every survivor of a minor tenures straight to old here, so this
        // minor's binary payload leaves the young virtual heap entirely and
        // joins the promoted one. Dropped terms release their payload with the
        // term, which is the reclamation this whole budget exists to force.
        let mut promoted_binary_words = 0usize;

        for term in drained {
            if claim_root_occurrence(&mut live, &term) {
                kept_words = kept_words.saturating_add(term.heap_word_size() as usize);
                promoted_binary_words =
                    promoted_binary_words.saturating_add(binary_overhead_words(&term));
                self.old.push(term);
                kept += 1;
            } else {
                dropped_words = dropped_words.saturating_add(term.heap_word_size() as usize);
                if let Some(h) = hook {
                    h.on_term_dropped(&term);
                }
                dropped += 1;
                // `term` drops here.
            }
        }

        // `self.old` only grows across minors, so accumulating is exact and
        // costs one pass over the survivors rather than a rescan of old space.
        let promoted_total = self
            .binary_vheap_policy
            .bin_old_vheap
            .saturating_add(promoted_binary_words);
        self.binary_vheaps_after_minor(promoted_total);

        size_limits_after_minor(
            young_before,
            &mut self.young_limit,
            &mut self.old_limit,
            kept,
            old_before,
            self.old.len(),
            INITIAL_HEAP_SIZE,
        );

        self.minor_gc_count = self.minor_gc_count.saturating_add(1);

        debug_assert_eq!(kept + dropped, young_before);

        let stats = GcStats {
            young_kept: kept_words,
            young_dropped: dropped_words,
            old_kept: 0,
            old_dropped: 0,
            elapsed: start.elapsed(),
        };
        #[cfg(feature = "test-observability")]
        crate::observability::record_completed_pass(
            crate::observability::GcPassKind::Minor,
            &stats,
        );
        stats
    }

    /// Collect both snapshot generations into one fresh young generation.
    ///
    /// As with [`gc_minor`](Self::gc_minor), each root occurrence retains at
    /// most one equal snapshot entry. Dead terms pass through the optional drop
    /// hook. The old generation is discarded and the minor counter resets.
    /// Runtime integration should use [`gc_major_roots`](Self::gc_major_roots).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn gc_major(&mut self, roots: &[Term], hook: Option<&dyn ResourceDropHook>) -> GcStats {
        #[cfg(feature = "test-observability")]
        crate::observability::record_request(
            crate::observability::GcRequestKind::Major,
            roots.len(),
        );
        let refs: Vec<&Term> = roots.iter().collect();
        let start = Instant::now();
        let mut stats = self.gc_major_refs(&refs, hook);
        stats.elapsed = start.elapsed();
        stats
    }

    /// Major GC from the complete mutable-slot [`Rootset`]. See
    /// [`gc_minor_roots`][ProcessHeap::gc_minor_roots] for the slot rationale.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn gc_major_roots(
        &mut self,
        roots: &mut Rootset<'_>,
        hook: Option<&dyn ResourceDropHook>,
    ) -> GcStats {
        #[cfg(feature = "test-observability")]
        crate::observability::record_request(
            crate::observability::GcRequestKind::Major,
            roots.len(),
        );
        #[cfg(feature = "unsafe-arena")]
        {
            let start = Instant::now();
            let mut stats = self.gc_major_arena(roots, hook);
            stats.elapsed = start.elapsed();
            stats
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            let refs: Vec<&Term> = roots.iter().collect();
            let start = Instant::now();
            let mut stats = self.gc_major_refs(&refs, hook);
            stats.elapsed = start.elapsed();
            stats
        }
    }

    /// Major Cheney collection. Young and old become from-space, and all
    /// survivors move to one fresh young region. Old space is discarded and
    /// `adjust_after_fullsweep` sizes the resulting heap.
    #[cfg(feature = "unsafe-arena")]
    fn gc_major_arena(
        &mut self,
        roots: &mut Rootset<'_>,
        hook: Option<&dyn ResourceDropHook>,
    ) -> GcStats {
        use dreamvm_term::arena_kernel::Region;

        let binary_young_before = self.bin_vheap();
        let regions = self.regions.as_mut();
        let young_before = regions.young.word_len();
        let old_before = regions.old.word_len();

        // Everything reachable moves into a fresh old region; BOTH young and old
        // are from-space, so all live cons are relocated (off-heap `Box`-RAII
        // literals stay put). `to_space` is a fresh local region, distinct from
        // both from-space fields.
        let mut to_space = Region::new();
        let from_regions: [&Region; 2] = [&regions.young, &regions.old];
        let scan_words = crate::collector::cheney_collect_regions(
            roots.slots_mut().map(|s| &mut **s),
            &from_regions,
            &mut to_space,
        );

        // Forwarding marks remain in each source region until reclamation, so
        // they retain exact source-generation provenance even though all
        // survivors now share one to-space region.
        let [young_cons_kept, old_cons_kept] = scan_words.forwarded_words;

        // Optionally assert no root closure points into either freed
        // from-space (young or the pre-swap old) after the major scan.
        crate::collector::verify_no_dangling_young(roots.iter(), &regions.young);
        crate::collector::verify_no_dangling_young(roots.iter(), &regions.old);

        // Dead cells in both from-spaces fire the drop hook after the scan.
        crate::collector::reclaim_dead(&regions.young, hook);
        crate::collector::reclaim_dead(&regions.old, hook);
        let mut live_boxes: HashSet<usize> = scan_words.live_box_addrs.into_iter().collect();
        // Young is the newer allocation generation. Claim its records first so
        // an allocator-reused address cannot resurrect an older dead record in
        // old space.
        let young_boxes = regions
            .young
            .relocate_live_boxes_to(&mut live_boxes, &mut to_space);
        let old_boxes = regions
            .old
            .relocate_live_boxes_to(&mut live_boxes, &mut to_space);
        let young_kept = young_cons_kept.saturating_add(young_boxes.kept);
        let old_kept = old_cons_kept.saturating_add(old_boxes.kept);
        let young_dropped = young_before.saturating_sub(young_kept);
        let old_dropped = old_before.saturating_sub(old_kept);
        // A major discards the old generation, so every survivor -- promoted or
        // not -- lands back in young space and the promoted virtual heap resets
        // to zero with it. Same accounting as the snapshot major path.
        let surviving_binary = young_boxes
            .kept_binary
            .saturating_add(old_boxes.kept_binary);

        // DISCARD the old heap, OTP `major_collection` (erl_gc.c:1819): the
        // compacted survivors become the new YOUNG region and the old region is
        // freed outright. The guarded thread-local pointer addresses the young
        // field itself, so it now observes the survivor region without a manual
        // re-install. Cons allocation therefore bumps above the mature
        // survivors, matching OTP's post-fullsweep single-heap shape.
        let dead_old = std::mem::replace(&mut regions.old, Region::new());
        let dead_young = std::mem::replace(&mut regions.young, to_space);
        dead_old.bulk_reclaim();
        dead_young.bulk_reclaim();

        // Old heap freed (`OLD_HEAP == NULL`): `old_heap_block_size == 0`. Size the
        // young (new) heap to the survivors -- shared with the snapshot major path.
        self.old_limit = 0;
        self.young_limit = adjust_after_fullsweep(
            self.young_limit,
            self.regions.young.word_len(),
            INITIAL_HEAP_SIZE,
        );
        self.binary_vheaps_after_full_sweep(binary_young_before, surviving_binary);
        debug_assert_eq!(
            self.binary_vheap_policy.bin_vheap,
            self.regions.young.boxed_binary_words(),
            "post-fullsweep survivors and the young virtual heap must agree"
        );
        debug_assert_eq!(
            self.binary_vheap_policy.bin_old_vheap,
            self.regions.old.boxed_binary_words(),
            "the discarded old region must leave no promoted payload charged"
        );
        self.minor_gc_count = 0;

        let stats = GcStats {
            young_kept,
            young_dropped,
            old_kept,
            old_dropped,
            elapsed: std::time::Duration::ZERO,
        };
        #[cfg(feature = "test-observability")]
        crate::observability::record_completed_pass(
            crate::observability::GcPassKind::MajorFullSweep,
            &stats,
        );
        stats
    }

    /// Inner major-GC logic (no timing), over borrowed root references.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn gc_major_refs(&mut self, roots: &[&Term], hook: Option<&dyn ResourceDropHook>) -> GcStats {
        let binary_young_before = self.bin_vheap();
        let young_before = self.young.len();
        let old_before = self.old.len();

        // Drain both generations into candidates.
        let mut candidates: Vec<Term> = Vec::with_capacity(young_before + old_before);
        candidates.append(&mut self.young);
        candidates.append(&mut self.old);

        let mut new_young: Vec<Term> = Vec::with_capacity(candidates.len().max(INITIAL_HEAP_SIZE));
        let mut young_kept = 0usize;
        let mut young_dropped = 0usize;
        let mut old_kept = 0usize;
        let mut old_dropped = 0usize;

        // Preserve root multiplicity for the safe snapshot model. See the
        // minor path: one occurrence claims one equal candidate.
        let mut live = root_occurrences(roots);

        // A major discards the old generation, so every survivor lands back in
        // young space and the promoted virtual heap resets to zero with it.
        let mut surviving_binary_words = 0usize;

        for (i, term) in candidates.into_iter().enumerate() {
            let was_young = i < young_before;
            let words = term.heap_word_size() as usize;
            if claim_root_occurrence(&mut live, &term) {
                surviving_binary_words =
                    surviving_binary_words.saturating_add(binary_overhead_words(&term));
                new_young.push(term);
                if was_young {
                    young_kept = young_kept.saturating_add(words);
                } else {
                    old_kept = old_kept.saturating_add(words);
                }
            } else {
                if let Some(h) = hook {
                    h.on_term_dropped(&term);
                }
                if was_young {
                    young_dropped = young_dropped.saturating_add(words);
                } else {
                    old_dropped = old_dropped.saturating_add(words);
                }
                // `term` drops here.
            }
        }

        self.binary_vheaps_after_full_sweep(binary_young_before, surviving_binary_words);

        // DISCARD the old heap, OTP `major_collection` (erl_gc.c:1819): all
        // survivors -- young and old alike -- land in a single fresh young heap;
        // the old generation is freed outright. `candidates.append(&mut self.old)`
        // above already emptied `self.old`; keep it empty and drop `old_limit` to
        // 0 so `process_info(garbage_collection_info)` reports
        // `old_heap_block_size == 0` / `old_heap_size == 0` like C BEAM after any
        // fullsweep (`OLD_HEAP = OLD_HTOP = OLD_HEND = NULL`, erl_gc.c:2020-2025).
        self.young = new_young;
        self.old_limit = 0;

        // Size the young (new) heap to the post-sweep survivors, mirroring OTP's
        // `adjust_after_fullsweep` (erl_gc.c:2031-2066). `young_limit` is DREAM's
        // analogue of the post-fullsweep `HEAP_SIZE`; `young.len()` is the analogue
        // of `need_after`. The grow and shrink branches are mutually exclusive
        // (occupancy is either at/over the limit, or well under it, never both).
        self.young_limit =
            adjust_after_fullsweep(self.young_limit, self.young.len(), INITIAL_HEAP_SIZE);

        // Reset minor GC counter.
        self.minor_gc_count = 0;

        let stats = GcStats {
            young_kept,
            young_dropped,
            old_kept,
            old_dropped,
            elapsed: std::time::Duration::ZERO,
        };
        #[cfg(feature = "test-observability")]
        crate::observability::record_completed_pass(
            crate::observability::GcPassKind::MajorFullSweep,
            &stats,
        );
        stats
    }

    /// Hibernate: run a full GC and collapse the heap to the minimal footprint.
    ///
    /// Matches `erlang:hibernate/3` semantics: both generations are fully
    /// collected (the same liveness check and drop-hook pipeline as a major
    /// GC), then the heap is shrunk to the minimum.
    ///
    /// Post-hibernate state: old generation is discarded (`old_limit == 0`,
    /// empty); the young generation contains only the surviving root terms;
    /// `young_limit` is at the `INITIAL_HEAP_SIZE` floor (minimum heap
    /// footprint). This mirrors OTP's `garbage_collect_hibernate`, which frees
    /// the old heap in `full_sweep_heaps` and compacts everything into one
    /// young heap.
    ///
    /// Routing through the major-collection path (rather than cloning roots
    /// directly) ensures the drop hook visits every dead term. A blind copy
    /// would bypass [`ResourceDropHook::on_term_dropped`] for terms not in
    /// `roots`, silently leaking the OS handle behind explicit-close resources
    /// such as file descriptors and sockets.
    ///
    /// # Parameters
    ///
    /// Same as [`gc_minor`][ProcessHeap::gc_minor] and
    /// [`gc_major`][ProcessHeap::gc_major].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn hibernate(&mut self, roots: &[Term], hook: Option<&dyn ResourceDropHook>) -> GcStats {
        #[cfg(feature = "test-observability")]
        crate::observability::record_request(
            crate::observability::GcRequestKind::Hibernate,
            roots.len(),
        );
        let start = Instant::now();
        let refs: Vec<&Term> = roots.iter().collect();
        let mut stats = self.gc_major_refs(&refs, hook);
        // Fullsweep already discarded the old heap (survivors in young, old empty,
        // `old_limit == 0`). Hibernate compacts to the minimal footprint: shrink
        // the young limit to the INITIAL_HEAP_SIZE floor. OTP
        // `garbage_collect_hibernate` (erl_gc.c) frees the old heap in
        // `full_sweep_heaps` and reallocs the young heap to an exact minimal size.
        self.young_limit = INITIAL_HEAP_SIZE.max(self.young.len() + 1);
        // `gc_major_refs` leaves `elapsed` zero for its callers to fill, the
        // same contract `gc_major_roots` uses. The compaction above is part of
        // the hibernating collection, so it is inside the measured span.
        stats.elapsed = start.elapsed();
        stats
    }

    /// Hibernate from the complete mutable-slot [`Rootset`]. See
    /// [`gc_minor_roots`][ProcessHeap::gc_minor_roots] for the slot rationale.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn hibernate_roots(
        &mut self,
        roots: &mut Rootset<'_>,
        hook: Option<&dyn ResourceDropHook>,
    ) -> GcStats {
        #[cfg(feature = "test-observability")]
        crate::observability::record_request(
            crate::observability::GcRequestKind::Hibernate,
            roots.len(),
        );
        // The fullsweep discarded the old heap (survivors in young, `old_limit ==
        // 0`); hibernate compacts to the minimal footprint by shrinking the young
        // limit to the INITIAL_HEAP_SIZE floor. See [`hibernate`].
        #[cfg(feature = "unsafe-arena")]
        {
            let start = Instant::now();
            let mut stats = self.gc_major_arena(roots, hook);
            self.young_limit = INITIAL_HEAP_SIZE.max(self.regions.young.word_len() + 1);
            stats.elapsed = start.elapsed();
            stats
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            let start = Instant::now();
            let refs: Vec<&Term> = roots.iter().collect();
            let mut stats = self.gc_major_refs(&refs, hook);
            self.young_limit = INITIAL_HEAP_SIZE.max(self.young.len() + 1);
            stats.elapsed = start.elapsed();
            stats
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Default for ProcessHeap {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Count structurally equal root occurrences for the safe snapshot model.
///
/// Safe-mode `Term` values own their storage and clone into independent
/// storage. The snapshot heap cannot use arena addresses, but it can preserve
/// the same cardinality: each owned root accounts for one live candidate.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn root_occurrences<'a>(roots: &[&'a Term]) -> HashMap<&'a Term, usize> {
    let mut occurrences = HashMap::with_capacity(roots.len());
    for &root in roots {
        *occurrences.entry(root).or_insert(0) += 1;
    }
    occurrences
}

/// Consume one root occurrence structurally equal to `candidate`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn claim_root_occurrence(occurrences: &mut HashMap<&Term, usize>, candidate: &Term) -> bool {
    let Some(count) = occurrences.get_mut(candidate) else {
        return false;
    };
    if *count == 0 {
        return false;
    }
    *count -= 1;
    true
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

/// Resize the young and old generation limits after a minor collection, sharing
/// the OTP sizing policy across the snapshot (`gc_minor_refs`) and arena
/// (`gc_minor_arena`) collectors.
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
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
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

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use dreamvm_term::ReprView;

    use super::*;

    fn int(n: i64) -> Term {
        Term::from(n)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn region_set_hibernate_keeps_the_logical_floor_and_one_spare_word() {
        assert_eq!(hibernate_region_set_young_limit(0), INITIAL_HEAP_SIZE);
        assert_eq!(hibernate_region_set_young_limit(232), INITIAL_HEAP_SIZE);
        assert_eq!(hibernate_region_set_young_limit(400), 401);
    }

    #[cfg(feature = "unsafe-arena")]
    #[allow(unsafe_code)]
    fn install_for_test(heap: &mut ProcessHeap) -> crate::ProcessArenaGuard {
        // SAFETY: each caller keeps `heap` alive until it drops the returned
        // guard and keeps every arena term inside that test's explicit roots.
        unsafe { heap.install_arena() }
    }

    // ------------------------------------------------------------------
    // Allocation
    // ------------------------------------------------------------------

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn alloc_populates_young_gen() {
        let mut heap = ProcessHeap::new();
        assert_eq!(heap.young_len(), 0);
        heap.alloc(int(1));
        heap.alloc(int(2));
        assert_eq!(heap.young_len(), 2);
        assert_eq!(heap.old_len(), 0);
    }

    #[test]
    fn new_heap_has_beam_default_capacity() {
        let heap = ProcessHeap::new();
        assert_eq!(heap.young_limit, INITIAL_HEAP_SIZE);
    }

    #[test]
    fn with_capacity_sets_custom_young_limit_and_empty_old_limit() {
        let heap = ProcessHeap::with_capacity(512);
        assert_eq!(
            heap.young_limit, 512,
            "custom capacity is the initial young GC trigger limit"
        );
        assert_eq!(
            heap.old_limit, 0,
            "old generation stays unallocated at spawn"
        );
        assert_eq!(heap.young_len(), 0, "fresh heap starts with no young terms");
        assert_eq!(heap.old_len(), 0, "fresh heap starts with no old terms");
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn young_backing_store_grows_on_demand() {
        // An idle process allocates nothing, so its young backing `Vec` must
        // hold zero capacity -- not the eager 233 slots (~13 kB) that the
        // GC trigger limit would imply. The limit is the GC threshold, NOT a
        // preallocation.
        let mut heap = ProcessHeap::new();
        assert_eq!(
            heap.young.capacity(),
            0,
            "fresh young backing store must start empty (grow-on-demand)"
        );
        assert_eq!(
            heap.young_limit, INITIAL_HEAP_SIZE,
            "GC trigger limit stays at the BEAM default regardless of backing capacity"
        );
        // The old generation likewise starts empty.
        assert_eq!(heap.old.capacity(), 0, "old backing store starts empty");

        // Allocating grows the backing store but never moves the GC limit:
        // the trigger still fires at INITIAL_HEAP_SIZE occupancy.
        for n in 0..INITIAL_HEAP_SIZE as i64 {
            heap.alloc(int(n));
        }
        assert!(
            heap.young.capacity() >= INITIAL_HEAP_SIZE,
            "backing store grew to hold the allocated terms"
        );
        assert_eq!(
            heap.young_limit, INITIAL_HEAP_SIZE,
            "young_limit (process_info heap_size) is unchanged by backing growth"
        );
        assert!(
            !heap.young_full(),
            "an exact fit does not require collection"
        );
        heap.alloc(int(INITIAL_HEAP_SIZE as i64));
        assert!(
            heap.young_full(),
            "one value past the limit requires collection"
        );
    }

    // ------------------------------------------------------------------
    // Minor GC: survivor promotion
    // ------------------------------------------------------------------

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_minor_promotes_surviving_terms_to_old() {
        let mut heap = ProcessHeap::new();
        let ten = Term::cons(int(10), Term::nil());
        let twenty = Term::cons(int(20), Term::nil());
        let thirty = Term::cons(int(30), Term::nil());
        heap.alloc(ten.clone());
        heap.alloc(twenty);
        heap.alloc(thirty.clone());

        // Only 10 and 30 are roots.
        let roots = vec![ten, thirty];
        let stats = heap.gc_minor(&roots, None);

        assert_eq!(stats.young_kept, 4, "two cons cells promoted");
        assert_eq!(stats.young_dropped, 2, "one cons cell freed");
        assert_eq!(heap.young_len(), 0, "young gen cleared");
        assert_eq!(heap.old_len(), 2, "survivors now in old");
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_minor_empty_roots_frees_everything() {
        let mut heap = ProcessHeap::new();
        heap.alloc(Term::cons(int(1), Term::nil()));
        heap.alloc(Term::cons(int(2), Term::nil()));
        heap.alloc(Term::cons(int(3), Term::nil()));

        let stats = heap.gc_minor(&[], None);

        assert_eq!(stats.young_kept, 0);
        assert_eq!(stats.young_dropped, 6);
        assert_eq!(heap.young_len(), 0);
        assert_eq!(heap.old_len(), 0);
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_minor_all_roots_survive() {
        let mut heap = ProcessHeap::new();
        let one = Term::cons(int(1), Term::nil());
        let two = Term::cons(int(2), Term::nil());
        heap.alloc(one.clone());
        heap.alloc(two.clone());

        let roots = vec![one, two];
        let stats = heap.gc_minor(&roots, None);

        assert_eq!(stats.young_kept, 4);
        assert_eq!(stats.young_dropped, 0);
        assert_eq!(heap.old_len(), 2);
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))]
    fn snapshot_stats_count_heap_words_across_term_shapes() {
        let live = Term::cons(
            Term::tuple(vec![int(1), int(2)]),
            Term::cons(Term::binary(vec![1, 2, 3]), Term::nil()),
        );
        let dead = Term::cons(
            Term::tuple(vec![int(3), int(4)]),
            Term::cons(Term::binary(vec![4, 5, 6]), Term::nil()),
        );

        let mut heap = ProcessHeap::new();
        heap.alloc(live.clone());
        heap.alloc(dead);

        let stats = heap.gc_minor(&[live], None);

        // Two cons cells (4 words), a two-element tuple (3), and a
        // three-byte heap binary (3).
        assert_eq!(stats.young_kept, 10);
        assert_eq!(stats.young_dropped, 10);
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_minor_survivors_are_valid_after_collection() {
        let mut heap = ProcessHeap::new();
        heap.alloc(int(42));
        heap.alloc(int(99));

        let roots = vec![int(42)];
        heap.gc_minor(&roots, None);

        // The surviving term must still be reachable from old-gen.
        assert!(heap.old.iter().any(|t| t == &int(42)));
        assert!(!heap.old.iter().any(|t| t == &int(99)));
    }

    // ------------------------------------------------------------------
    // Minor GC: oversized live set (the OTP `need` analogue)
    // ------------------------------------------------------------------

    /// A single slot allocates far more live terms than the young default (233),
    /// spanning several OTP heap-size table entries in one go. After the
    /// collection the heap MUST have grown to fit the whole live set -- not
    /// merely one table step. OTP sizes the post-GC heap to
    /// `next_heap_size(MAX(size_before, need), 0)` (`erl_gc.c:1462`,
    /// `adjust_after_fullsweep` `erl_gc.c:2042`), snapping to the smallest entry
    /// that holds the live set in one shot; a single-step grow would undershoot.
    ///
    /// Snapshot build: the live set lands in old (survivors), so `old_limit`
    /// must clear `old.len()`. The growth loop already snaps old; this guards
    /// the young limit gets the same one-snap-to-fit treatment.
    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; arena build has its own (see below)
    fn gc_minor_grows_to_fit_oversized_live_set() {
        let mut heap = ProcessHeap::new();
        assert_eq!(
            heap.young_limit(),
            INITIAL_HEAP_SIZE,
            "start at the default"
        );

        // 1000 distinct live terms in one slot -- ~4x the young default, a
        // jump of several table entries past 233 (-> 376 -> 610 -> 987 -> 1598).
        const LIVE: i64 = 1000;
        let roots: Vec<Term> = (0..LIVE).map(int).collect();
        for r in &roots {
            heap.alloc(r.clone());
        }
        // The young gen exceeded its limit before the GC -- the `need` analogue.
        assert!(heap.young_len() as i64 >= LIVE);

        let stats = heap.gc_minor(&roots, None);
        assert_eq!(
            stats.young_kept, 0,
            "small integers are immediate and occupy no heap words"
        );

        // The whole live set is now in old; the old limit must fit it in one
        // snap, not undershoot.
        assert_eq!(heap.old_len(), LIVE as usize);
        assert!(
            heap.old_limit() > LIVE as usize,
            "old_limit ({}) must fit the {LIVE}-term live set after GC",
            heap.old_limit()
        );
        // The young limit must also snap to fit a same-sized next burst, not
        // merely step once from 233 to 376 (which a single-step grow would do).
        assert!(
            heap.young_limit() > LIVE as usize,
            "young_limit ({}) must snap to fit the {LIVE}-term need, not step once",
            heap.young_limit()
        );
    }

    // ------------------------------------------------------------------
    // Minor GC: drop hook fires for dead terms
    // ------------------------------------------------------------------

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_minor_drop_hook_fires_for_dead_terms() {
        use std::sync::{Arc, Mutex};

        struct TrackingHook(Arc<Mutex<Vec<i64>>>);
        impl ResourceDropHook for TrackingHook {
            fn on_term_dropped(&self, term: &Term) {
                if let ReprView::Int(n) = term.view() {
                    self.0.lock().unwrap().push(n);
                }
            }
        }

        let dropped: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(Vec::new()));
        let hook = TrackingHook(Arc::clone(&dropped));

        let mut heap = ProcessHeap::new();
        heap.alloc(int(1));
        heap.alloc(int(2));
        heap.alloc(int(3));

        let roots = vec![int(2)];
        heap.gc_minor(&roots, Some(&hook));

        let mut recorded = dropped.lock().unwrap().clone();
        recorded.sort_unstable();
        assert_eq!(recorded, vec![1, 3], "hook fired for dead terms 1 and 3");
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_minor_drop_hook_does_not_fire_for_live_terms() {
        use std::sync::{Arc, Mutex};

        struct TrackingHook(Arc<Mutex<Vec<i64>>>);
        impl ResourceDropHook for TrackingHook {
            fn on_term_dropped(&self, term: &Term) {
                if let ReprView::Int(n) = term.view() {
                    self.0.lock().unwrap().push(n);
                }
            }
        }

        let dropped: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(Vec::new()));
        let hook = TrackingHook(Arc::clone(&dropped));

        let mut heap = ProcessHeap::new();
        heap.alloc(int(7));
        heap.alloc(int(8));

        let roots = vec![int(7), int(8)];
        heap.gc_minor(&roots, Some(&hook));

        let recorded = dropped.lock().unwrap().clone();
        assert!(recorded.is_empty(), "no hook call for live terms");
    }

    // ------------------------------------------------------------------
    // Major GC: collects old + young
    // ------------------------------------------------------------------

    // Differential (task #20): OTP DISCARDS the old heap on every fullsweep.
    // `major_collection` (erl_gc.c:1819 "Major collection. DISCARD the old heap")
    // sweeps ALL live data (young + old) into a fresh single young heap and frees
    // the old heap outright -- `OLD_HEAP = OLD_HTOP = OLD_HEND = NULL`
    // (erl_gc.c:2020-2025). So immediately after a major GC,
    // `process_info(P, garbage_collection_info)` reports `old_heap_block_size ==
    // 0` and `old_heap_size == 0` (verified against the mise-pinned OTP 29.0.5
    // host: build survivors, `garbage_collect(P, [{type,major}])`, then both read
    // 0).
    //
    // DREAM previously INVERTED this -- `gc_major_refs`/`gc_major_arena` compacted
    // survivors INTO the old generation and floored `old_limit` at
    // INITIAL_HEAP_SIZE, reporting `old_heap_size == survivors` /
    // `old_heap_block_size >= INITIAL_HEAP_SIZE` where OTP reports 0/0. The
    // fullsweep now matches OTP: survivors land in the young generation, the old
    // generation is discarded (`old_len == 0`, `old_limit == 0`).
    #[test]
    #[cfg(not(feature = "unsafe-arena"))]
    fn gc_major_one_root_retains_one_equal_allocation() {
        let root = Term::tuple1(int(42));
        let equal_but_separate = Term::tuple1(int(42));
        assert_eq!(root, equal_but_separate);

        let mut heap = ProcessHeap::new();
        heap.alloc(root.clone());
        heap.alloc(equal_but_separate);

        let stats = heap.gc_major(std::slice::from_ref(&root), None);

        assert_eq!(stats.young_kept, 2, "one tuple allocation survives");
        assert_eq!(
            stats.young_dropped, 2,
            "the equal but unrooted tuple is collected"
        );
        assert_eq!(heap.young_len(), 1, "one root retains one snapshot entry");
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))]
    fn gc_major_discards_old_heap_like_otp() {
        let mut heap = ProcessHeap::new();
        // Tenure two survivors into the old gen via a minor GC.
        heap.alloc(int(1));
        heap.alloc(int(2));
        heap.gc_minor(&[int(1), int(2)], None);
        assert_eq!(heap.old_len(), 2, "two snapshot values tenured to old");

        // Add young garbage, then a major keeping only term 1.
        heap.alloc(int(3));
        heap.alloc(int(4));
        heap.gc_major(&[int(1)], None);

        // OTP after a fullsweep: the old heap is freed entirely; the survivor
        // lives in the young generation.
        assert_eq!(
            heap.old_len(),
            0,
            "OTP discards the old heap on fullsweep (old_heap_size == 0)"
        );
        assert_eq!(
            heap.old_limit(),
            0,
            "OTP frees the old heap block on fullsweep (old_heap_block_size == 0)"
        );
        assert_eq!(
            heap.young_len(),
            1,
            "the survivor lands in the young generation, OTP's single post-sweep heap"
        );
    }

    // Arena-collector counterpart to `gc_major_discards_old_heap_like_otp`: the
    // Cheney `gc_major_arena` path must ALSO discard the old region on fullsweep
    // (survivors become the young region, `old_limit -> 0`), so the flip-ON build
    // reports the same `old_heap_block_size == 0` as C BEAM.
    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn gc_major_arena_discards_old_heap_like_otp() {
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        // Tenure two survivors into old via a minor GC.
        let mut a = Term::cons(int(1), Term::nil());
        let mut b = Term::cons(int(2), Term::nil());
        {
            let mut roots = Rootset::with_capacity(2);
            roots.push(&mut a);
            roots.push(&mut b);
            heap.gc_minor_roots(&mut roots, None);
        }
        assert_eq!(heap.old_len(), 4, "two two-word cons cells tenured to old");

        // Young garbage, then a major keeping only `a`.
        let _garbage = Term::cons(int(3), Term::nil());
        {
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut a);
            heap.gc_major_roots(&mut roots, None);
        }

        assert_eq!(
            heap.old_len(),
            0,
            "arena fullsweep discards the old region (old_heap_size == 0)"
        );
        assert_eq!(
            heap.old_limit(),
            0,
            "arena fullsweep frees the old block (old_heap_block_size == 0)"
        );
        assert_eq!(
            heap.young_len(),
            2,
            "the survivor becomes the young region, OTP's single post-sweep heap"
        );

        drop(arena);
        std::mem::forget(a);
        std::mem::forget(b);
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_major_stats_preserve_source_generation_provenance() {
        fn list(from: i64, cells: usize) -> Term {
            (0..cells).rev().fold(Term::nil(), |tail, n| {
                Term::cons(int(from + n as i64), tail)
            })
        }

        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        let mut old_live = list(10, 1);
        let mut old_dead = list(20, 3);
        {
            let mut roots = Rootset::with_capacity(2);
            roots.push(&mut old_live);
            roots.push(&mut old_dead);
            heap.gc_minor_roots(&mut roots, None);
        }

        let mut young_live = list(30, 4);
        let young_dead = list(40, 2);
        let stats = {
            let mut roots = Rootset::with_capacity(2);
            roots.push(&mut old_live);
            roots.push(&mut young_live);
            heap.gc_major_roots(&mut roots, None)
        };

        assert_eq!(stats.old_kept, 2, "one old cons survived");
        assert_eq!(stats.old_dropped, 6, "three old cons cells died");
        assert_eq!(stats.young_kept, 8, "four young cons cells survived");
        assert_eq!(stats.young_dropped, 4, "two young cons cells died");

        drop(arena);
        std::mem::forget(old_live);
        std::mem::forget(old_dead);
        std::mem::forget(young_live);
        std::mem::forget(young_dead);
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_stats_match_otp_for_mixed_cons_and_boxed_words() {
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        let graph = |bytes| {
            Term::cons(
                Term::tuple(vec![int(1), Term::tuple(vec![int(1), int(2)])]),
                Term::cons(Term::tuple(vec![int(2), Term::binary(bytes)]), Term::nil()),
            )
        };
        let mut live = graph(vec![1, 2, 3]);
        let dead = graph(vec![4, 5, 6]);

        // Pinned OTP 29 oracle (runtime-built binary, not a module literal):
        // `B=list_to_binary([1,2,3]),
        //  erts_debug:flat_size([{1,{1,2}},{2,B}]).` -> 16.
        // Each DREAM graph has the same shape: two cons cells (4 words), three
        // two-element tuples (9), and one small heap binary (3). Both graphs are
        // still young at this point.
        assert_eq!(heap.young_len(), 32);

        let stats = {
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut live);
            heap.gc_major_roots(&mut roots, None)
        };

        assert_eq!(stats.young_kept, 16);
        assert_eq!(stats.young_dropped, 16);
        assert_eq!(stats.total_kept(), 16);
        assert_eq!(stats.total_dropped(), 16);

        drop(arena);
        std::mem::forget(live);
        std::mem::forget(dead);
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_major_stats_preserve_box_allocation_generation() {
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        let mut old_live = Term::tuple(vec![int(1), int(2)]);
        let old_dead = Term::binary(vec![1, 2, 3]);
        {
            let mut old_dead_root = old_dead.clone();
            let mut roots = Rootset::with_capacity(2);
            roots.push(&mut old_live);
            roots.push(&mut old_dead_root);
            let stats = heap.gc_minor_roots(&mut roots, None);
            assert_eq!(stats.young_kept, 6);
        }

        let mut young_live = Term::tuple(vec![int(3), int(4)]);
        let young_dead = Term::binary(vec![4, 5, 6]);
        let stats = {
            let mut roots = Rootset::with_capacity(2);
            roots.push(&mut old_live);
            roots.push(&mut young_live);
            heap.gc_major_roots(&mut roots, None)
        };

        assert_eq!(stats.old_kept, 3, "the old tuple survived");
        assert_eq!(stats.old_dropped, 3, "the old heap binary died");
        assert_eq!(stats.young_kept, 3, "the young tuple survived");
        assert_eq!(stats.young_dropped, 3, "the young heap binary died");

        drop(arena);
        std::mem::forget(old_live);
        std::mem::forget(old_dead);
        std::mem::forget(young_live);
        std::mem::forget(young_dead);
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_major_collects_old_and_young() {
        let mut heap = ProcessHeap::new();
        let one = Term::cons(int(1), Term::nil());
        let two = Term::cons(int(2), Term::nil());
        heap.alloc(one.clone());
        heap.alloc(two.clone());

        // Minor GC: both survive -> promote to old.
        let roots1 = vec![one.clone(), two];
        heap.gc_minor(&roots1, None);
        assert_eq!(heap.old_len(), 2);

        // More young allocations.
        let three = Term::cons(int(3), Term::nil());
        heap.alloc(three.clone());
        heap.alloc(Term::cons(int(4), Term::nil()));

        // Major GC: only keep 1 and 3.
        let roots2 = vec![one, three];
        let stats = heap.gc_major(&roots2, None);

        // 2 was in old, 4 was in young. The stats track survivor PROVENANCE
        // (which generation each came from), independent of where survivors land.
        assert_eq!(stats.old_kept, 2, "term 1's old cons survived");
        assert_eq!(stats.old_dropped, 2, "term 2's old cons was freed");
        assert_eq!(stats.young_kept, 2, "term 3's young cons survived");
        assert_eq!(stats.young_dropped, 2, "term 4's young cons was freed");
        // OTP fullsweep discards the old heap: both survivors land in young.
        assert_eq!(
            heap.young_len(),
            2,
            "both survivors in the young generation"
        );
        assert_eq!(
            heap.old_len(),
            0,
            "old generation discarded by the fullsweep"
        );
        assert_eq!(
            heap.old_limit(),
            0,
            "old heap block freed (old_heap_block_size == 0)"
        );
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_major_resets_minor_gc_counter() {
        let mut heap = ProcessHeap::new();
        heap.set_max_minor_gcs(3);

        heap.alloc(int(1));
        heap.gc_minor(&[int(1)], None);
        heap.alloc(int(1));
        heap.gc_minor(&[int(1)], None);
        // Counter is now 2.
        assert_eq!(heap.minor_gc_count, 2);

        // Major GC.
        heap.gc_major(&[int(1)], None);
        assert_eq!(heap.minor_gc_count, 0, "counter reset after major GC");
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_major_drop_hook_fires_for_old_gen_dead_terms() {
        use std::sync::{Arc, Mutex};

        struct TrackingHook(Arc<Mutex<Vec<i64>>>);
        impl ResourceDropHook for TrackingHook {
            fn on_term_dropped(&self, term: &Term) {
                if let ReprView::Int(n) = term.view() {
                    self.0.lock().unwrap().push(n);
                }
            }
        }

        let dropped: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(Vec::new()));
        let hook = TrackingHook(Arc::clone(&dropped));

        let mut heap = ProcessHeap::new();
        heap.alloc(int(10));
        heap.alloc(int(20));
        heap.gc_minor(&[int(10), int(20)], None); // both promoted to old
        assert_eq!(heap.old_len(), 2);

        // Major GC: drop 20.
        heap.gc_major(&[int(10)], Some(&hook));

        let recorded = dropped.lock().unwrap().clone();
        assert_eq!(recorded, vec![20], "hook fired for dead old-gen term");
    }

    // ------------------------------------------------------------------
    // Long-running garbage-allocating process: bounded heap (regression)
    // ------------------------------------------------------------------
    //
    // The latent runaway bug (backlog "## GC + reduction model"): a process
    // that allocates a lot of short-lived garbage over a long run, while its
    // live set stays bounded, must have a BOUNDED heap -- it must stabilise,
    // not grow monotonically. C BEAM achieves this because the old generation
    // is a FIXED-size region during minor GC: once tenuring fills it, the next
    // collection escalates to a fullsweep that reclaims dead promoted terms and
    // resizes old to fit the actual survivors (`adjust_after_fullsweep`).
    //
    // Before the fix, DREAM grew `old_limit` lockstep with `old.len()` on every
    // minor GC, so `old_full()` never tripped, a major never fired, and every
    // re-promoted copy of the bounded live set accumulated in old FOREVER.

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; arena build has its own below
    fn long_running_garbage_allocator_has_bounded_old_gen() {
        // The runaway shape: short-lived garbage that survives EXACTLY ONE minor
        // GC (it is transiently reachable when the GC that tenures it runs, then
        // dies) gets promoted to old and then accumulates there forever, because
        // a major sweep never fires to reclaim it. A bounded live set is held
        // across the whole run; the old gen must stabilise, not grow with the
        // run length.
        //
        // Each slot:
        //   1. allocate this slot's garbage AND root it -> the minor GC promotes
        //      it to old (it is "live" this instant);
        //   2. next slot, that garbage is no longer rooted -> it is dead in old,
        //      reclaimable only by a fullsweep.
        // Before the fix `old_limit` grew lockstep with the promoted garbage, so
        // `old_full()` never tripped, no fullsweep ran, and old grew ~unbounded.
        fn run(slots: usize) -> usize {
            let mut heap = ProcessHeap::new();
            // A bounded live set: allocate the keeper ONCE (a single physical
            // term, as a live register would hold) and keep it rooted forever.
            // Re-allocating it every slot would make the snapshot model's
            // `=:=` liveness accumulate physical duplicates -- an artifact of the
            // value model, not the bug under test -- so we stage it just once.
            let keep = int(7_000_001);
            heap.alloc(keep.clone());

            let mut max_old_seen = 0usize;
            for slot in 0..slots {
                // This slot's garbage: a distinct value that is rooted only NOW
                // (so this minor tenures it to old) and never again (so it is
                // dead in old from the next slot on -- reclaimable only by a
                // fullsweep).
                let garbage = int(slot as i64);
                heap.alloc(garbage.clone());

                let roots = [garbage.clone(), keep.clone()];
                heap.gc_minor(&roots, None);
                max_old_seen = max_old_seen.max(heap.old_len());
            }
            // The keeper must survive every fullsweep.
            assert!(heap.old.iter().any(|t| t == &keep), "live keeper survived");
            max_old_seen
        }

        // The steady-state peak is governed by the old-gen size policy band, NOT
        // the run length. A 10x-longer run must peak in the same bounded band.
        let short = run(200);
        let long = run(2_000);
        assert!(
            long < 1_024,
            "old gen must stay bounded over a long run, peaked at {long} cells"
        );
        assert!(
            long <= short + 512,
            "old-gen peak must not scale with run length: short={short}, long={long}"
        );
    }

    /// Arena-collector counterpart of `long_running_garbage_allocator_has_
    /// bounded_old_gen`: the SHIPPED (`unsafe-arena`) minor/major path must also
    /// keep the old region bounded for a long-running garbage allocator. Each
    /// slot builds a short-lived cons spine into the young region that is rooted
    /// only for the GC that tenures it, then dies; a single long-lived keeper
    /// spine is held across the whole run. The old region must stabilise in the
    /// old-gen size-policy band, not grow with the run length -- the fullsweep
    /// triggered by `old_full()` reclaims the dead promoted cells.
    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_long_running_garbage_allocator_has_bounded_old_gen() {
        fn run(slots: usize) -> usize {
            let mut heap = ProcessHeap::new();
            let arena = install_for_test(&mut heap);

            // The long-lived keeper: a small spine, rooted across every slot.
            let mut keep = Term::cons(int(7_000_001), Term::cons(int(7_000_002), Term::nil()));

            let mut max_old_seen = 0usize;
            for slot in 0..slots {
                // This slot's garbage: a fresh spine, rooted only for THIS minor
                // (so it tenures), dead from the next slot on.
                let mut garbage = Term::cons(
                    int(slot as i64),
                    Term::cons(int(slot as i64 + 1), Term::nil()),
                );

                {
                    let mut roots = Rootset::with_capacity(2);
                    roots.push(&mut keep);
                    roots.push(&mut garbage);
                    heap.gc_minor_roots(&mut roots, None);
                }
                max_old_seen = max_old_seen.max(heap.old_len());

                // `garbage` is no longer rooted after this slot; its cells are
                // dead in old, reclaimable only by a fullsweep. Forget the term
                // (its cons cells are arena-owned; Drop is a no-op under the flip).
                std::mem::forget(garbage);
            }

            // The keeper spine must still be intact after every fullsweep.
            let (h, tl) = keep.as_cons().expect("keeper spine intact");
            assert_eq!(h.as_int(), Some(7_000_001), "keeper head survived");
            let (h2, _) = tl.as_cons().expect("keeper spine intact");
            assert_eq!(h2.as_int(), Some(7_000_002), "keeper tail survived");

            drop(arena);
            std::mem::forget(keep);
            max_old_seen
        }

        let short = run(200);
        let long = run(2_000);
        assert!(
            long < 4_096,
            "arena old region must stay bounded over a long run, peaked at {long} cells"
        );
        assert!(
            long <= short + 2_048,
            "arena old-gen peak must not scale with run length: short={short}, long={long}"
        );
    }

    // ------------------------------------------------------------------
    // Escalation: minor -> major on counter saturation
    // ------------------------------------------------------------------

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn minor_gc_escalates_to_major_when_counter_saturates() {
        // BEAM semantics (erl_gc.c): after `max_minor_gcs` minor GCs have
        // completed, the NEXT call to gc_minor triggers a full sweep.
        // With max=1: call 1 (counter=0, 0>=1 false) -> minor, counter=1.
        //             call 2 (counter=1, 1>=1 true)  -> major, counter=0.
        let mut heap = ProcessHeap::new();
        heap.set_max_minor_gcs(1);

        heap.alloc(int(1));
        heap.gc_minor(&[int(1)], None); // minor GC; counter goes 0 -> 1

        // Second call: counter=1 >= max=1 -> escalate to major.
        heap.alloc(int(2));
        heap.gc_minor(&[int(2)], None);

        // After major GC the counter is reset.
        assert_eq!(heap.minor_gc_count, 0, "escalation to major resets counter");
        // int(1) was promoted to old in first minor, int(2) was in young.
        // roots on second call: [int(2)] -- so int(1) is dead. The fullsweep
        // discards the old heap and compacts the survivor into young.
        assert_eq!(
            heap.old_len(),
            0,
            "old heap discarded by the escalated fullsweep"
        );
        assert!(!heap.young.iter().any(|t| t == &int(1)), "int(1) is dead");
        assert!(
            heap.young.iter().any(|t| t == &int(2)),
            "int(2) survives in young"
        );
    }

    // ------------------------------------------------------------------
    // Hibernate
    // ------------------------------------------------------------------

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn hibernate_discards_old_and_compacts_into_young() {
        let mut heap = ProcessHeap::new();
        heap.alloc(int(1));
        heap.alloc(int(2));
        heap.alloc(int(3));
        heap.gc_minor(&[int(1), int(2), int(3)], None); // all to old
        heap.alloc(int(4)); // new young term

        let roots = vec![int(1)];
        heap.hibernate(&roots, None);

        // OTP hibernate discards the old heap and compacts survivors into a
        // single young heap (`old_heap_block_size == 0`).
        assert_eq!(heap.old_len(), 0, "old generation discarded by hibernate");
        assert_eq!(
            heap.old_limit(),
            0,
            "old heap block freed (old_heap_block_size == 0)"
        );
        assert_eq!(heap.young_len(), 1, "only the root survives, in young");
        assert!(heap.young.iter().any(|t| t == &int(1)));
    }

    #[test]
    fn hibernate_reports_its_wall_clock_elapsed() {
        // `GcStats::elapsed` is documented as the wall-clock time for the
        // entire collection pass. `gc_major_refs` and `gc_major_arena` leave it
        // zero for their callers to fill; `hibernate` and `hibernate_roots`
        // used to return that zero straight through, so every hibernating
        // fullsweep reported no GC time at all to telemetry.
        let mut heap = ProcessHeap::new();
        for n in 0..64 {
            heap.alloc(int(n));
        }
        let roots = vec![int(0)];
        let stats = heap.hibernate(&roots, None);
        assert!(
            stats.elapsed > std::time::Duration::ZERO,
            "hibernate must report the time its fullsweep took"
        );

        let mut heap = ProcessHeap::new();
        #[cfg(feature = "unsafe-arena")]
        let arena = install_for_test(&mut heap);
        let mut live = int(0);
        for n in 1..64 {
            heap.alloc(int(n));
        }
        let mut roots = Rootset::with_capacity(1);
        roots.push(&mut live);
        let stats = heap.hibernate_roots(&mut roots, None);
        assert!(
            stats.elapsed > std::time::Duration::ZERO,
            "hibernate_roots must report the time its fullsweep took"
        );
        drop(roots);
        #[cfg(feature = "unsafe-arena")]
        {
            drop(arena);
            std::mem::forget(live);
        }
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn hibernate_drop_hook_fires_for_dead_terms() {
        // Three dead terms (not in roots=[]) must each invoke the hook.
        // This verifies that hibernate cannot bypass the drop-hook pipeline
        // by blindly cloning roots -- a real GC pass must occur.
        use std::sync::{Arc, Mutex};

        struct TrackingHook(Arc<Mutex<Vec<i64>>>);
        impl ResourceDropHook for TrackingHook {
            fn on_term_dropped(&self, term: &Term) {
                if let ReprView::Int(n) = term.view() {
                    self.0.lock().unwrap().push(n);
                }
            }
        }

        let dropped: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(Vec::new()));
        let hook = TrackingHook(Arc::clone(&dropped));

        let mut heap = ProcessHeap::new();
        heap.alloc(int(10));
        heap.alloc(int(20));
        heap.alloc(int(30));

        // Hibernate with empty roots: all three terms are dead.
        heap.hibernate(&[], Some(&hook));

        let mut recorded = dropped.lock().unwrap().clone();
        recorded.sort_unstable();
        assert_eq!(
            recorded,
            vec![10, 20, 30],
            "hook fired for all 3 dead terms during hibernate"
        );
        assert_eq!(heap.old_len(), 0, "no survivors when roots is empty");
    }

    // K3 residual: hibernate full-sweep charges a reduction cost proportional
    // to the live heap, matching OTP `erts_garbage_collect_hibernate`
    // (`erl_gc.c:1098-1102`): `BUMP_REDS(p, gc_cost(final_size, final_size))`.
    //
    // With N live words after the sweep, `hibernate_reduction_cost()` must
    // equal `gc_cost(N, N)` = `N/10 + N/100`, floored at 1.  This exercises
    // the K3 residual without a scheduler harness: the GcStats path is proven
    // correct at the heap level, and the run_loop charge site is the same
    // pattern already tested by the slot-boundary GC.
    #[test]
    #[cfg(not(feature = "unsafe-arena"))]
    fn hibernate_reduction_cost_is_proportional_to_live_heap() {
        use crate::stats::gc_cost;

        let mut heap = ProcessHeap::new();
        // Put 100 one-cons lists (200 heap words) through minor GC.
        let roots: Vec<Term> = (0..100).map(|n| Term::cons(int(n), Term::nil())).collect();
        for r in &roots {
            heap.alloc(r.clone());
        }
        heap.gc_minor(&roots, None);
        // Ten dead cons cells: not in roots, collected by hibernate.
        for i in 100..110 {
            heap.alloc(Term::cons(int(i), Term::nil()));
        }

        let stats = heap.hibernate(&roots, None);

        // After hibernate: 100 survivors compacted into the young heap; the old
        // heap is discarded (OTP fullsweep shape).
        assert_eq!(heap.young_len(), 100, "only live roots survive, in young");
        assert_eq!(heap.old_len(), 0, "old generation discarded by hibernate");

        assert_eq!(stats.total_kept(), 200, "GcStats: 200 live words kept");

        // hibernate_reduction_cost must match gc_cost(200, 200).
        let expected = gc_cost(200, 200);
        assert_eq!(
            stats.hibernate_reduction_cost(),
            expected,
            "hibernate_reduction_cost must match gc_cost(live, live) = {expected}"
        );
        // Sanity: cost must be >= 1 (OTP floor) and > 0 for a non-trivial heap.
        assert!(
            stats.hibernate_reduction_cost() >= 1,
            "hibernate_reduction_cost must be at least 1"
        );
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_hibernate_limit_covers_live_words_not_cons_count() {
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        // A 200-cell spine occupies 400 BEAM words. Counting cells here would
        // incorrectly collapse the post-hibernate limit to the 233-word floor.
        let mut list = Term::nil();
        for n in (0..200).rev() {
            list = Term::cons(int(n), list);
        }
        let mut roots = Rootset::with_capacity(1);
        roots.push(&mut list);
        heap.hibernate_roots(&mut roots, None);

        assert_eq!(heap.young_len(), 400);
        assert_eq!(
            heap.young_limit(),
            401,
            "the compacted heap needs one word beyond its physical occupancy"
        );
        assert_eq!(heap.old_len(), 0);

        drop(roots);
        drop(arena);
        std::mem::forget(list);
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_major_shrinks_young_limit_when_occupancy_collapses() {
        // OTP's `adjust_after_fullsweep` (erl_gc.c:2031-2066) shrinks the
        // post-sweep YOUNG heap when the survivors need less than 25% of the
        // current capacity: `4 * need_after < HEAP_SIZE(p) && HEAP_SIZE(p) >
        // H_MIN_SIZE`. Post-fullsweep the survivors live in the young heap (the
        // old heap is discarded), so `young_limit` is the analogue of OTP's
        // post-fullsweep `HEAP_SIZE` and a major GC that collapses occupancy must
        // shrink it. `process_info(total_heap_size)` reads `young_limit +
        // old_limit`, so a missing shrink leaves that counter inflated vs C BEAM.
        let mut heap = ProcessHeap::new();

        // Tenure 600 terms via a minor GC. The minor grows `young_limit` to fit
        // the 600 survivors (well above INITIAL_HEAP_SIZE) before the fullsweep.
        let roots: Vec<Term> = (0..600).map(int).collect();
        for r in &roots {
            heap.alloc(r.clone());
        }
        heap.gc_minor(&roots, None);
        let grown_young = heap.young_limit();
        assert!(
            grown_young > INITIAL_HEAP_SIZE,
            "minor GC of 600 terms should grow young_limit above the floor, got {grown_young}"
        );
        assert_eq!(heap.old_len(), 600);

        // Major GC retaining a single root: occupancy collapses to 1, far under
        // 25% of `grown_young`. OTP shrinks the young heap; DREAM must too.
        let one = vec![int(0)];
        heap.gc_major(&one, None);

        // The old heap is discarded; the single survivor lives in young.
        assert_eq!(
            heap.young_len(),
            1,
            "only the single root survives, in young"
        );
        assert_eq!(
            heap.old_len(),
            0,
            "old generation discarded by the fullsweep"
        );
        assert_eq!(
            heap.old_limit(),
            0,
            "old heap block freed (old_heap_block_size == 0)"
        );
        assert!(
            heap.young_limit() < grown_young,
            "major GC must shrink young_limit when survivors collapse: \
             stayed at {} (was {grown_young})",
            heap.young_limit()
        );
        // OTP shrinks toward `2 * need_after`, snapped to a table entry, with
        // the min-heap floor (`INITIAL_HEAP_SIZE`). need_after = 1 here, so the
        // floor wins.
        assert_eq!(
            heap.young_limit(),
            INITIAL_HEAP_SIZE,
            "single survivor shrinks young_limit to the INITIAL_HEAP_SIZE floor"
        );
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot-model GC; the flip uses the Region (see arena GC tests)
    fn gc_major_does_not_shrink_above_quarter_threshold() {
        // OTP only shrinks when survivors need < 25% of capacity. A major GC
        // whose survivors still occupy a healthy fraction of the limit must
        // leave the limit alone (no thrashing).
        let mut heap = ProcessHeap::new();
        let roots: Vec<Term> = (0..600).map(int).collect();
        for r in &roots {
            heap.alloc(r.clone());
        }
        heap.gc_minor(&roots, None);
        let grown_young = heap.young_limit();

        // Retain half the survivors: 300 of 600. `4 * 300 = 1200` is not less
        // than `grown_young`, so OTP would not shrink the young heap.
        let keep: Vec<Term> = (0..300).map(int).collect();
        heap.gc_major(&keep, None);

        // Survivors land in young; the old heap is discarded.
        assert_eq!(heap.young_len(), 300);
        assert_eq!(
            heap.old_len(),
            0,
            "old generation discarded by the fullsweep"
        );
        assert_eq!(
            heap.young_limit(),
            grown_young,
            "occupancy above the 25% threshold must not trigger a shrink"
        );
    }

    // ------------------------------------------------------------------
    // OTP heap-size growth table (erl_gc.c:265-291, 310-337)
    // ------------------------------------------------------------------

    #[test]
    fn heap_sizes_table_matches_otp() {
        // First entries from `erl_gc.c:265-291`: seeds 12, 38, then
        // Fibonacci+1 through index 22, then 20% growth.
        // These are the exact values C BEAM computes at startup on 64-bit.
        let expected: [usize; 24] = [
            12, 38, 51, 90, 142, 233, 376, 610, 987, 1598, 2586, 4185, 6772, 10958, 17731, 28690,
            46422, 75113, 121536, 196650, 318187, 514838, 833026, 999631,
        ];
        for (i, &want) in expected.iter().enumerate() {
            assert_eq!(HEAP_SIZES[i], want, "HEAP_SIZES[{i}] diverges from OTP");
        }
        // 233 -- the BEAM default initial heap -- is an exact table entry.
        assert_eq!(HEAP_SIZES[5], INITIAL_HEAP_SIZE);
        // Stage-2 entries are ~20% growth.
        assert_eq!(HEAP_SIZES[24], 999631 + 999631 / 5);
        // Differential oracle: OTP 29.0.5 (64-bit) has exactly 137 entries.
        // `erlang:system_info(heap_sizes)` -> length 137.
        assert_eq!(
            NUM_HEAP_SIZES, 137,
            "64-bit OTP 29.0.5 has 137 heap_sizes entries"
        );
        assert_eq!(HEAP_SIZES.len(), 137);
        // Last entry: OTP 29.0.5 oracle value (index 136).
        assert_eq!(
            HEAP_SIZES[136], 885_767_171_276_247,
            "last heap_sizes entry must match OTP 29.0.5"
        );
        // The entry OTP computed at index 137 (1062920605531496) does not
        // exceed max_heap_size -- OTP stops because the FOLLOWING entry
        // (1275504726637795) would exceed it.
        let would_be_index_137 = HEAP_SIZES[136] + HEAP_SIZES[136] / 5;
        assert!(
            would_be_index_137 <= HEAP_SIZE_MAX_WORDS,
            "index-137 value ({would_be_index_137}) must still be <= max"
        );
        let would_be_index_138 = would_be_index_137 + would_be_index_137 / 5;
        assert!(
            would_be_index_138 > HEAP_SIZE_MAX_WORDS,
            "index-138 value ({would_be_index_138}) must exceed max ({HEAP_SIZE_MAX_WORDS})"
        );
    }

    #[test]
    fn next_bin_vheap_size_floors_then_rounds_to_table() {
        // Below the floor -> the floor (a table entry).
        assert_eq!(next_bin_vheap_size(0), BIN_VH_MIN_SIZE);
        assert_eq!(next_bin_vheap_size(100), BIN_VH_MIN_SIZE);
        // The floor itself is a table entry -> unchanged.
        assert_eq!(next_bin_vheap_size(46422), 46422);
        // Between two entries -> the next one up (the OTP-29 probe: 50000 -> 75113).
        assert_eq!(next_bin_vheap_size(50000), 75113);
        // An exact table entry -> itself.
        assert_eq!(next_bin_vheap_size(75113), 75113);
        // Just past an entry -> the following entry.
        assert_eq!(next_bin_vheap_size(75114), 121536);
        // The VM-wide system flag replaces the mutable floor and therefore
        // rounds without the default 46422-word floor.
        assert_eq!(next_bin_vheap_size_with_floor(256, 0), 376);
        assert_eq!(next_bin_vheap_size_with_floor(100, 376), 376);
        assert_eq!(
            next_bin_vheap_size_with_floor(usize::MAX, 0),
            HEAP_SIZES[NUM_HEAP_SIZES - 1],
        );
    }

    /// The bug this budget exists to prevent: binary payload is invisible to
    /// the ordinary heap limit.
    ///
    /// A refc binary is charged a fixed handful of words no matter how large
    /// its payload, so a process can own megabytes of binary while its young
    /// generation looks nearly empty. Before the virtual heap existed, nothing
    /// asked this process to collect and every payload it touched stayed live.
    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot allocation point; see the arena twin below
    fn binary_payload_triggers_collection_while_the_young_heap_looks_empty() {
        let mut heap = ProcessHeap::new();
        // Eight 64 KiB binaries: 512 KiB of payload, 65536 words, which clears
        // the 46422-word floor while costing almost nothing in heap words.
        for _ in 0..8 {
            heap.alloc(Term::binary(vec![0u8; 64 * 1024]));
        }

        assert!(
            !heap.young_full(),
            "young generation must still look empty: {} of {} words",
            heap.young_len(),
            heap.young_limit(),
        );
        assert!(
            heap.binary_vheap_full(),
            "binary payload ({} words) must have passed its limit ({} words)",
            heap.bin_vheap(),
            heap.bin_vheap_size(),
        );
    }

    /// The same bug, in the collector DREAM actually ships.
    ///
    /// Under `unsafe-arena` ordinary allocation never reaches
    /// [`ProcessHeap::alloc`]: `boxed_alloc` registers each box directly in the
    /// installed young `Region`. If the binary budget were only charged on the
    /// snapshot path, the trigger would be inert in every shipped build --
    /// which is exactly the defect this test pins.
    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_binary_payload_triggers_collection_while_the_young_heap_looks_empty() {
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        // Eight 64 KiB binaries: 512 KiB of payload, 65536 words, which clears
        // the 46422-word floor while costing almost nothing in heap words. The
        // spine keeps them reachable, so nothing is released early.
        let mut held = Term::nil();
        for _ in 0..8 {
            held = Term::cons(Term::binary(vec![0u8; 64 * 1024]), held);
        }

        assert!(
            !heap.young_full(),
            "young region must still look empty: {} of {} words",
            heap.young_len(),
            heap.young_limit(),
        );
        assert!(
            heap.binary_vheap_full(),
            "binary payload ({} words) must have passed its limit ({} words)",
            heap.bin_vheap(),
            heap.bin_vheap_size(),
        );

        drop(arena);
        // The cons spine is arena-owned; its cells die with the region.
        std::mem::forget(held);
    }

    /// The arena counterpart of `collection_resets_binary_accounting_to_the_
    /// survivors`: a fullsweep that retains nothing must release the charge and
    /// drop the limit back to the floor.
    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_collection_resets_binary_accounting_to_the_survivors() {
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        let mut held = Term::nil();
        for _ in 0..8 {
            held = Term::cons(Term::binary(vec![0u8; 64 * 1024]), held);
        }
        assert!(heap.binary_vheap_full());
        // Unroot the spine before collecting: its cells and the boxes they
        // name are from-space, freed by the sweep.
        std::mem::forget(held);

        let mut roots = Rootset::with_capacity(0);
        heap.gc_major_roots(&mut roots, None);

        assert_eq!(heap.bin_vheap(), 0, "unreachable payload must be released");
        assert_eq!(heap.bin_old_vheap(), 0, "a fullsweep discards old space");
        assert_eq!(
            heap.bin_vheap_size(),
            BIN_VH_MIN_SIZE,
            "the limit must fall back to the floor once the payload is gone",
        );
        assert!(!heap.binary_vheap_full());

        drop(arena);
    }

    /// A minor moves the charge from the young virtual heap to the promoted
    /// one, exactly as the snapshot path does: survivors tenure, so their
    /// payload is no longer reclaimable by a minor.
    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_minor_promotes_surviving_binary_payload_to_the_old_virtual_heap() {
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        // One survivor (rooted) and one that dies at the collection.
        let mut survivor = Term::binary(vec![0u8; 64 * 1024]);
        let doomed = Term::binary(vec![0u8; 64 * 1024]);
        assert_eq!(heap.bin_vheap(), 2 * (64 * 1024 / BEAM_WORD_BYTES));
        std::mem::forget(doomed);

        {
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut survivor);
            heap.gc_minor_roots(&mut roots, None);
        }

        assert_eq!(heap.bin_vheap(), 0, "the young virtual heap empties");
        assert_eq!(
            heap.bin_old_vheap(),
            64 * 1024 / BEAM_WORD_BYTES,
            "only the survivor's payload is promoted",
        );

        drop(arena);
        std::mem::forget(survivor);
    }

    /// Payload under OTP's on-heap threshold lives in the heap proper and must
    /// not be charged twice.
    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot allocation point; see the arena twin below
    fn small_binaries_do_not_charge_the_binary_virtual_heap() {
        let mut heap = ProcessHeap::new();
        for _ in 0..1000 {
            heap.alloc(Term::binary(vec![0u8; 32]));
        }
        assert_eq!(heap.bin_vheap(), 0);
        assert!(!heap.binary_vheap_full());
    }

    /// The on-heap threshold applies to the per-box arena classifier too: a
    /// thousand 32-byte binaries are heap words, not virtual-heap payload.
    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_small_binaries_do_not_charge_the_binary_virtual_heap() {
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        let mut held = Term::nil();
        for _ in 0..1000 {
            held = Term::cons(Term::binary(vec![0u8; 32]), held);
        }

        assert_eq!(heap.bin_vheap(), 0);
        assert!(!heap.binary_vheap_full());

        drop(arena);
        std::mem::forget(held);
    }

    /// A collection releases unreachable payload, and the limit re-sizes to
    /// what survived rather than staying where the peak left it.
    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // snapshot allocation point; see the arena twin above
    fn collection_resets_binary_accounting_to_the_survivors() {
        let mut heap = ProcessHeap::new();
        for _ in 0..8 {
            heap.alloc(Term::binary(vec![0u8; 64 * 1024]));
        }
        assert!(heap.binary_vheap_full());

        // Collect with no roots: nothing survives.
        heap.gc_major(&[], None);

        assert_eq!(heap.bin_vheap(), 0, "unreachable payload must be released");
        assert_eq!(
            heap.bin_vheap_size(),
            BIN_VH_MIN_SIZE,
            "the limit must fall back to the floor once the payload is gone",
        );
        assert!(!heap.binary_vheap_full());
    }

    /// A runtime floor update leaves both live limits authoritative until the
    /// collections that own their transitions.
    ///
    /// OTP 29.0.5 `bif.c::process_flag_2` changes only `min_vheap_size`.
    /// `erl_gc.c::sweep_off_heap` applies that floor to the young limit on the
    /// next minor and to both limits on the next full sweep.
    #[test]
    fn runtime_minimum_waits_for_the_owning_collection_transitions() {
        let mut heap = ProcessHeap::new();
        let raised = next_bin_vheap_size(200_000);
        assert_eq!(heap.set_min_bin_vheap_size(raised), BIN_VH_MIN_SIZE);
        assert_eq!(
            heap.binary_vheap_policy,
            ProcessBinaryVHeapPolicy {
                bin_vheap: 0,
                bin_vheap_sz: BIN_VH_MIN_SIZE,
                bin_old_vheap: 0,
                bin_old_vheap_sz: BIN_VH_MIN_SIZE,
                min_bin_vheap_size: raised,
            }
        );

        heap.binary_vheaps_after_minor(17);
        assert_eq!(
            heap.binary_vheap_policy,
            ProcessBinaryVHeapPolicy {
                bin_vheap: 0,
                bin_vheap_sz: raised,
                bin_old_vheap: 17,
                bin_old_vheap_sz: BIN_VH_MIN_SIZE,
                min_bin_vheap_size: raised,
            }
        );

        heap.binary_vheaps_after_full_sweep(0, 0);
        assert_eq!(
            heap.binary_vheap_policy,
            ProcessBinaryVHeapPolicy {
                bin_vheap: 0,
                bin_vheap_sz: raised,
                bin_old_vheap: 0,
                bin_old_vheap_sz: raised,
                min_bin_vheap_size: raised,
            }
        );
    }

    /// Spawn-time configuration initializes the floor and both live limits as
    /// one transition, after heap-table rounding.
    #[test]
    fn fresh_minimum_initializes_both_live_limits() {
        let heap = ProcessHeap::with_capacity_and_min_bin_vheap_size(233, 50_000, BIN_VH_MIN_SIZE);
        assert_eq!(
            heap.binary_vheap_policy,
            ProcessBinaryVHeapPolicy {
                bin_vheap: 0,
                bin_vheap_sz: 75_113,
                bin_old_vheap: 0,
                bin_old_vheap_sz: 75_113,
                min_bin_vheap_size: 75_113,
            }
        );
    }

    /// A minor replaces young usage with zero, publishes the caller's exact
    /// promoted total, resizes only the young limit, and keeps the old limit.
    #[test]
    fn minor_binary_vheap_transition_keeps_the_old_limit() {
        let mut heap = ProcessHeap::new();
        heap.binary_vheap_policy = ProcessBinaryVHeapPolicy {
            bin_vheap: 50_000,
            bin_vheap_sz: 100_000,
            bin_old_vheap: 7_000,
            bin_old_vheap_sz: 121_527,
            min_bin_vheap_size: BIN_VH_MIN_SIZE,
        };

        heap.binary_vheaps_after_minor(19_000);

        assert_eq!(
            heap.binary_vheap_policy,
            ProcessBinaryVHeapPolicy {
                bin_vheap: 0,
                bin_vheap_sz: 50_000,
                bin_old_vheap: 19_000,
                bin_old_vheap_sz: 121_527,
                min_bin_vheap_size: BIN_VH_MIN_SIZE,
            }
        );
    }

    /// A full sweep resizes the old limit from pre-sweep young overhead, not
    /// from the surviving count, then resets old usage and sizes young from
    /// the survivors.
    #[test]
    fn full_sweep_binary_vheap_transition_uses_pre_sweep_young_overhead() {
        let mut heap = ProcessHeap::new();
        heap.binary_vheap_policy = ProcessBinaryVHeapPolicy {
            bin_vheap: 50_000,
            bin_old_vheap: 11_000,
            ..heap.binary_vheap_policy
        };

        heap.binary_vheaps_after_full_sweep(50_000, 1_000);

        assert_eq!(
            heap.binary_vheap_policy,
            ProcessBinaryVHeapPolicy {
                bin_vheap: 1_000,
                bin_vheap_sz: BIN_VH_MIN_SIZE,
                bin_old_vheap: 0,
                bin_old_vheap_sz: 75_110,
                min_bin_vheap_size: BIN_VH_MIN_SIZE,
            }
        );
    }

    /// Young collection pressure is strict while old-generation pressure
    /// escalates at equality, matching OTP's two different predicates.
    #[test]
    fn binary_vheap_pressure_preserves_young_and_old_equality_semantics() {
        assert!(!young_binary_vheap_is_full(
            BIN_VH_MIN_SIZE,
            BIN_VH_MIN_SIZE,
        ));
        assert!(young_binary_vheap_is_full(
            BIN_VH_MIN_SIZE + 1,
            BIN_VH_MIN_SIZE,
        ));

        assert!(!old_binary_vheap_is_full(
            BIN_VH_MIN_SIZE - 1,
            BIN_VH_MIN_SIZE,
        ));
        assert!(old_binary_vheap_is_full(BIN_VH_MIN_SIZE, BIN_VH_MIN_SIZE,));
    }

    /// The post-collection resize is a ratio band, not the heap-size table.
    ///
    /// Transcribed from OTP 29.0.5 `erl_gc.c` `do_next_vheap_size`. A single
    /// grow step from the floor lands on `46422 * 1.618 == 75110`, which is
    /// deliberately *not* the neighbouring heap-table entry `75113` that
    /// `next_bin_vheap_size` produces; conflating the two reports block sizes
    /// one entry away from OTP's.
    #[test]
    fn binary_vheap_resize_follows_otp_ratio_bands_not_the_table() {
        // Above 75%, but only far enough for one grow step: 50000/3 == 16666
        // exceeds 46422/4 == 11605, and after growing to 75110 the band clears
        // because 16666 is below 75110/4 == 18777.
        assert_eq!(do_next_bin_vheap_size(50_000, BIN_VH_MIN_SIZE), 75110);
        assert_ne!(
            do_next_bin_vheap_size(50_000, BIN_VH_MIN_SIZE),
            next_bin_vheap_size(50_000),
            "the table and the ratio band must not be conflated",
        );
        // Further above the band, the loop keeps growing rather than stopping
        // after one step: 65536 needs two.
        assert_eq!(do_next_bin_vheap_size(65_536, BIN_VH_MIN_SIZE), 121_527);
        // Between 25% and 75%: hold.
        assert_eq!(do_next_bin_vheap_size(50_000, 100_000), 100_000);
        // Below 25%: halve.
        assert_eq!(do_next_bin_vheap_size(1_000, 100_000), 50_000);
        // Empty: halve from wherever it was.
        assert_eq!(do_next_bin_vheap_size(0, 100_000), 50_000);
        // The grow loop iterates until the band clears rather than growing once.
        let grown = do_next_bin_vheap_size(1_000_000, BIN_VH_MIN_SIZE);
        assert!(
            grown / 4 >= 1_000_000 / 3,
            "grow must continue until occupancy is back inside the band, got {grown}",
        );
        // A malformed zero limit is not reachable from ProcessHeap, but the
        // reusable transition is total and must not spin when multiplication
        // cannot increase its candidate.
        assert_eq!(do_next_bin_vheap_size(3, 0), 0);
        assert_eq!(do_next_bin_vheap_size(usize::MAX, usize::MAX), usize::MAX);
    }

    #[test]
    fn next_heap_size_finds_smallest_ceiling() {
        // offset 0: smallest table entry >= size.
        assert_eq!(next_heap_size(0, 0), 12, "below floor returns first entry");
        assert_eq!(next_heap_size(12, 0), 12, "exact match returns itself");
        assert_eq!(next_heap_size(100, 0), 142, "90 < 100 <= 142");
        assert_eq!(next_heap_size(233, 0), 233);
        assert_eq!(next_heap_size(234, 0), 376);
    }

    #[test]
    fn next_heap_size_offset_one_steps_up() {
        // offset 1: the next strictly-larger size. On an exact table entry
        // this is the following entry.
        assert_eq!(next_heap_size(233, 1), 376);
        assert_eq!(next_heap_size(12, 1), 38);
        // Off-table: 90 < 100 <= 142, so offset 1 yields the entry after 142.
        assert_eq!(next_heap_size(100, 1), 233);
    }

    #[test]
    fn grow_to_fit_snaps_to_the_need_in_one_step() {
        // The OTP `need` analogue: snap to the smallest table entry greater than
        // or equal to the need. A 1000-cell need jumps straight to 1598
        // (HEAP_SIZES[9]) regardless of the current limit -- no per-entry
        // stepping.
        assert_eq!(grow_to_fit(INITIAL_HEAP_SIZE, 1000), 1598);
        assert_eq!(
            grow_to_fit(INITIAL_HEAP_SIZE, 100000),
            next_heap_size(100000, 0)
        );
        // An exact table entry is already large enough. OTP's offset-zero lookup
        // returns that same entry and collection triggers only on overflow.
        assert_eq!(
            grow_to_fit(12, 233),
            233,
            "an exact entry remains an exact fit"
        );
        // Never shrinks below the current limit.
        assert_eq!(
            grow_to_fit(2586, 100),
            2586,
            "monotonic: keeps the larger limit"
        );
    }

    #[test]
    fn instruction_reservation_grows_the_young_limit_in_one_step() {
        let mut heap = ProcessHeap::new();
        heap.ensure_young_capacity(240);
        assert_eq!(
            heap.young_limit(),
            376,
            "a 240-word request must jump past the 233-word initial heap"
        );
        heap.ensure_young_capacity(200);
        assert_eq!(
            heap.young_limit(),
            376,
            "a request that already fits must not resize"
        );

        let mut exact = ProcessHeap::new();
        exact.ensure_young_capacity(376);
        assert_eq!(
            exact.young_limit(),
            376,
            "an exact OTP table boundary must not inflate to 610 words"
        );
    }

    #[test]
    fn growth_walks_the_otp_table_in_order() {
        // Starting from the BEAM default, single-step growth (the OTP
        // `erts_next_heap_size(size, 1)` shape that `grow_to_fit` reduces to
        // when the need is just over the current entry) follows the OTP table
        // entry-by-entry -- the heap-size sequence process_info would report.
        // Previously the flat 1.5x factor diverged after the first step.
        let mut size = INITIAL_HEAP_SIZE; // 233 == HEAP_SIZES[5]
        let want = [376usize, 610, 987, 1598, 2586, 4185];
        for &expected in &want {
            // The first word past an entry snaps to the next table size.
            size = grow_to_fit(size, size + 1);
            assert_eq!(size, expected, "growth sequence diverges from OTP table");
        }
    }

    #[test]
    #[cfg(not(feature = "unsafe-arena"))] // young_len/old_len read the snapshot Vec here
    fn fresh_heap_old_gen_starts_unallocated_matching_otp() {
        // OTP: a freshly spawned process has no old heap yet -- `OLD_HEAP(p) ==
        // NULL` (erl_process.c:12594) until the first minor GC finds mature data
        // to promote (erl_gc.c:1429). So `process_info` reports:
        //   {heap_size, 233}          -- young capacity (H_DEFAULT_SIZE)
        //   {total_heap_size, 233}    -- young + (OLD_HEND - OLD_HEAP) + mbuf = 233 + 0
        //   old_heap_block_size = 0   -- garbage_collection_info
        // Verified against OTP 29.0.5: `spawn` + `process_info(P, total_heap_size)`
        // => 233 (and old_heap_block_size => 0). DREAM previously pre-allocated
        // `old_limit = 2 * INITIAL_HEAP_SIZE` (466) at spawn, so it reported
        // total_heap_size = 699 and old_heap_block_size = 466 -- a subtle but
        // observable divergence (v0.6-IN backlog item, Open question #3).
        let heap = ProcessHeap::new();
        assert_eq!(
            heap.young_limit(),
            INITIAL_HEAP_SIZE,
            "heap_size is the young capacity, H_DEFAULT_SIZE (233)"
        );
        assert_eq!(
            heap.old_limit(),
            0,
            "old-gen is unallocated at spawn (OTP OLD_HEAP == NULL)"
        );
        assert_eq!(
            heap.young_limit() + heap.old_limit(),
            INITIAL_HEAP_SIZE,
            "total_heap_size at spawn matches OTP (233), not 233 + 466"
        );
        assert!(
            !heap.old_full(),
            "an unallocated old gen must not read as full (else the first GC \
             would wrongly escalate to a major)"
        );
    }

    #[test]
    fn size_limits_after_minor_sizes_young_to_survivors_and_fixes_old() {
        // The runaway-bug fix at unit level: `old_limit` grows ONLY on a first
        // tenure into an empty old generation; once old is non-empty it stays
        // fixed so cumulative tenuring fills it and a fullsweep is forced.

        // Garbage burst, near-zero survivors: neither limit inflates.
        let mut young = INITIAL_HEAP_SIZE;
        let mut old = INITIAL_HEAP_SIZE * 2;
        size_limits_after_minor(
            /*size_before*/ INITIAL_HEAP_SIZE,
            &mut young,
            &mut old,
            /*kept*/ 2,
            /*old_before*/ 50,
            /*old_after*/ 52,
            INITIAL_HEAP_SIZE,
        );
        assert_eq!(
            young, INITIAL_HEAP_SIZE,
            "a 2-survivor burst must not grow young"
        );
        assert_eq!(
            old,
            INITIAL_HEAP_SIZE * 2,
            "old stays fixed while old was non-empty"
        );

        // First tenure of a large live set into an empty old: old sizes to fit
        // the young occupancy being promoted (`next_heap_size(size_before, 1)`).
        let mut young = INITIAL_HEAP_SIZE;
        let mut old = 0; // OTP old heap NULL until the first tenure
        size_limits_after_minor(
            /*size_before*/ 1000,
            &mut young,
            &mut old,
            /*kept*/ 1000,
            /*old_before*/ 0,
            /*old_after*/ 1000,
            INITIAL_HEAP_SIZE,
        );
        assert!(
            young > 1000,
            "young grows to fit a 1000-survivor live set, got {young}"
        );
        assert!(
            old > 1000,
            "first tenure sizes old above the 1000-word young occupancy, got {old}"
        );
        assert_eq!(
            old,
            next_heap_size(1000, 1),
            "first tenure sizes old to next_heap_size(size_before, 1)"
        );

        // A large promotion into an ALREADY-non-empty old does NOT grow old --
        // the overflow is left for `old_full()` to catch on the next call.
        let mut young = INITIAL_HEAP_SIZE;
        let mut old = 466;
        size_limits_after_minor(
            /*size_before*/ INITIAL_HEAP_SIZE,
            &mut young,
            &mut old,
            /*kept*/ 800,
            /*old_before*/ 100,
            /*old_after*/ 900,
            INITIAL_HEAP_SIZE,
        );
        assert_eq!(
            old, 466,
            "old stays fixed (will trip old_full next call), got {old}"
        );
    }

    #[test]
    fn adjust_after_fullsweep_grows_with_headroom_and_shrinks_on_collapse() {
        // Grow branch: a full heap gets ~2x headroom so a still-growing live
        // structure runs minors between fullsweeps instead of thrashing majors.
        // 1000 survivors at a 987 limit -> snap above 2*1000 = 2000.
        let grown = adjust_after_fullsweep(987, 1000, INITIAL_HEAP_SIZE);
        assert!(grown >= 2000, "grow must leave ~2x headroom, got {grown}");
        assert_eq!(grown, next_heap_size(2000, 0));

        // Shrink branch: survivors collapse to 1 from a large limit -> floor.
        let shrunk = adjust_after_fullsweep(2586, 1, INITIAL_HEAP_SIZE);
        assert_eq!(shrunk, INITIAL_HEAP_SIZE, "collapse shrinks to the floor");

        // Healthy occupancy (above 25%, below the limit): no change.
        let same = adjust_after_fullsweep(987, 400, INITIAL_HEAP_SIZE);
        assert_eq!(
            same, 987,
            "occupancy in the healthy band leaves the limit alone"
        );

        let raised_floor = adjust_after_fullsweep(233, 1, 610);
        assert_eq!(
            raised_floor, 610,
            "ordinary fullsweep sizing honors a raised per-process floor"
        );
    }

    #[test]
    fn adjust_after_fullsweep_saturates_instead_of_wrapping() {
        // The multipliers are compared against a heap limit. A wrapped product
        // reads as "far smaller than the limit" and takes the shrink branch,
        // collapsing the limit below the live survivors; a saturated one reads
        // as "far larger" and takes the grow branch, which is what an
        // infinitely-wide product would do. A debug build would panic on the
        // wrap before any of that.
        // `need_after > usize::MAX / 4` with a larger limit is the shrink
        // branch's overflow window. Wrapped, `4 * need_after` lands just under
        // `usize::MAX`, the shrink branch opens, and `next_heap_size` saturates
        // the wrapped `2 * need_after` down to the top table entry: the limit
        // collapses to a few hundred words with half the address space live.
        assert_eq!(
            adjust_after_fullsweep(usize::MAX, usize::MAX / 2, INITIAL_HEAP_SIZE),
            usize::MAX,
            "survivors filling half the limit must not trigger a shrink"
        );
        // The grow branch reaches `2 * need_after` for a survivor set already
        // over the limit; saturation keeps it a grow.
        assert!(adjust_after_fullsweep(1024, usize::MAX / 2, INITIAL_HEAP_SIZE) >= 1024);
    }

    // ------------------------------------------------------------------
    // Stats helpers
    // ------------------------------------------------------------------

    // ------------------------------------------------------------------
    // C8: the reuse-sensitive minor-GC reproduction (design section 9.11.10)
    // ------------------------------------------------------------------
    //
    // C7 localised the sole `inets_probe` flip failure to a relocation-kernel bug
    // that manifests only on free+reuse of young slab memory across CONSECUTIVE
    // minor GCs (not a missed root / un-detached escape -- the deep root verifier
    // is clean). The faithful reproduction drives the REAL `ProcessHeap` free+reuse
    // cycle (`gc_minor_arena`: scan young -> promote to old -> `bulk_reclaim` young
    // -> install a FRESH young region) repeatedly, with the `inets`-shaped churn:
    // many small boxed allocations (tuples with arena-interior lists -- the
    // `http_request` record shape) accumulating long-lived survivors in old while
    // each new young region reuses the freed slab memory. Miri tracks the freed
    // allocations' provenance, so it flags any dangling deref the kernel leaves --
    // literal address reuse is not required for Miri to catch the UAF (on real
    // hardware the SAME kernel bug only crashes once a freed slab is reallocated,
    // which is the `inets_probe` observation).

    /// Build the `inets`-shaped churn term for iteration `n`: a boxed tuple
    /// `{n, [n, n+1, n+2]}` whose interior list is arena-resident (the
    /// `http_request`-record analogue: a small tuple wrapping a short list, the
    /// dominant `inets` young-allocation shape). With the arena installed, the
    /// list cells bump the young `Region`.
    #[cfg(feature = "unsafe-arena")]
    fn churn_term(n: i64) -> Term {
        let list = Term::cons(
            int(n),
            Term::cons(int(n + 1), Term::cons(int(n + 2), Term::nil())),
        );
        Term::tuple(vec![int(n), list])
    }

    /// Assert the churn term `{n, [n, n+1, n+2]}` is structurally intact -- the
    /// deref that trips Miri if any interior cons dangles into freed young memory.
    #[cfg(feature = "unsafe-arena")]
    fn assert_churn_intact(t: &Term, n: i64) {
        let elems = t.as_tuple().expect("churn term is a tuple");
        assert_eq!(elems[0].as_int(), Some(n), "tuple tag intact");
        let mut cur = elems[1].clone();
        for expect in [n, n + 1, n + 2] {
            let (h, tl) = cur.as_cons().expect("interior list cons intact");
            assert_eq!(h.as_int(), Some(expect), "interior list element intact");
            cur = tl.clone();
        }
        assert!(cur.is_nil(), "interior list terminates in nil");
    }

    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn inets_shaped_churn_survives_consecutive_minor_gcs_with_reuse() {
        // The reproduction. A long-lived survivor accumulates in old while many
        // short-lived young allocations churn through consecutive minor GCs, each
        // freeing and reusing young slab memory. Every surviving term's interior
        // arena cons must be relocated and rewritten each pass; a kernel that
        // leaves any interior pointer dangling into the freed young from-space is
        // caught by Miri's deref of the survivor below.
        let mut heap = ProcessHeap::new();
        // Force minor GCs to stay minor for a long run (no early major escalation),
        // then exercise a major at the end too.
        heap.set_max_minor_gcs(1000);
        let arena = install_for_test(&mut heap);

        // The long-lived survivor: a list whose cells are arena-resident and whose
        // every element is itself a boxed churn term. It is kept rooted across
        // EVERY GC, so it is promoted to old on the first GC and then must be
        // correctly RE-SCANNED in place (old, holding interior pointers) on every
        // subsequent GC -- the path C7 implicated.
        let mut survivor = Term::nil();

        // The transient root slot (the `x_regs[0]` analogue): rebuilt each
        // iteration with a fresh churn term, most of which die immediately.
        let mut transient = Term::nil();

        const ITERS: i64 = 12;
        for n in 0..ITERS {
            // Build this iteration's churn into young.
            transient = churn_term(n);
            // Every third iteration, prepend the churn onto the long-lived
            // survivor (so old accumulates interior-bearing survivors that must be
            // re-scanned, and the survivor's spine mixes old + freshly-young
            // cells -- the old->young edge the kernel must promote).
            if n % 3 == 0 {
                survivor = Term::cons(transient.clone(), survivor.clone());
            }

            // The GC point: root the survivor + the transient (the real rootset
            // shape -- a long-lived accumulator plus the live register). The arena
            // remains installed while collection mutably borrows the heap. The
            // pointer addresses the move-stable young field and follows its
            // replacement value without re-installation.
            {
                let mut roots = Rootset::with_capacity(2);
                roots.push(&mut survivor);
                roots.push(&mut transient);
                heap.gc_minor_roots(&mut roots, None);
            }
            // After each GC the survivor + transient must be intact (deref tripwire).
            assert_churn_intact(&transient, n);
        }

        // A final MAJOR GC over the accumulated old survivors + the live young:
        // both from-spaces are reclaimed and reused. The survivor (every third
        // churn) must still be fully intact afterward.
        {
            let mut roots = Rootset::with_capacity(2);
            roots.push(&mut survivor);
            roots.push(&mut transient);
            heap.gc_major_roots(&mut roots, None);
        }

        // Walk the entire survivor spine: each element is a churn term that must
        // be structurally intact. This is the deep deref that catches any dangling
        // interior pointer the consecutive collections left behind.
        let mut cur = survivor.clone();
        let mut expected_ns: Vec<i64> = (0..ITERS).filter(|n| n % 3 == 0).rev().collect();
        for n in expected_ns.drain(..) {
            let (h, tl) = cur.as_cons().expect("survivor spine cons intact");
            assert_churn_intact(h, n);
            cur = tl.clone();
        }
        assert!(cur.is_nil(), "survivor spine terminates in nil");

        drop(arena);
        std::mem::forget(survivor);
        std::mem::forget(transient);
    }

    /// Arena build, the OTP `need` analogue: a single slot builds one cons spine
    /// far longer than the young default (233), spanning several heap-size table
    /// entries. Two invariants must hold like C BEAM:
    ///
    /// 1. The allocation SUCCEEDS -- the young `Region` rolls a fresh slab on
    ///    demand (`Region::bump`), so a large list never fails for want of
    ///    contiguous heap the way OTP's flat `test_heap N` can. DREAM has no
    ///    flat word-addressable young heap: cons cells bump a slab-list arena,
    ///    boxed terms (tuple/binary/bignum) each own a single `Box`/`Vec`.
    /// 2. After the GC promotes the live spine to old, the limits snap to fit
    ///    the whole live set in ONE shot (`grow_to_fit`, the OTP
    ///    `next_heap_size(MAX(size_before, need), 0)` shape, `erl_gc.c:1462`),
    ///    not a single table step.
    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn gc_minor_arena_grows_to_fit_oversized_live_set() {
        let mut heap = ProcessHeap::new();
        assert_eq!(
            heap.young_limit(),
            INITIAL_HEAP_SIZE,
            "start at the default"
        );
        let arena = install_for_test(&mut heap);

        // One big list `[0, 1, ..., LIVE-1]` built in a single slot: ~4x the
        // young default, jumping several table entries (233 -> 376 -> 610 ->
        // 987 -> 1598). Every cons bumps the arena, which rolls fresh slabs --
        // the large alloc must SUCCEED without a contiguous-heap failure.
        const LIVE: i64 = 1000;
        let mut list = Term::nil();
        for n in (0..LIVE).rev() {
            list = Term::cons(int(n), list);
        }
        assert!(
            heap.young_len() as i64 >= LIVE,
            "the {LIVE}-cell spine bumped the young region (the `need`)"
        );

        // GC with the whole spine rooted: every cell survives, promoted to old.
        {
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut list);
            heap.gc_minor_roots(&mut roots, None);
        }

        // The spine is structurally intact after relocation (deref tripwire).
        let mut cur = list.clone();
        for expect in 0..LIVE {
            let (h, tl) = cur.as_cons().expect("spine cons intact after GC");
            assert_eq!(h.as_int(), Some(expect), "spine element intact");
            cur = tl.clone();
        }
        assert!(cur.is_nil(), "spine terminates in nil");

        // The survivors landed in old; both limits snapped to fit the need in
        // one shot, not a single 233 -> 376 step.
        let live_words = LIVE as usize * 2;
        assert_eq!(heap.old_len(), live_words, "whole spine promoted to old");
        assert!(
            heap.old_limit() > live_words,
            "old_limit ({}) must fit the {live_words}-word live set",
            heap.old_limit()
        );
        assert!(
            heap.young_limit() > live_words,
            "young_limit ({}) must snap to the {live_words}-word need, not step once",
            heap.young_limit()
        );

        drop(arena);
        std::mem::forget(list);
    }

    #[test]
    fn gc_stats_total_helpers() {
        let stats = GcStats {
            young_kept: 3,
            young_dropped: 1,
            old_kept: 2,
            old_dropped: 4,
            elapsed: std::time::Duration::ZERO,
        };
        assert_eq!(stats.total_kept(), 5);
        assert_eq!(stats.total_dropped(), 5);
    }

    // ------------------------------------------------------------------
    // C4 copying-collector S3a -- the scheduler arena seam
    // ------------------------------------------------------------------

    /// `install_arena` sets the calling thread's `current_arena` to this
    /// process's young `Region`; dropping its guard restores the prior context.
    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn install_arena_guard_restores_previous_context() {
        use dreamvm_term::current_arena_ptr;

        // No arena to start.
        assert!(current_arena_ptr().is_null());

        let mut heap = ProcessHeap::new();
        let expected = heap.young_region_ptr();

        // Context-IN: the installed arena is exactly this heap's region.
        let arena = install_for_test(&mut heap);
        assert_eq!(
            current_arena_ptr(),
            expected,
            "install_arena must install this process's own young Region"
        );

        // Context-OUT: dropping restores the no-arena state.
        drop(arena);
        assert!(
            current_arena_ptr().is_null(),
            "the guard must restore the no-arena fallback state"
        );
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn install_arena_guard_clears_context_during_unwind() {
        use dreamvm_term::current_arena_ptr;

        assert!(current_arena_ptr().is_null());
        let mut heap = ProcessHeap::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _arena = install_for_test(&mut heap);
            assert!(!current_arena_ptr().is_null());
            panic!("exercise context-out during unwind");
        }));

        assert!(result.is_err());
        assert!(
            current_arena_ptr().is_null(),
            "unwinding must not leave a dangling process arena installed"
        );
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn dropping_heap_invalidates_a_forgotten_arena_guard() {
        use dreamvm_term::current_arena_ptr;

        assert!(current_arena_ptr().is_null());
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);
        assert!(!current_arena_ptr().is_null());

        // Model an unsafe integration bug. Heap teardown must clear TLS before
        // reclaiming the region even when context-out never runs.
        std::mem::forget(arena);
        drop(heap);
        assert!(current_arena_ptr().is_null());
        assert!(!crate::young_alloc_pressure());

        // A later out-of-slot allocation must take the independent fallback,
        // not dereference the reclaimed process region.
        let fallback = Term::cons(int(1), Term::nil());
        assert_eq!(fallback, Term::cons(int(1), Term::nil()));
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn nested_arena_guards_restore_a_live_previous_heap() {
        use dreamvm_term::current_arena_ptr;

        let mut a = ProcessHeap::with_capacity(1);
        let mut b = ProcessHeap::new();
        let ptr_a = a.young_region_ptr();
        let ptr_b = b.young_region_ptr();

        let arena_a = install_for_test(&mut a);
        let resident = Term::cons(int(7), Term::nil());
        assert!(crate::young_alloc_pressure());
        let arena_b = install_for_test(&mut b);
        assert_eq!(current_arena_ptr(), ptr_b);
        assert!(!crate::young_alloc_pressure());
        drop(arena_b);
        assert_eq!(current_arena_ptr(), ptr_a);
        assert!(crate::young_alloc_pressure());
        drop(arena_a);
        assert!(current_arena_ptr().is_null());
        assert!(!crate::young_alloc_pressure());
        std::mem::forget(resident);
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn nested_arena_guard_refuses_to_restore_a_dropped_heap() {
        use dreamvm_term::current_arena_ptr;

        let mut a = ProcessHeap::new();
        let mut b = ProcessHeap::new();
        let arena_a = install_for_test(&mut a);
        let arena_b = install_for_test(&mut b);

        // Model teardown of the hidden outer context. The inner guard retains
        // only a weak liveness token, so it must fail closed at context-out.
        drop(a);
        drop(arena_b);
        assert!(current_arena_ptr().is_null());
        assert!(!crate::young_alloc_pressure());

        // The already-invalid outer guard is harmless when it eventually drops.
        drop(arena_a);
        assert!(current_arena_ptr().is_null());
    }

    /// Two processes installing their arenas in sequence (the scheduler running
    /// one slot after another on the same thread) each see THEIR OWN region --
    /// the install is per-context, not a global, so cross-process arena
    /// contamination is impossible.
    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn install_arena_is_per_process() {
        use dreamvm_term::current_arena_ptr;

        let mut a = ProcessHeap::new();
        let mut b = ProcessHeap::new();
        let ptr_a = a.young_region_ptr();
        let ptr_b = b.young_region_ptr();
        assert_ne!(ptr_a, ptr_b, "distinct heaps have distinct regions");

        let arena_a = install_for_test(&mut a);
        assert_eq!(current_arena_ptr(), ptr_a);
        drop(arena_a);

        let arena_b = install_for_test(&mut b);
        assert_eq!(current_arena_ptr(), ptr_b);
        drop(arena_b);
    }

    /// C4 flip (C2): with the arena installed, a `Term::cons` BUMPS the
    /// process's young `Region` (the flip is live). A two-cell spine yields two
    /// region cells; the term is a valid cons. (The flip-OFF inert counterpart
    /// the S3a precursor asserted is superseded -- cons now consults the arena.)
    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn installed_arena_bumps_the_region_under_the_flip() {
        let mut heap = ProcessHeap::new();
        let arena = install_for_test(&mut heap);

        // Allocate a two-cell cons spine while the arena is installed.
        let list = Term::cons(int(1), Term::cons(int(2), Term::nil()));

        // The young Region was bumped: two cells (the flip routes cons into the
        // arena). End the context before inspecting the heap.
        drop(arena);
        assert_eq!(
            heap.regions.young.len(),
            2,
            "with the flip ON, a 2-cell spine bumps 2 region cells"
        );
        assert!(matches!(list.view(), ReprView::Cons(..)));
        // The cons cells are arena-owned; forget the term so its (no-op) Drop
        // does not matter and the region owns the cells. The region drops with
        // the heap, freeing the cells' backing memory.
        std::mem::forget(list);
    }

    // ------------------------------------------------------------------
    // fullsweep_after escalation under the SHIPPED arena collector
    //
    // The snapshot collector has `minor_gc_escalates_to_major_when_counter_
    // saturates` + `gc_major_resets_minor_gc_counter` above. The default
    // `unsafe-arena` collector (the binary DREAM actually ships) runs a
    // different minor/major path (`gc_minor_arena` / `gc_major_arena`), so it
    // needs its OWN proof that the `fullsweep_after` wire promotes the (K+1)th
    // collection to a fullsweep and resets the counter.
    //
    // OTP source: `erl_gc.c:800` (minor only while `GEN_GCS(p) < MAX_GEN_GCS(p)`),
    // `:694` (`major = ... || GEN_GCS(p) >= MAX_GEN_GCS(p)`), `:1480` (`GEN_GCS++`
    // after a minor), `:1912` (`GEN_GCS = 0` in `major_collection`).
    // ------------------------------------------------------------------

    /// With `fullsweep_after = K`, the first K `gc_minor` calls stay minor
    /// (the counter climbs 1..=K), and the (K+1)th call is promoted to a
    /// fullsweep that resets the counter to 0 -- the OTP `GEN_GCS(p) >=
    /// MAX_GEN_GCS(p)` escalation, driven through the real arena collector.
    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_minor_gc_escalates_to_major_after_fullsweep_after_minors() {
        const K: u16 = 3;
        let mut heap = ProcessHeap::new();
        heap.set_max_minor_gcs(K);
        let arena = install_for_test(&mut heap);

        // K minor GCs: each one stays minor and bumps the counter.
        for expected in 1..=K {
            // A fresh young allocation each pass so the minor scan has real work.
            let mut transient = Term::cons(int(i64::from(expected)), Term::nil());
            {
                let mut roots = Rootset::with_capacity(1);
                roots.push(&mut transient);
                heap.gc_minor_roots(&mut roots, None);
            }
            assert_eq!(
                heap.minor_gc_count, expected,
                "the {expected}th minor GC must stay minor (counter climbs)"
            );
            std::mem::forget(transient);
        }

        // The (K+1)th call: counter == K >= max == K, so it escalates to a
        // fullsweep, which resets the counter to 0.
        let mut transient = Term::cons(int(99), Term::nil());
        {
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut transient);
            heap.gc_minor_roots(&mut roots, None);
        }
        assert_eq!(
            heap.minor_gc_count, 0,
            "the (K+1)th collection must be promoted to a fullsweep and reset the counter"
        );
        drop(arena);
        std::mem::forget(transient);
    }

    /// `fullsweep_after = 0` makes EVERY collection a fullsweep: the very first
    /// `gc_minor` call sees `0 >= 0` and escalates, never advancing the counter.
    /// OTP: `process_flag(fullsweep_after, 0)` -> `MAX_GEN_GCS(p) == 0`, so
    /// `GEN_GCS(p) >= MAX_GEN_GCS(p)` holds on the first GC (`erl_gc.c:800`).
    #[test]
    #[cfg(feature = "unsafe-arena")]
    fn arena_fullsweep_after_zero_makes_every_gc_a_fullsweep() {
        let mut heap = ProcessHeap::new();
        heap.set_max_minor_gcs(0);
        let arena = install_for_test(&mut heap);

        for _ in 0..3 {
            let mut transient = Term::cons(int(7), Term::nil());
            {
                let mut roots = Rootset::with_capacity(1);
                roots.push(&mut transient);
                heap.gc_minor_roots(&mut roots, None);
            }
            assert_eq!(
                heap.minor_gc_count, 0,
                "with fullsweep_after=0 every collection is a fullsweep; counter never climbs"
            );
            std::mem::forget(transient);
        }
        drop(arena);
    }

    /// `fullsweep_after = 0` snapshot-collector counterpart: the reference
    /// build must agree that N=0 forces a fullsweep on the first GC.
    #[test]
    #[cfg(not(feature = "unsafe-arena"))]
    fn fullsweep_after_zero_makes_every_gc_a_fullsweep() {
        let mut heap = ProcessHeap::new();
        heap.set_max_minor_gcs(0);

        for _ in 0..3 {
            heap.alloc(int(7));
            heap.gc_minor(&[int(7)], None);
            assert_eq!(
                heap.minor_gc_count, 0,
                "with fullsweep_after=0 every collection is a fullsweep; counter never climbs"
            );
        }
    }

    #[cfg(all(feature = "test-observability", not(feature = "unsafe-arena")))]
    #[test]
    fn snapshot_gc_observation_counts_requests_passes_roots_and_words_exactly() {
        use crate::{GcObservationSnapshot, reset_gc_observation, take_gc_observation};

        reset_gc_observation();
        let mut heap = ProcessHeap::new();
        heap.set_max_minor_gcs(1);

        let old_live = Term::cons(int(1), Term::nil());
        let old_dead = Term::cons(int(2), Term::nil());
        heap.alloc(old_live.clone());
        heap.alloc(old_dead.clone());
        heap.alloc(Term::cons(int(3), Term::nil()));
        heap.gc_minor(&[old_live.clone(), old_dead], None);

        let young_live = Term::cons(int(4), Term::nil());
        heap.alloc(young_live.clone());
        heap.gc_minor(&[old_live.clone(), young_live.clone()], None);
        heap.gc_major(&[old_live.clone(), young_live], None);
        heap.hibernate(&[old_live], None);

        assert_eq!(
            take_gc_observation(),
            GcObservationSnapshot {
                minor_requests: 2,
                major_requests: 1,
                hibernate_requests: 1,
                minor_escalations: 1,
                minor_passes: 1,
                major_full_sweep_passes: 3,
                root_slots_presented: 7,
                young_kept_words: 12,
                young_dropped_words: 4,
                old_kept_words: 2,
                old_dropped_words: 2,
                minor_promoted_words: 4,
                major_evacuated_words: 10,
            }
        );
        assert_eq!(take_gc_observation(), GcObservationSnapshot::default());

        heap.gc_major(&[], None);
        reset_gc_observation();
        assert_eq!(take_gc_observation(), GcObservationSnapshot::default());
    }

    #[cfg(all(feature = "test-observability", feature = "unsafe-arena"))]
    #[test]
    fn arena_gc_observation_counts_requests_passes_roots_and_words_exactly() {
        use crate::{GcObservationSnapshot, reset_gc_observation, take_gc_observation};
        use dreamvm_term::{
            TermConsStorage, reset_term_storage_observation, take_term_storage_observation,
        };

        reset_gc_observation();
        reset_term_storage_observation();
        let mut heap = ProcessHeap::new();
        heap.set_max_minor_gcs(1);
        let arena = install_for_test(&mut heap);

        let mut old_live = Term::cons(int(1), Term::nil());
        let mut old_dead = Term::cons(int(2), Term::nil());
        let initial_dead = Term::cons(int(3), Term::nil());
        {
            let mut roots = Rootset::with_capacity(2);
            roots.push(&mut old_live);
            roots.push(&mut old_dead);
            heap.gc_minor_roots(&mut roots, None);
        }

        let mut young_live = Term::cons(int(4), Term::nil());
        {
            let mut roots = Rootset::with_capacity(2);
            roots.push(&mut old_live);
            roots.push(&mut young_live);
            heap.gc_minor_roots(&mut roots, None);
        }
        {
            let mut roots = Rootset::with_capacity(2);
            roots.push(&mut old_live);
            roots.push(&mut young_live);
            heap.gc_major_roots(&mut roots, None);
        }
        {
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut old_live);
            heap.hibernate_roots(&mut roots, None);
        }

        assert_eq!(
            take_gc_observation(),
            GcObservationSnapshot {
                minor_requests: 2,
                major_requests: 1,
                hibernate_requests: 1,
                minor_escalations: 1,
                minor_passes: 1,
                major_full_sweep_passes: 3,
                root_slots_presented: 7,
                young_kept_words: 12,
                young_dropped_words: 4,
                old_kept_words: 2,
                old_dropped_words: 2,
                minor_promoted_words: 4,
                major_evacuated_words: 10,
            }
        );
        assert_eq!(take_gc_observation(), GcObservationSnapshot::default());
        let term_storage = take_term_storage_observation();
        assert_eq!(
            term_storage.cons_allocations[TermConsStorage::ProcessRegion.index()],
            11,
            "four constructor cells plus seven GC survivor bumps"
        );

        {
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut old_live);
            heap.gc_major_roots(&mut roots, None);
        }
        reset_gc_observation();
        assert_eq!(take_gc_observation(), GcObservationSnapshot::default());

        drop(arena);
        std::mem::forget(old_live);
        std::mem::forget(old_dead);
        std::mem::forget(initial_dead);
        std::mem::forget(young_live);
    }
}
