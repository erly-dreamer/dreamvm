//! BEAM value storage and VM identity for DREAM.
//!
//! The ordinary runtime uses owner-scoped `ExecutionWord` values in a B5
//! `RegionSetOwner`. Detached `OwnedTerm` and Fragment roots carry values
//! across process, table, and Rust boundaries. A copied execution word grants
//! no projection or ownership authority; the live owner validates each read.
//!
//! This crate also owns canonical VM identity wrappers, binary storage, and
//! the bit builder used by selected BEAM construction. It performs no I/O.

#[cfg(not(target_pointer_width = "64"))]
compile_error!("DREAM execution words require a 64-bit pointer target");

#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub mod collection_allocation_observation;

#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub mod storage_access_observation;

#[cfg(any(test, feature = "test-observability"))]
mod binary_window_allocation_fault;
#[cfg(any(test, feature = "test-observability"))]
#[doc(hidden)]
pub use binary_window_allocation_fault::with_binary_window_normalization_allocation_failure;

#[cfg(feature = "map-census-consumer")]
#[doc(hidden)]
pub use execution_word::run_map_census_consumer;
mod arena;
mod atom_index;
/// Process-wide atom identities used by immediate atom terms.
pub mod atom_registry;
mod bif_ref;
pub mod binary_builder;
mod binary_storage;
pub mod coverage;
mod execution_word;
#[doc(hidden)]
pub mod external_manifest;
mod float_fmt;
mod fun_kind;
mod identity;
mod magic;
mod native_resource;
mod otp_hamt;
pub mod resource;
mod term_family;
mod vm_identity;

/// The fixnum (small-integer) tag scheme used by the JIT.
///
/// These constants are the single public source for inline fixnum guards and
/// arithmetic. A word `w` is a fixnum iff `w & TAG_MASK == SMALL_TAG`; its
/// value is `(w as i64) >> TAG_SHIFT` (arithmetic shift, sign-extends); a value
/// `n` in `[FIXNUM_MIN, FIXNUM_MAX]` boxes as `((n as u64) << TAG_SHIFT) | SMALL_TAG`
/// (a value outside that range must promote to a heap bignum).
pub mod fixnum {
    /// Highest primary tag that owns heap payload (`boxed` = 0, `cons` = 1).
    /// A valid term with `word & TAG_MASK > HEAP_TAG_MAX` is immediate and can
    /// be word-copied without running clone/drop machinery.
    pub const HEAP_TAG_MAX: u64 = 1;
    /// The empty-list immediate word, exposed for JIT Y-stack cleanup stores.
    pub const NIL_WORD: u64 = 6;
    /// A word is a fixnum iff `word & TAG_MASK == SMALL_TAG`.
    pub const SMALL_TAG: u64 = 2;
    /// Mask selecting the primary tag.
    pub const TAG_MASK: u64 = 7;
    /// Shift between a fixnum's value and its tagged word.
    pub const TAG_SHIFT: u32 = 3;
    /// Inclusive lower bound of the canonical OTP Small range (`-2^59`).
    pub const FIXNUM_MIN: i64 = -(1i64 << 59);
    /// Inclusive upper bound of the canonical OTP Small range (`2^59 - 1`).
    pub const FIXNUM_MAX: i64 = (1i64 << 59) - 1;
}

pub use arena::{
    STACK_HEAP_RESERVED_WORDS, YoungAllocSlot, YoungCapacityRequest, YoungCapacitySnapshot,
    clear_young_alloc_cap, commit_young_alloc_words, refresh_young_alloc_occupancy,
    request_young_capacity, set_young_alloc_cap, set_young_stack_words, snapshot_young_capacity,
    take_young_capacity_request, with_young_alloc_slot, young_alloc_pressure,
    young_native_stack_limit, young_stack_words,
};
pub use atom_index::AtomIndex;

