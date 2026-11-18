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

use dreamvm_term::{
    AtomIndex, AtomResolver, DetachedTerm, ExecutionWord, ExecutionWordError, LexicalTermClass,
    ModuleLiteralTermBuildPreparationRejection, ModuleLiteralValueBatchPreparationRejection,
    OwnedBitstringBytes, OwnedTerm, OwnedTermCohort, OwnedTermCohortPreparation,
    OwnedTermCohortPreparationRejection, OwnedTermCohortRejection,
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
    RegionSetDetachedTermDetachRejection, RegionSetFragmentDetachPreparationFailure,
    RegionSetFragmentDetachProgress, RegionSetFragmentDetachRejection,
    RegionSetFragmentDetachReport, RegionSetFragmentDetachSession, RegionSetFragmentDetachStep,
    RegionSetFragmentInstallFailure, RegionSetFragmentInstallReport,
    RegionSetFragmentInstallVHeapBase, RegionSetFunEnvironmentProjectionRejection,
    RegionSetImportedTermBuildCommit, RegionSetListItem, RegionSetListVisit, RegionSetOwner,
    RegionSetOwnerBuildRejection, RegionSetPersistentMapPairFailure, RegionSetPinnedRootScratch,
    RegionSetPinnedTerm, RegionSetPinnedTermBatchRejection, RegionSetResidentListCell,
    RegionSetTermBuildRejection, RegionSetTermProjectionRejection, RegionSetTermRef,
    RegionSetTermRefRejection, RegionSetWritableAppendMode, RegionSetWritableAppendRejection,
    RegionSetWritableTailFinishRejection, SchedulerTermLease, SealedUniqueFragment,
    SharedRootPublicationRejection, TermBuildPlanPreparationRejection, TermBuildRootMap,
    TermBuildRootMapRejection, TermDomainClockRejection,
};

use crate::rootset::Rootset;
use crate::stats::GcStats;

