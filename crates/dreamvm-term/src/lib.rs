//! Tagged BEAM values and their VM-level identity types.
//!
//! [`Term`] is the value passed through DREAM's interpreter, BIF, mailbox, and
//! distribution boundaries. It stores immediate values and heap-backed values
//! behind one tagged machine word while exposing safe borrowed and owned
//! projections for inspection.
//!
//! # Example
//!
//! ```
//! use dreamvm_term::{ReprView, Term};
//!
//! let message = Term::tuple2(Term::int(7), Term::binary(b"ready".to_vec()));
//! match message.view() {
//!     ReprView::Tuple(items) => {
//!         assert_eq!(items[0].as_int(), Some(7));
//!         assert_eq!(items[1].as_binary(), Some(&b"ready"[..]));
//!     }
//!     _ => unreachable!("tuple constructor returns a tuple"),
//! }
//! ```
//!
//! # Main types
//!
//! - [`Term`] constructs, compares, hashes, formats, and copies BEAM values.
//! - [`ReprView`], [`ReprViewMut`], and [`ReprOwned`] inspect a term without
//!   exposing its tagged-word storage.
//! - [`Arena`] selects the destination for a cross-heap copy. [`OffHeapTerm`]
//!   owns a detached value suitable for tables and other storage that is not a
//!   process GC root.
//! - [`AtomIndex`] and [`NodeName`] preserve canonical identities defined by
//!   `erly-symbols`. [`Pid`], [`Port`], and [`Ref`] additionally retain whether
//!   a value was minted by one exact DREAM VM or imported from outside it.
//!   Their BEAM value equality follows visible node/incarnation fields, while
//!   local runtime authority requires validation against an explicitly held
//!   [`VmIdentityDomain`].
//! - [`BinaryBuilder`] and [`BinaryMatchContext`] implement BEAM bit syntax.
//!   The doc-hidden [`BinaryRefcInfo`] and [`Term::for_each_refc_binary`] seam
//!   lets VM diagnostics inspect retained binary roots without exposing their
//!   identity through ordinary value operations.
//! - [`ResourceRef`] is the type-erased resource handle stored in a term.
//! - [`portable_hash`] adapts this representation to OTP's `phash2` and
//!   legacy `phash` algorithms without cloning the term graph.
//!
//! This foundation crate performs no I/O and owns no scheduler or VM instance.
//! ETF encoding, exception handling, atom-table policy, and BIF registration
//! live in higher layers.
//!
//! # Features
//!
//! - `unsafe-arena` enables process-owned copying regions used by DREAM's
//!   copying collector. It is normally selected by the runtime rather than by
//!   application code.
//! - `safe-cons-box` replaces the cons-cell slab allocator with the safe
//!   per-cell `Box` implementation. If feature unification enables both, this
//!   safe ownership path takes precedence over `unsafe-arena`.
//! - `test-observability` exposes caller-thread physical storage and ownership
//!   counters for maintainer measurement packets. Normal builds contain no
//!   observer storage or recording statements.
//! - `term-address-tournament` exposes private maintainer shadow kernels for
//!   address-mode, collector/root-authority, and fragment-ownership
//!   experiments. It does not change the production `Term`, mailbox, or
//!   collector.
//! - `term-heap-kernel-migration` selects the proof-only authority boundary
//!   for the non-owning kernel. It is mutually exclusive with the old arena
//!   authority and every native entry that still consumes the owning `Term`
//!   ABI. On 64-bit targets it exposes the private `ExecutionWord`,
//!   `FragmentStorageWord`, storage-coordinate, and `object-header-v1` proof
//!   facade, the canonical local Fragment lifecycle, and the private VM
//!   term-publication lifetime, the private historical Slice-4 attachment
//!   proof, and the selected B5 RegionSet owner.
//!   The doc-hidden proof facade exposes structural word mints plus one
//!   higher-ranked empty-owner callback used by the scheduler's Slice 5a
//!   checks. That callback cannot return the owner. Its weak-only scan identity
//!   retains no VM, term-domain, RegionSet, or backing ownership and grants
//!   only shallow exact-locus validation, never field projection or mutation.
//!   The higher-ranked callback now lends that exact eight-byte B5 owner to
//!   the scheduler's root-admission proof. Construction and collection remain
//!   private and the feature grants no production constructor.
//!   The core is not embedded in `ProcessHeap`; that atomic replacement remains
//!   slice 5b. The seam changes no production term path and grants no
//!   attachment or production RegionSet authority.
//!
//! # BEAM term ordering
//!
//! `PartialOrd` / `Ord` on `Term` implement BEAM's total ordering:
//!
//! ```text
//! number < atom < ref < fun < port < pid < tuple < record < map < nil < list < binary
//! ```
//!
//! Resources rank with refs.

