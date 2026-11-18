//! Private selected encoding and structural seal for `execution-word-v1`,
//! `fragment-word-v1`, and `object-header-v1`.
//!
//! This module fixes one representation contract and contains the private
//! B5 RegionSet owner,
//! guarded append and projection core, root-admission identity, Fragment
//! lifecycle, and typed build and transfer authorities used by the selected
//! `dreamvm-gc::ProcessHeap`. All minting and raw
//! classification stays behind
//! [`ExecutionWordProof`]. Decoding a direct word yields an address candidate
//! only. A heap owner must validate that candidate
//! against its live allocation and recover provenance from the allocation's
//! own pointer before any dereference.

mod atom_resolver;
mod ets_store;
mod fragment_lifecycle;
mod fragment_storage;
mod hamt_layout;
mod otp_internal_hash;
pub(in crate::execution_word) use otp_internal_hash::otp_internal_hash_source;

/// Hash a canonical atom with the selected OTP map-key stream.
#[doc(hidden)]
#[must_use]
pub fn exact_hash_atom(atom: &erly_symbols::Atom) -> u64 {
    otp_internal_hash::otp_internal_hash_scalar(&persistent_map_store::SemanticScalar::Atom(
        persistent_map_store::SemanticAtom::from_str(atom.as_str()),
    ))
    .expect("a canonical atom is an admitted OTP scalar")
}

/// Hash the fixed atom triple used by the scheduler's `ac_tab` keys.
///
/// The triple uses the same stream as resident ETS keys and stays in fixed
/// inline scratch. General keys continue through the yielding owner path.
#[doc(hidden)]
#[must_use]
pub fn exact_hash_atom_tuple3(atoms: [&erly_symbols::Atom; 3]) -> u64 {
    otp_internal_hash::otp_internal_hash_fixed_atom_tuple(&atoms.map(|atom| atom.as_str()))
}
mod owned_term_visit;
mod persistent_map;
mod persistent_map_store;
pub use persistent_map_store::{
    LexicalBoundedMapField, LexicalSocketAddress, LexicalSocketControlData,
    LexicalSocketControlMessage, LexicalSocketControlValue, LexicalSocketField,
    LexicalSocketIovPrefix, LexicalSocketScalar, OwnedTermContainerShape,
    OwnedTermContainerShapeProgress, OwnedTermExactCompareProgress, OwnedTermExactCompareWorkspace,
    OwnedTermValueProjectionProgress, RegionSetOwnerResourceMapFields,
};
#[cfg(feature = "map-census-consumer")]
#[doc(hidden)]
pub use region_set::run_map_census_consumer;
mod persistent_term_store;
mod portable_hash_stream;
mod region_set;

pub(in crate::execution_word) use region_set::prepare_activated_module_literal_hamt_cohort;
pub(in crate::execution_word) use term_domain::PreparedActivatedModuleLiteralHamtCohort;
mod structural_fragment;
pub(crate) mod term_domain;

use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::ptr::NonNull;
use std::rc::Rc;

/// Allocation-free semantic family projected by one lexical term authority.
///
/// The classification contains only BEAM-visible scalar facts. It exposes no
/// execution word, owner coordinate, Fragment root, Store, or backing handle.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LexicalTermClass {
    Integer,
    Float,
    Atom,
    Nil,
    Reference,
    Function,
    Port,
    Pid,
    Tuple { arity: usize },
    NativeRecord { fields: usize },
    Map { pairs: usize },
    ListCell,
    Resource,
    Binary { bit_len: u64 },
}

/// Immediate result of exact equality probing for one resident lexical term.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegionSetExactImmediate {
    Small(i64),
    Atom(erly_symbols::Atom),
    Nil,
}

/// Complete resident result of the existing exact-equality scalar probe.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegionSetExactProbe {
    Immediate(RegionSetExactImmediate),
    OtherClass(LexicalTermClass),
}

/// OTP lexical role used only by the `bs_create_bin` UTF sizing pass.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OtpUtfSizingRole {
    Small(i64),
    Atom(erly_symbols::Atom),
    Nil,
    InternalPid { id: u32, serial: u32 },
    InternalPort { id: u64 },
    High,
}

/// Allocation-free result of the BEAM numeric to floating-point projection.
///
/// The badarith arm is semantic, not a storage rejection. It lets a lexical
/// opcode distinguish an invalid numeric operand from malformed owner state
/// without retaining a term, word, or owner coordinate.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LexicalFconvF64 {
    /// One finite OTP-compatible conversion result.
    Value(f64),
    /// The source is not numeric or its magnitude overflows a finite float.
    Badarith,
}

/// Allocation-free classification of an `is_function/2` arity operand.
///
/// `NeverMatches` is a nonnegative integer outside the callable arity range.
/// `Invalid` is a negative integer or a noninteger. Keeping those cases
/// distinct preserves the direct BIF contract while guard opcodes may route
/// both to their failure label.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LexicalFunctionArityArgument {
    /// One nonnegative arity in the callable range.
    Exact(u32),
    /// One nonnegative integer outside the callable range.
    NeverMatches,
    /// A negative integer or a noninteger operand.
    Invalid,
}

pub use atom_resolver::AtomResolver;
pub use ets_store::{
    ResidentEtsHashAnchorTransform, ResidentEtsHashBorrowedCandidates, ResidentEtsHashCandidate,
    ResidentEtsHashKeyCursor, ResidentEtsHashMutationFailure, ResidentEtsHashPreparedMutation,
    ResidentEtsHashPreparedRemoval, ResidentEtsHashQueryRoute, ResidentEtsHashRemovalFailure,
    ResidentEtsHashSelectedRoute, ResidentEtsHashSlotCursor, ResidentEtsHashSlotStep,
    ResidentEtsHashSnapshot, ResidentEtsHashSnapshotStep, ResidentEtsHashStatistics,
    ResidentEtsHashStoreVersion, ResidentEtsObjectCursor, ResidentEtsSetStoreRejection,
};
pub use fragment_lifecycle::{
    DetachedTerm, FragmentBuildRejection, FragmentOwnerGeneration, FragmentShareRejection,
    FragmentVmDomain, FragmentVmOwner, LocalFragmentBuilding, LocalFragmentManifest, OwnedTerm,
    OwnedTermCohort, OwnedTermCohortPreparation, OwnedTermCohortPreparationRejection,
    OwnedTermCohortRejection, OwnedTermImportBatchPreparationRejection,
    OwnedTermInstallPreparationRejection, OwnedTermIter, OwnedTermPublicationRejection,
    OwnedTermRootGroup, OwnedTermRootGroupPreparation, PreparedOwnedTerm, PreparedOwnedTermCohort,
    PreparedOwnedTermImportBatch, ResidentLiteralArea, ResidentLiteralAreaAdmission,
    ResidentLiteralAreaAdmissionRejection, ResidentLiteralAreaBuildRejection, RootGroup, RootId,
    SealedUniqueFragment, SharedFragmentRoot, SharedFragmentRootGroup, SharedImmutableFragment,
    SharedRootPublicationRejection, UniqueFragmentIdentity,
};
pub use fragment_storage::{
    DecodedFragmentStorageWord, FragmentReference, FragmentReferenceKind, FragmentStorageWord,
    FragmentStorageWordError, MAX_FRAGMENT_SEGMENT_ID, SegmentId, WordCount, WordOffset,
};
pub use owned_term_visit::{
    DeferredMagicReferenceSave, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor,
    OwnedTermFunHeader, OwnedTermNativeRecordHeader, OwnedTermNodePublicationRejection,
    OwnedTermNodeSource, OwnedTermRolePath, OwnedTermRoleSelection, OwnedTermRoleSelectionFailure,
    OwnedTermRoleSelectionRejection, OwnedTermVisitControl, OwnedTermVisitCursor,
    OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection, OwnedTermVisitEvent, OwnedTermVisitFailure, OwnedTermVisitor,
};
pub use persistent_map::{PersistentRoot, PortableImmediate, PortableImmediateRejection};
#[doc(hidden)]
pub use persistent_map_store::{PersistentMapMutation, PersistentMapStore};
pub use persistent_term_store::{
    ResidentPersistentTermBorrowedCandidates, ResidentPersistentTermCohortMutationFailure,
    ResidentPersistentTermEraseFailure, ResidentPersistentTermInfoCursor,
    ResidentPersistentTermInfoProgress, ResidentPersistentTermLookupFailure,
    ResidentPersistentTermMutationFailure, ResidentPersistentTermPutNewOutcome,
    ResidentPersistentTermRejection, ResidentPersistentTermRelease, ResidentPersistentTermSnapshot,
    ResidentPersistentTermSnapshotStep, ResidentPersistentTermStoreVersion,
};
pub use region_set::{
    ActivatedInlineMapQuery, ActivatedInlineMapValue, BuiltTerm, CanonicalMapBuildBudget,
    DirectBinaryArithOp, DirectMapLookupOutcome, DirectMapProbeKey, FastBinaryArithResult,
    FlatMapImmediateLookup, LocalFunAllocationInput, ModuleLiteralTermBuildPreparationRejection,
    NonemptyListFastPath, OwnedBinaryBytes, OwnedBitstringBytes,
    OwnedTermTermBuildPreparationRejection, PortableSmallMessage, PreparedDirectHamtInsertRoute,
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
    PreparedMapUpdateSourceKind, PreparedModuleLiteralTermBuild, PreparedOwnedTermTermBuild,
    PreparedRegionSetSameOwnerMessageConversion, PreparedResidentBinaryMatchCompletion,
    PreparedResidentBinaryMatchSource, PreparedResidentBinaryMatchValue,
    PreparedResidentMapIterationRun, PreparedResidentMapIterationSelection,
    PreparedResidentMapSnapshotEntry, PreparedResidentMapSnapshotOrder,
    PreparedResidentMapSnapshotProgress, PreparedResidentScalarSnapshotBatch, PreparedTermBuild,
    PreparedTermBuildCohortPlan, PreparedTermBuildPlan, PreparedTermBuildPlanTransfer,
    PreparedTermBuildTransfer, RegionRootLocus, RegionRootScanIdentity,
    RegionRootValidationRejection, RegionSetBinaryInput, RegionSetBinarySizeInteger,
    RegionSetBoundRootAdmissionView, RegionSetBoundedMapProjection, RegionSetCollectionCommit,
    RegionSetCollectionExcludedReachability, RegionSetCollectionKind,
    RegionSetCollectionMarkedFacts, RegionSetCollectionRejection, RegionSetCollectionRootRange,
    RegionSetCollectionRootSelection, RegionSetDeferredCollection, RegionSetDetachedMailboxCohort,
    RegionSetDetachedMessageCommit, RegionSetDetachedTermDetachRejection,
    RegionSetEtfEncodeIdentity, RegionSetEtfEncodeMapCursor, RegionSetEtfEncodeStep,
    RegionSetEtfEncodeValue, RegionSetFlatMapMergeReuseStep, RegionSetFlatMergeCollectionRefresh,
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
    RegionSetPersistentMapPairFailure, RegionSetPersistentMapPairRejection,
    RegionSetPersistentMapSnapshotDirection, RegionSetPersistentMapSnapshotRole,
    RegionSetPinnedRootScratch, RegionSetPinnedTerm, RegionSetPinnedTermBatchRejection,
    RegionSetPinnedTermOwnerRestoreStorage, RegionSetPinnedTermOwnerTransferStorage,
    RegionSetPinnedTermRejection, RegionSetPinnedTermTransfer,
    RegionSetPinnedTermTransferRejection, RegionSetPortableHashAlgorithm,
    RegionSetPortableHashCapacityNeed, RegionSetPortableHashProgress,
    RegionSetPortableHashRejection, RegionSetPortableHashSession,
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
    ResidentBinaryMatchWords, ResidentProcessDictionary, ResidentProcessDictionaryCandidate,
    ResidentProcessDictionaryCandidateRejection, ResidentProcessDictionaryEntry,
    ResidentProcessDictionaryReadError, RetainedBinaryRange, SelectedSendCopyObservation,
    SelectedSendCopyRole, SelectedSendLiteralAdmissionFailure, SelectedSendLiteralClaims,
    SelectedTermBuildProgress, SelectedTermBuildSession, SelectedTermBuildSessionTransfer,
    SelectedTermBuildStep, TermBuildPlanPreparationRejection, TermBuildRootCohort,
    TermBuildRootMap, TermBuildRootMapRejection, TermBuilder, YoungAllocError, YoungBuildEvent,
    YoungBuildIdentity, YoungBuildLayout, YoungBuildSource, YoungCursor, YoungCursorCommit,
};
pub use region_set::{
    RegionSetWritableAppendMode, RegionSetWritableAppendRejection,
    RegionSetWritableTailFinishRejection,
};
pub use structural_fragment::{
    FragmentBackingRejection, FragmentBackingV1, FragmentBigIntSign, FragmentLeaseIdRejection,
    FragmentNumericPayloadRejection, FragmentObjectShape, FragmentObjectStart,
    FragmentRootLocation, FragmentRootShape, FragmentStorageSealCandidate,
    StructuralFragmentSealRejection, ValidatedFragmentStorageProof,
};
#[cfg(test)]
pub use structural_fragment::{StructuralFragmentSealReport, StructuralFragmentSegment};
pub use term_domain::{
    ActivatedModuleLiteralCohort, ActivatedModuleLiteralSelection,
    ActivatedModuleLiteralSemanticCapability, ActivatedModuleLiteralTermRef,
    ModuleLiteralActivationIdentity, ModuleLiteralActivationRejection, ModuleLiteralInput,
    ModuleLiteralLocalFun, ModuleLiteralValueBatchPreparationRejection,
    PreparedModuleLiteralValueBatch, PublicLiteralAreaRoot, RegionOwnerGeneration,
    RustPanicReasonBuildRejection, SchedulerTermLease, SchedulerTermLeaseRejection,
    ScopedModuleActivationLease, TermDomainClockRejection, TermDomainLifecycleSnapshot,
    TermDomainOwner, TermPublicationPhase, TermScopeEpoch,
};