mod collection;
mod fence;
mod literal_area_scan;
mod scope_dictionary;
pub use collection::{
    ProcessGcScratch, ProcessRegionCollectionAdmission, ProcessRegionCollectionAdmissionStage,
    ProcessRegionCollectionFailure, ProcessRegionCollectionOutcome, ProcessRegionCollectionRequest,
    ProcessRegionDeferredCollection, ProcessRegionLiteralMessageCarrier,
    ProcessRegionLiteralMessageFragmentAccounting, ProcessRegionMaxHeapAdmission,
    ProcessRegionMaxHeapPolicy, ProcessRegionPostCollection, ProcessRegionQueuedFragment,
    ProcessRegionQueuedFragmentKind, ProcessRegionRootAdmission,
    ProcessRegionYieldingMapSnapshotPostCollection,
    ProcessRegionYieldingSemanticPairPostCollection,
};
pub use fence::{ProcessHeapEncodeFence, ProcessHeapEncodeFenceFailure};
pub use literal_area_scan::literal_area_gc_need_check_reductions;
mod owner_transfer;
pub use owner_transfer::{
    ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
    ProcessOwnedTermCohortDetachSessionOwnerTransferStorage,
};
mod scope_build;
pub use scope_build::{
    OffVmOwnedTermBuildFailure, OffVmQualifiedOwnedTermBuildFailure,
    OffVmRecoverableOwnedTermBuildFailure, PreparedProcessRegionRecordBuild,
    PreparedProcessRegionTermTailBuild, PreparedProcessRegionTermTailBuildTransfer,
    PreparedProcessSameOwnerMessageConversion, ProcessBuiltTerm, ProcessBuiltTermCohort,
    ProcessBuiltTermCohortIter, ProcessBuiltTupleProjectionRejection,
    ProcessDetachedReplyBuildFailure, ProcessGraphCopyCommitLoan,
    ProcessLiteralAreaAdmissionCustody, ProcessRecoverableOwnedTermBuildFailure,
    ProcessRecoverableOwnedTermInstallFailure, ProcessRegionBinaryMatchTailBuild,
    ProcessRegionFragmentInstallPreparationFailure, ProcessRegionMapUpdatePointAttempt,
    ProcessRegionMapUpdatePointCommit, ProcessRegionModuleLiteralBatchInstaller,
    ProcessRegionModuleLiteralTermBuildCommit, ProcessRegionModuleLiteralTermBuildInstaller,
    ProcessRegionModuleLiteralTermBuildPreparationFailure, ProcessRegionOwnedTermCohortInstaller,
    ProcessRegionOwnedTermImportBatchInstaller, ProcessRegionOwnedTermInstaller,
    ProcessRegionOwnedTermTermBuildInstaller, ProcessRegionOwnedTermTermBuildPreparationFailure,
    ProcessRegionRecordBuildAttempt, ProcessRegionRecordBuildFailure,
    ProcessRegionRecoverableOwnedTermTermBuildInstaller,
    ProcessRegionRootlessTermBuildPreparationFailure, ProcessRegionTermBuildCommit,
    ProcessRegionTermBuildPreparationFailure, ProcessRegionTermBuilder,
    ProcessRegionTermTailBuildAttempt, ProcessRegionTermTailBuildFailure,
    ProcessRegionTermTailInventoryFailure, ProcessRegionWritableAppendCommit,
    ProcessRegionWritableAppendFailure, ProcessRegionWritableAppendInstaller,
    ProcessRegionWritableAppendPreparationFailure, ProcessSameOwnerMessageConversionAttempt,
    ProcessSameOwnerMessageConversionFailure,
};
mod scope_detach;
pub use scope_detach::{
    OwnedTermFanout, OwnedTermFanoutIntoIter, ProcessDetachedIoReplyShape,
    ProcessDetachedTermBuildFailure, ProcessDetachedTermDetachFailure,
    ProcessOwnedTermCohortDetachCancellation, ProcessOwnedTermCohortDetachFailure,
    ProcessOwnedTermCohortDetachProgress, ProcessOwnedTermCohortDetachSession,
    ProcessOwnedTermCohortDetachSessionTransfer, ProcessOwnedTermCohortDetachStep,
    ProcessOwnedTermDetachFailure, ProcessOwnedTermFanoutDetachFailure,
    ProcessOwnedTupleElementDetachFailure, ProcessSelectedOwnedSendPreparation,
    ProcessSelectedOwnedSendPreparationTransfer, ProcessSelectedSendCopyObservation,
    ReplacementOwnerExitFanoutFailure, ReplacementOwnerExitFanoutRejection,
    fanout_replacement_owner_exit_reason,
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
mod scope_map;
pub use scope_map::{
    PreparedProcessRegionMapUpdatePoint, ProcessRegionMapUpdatePointFailure,
    ProcessRegionMapUpdateSemanticRootFailure, ProcessRegionPersistentMapPairFailure,
    ProcessRegionResidentMapSnapshotFailure, ProcessRegionScalarSnapshotBatchCommit,
};
mod scope_read;
pub use scope_read::{
    PreparedProvidedStacktraceNormalization, ProcessProvidedStacktraceNormalizationFailure,
};
mod sizing;
pub use sizing::OtpHeapGeometry;
pub use sizing::{
    BIN_VH_MIN_SIZE, DEFAULT_MAX_MINOR_GCS, INITIAL_HEAP_SIZE, ProcessRegionCollectionCapacity,
    full_collection_max_heap_extra_words, heap_sizes_slice, minor_collection_exceeds_old_space,
    minor_collection_max_heap_words, next_bin_vheap_size_with_floor,
};
use sizing::{
    MaxHeapCollectionSizing, MaxHeapSizeLimits, ProcessBinaryVHeapPolicy,
    RegionSetCollectionPolicy, old_binary_vheap_is_full,
    size_max_heap_limits_after_region_collection,
};

#[cfg(test)]
mod active_writable_process_facade_tests;
#[cfg(test)]
mod get_map_elements_selection_tests;
#[cfg(test)]
mod guarded_owned_cohort_tests;
#[cfg(test)]
mod off_vm_owned_plan_tests;
#[cfg(test)]
mod process_heap_owner_transfer_tests;
#[cfg(test)]
mod provided_stacktrace_normalization_tests;
#[cfg(test)]
mod replacement_owner_exit_fanout_tests;
#[cfg(test)]
mod semantic_collection_size_tests;
#[cfg(test)]
mod tail_build_process_facade_tests;

#[cfg(test)]
pub(crate) fn with_term_scope_retiring_detach<R>(
    heap: &mut ProcessHeap,
    run: impl for<'scope> FnOnce(
        ProcessTermScope<'scope>,
        &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> R,
) -> R {
    let mut cancellation = None;
    let result = heap.with_term_scope(|scope| run(scope, &mut cancellation));
    if let Some(cancellation) = cancellation {
        assert!(cancellation.retire().is_ok());
    }
    result
}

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

/// Irreversible production RegionSet collection outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetGcCommit {
    /// OTP generation-attributed collection counters.
    pub stats: GcStats,
    /// Semantic OTP reduction debit for an ordinary Minor or Full collection.
    pub reduction_cost: usize,
    /// OTP semantic words reclaimed by this ordinary collection.
    pub reclaimed_words: usize,
    /// An unreachable contained payload panicked while retiring after commit.
    pub retirement_incident: bool,
    /// Graph reachability attributable only to the caller-selected root range.
    pub excluded: RegionSetCollectionExcludedReachability,
    /// Qualified semantic occupied words at the same original collection.
    pub heap_before: dreamvm_term::RegionSetHeapWordObservation,
    pub heap_after: dreamvm_term::RegionSetHeapWordObservation,
    /// Original blocks and prospective block charged by on-heap max-heap checks.
    pub max_heap_words: usize,
}