#[cfg(all(feature = "term-heap-kernel-migration", feature = "unsafe-arena"))]
compile_error!(
    "`term-heap-kernel-migration` and the legacy `unsafe-arena` heap authority cannot coexist"
);

#[cfg(all(
    feature = "term-heap-kernel-migration",
    feature = "legacy-owning-term-abi"
))]
compile_error!(
    "`term-heap-kernel-migration` cannot coexist with the legacy owning `Term` ABI required by generated-native entry"
);

#[cfg(all(
    feature = "term-heap-kernel-migration",
    not(target_pointer_width = "64")
))]
compile_error!(
    "`term-heap-kernel-migration` requires a 64-bit pointer target for its one-word address contract"
);

// Copy destinations and the scheduler's thread-local process-arena context.
#[cfg(feature = "term-address-tournament")]
#[allow(unsafe_code)]
#[doc(hidden)]
pub mod address_tournament;
mod arena;
/// Raw cons-cell and region primitives used by the copying collector.
///
/// This module is available only with `unsafe-arena`; callers must uphold the
/// ownership and pointer-validity contracts documented on its types.
#[cfg(feature = "unsafe-arena")]
#[allow(unsafe_code)]
pub mod arena_kernel;
mod atom_index;
/// Process-wide atom identities used by immediate atom terms.
pub mod atom_registry;
mod bif_ref;
pub mod binary_builder;
mod binary_data;
mod binary_storage;
pub mod bit_binary;
mod cached_atom;
#[cfg(feature = "term-address-tournament")]
#[doc(hidden)]
pub mod collector_tournament;
#[doc(hidden)]
pub mod external_manifest;
#[cfg(feature = "term-address-tournament")]
#[doc(hidden)]
pub mod fragment_tournament;
// Default slab-backed cons allocator. `safe-cons-box` selects the per-cell
// `Box` implementation instead.
#[cfg(all(not(feature = "safe-cons-box"), not(feature = "unsafe-arena")))]
#[allow(unsafe_code)]
mod cons_pool;
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
mod execution_word;
mod float_fmt;
mod identity;
#[cfg(feature = "legacy-owning-term-abi")]
mod legacy_owning_term_abi;
mod magic;
pub mod match_context;
#[cfg(feature = "term-heap-kernel-migration")]
mod migration_term_family;
mod native_resource;
#[allow(unsafe_code)]
mod off_heap;
#[allow(dead_code)]
mod otp_hamt;
pub mod portable_hash;
mod repr_view;
pub mod resource;
#[cfg(feature = "test-observability")]
mod storage_observation;
#[allow(unsafe_code)]
mod tagged;
mod term;
mod transfer;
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
    pub const HEAP_TAG_MAX: u64 = crate::tagged::TAG_CONS;
    /// The empty-list immediate word, exposed for JIT Y-stack cleanup stores.
    pub const NIL_WORD: u64 = crate::tagged::NIL_WORD;
    /// A word is a fixnum iff `word & TAG_MASK == SMALL_TAG`.
    pub const SMALL_TAG: u64 = crate::tagged::TAG_SMALL;
    /// Mask selecting the primary tag.
    pub const TAG_MASK: u64 = crate::tagged::TAG_MASK;
    /// Shift between a fixnum's value and its tagged word.
    pub const TAG_SHIFT: u32 = crate::tagged::TAG_BITS;
    /// Inclusive lower bound of the fixnum value range (`-2^60`).
    pub const FIXNUM_MIN: i64 = crate::tagged::SMALL_MIN;
    /// Inclusive upper bound of the fixnum value range (`2^60 - 1`).
    pub const FIXNUM_MAX: i64 = crate::tagged::SMALL_MAX;
}