const TAG_BITS: u32 = 3;
const TAG_MASK: u64 = 0b111;
const WORD_BYTES: u64 = 8;
pub(super) const BINARY_WINDOW_INLINE: u64 = 0x4249_4e41_5259_0001;
pub(super) const BINARY_WINDOW_LEASED: u64 = 0x4249_4e41_5259_0002;
pub(super) const BINARY_WINDOW_ALIAS: u64 = 0x4249_4e41_5259_0003;
pub(super) const BINARY_WINDOW_ACTIVE_WRITABLE: u64 = 0x4249_4e41_5259_0004;
pub(super) const BINARY_WINDOW_MATCH_BACKING: u64 = 0x4249_4e41_5259_0005;
pub(super) const BINARY_WINDOW_TEMP_INLINE: u64 = 0x4249_4e41_5259_0007;
pub(super) const BINARY_WINDOW_PADDED_INLINE: u64 = 0x4249_4e41_5259_0008;

const SPECIAL_NIL: u64 = 0;
const SPECIAL_NON_VALUE: u64 = 4;
const LOCAL_PID_TAG: u64 = 0b1110;
const LOCAL_PID_ID_LIMIT: u32 = 1 << 28;
const SPECIAL_EMPTY_TUPLE: u64 = 2;

const ATOM_INDEX_BITS: u32 = 24;
const MAX_ATOM_INDEX: u32 = (1_u32 << ATOM_INDEX_BITS) - 1;

const OWNER_SLOT_BITS: u32 = 28;
const OWNER_SLOT_SHIFT: u32 = TAG_BITS;
const OWNER_SLOT_MASK: u64 = (1_u64 << OWNER_SLOT_BITS) - 1;
const EXTERNAL_OFFSET_SHIFT: u32 = OWNER_SLOT_SHIFT + OWNER_SLOT_BITS;
const EXTERNAL_OFFSET_BITS: u32 = 64 - EXTERNAL_OFFSET_SHIFT;

const CONTROL_CLASS_SHIFT: u32 = TAG_BITS;
const CONTROL_CLASS_BITS: u32 = 3;
const CONTROL_CLASS_MASK: u64 = (1_u64 << CONTROL_CLASS_BITS) - 1;
const CONTROL_HEADER: u64 = 0;
const CONTROL_FORWARD: u64 = 1;
const CONTROL_UNINITIALIZED: u64 = 2;
const CONTROL_FREE: u64 = 3;

const HEADER_KIND_SHIFT: u32 = CONTROL_CLASS_SHIFT + CONTROL_CLASS_BITS;
const HEADER_KIND_BITS: u32 = 8;
const HEADER_KIND_MASK: u64 = (1_u64 << HEADER_KIND_BITS) - 1;
const HEADER_PAYLOAD_SHIFT: u32 = HEADER_KIND_SHIFT + HEADER_KIND_BITS;
const HEADER_PAYLOAD_BITS: u32 = 64 - HEADER_PAYLOAD_SHIFT;
const FORWARD_PAYLOAD_SHIFT: u32 = CONTROL_CLASS_SHIFT + CONTROL_CLASS_BITS;

const SMALL_MIN: i64 = crate::fixnum::FIXNUM_MIN;
const SMALL_MAX: i64 = crate::fixnum::FIXNUM_MAX;

/// Largest one-based external owner slot carried by an execution word.
pub const MAX_EXECUTION_EXTERNAL_OWNER_SLOT: u32 = OWNER_SLOT_MASK as u32;
/// Largest word offset carried by an external execution word.
pub const MAX_EXECUTION_EXTERNAL_OFFSET_WORDS: u64 = (1_u64 << EXTERNAL_OFFSET_BITS) - 1;
/// Largest payload count carried by one flat object header.
pub const MAX_OBJECT_HEADER_PAYLOAD_WORDS: u64 = (1_u64 << HEADER_PAYLOAD_BITS) - 1;

const MAX_PROCESS_HEAP_WORDS: u64 = 1_u64 << HEADER_PAYLOAD_BITS;
const MAX_FORWARD_OFFSET_WORDS: u64 = MAX_PROCESS_HEAP_WORDS - 1;

/// Primary three-bit class of `execution-word-v1`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ExecutionPrimaryTag {
    /// Direct address of a process-local headered object.
    DirectBoxed = 0b000,
    /// Direct address of a process-local cons cell.
    DirectCons = 0b001,
    /// Signed small integer in the remaining 61 bits.
    Small = 0b010,
    /// Canonical 24-bit atom registry index.
    Atom = 0b011,
    /// Owner-slot-relative headered object.
    ExternalBoxed = 0b100,
    /// Owner-slot-relative cons cell.
    ExternalCons = 0b101,
    /// Nil or the interpreter-private non-value sentinel.
    Special = 0b110,
    /// Heap-private header, forwarding, or allocator state.
    HeapControl = 0b111,
}

impl ExecutionPrimaryTag {
    /// Every primary tag in exact bit order.
    pub const ALL: [Self; 8] = [
        Self::DirectBoxed,
        Self::DirectCons,
        Self::Small,
        Self::Atom,
        Self::ExternalBoxed,
        Self::ExternalCons,
        Self::Special,
        Self::HeapControl,
    ];

    /// Raw three-bit value.
    #[must_use]
    pub const fn bits(self) -> u64 {
        self as u64
    }
}

