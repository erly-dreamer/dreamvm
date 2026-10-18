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
mod scope_build;
use scope_build::CohortRootProjection;
pub use scope_build::{
    OffVmOwnedTermBuildFailure, OffVmQualifiedOwnedTermBuildFailure,
    OffVmRecoverableOwnedTermBuildFailure, PreparedProcessRegionConsBuild,
    PreparedProcessRegionRecordBuild, PreparedProcessRegionRootlessPidBuild,
    PreparedProcessRegionTermTailBuild, PreparedProcessRegionTermTailBuildTransfer,
    ProcessBuiltTerm, ProcessBuiltTermCohort, ProcessBuiltTermCohortIter,
    ProcessBuiltTupleProjectionRejection, ProcessGraphCopyCommitLoan,
    ProcessRecoverableOwnedTermBuildFailure, ProcessRecoverableOwnedTermInstallFailure,
    ProcessRegionConsBuildAttempt, ProcessRegionConsBuildFailure, ProcessRegionConsGrowthFailure,
    ProcessRegionFragmentInstallPreparationFailure, ProcessRegionMapUpdatePointAttempt,
    ProcessRegionMapUpdatePointCommit, ProcessRegionModuleLiteralBatchInstaller,
    ProcessRegionModuleLiteralTermBuildCommit, ProcessRegionModuleLiteralTermBuildInstaller,
    ProcessRegionModuleLiteralTermBuildPreparationFailure, ProcessRegionOwnedTermCohortInstaller,
    ProcessRegionOwnedTermImportBatchInstaller, ProcessRegionOwnedTermInstaller,
    ProcessRegionOwnedTermTermBuildInstaller, ProcessRegionOwnedTermTermBuildPreparationFailure,
    ProcessRegionRecordBuildAttempt, ProcessRegionRecordBuildFailure,
    ProcessRegionRecoverableOwnedTermTermBuildInstaller, ProcessRegionRootlessPidBuildAttempt,
    ProcessRegionRootlessPidBuildFailure, ProcessRegionRootlessTermBuildPreparationFailure,
    ProcessRegionTermBuildCommit, ProcessRegionTermBuildPreparationFailure,
    ProcessRegionTermBuilder, ProcessRegionTermTailBuildAttempt, ProcessRegionTermTailBuildFailure,
    ProcessRegionTermTailInventoryFailure, ProcessRegionWritableAppendCommit,
    ProcessRegionWritableAppendFailure, ProcessRegionWritableAppendInstaller,
    ProcessRegionWritableAppendPreparationFailure,
};
mod collection;
pub use collection::{
    ProcessRegionCollectionFailure, ProcessRegionPostCollection, ProcessRegionRootAdmission,
    ProcessRegionYieldingMapSnapshotPostCollection,
    ProcessRegionYieldingSemanticPairPostCollection,
};
mod scope_install;
pub use scope_install::{
    ProcessRegionFragmentInstallCommit, ProcessRegionFragmentInstaller,
    ProcessRegionModuleLiteralBatchInstallCommit,
    ProcessRegionModuleLiteralBatchInstallPreparationFailure,
    ProcessRegionOwnedTermCohortInstallCommit,
    ProcessRegionOwnedTermCohortInstallPreparationFailure,
    ProcessRegionOwnedTermImportBatchInstallPreparationFailure,
    ProcessRegionOwnedTermInstallPreparationFailure,
};
mod scope_detach;
use scope_detach::ProcessOwnedTermCohortProjection;
pub use scope_detach::{
    OwnedTermFanout, OwnedTermFanoutIntoIter, ProcessDetachedIoReplyShape,
    ProcessDetachedTermBuildFailure, ProcessDetachedTermDetachFailure,
    ProcessOwnedTermCohortDetachCancellation, ProcessOwnedTermCohortDetachFailure,
    ProcessOwnedTermCohortDetachProgress, ProcessOwnedTermCohortDetachSession,
    ProcessOwnedTermCohortDetachSessionTransfer, ProcessOwnedTermDetachFailure,
    ProcessOwnedTermFanoutDetachFailure, ProcessOwnedTupleElementDetachFailure,
    ReplacementOwnerExitFanoutFailure, ReplacementOwnerExitFanoutRejection,
    fanout_replacement_owner_exit_reason,
};
mod sizing;
pub use sizing::{
    BIN_VH_MIN_SIZE, DEFAULT_MAX_MINOR_GCS, INITIAL_HEAP_SIZE, full_collection_max_heap_block,
    heap_sizes_slice, next_bin_vheap_size_with_floor,
};
use sizing::{
    MaxHeapCollectionSizing, MaxHeapSizeLimits, ProcessBinaryVHeapPolicy,
    RegionSetCollectionPolicy, adjust_after_fullsweep, grow_to_fit,
    hibernate_region_set_young_limit, old_binary_vheap_is_full, size_limits_after_minor,
    size_max_heap_limits_after_region_collection,
};
mod owner_transfer;
pub use owner_transfer::{
    ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
    ProcessOwnedTermCohortDetachSessionOwnerTransferStorage,
};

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
mod process_heap_owner_transfer_tests;

