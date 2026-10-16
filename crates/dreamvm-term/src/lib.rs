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

#[cfg(any(test, feature = "test-observability"))]
mod binary_window_allocation_fault;
#[cfg(any(test, feature = "test-observability"))]
#[doc(hidden)]
pub use binary_window_allocation_fault::with_binary_window_normalization_allocation_failure;

mod arena;
mod atom_index;
/// Process-wide atom identities used by immediate atom terms.
pub mod atom_registry;
mod bif_ref;
pub mod binary_builder;
mod binary_storage;
mod execution_word;
#[doc(hidden)]
pub mod external_manifest;
mod float_fmt;
mod fun_kind;
mod identity;
mod magic;
mod native_resource;
#[allow(dead_code)]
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
    /// Inclusive lower bound of the fixnum value range (`-2^60`).
    pub const FIXNUM_MIN: i64 = -(1i64 << 60);
    /// Inclusive upper bound of the fixnum value range (`2^60 - 1`).
    pub const FIXNUM_MAX: i64 = (1i64 << 60) - 1;
}

pub use arena::{
    STACK_HEAP_RESERVED_WORDS, YoungCapacitySnapshot, clear_young_alloc_cap,
    request_young_capacity, set_young_alloc_cap, set_young_stack_words, snapshot_young_capacity,
    take_young_capacity_request, young_alloc_pressure, young_native_stack_limit, young_stack_words,
};
pub use atom_index::AtomIndex;
pub use atom_registry::{AtomEntry, AtomRegistry};
pub use bif_ref::{BifRef, BifResolver, BifSymbolizer};
#[doc(hidden)]
pub use binary_builder::SelectedBinaryBuilderReservationFailure;
pub use binary_builder::{BinaryBuilder, BuildError, BuildFlags, ValueFail};
#[doc(hidden)]
pub use binary_storage::BinaryRefcInfo;
#[doc(hidden)]
pub use binary_storage::resident_binary_bit_extent_supported;
#[cfg(any(test, feature = "test-observability"))]
#[doc(hidden)]
pub use execution_word::FragmentLifecycleSnapshot;
#[doc(hidden)]
pub use execution_word::{
    ActivatedModuleLiteralCohort, ActivatedModuleLiteralRole, ActivatedModuleLiteralSelection,
    ActivatedModuleLiteralSemanticCapability, ActivatedModuleLiteralTermRef, BuiltTerm,
    CanonicalMapBuildBudget, DecodedExecutionWord, DecodedFragmentStorageWord,
    DeferredMagicReferenceSave, DetachedTerm, DirectKind, DirectReference, ExecutionPrimaryTag,
    ExecutionWord, ExecutionWordError, ExecutionWordProof, ExternalKind, ExternalReference,
    FragmentBackingRejection, FragmentBackingV1, FragmentBigIntSign, FragmentBuildRejection,
    FragmentNumericPayloadRejection, FragmentObjectShape, FragmentObjectStart,
    FragmentOwnerGeneration, FragmentReference, FragmentReferenceKind,
    FragmentResourcePayloadRejection, FragmentRootLocation, FragmentRootShape,
    FragmentShareRejection, FragmentStorageSealCandidate, FragmentStorageWord,
    FragmentStorageWordError, FragmentVmDomain, FragmentVmOwner, LexicalBoundedMapField,
    LexicalFconvF64, LexicalFunctionArityArgument, LexicalSocketAddress, LexicalSocketControlData,
    LexicalSocketControlMessage, LexicalSocketControlValue, LexicalSocketField,
    LexicalSocketIovPrefix, LexicalSocketScalar, LexicalTermClass, LocalFragmentBuilding,
    LocalFragmentManifest, MAX_DEFERRED_MAGIC_REFERENCE_SAVES, MAX_EXECUTION_EXTERNAL_OFFSET_WORDS,
    MAX_EXECUTION_EXTERNAL_OWNER_SLOT, MAX_FRAGMENT_SEGMENT_ID, MAX_FRAGMENT_SEGMENT_WORDS,
    MAX_FRAGMENT_WORD_OFFSET, MAX_OBJECT_HEADER_PAYLOAD_WORDS, ModuleLiteralActivationIdentity,
    ModuleLiteralActivationRejection, ModuleLiteralAtomResolver, ModuleLiteralInput,
    ModuleLiteralLocalFun, ModuleLiteralTermBuildPreparationRejection,
    ModuleLiteralValueBatchPreparationRejection, ObjectHeader, ObjectKind, ObjectStorageControl,
    ObjectStorageWord, OtpUtfSizingRole, OwnedBinaryBytes, OwnedBitstringBytes,
    OwnedBitstringBytesRejection, OwnedTerm, OwnedTermAtomResolver, OwnedTermBoundedVisitEvent,
    OwnedTermBoundedVisitor, OwnedTermCohort, OwnedTermCohortAtomResolver, OwnedTermCohortIter,
    OwnedTermCohortPreparationRejection, OwnedTermCohortRejection, OwnedTermFunHeader,
    OwnedTermImportBatchPreparationRejection, OwnedTermInstallPreparationRejection, OwnedTermIter,
    OwnedTermNativeRecordHeader, OwnedTermNodePublicationRejection, OwnedTermNodeSource,
    OwnedTermPublicationRejection, OwnedTermResourceProjectionRejection, OwnedTermRolePath,
    OwnedTermRolePathRejection, OwnedTermRoleSelection, OwnedTermRoleSelectionFailure,
    OwnedTermRoleSelectionRejection, OwnedTermRootGroup, OwnedTermTermBuildPreparationRejection,
    OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorFailure,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection, OwnedTermVisitEvent,
    OwnedTermVisitFailure, OwnedTermVisitor, PersistentRoot, PersistentRootPublicationRejection,
    PortableImmediate, PortableImmediateRejection, PreparedGetMapElementsSelectionBatch,
    PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
    PreparedGetMapElementsSelectionBatchOwnerTransferStorage,
    PreparedGetMapElementsSelectionBatchTransfer, PreparedLexicalSemanticOperandRef,
    PreparedLexicalSemanticPurpose, PreparedLexicalSemanticResult,
    PreparedLexicalSemanticWorkspace, PreparedLexicalSemanticWorkspaceFailure,
    PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
    PreparedLexicalSemanticWorkspaceOwnerTransferStorage, PreparedLexicalSemanticWorkspaceProgress,
    PreparedLexicalSemanticWorkspaceRejection, PreparedLexicalSemanticWorkspaceTransfer,
    PreparedMapUpdateCandidateRouteReport, PreparedMapUpdateCandidateSemanticFailure,
    PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticRejection,
    PreparedMapUpdateCandidateSemanticRootBankFailure,
    PreparedMapUpdateCandidateSemanticRootBankStep, PreparedMapUpdateCandidateSemanticWorkspace,
    PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
    PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
    PreparedMapUpdateCandidateSemanticWorkspaceTransfer, PreparedMapUpdateFlatPromotion,
    PreparedMapUpdatePointReceipt, PreparedMapUpdatePointRoute, PreparedMapUpdateResidentRootSet,
    PreparedMapUpdateResidentSemanticRootNeed, PreparedMapUpdateSemanticBindingCapacity,
    PreparedMapUpdateSemanticPlanReceipt, PreparedMapUpdateSemanticPlanRejection,
    PreparedMapUpdateSourceKind, PreparedModuleLiteralTermBuild, PreparedModuleLiteralValueBatch,
    PreparedOwnedTerm, PreparedOwnedTermCohort, PreparedOwnedTermImportBatch,
    PreparedOwnedTermTermBuild, PreparedResidentBinaryMatchCompletion,
    PreparedResidentBinaryMatchSource, PreparedResidentBinaryMatchValue,
    PreparedResidentMapSnapshotEntry, PreparedResidentMapSnapshotOrder,
    PreparedResidentMapSnapshotProgress, PreparedResidentScalarOverlaySnapshotBatch,
    PreparedTermBuild, PreparedTermBuildCohortPlan, PreparedTermBuildPlan,
    PreparedTermBuildPlanTransfer, PreparedTermBuildTransfer, PrimLoaderPersistentTermSeed,
    PrimLoaderPersistentTermSeedRejection, RecoverableOwnedTermTermBuildPreparationFailure,
    RecoverablePreparedOwnedTermTermBuild, RegionOwnerGeneration, RegionRootLocus,
    RegionRootScanIdentity, RegionRootValidationRejection, RegionSetBinarySizeInteger,
    RegionSetBoundedMapProjection, RegionSetCollectionCommit,
    RegionSetCollectionExcludedReachability, RegionSetCollectionKind, RegionSetCollectionRejection,
    RegionSetCollectionReport, RegionSetCollectionRootRange, RegionSetConsBuildLoan,
    RegionSetDetachedMailboxCohort, RegionSetDetachedMailboxInstallCommit,
    RegionSetDetachedMessageCommit, RegionSetDetachedTermDetachRejection,
    RegionSetDetachedTermInstallCommit, RegionSetExactImmediate, RegionSetExactProbe,
    RegionSetFragmentDetachCancellation, RegionSetFragmentDetachCapacityNeed,
    RegionSetFragmentDetachCommit, RegionSetFragmentDetachProgress,
    RegionSetFragmentDetachRejection, RegionSetFragmentDetachReport,
    RegionSetFragmentDetachSession, RegionSetFragmentDetachSessionOwnerRestoreStorage,
    RegionSetFragmentDetachSessionOwnerTransferStorage, RegionSetFragmentDetachSessionTransfer,
    RegionSetFragmentInstallCommit, RegionSetFragmentInstallFailure,
    RegionSetFragmentInstallRejection, RegionSetFragmentInstallReport,
    RegionSetFragmentInstallVHeapBase, RegionSetFunMetadata, RegionSetGraphCopyCommitLoan,
    RegionSetIntegerSignMagnitude, RegionSetListItem, RegionSetListVisit,
    RegionSetMapLookupRejection, RegionSetMapUpdatePointCommit, RegionSetMapUpdatePointFailure,
    RegionSetMapUpdatePointRejection, RegionSetMapValueRef, RegionSetModuleLiteralTermBuildCommit,
    RegionSetNativeRecordFieldIdentity, RegionSetNativeRecordFieldProjection,
    RegionSetNativeRecordRef, RegionSetNumber, RegionSetOwnedTermCohortInstallCommit,
    RegionSetOwnedTermTermBuildCommit, RegionSetOwner, RegionSetOwnerBuildRejection,
    RegionSetOwnerResourceMapFields, RegionSetPersistentMapPairFailure,
    RegionSetPersistentMapPairRejection, RegionSetPersistentMapSnapshotCheckpoint,
    RegionSetPersistentMapSnapshotDirection, RegionSetPersistentMapSnapshotRole,
    RegionSetPersistentMapSnapshotStep, RegionSetPinnedRootScratch, RegionSetPinnedTerm,
    RegionSetPinnedTermBatchRejection, RegionSetPinnedTermOwnerRestoreStorage,
    RegionSetPinnedTermOwnerTransferStorage, RegionSetPinnedTermRejection,
    RegionSetPinnedTermTransfer, RegionSetPinnedTermTransferRejection,
    RegionSetPortableHashAlgorithm, RegionSetPortableHashCapacityNeed,
    RegionSetPortableHashProgress, RegionSetPortableHashRejection,
    RegionSetPortableHashSemanticRootAdmission, RegionSetPortableHashSession,
    RegionSetPortableHashSessionOwnerRestoreStorage,
    RegionSetPortableHashSessionOwnerTransferStorage, RegionSetPortableHashSessionTransfer,
    RegionSetResidentListCell, RegionSetRootAdmissionView, RegionSetScalarBinaryMatch,
    RegionSetScalarOverlaySnapshotBatchCommit, RegionSetSemanticPairLoan,
    RegionSetSemanticWorkspaceTransferRejection, RegionSetTermBuildCommit,
    RegionSetTermBuildRejection, RegionSetTermProjectionRejection, RegionSetTermReadLoan,
    RegionSetTermRef, RegionSetTermRefRejection, RegionSetTermWalkControl, RegionSetTermWalkEdge,
    RegionSetTermWalkEvent, RegionSetTermWalkVisit, RegionSetTupleBuildLoan,
    ResidentBinaryMatchFlags, ResidentBinaryMatchSource, RetainedBinaryRange, RootGroup, RootId,
    RustPanicReasonBuildRejection, SchedulerTermLease, SchedulerTermLeaseRejection,
    SealedUniqueFragment, SegmentId, SelectedTermBuildProgress, SelectedTermBuildSession,
    SelectedTermBuildSessionTransfer, SelectedTermBuildStep, SelectedUniqueFragmentRoot,
    SharedFragmentRoot, SharedFragmentRootGroup, SharedImmutableFragment,
    SharedRootPublicationRejection, StorageCoordinateError, StructuralFragmentSealError,
    StructuralFragmentSealRejection, StructuralFragmentSealReport, StructuralFragmentSealSuccess,
    StructuralFragmentSegment, TermBuildAtomResolver, TermBuildPlanPreparationRejection,
    TermBuildRoot, TermBuildRootCohort, TermBuildRootMap, TermBuildRootMapRejection, TermBuilder,
    TermDomainClockRejection, TermDomainLifecycleSnapshot, TermDomainOwner, TermPublicationPhase,
    TermScopeEpoch, TrapTuple2BuildRejection, UniqueFragmentIdentity,
    UniqueFragmentTransferRejection, ValidatedFragmentStorageProof, WordCount, WordOffset,
    execution_word_proof,
};
#[doc(hidden)]
pub use execution_word::{
    OwnedTermContainerShape, OwnedTermContainerShapeProgress, OwnedTermExactCompareFailure,
    OwnedTermExactCompareProgress, OwnedTermExactCompareWorkspace, OwnedTermMapLookupFinishFailure,
    OwnedTermValueProjectionProgress,
};
#[doc(hidden)]
pub use execution_word::{
    RegionSetWritableAppendCommit, RegionSetWritableAppendFailure, RegionSetWritableAppendMode,
    RegionSetWritableAppendRejection, RegionSetWritableTailFinishRejection,
};
#[doc(hidden)]
pub use execution_word::{
    ResidentEtsHashAnchorTransform, ResidentEtsHashCandidate, ResidentEtsHashKeyCursor,
    ResidentEtsHashMutationFailure, ResidentEtsHashPreparedMutation,
    ResidentEtsHashPreparedRemoval, ResidentEtsHashQueryRoute, ResidentEtsHashRemovalFailure,
    ResidentEtsHashSelectedRoute, ResidentEtsHashSlotCursor, ResidentEtsHashSlotFailure,
    ResidentEtsHashSlotStep, ResidentEtsHashSnapshot, ResidentEtsHashSnapshotFailure,
    ResidentEtsHashSnapshotStep, ResidentEtsHashStatistics, ResidentEtsHashStoreVersion,
    ResidentEtsObjectCursor, ResidentEtsSetStoreRejection,
    ResidentPersistentTermCohortMutationFailure, ResidentPersistentTermErase,
    ResidentPersistentTermEraseFailure, ResidentPersistentTermInfoCursor,
    ResidentPersistentTermInfoProgress, ResidentPersistentTermLookupFailure,
    ResidentPersistentTermMutation, ResidentPersistentTermMutationFailure,
    ResidentPersistentTermPutNewOutcome, ResidentPersistentTermRejection,
    ResidentPersistentTermSnapshot, ResidentPersistentTermSnapshotStep,
    ResidentPersistentTermStoreVersion,
};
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
pub use otp_hamt::MapKeyHasher64;
#[doc(hidden)]
pub use otp_hamt::{
    SelectedMapIterationPath, SelectedMapIterationPathStep, selected_map_iteration_route_order,
};
#[doc(hidden)]
pub use otp_hamt::{exact_hash_atom, exact_hash_atom_tuple3};
pub use resource::{ErasedResource, ResourceRef};
pub use term_family::{OwnerDescriptorFamilyCode, TermFamily};
#[doc(hidden)]
pub use vm_identity::{
    ExternalNodeLease, IdentityClassificationError, LocalTextRef, LocalTextRefError,
    LocalTextRefKind, NodeIdentityCollision, NodeIdentityReservation, PreparedVmNodeEntry,
    TermDomainOwnerClaimRejection, VmActiveIdentityError, VmIdentityDomain, VmIdentityError,
    VmIdentityIncarnationToken, VmIdentityLifecycleError, VmIdentityRuntimeOwner,
    VmNodeConnectedEntrySnapshot, VmNodeConnectionEpoch, VmNodeConnectionLease,
    VmNodeEntrySnapshot, VmNodePendingConnect, VmNodeVisibility, VmWireIdentity,
};