const _: () = {
    assert!(size_of::<u64>() == 8);
    assert!(size_of::<usize>() == 8);
    assert!(size_of::<*const ()>() == 8);
    assert!(align_of::<u64>() == 8);
    assert!(ExecutionPrimaryTag::DirectBoxed.bits() == 0);
    assert!(ExecutionPrimaryTag::DirectCons.bits() == crate::fixnum::HEAP_TAG_MAX);
    assert!(ExecutionPrimaryTag::Small.bits() == crate::fixnum::SMALL_TAG);
    assert!(ExecutionPrimaryTag::Atom.bits() == 3);
    assert!(ExecutionPrimaryTag::Special.bits() == crate::fixnum::NIL_WORD & TAG_MASK);
    assert!(ExecutionPrimaryTag::HeapControl.bits() == crate::fixnum::TAG_MASK);
    assert!(SMALL_MIN == crate::fixnum::FIXNUM_MIN);
    assert!(SMALL_MAX == crate::fixnum::FIXNUM_MAX);
    assert!(MAX_EXECUTION_EXTERNAL_OWNER_SLOT == crate::external_manifest::MAX_EXTERNAL_OWNER_SLOT);
    assert!(MAX_PROCESS_HEAP_WORDS == 1_u64 << 50);
    assert!(((1_u64 << 24) - 1 + 1) * WORD_BYTES < 64 * 1024 * 1024 * 1024);
};

/// Direct process-address shape.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectKind {
    /// Headered object.
    Boxed,
    /// Headerless two-word cons cell.
    Cons,
}

impl DirectKind {
    const fn tag(self) -> ExecutionPrimaryTag {
        match self {
            Self::Boxed => ExecutionPrimaryTag::DirectBoxed,
            Self::Cons => ExecutionPrimaryTag::DirectCons,
        }
    }
}

/// External owner-relative shape.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExternalKind {
    /// Headered object.
    Boxed,
    /// Headerless two-word cons cell.
    Cons,
}

impl ExternalKind {
    const fn tag(self) -> ExecutionPrimaryTag {
        match self {
            Self::Boxed => ExecutionPrimaryTag::ExternalBoxed,
            Self::Cons => ExecutionPrimaryTag::ExternalCons,
        }
    }
}

/// Structurally decoded direct address candidate.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectReference {
    kind: DirectKind,
    address: u64,
}

impl DirectReference {
    /// Direct object shape.
    #[must_use]
    pub const fn kind(self) -> DirectKind {
        self.kind
    }

    /// Numeric address candidate.
    ///
    /// This value carries no provenance or lifetime authority.
    #[must_use]
    pub const fn address(self) -> u64 {
        self.address
    }
}

/// Structurally decoded external owner-relative reference.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ExternalReference {
    kind: ExternalKind,
    owner_slot: u32,
    word_offset: u64,
}

impl ExternalReference {
    /// External object shape.
    #[must_use]
    pub const fn kind(self) -> ExternalKind {
        self.kind
    }

    /// One-based owner slot.
    #[must_use]
    pub const fn owner_slot(self) -> u32 {
        self.owner_slot
    }

    /// Zero-based word offset within the owner.
    #[must_use]
    pub const fn word_offset(self) -> u64 {
        self.word_offset
    }
}

/// Structurally decoded execution word.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodedExecutionWord {
    /// Direct address candidate. An owner scope must validate it.
    Direct(DirectReference),
    /// Signed i60 immediate.
    Small(i64),
    /// Canonical atom registry index.
    Atom(u32),
    /// External owner-relative reference. A ticket must validate it.
    External(ExternalReference),
    /// Same-VM internal PID fields; projection requires the owning VM.
    LocalPid { id: u32, serial: u32 },
    /// Empty list.
    Nil,
    /// Canonical zero-word tuple.
    EmptyTuple,
    /// Interpreter-private non-value sentinel.
    NonValue,
}

/// Exact private 64-bit non-owning execution word.
///
/// This proof-visible type has no public raw constructor or decoder. It is
/// inert `Send + Sync` storage: moving or sharing its bits grants no owner,
/// provenance, lifetime, projection, root, or mutation authority. A direct
/// address remains only a candidate until a thread-bound owner scope validates
/// it and derives provenance from the live allocation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct ExecutionWord {
    raw: u64,
}

const _: () = {
    assert!(size_of::<ExecutionWord>() == 8);
    assert!(align_of::<ExecutionWord>() == 8);
};

impl ExecutionWord {
    const fn from_bits(raw: u64) -> Self {
        Self { raw }
    }

    /// Encode a signed i60 immediate.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionWordError::SmallOutOfRange`] when `value` requires a
    /// bignum object.
    #[inline(always)]
    fn small(value: i64) -> Result<Self, ExecutionWordError> {
        if !(SMALL_MIN..=SMALL_MAX).contains(&value) {
            return Err(ExecutionWordError::SmallOutOfRange(value));
        }
        Ok(Self::from_bits(
            ((value as u64) << TAG_BITS) | ExecutionPrimaryTag::Small.bits(),
        ))
    }

    /// Encode a canonical atom registry index.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionWordError::AtomIndexOutOfRange`] above the 24-bit
    /// registry ceiling.
    #[inline(always)]
    fn atom(index: u32) -> Result<Self, ExecutionWordError> {
        if index > MAX_ATOM_INDEX {
            return Err(ExecutionWordError::AtomIndexOutOfRange(u64::from(index)));
        }
        Ok(Self::from_bits(
            (u64::from(index) << TAG_BITS) | ExecutionPrimaryTag::Atom.bits(),
        ))
    }

    /// Pack internal fields after the caller proves their VM provenance.
    #[inline(always)]
    fn local_pid(id: u32, serial: u32) -> Result<Self, ExecutionWordError> {
        if id >= LOCAL_PID_ID_LIMIT {
            return Err(ExecutionWordError::LocalPidIdOutOfRange(id));
        }
        Ok(Self::from_bits(
            (u64::from(serial) << 32) | (u64::from(id) << 4) | LOCAL_PID_TAG,
        ))
    }

    /// Encode the empty list.
    #[must_use]
    const fn nil() -> Self {
        Self::from_bits((SPECIAL_NIL << TAG_BITS) | ExecutionPrimaryTag::Special.bits())
    }

    /// Encode the canonical zero-word tuple.
    const fn empty_tuple() -> Self {
        Self::from_bits((SPECIAL_EMPTY_TUPLE << TAG_BITS) | ExecutionPrimaryTag::Special.bits())
    }

    /// Encode the interpreter-private non-value sentinel.
    #[must_use]
    const fn non_value() -> Self {
        Self::from_bits((SPECIAL_NON_VALUE << TAG_BITS) | ExecutionPrimaryTag::Special.bits())
    }

    /// Encode a direct process address without exposing its provenance.
    ///
    /// The word is only an address token. A process owner must later recover a
    /// pointer from its own live allocation anchor.
    ///
    /// # Errors
    ///
    /// Rejects a null or non-eight-aligned pointer.
    #[inline(always)]
    fn direct<T>(pointer: NonNull<T>, kind: DirectKind) -> Result<Self, ExecutionWordError> {
        let address = u64::try_from(pointer.as_ptr().addr())
            .map_err(|_| ExecutionWordError::UnsupportedPointerWidth)?;
        Self::direct_address(address, kind)
    }

    #[inline(always)]
    fn direct_address(address: u64, kind: DirectKind) -> Result<Self, ExecutionWordError> {
        if address == 0 {
            return Err(ExecutionWordError::NullDirectAddress);
        }
        if address & TAG_MASK != 0 {
            return Err(ExecutionWordError::UnalignedDirectAddress(address));
        }
        Ok(Self::from_bits(address | kind.tag().bits()))
    }