pub use bif_ref::{BifRef, BifResolver, BifSymbolizer};
#[doc(hidden)]
pub use binary_builder::SelectedBinaryBuilderReservationFailure;
pub use binary_builder::{BinaryBuilder, BuildError, BuildFlags, ValueFail};
#[doc(hidden)]
pub use binary_storage::BinaryRefcInfo;
#[doc(hidden)]
pub use binary_storage::resident_binary_bit_extent_supported;
pub use coverage::{CoverageEntry, CoverageKey, CoverageLevel, CoverageMode, CoverageValue};
#[doc(hidden)]
pub use execution_word::{
    ActivatedInlineMapQuery, ActivatedInlineMapValue, ActivatedModuleLiteralCohort,
    ActivatedModuleLiteralSelection, ActivatedModuleLiteralSemanticCapability,
    ActivatedModuleLiteralTermRef, AtomResolver, BuiltTerm, CanonicalMapBuildBudget,
    DecodedExecutionWord, DeferredMagicReferenceSave, DetachedTerm, DirectKind, DirectReference,
    ExecutionPrimaryTag, ExecutionWord, ExecutionWordError, ExecutionWordProof, ExternalKind,
    FlatMapImmediateLookup, FragmentBackingV1, FragmentBigIntSign, FragmentBuildRejection,
    FragmentObjectShape, FragmentOwnerGeneration, FragmentReferenceKind, FragmentRootLocation,
    FragmentRootShape, FragmentStorageSealCandidate, FragmentStorageWord, FragmentVmDomain,
    FragmentVmOwner, LexicalBoundedMapField, LexicalFconvF64, LexicalFunctionArityArgument,
    LexicalSocketAddress, LexicalSocketControlData, LexicalSocketControlMessage,
    LexicalSocketControlValue, LexicalSocketField, LexicalSocketIovPrefix, LexicalSocketScalar,
    LexicalTermClass, LocalFragmentBuilding, LocalFragmentManifest, LocalFunAllocationInput,
    MAX_EXECUTION_EXTERNAL_OWNER_SLOT, ModuleLiteralActivationIdentity,
    ModuleLiteralActivationRejection, ModuleLiteralInput, ModuleLiteralLocalFun,
    ModuleLiteralTermBuildPreparationRejection, ModuleLiteralValueBatchPreparationRejection,
    NonemptyListFastPath, ObjectKind, ObjectStorageControl, ObjectStorageWord, OtpUtfSizingRole,
    OwnedBinaryBytes, OwnedBitstringBytes, OwnedTerm, OwnedTermBoundedVisitEvent,
    OwnedTermBoundedVisitor, OwnedTermCohort, OwnedTermCohortPreparation,
    OwnedTermCohortPreparationRejection, OwnedTermCohortRejection, OwnedTermFunHeader,
    OwnedTermImportBatchPreparationRejection, OwnedTermInstallPreparationRejection, OwnedTermIter,
    OwnedTermNativeRecordHeader, OwnedTermNodePublicationRejection, OwnedTermNodeSource,
    OwnedTermPublicationRejection, OwnedTermRolePath, OwnedTermRoleSelection,
    OwnedTermRoleSelectionFailure, OwnedTermRoleSelectionRejection, OwnedTermRootGroup,
    OwnedTermRootGroupPreparation, OwnedTermTermBuildPreparationRejection, OwnedTermVisitControl,
    OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection, OwnedTermVisitEvent, OwnedTermVisitFailure, OwnedTermVisitor,
    PersistentMapMutation, PersistentMapStore, PersistentRoot, PortableImmediate,
    PortableImmediateRejection, PortableSmallMessage, PreparedDirectHamtInsertRoute,
    PreparedDirectHamtPointCandidates, PreparedDirectHamtPointTerminal,
    PreparedGetMapElementsSelectionBatch, PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
    PreparedGetMapElementsSelectionBatchOwnerTransferStorage,
    PreparedGetMapElementsSelectionBatchTransfer, PreparedLexicalSemanticOperandRef,
    PreparedLexicalSemanticPurpose, PreparedLexicalSemanticResult,
    PreparedLexicalSemanticWorkspace, PreparedLexicalSemanticWorkspaceFailure,
    PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
    PreparedLexicalSemanticWorkspaceOwnerTransferStorage, PreparedLexicalSemanticWorkspaceProgress,
    PreparedLexicalSemanticWorkspaceRejection, PreparedLexicalSemanticWorkspaceTransfer,
    PreparedMapUpdateCandidateSemanticFailure, PreparedMapUpdateCandidateSemanticProgress,
    PreparedMapUpdateCandidateSemanticRejection, PreparedMapUpdateCandidateSemanticRootBankFailure,
    PreparedMapUpdateCandidateSemanticRootBankStep, PreparedMapUpdateCandidateSemanticWorkspace,
    PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
    PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
    PreparedMapUpdateCandidateSemanticWorkspaceTransfer, PreparedMapUpdateFlatPromotion,
    PreparedMapUpdatePointReceipt, PreparedMapUpdatePointRoute, PreparedMapUpdateResidentRootSet,
    PreparedMapUpdateResidentSemanticRootNeed, PreparedMapUpdateSemanticPlanRejection,
    PreparedMapUpdateSourceKind, PreparedModuleLiteralTermBuild, PreparedModuleLiteralValueBatch,
    PreparedOwnedTerm, PreparedOwnedTermCohort, PreparedOwnedTermImportBatch,
    PreparedOwnedTermTermBuild, PreparedRegionSetSameOwnerMessageConversion,
    PreparedResidentBinaryMatchCompletion, PreparedResidentBinaryMatchSource,
    PreparedResidentBinaryMatchValue, PreparedResidentMapIterationRun,
    PreparedResidentMapIterationSelection, PreparedResidentMapSnapshotEntry,
    PreparedResidentMapSnapshotOrder, PreparedResidentMapSnapshotProgress,
    PreparedResidentScalarSnapshotBatch, PreparedTermBuild, PreparedTermBuildCohortPlan,
    PreparedTermBuildPlan, PreparedTermBuildPlanTransfer, PreparedTermBuildTransfer,
    PublicLiteralAreaRoot, RegionRootLocus, RegionRootScanIdentity, RegionRootValidationRejection,
    RegionSetBinaryInput, RegionSetBinarySizeInteger, RegionSetBoundRootAdmissionView,
    RegionSetBoundedMapProjection, RegionSetCollectionCommit,
    RegionSetCollectionExcludedReachability, RegionSetCollectionKind,
    RegionSetCollectionMarkedFacts, RegionSetCollectionRejection, RegionSetCollectionRootRange,
    RegionSetCollectionRootSelection, RegionSetDeferredCollection, RegionSetDetachedMailboxCohort,
    RegionSetDetachedMessageCommit, RegionSetDetachedTermDetachRejection,
    RegionSetEtfEncodeIdentity, RegionSetEtfEncodeMapCursor, RegionSetEtfEncodeStep,
    RegionSetEtfEncodeValue, RegionSetExactImmediate, RegionSetExactProbe,
    RegionSetFlatMapMergeReuseStep, RegionSetFlatMergeCollectionRefresh,
    RegionSetFragmentDetachCancellation, RegionSetFragmentDetachPreparationFailure,
    RegionSetFragmentDetachProgress, RegionSetFragmentDetachPublication,
    RegionSetFragmentDetachRejection, RegionSetFragmentDetachReport,
    RegionSetFragmentDetachSession, RegionSetFragmentDetachSessionOwnerRestoreStorage,
    RegionSetFragmentDetachSessionOwnerTransferStorage, RegionSetFragmentDetachSessionTransfer,
    RegionSetFragmentDetachStep, RegionSetFragmentInstallFailure,
    RegionSetFragmentInstallRejection, RegionSetFragmentInstallReport,
    RegionSetFragmentInstallVHeapBase, RegionSetFunEnvironmentProjectionRejection,
    RegionSetFunMetadata, RegionSetGcScratch, RegionSetGraphCopyCommitLoan,
    RegionSetHeapRootPlacement, RegionSetHeapWordObservation, RegionSetImportedTermBuildCommit,
    RegionSetIncomingMessageAllocation, RegionSetInlineMapKey, RegionSetInlineMapQuery,
    RegionSetInlineMapUpdate, RegionSetIntegerSignMagnitude, RegionSetListItem, RegionSetListVisit,
    RegionSetLiteralAreaFragmentScan, RegionSetLiteralAreaFragmentSpan, RegionSetLiteralAreaGcNeed,
    RegionSetLiteralAreaGcNeedRootSource, RegionSetLiteralAreaGcNeedRootSpan,
    RegionSetLiteralMessageBudget, RegionSetLiteralMessageCarrierSource,
    RegionSetLiteralMessageCopyFailure, RegionSetLiteralMessageLane,
    RegionSetLiteralMessageOrdinal, RegionSetLiteralMessageProgress, RegionSetLiteralMessageRoots,
    RegionSetLiteralReleaseCommit, RegionSetMapLookupRejection, RegionSetMapUpdatePointCommit,
    RegionSetMapUpdatePointFailure, RegionSetMapUpdatePointRejection, RegionSetMapValueRef,
    RegionSetNativeRecordFieldIdentity, RegionSetNativeRecordFieldProjection,
    RegionSetNativeRecordRef, RegionSetNumber, RegionSetOwner, RegionSetOwnerBuildRejection,
    RegionSetOwnerResourceMapFields, RegionSetPersistentMapPairFailure,
    RegionSetPersistentMapPairRejection, RegionSetPersistentMapSnapshotDirection,
    RegionSetPersistentMapSnapshotRole, RegionSetPinnedRootScratch, RegionSetPinnedTerm,
    RegionSetPinnedTermBatchRejection, RegionSetPinnedTermOwnerRestoreStorage,
    RegionSetPinnedTermOwnerTransferStorage, RegionSetPinnedTermRejection,
    RegionSetPinnedTermTransfer, RegionSetPinnedTermTransferRejection,
    RegionSetPortableHashAlgorithm, RegionSetPortableHashCapacityNeed,
    RegionSetPortableHashProgress, RegionSetPortableHashRejection, RegionSetPortableHashSession,
    RegionSetPortableHashSessionOwnerRestoreStorage,
    RegionSetPortableHashSessionOwnerTransferStorage, RegionSetPortableHashSessionTransfer,
    RegionSetResidentListCell, RegionSetRetainedFragmentSource, RegionSetRootAdmissionView,
    RegionSetSameOwnerMessageConversionAttempt, RegionSetScalarBinaryMatch, RegionSetSegment,
    RegionSetSegmentMut, RegionSetSegmentState, RegionSetSemanticPairLoan,
    RegionSetSemanticWorkspaceTransferRejection, RegionSetTermBuildOutputs,
    RegionSetTermBuildRejection, RegionSetTermProjectionRejection, RegionSetTermReadLoan,
    RegionSetTermReadStep, RegionSetTermRef, RegionSetTermRefRejection, RegionSetTermWalkControl,
    RegionSetTermWalkEdge, RegionSetTermWalkEvent, RegionSetTermWalkVisit, RegionSetTupleRef,
    ResidentBinaryMatchFlags, ResidentBinaryMatchSource, ResidentBinaryMatchTailBuild,
    ResidentBinaryMatchWords, ResidentLiteralArea, ResidentLiteralAreaAdmission,
    ResidentLiteralAreaAdmissionRejection, ResidentLiteralAreaBuildRejection,
    ResidentProcessDictionary, ResidentProcessDictionaryCandidate,
    ResidentProcessDictionaryCandidateRejection, ResidentProcessDictionaryEntry,
    ResidentProcessDictionaryReadError, RetainedBinaryRange, RootGroup, RootId,
    RustPanicReasonBuildRejection, SchedulerTermLease, SchedulerTermLeaseRejection,
    ScopedModuleActivationLease, SealedUniqueFragment, SegmentId, SelectedSendCopyObservation,
    SelectedSendCopyRole, SelectedSendLiteralAdmissionFailure, SelectedSendLiteralClaims,
    SelectedTermBuildProgress, SelectedTermBuildSession, SelectedTermBuildSessionTransfer,
    SelectedTermBuildStep, SharedFragmentRoot, SharedFragmentRootGroup, SharedImmutableFragment,
    SharedRootPublicationRejection, StructuralFragmentSealRejection,
    TermBuildPlanPreparationRejection, TermBuildRootCohort, TermBuildRootMap,
    TermBuildRootMapRejection, TermBuilder, TermDomainClockRejection, TermDomainLifecycleSnapshot,
    TermDomainOwner, TermPublicationPhase, ValidatedFragmentStorageProof, WordCount, WordOffset,
    YoungAllocError, YoungBuildEvent, YoungBuildIdentity, YoungBuildLayout, YoungBuildSource,
    YoungCursor, YoungCursorCommit, execution_word_proof,
};
#[cfg(test)]
pub(crate) use execution_word::{DecodedFragmentStorageWord, StructuralFragmentSegment};
#[doc(hidden)]
pub use execution_word::{
    DirectBinaryArithOp, DirectMapLookupOutcome, DirectMapProbeKey, FastBinaryArithResult,
    OwnedTermContainerShape, OwnedTermContainerShapeProgress, OwnedTermExactCompareProgress,
    OwnedTermExactCompareWorkspace, OwnedTermValueProjectionProgress,
};