impl RegionSetGcCommit {
    /// Project the original collection's exact post-GC trace quantities.
    ///
    /// Attachments exclusive to mailbox roots remain outside the process heap
    /// and binary policy in OTP's GC info. The collector already qualified
    /// these facts before publication, so no postcommit root scan is needed.
    #[doc(hidden)]
    #[must_use]
    pub fn gc_trace_observation(&self, current: ProcessHeapObservation) -> ProcessHeapObservation {
        let subtract = |total: usize, excluded: usize| {
            total
                .checked_sub(excluded)
                .expect("excluded trace stock belongs to the committed owner")
        };
        let words = dreamvm_term::RegionSetHeapWordObservation {
            young_words: subtract(
                self.heap_after.young_words,
                self.excluded.young_heap_words_after,
            ),
            young_fragment_words: subtract(
                self.heap_after.young_fragment_words,
                self.excluded.young_fragment_words_after,
            ),
            old_words: subtract(
                self.heap_after.old_words,
                self.excluded.old_heap_words_after,
            ),
            young_survivor_words: subtract(
                self.heap_after.young_survivor_words,
                self.excluded.young_survivor_words_after,
            ),
        };
        let mut observation = current.with_heap_words(words);
        observation.bin_vheap = subtract(
            current.bin_vheap,
            self.excluded.young_binary_policy_words_after,
        );
        observation.bin_old_vheap = subtract(
            current.bin_old_vheap,
            self.excluded.old_binary_policy_words_after,
        );
        observation
    }

    /// Return OTP's semantic reduction cost for a hibernate collection.
    ///
    /// The committed heap census is semantic and can exclude roots selected
    /// only by one collection range. OTP's hibernate path charges the live
    /// heap plus its stopped stack and reserve twice, as
    /// `gc_cost(final_size, final_size)`.
    #[doc(hidden)]
    #[must_use]
    pub fn hibernate_reduction_cost(&self, capacity: ProcessRegionCollectionCapacity) -> usize {
        let heap_after = self
            .heap_after
            .young_words
            .checked_add(self.heap_after.old_words)
            .expect("semantic post-hibernate heap size fits usize");
        let excluded_after = self
            .excluded
            .young_heap_words_after
            .checked_add(self.excluded.old_heap_words_after)
            .expect("excluded post-hibernate heap size fits usize");
        let final_size = heap_after
            .checked_sub(excluded_after)
            .expect("excluded roots are a subset of the committed heap")
            .checked_add(capacity.stack_and_guard_words())
            .expect("semantic hibernate final size fits usize");
        crate::gc_cost(final_size, final_size)
    }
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
    /// Committed young words in the term owner's selected semantic census.
    pub young_len: usize,
    /// Original mature prefix in the same selected units as `young_len`.
    pub young_survivor_len: usize,
    /// Occupied words in the contiguous young block, excluding original fragments.
    pub young_contiguous_len: usize,
    pub old_len: usize,
    /// Complete semantic Message Fragment extent for a qualified process-info
    /// memory snapshot. The ordinary heap observation leaves this at zero.
    pub fragment_words: usize,
    pub bin_vheap: usize,
    pub bin_vheap_size: usize,
    pub bin_old_vheap: usize,
    pub bin_old_vheap_size: usize,
    pub min_bin_vheap_size: usize,
    pub minor_gcs: u16,
    pub max_minor_gcs: u16,
    /// Whether the collection count or promoted binary policy requires Full.
    /// The stopped mature prefix and Old free space are checked separately.
    pub minor_escalates: bool,
    /// Whether this heap has completed any collection.
    pub has_collected: bool,
    /// The same BEAM-semantic young limit used by max-heap admission.
    pub max_heap_young_limit: usize,
    /// BEAM-visible old heap capacity paired with `max_heap_young_limit`.
    pub max_heap_old_limit: usize,
    /// Deferred growth requested by the preceding full collection.
    pub max_heap_grow_after_full: bool,
}