    /// Encode an owner-slot-relative external reference.
    ///
    /// # Errors
    ///
    /// Rejects slot zero, a slot above the 28-bit ceiling, or an offset above
    /// the 33-bit ceiling.
    #[inline(always)]
    fn external(
        kind: ExternalKind,
        owner_slot: u32,
        word_offset: u64,
    ) -> Result<Self, ExecutionWordError> {
        if owner_slot == 0 {
            return Err(ExecutionWordError::ZeroExternalOwnerSlot);
        }
        if owner_slot > MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
            return Err(ExecutionWordError::ExternalOwnerSlotOutOfRange(u64::from(
                owner_slot,
            )));
        }
        if word_offset > MAX_EXECUTION_EXTERNAL_OFFSET_WORDS {
            return Err(ExecutionWordError::ExternalOffsetOutOfRange(word_offset));
        }
        Ok(Self::from_bits(
            (word_offset << EXTERNAL_OFFSET_SHIFT)
                | (u64::from(owner_slot) << OWNER_SLOT_SHIFT)
                | kind.tag().bits(),
        ))
    }

    /// Validate and retain one arbitrary raw execution word.
    ///
    /// # Errors
    ///
    /// Returns the exact structural error for malformed, reserved, or
    /// heap-private encodings.
    #[inline(always)]
    fn from_raw(raw: u64) -> Result<Self, ExecutionWordError> {
        let word = Self::from_bits(raw);
        Self::decode_raw(raw)?;
        Ok(word)
    }

    /// Decode one arbitrary raw execution candidate without granting owner
    /// authority.
    ///
    /// # Errors
    ///
    /// Rejects malformed and heap-private bit patterns.
    #[inline(always)]
    fn decode_raw(raw: u64) -> Result<DecodedExecutionWord, ExecutionWordError> {
        decode_execution_word(raw)
    }

    /// Raw 64-bit encoding.
    #[must_use]
    const fn raw(self) -> u64 {
        self.raw
    }

    /// Decode structure without granting dereference or owner authority.
    ///
    /// # Errors
    ///
    /// Rejects malformed and heap-private bit patterns.
    #[inline(always)]
    fn decode(self) -> Result<DecodedExecutionWord, ExecutionWordError> {
        Self::decode_raw(self.raw)
    }

    /// Whether this exact canonical encoding is a no-op in B5 reachability.
    ///
    /// Atom canonicality here is the execution encoding's 24-bit index bound;
    /// reachability does not resolve atom registry membership.
    ///
    /// Malformed atom and special encodings stay on the checked decode path
    /// so the trace can report their original location in FIFO order.
    #[inline(always)]
    fn is_canonical_b5_trace_noop(self) -> bool {
        match self.raw & TAG_MASK {
            tag if tag == ExecutionPrimaryTag::Small.bits() => {
                let value = (self.raw as i64) >> TAG_BITS;
                (SMALL_MIN..=SMALL_MAX).contains(&value)
            }
            tag if tag == ExecutionPrimaryTag::Atom.bits() => {
                self.raw >> TAG_BITS <= MAX_ATOM_INDEX as u64
            }
            tag if tag == ExecutionPrimaryTag::Special.bits() => {
                self.raw & 0b1111 == LOCAL_PID_TAG
                    || self.raw == SelfWord::NIL
                    || self.raw == SelfWord::NON_VALUE
                    || self.raw == SelfWord::EMPTY_TUPLE
            }
            _ => false,
        }
    }

    /// Decode a BEAM-visible value.
    ///
    /// # Errors
    ///
    /// Rejects every malformed form and the interpreter-private non-value
    /// sentinel.
    #[inline(always)]
    fn decode_public(self) -> Result<DecodedExecutionWord, ExecutionWordError> {
        match self.decode()? {
            DecodedExecutionWord::NonValue => Err(ExecutionWordError::InternalNonValueEscaped),
            value => Ok(value),
        }
    }

    /// Whether `self` is a structurally valid `Small` immediate.
    #[inline(always)]
    fn is_valid_small(self) -> bool {
        self.try_small().is_some()
    }

    /// Extract the signed integer value if `self` is a structurally valid `Small`.
    #[inline(always)]
    fn try_small(self) -> Option<i64> {
        if self.raw & TAG_MASK == ExecutionPrimaryTag::Small.bits() {
            let value = (self.raw as i64) >> TAG_BITS;
            if (SMALL_MIN..=SMALL_MAX).contains(&value) {
                return Some(value);
            }
        }
        None
    }

    /// Whether `self` is a structurally valid non-atom public immediate
    /// (`Small`, `Nil`, `EmptyTuple`, or `LocalPid`).
    #[inline(always)]
    fn is_valid_public_non_atom_immediate(self) -> bool {
        let raw = self.raw;
        match raw & TAG_MASK {
            tag if tag == ExecutionPrimaryTag::Small.bits() => {
                let value = (raw as i64) >> TAG_BITS;
                (SMALL_MIN..=SMALL_MAX).contains(&value)
            }
            tag if tag == ExecutionPrimaryTag::Special.bits() => {
                raw == SelfWord::NIL
                    || raw == SelfWord::EMPTY_TUPLE
                    || raw & 0b1111 == LOCAL_PID_TAG
            }
            _ => false,
        }
    }

    /// Extract the 24-bit atom index if `self` is a structurally valid `Atom`.
    #[inline(always)]
    fn try_atom_index(self) -> Option<u32> {
        if self.raw & TAG_MASK == ExecutionPrimaryTag::Atom.bits() {
            let index = self.raw >> TAG_BITS;
            if index <= u64::from(MAX_ATOM_INDEX) {
                return Some(index as u32);
            }
        }
        None
    }

    /// Extract the `DirectReference` if `self` is a structurally valid `Direct` word.
    #[inline(always)]
    fn try_direct_reference(self) -> Option<DirectReference> {
        let raw = self.raw;
        let tag = raw & TAG_MASK;
        if tag <= ExecutionPrimaryTag::DirectCons.bits() {
            let address = raw & !TAG_MASK;
            if address != 0 {
                let kind = if tag == ExecutionPrimaryTag::DirectBoxed.bits() {
                    DirectKind::Boxed
                } else {
                    DirectKind::Cons
                };
                return Some(DirectReference { kind, address });
            }
        }
        None
    }
}

/// Encoding and classification capability for the current execution word.
///
/// This zero-sized, thread-bound facade is the only exported minting and
/// raw-classification surface. The B5 RegionSet and process heap own storage,
/// roots, and liveness. Current storage uses these checked encodings; proof
/// tests exercise the same rules without acquiring heap ownership. A word
/// alone grants no authority to dereference an address or borrow a Fragment.
#[doc(hidden)]
#[derive(Debug)]
pub struct ExecutionWordProof {
    _thread_bound: PhantomData<Rc<()>>,
}

/// Obtain the execution-word encoding and classification facade.
///
/// The returned authority is thread-bound and carries no process, heap,
/// Fragment backing, segment-directory, seal, descriptor, or owner-table
/// capability.
#[doc(hidden)]
#[must_use]
pub const fn execution_word_proof() -> ExecutionWordProof {
    ExecutionWordProof {
        _thread_bound: PhantomData,
    }
}

impl ExecutionWordProof {
    /// Mint a checked signed i60 immediate.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionWordError::SmallOutOfRange`] when `value` requires a
    /// heap object.
    #[inline(always)]
    pub fn small(&self, value: i64) -> Result<ExecutionWord, ExecutionWordError> {
        ExecutionWord::small(value)
    }

    /// Mint a checked canonical atom index.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionWordError::AtomIndexOutOfRange`] when `index` uses
    /// reserved upper payload bits.
    #[inline(always)]
    pub fn atom(&self, index: u32) -> Result<ExecutionWord, ExecutionWordError> {
        ExecutionWord::atom(index)
    }

    /// Mint the canonical zero-word empty tuple.
    #[must_use]
    pub const fn empty_tuple(&self) -> ExecutionWord {
        ExecutionWord::empty_tuple()
    }

    /// Mint the canonical nil encoding.
    #[must_use]
    pub const fn nil(&self) -> ExecutionWord {
        ExecutionWord::nil()
    }

    /// Mint the interpreter-private non-value encoding.
    #[must_use]
    pub const fn non_value(&self) -> ExecutionWord {
        ExecutionWord::non_value()
    }

    /// Mint a checked direct address candidate.
    ///
    /// # Errors
    ///
    /// Rejects an unsupported pointer width or a null or unaligned address.
    #[inline(always)]
    pub fn direct<T>(
        &self,
        pointer: NonNull<T>,
        kind: DirectKind,
    ) -> Result<ExecutionWord, ExecutionWordError> {
        ExecutionWord::direct(pointer, kind)
    }

    /// Mint a checked external owner-relative reference.
    ///
    /// # Errors
    ///
    /// Rejects slot zero or a slot or word offset outside its selected field.
    #[inline(always)]
    pub fn external(
        &self,
        kind: ExternalKind,
        owner_slot: u32,
        word_offset: u64,
    ) -> Result<ExecutionWord, ExecutionWordError> {
        ExecutionWord::external(kind, owner_slot, word_offset)
    }

    /// Classify arbitrary bits without granting owner or dereference authority.
    ///
    /// # Errors
    ///
    /// Returns the exact malformed, reserved, or heap-private classification.
    #[inline(always)]
    pub fn classify_raw(&self, raw: u64) -> Result<DecodedExecutionWord, ExecutionWordError> {
        ExecutionWord::decode_raw(raw)
    }

    /// Classify an already validated execution word.
    ///
    /// # Errors
    ///
    /// Returns the exact malformed or heap-private classification.
    #[inline(always)]
    pub fn classify(
        &self,
        word: ExecutionWord,
    ) -> Result<DecodedExecutionWord, ExecutionWordError> {
        word.decode()
    }

    /// Classify an execution word at a BEAM-visible boundary.
    ///
    /// # Errors
    ///
    /// Rejects malformed forms and the interpreter-private non-value sentinel.
    #[inline(always)]
    pub fn classify_public(
        &self,
        word: ExecutionWord,
    ) -> Result<DecodedExecutionWord, ExecutionWordError> {
        word.decode_public()
    }

    /// Extract the signed integer value if `word` is a canonical `Small` immediate.
    #[must_use]
    #[inline(always)]
    pub fn try_small(&self, word: ExecutionWord) -> Option<i64> {
        word.try_small()
    }

    /// Extract the 24-bit atom index if `word` is a canonical `Atom` immediate.
    #[must_use]
    #[inline(always)]
    pub fn try_atom_index(&self, word: ExecutionWord) -> Option<u32> {
        word.try_atom_index()
    }

    /// Whether `word` is a canonical `Small` or `Nil` immediate.
    #[must_use]
    #[inline(always)]
    pub fn is_small_or_nil(&self, word: ExecutionWord) -> bool {
        word.is_valid_small() || word == ExecutionWord::nil()
    }

    /// Whether `word` is a canonical non-atom public immediate
    /// (`Small`, `Nil`, `EmptyTuple`, or `LocalPid`).
    #[must_use]
    #[inline(always)]
    pub fn is_public_non_atom_immediate(&self, word: ExecutionWord) -> bool {
        word.is_valid_public_non_atom_immediate()
    }

    /// Read raw execution bits for structural proof checks.
    #[must_use]
    pub const fn execution_bits(&self, word: ExecutionWord) -> u64 {
        word.raw()
    }

    /// Retain arbitrary object-storage bits for classification tests.
    #[must_use]
    #[inline]
    pub const fn object_word(&self, raw: u64) -> ObjectStorageWord {
        ObjectStorageWord::from_raw(raw)
    }