#[doc(hidden)]
pub use execution_word::{
    RegionSetWritableAppendMode, RegionSetWritableAppendRejection,
    RegionSetWritableTailFinishRejection,
};
#[doc(hidden)]
pub use execution_word::{
    ResidentEtsHashAnchorTransform, ResidentEtsHashBorrowedCandidates, ResidentEtsHashCandidate,
    ResidentEtsHashKeyCursor, ResidentEtsHashMutationFailure, ResidentEtsHashPreparedMutation,
    ResidentEtsHashPreparedRemoval, ResidentEtsHashQueryRoute, ResidentEtsHashRemovalFailure,
    ResidentEtsHashSelectedRoute, ResidentEtsHashSlotCursor, ResidentEtsHashSlotStep,
    ResidentEtsHashSnapshot, ResidentEtsHashSnapshotStep, ResidentEtsHashStatistics,
    ResidentEtsHashStoreVersion, ResidentEtsObjectCursor, ResidentEtsSetStoreRejection,
    ResidentPersistentTermBorrowedCandidates, ResidentPersistentTermCohortMutationFailure,
    ResidentPersistentTermEraseFailure, ResidentPersistentTermInfoCursor,
    ResidentPersistentTermInfoProgress, ResidentPersistentTermLookupFailure,
    ResidentPersistentTermMutationFailure, ResidentPersistentTermPutNewOutcome,
    ResidentPersistentTermRejection, ResidentPersistentTermRelease, ResidentPersistentTermSnapshot,
    ResidentPersistentTermSnapshotStep, ResidentPersistentTermStoreVersion,
};