pub use arena::{
    Arena, OffHeapScope, STACK_HEAP_RESERVED_WORDS, clear_young_alloc_cap, current_arena_ptr,
    request_young_capacity, set_young_alloc_cap, set_young_stack_words,
    take_young_capacity_request, young_alloc_pressure, young_native_stack_limit, young_stack_words,
};
#[cfg(feature = "unsafe-arena")]
pub use arena::{ArenaOwner, CurrentArenaGuard, enter_current_arena, invalidate_current_arena};
#[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
pub use arena::{
    FREED_OWNER, addr_foreign_owner, clear_freeing_owner, leak_poison_enabled, record_freed_range,
    record_owner_ranges, set_freeing_owner,
};
pub use atom_index::AtomIndex;
pub use atom_registry::{AtomEntry, AtomRegistry};
pub use bif_ref::{BifRef, BifResolver, BifSymbolizer};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use binary_builder::SelectedBinaryBuilderReservationFailure;
pub use binary_builder::{BinaryBuilder, BuildError, BuildFlags, ValueFail};
#[doc(hidden)]
pub use binary_storage::BinaryRefcInfo;
pub use bit_binary::{BitBinary, BitstringBoundsError};
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
pub use execution_word::{
    ActivatedModuleLiteralCohort, ActivatedModuleLiteralRole, ActivatedModuleLiteralSelection,
    ActivatedModuleLiteralSemanticCapability, ActivatedModuleLiteralTermRef, BuiltTerm,
    CanonicalMapBuildBudget, DecodedExecutionWord, DecodedFragmentStorageWord,
    DeferredMagicReferenceSave, DetachedTerm, DirectKind, DirectReference, ExecutionPrimaryTag,
    ExecutionWord, ExecutionWordError, ExecutionWordProof, ExternalKind, ExternalReference,
    FragmentBackingRejection, FragmentBackingV1, FragmentBigIntSign, FragmentBuildRejection,
    FragmentLifecycleSnapshot, FragmentNumericPayloadRejection, FragmentObjectShape,
    FragmentObjectStart, FragmentOwnerGeneration, FragmentReference, FragmentReferenceKind,
    FragmentResourcePayloadRejection, FragmentRootLocation, FragmentRootShape,
    FragmentShareRejection, FragmentStorageSealCandidate, FragmentStorageWord,
    FragmentStorageWordError, FragmentVmDomain, FragmentVmOwner, LexicalFconvF64,
    LexicalFunctionArityArgument, LexicalTermClass, LocalFragmentBuilding, LocalFragmentManifest,
    MAX_DEFERRED_MAGIC_REFERENCE_SAVES, MAX_EXECUTION_EXTERNAL_OFFSET_WORDS,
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
    OwnedTermNativeRecordHeader, OwnedTermPublicationRejection, OwnedTermRolePath,
    OwnedTermRolePathRejection, OwnedTermRoleSelection, OwnedTermRoleSelectionFailure,
    OwnedTermRoleSelectionRejection, OwnedTermRootGroup, OwnedTermTermBuildPreparationRejection,
    OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorFailure,
    OwnedTermVisitCursorProgress, OwnedTermVisitCursorRejection, OwnedTermVisitEvent,
    OwnedTermVisitFailure, OwnedTermVisitor, PersistentRoot, PersistentRootPublicationRejection,
    PortableImmediate, PortableImmediateRejection, PreparedGetMapElementsSelectionBatch,
    PreparedLexicalSemanticOperandRef, PreparedLexicalSemanticPurpose,
    PreparedLexicalSemanticResult, PreparedLexicalSemanticWorkspace,
    PreparedLexicalSemanticWorkspaceFailure, PreparedLexicalSemanticWorkspaceProgress,
    PreparedLexicalSemanticWorkspaceRejection, PreparedMapUpdateCandidateRouteReport,
    PreparedMapUpdateCandidateSemanticFailure, PreparedMapUpdateCandidateSemanticProgress,
    PreparedMapUpdateCandidateSemanticRejection, PreparedMapUpdateCandidateSemanticWorkspace,
    PreparedMapUpdateFlatPromotion, PreparedMapUpdatePointReceipt, PreparedMapUpdatePointRoute,
    PreparedMapUpdateResidentRootSet, PreparedMapUpdateResidentSemanticRootNeed,
    PreparedMapUpdateSemanticBindingCapacity, PreparedMapUpdateSemanticPlanReceipt,
    PreparedMapUpdateSemanticPlanRejection, PreparedMapUpdateSourceKind,
    PreparedModuleLiteralTermBuild, PreparedModuleLiteralValueBatch, PreparedOwnedTerm,
    PreparedOwnedTermCohort, PreparedOwnedTermImportBatch, PreparedOwnedTermTermBuild,
    PreparedResidentBinaryMatchSource, PreparedResidentBinaryMatchValue,
    PreparedResidentMapSnapshotEntry, PreparedResidentMapSnapshotOrder,
    PreparedResidentMapSnapshotProgress, PreparedTermBuild, PreparedTermBuildPlan,
    PrimLoaderPersistentTermSeed, PrimLoaderPersistentTermSeedRejection,
    RecoverableOwnedTermTermBuildPreparationFailure, RecoverablePreparedOwnedTermTermBuild,
    RegionOwnerGeneration, RegionRootLocus, RegionRootScanIdentity, RegionRootValidationRejection,
    RegionSetBinarySizeInteger, RegionSetCollectionCommit, RegionSetCollectionExcludedReachability,
    RegionSetCollectionKind, RegionSetCollectionRejection, RegionSetCollectionReport,
    RegionSetCollectionRootRange, RegionSetDetachedMailboxCohort,
    RegionSetDetachedMailboxInstallCommit, RegionSetDetachedMessageCommit,
    RegionSetDetachedTermDetachRejection, RegionSetDetachedTermInstallCommit,
    RegionSetFragmentDetachCapacityNeed, RegionSetFragmentDetachCommit,
    RegionSetFragmentDetachProgress, RegionSetFragmentDetachRejection,
    RegionSetFragmentDetachReport, RegionSetFragmentDetachSession, RegionSetFragmentInstallCommit,
    RegionSetFragmentInstallFailure, RegionSetFragmentInstallRejection,
    RegionSetFragmentInstallReport, RegionSetFragmentInstallVHeapBase, RegionSetFunMetadata,
    RegionSetIntegerSignMagnitude, RegionSetListItem, RegionSetListVisit,
    RegionSetMapUpdatePointCommit, RegionSetMapUpdatePointFailure,
    RegionSetMapUpdatePointRejection, RegionSetModuleLiteralTermBuildCommit,
    RegionSetNativeRecordFieldIdentity, RegionSetNativeRecordFieldProjection,
    RegionSetNativeRecordRef, RegionSetNumber, RegionSetOwnedTermCohortInstallCommit,
    RegionSetOwnedTermTermBuildCommit, RegionSetOwner, RegionSetOwnerBuildRejection,
    RegionSetPersistentMapPairFailure, RegionSetPersistentMapPairRejection,
    RegionSetPersistentMapSnapshotCheckpoint, RegionSetPersistentMapSnapshotDirection,
    RegionSetPersistentMapSnapshotRole, RegionSetPersistentMapSnapshotStep, RegionSetPinnedTerm,
    RegionSetPinnedTermBatchRejection, RegionSetPinnedTermRejection,
    RegionSetPortableHashAlgorithm, RegionSetPortableHashCapacityNeed,
    RegionSetPortableHashProgress, RegionSetPortableHashRejection,
    RegionSetPortableHashSemanticRootAdmission, RegionSetPortableHashSession,
    RegionSetResidentListCell, RegionSetTermBuildCommit, RegionSetTermBuildRejection,
    RegionSetTermProjectionRejection, RegionSetTermRef, RegionSetTermRefRejection,
    RegionSetTermWalkControl, RegionSetTermWalkEdge, RegionSetTermWalkEvent,
    RegionSetTermWalkVisit, ResidentBinaryMatchFlags, RootGroup, RootId,
    RustPanicReasonBuildRejection, SchedulerTermLease, SchedulerTermLeaseRejection,
    SealedUniqueFragment, SegmentId, SelectedUniqueFragmentRoot, SharedFragmentRoot,
    SharedFragmentRootGroup, SharedImmutableFragment, SharedRootPublicationRejection,
    StorageCoordinateError, StructuralFragmentSealError, StructuralFragmentSealRejection,
    StructuralFragmentSealReport, StructuralFragmentSealSuccess, StructuralFragmentSegment,
    TermBuildAtomResolver, TermBuildPlanPreparationRejection, TermBuildRoot, TermBuildRootCohort,
    TermBuildRootMap, TermBuildRootMapRejection, TermBuilder, TermDomainClockRejection,
    TermDomainLifecycleSnapshot, TermDomainOwner, TermPublicationPhase, TermScopeEpoch,
    TrapTuple2BuildRejection, UniqueFragmentIdentity, UniqueFragmentTransferRejection,
    ValidatedFragmentStorageProof, WordCount, WordOffset, execution_word_proof,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use execution_word::{
    RegionSetWritableAppendCommit, RegionSetWritableAppendFailure, RegionSetWritableAppendMode,
    RegionSetWritableAppendRejection, RegionSetWritableTailFinishRejection,
};
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[doc(hidden)]
pub use execution_word::{
    ResidentEtsHashCandidate, ResidentEtsHashMutationFailure, ResidentEtsHashPreparedMutation,
    ResidentEtsHashPreparedRemoval, ResidentEtsHashQueryRoute, ResidentEtsHashRemovalFailure,
    ResidentEtsHashSelectedRoute, ResidentEtsHashSnapshot, ResidentEtsHashSnapshotStep,
    ResidentEtsHashStatistics, ResidentEtsHashStoreVersion, ResidentEtsObjectCursor,
    ResidentEtsSetErase, ResidentEtsSetLookupFailure, ResidentEtsSetMutation,
    ResidentEtsSetMutationFailure, ResidentEtsSetMutationOutcome, ResidentEtsSetSnapshot,
    ResidentEtsSetSnapshotStep, ResidentEtsSetStoreRejection, ResidentEtsSetStoreVersion,
    ResidentPersistentTermCohortMutationFailure, ResidentPersistentTermErase,
    ResidentPersistentTermEraseFailure, ResidentPersistentTermInfoCursor,
    ResidentPersistentTermInfoProgress, ResidentPersistentTermLookupFailure,
    ResidentPersistentTermMutation, ResidentPersistentTermMutationFailure,
    ResidentPersistentTermPutNewOutcome, ResidentPersistentTermRejection,
    ResidentPersistentTermSnapshot, ResidentPersistentTermSnapshotStep,
    ResidentPersistentTermStoreVersion,
};
pub use float_fmt::{format_float, format_float_scientific};
pub use identity::{
    LocalPidIdentityKey, LocalRefIdentityKey, NodeName, Pid, Port, Ref, magic_ref_counter_words,
    next_ref_counter, ref_counter_words, ref_counter_words_with_thread_id,
};
#[cfg(feature = "legacy-owning-term-abi")]
#[doc(hidden)]
pub use legacy_owning_term_abi::LegacyOwningTermAbi;
pub use magic::{MagicPayload, MagicReferenceRecovery, MagicReferenceSaveError};
pub use match_context::{BinaryMatchContext, BitExtractError, BitPositionError, FieldFlags};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use migration_term_family::{MigrationTermFamily, OwnerDescriptorFamilyCode};
#[doc(hidden)]
pub use native_resource::{
    NativeResourceAllocationLease, NativeResourceAllocationManifest, NativeResourceBinaryLease,
    WeakNativeResourceAllocationLease,
};
pub use off_heap::{OffHeapTerm, TupleElementError};
pub use otp_hamt::MapKeyHasher64;
pub use repr_view::{ReprOwned, ReprView, ReprViewMut};
pub use resource::{ErasedResource, ResourceRef};
#[cfg(feature = "test-observability")]
pub use storage_observation::{
    BoxedTermKind, TermCloneAction, TermConsStorage, TermCopyMode, TermCopyRequest, TermDropAction,
    TermStorageObservationSnapshot, reset_term_storage_observation, take_term_storage_observation,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub use term::StagedWritableAppend;
pub use term::{
    FunClosure, FunKind, HamtStore, MapKeyBuildHasher, NativeRecord, SortedMap, Term,
    atom_display_string, bigint_to_f64, biguint_to_f64,
};
#[doc(hidden)]
pub use term::{
    HamtIterationSnapshot, HamtIterationSnapshotBuilder, HamtIterationSnapshotData, WritableAppend,
    WritableAppendFailure, WritableAppendMode, WritableAppendRejection,
};
#[doc(hidden)]
pub use transfer::{TermTransferError, transfer_off_heap_term_to_vm};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use vm_identity::TermDomainOwnerClaimRejection;
#[doc(hidden)]
pub use vm_identity::{
    ExternalNodeLease, IdentityClassificationError, LocalTextRef, LocalTextRefError,
    LocalTextRefKind, NodeIdentityCollision, NodeIdentityReservation, VmActiveIdentityError,
    VmIdentityDomain, VmIdentityError, VmIdentityIncarnationToken, VmIdentityLifecycleError,
    VmIdentityRuntimeOwner, VmWireIdentity,
};