    /// Store one execution word in an object field.
    #[must_use]
    pub const fn execution_storage(&self, word: ExecutionWord) -> ObjectStorageWord {
        ObjectStorageWord::execution(word)
    }

    /// Mint one `object-header-v1` storage word.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionWordError::HeaderPayloadOutOfRange`] when the payload
    /// exceeds the selected 50-bit field.
    #[inline]
    pub fn object_header(
        &self,
        kind: ObjectKind,
        payload_words: u64,
    ) -> Result<ObjectStorageWord, ExecutionWordError> {
        ObjectStorageWord::header(kind, payload_words)
    }

    /// Mint one collector-private forwarding storage word.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionWordError::ForwardOffsetOutOfRange`] above the
    /// process-heap ceiling.
    pub fn forwarding(
        &self,
        to_space_word_offset: u64,
    ) -> Result<ObjectStorageWord, ExecutionWordError> {
        ObjectStorageWord::forwarding(to_space_word_offset)
    }

    /// Mint canonical unpublished allocator storage.
    #[must_use]
    pub const fn uninitialized(&self) -> ObjectStorageWord {
        ObjectStorageWord::uninitialized()
    }

    /// Mint canonical allocator-owned free storage.
    #[must_use]
    pub const fn free(&self) -> ObjectStorageWord {
        ObjectStorageWord::free()
    }

    /// Read object-storage bits for structural checks.
    #[must_use]
    pub const fn object_bits(&self, word: ObjectStorageWord) -> u64 {
        word.raw()
    }

    /// Classify a heap-private control word.
    ///
    /// # Errors
    ///
    /// Returns the exact non-control, malformed, or reserved classification.
    #[inline(always)]
    pub fn classify_control(
        &self,
        word: ObjectStorageWord,
    ) -> Result<ObjectStorageControl, ExecutionWordError> {
        word.decode_control()
    }

    /// Classify an object field as one execution word.
    ///
    /// # Errors
    ///
    /// Returns the exact malformed or heap-control classification.
    #[inline(always)]
    pub fn classify_execution_storage(
        &self,
        word: ObjectStorageWord,
    ) -> Result<ExecutionWord, ExecutionWordError> {
        word.decode_execution()
    }
}

const _: () = assert!(size_of::<ExecutionWordProof>() == 0);

#[inline(always)]
fn decode_execution_word(raw: u64) -> Result<DecodedExecutionWord, ExecutionWordError> {
    match raw & TAG_MASK {
        tag if tag == ExecutionPrimaryTag::DirectBoxed.bits()
            || tag == ExecutionPrimaryTag::DirectCons.bits() =>
        {
            let address = raw & !TAG_MASK;
            if address == 0 {
                return Err(ExecutionWordError::NullDirectAddress);
            }
            let kind = if tag == ExecutionPrimaryTag::DirectBoxed.bits() {
                DirectKind::Boxed
            } else {
                DirectKind::Cons
            };
            Ok(DecodedExecutionWord::Direct(DirectReference {
                kind,
                address,
            }))
        }
        tag if tag == ExecutionPrimaryTag::Small.bits() => {
            let value = (raw as i64) >> TAG_BITS;
            if !(SMALL_MIN..=SMALL_MAX).contains(&value) {
                return Err(ExecutionWordError::SmallOutOfRange(value));
            }
            Ok(DecodedExecutionWord::Small(value))
        }
        tag if tag == ExecutionPrimaryTag::Atom.bits() => {
            let index = raw >> TAG_BITS;
            if index > u64::from(MAX_ATOM_INDEX) {
                return Err(ExecutionWordError::AtomIndexOutOfRange(index));
            }
            Ok(DecodedExecutionWord::Atom(index as u32))
        }
        tag if tag == ExecutionPrimaryTag::ExternalBoxed.bits()
            || tag == ExecutionPrimaryTag::ExternalCons.bits() =>
        {
            let owner_slot = (raw >> OWNER_SLOT_SHIFT) & OWNER_SLOT_MASK;
            if owner_slot == 0 {
                return Err(ExecutionWordError::ZeroExternalOwnerSlot);
            }
            let kind = if tag == ExecutionPrimaryTag::ExternalBoxed.bits() {
                ExternalKind::Boxed
            } else {
                ExternalKind::Cons
            };
            Ok(DecodedExecutionWord::External(ExternalReference {
                kind,
                owner_slot: owner_slot as u32,
                word_offset: raw >> EXTERNAL_OFFSET_SHIFT,
            }))
        }
        tag if tag == ExecutionPrimaryTag::Special.bits() => match raw {
            value if value & 0b1111 == LOCAL_PID_TAG => Ok(DecodedExecutionWord::LocalPid {
                id: ((value >> 4) & u64::from(LOCAL_PID_ID_LIMIT - 1)) as u32,
                serial: (value >> 32) as u32,
            }),
            value if value == SelfWord::NIL => Ok(DecodedExecutionWord::Nil),
            value if value == SelfWord::NON_VALUE => Ok(DecodedExecutionWord::NonValue),
            value if value == SelfWord::EMPTY_TUPLE => Ok(DecodedExecutionWord::EmptyTuple),
            _ => Err(ExecutionWordError::UnknownSpecial(raw >> TAG_BITS)),
        },
        tag if tag == ExecutionPrimaryTag::HeapControl.bits() => {
            Err(ExecutionWordError::HeapControlEscaped)
        }
        _ => unreachable!("the three-bit primary table is exhaustive"),
    }
}

struct SelfWord;

impl SelfWord {
    const NIL: u64 = ExecutionWord::nil().raw();
    const NON_VALUE: u64 = ExecutionWord::non_value().raw();
    const EMPTY_TUPLE: u64 = ExecutionWord::empty_tuple().raw();
}

/// Exact `object-header-v1` kind for one flat object.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ObjectKind {
    /// Flat tuple payload.
    Tuple = 0x01,
    /// Inline floating-point payload.
    Float = 0x02,
    /// Inline bignum digits.
    BigInt = 0x03,
    /// Canonical reference payload.
    Ref = 0x04,
    /// Reference shell with an external magic lease.
    MagicRef = 0x05,
    /// Closure shell and declared environment slots.
    Fun = 0x06,
    /// Canonical port payload.
    Port = 0x07,
    /// Resource shell with an external lease.
    Resource = 0x08,
    /// Canonical process identity payload.
    Pid = 0x09,
    /// Flat map payload.
    FlatMap = 0x0a,
    /// Explicit persistent-map descriptor.
    HamtMap = 0x0b,
    /// Binary shell with an external byte lease.
    Binary = 0x0c,
    /// Bitstring shell with an external byte lease.
    BitBinary = 0x0d,
    /// Unique or pinned match cursor.
    MatchContext = 0x0e,
    /// Native record shell and declared value slots.
    NativeRecord = 0x0f,
}

impl ObjectKind {
    /// Every admitted kind in exact code order.
    pub const ALL: [Self; 15] = [
        Self::Tuple,
        Self::Float,
        Self::BigInt,
        Self::Ref,
        Self::MagicRef,
        Self::Fun,
        Self::Port,
        Self::Resource,
        Self::Pid,
        Self::FlatMap,
        Self::HamtMap,
        Self::Binary,
        Self::BitBinary,
        Self::MatchContext,
        Self::NativeRecord,
    ];

    /// Exact eight-bit header code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    #[inline(always)]
    fn from_code(code: u64) -> Result<Self, ExecutionWordError> {
        match code {
            0x01 => Ok(Self::Tuple),
            0x02 => Ok(Self::Float),
            0x03 => Ok(Self::BigInt),
            0x04 => Ok(Self::Ref),
            0x05 => Ok(Self::MagicRef),
            0x06 => Ok(Self::Fun),
            0x07 => Ok(Self::Port),
            0x08 => Ok(Self::Resource),
            0x09 => Ok(Self::Pid),
            0x0a => Ok(Self::FlatMap),
            0x0b => Ok(Self::HamtMap),
            0x0c => Ok(Self::Binary),
            0x0d => Ok(Self::BitBinary),
            0x0e => Ok(Self::MatchContext),
            0x0f => Ok(Self::NativeRecord),
            _ => Err(ExecutionWordError::UnknownObjectKind(code)),
        }
    }
}

/// Decoded flat object header.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectHeader {
    kind: ObjectKind,
    payload_words: u64,
}

impl ObjectHeader {
    #[inline(always)]
    fn new(kind: ObjectKind, payload_words: u64) -> Result<Self, ExecutionWordError> {
        if payload_words > MAX_OBJECT_HEADER_PAYLOAD_WORDS {
            return Err(ExecutionWordError::HeaderPayloadOutOfRange(payload_words));
        }
        Ok(Self {
            kind,
            payload_words,
        })
    }

    /// Header kind.
    #[must_use]
    pub const fn kind(self) -> ObjectKind {
        self.kind
    }

    /// Number of words after the header.
    #[must_use]
    pub const fn payload_words(self) -> u64 {
        self.payload_words
    }

    /// Total object words including the header.
    ///
    /// # Errors
    ///
    /// Rejects arithmetic overflow.
    #[inline(always)]
    pub fn total_words(self) -> Result<u64, ExecutionWordError> {
        self.payload_words
            .checked_add(1)
            .ok_or(ExecutionWordError::ArithmeticOverflow)
    }

    /// Total object bytes including the header.
    ///
    /// # Errors
    ///
    /// Rejects arithmetic overflow.
    #[inline]
    pub fn total_bytes(self) -> Result<u64, ExecutionWordError> {
        self.total_words()?
            .checked_mul(WORD_BYTES)
            .ok_or(ExecutionWordError::ArithmeticOverflow)
    }