impl ProcessHeapObservation {
    /// Replace the generation and placement quantities with a qualified view.
    ///
    /// Ordinary observations already use the term owner's committed occupancy
    /// stock. Root-filtered observations replace those fields with the exact
    /// reachability delta, without introducing another census or cache.
    #[doc(hidden)]
    #[must_use]
    pub fn with_heap_words(mut self, words: dreamvm_term::RegionSetHeapWordObservation) -> Self {
        self.young_len = words.young_words;
        self.young_contiguous_len = words.contiguous_young_words();
        self.young_survivor_len = words.young_survivor_words;
        self.old_len = words.old_words;
        self
    }
}

#[derive(Clone, Copy)]
enum ProvidedStacktraceFrame {
    Modern(usize),
    LegacyFun([usize; 2]),
    LegacyMfa([usize; 3]),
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
    /// The heap's owner, opened once for this scope.
    region: dreamvm_term::RegionSetSegment<'scope>,
    policy: &'scope mut ProcessHeapPolicy,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// A heap's owner and policy as two separate exclusive borrows.
///
/// The collection and install kernels need both at once. A scope lends them
/// for one call, and the owner guard re-qualifies the scope's storage segment
/// when the call ends.
pub(super) struct HeapParts<'a> {
    pub(super) region_set: &'a mut RegionSetOwner,
    pub(super) policy: &'a mut ProcessHeapPolicy,
}

impl ProcessHeap {
    /// Both halves of this heap, exclusively.
    #[cfg(test)]
    pub(super) fn parts(&mut self) -> HeapParts<'_> {
        HeapParts {
            region_set: &mut self.region_set,
            policy: &mut self.policy,
        }
    }
}

impl ProcessTermScope<'_> {
    /// Run one operation that needs the owner and the policy together.
    pub(super) fn with_parts<R>(&mut self, run: impl FnOnce(&mut HeapParts<'_>) -> R) -> R {
        let mut owner = self.region.owner_mut();
        let mut parts = HeapParts {
            region_set: &mut owner,
            policy: &mut *self.policy,
        };
        run(&mut parts)
    }

    /// Borrow the underlying storage segment without opening or qualifying a
    /// second owner view.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub const fn segment(&self) -> &dreamvm_term::RegionSetSegment<'_> {
        &self.region
    }

    /// Borrow this exact qualified scope for a nested transaction or typed
    /// lender.
    ///
    /// The returned scope shares the same segment and heap policy and cannot
    /// outlive this mutable borrow. It does not open or qualify another owner.
    #[doc(hidden)]
    pub fn reborrow(&mut self) -> ProcessTermScope<'_> {
        ProcessTermScope {
            region: self.region.reborrow(),
            policy: &mut *self.policy,
            _thread_bound: core::marker::PhantomData,
        }
    }

    pub(super) fn prepare_shared_literal_area_admissions(
        &mut self,
        may_admit: bool,
    ) -> Result<Option<scope_build::SharedLiteralAreaAdmissions>, RegionSetFragmentInstallFailure>
    {
        if !may_admit {
            return Ok(None);
        }
        triomphe::Arc::try_new(std::cell::OnceCell::new())
            .map(Some)
            .map_err(|_| RegionSetFragmentInstallFailure {
                rejection: dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure,
                retirement_incident: false,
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

impl ExactSizeIterator for ProcessBuiltTermCohortIter {}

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
    policy: ProcessHeapPolicy,
}

/// Everything about a heap except its storage: the sizing and collection
/// policy a scope updates beside the owner it holds as a segment.
pub(crate) struct ProcessHeapPolicy {
    /// Generation of the yielding holder retaining raw encode traversal.
    encode_fence: Option<core::num::NonZeroU64>,
    /// BEAM-semantic generation capacities used by collection and admission.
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
    /// OTP full-sweep growth request retained until a Full consumes it.
    grow_after_full: bool,
    /// Cumulative semantic words committed by selected construction.
    committed_allocation_words: u64,
    cold_collection_baseline_words: usize,
    // Repeated measured cursor construction needs an ordinary GC budget as
    // well as physical backing. Only unlimited collection sizing uses this
    // floor; max-heap admission always keeps its original policy geometry.
    // The floor is a bounded power of two. Its exponent fits the existing
    // policy padding, preserving the resident control-body size bound.
    young_cursor_heap_floor_shift: u8,
}

#[cfg(target_pointer_width = "64")]
const _: [(); 112] = [(); core::mem::size_of::<ProcessHeap>()];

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
            .region
            .owner()
            .root_scan_identity(lease)
            .map_err(ProcessHeapOwnerTransferFailure::TermDomain)?;
        if !self.identity.same_publication(&identity) {
            return Err(ProcessHeapOwnerTransferFailure::PublicationChanged);
        }
        Ok(())
    }
}