#[doc(hidden)]
pub use execution_word::{exact_hash_atom, exact_hash_atom_tuple3};
pub use float_fmt::{format_float, format_float_scientific};
pub use fun_kind::FunKind;
pub use identity::{
    LocalPidIdentityKey, LocalRefIdentityKey, NodeName, Pid, Port, Ref, magic_ref_counter_words,
    next_ref_counter, ref_counter_words, ref_counter_words_with_thread_id,
};
pub use magic::{MagicPayload, MagicReferenceRecovery, MagicReferenceSaveError};
#[doc(hidden)]
pub use native_resource::{
    NativeResourceAllocationLease, NativeResourceAllocationManifest, NativeResourceBinaryLease,
    WeakNativeResourceAllocationLease,
};
#[doc(hidden)]
pub use otp_hamt::{
    SelectedMapIterationPath, SelectedMapIterationPathStep, selected_map_iteration_route_order,
};
pub use resource::{ErasedResource, ResourceRef};
pub(crate) use term_family::TermFamily;
#[cfg(test)]
pub(crate) use vm_identity::TermDomainOwnerClaimRejection;
#[doc(hidden)]
pub use vm_identity::{
    ExternalNodeLease, IdentityClassificationError, LocalTextRefKind, NodeIdentityCollision,
    NodeIdentityReservation, PreparedVmNodeEntry, VmActiveIdentityError, VmIdentityDomain,
    VmIdentityError, VmIdentityIncarnationToken, VmIdentityLifecycleError, VmIdentityRuntimeOwner,
    VmNodeConnectedEntrySnapshot, VmNodeConnectionEpoch, VmNodeConnectionLease,
    VmNodeEntrySnapshot, VmNodePendingConnect, VmNodeVisibility, VmWireIdentity,
};

#[cfg(any(test, feature = "test-observability"))]
#[doc(hidden)]
pub use execution_word::{
    arm_shared_root_publication_fault_after, shared_root_publication_fault_is_armed,
};