    /// Checked exclusive object end in owner-word coordinates.
    ///
    /// # Errors
    ///
    /// Rejects arithmetic overflow or an end beyond `owner_words`.
    #[inline(always)]
    pub fn checked_end_word(
        self,
        start_word: u64,
        owner_words: u64,
    ) -> Result<u64, ExecutionWordError> {
        let end = start_word
            .checked_add(self.total_words()?)
            .ok_or(ExecutionWordError::ArithmeticOverflow)?;
        if end > owner_words {
            return Err(ExecutionWordError::ObjectOutsideOwner {
                start_word,
                object_words: self.total_words()?,
                owner_words,
            });
        }
        Ok(end)
    }
}

/// Heap-private control state.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectStorageControl {
    /// Flat object header.
    Header(ObjectHeader),
    /// To-space word offset while the process is stopped.
    Forwarding {
        /// Zero-based word offset within the current to-space owner.
        to_space_word_offset: u64,
    },
    /// Fresh storage not yet published as an object.
    Uninitialized,
    /// Allocator-owned free storage.
    Free,
}

/// Exact private 64-bit inert heap storage word.
///
/// Like [`ExecutionWord`], this `Send + Sync` value grants no authority to
/// classify, project, mutate, or retain the storage represented by its bits.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct ObjectStorageWord {
    raw: u64,
}

const _: () = {
    assert!(size_of::<ObjectStorageWord>() == 8);
    assert!(align_of::<ObjectStorageWord>() == 8);
};

impl ObjectStorageWord {
    const fn from_bits(raw: u64) -> Self {
        Self { raw }
    }

    /// Retain one arbitrary raw heap word for structural classification.
    ///
    /// This grants no execution or owner authority. Callers must use
    /// [`Self::decode_control`] or [`Self::decode_execution`] before use.
    #[must_use]
    const fn from_raw(raw: u64) -> Self {
        Self::from_bits(raw)
    }

    /// Store one execution word in a flat object field.
    #[must_use]
    const fn execution(word: ExecutionWord) -> Self {
        Self::from_bits(word.raw())
    }

    /// Encode one selected flat object header.
    ///
    /// # Errors
    ///
    /// Rejects an oversized payload.
    #[inline(always)]
    fn header(kind: ObjectKind, payload_words: u64) -> Result<Self, ExecutionWordError> {
        let header = ObjectHeader::new(kind, payload_words)?;
        Ok(Self::from_bits(
            (header.payload_words << HEADER_PAYLOAD_SHIFT)
                | (u64::from(header.kind.code()) << HEADER_KIND_SHIFT)
                | (CONTROL_HEADER << CONTROL_CLASS_SHIFT)
                | ExecutionPrimaryTag::HeapControl.bits(),
        ))
    }

    /// Encode one collector-private forwarding offset.
    ///
    /// # Errors
    ///
    /// Rejects an offset outside the selected 50-bit process-heap ceiling.
    fn forwarding(to_space_word_offset: u64) -> Result<Self, ExecutionWordError> {
        if to_space_word_offset > MAX_FORWARD_OFFSET_WORDS {
            return Err(ExecutionWordError::ForwardOffsetOutOfRange(
                to_space_word_offset,
            ));
        }
        Ok(Self::from_bits(
            (to_space_word_offset << FORWARD_PAYLOAD_SHIFT)
                | (CONTROL_FORWARD << CONTROL_CLASS_SHIFT)
                | ExecutionPrimaryTag::HeapControl.bits(),
        ))
    }

    /// Encode unpublished allocator storage.
    #[must_use]
    const fn uninitialized() -> Self {
        Self::from_bits(
            (CONTROL_UNINITIALIZED << CONTROL_CLASS_SHIFT)
                | ExecutionPrimaryTag::HeapControl.bits(),
        )
    }

    /// Encode allocator-owned free storage.
    #[must_use]
    const fn free() -> Self {
        Self::from_bits(
            (CONTROL_FREE << CONTROL_CLASS_SHIFT) | ExecutionPrimaryTag::HeapControl.bits(),
        )
    }

    /// Raw 64-bit storage word.
    #[must_use]
    const fn raw(self) -> u64 {
        self.raw
    }

    /// Decode one heap-private control word.
    ///
    /// # Errors
    ///
    /// Rejects execution values, unknown kinds, reserved classes, dirty
    /// allocator sentinels, and oversized forwarding offsets.
    #[inline(always)]
    fn decode_control(self) -> Result<ObjectStorageControl, ExecutionWordError> {
        decode_heap_control(self.raw)
    }

    /// Decode one flat field as an execution word.
    ///
    /// # Errors
    ///
    /// Rejects heap-control words and every malformed execution form.
    #[inline(always)]
    fn decode_execution(self) -> Result<ExecutionWord, ExecutionWordError> {
        ExecutionWord::from_raw(self.raw)
    }

    /// Decode one flat field as both an execution word and its structural class
    /// in a single pass.
    #[inline(always)]
    fn decode_execution_classified(
        self,
    ) -> Result<(ExecutionWord, DecodedExecutionWord), ExecutionWordError> {
        let decoded = ExecutionWord::decode_raw(self.raw)?;
        Ok((ExecutionWord::from_bits(self.raw), decoded))
    }

    /// Fast-path decode when this storage word encodes a Direct (`Boxed` or
    /// `Cons`) reference.
    #[inline(always)]
    fn try_decode_direct(self) -> Option<(ExecutionWord, DirectReference)> {
        let raw = self.raw;
        let tag = raw & TAG_MASK;
        if tag <= ExecutionPrimaryTag::DirectCons.bits() {
            let address = raw & !TAG_MASK;
            if address != 0 {
                let kind = if tag == ExecutionPrimaryTag::DirectBoxed.bits() {
                    DirectKind::Boxed
                } else {
                    DirectKind::Cons
                };
                return Some((
                    ExecutionWord::from_bits(raw),
                    DirectReference { kind, address },
                ));
            }
        }
        None
    }

    /// Fast-path decode when this storage word is a `Tuple` object header,
    /// returning its arity in `O(1)` without multi-way header dispatch.
    #[inline(always)]
    pub(crate) fn try_tuple_arity(self) -> Option<usize> {
        const TUPLE_HEADER_TAG: u64 = ((ObjectKind::Tuple as u64) << HEADER_KIND_SHIFT)
            | (CONTROL_HEADER << CONTROL_CLASS_SHIFT)
            | ExecutionPrimaryTag::HeapControl.bits();
        const HEADER_LOW_MASK: u64 = (1_u64 << HEADER_PAYLOAD_SHIFT) - 1;
        if self.raw & HEADER_LOW_MASK == TUPLE_HEADER_TAG {
            usize::try_from(self.raw >> HEADER_PAYLOAD_SHIFT).ok()
        } else {
            None
        }
    }

    /// Fast-path decode when this storage word encodes a public immediate
    /// (`Small`, `Atom`, `Nil`, `EmptyTuple`, or `LocalPid`), rejecting
    /// `NonValue` and malformed encodings.
    #[inline(always)]
    fn try_decode_public_immediate(self) -> Option<ExecutionWord> {
        let raw = self.raw;
        let ok = match raw & TAG_MASK {
            tag if tag == ExecutionPrimaryTag::Small.bits() => {
                let value = (raw as i64) >> TAG_BITS;
                (SMALL_MIN..=SMALL_MAX).contains(&value)
            }
            tag if tag == ExecutionPrimaryTag::Atom.bits() => {
                raw >> TAG_BITS <= u64::from(MAX_ATOM_INDEX)
            }
            tag if tag == ExecutionPrimaryTag::Special.bits() => {
                raw == SelfWord::NIL
                    || raw == SelfWord::EMPTY_TUPLE
                    || raw & 0b1111 == LOCAL_PID_TAG
            }
            _ => false,
        };
        ok.then_some(ExecutionWord::from_bits(raw))
    }
}

#[inline(always)]
fn decode_heap_control(raw: u64) -> Result<ObjectStorageControl, ExecutionWordError> {
    if raw & TAG_MASK != ExecutionPrimaryTag::HeapControl.bits() {
        return Err(ExecutionWordError::NotHeapControl);
    }
    let class = (raw >> CONTROL_CLASS_SHIFT) & CONTROL_CLASS_MASK;
    match class {
        CONTROL_HEADER => {
            let kind_code = (raw >> HEADER_KIND_SHIFT) & HEADER_KIND_MASK;
            let header = ObjectHeader::new(
                ObjectKind::from_code(kind_code)?,
                raw >> HEADER_PAYLOAD_SHIFT,
            )?;
            Ok(ObjectStorageControl::Header(header))
        }
        CONTROL_FORWARD => {
            let offset = raw >> FORWARD_PAYLOAD_SHIFT;
            if offset > MAX_FORWARD_OFFSET_WORDS {
                return Err(ExecutionWordError::ForwardOffsetOutOfRange(offset));
            }
            Ok(ObjectStorageControl::Forwarding {
                to_space_word_offset: offset,
            })
        }
        CONTROL_UNINITIALIZED | CONTROL_FREE => {
            let payload = raw >> FORWARD_PAYLOAD_SHIFT;
            if payload != 0 {
                return Err(ExecutionWordError::ReservedControlPayload { class, payload });
            }
            if class == CONTROL_UNINITIALIZED {
                Ok(ObjectStorageControl::Uninitialized)
            } else {
                Ok(ObjectStorageControl::Free)
            }
        }
        _ => Err(ExecutionWordError::UnknownControlClass(class)),
    }
}