impl ProcessHeapPolicy {
    fn new(initial_young: usize, min_bin_vheap_size: usize) -> Self {
        Self {
            encode_fence: None,
            max_heap_limits: MaxHeapSizeLimits {
                young: initial_young,
                old: 0,
            },
            binary_vheap_policy: ProcessBinaryVHeapPolicy::new(min_bin_vheap_size),
            minor_gc_count: 0,
            max_minor_gcs: DEFAULT_MAX_MINOR_GCS,
            has_collected: false,
            grow_after_full: false,
            committed_allocation_words: 0,
            cold_collection_baseline_words: 0,
            young_cursor_heap_floor_shift: 0,
        }
    }

    fn young_cursor_heap_floor(&self) -> usize {
        if self.young_cursor_heap_floor_shift == 0 {
            0
        } else {
            1_usize << self.young_cursor_heap_floor_shift
        }
    }

    /// Cumulative committed construction words, excluding collection relocation.
    fn committed_allocation_words(&self) -> u64 {
        self.committed_allocation_words
    }

    fn account_constructed_words(&mut self, words: usize) {
        self.committed_allocation_words = self
            .committed_allocation_words
            .saturating_add(u64::try_from(words).unwrap_or(u64::MAX));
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

    fn set_max_minor_gcs(&mut self, n: u16) {
        self.max_minor_gcs = n;
    }

    fn binary_old_vheap_full(&self) -> bool {
        old_binary_vheap_is_full(
            self.bin_old_vheap(),
            self.binary_vheap_policy.bin_old_vheap_sz,
        )
    }

    fn bin_vheap(&self) -> usize {
        self.binary_vheap_policy.bin_vheap
    }

    fn bin_vheap_size(&self) -> usize {
        self.binary_vheap_policy.bin_vheap_sz
    }

    fn bin_old_vheap(&self) -> usize {
        self.binary_vheap_policy.bin_old_vheap
    }

    fn bin_old_vheap_size(&self) -> usize {
        self.binary_vheap_policy.bin_old_vheap_sz
    }

    fn set_min_bin_vheap_size(&mut self, words: usize) -> usize {
        let prior = self.binary_vheap_policy.min_bin_vheap_size;
        self.binary_vheap_policy = self.binary_vheap_policy.with_minimum(words);
        prior
    }

    fn old_full(&self, region: &RegionSetOwner) -> bool {
        self.max_heap_limits.old != 0
            && region.heap_word_observation().old_words >= self.max_heap_limits.old
    }

    fn minor_escalates_to_major(&self) -> bool {
        self.minor_gc_count >= self.max_minor_gcs || self.binary_old_vheap_full()
    }

    fn observation(
        &self,
        region: &RegionSetOwner,
        words: dreamvm_term::RegionSetHeapWordObservation,
        cold_words: usize,
    ) -> ProcessHeapObservation {
        let cold_allocation_words = cold_words.saturating_sub(self.cold_collection_baseline_words);
        let minor_escalates = self.minor_escalates_to_major();
        ProcessHeapObservation {
            allocated_backing_bytes: region.published_backing_requested_bytes(),
            young_limit: self.max_heap_limits.young,
            cold_allocation_words,
            cold_allocation_pressure: cold_allocation_words > self.max_heap_limits.young,
            old_limit: self.max_heap_limits.old,
            young_len: words.young_words,
            young_survivor_len: words.young_survivor_words,
            young_contiguous_len: words.contiguous_young_words(),
            old_len: words.old_words,
            fragment_words: 0,
            bin_vheap: self.bin_vheap(),
            bin_vheap_size: self.bin_vheap_size(),
            bin_old_vheap: self.bin_old_vheap(),
            bin_old_vheap_size: self.bin_old_vheap_size(),
            min_bin_vheap_size: self.binary_vheap_policy.min_bin_vheap_size,
            minor_gcs: self.minor_gc_count,
            max_minor_gcs: self.max_minor_gcs,
            minor_escalates,
            has_collected: self.has_collected,
            max_heap_young_limit: self.max_heap_limits.young,
            max_heap_old_limit: self.max_heap_limits.old,
            max_heap_grow_after_full: self.grow_after_full,
        }
    }
}

impl ProcessHeap {
    /// Return the list of live refc binaries for `process_info(Pid, binary)`.
    #[doc(hidden)]
    #[must_use]
    pub fn collect_live_binary_process_info(&self) -> Vec<(usize, usize, usize)> {
        self.region_set.collect_live_binary_process_info()
    }