#[cfg(test)]
mod guarded_owned_cohort_tests;

#[cfg(test)]
mod bounded_cons_process_facade_tests;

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
mod get_map_elements_selection_tests;

#[cfg(test)]
mod off_vm_owned_plan_tests;

#[cfg(test)]
mod provided_stacktrace_normalization_tests;

#[cfg(test)]
mod replacement_owner_exit_fanout_tests;

use dreamvm_term::{
    AtomIndex, AtomResolver, DetachedTerm, ExecutionWord, ExecutionWordError, LexicalTermClass,
    ModuleLiteralTermBuildPreparationRejection, ModuleLiteralValueBatchPreparationRejection,
    OwnedBitstringBytes, OwnedTerm, OwnedTermCohort, OwnedTermCohortPreparationRejection,
    OwnedTermCohortRejection, OwnedTermImportBatchPreparationRejection,
    OwnedTermInstallPreparationRejection, OwnedTermPublicationRejection,
    OwnedTermTermBuildPreparationRejection, PortableImmediateRejection,
    PreparedGetMapElementsSelectionBatch, PreparedMapUpdateCandidateSemanticWorkspace,
    PreparedMapUpdateResidentSemanticRootNeed, PreparedModuleLiteralTermBuild,
    PreparedModuleLiteralValueBatch, PreparedOwnedTerm, PreparedOwnedTermCohort,
    PreparedOwnedTermImportBatch, PreparedOwnedTermTermBuild, PreparedTermBuild,
    PreparedTermBuildPlan, RegionRootLocus, RegionRootScanIdentity, RegionRootValidationRejection,
    RegionSetCollectionExcludedReachability, RegionSetCollectionKind, RegionSetCollectionRejection,
    RegionSetCollectionRootRange, RegionSetDetachedMailboxCohort, RegionSetDetachedMessageCommit,
    RegionSetDetachedTermDetachRejection, RegionSetFragmentDetachCapacityNeed,
    RegionSetFragmentDetachProgress, RegionSetFragmentDetachRejection,
    RegionSetFragmentDetachReport, RegionSetFragmentDetachSession, RegionSetFragmentInstallFailure,
    RegionSetFragmentInstallReport, RegionSetFragmentInstallVHeapBase,
    RegionSetImportedTermBuildCommit, RegionSetListItem, RegionSetListVisit, RegionSetOwner,
    RegionSetOwnerBuildRejection, RegionSetPersistentMapPairFailure,
    RegionSetPersistentMapSnapshotCheckpoint, RegionSetPersistentMapSnapshotDirection,
    RegionSetPersistentMapSnapshotRole, RegionSetPersistentMapSnapshotStep,
    RegionSetPinnedRootScratch, RegionSetPinnedTerm, RegionSetPinnedTermBatchRejection,
    RegionSetResidentListCell, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
    RegionSetTermRef, RegionSetTermRefRejection, RegionSetWritableAppendMode,
    RegionSetWritableAppendRejection, RegionSetWritableTailFinishRejection, SchedulerTermLease,
    SealedUniqueFragment, TermBuildPlanPreparationRejection, TermBuildRootMap,
    TermBuildRootMapRejection, TermDomainClockRejection,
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
    /// Whether a requested minor collection would run a full sweep: the minor
    /// count reached its limit, or the old generation or promoted binary
    /// virtual heap is full.
    pub minor_escalates: bool,
    /// Whether this heap has completed any collection.
    pub has_collected: bool,
    /// BEAM-visible young heap capacity with selected off-heap mailbox-only
    /// storage removed from RegionSet's physical capacity history.
    pub max_heap_young_limit: usize,
    /// BEAM-visible old heap capacity paired with `max_heap_young_limit`.
    pub max_heap_old_limit: usize,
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

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<ProcessOwnedTermCohortDetachSessionTransfer>();
};

impl ExactSizeIterator for OwnedTermFanoutIntoIter {}