/// Structural encoding or bounds failure.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionWordError {
    /// This target cannot represent one execution word in one pointer width.
    UnsupportedPointerWidth,
    /// A direct address was null.
    NullDirectAddress,
    /// A direct address did not preserve three low alignment bits.
    UnalignedDirectAddress(u64),
    /// Integer requires a bignum object.
    SmallOutOfRange(i64),
    /// Internal PID id exceeded its 28-bit field.
    LocalPidIdOutOfRange(u32),
    /// Atom index used reserved upper payload bits.
    AtomIndexOutOfRange(u64),
    /// External owner slot zero is permanently invalid.
    ZeroExternalOwnerSlot,
    /// External owner slot exceeded its 28-bit field.
    ExternalOwnerSlotOutOfRange(u64),
    /// External word offset exceeded its 33-bit field.
    ExternalOffsetOutOfRange(u64),
    /// Special immediate code is reserved.
    UnknownSpecial(u64),
    /// Heap-private control state reached execution decoding.
    HeapControlEscaped,
    /// Interpreter-private non-value reached public decoding.
    InternalNonValueEscaped,
    /// Execution value reached heap-control decoding.
    NotHeapControl,
    /// Heap-control class is reserved.
    UnknownControlClass(u64),
    /// Header kind is zero or reserved.
    UnknownObjectKind(u64),
    /// Header payload exceeded 50 bits.
    HeaderPayloadOutOfRange(u64),
    /// Forwarding offset exceeded the process-heap ceiling.
    ForwardOffsetOutOfRange(u64),
    /// Uninitialized or free control state carried nonzero payload.
    ReservedControlPayload {
        /// Control class.
        class: u64,
        /// Rejected nonzero payload.
        payload: u64,
    },
    /// Checked arithmetic overflowed.
    ArithmeticOverflow,
    /// A headered object exceeded its owning block.
    ObjectOutsideOwner {
        /// Header position in owner words.
        start_word: u64,
        /// Header plus payload words.
        object_words: u64,
        /// Complete owner capacity in words.
        owner_words: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    use proptest::prelude::*;

    #[test]
    fn primary_table_is_exact_disjoint_and_pinned_to_word_encoding() {
        for (bits, tag) in ExecutionPrimaryTag::ALL.into_iter().enumerate() {
            assert_eq!(u64::try_from(bits).unwrap(), tag.bits());
            assert_eq!(tag.bits() & !TAG_MASK, 0);
        }

        for value in [SMALL_MIN, -1, 0, 1, SMALL_MAX] {
            assert_eq!(
                ExecutionWord::small(value).unwrap().raw(),
                ((value as u64) << TAG_BITS) | crate::fixnum::SMALL_TAG
            );
        }
        assert_eq!(ExecutionWord::nil().raw(), crate::fixnum::NIL_WORD);
        assert_eq!(ExecutionWord::non_value().raw(), 38);

        let index = 17;
        assert_eq!(
            ExecutionWord::atom(index).unwrap().raw(),
            (u64::from(index) << TAG_BITS) | ExecutionPrimaryTag::Atom.bits()
        );
    }

    #[test]
    fn local_pid_encoding_round_trips_full_fields_without_special_collisions() {
        let mut previous = None;
        for serial in [0, 1, u32::MAX] {
            for id in [0, 1, LOCAL_PID_ID_LIMIT - 1] {
                let word = ExecutionWord::local_pid(id, serial).unwrap();
                assert_eq!(word.raw() & 0b1111, LOCAL_PID_TAG);
                assert_eq!(
                    word.decode_public(),
                    Ok(DecodedExecutionWord::LocalPid { id, serial })
                );
                assert!(word.is_canonical_b5_trace_noop());
                for sentinel in [
                    ExecutionWord::nil(),
                    ExecutionWord::empty_tuple(),
                    ExecutionWord::non_value(),
                ] {
                    assert_ne!(word, sentinel);
                }
                if let Some(prior) = previous {
                    assert!(prior < word.raw());
                }
                previous = Some(word.raw());
            }
        }
        assert_eq!(
            ExecutionWord::local_pid(LOCAL_PID_ID_LIMIT, 0),
            Err(ExecutionWordError::LocalPidIdOutOfRange(LOCAL_PID_ID_LIMIT))
        );
        assert_eq!(
            ExecutionWord::local_pid(u32::MAX, u32::MAX),
            Err(ExecutionWordError::LocalPidIdOutOfRange(u32::MAX))
        );
    }

    #[test]
    fn object_header_kinds_are_flat_only_and_exact() {
        let codes = ObjectKind::ALL
            .into_iter()
            .map(ObjectKind::code)
            .collect::<Vec<_>>();
        assert_eq!(codes, (0x01_u8..=0x0f).collect::<Vec<_>>());

        for code in 0x80_u64..=0x8f {
            let raw = (code << HEADER_KIND_SHIFT) | ExecutionPrimaryTag::HeapControl.bits();
            assert_eq!(
                ObjectStorageWord::from_raw(raw).decode_control(),
                Err(ExecutionWordError::UnknownObjectKind(code))
            );
        }
    }

    #[test]
    fn execution_and_object_words_are_inert_copy_send_sync_bits() {
        fn assert_inert_word<T: Copy + Send + Sync>() {}

        assert_inert_word::<ExecutionWord>();
        assert_inert_word::<ObjectStorageWord>();
        assert_eq!(size_of::<ExecutionWord>(), 8);
        assert_eq!(align_of::<ExecutionWord>(), 8);
        assert_eq!(size_of::<ObjectStorageWord>(), 8);
        assert_eq!(align_of::<ObjectStorageWord>(), 8);
        assert!(!core::mem::needs_drop::<ExecutionWord>());
        assert!(!core::mem::needs_drop::<ObjectStorageWord>());
    }

    #[test]
    fn immediate_and_structural_boundaries_are_canonical() {
        assert_eq!(
            ExecutionWord::small(SMALL_MIN - 1),
            Err(ExecutionWordError::SmallOutOfRange(SMALL_MIN - 1))
        );
        assert_eq!(
            ExecutionWord::small(SMALL_MAX + 1),
            Err(ExecutionWordError::SmallOutOfRange(SMALL_MAX + 1))
        );
        for value in [
            SMALL_MIN - 1,
            SMALL_MAX + 1,
            -(1_i64 << 60),
            (1_i64 << 60) - 1,
        ] {
            let raw = ((value as u64) << TAG_BITS) | ExecutionPrimaryTag::Small.bits();
            assert_eq!(
                ExecutionWord::from_raw(raw),
                Err(ExecutionWordError::SmallOutOfRange(value))
            );
            assert!(!ExecutionWord::from_bits(raw).is_canonical_b5_trace_noop());
        }
        assert_eq!(
            ExecutionWord::from_raw(
                ((u64::from(MAX_ATOM_INDEX) + 1) << TAG_BITS) | ExecutionPrimaryTag::Atom.bits()
            ),
            Err(ExecutionWordError::AtomIndexOutOfRange(
                u64::from(MAX_ATOM_INDEX) + 1
            ))
        );
        assert_eq!(
            ExecutionWord::from_raw((6 << TAG_BITS) | ExecutionPrimaryTag::Special.bits()),
            Err(ExecutionWordError::UnknownSpecial(6))
        );
        assert_eq!(
            ExecutionWord::non_value().decode_public(),
            Err(ExecutionWordError::InternalNonValueEscaped)
        );
        assert_eq!(
            ExecutionWord::from_raw(ExecutionPrimaryTag::DirectBoxed.bits()),
            Err(ExecutionWordError::NullDirectAddress)
        );
    }

    #[test]
    fn direct_encoding_retains_bit_48_and_every_higher_address_bit() {
        for address in [1_u64 << 48, (1_u64 << 57) | (1_u64 << 48), !TAG_MASK] {
            let word = ExecutionWord::direct_address(address, DirectKind::Cons).unwrap();
            assert_eq!(
                word.decode().unwrap(),
                DecodedExecutionWord::Direct(DirectReference {
                    kind: DirectKind::Cons,
                    address,
                })
            );
        }
        assert_eq!(
            ExecutionWord::direct_address(0x1001, DirectKind::Boxed),
            Err(ExecutionWordError::UnalignedDirectAddress(0x1001))
        );
    }

    #[test]
    fn external_ranges_are_exact_and_realistic() {
        let word = ExecutionWord::external(
            ExternalKind::Boxed,
            MAX_EXECUTION_EXTERNAL_OWNER_SLOT,
            MAX_EXECUTION_EXTERNAL_OFFSET_WORDS,
        )
        .unwrap();
        assert_eq!(
            word.decode().unwrap(),
            DecodedExecutionWord::External(ExternalReference {
                kind: ExternalKind::Boxed,
                owner_slot: MAX_EXECUTION_EXTERNAL_OWNER_SLOT,
                word_offset: MAX_EXECUTION_EXTERNAL_OFFSET_WORDS,
            })
        );
        assert_eq!(
            (MAX_EXECUTION_EXTERNAL_OFFSET_WORDS + 1) * WORD_BYTES,
            64 * 1024 * 1024 * 1024
        );
        assert_eq!(
            u64::from(MAX_EXECUTION_EXTERNAL_OWNER_SLOT) * 16,
            4_294_967_280
        );
        assert_eq!(
            ExecutionWord::external(ExternalKind::Cons, 0, 0),
            Err(ExecutionWordError::ZeroExternalOwnerSlot)
        );
        assert_eq!(
            ExecutionWord::external(ExternalKind::Cons, MAX_EXECUTION_EXTERNAL_OWNER_SLOT + 1, 0,),
            Err(ExecutionWordError::ExternalOwnerSlotOutOfRange(
                u64::from(MAX_EXECUTION_EXTERNAL_OWNER_SLOT) + 1,
            ))
        );
        assert_eq!(
            ExecutionWord::external(
                ExternalKind::Cons,
                1,
                MAX_EXECUTION_EXTERNAL_OFFSET_WORDS + 1,
            ),
            Err(ExecutionWordError::ExternalOffsetOutOfRange(
                MAX_EXECUTION_EXTERNAL_OFFSET_WORDS + 1,
            ))
        );
    }

    #[test]
    fn headers_forwarding_and_reserved_controls_are_exact() {
        let maximum =
            ObjectStorageWord::header(ObjectKind::Tuple, MAX_OBJECT_HEADER_PAYLOAD_WORDS).unwrap();
        let ObjectStorageControl::Header(header) = maximum.decode_control().unwrap() else {
            unreachable!();
        };
        assert_eq!(header.total_words().unwrap(), 1_u64 << 50);
        assert_eq!(header.total_bytes().unwrap(), 1_u64 << 53);
        assert_eq!(header.checked_end_word(0, 1_u64 << 50), Ok(1_u64 << 50));
        assert!(matches!(
            header.checked_end_word(1, 1_u64 << 50),
            Err(ExecutionWordError::ObjectOutsideOwner { .. })
        ));
        assert_eq!(
            header.checked_end_word(u64::MAX, u64::MAX),
            Err(ExecutionWordError::ArithmeticOverflow)
        );
        assert_eq!(
            ObjectStorageWord::header(ObjectKind::Tuple, MAX_OBJECT_HEADER_PAYLOAD_WORDS + 1,),
            Err(ExecutionWordError::HeaderPayloadOutOfRange(
                MAX_OBJECT_HEADER_PAYLOAD_WORDS + 1,
            ))
        );
        assert_eq!(
            ObjectStorageWord::forwarding(MAX_FORWARD_OFFSET_WORDS + 1),
            Err(ExecutionWordError::ForwardOffsetOutOfRange(
                MAX_FORWARD_OFFSET_WORDS + 1,
            ))
        );
        let noncanonical_forward = ObjectStorageWord::from_raw(
            ((MAX_FORWARD_OFFSET_WORDS + 1) << FORWARD_PAYLOAD_SHIFT)
                | (CONTROL_FORWARD << CONTROL_CLASS_SHIFT)
                | ExecutionPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            noncanonical_forward.decode_control(),
            Err(ExecutionWordError::ForwardOffsetOutOfRange(
                MAX_FORWARD_OFFSET_WORDS + 1,
            ))
        );

        let unknown = ObjectStorageWord::from_raw(
            (0x10_u64 << HEADER_KIND_SHIFT) | ExecutionPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            unknown.decode_control(),
            Err(ExecutionWordError::UnknownObjectKind(0x10))
        );

        for control in [
            ObjectStorageWord::header(ObjectKind::Tuple, 0).unwrap(),
            ObjectStorageWord::forwarding(0).unwrap(),
            ObjectStorageWord::uninitialized(),
            ObjectStorageWord::free(),
        ] {
            assert_eq!(
                control.decode_execution(),
                Err(ExecutionWordError::HeapControlEscaped)
            );
        }

        let dirty = ObjectStorageWord::from_raw(
            (1_u64 << FORWARD_PAYLOAD_SHIFT)
                | (CONTROL_FREE << CONTROL_CLASS_SHIFT)
                | ExecutionPrimaryTag::HeapControl.bits(),
        );
        assert_eq!(
            dirty.decode_control(),
            Err(ExecutionWordError::ReservedControlPayload {
                class: CONTROL_FREE,
                payload: 1,
            })
        );
        for class in 4_u64..=7 {
            let reserved = ObjectStorageWord::from_raw(
                (class << CONTROL_CLASS_SHIFT) | ExecutionPrimaryTag::HeapControl.bits(),
            );
            assert_eq!(
                reserved.decode_control(),
                Err(ExecutionWordError::UnknownControlClass(class))
            );
        }
    }

    #[test]
    fn every_header_kind_code_is_admitted_or_rejected_exhaustively() {
        for code in 0_u64..=u64::from(u8::MAX) {
            let selected = ObjectKind::ALL
                .into_iter()
                .find(|kind| u64::from(kind.code()) == code);
            let payload = 0;
            let word = ObjectStorageWord::from_raw(
                (payload << HEADER_PAYLOAD_SHIFT)
                    | (code << HEADER_KIND_SHIFT)
                    | ExecutionPrimaryTag::HeapControl.bits(),
            );
            match selected {
                Some(kind) => assert_eq!(
                    word.decode_control(),
                    Ok(ObjectStorageControl::Header(ObjectHeader {
                        kind,
                        payload_words: payload,
                    }))
                ),
                None => assert_eq!(
                    word.decode_control(),
                    Err(ExecutionWordError::UnknownObjectKind(code))
                ),
            }
        }
    }

    proptest! {
        #[test]
        fn arbitrary_u64_classification_is_total(raw in any::<u64>()) {
            if raw & TAG_MASK == ExecutionPrimaryTag::HeapControl.bits() {
                let result = ObjectStorageWord::from_raw(raw).decode_control();
                if let Ok(control) = result {
                    let admitted = matches!(
                        control,
                        ObjectStorageControl::Header(_)
                            | ObjectStorageControl::Forwarding { .. }
                            | ObjectStorageControl::Uninitialized
                            | ObjectStorageControl::Free
                    );
                    prop_assert!(admitted);
                }
            } else {
                let result = ExecutionWord::from_raw(raw);
                if let Ok(word) = result {
                    prop_assert_eq!(word.raw(), raw);
                    prop_assert!(word.decode().is_ok());
                }
            }
        }

        #[test]
        fn every_i60_round_trips(value in SMALL_MIN..=SMALL_MAX) {
            prop_assert_eq!(
                ExecutionWord::small(value).unwrap().decode().unwrap(),
                DecodedExecutionWord::Small(value)
            );
        }

        #[test]
        fn every_atom_index_round_trips(index in 0_u32..=MAX_ATOM_INDEX) {
            prop_assert_eq!(
                ExecutionWord::atom(index).unwrap().decode().unwrap(),
                DecodedExecutionWord::Atom(index)
            );
        }

        #[test]
        fn every_external_payload_round_trips(
            slot in 1_u32..=MAX_EXECUTION_EXTERNAL_OWNER_SLOT,
            offset in 0_u64..=MAX_EXECUTION_EXTERNAL_OFFSET_WORDS,
            cons in any::<bool>(),
        ) {
            let kind = if cons {
                ExternalKind::Cons
            } else {
                ExternalKind::Boxed
            };
            let word = ExecutionWord::external(kind, slot, offset).unwrap();
            prop_assert_eq!(
                word.decode().unwrap(),
                DecodedExecutionWord::External(ExternalReference {
                    kind,
                    owner_slot: slot,
                    word_offset: offset,
                })
            );
        }

        #[test]
        fn every_object_kind_and_header_size_round_trips(
            kind_index in 0_usize..ObjectKind::ALL.len(),
            payload in 0_u64..=MAX_OBJECT_HEADER_PAYLOAD_WORDS,
        ) {
            let kind = ObjectKind::ALL[kind_index];
            let word = ObjectStorageWord::header(kind, payload).unwrap();
            prop_assert_eq!(
                word.decode_control().unwrap(),
                ObjectStorageControl::Header(ObjectHeader {
                    kind,
                    payload_words: payload,
                })
            );
        }
    }
}