    /// Cumulative committed construction words, excluding collection relocation.
    #[must_use]
    pub fn committed_allocation_words(&self) -> u64 {
        self.policy.committed_allocation_words()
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
        self.policy.set_max_minor_gcs(n);
    }

    /// Whether promoted binary payload has reached its limit, forcing the next
    /// collection to be major rather than minor.
    ///
    /// OTP expresses this as the `bin_old_vheap_sz > bin_old_vheap` term of its
    /// minor-collection condition; a minor cannot reclaim promoted payload, so
    /// once the old virtual heap is full only a fullsweep frees it.
    pub fn binary_old_vheap_full(&self) -> bool {
        self.policy.binary_old_vheap_full()
    }

    /// Accumulated young off-heap binary payload, in words (`bin_vheap_size`).
    ///
    /// The process-owned binary virtual-heap policy carries this counter.
    pub fn bin_vheap(&self) -> usize {
        self.policy.bin_vheap()
    }

    /// Young binary virtual-heap limit, in words (`bin_vheap_block_size`).
    pub fn bin_vheap_size(&self) -> usize {
        self.policy.bin_vheap_size()
    }

    /// Promoted off-heap binary payload, in words (`bin_old_vheap_size`).
    ///
    /// See [`bin_vheap`][Self::bin_vheap] for the process-owned policy.
    pub fn bin_old_vheap(&self) -> usize {
        self.policy.bin_old_vheap()
    }

    /// Promoted binary virtual-heap limit, in words
    /// (`bin_old_vheap_block_size`).
    pub fn bin_old_vheap_size(&self) -> usize {
        self.policy.bin_old_vheap_size()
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
        self.policy.set_min_bin_vheap_size(words)
    }

    /// Whether the old generation has reached its current size limit.
    ///
    /// Minor can still proceed when the original mature prefix is empty.
    ///
    /// `old_limit == 0` means the old heap is unallocated (OTP's `OLD_HEAP ==
    /// NULL` at spawn, before any tenuring); an unallocated old gen is never
    /// full. Minor allocates an Old block only when the mature prefix is
    /// nonempty; an empty prefix without an Old block falls back to Full.
    pub fn old_full(&self) -> bool {
        self.policy.old_full(&self.region_set)
    }

    /// Whether the collection count or promoted binary policy requires Full.
    ///
    /// The caller also checks the stopped mature prefix against available Old
    /// space, as in OTP `erl_gc.c::minor_collection`.
    ///
    /// The binary term mirrors OTP's `bin_old_vheap_sz > bin_old_vheap` minor
    /// precondition: a minor pass cannot reclaim promoted payload, so once the
    /// promoted virtual heap is full only a fullsweep releases it.
    pub fn minor_escalates_to_major(&self) -> bool {
        self.policy.minor_escalates_to_major()
    }

    /// Number of minor GCs performed since the last major GC.
    ///
    /// Exposed for `process_info(Pid, garbage_collection)` which returns
    /// `[{minor_gcs, N}, ...]`. Resets to zero after every major (full-sweep)
    /// collection, matching OTP's `GEN_GCS` counter.
    pub fn minor_gc_count(&self) -> u16 {
        self.policy.minor_gc_count
    }

    /// The maximum number of minor GCs before a forced major sweep.
    ///
    /// Exposed for `process_info(Pid, garbage_collection)` `fullsweep_after`
    /// key. Matches the value written by `set_max_minor_gcs` / the
    /// `fullsweep_after` process flag. Default is `u16::MAX`.
    pub fn max_minor_gcs(&self) -> u16 {
        self.policy.max_minor_gcs
    }

    /// The current young-generation capacity limit in BEAM heap words.
    ///
    /// Closest analogue to OTP's `HEAP_SIZE(rp)` = `rp->hend - rp->heap`:
    /// the allocated capacity of the young heap. Exposed for
    /// `process_info(Pid, heap_size)`.
    pub fn young_limit(&self) -> usize {
        self.policy.max_heap_limits.young
    }

    /// The current old-generation capacity limit in BEAM heap words.
    ///
    /// Together with `young_limit`, gives `total_heap_size` for
    /// `process_info(Pid, total_heap_size)`.
    pub fn old_limit(&self) -> usize {
        self.policy.max_heap_limits.old
    }

    /// Return the current OTP heap geometry for this process heap.
    #[must_use]
    pub fn otp_geometry(&self, stack_used: usize, fragment_words: usize) -> OtpHeapGeometry {
        OtpHeapGeometry::new(
            self.young_limit(),
            self.old_limit(),
            self.young_len(),
            stack_used,
            self.old_len(),
            fragment_words,
        )
    }

