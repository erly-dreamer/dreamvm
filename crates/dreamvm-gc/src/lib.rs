//! Per-process heap management and generational garbage collection for DREAM.
//!
//! Collect a process's young generation to reclaim short-lived terms and
//! promote survivors, or run a full sweep to compact both generations into one
//! fresh young heap. Each process owns a [`ProcessHeap`]; a collection pauses
//! only that process while sibling processes and scheduler threads keep
//! running. The crate performs no I/O and has no async-runtime dependency.
//!
//! Most application authors do not use this crate directly. The `dreamvm`
//! runtime drives collection through the scheduler and gathers roots at each
//! collection point; application code uses the `dreamvm-native` facade.
//! `dreamvm-gc` is for runtime integrations that own exact process roots and a
//! scheduler collection boundary.
//!
//! # Collection boundary
//!
//! The selected runtime gathers a complete [`Rootset`] of mutable execution
//! words and lends it to the process's sole RegionSet collection transaction.
//!
//! # Background
//!
//! DREAM mirrors OTP's per-process generational collector. Each process owns a
//! young and an old generation. Allocation lands in young; a minor collection
//! promotes survivors to old; a major collection compacts both generations into
//! fresh young space and discards old space; hibernate runs a major collection
//! and then shrinks the heap to its minimum footprint. Collection runs
//! synchronously in the process's scheduler slot, so it is stop-the-world for
//! that one process only. Heap sizing follows OTP's pinned 64-bit growth table:
//! a 233-word initial heap (`H_DEFAULT_SIZE`), Fibonacci-plus growth through
//! `erts_next_heap_size`, and `u16::MAX` minor collections before a forced
//! major sweep.
//!
//! # Main entry points
//!
//! - [`ProcessHeap`]: per-process young and old generations, with minor,
//!   major, and hibernate collection methods.
//! - [`Rootset`]: the complete set of mutable term slots a collection traces
//!   from.
//! - [`GcStats`] and [`gc_cost`]: per-pass and VM-aggregate collection
//!   accounting.
//! - [`heap_sizes_slice`] and [`next_bin_vheap_size_with_floor`]: OTP's heap-size growth table and
//!   binary-vheap rounding.
//!
//! # Related crates
//!
//! `dreamvm-term` provides the execution-word and RegionSet storage that this
//! crate collects. The `dreamvm`
//! runtime wires [`ProcessHeap`] into the scheduler; `dreamvm-native` exposes
//! the resulting process model to applications.
//!
//! # Runtime stance and limitations
//!
//! Sans-I/O and runtime-neutral: the crate collects process-owned execution
//! words with no socket, scheduler, or async-runtime dependency.
//!
//! [`ProcessHeap`] owns the B5 RegionSet for every feature composition.
//! `test-observability` exposes caller-thread reset/take operations for exact
//! collection counters without changing collection policy.
//!
//! This crate does not own atom lifetime, cross-process message copying,
//! VM-level resource caps, concurrent or incremental collection, or JIT stack
//! maps.

#![forbid(unsafe_code)]
#[cfg(all(test, target_pointer_width = "64"))]
mod execution_word_proof;
mod heap;
mod node_accounting;
#[cfg(feature = "test-observability")]
mod observability;
mod rootset;
mod stats;