/// Hash the portable definition-order tuple before atom-index arrangement.
/// OTP beam_file.c hashes module, name, export flag and original field names.
fn native_record_definition_hash<'atom>(
    module: &erly_symbols::Atom,
    name: &erly_symbols::Atom,
    exported: bool,
    field_count: usize,
    fields: impl IntoIterator<Item = &'atom erly_symbols::Atom>,
) -> Result<u32, ()> {
    use erly_term_hash::{PortableHashAlgorithm, PortableHashEvent, PortableHashStream};
    let arity = field_count.checked_add(3).ok_or(())?;
    let mut hash = PortableHashStream::new(PortableHashAlgorithm::Hash2);
    hash.try_reserve_events(1).map_err(|_| ())?;
    let mut accept = |event| {
        hash.accept(event)
            .expect("one admitted canonical definition tuple hashes without further storage")
    };
    accept(PortableHashEvent::BeginTuple { arity });
    accept(PortableHashEvent::Atom(module.as_bytes()));
    accept(PortableHashEvent::Atom(name.as_bytes()));
    accept(PortableHashEvent::Atom(if exported {
        b"true"
    } else {
        b"false"
    }));
    for field in fields {
        accept(PortableHashEvent::Atom(field.as_bytes()));
    }
    accept(PortableHashEvent::End);
    Ok(hash
        .finish()
        .expect("the canonical definition tuple is complete"))
}

#[cfg(test)]
#[test]
fn canonical_empty_tuple_encoding_reserves_only_exact_special_two() {
    let empty = ExecutionWord::empty_tuple();
    assert_eq!(empty.raw(), 22);
    assert_eq!(empty.decode_public(), Ok(DecodedExecutionWord::EmptyTuple));
    assert!(empty.is_canonical_b5_trace_noop());
    for raw in [54, 70, 22 | (1_u64 << 63)] {
        assert!(matches!(
            ExecutionWord::from_raw(raw),
            Err(ExecutionWordError::UnknownSpecial(_))
        ));
    }
    assert_eq!(
        ExecutionWord::nil().decode_public(),
        Ok(DecodedExecutionWord::Nil)
    );
    assert_eq!(
        ExecutionWord::non_value().decode_public(),
        Err(ExecutionWordError::InternalNonValueEscaped)
    );
}

#[cfg(any(test, feature = "test-observability"))]
#[doc(hidden)]
pub use fragment_lifecycle::{
    arm_shared_root_publication_fault_after, shared_root_publication_fault_is_armed,
};