impl std::iter::FusedIterator for OwnedTermFanoutIntoIter {}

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
        let mut admission =
            ProcessRegionRootAdmission::new(self.heap.region_set.root_admission_view(), identity);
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
        let mut admission =
            ProcessRegionRootAdmission::new(self.heap.region_set.root_admission_view(), identity);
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
        let map = *current_map;
        self.try_install_nonmoving_map_point(
            lease,
            update_generation,
            current_map,
            &[map, key, value],
            promotion,
            |region_set| {
                region_set.prepare_map_update_point_receipt(
                    lease,
                    update_generation,
                    0,
                    map,
                    1,
                    key,
                    2,
                    value,
                    hash,
                    route,
                )
            },
        )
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
        let map = *current_map;
        self.try_install_nonmoving_map_point(
            lease,
            update_generation,
            current_map,
            &[map, key],
            None,
            |region_set| {
                region_set.prepare_map_remove_point_receipt(
                    lease,
                    update_generation,
                    0,
                    map,
                    1,
                    key,
                    hash,
                    route,
                )
            },
        )
    }

    /// The shared transaction of the update and remove point installs. Role 0 of
    /// `roots` is the current map, which the commit rewrites in place.
    #[allow(clippy::result_large_err)]
    fn try_install_nonmoving_map_point(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map: &mut ExecutionWord,
        roots: &[ExecutionWord],
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
        prepare_receipt: impl FnOnce(
            &RegionSetOwner,
        ) -> Result<
            dreamvm_term::PreparedMapUpdatePointReceipt,
            dreamvm_term::RegionSetMapUpdatePointRejection,
        >,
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
        if local_roots.try_reserve_exact(roots.len()).is_err()
            || local_roots.capacity() != roots.len()
        {
            return Err(
                ProcessRegionMapUpdatePointFailure::RootScratchAllocationFailure { promotion },
            );
        }
        local_roots.extend_from_slice(roots);
        let receipt = match prepare_receipt(&self.heap.region_set) {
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
        let (rewritten, changed, totals, retirement_incident) = match commit {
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
            rewritten.len(),
            roots.len(),
            "a nonmoving point preserves its exact local role cohort"
        );
        *current_map = rewritten[0];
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
        let mut admission =
            ProcessRegionRootAdmission::new(self.heap.region_set.root_admission_view(), identity);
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
        resolve_atom: impl AtomResolver<Error = ResolveError>,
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
        let mut admission =
            ProcessRegionRootAdmission::new(self.heap.region_set.root_admission_view(), identity);
        let mut roots =
            build(&mut admission).map_err(ProcessRegionPersistentMapPairFailure::Inventory)?;
        drop(admission);
        let root_words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(ProcessRegionPersistentMapPairFailure::RootScratchAllocationFailure)?;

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
        let mut admission =
            ProcessRegionRootAdmission::new(self.heap.region_set.root_admission_view(), identity);
        let (mut roots, post_rewrite) =
            build(&mut admission).map_err(ProcessRegionResidentMapSnapshotFailure::Inventory)?;
        drop(admission);
        let root_words = exact_root_scratch(roots.len(), roots.iter())
            .ok_or(ProcessRegionResidentMapSnapshotFailure::RootScratchAllocationFailure)?;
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
        resolve_atom: impl AtomResolver<Error = ResolveError>,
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
        let mut admission =
            ProcessRegionRootAdmission::new(self.heap.region_set.root_admission_view(), identity);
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
}

/// One move-only payload plus optional live-label Fragment transit.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessDetachedMessageRootBatch {
    commit: RegionSetDetachedMessageCommit,
}

/// Copy a complete root inventory into scratch whose capacity is exactly its
/// length, so a later grow cannot move the words a collection rewrites.
/// `None` is a failed or over-allocated reservation.
fn exact_root_scratch<'a>(
    len: usize,
    roots: impl Iterator<Item = &'a ExecutionWord>,
) -> Option<Vec<ExecutionWord>> {
    let mut root_words = Vec::new();
    root_words.try_reserve_exact(len).ok()?;
    root_words.extend(roots.copied());
    (root_words.capacity() == len).then_some(root_words)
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

impl ExactSizeIterator for ProcessBuiltTermCohortIter {}

use crate::rootset::Rootset;
use crate::stats::GcStats;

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
        resolve_atom: impl AtomResolver<Error = ResolveError>,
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
        resolve_atom: impl AtomResolver<Error = ResolveError>,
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
        resolve_atom: impl AtomResolver<Error = ResolveError>,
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
            minor_escalates: self.minor_escalates_to_major(),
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
            let mut admission = ProcessRegionRootAdmission::new(
                self.region_set.root_admission_view(),
                identity.clone(),
            );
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
    /// [`next_bin_vheap_size_with_floor`]. OTP does not rewrite either live limit in the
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
    /// Decidable from heap state alone, before any collection begins, and
    /// published as [`ProcessHeapObservation::minor_escalates`]. The scheduler
    /// names the collection kind from that field both for the trace tag and for
    /// the sweep it runs, so the two cannot disagree. That is what lets a caller
    /// commit to the collection KIND up front -- OTP tests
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

    /// The current old-generation capacity limit in BEAM heap words.
    ///
    /// Together with `young_limit`, gives `total_heap_size` for
    /// `process_info(Pid, total_heap_size)`.
    pub fn old_limit(&self) -> usize {
        self.old_limit
    }
}