#[doc(hidden)]
pub use heap::literal_area_gc_need_check_reductions;
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub use heap::test_arm_process_region_term_build_retirement_incident;
pub use heap::{
    BIN_VH_MIN_SIZE, DEFAULT_MAX_MINOR_GCS, INITIAL_HEAP_SIZE, OtpHeapGeometry, ProcessHeap,
    ProcessHeapEncodeFence, ProcessHeapEncodeFenceFailure, ProcessHeapObservation,
    ProcessHeapOwnerInstallReceipt, ProcessHeapOwnerTransfer, ProcessHeapOwnerTransferFailure,
    full_collection_max_heap_extra_words, heap_sizes_slice, minor_collection_exceeds_old_space,
    minor_collection_max_heap_words, next_bin_vheap_size_with_floor,
};
#[doc(hidden)]
pub use heap::{
    OffVmOwnedTermBuildFailure, OffVmQualifiedOwnedTermBuildFailure,
    OffVmRecoverableOwnedTermBuildFailure, OwnedTermFanout, OwnedTermFanoutIntoIter,
    PreparedProcessRegionMapUpdatePoint, PreparedProcessRegionRecordBuild,
    PreparedProcessRegionTermTailBuild, PreparedProcessRegionTermTailBuildTransfer,
    PreparedProcessSameOwnerMessageConversion, PreparedProvidedStacktraceNormalization,
    ProcessBuiltTerm, ProcessBuiltTermCohort, ProcessBuiltTermCohortIter,
    ProcessBuiltTupleProjectionRejection, ProcessDetachedIoReplyShape,
    ProcessDetachedMessageRootBatch, ProcessDetachedReplyBuildFailure,
    ProcessDetachedTermBuildFailure, ProcessDetachedTermDetachFailure, ProcessGcScratch,
    ProcessGraphCopyCommitLoan, ProcessLiteralAreaAdmissionCustody,
    ProcessOwnedTermCohortDetachCancellation, ProcessOwnedTermCohortDetachFailure,
    ProcessOwnedTermCohortDetachProgress, ProcessOwnedTermCohortDetachSession,
    ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
    ProcessOwnedTermCohortDetachSessionOwnerTransferStorage,
    ProcessOwnedTermCohortDetachSessionTransfer, ProcessOwnedTermCohortDetachStep,
    ProcessOwnedTermDetachFailure, ProcessOwnedTermFanoutDetachFailure,
    ProcessOwnedTupleElementDetachFailure, ProcessProvidedStacktraceNormalizationFailure,
    ProcessRecoverableOwnedTermBuildFailure, ProcessRecoverableOwnedTermInstallFailure,
    ProcessRegionBinaryMatchTailBuild, ProcessRegionCollectionAdmission,
    ProcessRegionCollectionAdmissionStage, ProcessRegionCollectionCapacity,
    ProcessRegionCollectionFailure, ProcessRegionCollectionOutcome, ProcessRegionCollectionRequest,
    ProcessRegionDeferredCollection, ProcessRegionFragmentInstallCommit,
    ProcessRegionFragmentInstallPreparationFailure, ProcessRegionFragmentInstaller,
    ProcessRegionLiteralMessageCarrier, ProcessRegionLiteralMessageFragmentAccounting,
    ProcessRegionMapUpdatePointAttempt, ProcessRegionMapUpdatePointCommit,
    ProcessRegionMapUpdatePointFailure, ProcessRegionMapUpdateSemanticRootFailure,
    ProcessRegionMaxHeapAdmission, ProcessRegionMaxHeapPolicy,
    ProcessRegionModuleLiteralBatchInstallCommit,
    ProcessRegionModuleLiteralBatchInstallPreparationFailure,
    ProcessRegionModuleLiteralBatchInstaller, ProcessRegionModuleLiteralTermBuildCommit,
    ProcessRegionModuleLiteralTermBuildInstaller,
    ProcessRegionModuleLiteralTermBuildPreparationFailure,
    ProcessRegionOwnedTermCohortInstallCommit,
    ProcessRegionOwnedTermCohortInstallPreparationFailure, ProcessRegionOwnedTermCohortInstaller,
    ProcessRegionOwnedTermImportBatchInstallPreparationFailure,
    ProcessRegionOwnedTermImportBatchInstaller, ProcessRegionOwnedTermInstallPreparationFailure,
    ProcessRegionOwnedTermInstaller, ProcessRegionOwnedTermTermBuildInstaller,
    ProcessRegionOwnedTermTermBuildPreparationFailure, ProcessRegionPersistentMapPairFailure,
    ProcessRegionPostCollection, ProcessRegionQueuedFragment, ProcessRegionQueuedFragmentKind,
    ProcessRegionRecordBuildAttempt, ProcessRegionRecordBuildFailure,
    ProcessRegionRecoverableOwnedTermTermBuildInstaller, ProcessRegionResidentMapSnapshotFailure,
    ProcessRegionRootAdmission, ProcessRegionRootlessTermBuildPreparationFailure,
    ProcessRegionScalarSnapshotBatchCommit, ProcessRegionTermBuildCommit,
    ProcessRegionTermBuildPreparationFailure, ProcessRegionTermBuilder,
    ProcessRegionTermTailBuildAttempt, ProcessRegionTermTailBuildFailure,
    ProcessRegionTermTailInventoryFailure, ProcessRegionWritableAppendCommit,
    ProcessRegionWritableAppendFailure, ProcessRegionWritableAppendInstaller,
    ProcessRegionWritableAppendPreparationFailure, ProcessRegionYieldingMapSnapshotPostCollection,
    ProcessRegionYieldingSemanticPairPostCollection, ProcessSameOwnerMessageConversionAttempt,
    ProcessSameOwnerMessageConversionFailure, ProcessSelectedOwnedSendPreparation,
    ProcessSelectedOwnedSendPreparationTransfer, ProcessSelectedSendCopyObservation,
    ProcessTermScope, RegionSetGcCommit, ReplacementOwnerExitFanoutFailure,
    ReplacementOwnerExitFanoutRejection, fanout_replacement_owner_exit_reason,
};