    fn observe_fields(&self) -> ProcessHeapObservation {
        self.policy.observation(
            &self.region_set,
            self.region_set.heap_word_observation(),
            self.region_set.occupied_cold_record_words(),
        )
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
        Self::build_off_vm_owned_plan_with_scratch(&mut None, lease, owned, plan, resolve_atom)
    }

    /// Build an immutable result using a reusable private, root-free heap.
    ///
    /// The cache is empty of values between calls. Resource retirement remains
    /// proportional to the cold records. Clearing the previous direct live
    /// prefix preserves canonical vacant tails without clearing spare capacity.
    /// All published scratch backing, including cold directory capacity,
    /// is bounded, so an unusually large build is not retained indefinitely.
    ///
    /// # Errors
    /// Returns the original retry recipe before commit, or a fatal outcome
    /// after an irreversible install or publication failure.
    ///
    /// # Panics
    /// Panics if the supplied heap has an active encode fence or a private
    /// transaction violates its custody invariants.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "retry preserves the exact owned roles and plan without allocating"
    )]
    pub fn build_off_vm_owned_plan_with_scratch<ResolveError>(
        scratch: &mut Option<Self>,
        lease: &SchedulerTermLease,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<(OwnedTerm, bool), OffVmQualifiedOwnedTermBuildFailure<ResolveError>> {
        use core::convert::Infallible;

        let mut heap = match scratch.take() {
            Some(heap) => heap,
            None => match Self::new_in_term_domain(lease) {
                Ok(heap) => heap,
                Err(_) => {
                    return Err(OffVmQualifiedOwnedTermBuildFailure {
                        retirement_incident: false,
                        preparation: None,
                        outcome: OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan },
                    });
                }
            },
        };
        if let Err(rejection) = heap.region_set.validate_term_publication(lease) {
            *scratch = Some(heap);
            return Err(OffVmQualifiedOwnedTermBuildFailure {
                retirement_incident: false,
                preparation: Some(
                    ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(rejection),
                ),
                outcome: OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan },
            });
        }
        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let mut detach_retirement = None;
        let result = heap.with_term_scope(|mut scope| {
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
                        retirement_incident: false,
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
            match installer.build_owned(&mut detach_retirement) {
                Ok((built, _objects, _words, retirement_incident)) => {
                    Ok((built, retirement_incident))
                }
                Err(ProcessRecoverableOwnedTermBuildFailure::Install {
                    owned,
                    plan,
                    failure,
                }) => Err(Self::off_vm_install_failure(owned, plan, failure)),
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
                    retirement_incident,
                    preparation: None,
                    outcome: OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident,
                    },
                }),
            }
        });
        let (reusable, reset_incident) = heap
            .reset_for_scratch_build(lease)
            .expect("the original live lease still qualifies its private scratch heap");
        const MAX_SCRATCH_BACKING_BYTES: usize = 16_384 * core::mem::size_of::<ExecutionWord>();
        if reusable
            && heap.region_set.published_backing_requested_bytes() <= MAX_SCRATCH_BACKING_BYTES
        {
            *scratch = Some(heap);
        }
        let result = match result {
            Ok((built, incident)) => Ok((built, incident || reset_incident)),
            Err(mut failure) => {
                failure.retirement_incident |= reset_incident;
                if let OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
                } = &mut failure.outcome
                {
                    *retirement_incident |= reset_incident;
                } else {
                    assert!(
                        !reset_incident,
                        "a refused scratch build publishes no cold owners"
                    );
                }
                Err(failure)
            }
        };
        if let Some(cancellation) = detach_retirement
            && let Err(payload) = cancellation.retire()
        {
            core::mem::forget(payload);
            // A cancellation incident is terminal even if the immutable result
            // was already prepared. Its owners retire under the same boundary.
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(result)))
            {
                core::mem::forget(payload);
            }
            return Err(OffVmQualifiedOwnedTermBuildFailure {
                retirement_incident: true,
                preparation: None,
                outcome: OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident: true,
                },
            });
        }
        result
    }

    fn off_vm_install_failure<ResolveError>(
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
        failure: RegionSetFragmentInstallFailure,
    ) -> OffVmQualifiedOwnedTermBuildFailure<ResolveError> {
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
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owner)))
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
            OffVmQualifiedOwnedTermBuildFailure {
                retirement_incident,
                preparation: None,
                outcome: OffVmRecoverableOwnedTermBuildFailure::Fatal {
                    retirement_incident,
                },
            }
        } else {
            OffVmQualifiedOwnedTermBuildFailure {
                retirement_incident: failure.retirement_incident,
                preparation: None,
                outcome: OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan },
            }
        }
    }

    fn reset_for_scratch_build(
        &mut self,
        lease: &SchedulerTermLease,
    ) -> Result<(bool, bool), TermDomainClockRejection> {
        assert!(
            self.policy.encode_fence.is_none(),
            "scratch construction has no resident encoder"
        );
        let reset = self.region_set.reset_for_scratch_build(lease)?;
        self.policy = ProcessHeapPolicy::new(INITIAL_HEAP_SIZE, BIN_VH_MIN_SIZE);
        Ok(reset)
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
        let mut detach_retirement = None;
        let result = heap.with_term_scope(|mut scope| {
            scope
                .prepare_term_build(lease, plan, root_map, resolve_atom, |_admission| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .map_err(OffVmOwnedTermBuildFailure::Preparation)?
                .build_detached(&mut detach_retirement)
                .map_err(|failure| match failure {
                    ProcessDetachedTermBuildFailure::Build(failure) => {
                        OffVmOwnedTermBuildFailure::Build(failure)
                    }
                    ProcessDetachedTermBuildFailure::Detach(failure) => {
                        OffVmOwnedTermBuildFailure::Detach(failure)
                    }
                })
        });
        if let Some(cancellation) = detach_retirement
            && let Err(payload) = cancellation.retire()
        {
            std::panic::resume_unwind(payload);
        }
        let (detached, _objects, _words, retirement_incident) = result?;
        let owned = detached
            .into_owned()
            .map_err(OffVmOwnedTermBuildFailure::Publication)?;
        Ok((owned, retirement_incident))
    }

    /// Build one zero-root off-VM [`OwnedTerm`] directly through [`YoungCursor`]
    /// with explicit initial young and cold capacities, bypassing
    /// [`PreparedTermBuildPlan`].
    ///
    /// # Errors
    /// Returns the owner-retirement incident flag when construction,
    /// detachment, or cancellation fails.
    #[doc(hidden)]
    pub fn build_off_vm_young_term(
        lease: &SchedulerTermLease,
        young_capacity: usize,
        cold_capacity: usize,
        build: impl FnOnce(
            &mut dreamvm_term::YoungCursor<'_>,
        ) -> Result<ExecutionWord, dreamvm_term::YoungAllocError>,
    ) -> Result<(OwnedTerm, bool), bool> {
        let Ok(region_set) =
            RegionSetOwner::new_with_capacity(lease, young_capacity, cold_capacity)
        else {
            return Err(false);
        };
        let mut heap = Self {
            region_set,
            policy: ProcessHeapPolicy::new(young_capacity.max(INITIAL_HEAP_SIZE), BIN_VH_MIN_SIZE),
        };
        let mut detach_retirement: Option<ProcessOwnedTermCohortDetachCancellation> = None;
        let result = heap.with_term_scope(|mut scope| {
            let root = scope
                .with_young_cursor(build)
                .map_err(|_| false)?
                .ok_or(false)?;
            let mut fragment_retirement = None;
            let detached =
                scope
                    .region
                    .owner_mut()
                    .detach_term(lease, root, &mut fragment_retirement);
            if let Some(detach) = fragment_retirement {
                detach_retirement =
                    Some(ProcessOwnedTermCohortDetachCancellation::from_fragment_detach(detach));
            }
            let detached = detached.result.map_err(|_| false)?;
            let owned = detached.into_owned().map_err(|_| false)?;
            Ok(owned)
        });
        let retirement_incident = if let Some(cancellation) = detach_retirement
            && let Err(payload) = cancellation.retire()
        {
            core::mem::forget(payload);
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(result)))
            {
                core::mem::forget(payload);
            }
            return Err(true);
        } else {
            false
        };
        result.map(|owned| (owned, retirement_incident))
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
            policy: ProcessHeapPolicy::new(initial_young, min_bin_vheap_size),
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
        let Self { region_set, policy } = self;
        let mut state = dreamvm_term::RegionSetSegmentState::default();
        run(ProcessTermScope {
            region: region_set.open_segment(&mut state),
            policy,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Current young-generation occupancy in the committed semantic census.
    ///
    /// The term owner maintains the census at publication boundaries. Its
    /// selected cold families follow the same contract as heap observations.
    pub fn young_len(&self) -> usize {
        self.region_set.heap_word_observation().young_words
    }

    /// Current old-generation occupancy; see [`young_len`](Self::young_len).
    pub fn old_len(&self) -> usize {
        self.region_set.heap_word_observation().old_words
    }
}