/// Clear the calling thread's young-generation allocation-pressure state.
///
/// This remains available for focused pressure-trigger tests and callers that
/// arm the mechanism directly.
#[inline]
pub fn clear_alloc_pressure_cap() {
    dreamvm_term::clear_young_alloc_cap();
}

/// Arm the current process's young-generation allocation-pressure soft cap.
///
/// The scheduler calls this after a collection changes the current heap's
/// occupancy or limit. `occupied` seeds the physical word count.
#[inline]
pub fn arm_alloc_pressure_cap(young_limit: usize, occupied: usize) {
    dreamvm_term::set_young_alloc_cap(young_limit, occupied);
}

/// Publish the running process's logical BEAM-stack occupancy.
///
/// The Rust representation keeps Y registers and return frames outside the
/// process heap, while OTP budgets them against the same heap/stack block.
/// Stack-mutating instructions call this so heap checks preserve that logical
/// contract without changing the physical representation.
#[inline]
pub fn set_stack_words(words: usize) {
    dreamvm_term::set_young_stack_words(words);
}

/// Return the logical BEAM-stack occupancy installed for this process slot.
#[inline]
pub fn stack_words() -> usize {
    dreamvm_term::young_stack_words()
}

/// Return the native stack words that fit at the current heap occupancy.
///
/// This hidden runtime entry point is safe to cache only for native regions
/// whose admission rules exclude heap allocation.
#[doc(hidden)]
#[inline]
pub fn young_native_stack_limit() -> usize {
    dreamvm_term::young_native_stack_limit()
}

/// Logical bytecode/GC reservation for the pinned no-frame-pointer JIT.
pub const STACK_HEAP_RESERVED_WORDS: usize = dreamvm_term::STACK_HEAP_RESERVED_WORDS;

/// Message-copy redzone for the pinned no-frame-pointer JIT (`S_REDZONE`).
///
/// OTP `HEAP_LIMIT` excludes this space, then requires strictly more free
/// words than the incoming copy. It excludes the separate saved-CP reserve.
pub const MESSAGE_HEAP_REDZONE_WORDS: usize = 3;

/// Whether the running process crossed its young-generation soft cap mid-slot
/// and should yield so the slot-boundary GC bounds its young generation.
/// Polled by the interpreter's reduction-boundary yield check.
#[inline]
pub fn young_alloc_pressure() -> bool {
    dreamvm_term::young_alloc_pressure()
}

/// Ask whether the running process's young generation can fit `words` more
/// BEAM heap words at the current instruction boundary.
///
/// A failed request raises allocation pressure and carries the requested size
/// to the scheduler, which collects and grows the heap before execution
/// continues. Outside a scheduled process arena the request is a no-op and
/// returns `true`.
#[inline]
pub fn request_young_capacity(words: usize) -> bool {
    dreamvm_term::request_young_capacity(words)
}

/// Capture immutable capacity facts from the current process slot.
///
/// `excluded_frame_words` is the exact physical extent of a retained frame in
/// the selected native interval. The returned snapshot contains the logical
/// stack baseline before that frame and performs no allocation request. Keep
/// it only while the original slot loan remains active, and refresh it after
/// every heap-capable operation before evaluating another allocation edge.
#[doc(hidden)]
#[inline]
pub fn snapshot_young_capacity(
    excluded_frame_words: usize,
) -> Option<dreamvm_term::YoungCapacitySnapshot> {
    dreamvm_term::snapshot_young_capacity(excluded_frame_words)
}

/// Consume the heap reservation that caused the running process to yield.
///
/// This is the scheduler half of [`request_young_capacity`]. Ordinary
/// allocation pressure returns `None` because it carries no future request.
#[inline]
pub fn take_young_capacity_request() -> Option<dreamvm_term::YoungCapacityRequest> {
    dreamvm_term::take_young_capacity_request()
}
#[doc(hidden)]
pub use dreamvm_term::{FlatMapImmediateLookup, YoungAllocSlot, with_young_alloc_slot};
pub use node_accounting::GcAccounting;
#[cfg(feature = "test-observability")]
pub use observability::{GcObservationSnapshot, reset_gc_observation, take_gc_observation};
pub use rootset::{RootSlotBuffer, Rootset};
pub use stats::{GcStats, gc_cost};

/// A nonmoving portable message could not enter its destination scope.
#[derive(Debug)]
#[doc(hidden)]
pub enum PortableSmallMessageInstallError {
    /// An active encode continuation fences destination mutation.
    EncodeFenced,
    /// The message carrier cannot retain another Fragment span.
    FragmentSlotRefused,
    /// Destination qualification or storage preparation failed.
    Install(dreamvm_term::RegionSetFragmentInstallFailure),
}
