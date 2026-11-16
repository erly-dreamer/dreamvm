//! Safely owned process-heap storage and checked value operations.
//!
//! `RegionSetOwner` owns one stable core, independent initialized young and
//! old word/start buffers, and one typed cold-record vector.
//! `dreamvm-gc::ProcessHeap` embeds one owner and
//! reaches it only through purpose-scoped construction, projection, build,
//! transfer, root, and collection operations. Immutable checked readers validate
//! the selected coordinates, descriptor generations and payloads under the
//! original owner borrow. Safe containers retain allocation and destruction
//! authority through publication, replacement and contained retirement.
//!
//! Tuple and cons fields live in direct word storage. Numeric, identity,
//! callable, binary, match-context, native-record, Resource and MagicRef
//! payloads use typed descriptors. Flat maps retain ordered resident children;
//! detached table values retain semantic `PersistentMapStore` forests outside
//! resident process storage.
//!
//! Build and import transactions prepare and validate their complete output
//! before publishing initialized lengths. Fitting tails preserve existing
//! coordinates; stopped growth and collection relocate live graphs and rewrite
//! the supplied roots before replacing the allocation. Refusal preserves the
//! original owner, and retirement releases each retained payload once.

#![forbid(unsafe_code)]

mod binary_match;
#[cfg(test)]
#[path = "storage/binary_match_range_evidence.rs"]
mod binary_match_range_evidence;
use binary_match::{BinaryMatchLease, PreparedResidentBinaryMatchBacking};
pub use binary_match::{
    RegionSetBinaryInput, RegionSetScalarBinaryMatch, ResidentBinaryMatchSource,
};
mod custody;
use custody::{Detached, PinCustody, Seated, validate_semantic_transfer_identity};
mod direct_copy;
mod message_binary;
mod message_flat_map;
pub use direct_copy::{
    PreparedRegionSetSameOwnerMessageConversion, RegionSetGraphCopyCommitLoan,
    RegionSetSameOwnerMessageConversionAttempt,
};
mod flat_copy_size;
mod flat_merge;
use flat_merge::FlatMergeProgress;
pub use flat_merge::{RegionSetFlatMapMergeReuseStep, RegionSetFlatMergeCollectionRefresh};
mod fragment_copy;
mod portable_small_message;
pub use portable_small_message::PortableSmallMessage;
mod selected_send_copy;
mod shared_copy_size;
pub use selected_send_copy::{
    SelectedSendCopyObservation, SelectedSendCopyRole, SelectedSendLiteralAdmissionFailure,
    SelectedSendLiteralClaims,
};
mod term_build;
#[cfg(feature = "map-census-consumer")]
#[doc(hidden)]
pub use term_build::run_map_census_consumer;
#[cfg(test)]
use term_build::{SelectedTermBuildMapPhase, SelectedTermBuildMapSort, SelectedTermBuildPending};
pub use term_build::{
    SelectedTermBuildProgress, SelectedTermBuildSession, SelectedTermBuildSessionTransfer,
    SelectedTermBuildStep,
};
mod collection;
pub use collection::RegionSetGcScratch;
mod detach;
mod detach_output;
mod detach_source;
use detach_output::{
    RegionSetDetachOutputAccounting, RegionSetDetachOutputPreparation,
    RegionSetDetachOutputProgress, RegionSetDetachPreparedPayload,
};
use detach_source::{
    OriginalMapAllocation, RegionSetDetachPublication, RegionSetDetachSelection,
    RegionSetDetachSource, RegionSetOriginalDetachSource, SelectedOwnedAdvance,
    SelectedOwnedSendState,
};
mod etf_read;
mod exact_equality;
pub use etf_read::{
    RegionSetEtfEncodeIdentity, RegionSetEtfEncodeMapCursor, RegionSetEtfEncodeStep,
    RegionSetEtfEncodeValue,
};
mod inline_exact;
mod persistent_literal_copy;
pub use inline_exact::{
    ActivatedInlineMapQuery, ActivatedInlineMapValue, RegionSetInlineMapKey,
    RegionSetInlineMapQuery, RegionSetInlineMapUpdate,
};
mod map_allocation;
use map_allocation::{
    DirectHamtBuildEntry, DirectHamtLeafCheckpoint, DirectHamtNodeRef, DirectHamtPairCursor,
    DirectHamtPointChange, DirectHamtPointRoute, DirectHamtPointTerminal, DirectMapAllocationField,
    DirectMapAllocationKind, DirectMapAllocationLink, DirectMapAllocationView,
    LiteralAreaMapAllocationField, LiteralAreaMapAllocationView, build_direct_hamt,
    build_direct_hamt_point_change, direct_hamt_point_route, direct_hamt_point_route_from_node,
    prepare_direct_hamt_route,
};
mod lexical_semantic;
mod local_ref;
use local_ref::LocalRefPayload;
mod literal_area_object;
use literal_area_object::LiteralAreaObjectView;
mod literal_area_scan;
pub use literal_area_scan::{
    RegionSetLiteralAreaFragmentScan, RegionSetLiteralAreaFragmentSpan, RegionSetLiteralAreaGcNeed,
    RegionSetLiteralAreaGcNeedRootSource, RegionSetLiteralAreaGcNeedRootSpan,
    RegionSetLiteralMessageCarrierSource, RegionSetRetainedFragmentSource,
};
mod map_update;
mod message_map_copy;
mod owner_fragment;
mod owner_import;
mod owner_map_point;
mod owner_map_semantic;
mod owner_read;
mod owner_term_build;
mod physical;
mod portable_hash;
mod process_dictionary;
use physical::{ColdRecord, RegionSetCore};
pub use process_dictionary::{
    ResidentProcessDictionary, ResidentProcessDictionaryCandidate,
    ResidentProcessDictionaryCandidateRejection, ResidentProcessDictionaryEntry,
    ResidentProcessDictionaryReadError,
};
mod segment;
mod young_cursor;
pub use young_cursor::{
    LocalFunAllocationInput, YoungAllocError, YoungBuildEvent, YoungBuildIdentity,
    YoungBuildLayout, YoungBuildSource, YoungCursor, YoungCursorCommit,
};
mod semantic_pair;
pub use segment::{
    FlatMapImmediateLookup, NonemptyListFastPath, RegionSetSegment, RegionSetSegmentMut,
    RegionSetSegmentState,
};
mod semantic_source;
mod term_build_plan;
mod term_ref;
mod unread_literals;
#[cfg(test)]
use collection::collected_descriptor_generation;
use collection::{
    direct_object_end, scan_reachable_binary_leases, trace_b5_reachability,
    trace_b5_reachability_charging_descriptor_suffix,
};
use detach::{
    detach_binary_mode, detach_direct_plan, detach_private_map_plan, detach_vec_payload_bytes,
    next_detach_manifest_id, refresh_detach_node_after_collection,
    refresh_detach_traversal_after_collection, reserve_detach_vec, trace_region_set_detach_cohort,
    validate_detach_binary_lease_key,
};
use lexical_semantic::{
    compare_flat_lookup_immediate_tuple, compare_flat_point_immediate_scalar_order,
    compare_flat_point_immediate_tuple_order, finish_lexical_semantic_pair,
    map_lexical_semantic_rejection, reject_lexical_semantic_pair,
};
use map_update::{
    is_immediate_execution_word, map_map_update_plan_rejection,
    map_map_update_point_build_rejection, map_map_update_point_relocation_rejection,
    resident_semantic_root_word, semantic_progress_receipt,
};
pub use portable_hash::{
    RegionSetPortableHashAlgorithm, RegionSetPortableHashCapacityNeed,
    RegionSetPortableHashProgress, RegionSetPortableHashRejection, RegionSetPortableHashSession,
    RegionSetPortableHashSessionOwnerRestoreStorage,
    RegionSetPortableHashSessionOwnerTransferStorage, RegionSetPortableHashSessionTransfer,
};
#[cfg(test)]
use semantic_source::{
    arm_root_bank_pair_second_child_fault, take_root_bank_pair_second_child_fault,
    take_root_bank_pair_second_child_fault_triggered,
};
use semantic_source::{qualified_decoded_immediate_term_class, qualified_immediate_term_class};
use term_build_plan::{
    canonical_map_comparison_bound, canonical_map_semantic_source_work,
    initialize_term_build_hamt_map, map_term_build_semantic_rejection,
    prepare_term_build_hamt_words,
};
use term_ref::map_live_semantic_rejection;

pub(in crate::execution_word) use fragment_copy::prepare_activated_module_literal_hamt_cohort;

use allocator_api2::{boxed::Box as ControlBox, vec::Vec as ControlVec};
use core::any::Any;
use core::cmp::Ordering;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::num::NonZeroU64;
use core::ptr::NonNull;
use dreamvm_alloc::{OriginAllocator, capture_allocator};
use std::alloc::Layout;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::Arc;

use erly_symbols::Atom;
use erly_term_hash::{
    HashError as PortableHashError, PortableHashAlgorithm, PortableHashCapacityRejection,
    PortableHashEvent, PortableHashEventRejection, PortableHashStream,
};
use num_bigint::{BigInt as NumBigInt, Sign as NumBigIntSign};
use num_traits::ToPrimitive;

use crate::NativeResourceBinaryLease;
use crate::binary_storage::{ActiveWritableSeedCapacity, copy_bits};
use crate::binary_storage::{
    BINARY_SYSTEM_LIMIT_BITS, BinaryOwnerLease, BinaryOwnerLeaseRef, BinaryOwnerLeaseRejection,
    BinaryOwnerLeaseRepackFailure, BinaryStorage, CompactBinaryOwnerLease,
};
#[cfg(test)]
use crate::binary_storage::{
    arm_active_writable_allocation_fault, arm_prepared_owner_allocation_fault,
};
use crate::{
    ActivatedModuleLiteralSemanticCapability, AtomIndex, FunKind, MagicPayload, Pid, Port, Ref,
    ResourceRef, TermFamily, VmIdentityDomain,
};
use crate::{BinaryBuilder, BuildError, BuildFlags};

use super::{
    RegionRootLocus, RegionRootScanIdentity, RegionRootValidationRejection,
    RegionSetOwnerBuildRejection,
};

#[cfg(test)]
use self::fragment_copy::ModuleLiteralHamtPlanningReport;
use self::fragment_copy::{
    FragmentCopyPlacement, FragmentCopyPlan, FragmentHeapCopyFaultPoint,
    FragmentHeapCopyFaultSelector, FragmentHeapCopyRejection, LiteralResidentCoordinate,
    PlannedFragmentObject, PreparedCopiedMapField, PreparedFragmentDescriptor,
};
use super::super::AtomResolver;
use super::super::fragment_lifecycle::{
    DetachedInlineTerm, DetachedModuleLiteralOrigin, DetachedTerm, DetachedTermStorage,
    FragmentDetachManifestPreparation, FragmentDetachManifestProgress,
    FragmentDetachedOriginsPreparationProgress, FragmentDetachedOriginsPreparationSession,
    FragmentDetachedOriginsPreparationStorage, FragmentHeapCopyAdmissionFailure,
    FragmentHeapCopyAdmissionRejection, FragmentHeapCopySource, FragmentHeapCopyTransferFailure,
    FragmentHeapCopyTransferRejection, FragmentHeapCopyTransit, FragmentLocalPreparationSession,
    ImmutableLiteralSourceOrigin, IncomingOwnedMessageCopy, LiteralAreaBorrowPreparationRejection,
    LiteralAreaCopySelection, LocalFragmentBuildingRetirement, LocalFragmentManifest,
    ModuleLiteralSourceQualification, OwnedTerm, OwnedTermImportBatchPreparationRejection,
    OwnedTermIter, OwnedTermPublicationRejection, OwnedTermRootGroup,
    OwnedTermRootGroupPreparation, PreparedOwnedTerm, PreparedOwnedTermCohort,
    PreparedOwnedTermImportBatch, PreparedOwnedTermImportRole, PreparedOwnedTermStorage,
    PreparedSharedModuleLiteralImport, PreparedSharedOwnedTermImport,
    RegionSetDetachBinaryManifestEntry, ResidentLiteralArea, ResidentLiteralAreaAdmission,
    SealedUniqueFragment, SelectedUniqueFragmentRoot, SelectedUniqueFragmentRootBatch,
    SharedFragmentRoot, SharedRootPublicationRejection, UniqueFragmentTransferRejection,
};
#[cfg(test)]
use super::super::fragment_lifecycle::{
    arm_fragment_heap_copy_admission_panic_for_test,
    arm_fragment_heap_copy_rejection_panic_for_test, arm_fragment_heap_copy_retire_panic_for_test,
    arm_fragment_heap_copy_transfer_panic_for_test,
};
#[cfg(test)]
use super::super::otp_internal_hash::OtpHashValueLocation;
use super::super::otp_internal_hash::{
    OtpHashEntryRole, OtpHashStream, OtpHashTask, OtpHashVisit, otp_internal_hash_scalar,
};
use super::super::otp_internal_hash_source;
use super::super::persistent_map::{
    PersistentMapPairRoot, PersistentRoot, PersistentTermValueSource, PortableImmediate,
};
use super::super::persistent_map_store::{
    CanonicalBigInt, CanonicalSmall, ExactFiniteFloat, ExactMapKeySemanticSource,
    LexicalBoundedMapField, LexicalSocketAddress, LexicalSocketControlMessage, LexicalSocketField,
    LexicalSocketIovPrefix, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES, OwnedSemanticPairCursor,
    OwnedSemanticPairProgress, PERSISTENT_FLAT_MAP_LIMIT, PersistentLiteralProjection,
    PersistentMapRejection, PersistentMapSnapshotBorrowedSelection,
    PersistentMapSnapshotCheckpoint, PersistentMapSnapshotDirection, PersistentMapStore,
    PersistentMapUpdateQueryRoute, PersistentNestedStoreEdge, PersistentSemanticForest,
    PersistentSemanticPlan, PreparedSemanticObject, PreparedSemanticOperation,
    ResidentMapHashChild, ResidentMapHashChildKind, ResidentMapHashNode, SemanticBinary,
    SemanticBinarySource, SemanticCanonicalIdentity, SemanticEquality, SemanticLocalIdentity,
    SemanticObjectHeader, SemanticResourceIdentity, SemanticScalar, SemanticValue,
    SocketPersistentObject, compare_scalars, lexical_atom_map_scalar, lexical_binary_bit_len,
    lexical_bounded_map_field, lexical_callable_arity, lexical_exact_f64, lexical_fconv_f64,
    lexical_function_arity_argument, lexical_is_tagged_tuple, lexical_otp_utf_sizing_role,
    lexical_project_iodata, lexical_socket_address, lexical_socket_controls,
    lexical_socket_iov_prefix, lexical_visit_projected_list, scalar_equal_with, scalar_rank,
    semantic_compare_prepared_operation, semantic_container_copy_words,
    semantic_hash_prepared_operation, semantic_scalar_flat_copy_words, socket_persistent_field,
    socket_persistent_fragment_backing, socket_persistent_fragment_word, socket_persistent_header,
    socket_persistent_native_field, socket_persistent_root_value,
};
#[cfg(test)]
use super::super::persistent_map_store::{
    arm_semantic_reserve_fault, clear_semantic_reserve_fault, semantic_equal_prepared_operation,
};
use super::super::persistent_map_store::{
    lexical_push_binary, lexical_push_float, lexical_push_integer,
};
use super::super::portable_hash_stream::PortableHashVisitor;
#[cfg(test)]
use super::super::structural_fragment::RegionSetDetachStructuralFault;
use super::super::structural_fragment::{
    FRAGMENT_EXTERNAL_IDENTITY_MARKER, FRAGMENT_FUN_METADATA_WORDS,
    FragmentBackingPreparationProgress, FragmentBackingPreparationSession,
    FragmentBackingRejection, FragmentBigIntSign, FragmentObjectShape, FragmentObjectStart,
    FragmentProjectionRejection, FragmentProofParts, FragmentRootLocation, FragmentRootShape,
    FragmentStorageSealCandidate, FragmentStorageSealProgress, FragmentStorageSealSession,
    FragmentStorageSealSessionStorage, FunCarrier, ResolvedFragmentRoot,
    StructuralFragmentSealRejection, StructuralFragmentSealReport, StructuralFragmentSegment,
};
#[cfg(test)]
use super::super::term_domain::FragmentHeapCopyBindingRejection;
use super::super::term_domain::{
    ActivatedModuleLiteralInline, ActivatedModuleLiteralTermRef, FragmentHeapCopyDestination,
    ModuleLiteralValueBatchPreparationRejection, PreparedModuleLiteralValueBatch,
    PreparedModuleLiteralValueBatchRole, PublicationTargetMarker, PublicationTargetReceipt,
    SchedulerTermLease, TermDomainClockRejection,
};
use super::super::{
    BINARY_WINDOW_ACTIVE_WRITABLE, BINARY_WINDOW_ALIAS, BINARY_WINDOW_INLINE, BINARY_WINDOW_LEASED,
    BINARY_WINDOW_MATCH_BACKING, BINARY_WINDOW_PADDED_INLINE, BINARY_WINDOW_TEMP_INLINE,
    DecodedExecutionWord, DecodedFragmentStorageWord, DirectKind, DirectReference, ExecutionWord,
    ExecutionWordError, ExternalKind, ExternalReference, FragmentBuildRejection,
    FragmentReferenceKind, FragmentStorageWord, FragmentStorageWordError, LexicalFconvF64,
    LexicalFunctionArityArgument, LexicalTermClass, MAX_EXECUTION_EXTERNAL_OWNER_SLOT,
    MAX_PROCESS_HEAP_WORDS, ObjectKind, ObjectStorageControl, ObjectStorageWord,
    RegionOwnerGeneration, RegionSetExactImmediate, RegionSetExactProbe, SegmentId, TermScopeEpoch,
    WordCount, WordOffset,
};
use super::super::{
    OwnedTermVisitCursor, OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection,
};
use crate::otp_hamt::MapKeyHash64;

const START_BITS: usize = 4;
const STARTS_PER_BYTE: usize = 8 / START_BITS;
pub(super) const BINARY_INLINE_BITS_LIMIT: u64 = 512;
const BEAM_WORD_BYTES: usize = size_of::<u64>();

fn has_exact_capacity<T>(values: &Vec<T>, expected: usize) -> bool {
    #[cfg(test)]
    if EXACT_BOX_OVERCAPACITY_FAULT.with(|armed| armed.replace(false)) {
        return false;
    }
    size_of::<T>() != 0 && values.len() <= expected && values.capacity() == expected
}

#[cfg(test)]
thread_local! {
    static EXACT_BOX_OVERCAPACITY_FAULT: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
fn arm_exact_box_overcapacity_fault() {
    EXACT_BOX_OVERCAPACITY_FAULT.with(|armed| armed.set(true));
}

fn finish_exact_box<T>(values: Vec<T>, expected: usize) -> Result<Box<[T]>, Vec<T>> {
    if size_of::<T>() == 0 || values.len() != expected || values.capacity() != expected {
        return Err(values);
    }
    // `Vec::into_boxed_slice` only shrinks when capacity exceeds length. This
    // exact-capacity precondition makes the conversion allocation-free.
    Ok(values.into_boxed_slice())
}

// Private graph-control storage retains the allocator that created it. Payload
// and escaping root owners remain on their original ownership routes.
type BuildVec<T> = ControlVec<T, OriginAllocator>;
type BuildBox<T> = ControlBox<[T], OriginAllocator>;
type RegionSetFragmentSpanPreparer<'a> = dyn FnMut(&RegionSetLiteralAreaFragmentSpan, usize) -> Result<(), RegionSetTermBuildRejection>
    + 'a;

fn has_exact_build_capacity<T>(values: &BuildVec<T>, expected: usize) -> bool {
    #[cfg(test)]
    if EXACT_BOX_OVERCAPACITY_FAULT.with(|armed| armed.replace(false)) {
        return false;
    }
    size_of::<T>() != 0 && values.len() <= expected && values.capacity() == expected
}

fn finish_exact_build_box<T>(
    values: BuildVec<T>,
    expected: usize,
) -> Result<BuildBox<T>, BuildVec<T>> {
    if size_of::<T>() == 0 || values.len() != expected || values.capacity() != expected {
        return Err(values);
    }
    Ok(values.into_boxed_slice())
}

trait PinnedRootScratchVec: core::ops::Deref<Target = [ExecutionWord]> + Extend<ExecutionWord> {
    fn empty() -> Self;
    fn reserve_exact(&mut self, count: usize) -> Result<(), ()>;
    fn has_exact_capacity(&self, count: usize) -> bool;
}

impl PinnedRootScratchVec for Vec<ExecutionWord> {
    fn empty() -> Self {
        Self::new()
    }

    fn reserve_exact(&mut self, count: usize) -> Result<(), ()> {
        self.try_reserve_exact(count).map_err(|_| ())
    }

    fn has_exact_capacity(&self, count: usize) -> bool {
        has_exact_capacity(self, count)
    }
}

impl PinnedRootScratchVec for BuildVec<ExecutionWord> {
    fn empty() -> Self {
        Self::new_in(capture_allocator())
    }

    fn reserve_exact(&mut self, count: usize) -> Result<(), ()> {
        self.try_reserve_exact(count).map_err(|_| ())
    }

    fn has_exact_capacity(&self, count: usize) -> bool {
        has_exact_build_capacity(self, count)
    }
}

/// The third nonzero, nonwrapping clock in the 5b RegionSet contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(transparent)]
struct DescriptorSlotGeneration(NonZeroU64);

impl DescriptorSlotGeneration {
    const INITIAL: Self = Self(NonZeroU64::MIN);

    fn successor(self) -> Result<Self, DescriptorSlotGenerationExhausted> {
        let next = self
            .0
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(DescriptorSlotGenerationExhausted)?;
        Ok(Self(next))
    }

    const fn get(self) -> u64 {
        self.0.get()
    }

    #[cfg(test)]
    const fn for_test(value: NonZeroU64) -> Self {
        Self(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DescriptorSlotGenerationExhausted;

/// Natural owner for mutable execution-word children of one resident family.
#[repr(transparent)]
struct ResidentChildren {
    slots: Box<[ExecutionWord]>,
}

impl ResidentChildren {
    fn new(slots: Box<[ExecutionWord]>) -> Self {
        Self { slots }
    }

    fn len(&self) -> usize {
        self.slots.len()
    }
}

/// Canonical sign retained by the temporary typed bignum descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum ResidentBigIntSign {
    Positive = 1,
    Negative = 2,
}

/// Exact temporary owner for one normalized bignum magnitude.
#[repr(C)]
struct ResidentBigIntDescriptor {
    limbs: Box<[u64]>,
    sign: ResidentBigIntSign,
}

impl ResidentBigIntDescriptor {
    fn new(sign: ResidentBigIntSign, limbs: Box<[u64]>) -> Result<Self, DescriptorInputRejection> {
        let descriptor = Self { limbs, sign };
        descriptor
            .validate()
            .map_err(DescriptorInputRejection::BigInt)?;
        Ok(descriptor)
    }

    fn validate(&self) -> Result<(), BigIntPayloadRejection> {
        match self.limbs.last() {
            None => Err(BigIntPayloadRejection::EmptyMagnitude),
            Some(0) => Err(BigIntPayloadRejection::LeadingZeroLimb),
            Some(_) => Ok(()),
        }
    }
}

fn normalized_bigint_heap_words(limbs: usize) -> Option<usize> {
    // OTP big.h BIG_NEED_SIZE: one header and the normalized ErtsDigit limbs.
    limbs.checked_add(1)
}

// OTP-29.0.5 erl_term.h FLOAT_SIZE_OBJECT on the selected 64-bit BEAM:
// one header followed by one IEEE-754 payload word. B5 record bytes stay separate.
const FLOAT_HEAP_WORDS: usize = 2;

const ORDINARY_BINARY_LEASE_HEAP_WORDS: usize = 3;

// OTP-29.0.5 erl_bits.h ERL_SUB_BITS_SIZE on 64-bit BEAM:
// size in words of an ErlSubBits (5 words).
pub(super) const ERL_SUB_BITS_WORDS: usize = 5;

// OTP-29.0.5 erl_bits.h ERL_REFC_BITS_SIZE on 64-bit BEAM:
// size in words needed to describe an off-heap binary as a term on the process heap
// (BinRef (3) + ErlSubBits (5) = 8 words).
pub(super) const ERL_REFC_BITS_WORDS: usize = 8;

fn fresh_inline_writer_words(bit_len: u64) -> Option<usize> {
    if bit_len > BINARY_INLINE_BITS_LIMIT {
        return None;
    }
    usize::try_from(bit_len.div_ceil(64))
        .ok()?
        .checked_add(3)
        .map(|words| words.max(7))
}

// OTP-29.0.5 erl_fun.h ERL_FUN_SIZE on 64-bit BEAM:
// size in words of ErlFunThing header (2 words).

// OTP-29.0.5 erl_map.h MAP_HEADER_FLATMAP_SZ on 64-bit BEAM:
// size in words of flatmap header (3 words).
pub(super) const MAP_HEADER_FLATMAP_WORDS: usize = 3;

// OTP-29.0.5 erl_record.h RECORD_INST_SIZE(0) on 64-bit BEAM:
// size in words of native record instance header (2 words).
pub(super) const RECORD_INST_HEADER_WORDS: usize = 2;

// OTP-29.0.5 erl_nfunc_sched.h / global.h ERTS_MAGIC_REF_THING_SIZE on 64-bit BEAM:
// size in words of magic ref / resource (3 words).
pub(super) const ERTS_MAGIC_REF_WORDS: usize = 3;

/// Temporary exact owner for one ordinary reference identity.
#[repr(transparent)]
struct ResidentRefDescriptor {
    identity: Ref,
}

/// Exact owner for one payload-bearing reference shell.
///
/// The [`Ref`] remains the complete BEAM-visible identity. The opaque payload,
/// including its optional save hook, is retained unchanged but never invoked
/// by B5 construction, projection, relocation, collection, or retirement.
/// Internal identities must belong to the exact B5 VM; External identities
/// retain their canonical node-incarnation lease with membership qualified to
/// this descriptor's VM before publication.
#[repr(C)]
struct ResidentMagicRefDescriptor {
    identity: Ref,
    payload: MagicPayload,
    policy_settled: bool,
}

impl ResidentMagicRefDescriptor {
    fn policy_charge_words(&self) -> usize {
        self.payload.orig_size_bytes() / BEAM_WORD_BYTES
    }

    fn policy_credited_words(&self) -> usize {
        if self.policy_settled {
            self.policy_charge_words()
        } else {
            0
        }
    }

    #[cfg(test)]
    fn validate_lease(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<(), MagicRefDescriptorRejection> {
        match self.identity.internal_domain() {
            Some(vm) if !lease.belongs_to_vm(vm) => Err(MagicRefDescriptorRejection::ForeignVm),
            Some(_) | None => Ok(()),
        }
    }

    fn validate_marker(
        &self,
        marker: &PublicationTargetMarker,
    ) -> Result<(), MagicRefDescriptorRejection> {
        match self.identity.internal_domain() {
            Some(vm) if !marker.belongs_to_vm(vm) => Err(MagicRefDescriptorRejection::ForeignVm),
            Some(_) | None => Ok(()),
        }
    }
}

/// Move-only prepublication owner for one magic-reference descriptor.
///
/// `MagicPayload` contains its own final opaque-program edge. Field order
/// still retires the identity lease before the payload.
struct ContainedMagicRefDescriptor(Option<ResidentMagicRefDescriptor>);

impl ContainedMagicRefDescriptor {
    fn settled(identity: Ref, payload: MagicPayload) -> Self {
        Self(Some(ResidentMagicRefDescriptor {
            identity,
            payload,
            policy_settled: true,
        }))
    }

    fn deferred(identity: Ref, payload: MagicPayload) -> Self {
        Self(Some(ResidentMagicRefDescriptor {
            identity,
            payload,
            policy_settled: false,
        }))
    }

    fn duplicate(source: &ResidentMagicRefDescriptor) -> Self {
        Self(Some(ResidentMagicRefDescriptor {
            identity: source.identity.clone(),
            payload: source.payload.clone(),
            policy_settled: source.policy_settled,
        }))
    }

    fn get(&self) -> &ResidentMagicRefDescriptor {
        self.0
            .as_ref()
            .expect("one checked magic-reference input retains its descriptor")
    }

    fn into_inner(mut self) -> ResidentMagicRefDescriptor {
        self.0
            .take()
            .expect("one checked magic-reference input retains its descriptor")
    }
}

/// Temporary exact owner for one port identity.
#[repr(transparent)]
struct ResidentPortDescriptor {
    identity: Port,
}

/// Exact owner for one DREAM-native resource identity.
///
/// The retained [`ResourceRef`] preserves its existing `Arc` allocation
/// identity and explicit-close state. RegionSet relocation clones only that
/// edge. Collection and terminal retirement drop the edge naturally and never
/// invoke `ResourceRef::close`.
#[repr(transparent)]
struct ResidentResourceDescriptor {
    resource: ResourceRef,
}

/// Prepublication terminal guard for one resource descriptor.
///
/// A custom resource's final `Arc` destructor may panic. Until the descriptor
/// is written into `B5Draft`, this guard contains that panic so validation,
/// planning, marker minting, allocation, and record-write rejection preserve
/// their typed result. `into_inner` is called only after every fallible record
/// check, immediately before the infallible raw write.
struct ContainedResourceDescriptor(Option<ResidentResourceDescriptor>);

impl ContainedResourceDescriptor {
    fn new(resource: ResourceRef) -> Self {
        Self(Some(ResidentResourceDescriptor { resource }))
    }

    fn get(&self) -> &ResidentResourceDescriptor {
        self.0
            .as_ref()
            .expect("one checked resource input retains its descriptor")
    }

    fn into_inner(mut self) -> ResidentResourceDescriptor {
        self.0
            .take()
            .expect("one checked resource input retains its descriptor")
    }
}

impl Drop for ContainedResourceDescriptor {
    fn drop(&mut self) {
        let Some(resource) = self.0.take() else {
            return;
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(resource);
        }));
        if let Err(payload) = result {
            #[cfg(test)]
            update_test_lifecycle(|snapshot| {
                snapshot.contained_resource_retirement_incidents += 1;
            });
            core::mem::forget(payload);
        }
    }
}

/// Temporary exact owner for one process identity.
#[repr(transparent)]
struct ResidentPidDescriptor {
    identity: Pid,
}

/// Value-only dormant fun metadata and its ordered captured environment.
///
/// This record owns no callable generation, code module, native binding, or
/// lookup capability. Invocation resolves its logical identity through the
/// CodeServer boundary after production term cutover.
#[repr(C)]
struct ResidentFunDescriptor {
    module: AtomIndex,
    function: AtomIndex,
    creator: Option<Pid>,
    children: ResidentChildren,
    new_uniq: Option<[u8; 16]>,
    arity: u32,
    fun_label: u32,
    index: u32,
    old_index: i32,
    old_uniq: u32,
    carrier: FunCarrier,
}

impl ResidentFunDescriptor {
    fn kind(&self) -> FunKind {
        self.carrier.kind()
    }

    fn validate(&self) -> Result<(), DescriptorPayloadRejection> {
        if self.kind() == FunKind::Local
            && (self.arity > u32::from(u8::MAX)
                || self.children.len() > usize::from(u8::MAX)
                || self
                    .creator
                    .as_ref()
                    .is_some_and(|creator| creator.id() != 0 || creator.serial() != 0))
        {
            return Err(DescriptorPayloadRejection::InvalidFun);
        }
        if self.kind() == FunKind::External
            && (self.fun_label != u32::MAX
                || self.index != 0
                || self.old_index != 0
                || self.old_uniq != 0
                || self.new_uniq.is_some()
                || self.creator.is_some()
                || !self.children.slots.is_empty())
        {
            return Err(DescriptorPayloadRejection::InvalidFun);
        }
        Ok(())
    }

    fn validate_marker(
        &self,
        marker: &PublicationTargetMarker,
    ) -> Result<(), DescriptorPayloadRejection> {
        self.validate()?;
        match self.creator.as_ref() {
            Some(creator)
                if creator
                    .internal_domain()
                    .is_some_and(|vm| marker.belongs_to_vm(vm)) =>
            {
                Ok(())
            }
            Some(_) => Err(DescriptorPayloadRejection::InvalidFun),
            None => Ok(()),
        }
    }
}

/// Borrow-only dormant Fun observation over one exact resident descriptor.
///
/// This view exposes scalar value metadata and ordered execution children. It
/// carries no code, generation, native binding, or owner projection.
struct ResidentFunProjection<'owner> {
    module: &'owner AtomIndex,
    function: &'owner AtomIndex,
    creator: Option<&'owner Pid>,
    environment: &'owner [ExecutionWord],
    new_uniq: Option<&'owner [u8; 16]>,
    arity: u32,
    fun_label: u32,
    index: u32,
    old_index: i32,
    old_uniq: u32,
    kind: FunKind,
}

/// Collection generation owned by one BinRef-equivalent lease.
///
/// This belongs to the lease rather than to any window. A young window may
/// alias an old lease, just as an ErlSubBits created from an old BinRef does in
/// OTP. The future collector moves this value only when it moves the lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum BinaryLeaseGeneration {
    Young = 1,
    Old = 2,
}

/// Exact owner-local equivalent of one OTP BinRef.
///
/// The containing qualified cold slot is the lease identity. The captured
/// owner preserves canonical accessible bytes, its exact retained root, and a
/// retained-byte charge snapped before the storage moves into B5. Payload or
/// root identity is deliberately not slot identity: two records may retain
/// one root and must still be charged independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinaryLeasePurpose {
    Ordinary,
    TemporaryInline,
}

#[repr(C)]
struct ResidentBinaryLeaseDescriptor {
    owner: BinaryOwnerLease,
    /// Most recently published active-writer epoch, or zero for a lease that
    /// was never writable.
    ///
    /// Same-owner aliases retain their observed epoch in the direct binary
    /// window. Advancing this value invalidates those aliases as writers while
    /// leaving their fixed byte/bit window readable.
    writable_epoch: u64,
    generation: BinaryLeaseGeneration,
    /// Whether the current epoch may still continue this allocation.
    writable_active: bool,
    /// This local header borrows an immutable literal owner's BinRef. Its
    /// physical lease stays live, but ordinary GC does not charge it to the
    /// process. Literal release must create an owned OLD lease explicitly.
    borrowed_immutable: bool,
    /// Policy words settled for this lease; physical pinning does not settle.
    policy_credited_words: usize,
    /// Private support leases retain their actual producer purpose.
    purpose: BinaryLeasePurpose,
}

struct ImmutableBinaryLeaseDescriptor {
    owner: CompactBinaryOwnerLease,
}

impl ImmutableBinaryLeaseDescriptor {
    const OLD: u8 = 1;
    const BORROWED: u8 = 2;
    const TEMPORARY: u8 = 4;
    const SETTLED: u8 = 8;

    fn settle_generation(&mut self, generation: BinaryLeaseGeneration) {
        let metadata = (self.owner.metadata() & !Self::OLD)
            | Self::SETTLED
            | if generation == BinaryLeaseGeneration::Old {
                Self::OLD
            } else {
                0
            };
        self.owner.set_metadata(metadata);
    }
}

#[derive(Clone, Copy)]
enum ResidentBinaryLeaseRef<'owner> {
    Immutable(&'owner ImmutableBinaryLeaseDescriptor),
    Writable(&'owner ResidentBinaryLeaseDescriptor),
}

impl<'owner> ResidentBinaryLeaseRef<'owner> {
    #[inline]
    fn owner(self) -> BinaryOwnerLeaseRef<'owner> {
        match self {
            Self::Immutable(record) => record.owner.read(),
            Self::Writable(record) => record.owner.read(),
        }
    }
    #[inline]
    fn writable_epoch(self) -> u64 {
        match self {
            Self::Immutable(_) => 0,
            Self::Writable(record) => record.writable_epoch,
        }
    }
    #[inline]
    fn writable_active(self) -> bool {
        match self {
            Self::Immutable(_) => false,
            Self::Writable(record) => record.writable_active,
        }
    }
    #[inline]
    fn generation(self) -> BinaryLeaseGeneration {
        match self {
            Self::Immutable(record) => {
                if record.owner.metadata() & ImmutableBinaryLeaseDescriptor::OLD != 0 {
                    BinaryLeaseGeneration::Old
                } else {
                    BinaryLeaseGeneration::Young
                }
            }
            Self::Writable(record) => record.generation,
        }
    }
    #[inline]
    fn borrowed_immutable(self) -> bool {
        match self {
            Self::Immutable(record) => {
                record.owner.metadata() & ImmutableBinaryLeaseDescriptor::BORROWED != 0
            }
            Self::Writable(record) => record.borrowed_immutable,
        }
    }
    #[inline]
    fn purpose(self) -> BinaryLeasePurpose {
        match self {
            Self::Immutable(record) => {
                if record.owner.metadata() & ImmutableBinaryLeaseDescriptor::TEMPORARY != 0 {
                    BinaryLeasePurpose::TemporaryInline
                } else {
                    BinaryLeasePurpose::Ordinary
                }
            }
            Self::Writable(record) => record.purpose,
        }
    }
    #[inline]
    fn policy_credited_words(self) -> usize {
        match self {
            Self::Immutable(record) => {
                if record.owner.metadata() & ImmutableBinaryLeaseDescriptor::SETTLED != 0 {
                    self.policy_charge_words()
                } else {
                    0
                }
            }
            Self::Writable(record) => record.policy_credited_words,
        }
    }
}

impl ResidentBinaryLeaseDescriptor {
    fn compact_metadata(&self) -> Option<u8> {
        if self.writable_epoch != 0 || self.writable_active {
            return None;
        }
        let charge = self.policy_charge_words();
        if self.policy_credited_words != 0 && self.policy_credited_words != charge {
            return None;
        }
        Some(
            if self.generation == BinaryLeaseGeneration::Old {
                ImmutableBinaryLeaseDescriptor::OLD
            } else {
                0
            } | if self.borrowed_immutable {
                ImmutableBinaryLeaseDescriptor::BORROWED
            } else {
                0
            } | if self.purpose == BinaryLeasePurpose::TemporaryInline {
                ImmutableBinaryLeaseDescriptor::TEMPORARY
            } else {
                0
            } | if self.policy_credited_words == charge {
                ImmutableBinaryLeaseDescriptor::SETTLED
            } else {
                0
            },
        )
    }

    fn from_validated_owner(generation: BinaryLeaseGeneration, owner: BinaryOwnerLease) -> Self {
        let policy_credited_words = owner.referenced_byte_size() / BEAM_WORD_BYTES;
        Self {
            owner,
            policy_credited_words,
            purpose: BinaryLeasePurpose::Ordinary,
            generation,
            writable_epoch: 0,
            writable_active: false,
            borrowed_immutable: false,
        }
    }

    fn try_active_writable(capacity: usize) -> Result<Self, ()> {
        let owner = BinaryOwnerLease::try_active_writable(capacity)?;
        let policy_credited_words = owner.referenced_byte_size() / BEAM_WORD_BYTES;
        Ok(Self {
            owner,
            policy_credited_words,
            purpose: BinaryLeasePurpose::Ordinary,
            generation: BinaryLeaseGeneration::Young,
            writable_epoch: 1,
            writable_active: true,
            borrowed_immutable: false,
        })
    }

    fn from_seeded_active_writable(owner: BinaryOwnerLease) -> Result<Self, ()> {
        owner.validate_active_writable().map_err(|_| ())?;
        let policy_credited_words = owner.referenced_byte_size() / BEAM_WORD_BYTES;
        Ok(Self {
            owner,
            policy_credited_words,
            purpose: BinaryLeasePurpose::Ordinary,
            generation: BinaryLeaseGeneration::Young,
            writable_epoch: 1,
            writable_active: true,
            borrowed_immutable: false,
        })
    }

    fn try_from_storage(
        generation: BinaryLeaseGeneration,
        storage: BinaryStorage,
    ) -> Result<Self, ResidentBinaryLeaseInputFailure> {
        let owner = match BinaryOwnerLease::try_from_storage(storage) {
            Ok(owner) => owner,
            Err(failure) => {
                return Err(ResidentBinaryLeaseInputFailure {
                    storage: failure.storage,
                    rejection: failure.rejection,
                });
            }
        };
        let policy_credited_words = owner.referenced_byte_size() / BEAM_WORD_BYTES;
        Ok(Self {
            owner,
            policy_credited_words,
            purpose: BinaryLeasePurpose::Ordinary,
            generation,
            writable_epoch: 0,
            writable_active: false,
            borrowed_immutable: false,
        })
    }

    fn validate(&self) -> Result<(), BinaryOwnerLeaseRejection> {
        ResidentBinaryLeaseRef::Writable(self).validate()
    }

    fn retained_words(&self) -> usize {
        ResidentBinaryLeaseRef::Writable(self).retained_words()
    }

    fn policy_charge_words(&self) -> usize {
        ResidentBinaryLeaseRef::Writable(self).policy_charge_words()
    }

    fn pin_after_detach(&mut self) {
        if !self.writable_active {
            return;
        }
        self.owner
            .pin_active_writable()
            .expect("validated active storage has one pin profile");
        self.writable_active = false;
    }

    fn finalize_fresh_ordinary(&mut self) -> Result<(), BinaryOwnerLeaseRejection> {
        if self.borrowed_immutable || !self.writable_active || self.writable_epoch == 0 {
            return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
        }
        let exact_bytes = usize::try_from(
            self.owner
                .accessible_bit_len()
                .ok_or(BinaryOwnerLeaseRejection::BitExtentOverflow)?
                .div_ceil(8),
        )
        .map_err(|_| BinaryOwnerLeaseRejection::BitExtentOverflow)?;
        if self.owner.retained_byte_charge() != exact_bytes {
            return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
        }
        self.owner.pin_active_writable()?;
        if self.owner.retained_byte_charge() != exact_bytes {
            return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
        }
        self.writable_active = false;
        self.validate()
    }

    #[inline]
    fn admits_writer_epoch(&self, epoch: u64) -> bool {
        ResidentBinaryLeaseRef::Writable(self).admits_writer_epoch(epoch)
    }
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
struct ResidentBinaryLeaseInputFailure {
    storage: BinaryStorage,
    rejection: BinaryOwnerLeaseRejection,
}

/// Exact mutable cursor owner for one admitted B5 match context.
///
/// `source` resolves to a direct binary window or a public literal-Area binary
/// in the same owner. The scanner validates the edge and rewrites it during stopped
/// relocation. No raw pointer or owning legacy Term survives in this record.
#[repr(C)]
struct ResidentMatchContextDescriptor {
    source: ExecutionWord,
    bit_position: Cell<u64>,
    bit_end: u64,
}

impl ResidentMatchContextDescriptor {
    fn new(
        source: ExecutionWord,
        bit_position: u64,
        bit_end: u64,
    ) -> Result<Self, DescriptorInputRejection> {
        let descriptor = Self {
            source,
            bit_position: Cell::new(bit_position),
            bit_end,
        };
        descriptor
            .validate_cursor()
            .map_err(DescriptorInputRejection::MatchContext)?;
        Ok(descriptor)
    }

    fn validate_cursor(&self) -> Result<(), MatchContextPayloadRejection> {
        if self.bit_position.get() > self.bit_end {
            return Err(MatchContextPayloadRejection::CursorPastEnd);
        }
        Ok(())
    }
}

/// Physical record edges: the actual definition tuple, then stored values.
/// Public record projections enumerate values in definition order only.
#[repr(C)]
struct ResidentNativeRecordDescriptor {
    children: ResidentChildren,
}

impl ResidentNativeRecordDescriptor {
    fn new(children: Box<[ExecutionWord]>) -> Result<Self, DescriptorInputRejection> {
        if children.is_empty() {
            return Err(DescriptorInputRejection::NativeRecordDefinitionMissing);
        }
        Ok(Self {
            children: ResidentChildren::new(children),
        })
    }

    fn validate(&self) -> Result<(), DescriptorPayloadRejection> {
        if self.children.len() == 0 {
            return Err(DescriptorPayloadRejection::NativeRecordDefinitionMissing);
        }
        Ok(())
    }

    fn definition(&self) -> ExecutionWord {
        self.children.slots[0]
    }
    fn field_count(&self) -> usize {
        self.children.len() - 1
    }
    fn values(&self) -> &[ExecutionWord] {
        &self.children.slots[1..]
    }
}

/// A lexical projection of the sole metadata authority. The actual definition
/// and order tuples are ordinary graph children, retained by copying and GC.
#[derive(Clone, Copy)]
struct ResidentNativeRecordDefinition<'source> {
    source: NativeRecordDefinitionSource<'source>,
    word: ExecutionWord,
}

#[derive(Clone, Copy)]
enum NativeRecordDefinitionSource<'source> {
    Live(&'source LiveB5Source<'source>),
    Draft(&'source B5Draft),
}

impl<'source> ResidentNativeRecordDefinition<'source> {
    fn new(
        source: NativeRecordDefinitionSource<'source>,
        word: ExecutionWord,
        field_count: usize,
    ) -> Result<Self, ()> {
        let definition = Self { source, word };
        if definition.tuple_arity(word)? != field_count.checked_add(5).ok_or(())? {
            return Err(());
        }
        let order = definition.field(0)?;
        if definition.tuple_arity(order)? != field_count {
            return Err(());
        }
        match definition.field(1)?.decode().map_err(|_| ())? {
            DecodedExecutionWord::Small(value) if u32::try_from(value).is_ok() => {}
            _ => return Err(()),
        }
        definition.atom(2)?;
        definition.atom(3)?;
        match definition.atom(4)?.atom().as_str() {
            "true" | "false" => {}
            _ => return Err(()),
        }
        Ok(definition)
    }

    fn validate_fields(&self, field_count: usize) -> Result<(), RegionSetTermBuildRejection> {
        let mut seen = Vec::<u8>::new();
        seen.try_reserve_exact(field_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        seen.resize(field_count, 0);
        let mut validate = || -> Result<(), ()> {
            let mut previous = None;
            for index in 0..field_count {
                let key = self.atom(5 + index)?;
                if previous.is_some_and(|previous| previous > key.index()) {
                    return Err(());
                }
                previous = Some(key.index());
                let ordinal = self.value_index(index).ok_or(())?;
                if ordinal >= field_count || seen[ordinal] != 0 {
                    return Err(());
                }
                seen[ordinal] = 1;
            }
            Ok(())
        };
        validate().map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)
    }

    fn tuple_coordinate(&self, word: ExecutionWord) -> Result<(DirectSpace, usize), ()> {
        let DecodedExecutionWord::Direct(reference) = word.decode().map_err(|_| ())? else {
            return Err(());
        };
        match self.source {
            NativeRecordDefinitionSource::Live(source) => {
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| ())?;
                if kind != DirectKind::Boxed {
                    return Err(());
                }
                Ok((space, start))
            }
            NativeRecordDefinitionSource::Draft(draft) => {
                initialized_draft_direct_coordinate(draft, reference).map_err(|_| ())
            }
        }
    }

    fn word_at(&self, space: DirectSpace, index: usize) -> Result<ObjectStorageWord, ()> {
        match self.source {
            NativeRecordDefinitionSource::Live(source) => source.word(space, index).map_err(|_| ()),
            NativeRecordDefinitionSource::Draft(draft) => {
                read_initialized_draft_direct_word(draft, space, index).map_err(|_| ())
            }
        }
    }

    fn literal_area_tuple(
        &self,
        word: ExecutionWord,
    ) -> Result<Option<LiteralAreaObjectView<'source>>, ()> {
        let DecodedExecutionWord::External(reference) = word.decode().map_err(|_| ())? else {
            return Ok(None);
        };
        let location = RelocationWordLocation::Root(0);
        let view = match self.source {
            NativeRecordDefinitionSource::Live(source) => {
                LiteralAreaObjectView::at(source, reference, location)
            }
            NativeRecordDefinitionSource::Draft(draft) => {
                LiteralAreaObjectView::at_draft(draft, reference, location)
            }
        }
        .map_err(|_| ())?;
        if view.shape() != FragmentObjectShape::Tuple {
            return Err(());
        }
        Ok(Some(view))
    }

    fn tuple_arity(&self, word: ExecutionWord) -> Result<usize, ()> {
        if word == ExecutionWord::empty_tuple() {
            return Ok(0);
        }
        if let Some(view) = self.literal_area_tuple(word)? {
            return view.physical_words().checked_sub(1).ok_or(());
        }
        let (space, start) = self.tuple_coordinate(word)?;
        let header = match self
            .word_at(space, start)?
            .decode_control()
            .map_err(|_| ())?
        {
            ObjectStorageControl::Header(header) if header.kind() == ObjectKind::Tuple => header,
            _ => return Err(()),
        };
        usize::try_from(header.payload_words()).map_err(|_| ())
    }

    fn tuple_field(&self, word: ExecutionWord, index: usize) -> Result<ExecutionWord, ()> {
        if index >= self.tuple_arity(word)? {
            return Err(());
        }
        if let Some(view) = self.literal_area_tuple(word)? {
            return view
                .public_value_at(index + 1, RelocationWordLocation::Root(0))
                .map_err(|_| ())?
                .ok_or(());
        }
        let (space, start) = self.tuple_coordinate(word)?;
        self.word_at(space, start + 1 + index)?
            .decode_execution()
            .map_err(|_| ())
    }

    fn field(&self, index: usize) -> Result<ExecutionWord, ()> {
        self.tuple_field(self.word, index)
    }

    fn atom(&self, index: usize) -> Result<&'static AtomIndex, ()> {
        let DecodedExecutionWord::Atom(index) = self.field(index)?.decode().map_err(|_| ())? else {
            return Err(());
        };
        crate::atom_registry::resolve(index)
            .map(|entry| entry.atom_index())
            .ok_or(())
    }

    fn module(&self) -> &'static AtomIndex {
        self.atom(2)
            .expect("validated immutable native-record module")
    }
    fn name(&self) -> &'static AtomIndex {
        self.atom(3)
            .expect("validated immutable native-record name")
    }
    fn is_exported(&self) -> bool {
        self.atom(4)
            .expect("validated immutable native-record export flag")
            .atom()
            .as_str()
            == "true"
    }

    fn value_index(&self, index: usize) -> Option<usize> {
        let order = self.field(0).ok()?;
        let DecodedExecutionWord::Small(value) =
            self.tuple_field(order, index).ok()?.decode().ok()?
        else {
            return None;
        };
        usize::try_from(value)
            .ok()
            .filter(|physical| self.tuple_arity(order).is_ok_and(|count| *physical < count))
    }

    fn field_name(&self, index: usize) -> Option<&'static AtomIndex> {
        self.atom(5 + self.value_index(index)?).ok()
    }
}

/// Typed payload authority for prepared and published cold records.
///
/// Publication derives each record kind from its variant; no stored kind
/// or byte locator duplicates that authority.
enum ResidentDescriptorInput {
    BigInt(ResidentBigIntDescriptor),
    Ref(ResidentRefDescriptor),
    MagicRef(ContainedMagicRefDescriptor),
    Port(ResidentPortDescriptor),
    Resource(ContainedResourceDescriptor),
    Pid(ResidentPidDescriptor),
    Fun(ResidentFunDescriptor),
    BinaryLease(ResidentBinaryLeaseDescriptor),
    MatchContext(ResidentMatchContextDescriptor),
    NativeRecord(ResidentNativeRecordDescriptor),
    LiteralArea(ResidentLiteralArea),
}

impl ResidentDescriptorInput {
    const fn kind(&self) -> DescriptorRecordKind {
        match self {
            Self::BigInt(_) => DescriptorRecordKind::ResidentBigInt,
            Self::Ref(_) => DescriptorRecordKind::ResidentRef,
            Self::MagicRef(_) => DescriptorRecordKind::ResidentMagicRef,
            Self::Port(_) => DescriptorRecordKind::ResidentPort,
            Self::Resource(_) => DescriptorRecordKind::ResidentResource,
            Self::Pid(_) => DescriptorRecordKind::ResidentPid,
            Self::Fun(_) => DescriptorRecordKind::ResidentFun,
            Self::BinaryLease(_) => DescriptorRecordKind::ResidentBinaryLease,
            Self::MatchContext(_) => DescriptorRecordKind::ResidentMatchContext,
            Self::NativeRecord(_) => DescriptorRecordKind::ResidentNativeRecord,
            Self::LiteralArea(_) => DescriptorRecordKind::ResidentLiteralArea,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
#[allow(
    clippy::enum_variant_names,
    reason = "the resident prefix distinguishes process records from immutable owner descriptors"
)]
enum DescriptorRecordKind {
    Vacant = 0x80,
    ResidentBigInt = 0x81,
    ResidentRef = 0x83,
    ResidentMagicRef = 0x84,
    ResidentFun = 0x85,
    ResidentPort = 0x86,
    ResidentResource = 0x87,
    ResidentPid = 0x88,
    ResidentBinaryLease = 0x8c,
    ResidentMatchContext = 0x8e,
    ResidentNativeRecord = 0x8f,
    ResidentLiteralArea = 0x90,
}

impl DescriptorRecordKind {
    const ALL: [Self; 12] = [
        Self::Vacant,
        Self::ResidentBigInt,
        Self::ResidentRef,
        Self::ResidentMagicRef,
        Self::ResidentFun,
        Self::ResidentPort,
        Self::ResidentResource,
        Self::ResidentPid,
        Self::ResidentBinaryLease,
        Self::ResidentMatchContext,
        Self::ResidentNativeRecord,
        Self::ResidentLiteralArea,
    ];

    const fn layout(self) -> Layout {
        match self {
            Self::Vacant => Layout::new::<()>(),
            Self::ResidentBigInt => Layout::new::<ResidentBigIntDescriptor>(),
            Self::ResidentRef => Layout::new::<ResidentRefDescriptor>(),
            Self::ResidentMagicRef => Layout::new::<ResidentMagicRefDescriptor>(),
            Self::ResidentFun => Layout::new::<ResidentFunDescriptor>(),
            Self::ResidentPort => Layout::new::<ResidentPortDescriptor>(),
            Self::ResidentResource => Layout::new::<ResidentResourceDescriptor>(),
            Self::ResidentPid => Layout::new::<ResidentPidDescriptor>(),
            Self::ResidentBinaryLease => Layout::new::<ResidentBinaryLeaseDescriptor>(),
            Self::ResidentMatchContext => Layout::new::<ResidentMatchContextDescriptor>(),
            Self::ResidentNativeRecord => Layout::new::<ResidentNativeRecordDescriptor>(),
            Self::ResidentLiteralArea => Layout::new::<ResidentLiteralArea>(),
        }
    }
}

/// Closed B5 placement decision for every current term family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum B5FamilyAdmission {
    Immediate,
    DirectCons,
    DirectTuple,
    DirectFloat,
    DirectRef,
    DirectFlatMap,
    DirectHamt,
    DirectBinaryWindow,
    ResidentDescriptor(DescriptorRecordKind),
}

const fn b5_family_admission(family: TermFamily) -> B5FamilyAdmission {
    match family {
        TermFamily::Immediate => B5FamilyAdmission::Immediate,
        TermFamily::Cons => B5FamilyAdmission::DirectCons,
        TermFamily::BigInt => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentBigInt)
        }
        TermFamily::Float => B5FamilyAdmission::DirectFloat,
        TermFamily::Ref => B5FamilyAdmission::DirectRef,
        TermFamily::MagicRef => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentMagicRef)
        }
        TermFamily::Fun => B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFun),
        TermFamily::Port => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPort)
        }
        TermFamily::Resource => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentResource)
        }
        TermFamily::Pid => B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPid),
        TermFamily::Tuple => B5FamilyAdmission::DirectTuple,
        TermFamily::FlatMap => B5FamilyAdmission::DirectFlatMap,
        TermFamily::HamtMap => B5FamilyAdmission::DirectHamt,
        TermFamily::Binary | TermFamily::BitBinary => B5FamilyAdmission::DirectBinaryWindow,
        TermFamily::MatchContext => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentMatchContext)
        }
        TermFamily::NativeRecord => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentNativeRecord)
        }
    }
}

const fn object_family(kind: ObjectKind) -> TermFamily {
    match kind {
        ObjectKind::Tuple => TermFamily::Tuple,
        ObjectKind::Float => TermFamily::Float,
        ObjectKind::BigInt => TermFamily::BigInt,
        ObjectKind::Ref => TermFamily::Ref,
        ObjectKind::MagicRef => TermFamily::MagicRef,
        ObjectKind::Fun => TermFamily::Fun,
        ObjectKind::Port => TermFamily::Port,
        ObjectKind::Resource => TermFamily::Resource,
        ObjectKind::Pid => TermFamily::Pid,
        ObjectKind::FlatMap => TermFamily::FlatMap,
        ObjectKind::HamtMap => TermFamily::HamtMap,
        ObjectKind::Binary => TermFamily::Binary,
        ObjectKind::BitBinary => TermFamily::BitBinary,
        ObjectKind::MatchContext => TermFamily::MatchContext,
        ObjectKind::NativeRecord => TermFamily::NativeRecord,
    }
}

#[derive(Clone, Copy)]
struct ColdDescriptorSlot {
    generation: DescriptorSlotGeneration,
    age: HeapObjectAge,
    placement: HeapObjectPlacement,
}

/// Original allocation placement, independent of age and slot reuse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum HeapObjectPlacement {
    #[default]
    Heap,
    Fragment,
}

impl HeapObjectPlacement {
    fn after_collection(self, mode: B5CollectionMode) -> Self {
        match mode {
            B5CollectionMode::Preserve => self,
            B5CollectionMode::Minor | B5CollectionMode::Full | B5CollectionMode::Hibernate => {
                Self::Heap
            }
        }
    }
}

/// Allocation age within this process heap, independent of slot reuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum HeapObjectAge {
    Fresh,
    Survivor,
    Old,
}

impl HeapObjectAge {
    #[cfg(test)]
    fn from_binary_generation(generation: BinaryLeaseGeneration) -> Self {
        match generation {
            BinaryLeaseGeneration::Young => Self::Fresh,
            BinaryLeaseGeneration::Old => Self::Old,
        }
    }

    fn after_collection(self, mode: B5CollectionMode) -> Self {
        match mode {
            B5CollectionMode::Preserve => self,
            B5CollectionMode::Minor => match self {
                Self::Fresh => Self::Survivor,
                Self::Survivor | Self::Old => Self::Old,
            },
            B5CollectionMode::Full | B5CollectionMode::Hibernate => Self::Survivor,
        }
    }

    fn binary_generation(self) -> BinaryLeaseGeneration {
        match self {
            Self::Fresh | Self::Survivor => BinaryLeaseGeneration::Young,
            Self::Old => BinaryLeaseGeneration::Old,
        }
    }
}

const _: () = {
    assert!(size_of::<DescriptorSlotGeneration>() == 8);
    assert!(size_of::<ResidentChildren>() == 16);
    assert!(size_of::<ResidentBigIntDescriptor>() == 24);
    assert!(size_of::<ResidentRefDescriptor>() == 40);
    assert!(size_of::<MagicPayload>() == 32);
    assert!(size_of::<ResidentMagicRefDescriptor>() == 80);
    assert!(align_of::<ResidentMagicRefDescriptor>() == 8);
    assert!(size_of::<ContainedMagicRefDescriptor>() == 80);
    assert!(size_of::<ResidentFunDescriptor>() == 136);
    assert!(align_of::<ResidentFunDescriptor>() == 8);
    assert!(size_of::<ResidentPortDescriptor>() == 24);
    assert!(size_of::<ResidentResourceDescriptor>() == 32);
    assert!(align_of::<ResidentResourceDescriptor>() == 8);
    assert!(size_of::<ResidentPidDescriptor>() == 24);
    assert!(size_of::<ResidentBinaryLeaseDescriptor>() == 64);
    assert!(size_of::<ResidentMatchContextDescriptor>() == 24);
    assert!(size_of::<ResidentNativeRecordDescriptor>() == 16);
};

/// Plain logical geometry retained in every inhabited B5 allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
struct CanonicalDescriptor {
    young_len: usize,
    // Actual direct words originally placed in fragments, outside heap checks.
    young_fragment_words: usize,
    // Original object-boundary ordinal, preserved across stopped growth.
    young_survivor_words: usize,
    young_capacity: usize,
    old_len: usize,
    old_capacity: usize,
    cold_len: usize,
    cold_capacity: usize,
}

/// Canonical move-only owner of one selected B5 allocation.
///
/// Construction and collection remain private. The type is re-exported only
/// so the scheduler's higher-ranked root admission can borrow the exact owner
/// that the eventual atomic `ProcessHeap` holder will consume.
#[doc(hidden)]
pub struct RegionSetOwner {
    core: Option<ControlBox<RegionSetCore, OriginAllocator>>,
}

/// Seal one opaque Store edge as one canonical detached HAMT Fragment root.
/// The work is fixed: three words, one object, one root, and one manifest edge.
/// Store entries and transitive Store edges are never traversed. Every failure
/// leaves the caller's edge intact for retry.
pub(in crate::execution_word) fn seal_nested_store_owned_fragment(
    lease: &SchedulerTermLease,
    edge: &PersistentNestedStoreEdge,
) -> Result<(SealedUniqueFragment, StructuralFragmentSealReport), RegionSetFragmentDetachRejection>
{
    lease
        .validate_region_set_detach_open()
        .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
    let segment = SegmentId::new(1).expect("one is a valid Fragment segment");
    let zero = WordOffset::new(0).expect("zero is a valid Fragment offset");
    let manifest_offset = WordOffset::new(2).expect("two is a valid Fragment offset");
    let allocator = capture_allocator();
    let mut words = BuildVec::new_in(allocator.clone());
    words
        .try_reserve_exact(3)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    words.push(
        FragmentStorageWord::from_region_set_header(ObjectKind::HamtMap, 2)
            .map_err(RegionSetFragmentDetachRejection::Word)?,
    );
    words.push(FragmentStorageWord::from_region_set_scalar(
        crate::execution_word::structural_fragment::FRAGMENT_PERSISTENT_MAP_MARKER,
    ));
    words.push(FragmentStorageWord::from_region_set_scalar(1));
    let mut starts = BuildVec::new_in(allocator.clone());
    starts
        .try_reserve_exact(1)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    starts.push(FragmentObjectStart::from_region_set_detach(
        zero,
        FragmentObjectShape::HamtMap,
    ));
    let fragment = StructuralFragmentSegment::from_region_set_detach(
        segment,
        WordCount::new(3).expect("three is a valid Fragment word count"),
        words,
        starts,
    );
    let mut segments = BuildVec::new_in(allocator.clone());
    segments
        .try_reserve_exact(1)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    segments.push(fragment);
    let mut roots = BuildVec::new_in(allocator.clone());
    roots
        .try_reserve_exact(1)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    roots.push(FragmentRootLocation::from_region_set_detach(
        FragmentRootShape::Boxed,
        segment,
        zero,
    ));
    let roots = finish_exact_build_box(roots, 1)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let (proof, report) = FragmentStorageSealCandidate::from_region_set_detach(segments, roots)
        .seal()
        .map_err(|error| RegionSetFragmentDetachRejection::Structural(error.reason()))?
        .into_parts();
    let mut manifest = BuildVec::new_in(allocator.clone());
    manifest
        .try_reserve_exact(1)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    manifest.push(RegionSetDetachBinaryManifestEntry::persistent_map(
        edge.clone_for_root().into_map_pair_store(),
        segment,
        manifest_offset,
    ));
    let manifest = finish_exact_build_box(manifest, 1)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let detached = lease
        .seal_region_set_detach(proof, manifest)
        .map_err(RegionSetFragmentDetachRejection::Fragment)?;
    Ok((detached, report))
}

const fn assert_published_storage_is_send(kind: DescriptorRecordKind) {
    const fn assert_send<T: Send>() {}

    assert_send::<RegionSetCore>();
    assert_send::<CanonicalDescriptor>();
    assert_send::<ObjectStorageWord>();
    assert_send::<ExecutionWord>();
    assert_send::<ColdDescriptorSlot>();

    match kind {
        DescriptorRecordKind::Vacant => assert_send::<()>(),
        DescriptorRecordKind::ResidentBigInt => assert_send::<ResidentBigIntDescriptor>(),
        DescriptorRecordKind::ResidentRef => assert_send::<ResidentRefDescriptor>(),
        DescriptorRecordKind::ResidentMagicRef => assert_send::<ResidentMagicRefDescriptor>(),
        DescriptorRecordKind::ResidentFun => assert_send::<ResidentFunDescriptor>(),
        DescriptorRecordKind::ResidentPort => assert_send::<ResidentPortDescriptor>(),
        DescriptorRecordKind::ResidentResource => assert_send::<ResidentResourceDescriptor>(),
        DescriptorRecordKind::ResidentPid => assert_send::<ResidentPidDescriptor>(),
        DescriptorRecordKind::ResidentBinaryLease => {
            assert_send::<ResidentBinaryLeaseDescriptor>();
        }
        DescriptorRecordKind::ResidentMatchContext => {
            assert_send::<ResidentMatchContextDescriptor>();
        }
        DescriptorRecordKind::ResidentNativeRecord => {
            assert_send::<ResidentNativeRecordDescriptor>();
        }
        DescriptorRecordKind::ResidentLiteralArea => assert_send::<ResidentLiteralArea>(),
    }
}

const _: () = {
    let mut index = 0;
    while index < DescriptorRecordKind::ALL.len() {
        assert_published_storage_is_send(DescriptorRecordKind::ALL[index]);
        index += 1;
    }
};

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
struct B5RelocationSuccess {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    report: B5RelocationReport,
    retirement_incident: Option<B5RetirementIncident>,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
struct B5RelocationFailure {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    rejection: B5RelocationRejection,
}

struct FragmentHeapCopySuccess {
    owner: RegionSetOwner,
    existing_roots: Box<[ExecutionWord]>,
    exported_roots: Box<[ExecutionWord]>,
    imported_binary_vheap: B5BinaryVHeapScan,
    replacement_young_binary_words: usize,
    replacement_old_binary_words: usize,
    retirement_incident: Option<B5RetirementIncident>,
    imported_allocation_words: usize,
    _literal_area_admissions: Vec<ResidentLiteralAreaAdmission>,
    placed_in_fragment: bool,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
struct FragmentHeapCopyFailure {
    owner: RegionSetOwner,
    existing_roots: Box<[ExecutionWord]>,
    rejection: FragmentHeapCopyRejection,
    retirement_incident: Option<B5RetirementIncident>,
}

#[derive(Debug)]
struct FragmentHeapCopyTransitFailure {
    rejection: FragmentHeapCopyRejection,
    retirement_incident: Option<B5RetirementIncident>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "one synchronous return moves the original inline collection report; boxing adds a fallible allocation after publication"
)]
enum B5CollectionOutcome<R = Box<[ExecutionWord]>> {
    Collected(B5CollectionSuccess<R>),
    Refused {
        owner: RegionSetOwner,
        roots: R,
        trace: Option<PreparedB5CollectionTrace>,
    },
}

struct B5CollectionSuccess<R = Box<[ExecutionWord]>> {
    owner: RegionSetOwner,
    roots: R,
    report: B5CollectionReport,
    retirement_incident: Option<B5RetirementIncident>,
    retained_fragment_spans: Box<[RegionSetLiteralAreaFragmentSpan]>,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
struct B5CollectionFailure<R = Box<[ExecutionWord]>> {
    owner: RegionSetOwner,
    roots: R,
    rejection: B5RelocationRejection,
}

impl<R> B5CollectionSuccess<R> {
    fn map_roots<S>(self, map: impl FnOnce(R) -> S) -> B5CollectionSuccess<S> {
        B5CollectionSuccess {
            owner: self.owner,
            roots: map(self.roots),
            report: self.report,
            retirement_incident: self.retirement_incident,
            retained_fragment_spans: self.retained_fragment_spans,
        }
    }
}

#[derive(Clone, Copy)]
enum MapUpdatePointRootCoverage {
    Local,
    Complete,
}

#[expect(
    clippy::large_enum_variant,
    reason = "the bounded HAMT route stays inline in its unpublished fitting receipt; boxing adds a fallible staging allocation"
)]
enum PreparedRegionSetMapUpdatePoint {
    NeedsInventory,
    NoOp,
    FlatAppend {
        tail: PreparedTermBuildTail<'static>,
        result_word: ExecutionWord,
        result_root_ordinal: usize,
        binary_vheap_words: (usize, usize),
        allocation_words: usize,
    },
    HamtAppend {
        publication: PublicationTargetReceipt,
        descriptor: CanonicalDescriptor,
        route: map_allocation::DirectHamtPointRoute,
        hash: MapKeyHash64,
        new_pair_count: usize,
        change: map_allocation::DirectHamtPointChange,
        physical_words: usize,
        result_word: ExecutionWord,
        result_root_ordinal: usize,
        binary_vheap_words: (usize, usize),
        allocation_words: usize,
    },
    Changed {
        candidate: RegionSetOwner,
        rewritten_roots: Box<[ExecutionWord]>,
        result_root_ordinal: usize,
        binary_vheap_words: (usize, usize),
        retirement: B5RetirementPlan,
        allocation_words: usize,
    },
}

/// Production-facing summary of one stopped RegionSet compaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetCollectionReport {
    /// Direct objects retained from young space.
    pub reachable_young_objects: usize,
    /// Direct words retained in young space.
    pub reachable_young_words: usize,
    /// Direct objects retained from old space.
    pub reachable_old_objects: usize,
    /// Direct words retained in old space.
    pub reachable_old_words: usize,
    /// Cold descriptors retained by the complete root graph.
    pub reachable_descriptors: usize,
    /// Mutable root slots rewritten to the replacement owner.
    pub roots_rewritten: usize,
    /// Reachable young-generation binary lease payload words after the
    /// selected generation transition.
    pub young_binary_words: usize,
    /// Reachable old-generation binary lease payload words after the selected
    /// generation transition.
    pub old_binary_words: usize,
    /// Semantic young-survivor heap words promoted by this Minor.
    pub promoted_heap_words: usize,
    /// Actual charged young-survivor payload words promoted by this Minor.
    /// Older owned leases can retain a separate process-policy credit.
    pub promoted_binary_words: usize,
    /// Eligible Young binary policy words after the selected sweep.
    pub young_binary_policy_words: usize,
    /// Eligible Young binary policy words promoted by this Minor.
    pub promoted_binary_policy_words: usize,
    /// Reachable young-generation BinRef-equivalent lease records.
    pub young_binary_leases: usize,
    /// Reachable old-generation BinRef-equivalent lease records.
    pub old_binary_leases: usize,
    /// Exact reachability attributable only to the caller-selected root
    /// subrange. The values are zero when no subrange was selected.
    pub excluded: RegionSetCollectionExcludedReachability,
}

/// Exact inert facts from the original stopped collection plan.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct RegionSetCollectionMarkedFacts {
    /// Original root-exclusive attribution across the generation transition.
    pub excluded: RegionSetCollectionExcludedReachability,
    /// Canonical marked semantic occupancy, including the excluded subrange.
    pub heap_words_after: RegionSetHeapWordObservation,
    /// Complete physical young destination, including retained literal words.
    pub destination_young_words: usize,
}

/// Physical literal relocation after the target's completed ordinary Major.
/// This receipt does not represent another completed BEAM collection.
#[doc(hidden)]
pub struct RegionSetLiteralReleaseCommit {
    /// A payload destructor or retirement hook failed after publication.
    pub retirement_incident: bool,
    /// Semantic message work completed or attempted by an unread-message pass.
    pub message_progress: Box<[RegionSetLiteralMessageProgress]>,
    /// A successful unread prefix stopped at the original CLA raw-unit limit.
    pub budget_yield: bool,
    /// Refreshed receipts for the retained off-heap carriers, in source order.
    pub retained_fragment_spans: Box<[RegionSetLiteralAreaFragmentSpan]>,
}

/// The remaining raw allowance of one original CLA handler slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetLiteralMessageBudget {
    pub remaining_raw_units: u64,
    pub scanned_messages_in_slice: usize,
}

/// Stable lane for one message in a frozen unread-literal pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetLiteralMessageLane {
    /// A receiver-local staged arrival.
    SameOwner,
    /// An entry in the priority-message lane.
    Priority,
    /// An entry in the ordinary arrival lane.
    Ordinary,
}

/// Stable identity for one message slot, including deferred message splits.
///
/// `sequence` is the original publication epoch. `part` selects one message
/// produced by a deferred placeholder at that same FIFO position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[doc(hidden)]
pub struct RegionSetLiteralMessageOrdinal {
    sequence: u64,
    part: u32,
}

impl RegionSetLiteralMessageOrdinal {
    /// Retain one original publication and its deferred output part.
    #[must_use]
    pub const fn new(sequence: u64, part: u32) -> Self {
        Self { sequence, part }
    }

    /// Original publication epoch.
    #[must_use]
    pub const fn sequence(self) -> u64 {
        self.sequence
    }

    /// Position among outputs from that original placeholder.
    #[must_use]
    pub const fn part(self) -> u32 {
        self.part
    }
}

/// Stable identity and semantic scan input for one unread message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetLiteralMessageRoots {
    lane: RegionSetLiteralMessageLane,
    lane_ordinal: RegionSetLiteralMessageOrdinal,
    payload_root: usize,
    label_root: Option<usize>,
    scanned_fragment_words: usize,
}

impl RegionSetLiteralMessageRoots {
    /// Bind one message to its frozen lane ordinal and complete root inventory.
    #[must_use]
    pub const fn new(
        lane: RegionSetLiteralMessageLane,
        lane_ordinal: RegionSetLiteralMessageOrdinal,
        payload_root: usize,
        label_root: Option<usize>,
        scanned_fragment_words: usize,
    ) -> Self {
        Self {
            lane,
            lane_ordinal,
            payload_root,
            label_root,
            scanned_fragment_words,
        }
    }
}

/// Semantic work for one original message, independent of physical copy size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetLiteralMessageProgress {
    /// Stable lane-local message identity.
    pub lane: RegionSetLiteralMessageLane,
    /// Original ordinal within the lane frozen for this pass.
    pub lane_ordinal: RegionSetLiteralMessageOrdinal,
    /// Semantic words in attached source fragments scanned by OTP's rule.
    pub scanned_fragment_words: usize,
    /// Occurrence-expanded semantic words copied from the literal area.
    pub literal_semantic_words: usize,
    /// The original message scan completed and its work can be retained.
    pub scan_committed: bool,
    /// All matching literal edges for this message were installed atomically.
    pub copy_committed: bool,
}

/// Refusal after an unread message scan or copy attempt, preserving its work receipt.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetLiteralMessageCopyFailure {
    /// The prepublication or exact graph-copy refusal.
    pub failure: RegionSetFragmentInstallFailure,
    /// Original message progress completed or attempted before refusal.
    pub message_progress: Box<[RegionSetLiteralMessageProgress]>,
}

/// Original contiguous free words at one on-heap incoming-message admission.
/// This scalar is consumed only by that prepared copy and grants no heap access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetIncomingMessageAllocation {
    contiguous_free_words: usize,
}

impl RegionSetIncomingMessageAllocation {
    /// Retain the receiver's available contiguous words before the copy.
    #[doc(hidden)]
    #[must_use]
    pub const fn new(contiguous_free_words: usize) -> Self {
        Self {
            contiguous_free_words,
        }
    }

    /// Reserve the alternate-send envelope in this admission's original
    /// semantic free-word budget. Exhaustion forces Fragment placement; the
    /// strict remaining-free > copied-words test stays unchanged.
    #[doc(hidden)]
    #[must_use]
    pub const fn with_reserved_copy_words(self, words: usize) -> Self {
        Self {
            contiguous_free_words: self.contiguous_free_words.saturating_sub(words),
        }
    }

    fn placement(self, copy_words: Option<usize>) -> HeapObjectPlacement {
        match copy_words {
            // erl_message.c uses a strict free > copy-size fit and never GC.
            Some(words) if self.contiguous_free_words > words => HeapObjectPlacement::Heap,
            _ => HeapObjectPlacement::Fragment,
        }
    }
}

/// Original process-owned words whose semantic shallow size is qualified.
///
/// Admitted direct objects and cold semantic shells contribute once per
/// allocation. Immutable Area bindings and borrowed literal binary support
/// contribute no process-owned heap words. This observes the published owner,
/// not cumulative construction work or physical backing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetHeapWordObservation {
    pub young_words: usize,
    /// Original fragment words, retained outside contiguous young admission.
    pub young_fragment_words: usize,
    pub old_words: usize,
    /// Original young survivors, including objects that the next GC may drop.
    pub young_survivor_words: usize,
}

impl RegionSetHeapWordObservation {
    /// Qualified young occupancy inside the original contiguous block.
    #[doc(hidden)]
    #[must_use]
    pub fn contiguous_young_words(self) -> usize {
        self.young_words
            .checked_sub(self.young_fragment_words)
            .expect("fragment occupancy is part of young usage")
    }

    fn include_cold(
        &mut self,
        age: HeapObjectAge,
        placement: HeapObjectPlacement,
        words: usize,
    ) -> Result<(), B5RelocationRejection> {
        let used = if age == HeapObjectAge::Old {
            &mut self.old_words
        } else {
            &mut self.young_words
        };
        *used = used
            .checked_add(words)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        if placement == HeapObjectPlacement::Fragment {
            if age != HeapObjectAge::Fresh {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            self.young_fragment_words = self
                .young_fragment_words
                .checked_add(words)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        }
        if age == HeapObjectAge::Survivor {
            self.young_survivor_words = self
                .young_survivor_words
                .checked_add(words)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        }
        Ok(())
    }

    fn checked_difference(self, before: Self) -> Result<Self, B5RelocationRejection> {
        let subtract = |after: usize, before: usize| {
            after
                .checked_sub(before)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)
        };
        Ok(Self {
            young_words: subtract(self.young_words, before.young_words)?,
            young_fragment_words: subtract(self.young_fragment_words, before.young_fragment_words)?,
            old_words: subtract(self.old_words, before.old_words)?,
            young_survivor_words: subtract(self.young_survivor_words, before.young_survivor_words)?,
        })
    }

    fn checked_add(self, delta: Self) -> Result<Self, B5RelocationRejection> {
        let add = |left: usize, right: usize| {
            left.checked_add(right)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)
        };
        Ok(Self {
            young_words: add(self.young_words, delta.young_words)?,
            young_fragment_words: add(self.young_fragment_words, delta.young_fragment_words)?,
            old_words: add(self.old_words, delta.old_words)?,
            young_survivor_words: add(self.young_survivor_words, delta.young_survivor_words)?,
        })
    }

    fn after_collection(self, mode: B5CollectionMode) -> Result<Self, B5RelocationRejection> {
        match mode {
            B5CollectionMode::Preserve => Ok(self),
            B5CollectionMode::Minor => {
                let young_words = self
                    .young_words
                    .checked_sub(self.young_survivor_words)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                Ok(Self {
                    young_words,
                    young_fragment_words: 0,
                    old_words: self
                        .old_words
                        .checked_add(self.young_survivor_words)
                        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
                    young_survivor_words: young_words,
                })
            }
            B5CollectionMode::Full | B5CollectionMode::Hibernate => {
                let young_words = self
                    .young_words
                    .checked_add(self.old_words)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                Ok(Self {
                    young_words,
                    young_fragment_words: 0,
                    old_words: 0,
                    young_survivor_words: young_words,
                })
            }
        }
    }
}

/// One contiguous root subrange whose exclusive graph reachability is
/// observed during a stopped RegionSet collection.
///
/// The collector validates the range against the complete mutable root view
/// before it withdraws the owner. A range may be empty, including at the end
/// of the root view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetCollectionRootRange {
    start: usize,
    len: usize,
}

impl RegionSetCollectionRootRange {
    #[doc(hidden)]
    #[must_use]
    pub const fn new(start: usize, len: usize) -> Self {
        Self { start, len }
    }

    fn checked_end(self, root_count: usize) -> Option<usize> {
        self.start
            .checked_add(self.len)
            .filter(|end| *end <= root_count)
    }
}

/// One original semantic root selection. The borrowed placements are used for
/// initial attribution; a deferred collection retains its checked marks and
/// scalar exclusion result, not another mailbox ownership index.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum RegionSetCollectionRootSelection<'a> {
    /// Existing contiguous exclusive-root category.
    Range(RegionSetCollectionRootRange),
    /// Exact current placement for every root in the sealed inventory.
    Placements(&'a [RegionSetHeapRootPlacement]),
}

impl RegionSetCollectionRootSelection<'_> {
    fn contains(self, index: usize) -> bool {
        match self {
            Self::Range(range) => index >= range.start && index < range.start + range.len,
            Self::Placements(placements) => {
                placements[index] == RegionSetHeapRootPlacement::OffHeap
            }
        }
    }
}

/// Current placement of one sealed semantic root. Signal-held Fragment roots
/// remain `OffHeap` until their actual Message conversion or terminal event.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RegionSetHeapRootPlacement {
    /// An ordinary process-owned root.
    #[default]
    Ordinary,
    /// A queued on-heap Message with an attached Fragment.
    OnHeapFragment,
    /// A queued off-heap Message or signal-held Fragment root.
    OffHeap,
}

/// Exact direct-word and binary-payload reachability attributable only to one
/// selected root subrange.
///
/// A graph reachable from both an ordinary root and an excluded root is not
/// counted here. The `before` fields describe the source generations. The
/// `after` fields describe the generations after the selected collection
/// transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetCollectionExcludedReachability {
    /// Qualified semantic young words private to these roots before GC.
    pub young_heap_words_before: usize,
    /// Original fragment words private to these roots before GC.
    pub young_fragment_words_before: usize,
    /// Qualified semantic old words private to these roots before GC.
    pub old_heap_words_before: usize,
    /// Qualified original young survivors private to these roots before GC.
    pub young_survivor_words_before: usize,
    /// Qualified semantic young words private to these roots after GC.
    pub young_heap_words_after: usize,
    /// Qualified post-collection young survivors private to these roots.
    pub young_survivor_words_after: usize,
    /// Semantic words still retained in original attached Fragment spans.
    pub young_fragment_words_after: usize,
    /// Exclusive young-survivor heap words promoted by this Minor.
    pub promoted_heap_words: usize,
    /// Qualified semantic old words private to these roots after GC.
    pub old_heap_words_after: usize,
    /// Young direct words reached only from the selected roots before GC.
    pub young_direct_words_before: usize,
    /// Old direct words reached only from the selected roots before GC.
    pub old_direct_words_before: usize,
    /// Young binary payload words reached only from the selected roots before
    /// GC.
    pub young_binary_words_before: usize,
    /// Old binary payload words reached only from the selected roots before
    /// GC.
    pub old_binary_words_before: usize,
    /// Credited Young binary words exclusive to attached mailbox roots.
    pub young_binary_credited_words_before: usize,
    /// Credited Old binary words exclusive to attached mailbox roots.
    pub old_binary_credited_words_before: usize,
    /// Young direct words reached only from the selected roots after GC.
    pub young_direct_words_after: usize,
    /// Old direct words reached only from the selected roots after GC.
    pub old_direct_words_after: usize,
    /// Young binary policy words exclusive to attached roots after GC.
    pub young_binary_policy_words_after: usize,
    /// Old binary policy words exclusive to attached roots after GC.
    pub old_binary_policy_words_after: usize,
    /// Young binary payload words reached only from the selected roots after
    /// GC.
    pub young_binary_words_after: usize,
    /// Old binary payload words reached only from the selected roots after GC.
    pub old_binary_words_after: usize,
}

/// Irreversible successful RegionSet collection publication.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetCollectionCommit {
    /// Exact generation, graph, root, and virtual-heap observations.
    pub report: RegionSetCollectionReport,
    /// Retirement of an unreachable contained payload panicked after the
    /// replacement owner became authoritative.
    pub retirement_incident: bool,
    /// Refreshed receipts for the retained off-heap carriers, in source order.
    pub retained_fragment_spans: Box<[RegionSetLiteralAreaFragmentSpan]>,
}

/// Typed terminal for one stopped RegionSet compaction.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetCollectionRejection {
    /// Retained raw encode frames exclude mutation of this process heap.
    EncodeFenced,
    /// The scheduler lease belongs to another term domain.
    TermDomain(TermDomainClockRejection),
    /// One supplied root does not belong to this exact owner.
    Root {
        /// Root ordinal in the consumed mutable view.
        index: usize,
        /// Exact shallow owner or word rejection.
        rejection: RegionRootValidationRejection,
    },
    /// The selected attribution range does not fit the complete root view.
    RootRange {
        /// First requested root ordinal.
        start: usize,
        /// Number of roots in the requested range.
        len: usize,
        /// Number of roots in the complete mutable view.
        roots: usize,
    },
    /// A deferred collection no longer names the exact original source.
    DeferredSourceChanged,
    /// Literal relocation needs a retired same-VM source and the original
    /// completed Major's stopped, fully mature young heap with no old space.
    LiteralSourceNotReady,
    /// One required source span is missing from the complete root inventory.
    LiteralRootSpanUnavailable {
        /// Exact source phase whose span is unavailable.
        span: RegionSetLiteralAreaGcNeedRootSpan,
        /// Span ordinal within that phase.
        ordinal: usize,
    },
    /// Scratch or replacement allocation failed before publication.
    AllocationFailure,
    /// A uniquely owned published RegionSet violated its storage invariant.
    OwnerStorageInvariant,
}

/// Physical binary payload totals before one Fragment import.
///
/// This lower report contains no process policy limit or floor. The GC owner
/// projects these two totals from its complete five-word policy and preserves
/// the other words when it settles the returned physical usage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetFragmentInstallVHeapBase {
    /// Existing young-generation binary payload words.
    pub young_binary_words: usize,
    /// Existing old-generation binary payload words.
    pub old_binary_words: usize,
}

/// Exact graph and physical binary-accounting result of one Fragment import.
///
/// The replacement values are usage totals only. The process heap remains the
/// sole owner of virtual-heap limits and the minimum floor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetFragmentInstallReport {
    /// Roots exported from the consumed Fragment cohort.
    pub exported_roots: usize,
    /// Replacement young-generation binary payload-word total.
    pub replacement_young_binary_words: usize,
    /// Replacement old-generation binary payload-word total.
    pub replacement_old_binary_words: usize,
    /// Fresh young-generation payload words imported from the Fragment.
    pub imported_young_binary_words: usize,
    /// Fresh BinRef-equivalent lease records imported from the Fragment.
    pub imported_young_binary_leases: usize,
    /// Newly copied tuple/cons, identity and binary semantic words, excluding
    /// reused coordinates and activated module literals.
    pub imported_allocation_words: usize,
    /// Whether any imported message words were allocated in a message fragment.
    pub placed_in_fragment: bool,
}

/// Irreversible successful Fragment root-batch publication.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetFragmentInstallCommit {
    /// Complete rewritten preexisting-root cohort, in caller order.
    pub rewritten_existing_roots: Box<[ExecutionWord]>,
    /// Complete exported-root cohort, in the Fragment's declared order.
    pub exported_roots: Box<[ExecutionWord]>,
    /// Exact graph and virtual-heap observation from candidate validation.
    pub report: RegionSetFragmentInstallReport,
    /// A contained owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Irreversible installation of one opaque detached term.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetDetachedTermInstallCommit {
    /// Rewritten existing roots when installing a selected Fragment graph.
    /// Exact inline values leave the existing cohort unchanged.
    pub rewritten_existing_roots: Option<Box<[ExecutionWord]>>,
    /// Exact destination-owned installed value.
    pub exported_root: ExecutionWord,
    /// Exact graph and virtual-heap observation.
    pub report: RegionSetFragmentInstallReport,
    /// A contained owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Irreversible installation of one ordered owned-term cohort.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetOwnedTermCohortInstallCommit {
    /// Rewritten existing roots when compound values replace the owner.
    pub rewritten_existing_roots: Option<Box<[ExecutionWord]>>,
    /// Complete destination-owned output cohort, in caller order.
    pub exported_roots: Box<[ExecutionWord]>,
    /// Exact imported graph and virtual-heap observation.
    pub report: RegionSetFragmentInstallReport,
    /// Literal sources admitted by this import, retained through the actual
    /// mailbox or process-birth publication boundary.
    pub literal_area_admissions: Vec<ResidentLiteralAreaAdmission>,
    /// Exact source allocations retained as this incoming message's attached
    /// fragment. Present only when the atomic copy selected Fragment placement.
    pub fragment_span: Option<RegionSetLiteralAreaFragmentSpan>,
    /// A contained owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Irreversible installation of one opaque mailbox payload and optional
/// sequential-trace label.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetDetachedMailboxInstallCommit {
    /// Rewritten existing roots when compound roles replace the owner.
    pub rewritten_existing_roots: Option<Box<[ExecutionWord]>>,
    /// Exact destination-owned payload root.
    pub payload_root: ExecutionWord,
    /// Exact destination-owned live label root.
    pub live_label_root: Option<ExecutionWord>,
    /// Exact imported graph and virtual-heap observation.
    pub report: RegionSetFragmentInstallReport,
    /// A contained owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Opaque lexical handle to one value staged by a destination term builder.
///
/// The handle carries no word, owner, coordinate, or projection authority. It
/// is usable only by the builder callback whose invariant brand minted it.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct BuiltTerm<'build> {
    value: usize,
    _brand: PhantomData<fn(&'build mut ()) -> &'build mut ()>,
}

/// Move-only host bytes for one destination-scoped BEAM binary build.
///
/// The payload exposes no slice, backing allocation, or retained-owner
/// projection. It is consumed once by [`TermBuilder::binary`], which selects
/// the existing B5 inline or leased representation before the destination
/// transaction may mutate a process heap.
#[doc(hidden)]
#[must_use = "owned binary bytes must be consumed by a term build or retired"]
pub struct OwnedBinaryBytes {
    bytes: Vec<u8>,
}

impl OwnedBinaryBytes {
    /// Seal one plain host byte buffer for a destination-scoped build.
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// Consume the sealed payload at a private term-kernel build boundary.
    pub(in crate::execution_word) fn into_vec(self) -> Vec<u8> {
        self.bytes
    }
}

/// Move-only host bytes for one exact destination-scoped BEAM bitstring.
///
/// The sealed payload owns exactly `ceil(bit_len / 8)` bytes. Bits are
/// significant from the most-significant side of each byte, and every unused
/// low bit in the final byte is zero. The payload exposes neither those bytes
/// nor its backing allocation and is consumed once by
/// [`TermBuilder::bitstring`].
#[doc(hidden)]
#[must_use = "owned bitstring bytes must be consumed by a term build or retired"]
pub struct OwnedBitstringBytes {
    bytes: Vec<u8>,
    bit_len: u64,
}

/// Why host bytes could not be sealed as one exact BEAM bitstring payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OwnedBitstringBytesRejection {
    /// The requested bit extent cannot be represented as a host byte extent.
    ByteExtentOverflow,
    /// The buffer is not exactly the byte extent required by `bit_len`.
    ByteExtentMismatch {
        /// Exact number of bytes required by the requested bit extent.
        expected: usize,
        /// Number of bytes supplied by the caller.
        observed: usize,
    },
    /// At least one unused low bit in the final byte was nonzero.
    NonZeroTrailingBits {
        /// Number of unused low bits in the final byte.
        unused_bits: u8,
    },
}

impl OwnedBitstringBytes {
    /// Seal one exact MSB-first host bit payload.
    ///
    /// Whole-byte payloads remain valid and later delegate to the canonical
    /// binary builder path. A partial final byte must already have all unused
    /// low bits cleared.
    ///
    /// # Errors
    ///
    /// Returns an exact extent or padding rejection when `bit_len` cannot be
    /// represented by the supplied bytes.
    ///
    /// # Panics
    ///
    /// Panics only if a remainder modulo eight cannot fit in `u8`, which would
    /// violate an arithmetic invariant.
    pub fn try_from_vec(
        bytes: Vec<u8>,
        bit_len: u64,
    ) -> Result<Self, OwnedBitstringBytesRejection> {
        let expected = usize::try_from(bit_len.div_ceil(8))
            .map_err(|_| OwnedBitstringBytesRejection::ByteExtentOverflow)?;
        if bytes.len() != expected {
            return Err(OwnedBitstringBytesRejection::ByteExtentMismatch {
                expected,
                observed: bytes.len(),
            });
        }
        let unused_bits =
            u8::try_from((8 - (bit_len % 8)) % 8).expect("a byte has fewer than eight unused bits");
        if unused_bits != 0 {
            let unused_mask = (1_u8 << unused_bits) - 1;
            if bytes.last().is_some_and(|byte| byte & unused_mask != 0) {
                return Err(OwnedBitstringBytesRejection::NonZeroTrailingBits { unused_bits });
            }
        }
        Ok(Self { bytes, bit_len })
    }

    /// Borrow the exact MSB-first payload without releasing ownership.
    #[doc(hidden)]
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Whether the canonical ordinary bitstring builder stores this payload inline.
    #[doc(hidden)]
    #[must_use]
    pub const fn uses_inline_storage(&self) -> bool {
        self.bit_len <= BINARY_INLINE_BITS_LIMIT
    }

    /// Return the exact significant bit extent.
    #[doc(hidden)]
    #[must_use]
    pub const fn bit_len(&self) -> u64 {
        self.bit_len
    }
}

/// Root-free field flags for one selected binary-match extraction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentBinaryMatchFlags {
    /// Interpret the extracted integer through two's-complement sign extension.
    pub signed: bool,
    /// Interpret whole source bytes least-significant byte first.
    pub little: bool,
    /// Resolve byte order from the current native target.
    pub native: bool,
}

impl ResidentBinaryMatchFlags {
    fn resolved_little(self) -> bool {
        if self.native {
            cfg!(target_endian = "little")
        } else {
            self.little
        }
    }
}

/// One source-relative extracted value retained until an atomic resident build.
#[doc(hidden)]
pub enum PreparedResidentBinaryMatchValue {
    Small(i64),
    BigInt(Box<NumBigInt>),
    Float(f64),
    Binary { bit_start: u64, bit_len: u64 },
}

impl PreparedResidentBinaryMatchValue {
    /// Encode one saved match position without exposing the numeric backend.
    #[must_use]
    pub fn position(bit_position: u64) -> Self {
        match i64::try_from(bit_position)
            .ok()
            .filter(|value| *value <= crate::execution_word::SMALL_MAX)
        {
            Some(value) => Self::Small(value),
            None => Self::BigInt(Box::new(NumBigInt::from(bit_position))),
        }
    }
}

/// Owned snapshot retained by host recipes and stopped build preparation.
#[doc(hidden)]
pub type PreparedResidentBinaryMatchSource = ResidentBinaryMatchSource<'static>;

/// Completion prepared under one original binary-match source borrow.
#[doc(hidden)]
#[expect(
    clippy::large_enum_variant,
    reason = "the complete build plan moves through lexical preflight without an additional unbudgeted allocation"
)]
pub enum PreparedResidentBinaryMatchCompletion {
    /// A mismatch or completed source-free observation, without mutation.
    NoBuild,
    /// Complete scalar outputs are prepared; commit only this source cursor.
    ScalarCursor(u64),
    /// Build the ordinary complete result cohort.
    Build(PreparedTermBuildCohortPlan),
}

/// Borrowed root validation for one unchanged resident owner.
///
/// Compound roots share one lazily reconstructed direct layout. Each word
/// still validates the supplied scan identity and its exact direct or cold
/// locus. The immutable borrow ends before any owner mutation or relocation.
#[doc(hidden)]
pub struct RegionSetRootAdmissionView<'owner> {
    owner: &'owner RegionSetOwner,
    source: Option<LiveB5Source<'owner>>,
}

impl<'owner> RegionSetRootAdmissionView<'owner> {
    /// Validate one inert word against this admission's exact owner.
    ///
    /// # Errors
    /// Returns the same malformed, foreign, stale or missing-locus rejection
    /// as individual root validation, before any root inventory can seal.
    pub fn admit(
        &mut self,
        identity: &RegionRootScanIdentity,
        word: ExecutionWord,
    ) -> Result<RegionRootLocus, RegionRootValidationRejection> {
        self.owner.validate_root_scan_identity(identity)?;
        self.owner
            .shallow_validate_root_word_with_open_source_after_identity(
                identity,
                word,
                &mut self.source,
            )
    }

    /// Bind one immutable scan identity for this unchanged owner loan.
    ///
    /// Identity validation stays lazy until the first admitted word, including
    /// for an empty inventory. The bound view owns the identity, so a caller
    /// cannot replace it between words after validation succeeds.
    #[must_use]
    pub fn bind(self, identity: RegionRootScanIdentity) -> RegionSetBoundRootAdmissionView<'owner> {
        RegionSetBoundRootAdmissionView {
            view: self,
            identity,
            validated: false,
        }
    }
}

/// Root validation under one immutable owner and owned scan identity.
///
/// The first word validates the identity before examining its tag. An
/// unchanged owner loan and inaccessible identity fields keep that proof valid
/// for later words. Every word retains its direct or external locus checks.
#[doc(hidden)]
pub struct RegionSetBoundRootAdmissionView<'owner> {
    view: RegionSetRootAdmissionView<'owner>,
    identity: RegionRootScanIdentity,
    validated: bool,
}

impl RegionSetBoundRootAdmissionView<'_> {
    /// Validate one word without reopening an already qualified identity.
    ///
    /// # Errors
    /// Returns the same identity, malformed-word or exact-locus rejection as
    /// individual admission. A rejected identity remains unvalidated.
    #[inline]
    pub fn admit(
        &mut self,
        word: ExecutionWord,
    ) -> Result<RegionRootLocus, RegionRootValidationRejection> {
        if !self.validated {
            self.view
                .owner
                .validate_root_scan_identity(&self.identity)?;
            self.validated = true;
        }
        self.view
            .owner
            .shallow_validate_root_word_with_open_source_after_identity(
                &self.identity,
                word,
                &mut self.view.source,
            )
    }
}

/// An immutable binary range retaining its exact backing resource.
///
/// Visible bytes use BEAM's MSB-first bit order, with zero unused final bits.
/// Subranges retain the original backing charge. Building a range keeps the
/// ordinary small-binary copy rule and exact native-resource ownership.
#[derive(Clone, Copy)]
enum RetainedBinaryRangeOrigin {
    Source,
    ConstructedOrCheckedRange,
}

#[derive(Clone)]
#[doc(hidden)]
pub struct RetainedBinaryRange {
    source: Arc<PreparedResidentBinaryMatchSource>,
    origin: RetainedBinaryRangeOrigin,
    bit_start: u64,
    bit_len: u64,
    byte_start: usize,
    byte_end: usize,
}

fn validate_fragment_binary_projection(
    projection: &crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection<'_>,
) -> Result<(ObjectKind, u64), RegionSetTermBuildRejection> {
    use crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection;

    let (kind, bit_len) = match projection {
        JoinedFragmentBinaryProjection::Inline {
            kind,
            bit_len,
            data,
        } => {
            if !matches!(kind, ObjectKind::Binary | ObjectKind::BitBinary)
                || (*kind == ObjectKind::Binary) != bit_len.is_multiple_of(8)
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            if *bit_len > BINARY_SYSTEM_LIMIT_BITS {
                return Err(RegionSetTermBuildRejection::Capacity);
            }
            if *bit_len > BINARY_INLINE_BITS_LIMIT {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            let data_words = usize::try_from(bit_len.div_ceil(64))
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            if data.len() != data_words {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            let tail_bits = bit_len % 64;
            if tail_bits != 0
                && data
                    .last()
                    .is_none_or(|word| word.scalar_payload_bits() & (u64::MAX >> tail_bits) != 0)
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            (*kind, *bit_len)
        }
        JoinedFragmentBinaryProjection::Leased {
            kind,
            bit_len,
            bit_start,
            owner,
            ..
        } => {
            if !matches!(kind, ObjectKind::Binary | ObjectKind::BitBinary)
                || (*kind == ObjectKind::Binary) != bit_len.is_multiple_of(8)
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            if *bit_len > BINARY_SYSTEM_LIMIT_BITS {
                return Err(RegionSetTermBuildRejection::Capacity);
            }
            let bit_end = bit_start
                .checked_add(*bit_len)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            if bit_end
                > owner
                    .accessible_bit_len()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            (*kind, *bit_len)
        }
    };
    Ok((kind, bit_len))
}

fn prepared_resident_binary_match_source_from_fragment_projection(
    projection: crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection<'_>,
) -> Result<PreparedResidentBinaryMatchSource, RegionSetTermBuildRejection> {
    use crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection;

    let (_, bit_len) = validate_fragment_binary_projection(&projection)?;
    let backing = match projection {
        JoinedFragmentBinaryProjection::Inline { data, .. } => {
            let byte_len = usize::try_from(bit_len.div_ceil(8))
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(byte_len)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for word in data {
                let packed = word.scalar_payload_bits().to_be_bytes();
                let remaining = byte_len - bytes.len();
                bytes.extend_from_slice(&packed[..remaining.min(packed.len())]);
            }
            if bytes.len() != byte_len {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            PreparedResidentBinaryMatchBacking::Inline(OwnedBinaryBytes::from_vec(bytes))
        }
        JoinedFragmentBinaryProjection::Leased {
            bit_start, owner, ..
        } => {
            let owner = owner
                .clone_pinned_exact()
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            PreparedResidentBinaryMatchBacking::Leased {
                descriptor: BinaryMatchLease::Owned(
                    ResidentBinaryLeaseDescriptor::from_validated_owner(
                        BinaryLeaseGeneration::Young,
                        owner,
                    ),
                ),
                bit_start,
            }
        }
    };
    Ok(ResidentBinaryMatchSource {
        root_alias_eligible: false,
        match_root_eligible: false,
        match_area_root: false,
        original_context_cursor: None,
        backing,
        bit_len,
        bit_position: 0,
        bit_end: bit_len,
    })
}

impl RetainedBinaryRange {
    /// Retain completed host bytes without copying their allocation.
    /// Capacity and shared-owner admission precede withdrawal, so refusal leaves
    /// the caller's original buffer available for retry.
    /// # Errors
    /// Rejects an unsupported extent or failure to admit the shared owner.
    #[doc(hidden)]
    pub fn try_from_prepared_bytes_in_place(
        bytes: &mut Vec<u8>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let bit_len = u64::try_from(bytes.len())
            .ok()
            .and_then(|len| len.checked_mul(8))
            .filter(|bits| *bits <= BINARY_SYSTEM_LIMIT_BITS)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let owner = BinaryOwnerLease::try_from_prepared_bytes_in_place(bytes)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        Self::from_source(
            RetainedBinaryRangeOrigin::Source,
            ResidentBinaryMatchSource {
                root_alias_eligible: false,
                match_root_eligible: false,
                match_area_root: false,
                original_context_cursor: None,
                backing: PreparedResidentBinaryMatchBacking::Leased {
                    descriptor: BinaryMatchLease::Owned(
                        ResidentBinaryLeaseDescriptor::from_validated_owner(
                            BinaryLeaseGeneration::Young,
                            owner,
                        ),
                    ),
                    bit_start: 0,
                },
                bit_len,
                bit_position: 0,
                bit_end: bit_len,
            },
        )
    }

    /// Number of visible bits.
    pub fn bit_len(&self) -> u64 {
        self.bit_len
    }

    /// Stable normalized visible bytes, including a padded partial final byte.
    pub fn bytes(&self) -> &[u8] {
        // Construction validates these immutable indices against this exact
        // source; checked subranges only narrow that validated byte interval.
        &self.source.bytes()[self.byte_start..self.byte_end]
    }

    /// Backing ownership information, independent of the visible range size.
    pub fn refc_info(&self) -> Option<crate::BinaryRefcInfo> {
        match &self.source.backing {
            PreparedResidentBinaryMatchBacking::Inline(_) => None,
            PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } => {
                Some(descriptor.owner().refc_info())
            }
        }
    }

    /// Borrow the resource association that this range publishes to a NIF.
    /// Checked small subbinaries copy their bytes and have no association.
    /// Larger subranges retain the actual resource, including repacked roots.
    pub fn native_resource_lease(&self) -> Option<&NativeResourceBinaryLease> {
        if matches!(
            self.origin,
            RetainedBinaryRangeOrigin::ConstructedOrCheckedRange
        ) && self.bit_len <= BINARY_INLINE_BITS_LIMIT
        {
            return None;
        }
        match &self.source.backing {
            PreparedResidentBinaryMatchBacking::Inline(_) => None,
            PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } => {
                descriptor.owner().native_resource_lease()
            }
        }
    }

    /// Select a whole-byte subrange without copying or changing backing charge.
    pub fn checked_byte_subrange(&self, offset: usize, length: usize) -> Option<Self> {
        let start = u64::try_from(offset).ok()?.checked_mul(8)?;
        let bit_len = u64::try_from(length).ok()?.checked_mul(8)?;
        if start.checked_add(bit_len)? > self.bit_len {
            return None;
        }
        let byte_start = self.byte_start.checked_add(offset)?;
        let byte_end = byte_start.checked_add(length)?;
        Some(Self {
            source: self.source.clone(),
            origin: RetainedBinaryRangeOrigin::ConstructedOrCheckedRange,
            bit_start: self.bit_start.checked_add(start)?,
            bit_len,
            byte_start,
            byte_end,
        })
    }

    /// Retain the original copied driver iovec arena, including small arenas.
    /// Port RECEIVE wraps each nonempty window as a leased binary; its visible
    /// length does not select inline storage or inflate the backing size.
    ///
    /// # Errors
    /// Returns original arena owner admission refusal before publication.
    #[doc(hidden)]
    pub fn try_from_driver_copied_bytes(
        bytes: Vec<u8>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let source = PreparedResidentBinaryMatchSource::try_from_iovec_copied_bytes(bytes)?;
        Self::from_source(RetainedBinaryRangeOrigin::Source, source)
    }

    /// Narrow a qualified leased driver input while preserving its original
    /// backing and leased representation, even for a small final iov window.
    ///
    /// # Errors
    /// Returns invalid extent or a non-leased/unaligned source rejection.
    #[doc(hidden)]
    pub fn checked_driver_byte_subrange(
        &self,
        offset: usize,
        len: usize,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let start = u64::try_from(offset)
            .ok()
            .and_then(|n| n.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let bit_len = u64::try_from(len)
            .ok()
            .and_then(|n| n.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if start
            .checked_add(bit_len)
            .is_none_or(|end| end > self.bit_len)
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let PreparedResidentBinaryMatchBacking::Leased { bit_start, .. } = &self.source.backing
        else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        let absolute_start = bit_start
            .checked_add(self.bit_start)
            .and_then(|n| n.checked_add(start))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if !absolute_start.is_multiple_of(8) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let byte_start = self
            .byte_start
            .checked_add(offset)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let byte_end = byte_start
            .checked_add(len)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        Ok(Self {
            source: self.source.clone(),
            origin: RetainedBinaryRangeOrigin::Source,
            bit_start: self
                .bit_start
                .checked_add(start)
                .ok_or(RegionSetTermBuildRejection::Capacity)?,
            bit_len,
            byte_start,
            byte_end,
        })
    }

    /// Capture a complete shared-byte binary, copying small inline values.
    ///
    /// # Errors
    /// Returns a typed extent, allocation or owner-admission rejection.
    pub fn try_from_shared_bytes(bytes: Arc<[u8]>) -> Result<Self, RegionSetTermBuildRejection> {
        let bit_len = u64::try_from(bytes.len())
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if bit_len <= BINARY_INLINE_BITS_LIMIT {
            let mut copied = Vec::new();
            copied
                .try_reserve_exact(bytes.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            copied.extend_from_slice(&bytes);
            return Self::from_source(
                RetainedBinaryRangeOrigin::ConstructedOrCheckedRange,
                PreparedResidentBinaryMatchSource {
                    root_alias_eligible: false,
                    match_root_eligible: false,
                    match_area_root: false,
                    original_context_cursor: None,
                    backing: PreparedResidentBinaryMatchBacking::Inline(
                        OwnedBinaryBytes::from_vec(copied),
                    ),
                    bit_len,
                    bit_position: 0,
                    bit_end: bit_len,
                },
            );
        }
        Self::from_storage(
            BinaryStorage::ordinary(bytes),
            RetainedBinaryRangeOrigin::ConstructedOrCheckedRange,
        )
    }

    /// Retain a complete native-resource binary backing.
    ///
    /// # Errors
    /// Returns a typed extent or owner-admission rejection.
    pub fn try_from_native_resource(
        lease: NativeResourceBinaryLease,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        Self::from_storage(
            BinaryStorage::native_resource(lease),
            RetainedBinaryRangeOrigin::Source,
        )
    }

    pub(in crate::execution_word) fn from_fragment_projection(
        projection: crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection<'_>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let source = prepared_resident_binary_match_source_from_fragment_projection(projection)?;
        Self::from_source(RetainedBinaryRangeOrigin::Source, source)
    }

    fn from_storage(
        storage: BinaryStorage,
        origin: RetainedBinaryRangeOrigin,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let descriptor =
            ResidentBinaryLeaseDescriptor::try_from_storage(BinaryLeaseGeneration::Young, storage)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let bit_len = u64::try_from(descriptor.owner.accessible_bytes().len())
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        Self::from_source(
            origin,
            PreparedResidentBinaryMatchSource {
                root_alias_eligible: false,
                match_root_eligible: false,
                match_area_root: false,
                original_context_cursor: None,
                backing: PreparedResidentBinaryMatchBacking::Leased {
                    descriptor: BinaryMatchLease::Owned(descriptor),
                    bit_start: 0,
                },
                bit_len,
                bit_position: 0,
                bit_end: bit_len,
            },
        )
    }

    fn from_source(
        origin: RetainedBinaryRangeOrigin,
        mut source: PreparedResidentBinaryMatchSource,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        if source.bit_len > BINARY_SYSTEM_LIMIT_BITS {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let start = source.backing_bit_start();
        let end = start
            .checked_add(source.bit_len)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end
            > u64::try_from(source.bytes().len())
                .ok()
                .and_then(|len| len.checked_mul(8))
                .ok_or(RegionSetTermBuildRejection::Capacity)?
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let needs_padding = start.is_multiple_of(8)
            && !source.bit_len.is_multiple_of(8)
            && source.bytes()[usize::try_from((end - 1) / 8)
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?]
                & ((1 << (8 - end % 8)) - 1)
                != 0;
        if !start.is_multiple_of(8) || needs_padding {
            let len = usize::try_from(source.bit_len.div_ceil(8))
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(len)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            bytes.resize(len, 0);
            copy_bits(&mut bytes, 0, source.bytes(), start, source.bit_len);
            source.backing = match source.backing {
                PreparedResidentBinaryMatchBacking::Inline(_) => {
                    PreparedResidentBinaryMatchBacking::Inline(OwnedBinaryBytes::from_vec(bytes))
                }
                PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } => {
                    let owner = descriptor
                        .owner()
                        .try_repacked_retaining_root(bytes)
                        .map_err(|failure| match failure {
                            BinaryOwnerLeaseRepackFailure::Allocation => {
                                RegionSetTermBuildRejection::Allocation
                            }
                            BinaryOwnerLeaseRepackFailure::Owner => {
                                RegionSetTermBuildRejection::OwnerStorageInvariant
                            }
                        })?;
                    PreparedResidentBinaryMatchBacking::Leased {
                        descriptor: BinaryMatchLease::Owned(
                            ResidentBinaryLeaseDescriptor::from_validated_owner(
                                BinaryLeaseGeneration::Young,
                                owner,
                            ),
                        ),
                        bit_start: 0,
                    }
                }
            };
        }
        let byte_start = usize::try_from(source.backing_bit_start() / 8)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let byte_len = usize::try_from(source.bit_len.div_ceil(8))
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let byte_end = byte_start
            .checked_add(byte_len)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if byte_end > source.bytes().len() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let bit_len = source.bit_len;
        Ok(Self {
            source: Arc::new(source),
            origin,
            bit_start: 0,
            bit_len,
            byte_start,
            byte_end,
        })
    }
}
impl core::fmt::Debug for RetainedBinaryRange {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RetainedBinaryRange")
            .field("bit_len", &self.bit_len)
            .field("bytes", &self.bytes())
            .finish()
    }
}
impl PartialEq for RetainedBinaryRange {
    fn eq(&self, other: &Self) -> bool {
        self.bit_len == other.bit_len && self.bytes() == other.bytes()
    }
}
impl Eq for RetainedBinaryRange {}
impl PartialOrd for RetainedBinaryRange {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for RetainedBinaryRange {
    fn cmp(&self, other: &Self) -> Ordering {
        self.bytes()
            .cmp(other.bytes())
            .then(self.bit_len.cmp(&other.bit_len))
    }
}
impl Hash for RetainedBinaryRange {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.bit_len.hash(state);
        self.bytes().hash(state);
    }
}

enum TermBuildValue {
    ExistingRoot(usize),
    Small(i64),
    Atom(Atom),
    Nil,
    EmptyTuple,
    Node(usize),
}

#[derive(Clone, Copy)]
enum PreparedTermBuildValue {
    ExistingRoot(usize),
    ImportedRole(usize),
    Inline(ExecutionWord),
    Node(usize),
}

/// Resolve only immediate atom keys before either Flat writer stages words.
/// Reorder the actual recipe pairs so cold-slot remapping follows the same
/// value associations after fitting publication chooses reusable slots.
fn normalize_term_build_flat_atoms(
    plan: &mut PreparedGraphTermBuild,
    roots: &[ExecutionWord],
    imported: &[ExecutionWord],
) -> Result<(), RegionSetTermBuildRejection> {
    let atom = |value: usize| -> Result<Option<u64>, RegionSetTermBuildRejection> {
        let word = match plan.values.get(value) {
            Some(PreparedTermBuildValue::Inline(word)) => Some(*word),
            Some(PreparedTermBuildValue::ExistingRoot(ordinal)) => Some(
                *roots
                    .get(*ordinal)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            ),
            Some(PreparedTermBuildValue::ImportedRole(ordinal)) => Some(
                *imported
                    .get(*ordinal)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            ),
            Some(PreparedTermBuildValue::Node(_)) => None,
            None => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        Ok(word
            .filter(|word| matches!(word.decode(), Ok(DecodedExecutionWord::Atom(_))))
            .map(ExecutionWord::raw))
    };
    for node in &mut plan.nodes {
        let TermBuildNode::FlatMap { children, .. } = node else {
            continue;
        };
        let (pairs, remainder) = children.as_chunks_mut::<2>();
        if !remainder.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let mut start = None;
        let mut end = 0;
        for (index, pair) in pairs.iter().enumerate() {
            if atom(pair[0])?.is_some() {
                if start.is_some() && end != index {
                    return Err(RegionSetTermBuildRejection::FlatMapKeyOrder);
                }
                start.get_or_insert(index);
                end = index + 1;
            }
        }
        if let Some(start) = start {
            // Atoms are immediate and stable across owner movement. OTP's
            // erts_cmp_flatmap_keys uses their encoded registry order here;
            // compound keys continue to use exact semantic term order.
            pairs[start..end].sort_unstable_by_key(|pair| {
                atom(pair[0])
                    .expect("the complete atom run was qualified before sorting")
                    .expect("the selected run contains only immediate atoms")
            });
        }
    }
    Ok(())
}

/// Immutable pin and inert window facts for the prepared source. The pin
/// prevents backing-identity reuse until qualification; it cannot name a
/// resident locus or create a carrier slot.
struct BinaryViewSourceExpectation {
    owner: BinaryOwnerLease,
    bit_start: u64,
    bit_len: u64,
    context_cursor: Option<(u64, u64)>,
}

enum MatchContextSourceExpectation {
    Leased(BinaryViewSourceExpectation),
    Area {
        bit_len: u64,
        context_cursor: Option<(u64, u64)>,
        backing: MatchAreaBackingExpectation,
    },
    Inline {
        bytes: [u8; 64],
        bit_len: u64,
        context_cursor: Option<(u64, u64)>,
    },
}

enum MatchAreaBackingExpectation {
    Inline([u8; 64]),
    Leased {
        owner: BinaryOwnerLease,
        bit_start: u64,
    },
}

#[derive(Clone, Copy)]
struct NativeRecordDefinitionField {
    name: usize,
    value: usize,
    original: usize,
}

enum TermBuildNode {
    Ref {
        identity: Ref,
    },
    MagicRef {
        descriptor: Option<ContainedMagicRefDescriptor>,
    },
    Port {
        identity: Port,
    },
    Resource {
        descriptor: Option<ContainedResourceDescriptor>,
    },
    Pid {
        identity: Pid,
    },
    Fun {
        module: usize,
        function: usize,
        creator: Option<Pid>,
        env: BuildBox<usize>,
        new_uniq: Option<[u8; 16]>,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        carrier: FunCarrier,
    },
    Cons {
        head: usize,
        tail: usize,
    },
    Tuple {
        fields: BuildBox<usize>,
    },
    TupleUpdate {
        source: usize,
        fields: BuildBox<Option<usize>>,
    },
    NativeRecord {
        definition: usize,
        definition_fields: Option<BuildBox<NativeRecordDefinitionField>>,
        module: usize,
        name: usize,
        is_exported: bool,
        field_names: BuildBox<usize>,
        fields: BuildBox<usize>,
    },
    NativeRecordUpdate {
        source: usize,
        module: usize,
        name: usize,
        is_exported: bool,
        field_count: usize,
        updates: BuildBox<(usize, usize)>,
    },
    FlatMap {
        pair_count: usize,
        children: BuildBox<usize>,
    },
    HamtMap {
        children: BuildBox<usize>,
        route: map_allocation::DirectHamtRouteLayout,
    },
    BigInt {
        sign: ResidentBigIntSign,
        limbs: Box<[u64]>,
    },
    Float {
        bits: u64,
    },
    Binary {
        kind: ObjectKind,
        bit_start: u64,
        bit_len: u64,
        payload: Option<TermBuildBinaryPayload>,
        source: TermBuildBinarySource,
    },
    BinaryView {
        source: usize,
        expected: BinaryViewSourceExpectation,
        kind: ObjectKind,
        bit_start: u64,
        bit_len: u64,
        is_match_context_backing: bool,
    },
    MatchContext {
        source: usize,
        expected: Option<MatchContextSourceExpectation>,
        bit_position: u64,
        bit_end: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TermBuildBinarySource {
    Refc,
    ExtractedSlice,
    TemporaryWritable,
}

enum TermBuildBinaryPayload {
    Inline(OwnedBinaryBytes),
    Leased(ResidentBinaryLeaseDescriptor),
}

#[derive(Clone, Copy)]
enum TermBuildNodePlacement {
    LocalPid {
        id: u32,
        serial: u32,
    },
    EmptyTuple,
    Direct {
        offset: usize,
        kind: DirectKind,
    },
    Cold {
        ordinal: usize,
    },
    Binary {
        offset: usize,
        lease_ordinal: Option<usize>,
    },
}

/// Opaque root handle supplied by one destination context.
///
/// The handle names one entry in the context's exact continuation-local root
/// cohort. It contains no complete-inventory ordinal or execution word and is
/// valid only inside the higher-ranked builder call that minted it.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct TermBuildRoot<'build> {
    local_ordinal: usize,
    _brand: PhantomData<fn(&'build mut ()) -> &'build mut ()>,
}

/// Nonescaping view of the exact resident-root cohort admitted to a build.
///
/// Root ordinals are local to this cohort. The scheduler separately owns the
/// private map from these handles into its complete root inventory.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct TermBuildRootCohort<'build> {
    len: usize,
    _brand: PhantomData<fn(&'build mut ()) -> &'build mut ()>,
}

/// Scheduler-prepared private map from one local build cohort into the
/// complete destination root inventory.
///
/// The map is move-only and thread-bound. Its sole production constructor is
/// the scheduler root-inventory authority; term builders never see or guess a
/// global root ordinal.
#[doc(hidden)]
pub struct TermBuildRootMap {
    complete_inventory_ordinals: Box<[usize]>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Why a scheduler-local build-root map could not be sealed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum TermBuildRootMapRejection {
    /// One local handle named a slot outside the complete root inventory.
    OutOfRange {
        /// Local root ordinal whose mapping was invalid.
        local_ordinal: usize,
        /// Proposed complete-inventory ordinal.
        complete_ordinal: usize,
        /// Exact complete root inventory length.
        complete_root_count: usize,
    },
    /// Two distinct local handles named the same complete-inventory slot.
    Duplicate {
        /// First local root ordinal naming the slot.
        first_local_ordinal: usize,
        /// Later local root ordinal naming the same slot.
        second_local_ordinal: usize,
        /// Duplicated complete-inventory ordinal.
        complete_ordinal: usize,
    },
}

/// Preparation failure before a semantic term-build plan may mutate B5.
#[derive(Debug)]
#[doc(hidden)]
pub enum TermBuildPlanPreparationRejection<ResolveError> {
    /// The local root cohort and scheduler inventory map disagree.
    RootMapArity {
        /// Root count declared by the semantic plan.
        expected: usize,
        /// Root count supplied by the scheduler map.
        observed: usize,
    },
    /// Destination atom resolution or admission failed.
    AtomResolution(ResolveError),
    /// The resolver returned an index for another canonical atom.
    AtomIdentity,
    /// A resolved portable immediate cannot be packed in an execution word.
    ImmediateWord(ExecutionWordError),
    /// Exact resolved-plan scratch could not be allocated.
    Allocation,
}

/// Move-only semantic build plan produced without a process or heap borrow.
///
/// The plan contains canonical portable values, private local-root roles, and
/// structural nodes. It contains no execution word, AtomIndex, RegionSet
/// owner, complete-inventory ordinal, or publication capability.
#[doc(hidden)]
#[must_use = "a prepared term build must install or retire"]
struct PreparedTermBuildCohortOutputs {
    values: BuildBox<usize>,
}
struct PreparedTermBuildCohortOutputScratch {
    values: BuildBox<usize>,
    words: Option<Box<[ExecutionWord]>>,
}

/// One ordered result cohort built by a single canonical graph transaction.
/// No aggregate tuple is added to the process heap.
#[doc(hidden)]
#[must_use = "a cohort plan must install or retire its original sources"]
pub struct PreparedTermBuildCohortPlan(PreparedTermBuildPlan);

/// Move-only semantic build plan against branded local source roles.
#[doc(hidden)]
#[must_use = "a prepared term build must install or retire"]
pub struct PreparedTermBuildPlan {
    recipe: TermBuildPlanRecipe,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

enum TermBuildPlanRecipe {
    Leaf(TermBuildLeafPlan),
    Graph(GraphTermBuildPlan),
}

struct TermBuildLeafPlan {
    leaf: TermBuildLeaf,
    local_root_count: usize,
    allocator: OriginAllocator,
}

enum TermBuildLeaf {
    Small(i64),
    Atom(Atom),
    Nil,
    EmptyTuple,
    Cold(TermBuildColdLeaf),
}

enum TermBuildColdLeaf {
    Ref {
        identity: Ref,
    },
    MagicRef {
        descriptor: Option<ContainedMagicRefDescriptor>,
    },
    Port {
        identity: Port,
    },
    Resource {
        descriptor: Option<ContainedResourceDescriptor>,
    },
    Pid {
        identity: Pid,
    },
    BigInt {
        sign: ResidentBigIntSign,
        limbs: Box<[u64]>,
    },
    Float {
        bits: u64,
    },
}

struct GraphTermBuildPlan {
    cohort_outputs: Option<PreparedTermBuildCohortOutputs>,
    values: BuildVec<TermBuildValue>,
    nodes: BuildVec<TermBuildNode>,
    root: usize,
    local_root_count: usize,
    node_placements: BuildBox<TermBuildNodePlacement>,
    direct_starts: BuildBox<PlannedDirectStart>,
    direct_words: usize,
    allocation_words: usize,
    cold_descriptors: usize,
    young_binary_words: usize,
}

/// Inert custody of one original source-free semantic build recipe.
///
/// Moving this payload does not qualify its local-root ordinals against any
/// heap. The destination must restore the ordinary thread-bound plan and
/// supply its complete qualified root inventory before normal preparation.
/// Retained backing, graph storage and their original allocators move intact.
#[doc(hidden)]
#[must_use = "a transferred term build recipe must restore or retire"]
pub struct PreparedTermBuildPlanTransfer {
    recipe: TermBuildPlanRecipe,
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<PreparedTermBuildPlanTransfer>();
};

/// Copy purpose of the same resolved recipe, separate from optional fit.
#[derive(Clone, Copy)]
enum TermBuildMessagePurpose {
    Ordinary,
    Incoming(Option<RegionSetIncomingMessageAllocation>),
}

impl TermBuildMessagePurpose {
    fn allocation(self) -> Option<RegionSetIncomingMessageAllocation> {
        match self {
            Self::Ordinary => None,
            Self::Incoming(allocation) => allocation,
        }
    }

    fn is_message(self) -> bool {
        matches!(self, Self::Incoming(_))
    }
}

/// Destination-resolved direct build consumed only by RegionSet installation.
#[doc(hidden)]
#[must_use = "a resolved term build must install or retire"]
pub struct PreparedTermBuild {
    recipe: PreparedTermBuildRecipe,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "the original graph carrier stays inline without an additional fallible allocation"
)]
enum PreparedTermBuildRecipe {
    Leaf(PreparedTermBuildLeaf),
    Graph(PreparedGraphTermBuild),
}

struct PreparedTermBuildLeaf {
    value: PreparedTermBuildLeafValue,
    allocation_words: usize,
    message_purpose: TermBuildMessagePurpose,
}

enum PreparedTermBuildLeafValue {
    Inline(ExecutionWord),
    Cold(TermBuildColdLeaf),
}

struct PreparedGraphTermBuild {
    cohort_outputs: Option<PreparedTermBuildCohortOutputScratch>,
    values: BuildBox<PreparedTermBuildValue>,
    nodes: BuildVec<TermBuildNode>,
    root: usize,
    node_placements: BuildBox<TermBuildNodePlacement>,
    direct_starts: BuildBox<PlannedDirectStart>,
    direct_words: usize,
    allocation_words: usize,
    cold_descriptors: usize,
    young_binary_words: usize,
    message_purpose: TermBuildMessagePurpose,
    active_writable_alias: Option<PreparedActiveWritableAlias>,
}

/// Inert custody of the exact destination-resolved recipe during whole-owner transfer.
/// This carrier exposes no roots or publication and must rejoin the original heap.
#[doc(hidden)]
#[must_use = "a prepared build must restore or retire"]
pub struct PreparedTermBuildTransfer {
    recipe: PreparedTermBuildRecipe,
}

impl PreparedTermBuildTransfer {
    /// Restore only after the enclosing receipt rejoins the exact original publication.
    #[doc(hidden)]
    pub fn restore(self) -> PreparedTermBuild {
        PreparedTermBuild {
            recipe: self.recipe,
            _thread_bound: PhantomData,
        }
    }
}

#[derive(Clone, Copy)]
struct PreparedActiveWritableAlias {
    direct_offset: usize,
    source_root_ordinal: usize,
    source_slot_index: usize,
    source_slot_generation: DescriptorSlotGeneration,
    source_epoch: u64,
    result_epoch: u64,
    result_bit_len: u64,
    kind: ObjectKind,
}

/// One destination-resolved enclosing build plus its exact activated literals.
///
/// The purpose type can only enter the fused module-literal RegionSet
/// transaction. Its builder roots name ordered literal roles, never complete
/// process-inventory ordinals or standalone execution words.
#[doc(hidden)]
#[must_use = "a prepared module-literal build must install or retire"]
pub struct PreparedModuleLiteralTermBuild {
    imported: PreparedImportedTermBuild,
}

impl PreparedModuleLiteralTermBuild {
    /// Whether retained source origins can name a literal area. This is a
    /// storage preadmission hint; import planning makes the actual admission.
    #[doc(hidden)]
    #[must_use]
    pub fn may_admit_literal_area_admissions(&self) -> bool {
        self.imported.may_admit_literal_area_admissions()
    }
}

/// One destination-resolved OwnedTerm cohort plus its enclosing build.
///
/// Imported roles remain private builder inputs. The purpose type can publish
/// only the enclosing selected result through one RegionSet replacement.
#[doc(hidden)]
#[must_use = "a prepared owned-term build must install or retire"]
pub struct PreparedOwnedTermTermBuild {
    imported: PreparedImportedTermBuild,
}

impl PreparedOwnedTermTermBuild {
    /// Whether retained source origins can name a literal area. This is a
    /// storage preadmission hint; import planning makes the actual admission.
    #[doc(hidden)]
    #[must_use]
    pub fn may_admit_literal_area_admissions(&self) -> bool {
        self.imported.may_admit_literal_area_admissions()
    }
}

/// One recoverable owned-role build preparation.
///
/// The destination transaction consumes `prepared`, which was derived from
/// immutable source clones. The exact caller-owned roles and semantic plan
/// remain alongside it until commit so a prepublication rejection can return
/// the original recipe without reconstructing any semantic input.
#[doc(hidden)]
#[must_use = "a recoverable prepared build must install, retry, or retire"]
pub struct RecoverablePreparedOwnedTermTermBuild {
    prepared: PreparedOwnedTermTermBuild,
    owned: Vec<OwnedTerm>,
    plan: PreparedTermBuildPlan,
}

enum PreparedImportedTermBuildRole {
    Inline(DetachedInlineTerm),
    SharedRoot { source: usize, root: usize },
}

enum PreparedImportedTermBuildSource {
    ModuleLiteral(PreparedSharedModuleLiteralImport),
    OwnedTerm(PreparedSharedOwnedTermImport),
}

struct PreparedImportedTermBuild {
    roles: Box<[PreparedImportedTermBuildRole]>,
    shared: Box<[PreparedImportedTermBuildSource]>,
    plan: PreparedTermBuild,
}

impl PreparedImportedTermBuild {
    fn may_admit_literal_area_admissions(&self) -> bool {
        self.shared.iter().any(|source| match source {
            PreparedImportedTermBuildSource::ModuleLiteral(import) => {
                import.may_admit_literal_area_admissions()
            }
            PreparedImportedTermBuildSource::OwnedTerm(import) => {
                import.may_admit_literal_area_admissions()
            }
        })
    }
}

/// Why activated literals and one enclosing semantic build could not prepare.
#[derive(Debug)]
#[doc(hidden)]
pub enum ModuleLiteralTermBuildPreparationRejection<ResolveError> {
    /// The purpose transaction supports at most the Attr and CInf roles.
    LiteralRoleArity {
        /// Maximum accepted literal roles.
        maximum: usize,
        /// Number supplied by the caller.
        observed: usize,
    },
    /// Exact literal VM, role, backing, or lineage qualification rejected.
    Literal(ModuleLiteralValueBatchPreparationRejection),
    /// The enclosing semantic plan could not resolve against its destination.
    Plan(TermBuildPlanPreparationRejection<ResolveError>),
}

/// Why owned roles and one enclosing semantic build could not prepare.
#[derive(Debug)]
#[doc(hidden)]
pub enum OwnedTermTermBuildPreparationRejection<ResolveError> {
    /// Owned-value atom, root, grouping, or storage preparation rejected.
    OwnedTerm(OwnedTermImportBatchPreparationRejection<ResolveError>),
    /// The enclosing semantic plan could not resolve against its destination.
    Plan(TermBuildPlanPreparationRejection<ResolveError>),
}

/// Source-conserving failure from one fused owned-role build preparation.
#[doc(hidden)]
pub struct RecoverableOwnedTermTermBuildPreparationFailure<ResolveError> {
    /// Exact caller-owned roles in original order.
    pub owned: Vec<OwnedTerm>,
    /// Exact unconsumed enclosing semantic plan.
    pub plan: PreparedTermBuildPlan,
    /// Typed preparation rejection.
    pub rejection: OwnedTermTermBuildPreparationRejection<ResolveError>,
}

impl<ResolveError: core::fmt::Debug> core::fmt::Debug
    for RecoverableOwnedTermTermBuildPreparationFailure<ResolveError>
{
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("RecoverableOwnedTermTermBuildPreparationFailure")
            .field("owned_count", &self.owned.len())
            .field("rejection", &self.rejection)
            .finish_non_exhaustive()
    }
}

/// Nonescaping construction surface for one direct RegionSet transaction.
///
/// Existing values are admitted against the exact destination owner before
/// they may become children. New cons and tuple nodes are topological and may
/// therefore point to any earlier built value. The builder publishes no word;
/// its sole selected root is installed only after the complete caller root
/// inventory and replacement candidate have both validated.
#[doc(hidden)]
pub struct TermBuilder<'build> {
    state: TermBuilderState<'build>,
}

enum TermBuilderState<'build> {
    Empty {
        allocator: OriginAllocator,
        local_root_count: usize,
    },
    Leaf {
        plan: TermBuildLeafPlan,
        selected: bool,
    },
    Graph(GraphTermBuilder<'build>),
}

struct GraphTermBuilder<'build> {
    cohort_outputs: Option<PreparedTermBuildCohortOutputs>,
    local_root_count: usize,
    values: BuildVec<TermBuildValue>,
    nodes: BuildVec<TermBuildNode>,
    map_census: Option<ControlBox<term_build::TermBuildMapCensusScratch, OriginAllocator>>,
    root: Option<usize>,
    _brand: PhantomData<fn(&'build mut ()) -> &'build mut ()>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Exact work envelope for canonical map staging.
///
/// The caller owns the scheduler-facing policy. Pair admission, stable merge
/// ordering, duplicate collapse, exact key hashing and route preparation share
/// this finite envelope before a map node can enter the build plan. Hash and
/// route events use only the allowance left after conservative admission of
/// source and comparison work. `usize::MAX` retains the unbounded convention.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct CanonicalMapBuildBudget {
    maximum_pairs: usize,
    maximum_comparisons: usize,
    maximum_semantic_work: usize,
    semantic_workspace_bytes: usize,
}

/// Typed prepublication rejection from one direct destination build.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetTermBuildRejection {
    /// The destination process heap retains an encode read claim.
    EncodeFenced,
    /// The scheduler lease belongs to another term domain.
    TermDomain(TermDomainClockRejection),
    /// One complete-inventory root did not belong to the destination owner.
    Root {
        /// Root ordinal in caller order.
        index: usize,
        /// Exact owner or word rejection.
        rejection: RegionRootValidationRejection,
    },
    /// One proposed existing child was not a BEAM value in this owner.
    ExistingValue(RegionSetTermRefRejection),
    /// One supplied atom index did not match its canonical registry identity.
    AtomIdentity,
    /// A VM-local reference belonged to another VM identity domain.
    RefIdentity,
    /// A VM-local port belonged to another VM identity domain.
    PortIdentity,
    /// A VM-local PID belonged to another VM identity domain.
    PidIdentity,
    /// A built handle did not belong to the current lexical builder.
    InvalidBuiltTerm,
    /// A shallow tuple-update source did not have the declared exact arity.
    TupleUpdateSource {
        /// Arity encoded by the validated instruction.
        expected: usize,
        /// Observed tuple arity, or `None` when the source was not a tuple.
        observed: Option<usize>,
    },
    /// Atom keys for one flat map were not in strict canonical order.
    FlatMapKeyOrder,
    /// No result root was selected, or a result was selected more than once.
    ResultSelection,
    /// At least one constructed node was not reachable from the selected root.
    UnreachableNode,
    /// Checked storage or word accounting exceeded the representation bound.
    Capacity,
    /// Fallible planning or replacement storage could not be reserved.
    Allocation,
    /// The uniquely owned destination violated its storage invariant.
    OwnerStorageInvariant,
}

/// Why one purpose-bound persistent-map pair transaction rejected.
#[derive(Debug)]
#[doc(hidden)]
pub enum RegionSetPersistentMapPairRejection<ResolveError> {
    TermDomain(TermDomainClockRejection),
    Root {
        index: usize,
        rejection: RegionRootValidationRejection,
    },
    MapRoot,
    AtomResolution(ResolveError),
    AtomIdentity,
    Allocation,
    Capacity,
    InvalidSource,
    OwnerStorageInvariant,
}

/// Typed precommit failure for one purpose-bound map-pair transaction.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetPersistentMapPairFailure<ResolveError> {
    pub rejection: RegionSetPersistentMapPairRejection<ResolveError>,
    pub retirement_incident: bool,
}

/// Direction through the immutable Store order used by one map snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetPersistentMapSnapshotDirection {
    Forward,
    Reverse,
}

/// Exact list element constructed by one map snapshot transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetPersistentMapSnapshotRole {
    Association,
    Key,
    Value,
}

/// Writer policy for one active-writable bitstring append.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetWritableAppendMode {
    /// Reuse only the exact current active writer; otherwise copy with the
    /// ordinary writable growth floor.
    Checked,
    /// Reuse the exact current active writer, while stale or pinned writable
    /// sources copy with OTP's private-append capacity law.
    Private,
}

/// Why one active-writable append could not publish.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetWritableAppendRejection {
    /// The original process heap retains an active encode read claim.
    EncodeFenced,
    /// The source ordinal lies outside the complete root inventory.
    SourceOrdinal,
    /// The source is not a binary or bitstring value.
    NotBitstring,
    /// The construction-wide bit limit or writer epoch would overflow.
    SystemLimit,
    /// The source owner or destination replacement rejected the transaction.
    Build(RegionSetTermBuildRejection),
}

/// Why one unpublished active-writable suffix could not be finalized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetWritableTailFinishRejection {
    /// The original process heap retains an active encode read claim.
    EncodeFenced,
    /// The supplied word is not the exact current active-writer window.
    InvalidWriter,
    /// The suffix does not end at the writer's committed logical extent.
    TailExtent,
    /// The resident descriptor or its sole mutable owner is incoherent.
    OwnerStorageInvariant,
}

/// Source-conserving failure from one writable append transaction.
#[doc(hidden)]
pub struct RegionSetWritableAppendFailure {
    /// Exact complete root inventory in caller order.
    pub existing_roots: Box<[ExecutionWord]>,
    /// Exact unconsumed append payload.
    pub tail: OwnedBitstringBytes,
    /// Typed prepublication rejection.
    pub rejection: RegionSetWritableAppendRejection,
}

impl core::fmt::Debug for RegionSetWritableAppendFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("RegionSetWritableAppendFailure")
            .field("root_count", &self.existing_roots.len())
            .field("tail_bits", &self.tail.bit_len)
            .field("rejection", &self.rejection)
            .finish_non_exhaustive()
    }
}

/// Successful purpose-bound writable append publication.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetWritableAppendCommit {
    /// Rewritten complete roots after relocation. Checked zero, fitting
    /// current-writer, and fitting seeded-copy appends leave this absent.
    pub rewritten_existing_roots: Option<Box<[ExecutionWord]>>,
    /// Exact current active-writer result.
    pub exported_root: ExecutionWord,
    /// Accumulated source bits copied into a fresh or grown allocation.
    pub copied_bits: u64,
    /// Replacement young-generation binary payload words.
    pub replacement_young_binary_words: usize,
    /// Replacement old-generation binary payload words.
    pub replacement_old_binary_words: usize,
    /// A contained old owner panicked after publication.
    pub retirement_incident: bool,
    /// Newly constructed BEAM heap words accounted under OTP call_memory.
    pub allocation_words: usize,
}

/// Ordered completed roots with an inline singleton and preadmitted wider storage.
/// Cohort presence remains separate from its length or heap stock.
#[doc(hidden)]
pub type RegionSetTermBuildOutputs = smallvec::SmallVec<[ExecutionWord; 1]>;

/// Successful atomic destination build.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetTermBuildCommit {
    /// Ordered transaction outputs, present only for a cohort plan.
    #[doc(hidden)]
    pub cohort_outputs: Option<RegionSetTermBuildOutputs>,
    /// Rewritten complete preexisting roots when the owner was replaced.
    pub rewritten_existing_roots: Option<Box<[ExecutionWord]>>,
    /// Exact destination-owned result root.
    pub exported_root: ExecutionWord,
    /// Number of direct objects constructed by this transaction.
    pub constructed_objects: usize,
    /// Number of direct words constructed by this transaction.
    pub constructed_words: usize,
    /// Newly constructed tuple/cons, identity and boxed-integer BEAM words.
    pub allocation_words: usize,
    /// The part of `allocation_words` that arrived as an attached message
    /// fragment rather than on the receiver heap (OTP's `mbuf_sz` share).
    pub fragment_words: usize,
    /// Exact source allocations retained as this incoming message's attached
    /// fragment. Present only when the commit selected Fragment placement.
    pub fragment_span: Option<RegionSetLiteralAreaFragmentSpan>,
    /// Replacement young-generation binary payload words.
    pub replacement_young_binary_words: usize,
    /// Replacement old-generation binary payload words.
    pub replacement_old_binary_words: usize,
    /// A contained old owner panicked while retiring after publication.
    pub retirement_incident: bool,
}

/// Successful fused import of activated-literal or OwnedTerm roles and the
/// enclosing term build.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetImportedTermBuildCommit {
    /// Ordered transaction outputs, present only for a cohort plan.
    pub cohort_outputs: Option<RegionSetTermBuildOutputs>,
    /// Rewritten complete preexisting roots after the sole owner replacement.
    pub rewritten_existing_roots: Box<[ExecutionWord]>,
    /// Exact destination-owned enclosing result root.
    pub exported_root: ExecutionWord,
    /// Exact semantic extent retained as the incoming attached fragment.
    pub fragment_words: usize,
    /// Source-qualified fragment allocations retained beside the message.
    pub fragment_span: Option<RegionSetLiteralAreaFragmentSpan>,
    /// Imported role graph and binary virtual-heap observation.
    pub report: RegionSetFragmentInstallReport,
    /// Literal sources admitted by this fused import, retained through the
    /// actual mailbox or process-birth publication boundary.
    pub literal_area_admissions: Vec<ResidentLiteralAreaAdmission>,
    /// Number of direct objects constructed around the imported roles.
    pub constructed_objects: usize,
    /// Number of direct words constructed around the imported roles.
    pub constructed_words: usize,
    /// Newly constructed tuple/cons, identity and boxed-integer BEAM words.
    pub allocation_words: usize,
    /// A contained old or imported-source owner panicked after publication.
    pub retirement_incident: bool,
}

/// Why one lexical borrowed RegionSet term could not be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetTermRefRejection {
    /// The scheduler lease belongs to another term domain.
    TermDomain(TermDomainClockRejection),
    /// The word is not a valid root of this exact owner generation.
    Root(RegionRootValidationRejection),
    /// The interpreter-private non-value sentinel is not a BEAM term.
    NonValue,
}

/// Why a validated lexical term could not project one of its children.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetTermProjectionRejection {
    /// The immutable owner storage failed its checked projection contract.
    OwnerStorageMalformed,
    /// Capped semantic traversal scratch could not be reserved.
    Allocation,
    /// A tuple element ordinal lies outside the declared arity.
    TupleIndexOutOfBounds {
        /// Requested zero-based element ordinal.
        index: usize,
        /// Declared tuple arity.
        arity: usize,
    },
    /// The visitor requested children that the current value does not own.
    TraversalControlMismatch,
}

/// Why one selected resident fun environment child could not be projected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetFunEnvironmentProjectionRejection {
    /// The immutable owner storage failed its checked projection contract.
    OwnerStorageMalformed,
    /// A selected environment ordinal lies outside the captured environment.
    IndexOutOfBounds {
        /// Requested zero-based captured-value ordinal.
        index: usize,
        /// Number of captured values in the fun environment.
        environment_len: usize,
    },
}

/// Exact record identity admitted by one selected field projection.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetNativeRecordFieldIdentity {
    /// Accept any native record.
    Any,
    /// Match one local record name without an export check.
    Local(AtomIndex),
    /// Match one exported record by defining module and name.
    External {
        /// Defining module.
        module: AtomIndex,
        /// Record name.
        name: AtomIndex,
    },
}

/// Result of one atomic selected native-record field projection.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetNativeRecordFieldProjection {
    /// The identity and field matched and the unpublished output was filled.
    Matched,
    /// The source is not the requested record identity.
    BadRecord,
    /// The record matched but does not declare the requested field.
    Missing {
        /// Actual defining module retained for the `badfield` reason.
        module: AtomIndex,
        /// Actual record name retained for the `badfield` reason.
        name: AtomIndex,
    },
}

/// Reusable host-only scratch for one operand-local semantic operation.
///
/// One executable scheduler task materializes this workspace lazily. The
/// scheduler retains the instruction's typed holder coordinates and resolves
/// both roots again under the current process term scope on every bounded
/// continuation. The workspace therefore stores only owner-relative semantic
/// coordinates protected by a weak publication receipt. It never retains an
/// execution word, term owner, Fragment, Store, or activated module owner.
///
/// A lexical read never allocates. When one unchanged task needs more
/// high-water storage it returns exact required totals, closes the read, and
/// lets the scheduler reserve source-free scratch before a fresh RunLease.
/// Every comparison step is reduction-bounded. A changed
/// RegionSet publication or activated qualification discards the derived
/// coordinates and restarts from the original holder coordinates at the same
/// instruction pointer.
#[doc(hidden)]
#[must_use = "a resumable session must resume, transfer, or retire"]
pub struct PreparedLexicalSemanticWorkspaceIn<C: PinCustody> {
    instruction_barrier: Option<(usize, PreparedLexicalSemanticPurpose)>,
    operand_sequence: Option<PreparedLexicalSemanticOperandSequence>,
    operation: Option<PreparedLexicalSemanticOperation>,
    map_membership: Option<PreparedLexicalSemanticMapMembership>,
    pair_tasks: Vec<PreparedLexicalSemanticPairTask>,
    pair_seen: HashMap<
        (
            PreparedLexicalSemanticObjectLocus,
            PreparedLexicalSemanticObjectLocus,
            PreparedLexicalSemanticRelation,
        ),
        PreparedLexicalSemanticPairVisit,
    >,
    hash_tasks:
        Vec<OtpHashTask<PreparedLexicalSemanticObjectLocus, PreparedLexicalSemanticValueLocus>>,
    hash_seen: HashMap<PreparedLexicalSemanticObjectLocus, OtpHashVisit>,
    hash_stream: OtpHashStream,
    hash_entry_admission: Option<PreparedLexicalHashEntryAdmission>,
    scalar_cursor: Option<PreparedLexicalSemanticScalarCursor>,
    pending_pair_capacity: Option<(usize, usize)>,
    pending_hash_capacity: Option<(usize, usize)>,
    get_map_elements: Option<PreparedGetMapElementsSelection<C>>,
}

#[doc(hidden)]
pub type PreparedLexicalSemanticWorkspace = PreparedLexicalSemanticWorkspaceIn<Seated>;

/// Allocation-only scratch for complete interpreter custody conversion.
/// This buffer grants no projection, publication or owner identity authority.
#[doc(hidden)]
#[must_use = "prepared custody storage must convert its unchanged source or retire"]
pub struct PreparedLexicalSemanticWorkspaceStorage<D: PinCustody>(
    Vec<PreparedGetMapElementsValue<D>>,
);

#[doc(hidden)]
pub type PreparedLexicalSemanticWorkspaceOwnerTransferStorage =
    PreparedLexicalSemanticWorkspaceStorage<Detached>;
#[doc(hidden)]
pub type PreparedLexicalSemanticWorkspaceOwnerRestoreStorage =
    PreparedLexicalSemanticWorkspaceStorage<Seated>;

/// Allocation-only scratch for complete interpreter custody conversion.
/// This buffer grants no projection, publication or owner identity authority.
#[doc(hidden)]
#[must_use = "prepared custody storage must convert its unchanged source or retire"]
pub struct PreparedMapUpdateCandidateSemanticWorkspaceStorage<D: PinCustody> {
    semantic: PreparedLexicalSemanticWorkspaceStorage<D>,
    schedule_semantics: Vec<PreparedLexicalSemanticWorkspaceStorage<D>>,
    map_schedules: Vec<PreparedMapUpdateResidentMapScheduleIn<D>>,
}

#[doc(hidden)]
pub type PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage =
    PreparedMapUpdateCandidateSemanticWorkspaceStorage<Detached>;
#[doc(hidden)]
pub type PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage =
    PreparedMapUpdateCandidateSemanticWorkspaceStorage<Seated>;

/// Inert custody of exact lexical semantic progress and selected value pins.
/// Moving this carrier grants no root projection or destination authority.
/// Rejoining checks the original owner publication before recovering pins.
#[doc(hidden)]
pub type PreparedLexicalSemanticWorkspaceTransfer = PreparedLexicalSemanticWorkspaceIn<Detached>;

/// Why exact semantic custody could not be prepared or restored.
#[doc(hidden)]
#[derive(Debug)]
pub enum RegionSetSemanticWorkspaceTransferRejection {
    /// Selection storage could not be admitted before consuming its source.
    Allocation,
    /// The supplied lease does not name the original term domain.
    TermDomain(TermDomainClockRejection),
    /// The selected owner publication no longer matches.
    Root(RegionRootValidationRejection),
    /// A selected pin no longer matches its original owner publication.
    Pin(RegionSetPinnedTermTransferRejection),
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<PreparedLexicalSemanticWorkspaceTransfer>();
};

enum PreparedGetMapElementsValue<C: PinCustody> {
    Resident(C::Pin),
    Imported(PersistentMapPairRoot),
}

type PreparedGetMapElementsValueSelection = PreparedGetMapElementsValue<Seated>;

struct PreparedGetMapElementsSelection<C: PinCustody> {
    expected: usize,
    identity: Option<RegionRootScanIdentity>,
    qualification: Option<Arc<ModuleLiteralSourceQualification>>,
    matches: Option<PreparedGetMapElementsMatchedValue>,
    values: Vec<PreparedGetMapElementsValue<C>>,
}

type PreparedGetMapElementsSelectionState = PreparedGetMapElementsSelection<Seated>;

#[derive(Clone, Copy)]
struct PreparedGetMapElementsMatchedValue {
    map: PreparedLexicalSemanticObjectLocus,
    pair: usize,
    pair_count: usize,
}

/// Opaque ordered values selected by one complete GetMapElements read.
///
/// Resident roles retain publication-stamped pins. Persistent map and
/// activated roles retain only private import owners. Neither role exposes a
/// word, Store, Fragment, semantic object, or activated coordinate.
#[doc(hidden)]
#[must_use = "a selected value cohort must install, transfer, or retire"]
pub struct PreparedGetMapElementsSelectionBatchIn<C: PinCustody> {
    identity: RegionRootScanIdentity,
    qualification: Arc<ModuleLiteralSourceQualification>,
    values: Vec<PreparedGetMapElementsValue<C>>,
}

#[doc(hidden)]
pub type PreparedGetMapElementsSelectionBatch = PreparedGetMapElementsSelectionBatchIn<Seated>;

/// Inert custody of a completed selected-value cohort and its exact receipts.
/// It grants no root projection or installation authority.
#[doc(hidden)]
pub type PreparedGetMapElementsSelectionBatchTransfer =
    PreparedGetMapElementsSelectionBatchIn<Detached>;

/// Empty selection conversion buffers. This grants no pin or root authority.
#[doc(hidden)]
pub struct PreparedGetMapElementsSelectionBatchStorage<D: PinCustody>(
    Vec<PreparedGetMapElementsValue<D>>,
);

#[doc(hidden)]
pub type PreparedGetMapElementsSelectionBatchOwnerTransferStorage =
    PreparedGetMapElementsSelectionBatchStorage<Detached>;
#[doc(hidden)]
pub type PreparedGetMapElementsSelectionBatchOwnerRestoreStorage =
    PreparedGetMapElementsSelectionBatchStorage<Seated>;

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<PreparedGetMapElementsSelectionBatchTransfer>();
};

struct PreparedRoutedMapLookup {
    generation: u64,
    map_role: usize,
    key: PreparedMapUpdateSemanticReceiptSource,
    purpose: PreparedLexicalSemanticPurpose,
    qualification: Arc<ModuleLiteralSourceQualification>,
    source: PreparedRoutedMapLookupSource,
    stage: PreparedRoutedMapLookupStage,
    candidate_role: Option<usize>,
}

enum PreparedRoutedMapLookupSource {
    Direct {
        pair_count: usize,
        candidates: Option<PreparedDirectHamtPointCandidates>,
        root_prefix: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedRoutedMapLookupStage {
    Hash,
    RetireRoots { hash: u64, candidate: usize },
    Collision { hash: u64, candidate: usize },
    Matched { hash: u64, candidate: usize },
}

/// Physical source family selected for one resident map update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedMapUpdateSourceKind {
    NonMap,
    Flat,
    DirectHamt,
}

/// Source-free view of one direct Hamt route retained across scheduler yields.
/// Every call that consumes it reopens the current root and rederives the
/// route, so collection may relocate all private allocations in between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PreparedDirectHamtPointCandidates {
    update_generation: u64,
    source_role: usize,
    hash: u64,
    pair_count: usize,
    candidate_count: usize,
    route_depth: usize,
    terminal: PreparedDirectHamtPointTerminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedDirectHamtPointTerminal {
    EmptySlot,
    Leaf,
    Collision,
}

impl PreparedDirectHamtPointCandidates {
    #[must_use]
    pub const fn update_generation(self) -> u64 {
        self.update_generation
    }

    #[must_use]
    pub const fn source_role(self) -> usize {
        self.source_role
    }

    #[must_use]
    pub const fn hash(self) -> u64 {
        self.hash
    }

    #[must_use]
    pub const fn pair_count(self) -> usize {
        self.pair_count
    }

    #[must_use]
    pub const fn candidate_count(self) -> usize {
        self.candidate_count
    }

    #[must_use]
    pub const fn route_depth(self) -> usize {
        self.route_depth
    }

    #[must_use]
    pub const fn terminal(self) -> PreparedDirectHamtPointTerminal {
        self.terminal
    }
}

/// Source-free shape for adding a key to one direct Hamt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedDirectHamtInsertRoute {
    EmptySlot,
    SplitLeaf {
        existing_hash: u64,
    },
    LeafCollision {
        existing_hash: u64,
        insertion: usize,
    },
    Collision {
        insertion: usize,
    },
}

/// Source-free logical route for one postvalidation point mutation.
///
/// Replace and remove pair ordinals come from canonical semantic membership.
/// Flat insertion and promotion positions follow the source's physical loader
/// order, as do promotion hashes and source-pair ordinals. The stopped writer
/// translates only membership-selected pairs before indexing physical Flat
/// storage. Other candidate ordinals are qualified by the route counts and
/// depths retained beside the receipt. The stopped installer rebuilds those
/// routes from the current inventoried map and creates every physical path
/// copy before publishing one owner swap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedMapUpdatePointRoute {
    /// Replace the pair selected by canonical semantic map membership.
    FlatReplace {
        pair: usize,
        pair_count: usize,
    },
    /// Insert at one candidate position in the physical Flat loader order.
    FlatInsert {
        insertion: usize,
        pair_count: usize,
    },
    /// Promote using the physical Flat insertion position and pair order.
    FlatPromote {
        insertion: usize,
        pair_count: usize,
    },
    /// Remove the pair selected by canonical semantic map membership.
    FlatRemove {
        pair: usize,
        pair_count: usize,
    },
    DirectHamtReplace {
        candidate: usize,
        pair_count: usize,
    },
    DirectHamtInsert {
        pair_count: usize,
        route: PreparedDirectHamtInsertRoute,
    },
    DirectHamtRemove {
        candidate: usize,
        pair_count: usize,
    },
    /// An absent key returns the unchanged source map.
    RemoveMissing,
}

/// Move-only exact hashes for the resident keys in one Flat-to-HAMT point.
///
/// The holder computes one hash per bounded source pair in physical Flat
/// order and transfers the complete vector only while the stopped point
/// transaction is in flight.
/// Allocation rejection returns this value unchanged for exact retry.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
#[must_use = "a Flat promotion must install or return to its holder"]
pub struct PreparedMapUpdateFlatPromotion {
    hashes: Vec<u64>,
    exact_order: Vec<usize>,
}

/// Logical current-result witness for one selected map-update point.
///
/// This value contains no execution word, descriptor reference, Store,
/// origin token, query route, or prepared HAMT topology. It may cross a
/// scheduler yield because the complete stopped installer rederives every
/// physical authority from the inventoried root ordinals.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
#[must_use = "a prepared map-update point must install or retire"]
pub struct PreparedMapUpdatePointReceipt {
    update_generation: u64,
    current_map_role: usize,
    key_role: usize,
    value_role: usize,
    hash: MapKeyHash64,
    route: PreparedMapUpdatePointRoute,
    base_candidate_count: usize,
    base_depth: usize,
    flat_promotion: Option<PreparedMapUpdateFlatPromotion>,
}

/// Why one stopped map-update point could not publish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetMapUpdatePointRejection {
    /// The destination process heap retains an encode read claim.
    EncodeFenced,
    Allocation,
    CounterOverflow,
    TermDomain,
    RootOrdinal,
    SourceChanged,
    RouteChanged,
    InvalidPoint,
    OwnerStorage,
}

/// Exact failure payload for one unpublished point transaction.
#[doc(hidden)]
pub struct RegionSetMapUpdatePointFailure {
    pub receipt: PreparedMapUpdatePointReceipt,
    pub existing_roots: Box<[ExecutionWord]>,
    pub rejection: RegionSetMapUpdatePointRejection,
}

/// One allocation-complete point result retained only by its holder.
///
/// The enum makes the postcommit root and binary-accounting shape impossible
/// to mix. A stopped caller can therefore publish every returned field without
/// another fallible validation after the owner swap.
#[doc(hidden)]
pub enum RegionSetMapUpdatePointCommit {
    NoOp {
        rewritten_existing_roots: Box<[ExecutionWord]>,
        result_root_ordinal: usize,
    },
    Changed {
        rewritten_existing_roots: Box<[ExecutionWord]>,
        result_root_ordinal: usize,
        replacement_young_binary_words: usize,
        replacement_old_binary_words: usize,
        retirement_incident: bool,
        allocation_words: usize,
    },
}

/// Opaque retained authority for one current map-update collision candidate.
///
/// The scheduler may retain logical progress across collection. Each use
/// requalifies the original source role and publication before projecting a
/// route or field. The workspace clears before terminal retirement.
#[doc(hidden)]
#[must_use = "a resumable session must resume, transfer, or retire"]
pub struct PreparedMapUpdateCandidateSemanticWorkspaceIn<C: PinCustody> {
    flat_merge: Option<ControlBox<FlatMergeProgress, OriginAllocator>>,
    receipt_update_generation: Option<u64>,
    routed_lookup: Option<PreparedRoutedMapLookup>,
    receipt_source: Option<PreparedMapUpdateSemanticReceiptSource>,
    receipt_pair: Option<(
        PreparedMapUpdateSemanticReceiptSource,
        PreparedMapUpdateSemanticReceiptSource,
    )>,
    pending_resident_root: Option<PreparedMapUpdateResidentSemanticRootNeed>,
    pending_resident_role: Option<usize>,
    pending_resident_root_after_pair: Option<PreparedMapUpdateResidentSemanticRootNeed>,
    pending_resident_role_after_pair: Option<usize>,
    resident_publication: Option<RegionRootScanIdentity>,
    resident_identities: HashMap<LiveSemanticObject, usize>,
    resident_roles: Vec<usize>,
    pending_resident_identity_capacity: bool,
    flat_snapshot_entry: Option<PreparedMapUpdateFlatSnapshotEntry>,
    pending_direct_hamt_snapshot: Option<PreparedMapUpdateDirectHamtSnapshotRequest>,
    map_schedules: Vec<PreparedMapUpdateResidentMapScheduleIn<C>>,
    map_schedule_indices: HashMap<usize, usize>,
    semantic: PreparedLexicalSemanticWorkspaceIn<C>,
}

#[doc(hidden)]
pub type PreparedMapUpdateCandidateSemanticWorkspace =
    PreparedMapUpdateCandidateSemanticWorkspaceIn<Seated>;

/// Inert custody of the unchanged candidate routes and semantic work.
/// All resident role ordinals and weak publication receipts remain exact.
#[doc(hidden)]
pub type PreparedMapUpdateCandidateSemanticWorkspaceTransfer =
    PreparedMapUpdateCandidateSemanticWorkspaceIn<Detached>;

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<PreparedMapUpdateCandidateSemanticWorkspaceTransfer>();
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedMapUpdateSemanticReceiptSource {
    ResidentRole(usize),
    ActivatedOrdinal(usize),
}

/// Progress from one exact candidate-key comparison.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum PreparedMapUpdateCandidateSemanticProgress {
    Pending {
        work_charged: usize,
    },
    NeedPairCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    NeedHashCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    NeedResidentSemanticRoot {
        work_charged: usize,
        need: PreparedMapUpdateResidentSemanticRootNeed,
    },
    NeedResidentSemanticRootPair {
        work_charged: usize,
        needs: [PreparedMapUpdateResidentSemanticRootNeed; 2],
    },
    NeedResidentIdentityCapacity {
        work_charged: usize,
    },
    NeedMapScheduleCapacity {
        work_charged: usize,
    },
    RetireDuplicateResidentRoot {
        work_charged: usize,
        duplicate_role: usize,
        canonical_role: usize,
    },
    Ready {
        work_charged: usize,
        equal: bool,
    },
    ReadyHash {
        work_charged: usize,
        hash: u64,
    },
    ReadyMembership {
        work_charged: usize,
        selected: Option<usize>,
    },
    /// Complete an outer hash-routed query without exposing a collision ordinal.
    ReadyRoutedMembership {
        work_charged: usize,
        found: bool,
    },
    ReadyOrder {
        work_charged: usize,
        order: core::cmp::Ordering,
    },
}

/// One bounded semantic advance with resident descendant roots appended and
/// bound inside the same term loan.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct PreparedMapUpdateCandidateSemanticRootBankStep {
    /// Progress after any exact resident-root needs were fulfilled.
    pub progress: PreparedMapUpdateCandidateSemanticProgress,
    /// Private work receipt for semantic traversal and root resolution.
    pub work: usize,
}

/// Failure while advancing a semantic pair with its resident root bank.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedMapUpdateCandidateSemanticRootBankFailure {
    /// The semantic workspace rejected the candidate after charging work.
    Candidate(PreparedMapUpdateCandidateSemanticFailure),
    /// The root bank could not admit or publish the requested child roots.
    Plan(PreparedMapUpdateSemanticPlanRejection),
    /// The semantic workspace or source-role admission rejected a root need.
    RootAdmission(PreparedMapUpdateSemanticPlanRejection),
    /// An exact child root could not be projected from owner storage.
    RootFulfillment(PreparedMapUpdateSemanticPlanRejection),
}

/// Ordering requested by one process-resident map snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedResidentMapSnapshotOrder {
    /// Preserve the map's physical representation order.
    Representation,
    /// Produce the stable exact BEAM key order used by deterministic encoders.
    ExactKey,
}

/// Physical-route projection under one checked resident map loan.
#[doc(hidden)]
pub enum PreparedResidentMapIterationSelection {
    /// A valid Flat map has no stored HAMT routes.
    Flat,
    /// The packed child rank lies outside the map's actual physical node.
    InvalidPath,
    /// One terminal of the actual Direct or Area HAMT.
    Run(PreparedResidentMapIterationRun),
}

/// Source-free terminal run selected from a retained resident map root.
///
/// This retains only source-free selected ordinals. The caller retains the
/// original map root; each selected entry requalifies it before projection.
#[doc(hidden)]
pub struct PreparedResidentMapIterationRun {
    pair_count: usize,
    checkpoint: DirectHamtLeafCheckpoint,
    entry_count: usize,
    member: usize,
    next_path: Option<[u64; 2]>,
}

impl PreparedResidentMapIterationRun {
    pub const fn entry_count(&self) -> usize {
        self.entry_count
    }
    pub const fn member(&self) -> usize {
        self.member
    }
    pub const fn next_path(&self) -> Option<[u64; 2]> {
        self.next_path
    }
}

/// Source-free entry for one resident map snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PreparedResidentMapSnapshotEntry {
    key_role: Option<usize>,
    value_role: Option<usize>,
}

/// Source-free scalar prefix selected from one representation snapshot.
/// The stopped owner requalifies its original map before writing any cons.
#[doc(hidden)]
pub struct PreparedResidentScalarSnapshotBatch {
    source_role: usize,
    position: usize,
    pair_count: usize,
    cursor: DirectHamtPairCursor,
    role: RegionSetPersistentMapSnapshotRole,
    publication: RegionRootScanIdentity,
    limit: usize,
}

/// One scalar prefix committed under the complete process inventory.
#[doc(hidden)]
pub struct RegionSetScalarSnapshotBatchCommit {
    pub commit: RegionSetTermBuildCommit,
    pub associations: usize,
    pub has_more: bool,
    pub batch: PreparedResidentScalarSnapshotBatch,
}

/// Bounded progress while preparing one resident map snapshot entry.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum PreparedResidentMapSnapshotProgress {
    Pending {
        work_charged: usize,
    },
    NeedPairCapacity {
        work_charged: usize,
        required_tasks: usize,
        required_seen: usize,
    },
    NeedResidentSemanticRoot {
        work_charged: usize,
        need: PreparedMapUpdateResidentSemanticRootNeed,
    },
    NeedResidentIdentityCapacity {
        work_charged: usize,
    },
    NeedScheduleCapacity {
        work_charged: usize,
    },
    RetireDuplicateResidentRoot {
        work_charged: usize,
        duplicate_role: usize,
        canonical_role: usize,
    },
    Ready {
        work_charged: usize,
        entry: PreparedResidentMapSnapshotEntry,
        has_more: bool,
    },
    End {
        work_charged: usize,
    },
}

/// Owner-free logical receipt for one resident semantic child.
///
/// The receipt contains no execution word, descriptor reference, origin
/// token, Store owner, or RegionSet owner. Fulfillment revalidates the
/// inventoried source root before publishing the child into its placeholder.
#[derive(Clone)]
#[doc(hidden)]
pub struct PreparedMapUpdateResidentSemanticRootNeed {
    update_generation: u64,
    source_role: usize,
    locus: PreparedMapUpdateResidentSemanticRootLocus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedMapUpdateResidentSemanticTaskSide {
    PairLeft,
    PairRight,
    HashValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedMapUpdateSemanticTaskTarget {
    Main,
    DirectHamtOrder(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PreparedMapUpdateMapEntrySide {
    Key,
    Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreparedMapUpdateFlatSnapshotEntry {
    parent_role: usize,
    pair: usize,
    pair_count: usize,
    order: PreparedResidentMapSnapshotOrder,
    key_role: Option<usize>,
    value_role: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreparedMapUpdateDirectHamtSnapshotEntry {
    checkpoint: DirectHamtLeafCheckpoint,
    key_role: Option<usize>,
    value_role: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreparedMapUpdateDirectHamtSnapshotRequest {
    parent_role: usize,
    pair_count: usize,
    position: usize,
    order: PreparedResidentMapSnapshotOrder,
    direction: RegionSetPersistentMapSnapshotDirection,
}

// The role root and the enclosing publication receipt qualify both facets.
// Cursors and entries retain logical ordinals, never resident coordinates.
struct PreparedMapUpdateResidentMapScheduleIn<C: PinCustody> {
    parent_role: usize,
    selected: Option<PreparedMapUpdateDirectHamtSelectedEntry>,
    physical: Option<PreparedMapUpdateDirectHamtSnapshot>,
    canonical: Option<PreparedMapUpdateDirectHamtSnapshot>,
    order_semantic: PreparedLexicalSemanticWorkspaceIn<C>,
}

type PreparedMapUpdateResidentMapSchedule = PreparedMapUpdateResidentMapScheduleIn<Seated>;

struct PreparedMapUpdateDirectHamtSelectedEntry {
    pair_count: usize,
    entry: PreparedMapUpdateDirectHamtSnapshotEntry,
}

struct PreparedMapUpdateDirectHamtSnapshot {
    parent_role: usize,
    pair_count: usize,
    order: PreparedResidentMapSnapshotOrder,
    direction: RegionSetPersistentMapSnapshotDirection,
    cursor: DirectHamtPairCursor,
    discovered: usize,
    entries: Vec<PreparedMapUpdateDirectHamtSnapshotEntry>,
    permutation: Vec<usize>,
    representation_position: Option<usize>,
    representation_entry: Option<PreparedMapUpdateDirectHamtSnapshotEntry>,
    phase: ResidentMapSchedulePhase,
}

enum ResidentMapSchedulePhase {
    Discover,
    Sort(ResidentMapHeapSort),
    Ready,
}

#[derive(Clone, Copy)]
enum ResidentMapSchedulePhaseTag {
    Discover,
    Sort,
    Ready,
}

struct ResidentMapHeapSort {
    phase: ResidentMapHeapSortPhase,
    next_parent: usize,
    end: usize,
    sift: Option<ResidentMapHeapSift>,
    compare: Option<ResidentMapHeapCompare>,
}

#[derive(Clone, Copy)]
struct ResidentMapHeapSift {
    root: usize,
    end: usize,
    selected_child: Option<usize>,
}

#[derive(Clone, Copy)]
enum ResidentMapHeapSortPhase {
    Build,
    Extract,
}

#[derive(Clone, Copy)]
enum ResidentMapHeapCompare {
    ChooseChild {
        left: usize,
        right: usize,
        root: usize,
        end: usize,
    },
    CompareParent {
        child: usize,
        root: usize,
        end: usize,
    },
}

#[derive(Clone)]
enum PreparedMapUpdateResidentSemanticRootLocus {
    DirectHamtCandidate {
        receipt: PreparedDirectHamtPointCandidates,
        candidate: usize,
    },
    ObjectField {
        parent_role: usize,
        field: usize,
        map_checkpoint: Option<(usize, DirectHamtLeafCheckpoint)>,
        loader_order: bool,
        task: PreparedMapUpdateResidentSemanticTaskSide,
        target: PreparedMapUpdateSemanticTaskTarget,
    },
    DirectHamtSnapshotEntry {
        parent_role: usize,
        pair: usize,
        pair_count: usize,
        order: PreparedResidentMapSnapshotOrder,
        checkpoint: DirectHamtLeafCheckpoint,
        side: PreparedMapUpdateMapEntrySide,
    },
    FlatSnapshotEntry {
        parent_role: usize,
        pair: usize,
        pair_count: usize,
        order: PreparedResidentMapSnapshotOrder,
        side: PreparedMapUpdateMapEntrySide,
    },
    FlatEntry {
        parent_role: usize,
        pair: usize,
        pair_count: usize,
    },
}

/// Terminal candidate-semantic rejection with already charged work.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PreparedMapUpdateCandidateSemanticFailure {
    pub rejection: PreparedMapUpdateCandidateSemanticRejection,
    pub work_charged: usize,
}

/// Why one exact map-update candidate comparison could not continue.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedMapUpdateCandidateSemanticRejection {
    Plan(PreparedMapUpdateSemanticPlanRejection),
    Semantic(PreparedLexicalSemanticWorkspaceRejection),
}

enum PreparedResidentRoleCanonicalization {
    Scalar,
    Canonical(usize),
    NeedCapacity,
}

enum PreparedRootedSemanticChildPreflight {
    Ready,
    AdvancedMapSchedule,
    NeedPairCapacity {
        required_tasks: usize,
        required_seen: usize,
    },
    NeedMapScheduleCapacity,
    NeedResidentRoot(PreparedMapUpdateResidentSemanticRootNeed),
    NeedResidentRootPair([PreparedMapUpdateResidentSemanticRootNeed; 2]),
}

/// Rejection from admitting or revalidating one selected map-update plan.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedMapUpdateSemanticPlanRejection {
    /// The scheduler lease belongs to another term domain.
    TermDomain(TermDomainClockRejection),
    /// The source is not a current resident HAMT root.
    MapRoot,
    /// The RegionSet publication or exact source word changed.
    SourceChanged,
    /// The retained update generation or source role changed.
    RoleMismatch,
    /// The resident HAMT no longer carries the exact retained plan.
    PlanIdentityMismatch,
    /// The selected hash route or collision candidate is malformed or absent.
    Candidate,
    /// Source-free binding scratch could not grow.
    Allocation,
    /// A plan binding no longer names the current rooted candidate owner.
    BindingExpired,
}

// The retained operation distinguishes actual activated operands from an
// entirely inventoried resident pair. Resident operations remain qualified by
// the original owner publication, exact root roles and operation generation.
enum PreparedLexicalSemanticQualification {
    Activated(Arc<ModuleLiteralSourceQualification>),
    Resident,
}

#[derive(Clone, Copy)]
enum PreparedLexicalSemanticAuthority<'borrow, 'activation> {
    Activated(&'borrow ActivatedModuleLiteralSemanticCapability<'activation>),
    Resident(&'borrow SchedulerTermLease),
}

impl PreparedLexicalSemanticAuthority<'_, '_> {
    fn vm(&self) -> VmIdentityDomain {
        match self {
            Self::Activated(capability) => capability.vm().clone(),
            Self::Resident(lease) => lease.vm_identity_domain(),
        }
    }

    fn retain_qualification(&self) -> PreparedLexicalSemanticQualification {
        match self {
            Self::Activated(capability) => PreparedLexicalSemanticQualification::Activated(
                Arc::clone(capability.qualification()),
            ),
            Self::Resident(_) => PreparedLexicalSemanticQualification::Resident,
        }
    }

    fn activated(&self) -> Option<&ActivatedModuleLiteralSemanticCapability<'_>> {
        match self {
            Self::Activated(capability) => Some(capability),
            Self::Resident(_) => None,
        }
    }
}

impl PreparedLexicalSemanticQualification {
    fn matches_activated_key(&self, qualification: &Arc<ModuleLiteralSourceQualification>) -> bool {
        matches!(self, Self::Activated(retained) if Arc::ptr_eq(retained, qualification))
    }

    fn matches_activated(&self, capability: &ActivatedModuleLiteralSemanticCapability<'_>) -> bool {
        self.matches_activated_key(capability.qualification())
    }

    fn matches_authority(&self, authority: PreparedLexicalSemanticAuthority<'_, '_>) -> bool {
        match authority {
            PreparedLexicalSemanticAuthority::Activated(capability) => {
                self.matches_activated(capability)
            }
            PreparedLexicalSemanticAuthority::Resident(_) => matches!(self, Self::Resident),
        }
    }
}

struct PreparedLexicalSemanticOperation {
    identity: RegionRootScanIdentity,
    qualification: PreparedLexicalSemanticQualification,
    purpose: PreparedLexicalSemanticPurpose,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreparedLexicalSemanticOperandSequence {
    total: usize,
    next: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreparedLexicalSemanticMapMembership {
    map: PreparedLexicalSemanticObjectLocus,
    next_candidate: usize,
    pair_count: usize,
}

/// The exact semantic operation requested by one retained instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedLexicalSemanticPurpose {
    /// BEAM exact equality (`=:=`).
    ExactEquality,
    /// BEAM equivalent equality (`==`).
    EquivalentEquality,
    /// BEAM total-term ordering.
    TotalOrder,
    /// Numeric comparison followed by total-term ordering.
    ArithmeticOrder,
    /// Exact semantic hashing.
    ExactHash,
    /// Exact membership of one key in one persistent map.
    MapMembership,
    /// Exact key selection plus retained values for GetMapElements.
    GetMapElements,
    /// OTP runtime Flat-map key ordering.
    ///
    /// A direct Atom/Atom root pair compares VM atom registry ordinals. Every
    /// other pair uses ordinary exact total term order.
    FlatMapKeyOrder,
    /// OTP loader ordering for one map-update key pair.
    ///
    /// Only a direct root Atom/Atom pair uses runtime registry ordinals. Every
    /// fallback descendant uses ordinary exact ordering, with nested Flat maps
    /// traversed through their purpose-only virtual loader schedule.
    LoaderMapKeyOrder,
}

/// A completed operand-local semantic operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedLexicalSemanticResult {
    /// Equality result for an exact or equivalent comparison.
    Equality(bool),
    /// Ordering result for a total or arithmetic comparison.
    Ordering(core::cmp::Ordering),
    /// Exact semantic hash.
    Hash(u64),
    /// Exact physical pair ordinal selected by map membership.
    ///
    /// `None` means the key is absent. The ordinal is qualified only by the
    /// source identity retained by the completed operation and must be
    /// rederived when a later map version becomes the mutation source.
    Membership(Option<usize>),
}

/// One call-local operand re-resolved from an upper retained holder.
///
/// A resident execution word is borrowed only for this invocation and is
/// joined to the exact RegionSet before any semantic coordinate is derived.
/// Activated values remain behind their nonescaping term view. Neither arm is
/// stored in [`PreparedLexicalSemanticWorkspace`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum PreparedLexicalSemanticOperandRef<'operand> {
    /// One current process-holder word.
    Resident(ExecutionWord),
    /// One exact activated module operand.
    Activated(&'operand ActivatedModuleLiteralTermRef<'operand>),
}

/// Call-local resident map-update category roots.
///
/// Roles are category-local and remain durable in the upper holder. The two
/// slices and final result slot are borrowed only for one lexical continuation;
/// no execution word enters the semantic workspace.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PreparedMapUpdateResidentRootSet<'roots> {
    roots: &'roots [ExecutionWord],
    semantic_roots: &'roots [ExecutionWord],
}

/// Progress from one reduction-bounded operand-local semantic continuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedLexicalSemanticWorkspaceProgress {
    /// More semantic work remains at the same instruction pointer.
    Pending {
        /// Exact work units consumed during this continuation.
        work_charged: usize,
    },
    /// The read session ended before source-free high-water reservation.
    NeedCapacity {
        /// Exact work units consumed before capacity was requested.
        work_charged: usize,
        /// Additional pair-task slots required by the unchanged current task.
        required_tasks: usize,
        /// Required total pair-visit capacity for the unchanged current task.
        required_seen: usize,
    },
    /// The semantic result is complete and the workspace is inactive again.
    Ready {
        /// Exact work units consumed during this continuation.
        work_charged: usize,
        /// Completed query result.
        result: PreparedLexicalSemanticResult,
    },
}

/// Why an operand-local semantic operation could not continue.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedLexicalSemanticWorkspaceRejection {
    /// The scheduler lease belongs to another term domain or is terminal.
    TermDomain(TermDomainClockRejection),
    /// Checked scratch arithmetic exceeded the host address space.
    Capacity,
    /// Host-only high-water scratch could not grow before operation admission.
    Allocation,
    /// The current published RegionSet failed checked projection.
    OwnerStorageMalformed,
    /// The RegionSet publication changed between bounded continuations.
    PublicationChanged,
    /// The exact activated owner qualification changed between continuations.
    ActivatedOwnerChanged,
    /// A continuation was resumed without a positive semantic work budget.
    EmptyWorkBudget,
    /// A valid semantic read reached an inadmissible resident cycle.
    CyclicSemanticSource,
    /// A no-growth continuation exceeded its admitted high-water capacity.
    WorkspaceCapacityMismatch,
    /// A pair/hash entry point received the wrong semantic purpose.
    PurposeMismatch,
}

/// A terminal lexical semantic rejection plus work already consumed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PreparedLexicalSemanticWorkspaceFailure {
    /// Typed reason the operation could not continue.
    pub rejection: PreparedLexicalSemanticWorkspaceRejection,
    /// Exact bounded work completed before the rejection.
    pub work_charged: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PreparedLexicalSemanticObjectLocus {
    Resident(LiveSemanticObject),
    RootedResident(usize),
    Activated(PreparedSemanticObject),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PreparedLexicalSemanticValueLocus {
    Root,
    // Logical roots can include scalar snapshot keys and aliased seeds.
    RootedRole(usize),
    // An admitted object child must keep its exact canonical identity.
    RootedObject(usize),
    DirectHamtScalar {
        parent_role: usize,
        pair_count: usize,
        checkpoint: DirectHamtLeafCheckpoint,
        side: PreparedMapUpdateMapEntrySide,
    },
    Child {
        object: PreparedLexicalSemanticObjectLocus,
        index: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedLexicalSemanticPairTask {
    Values {
        left: PreparedLexicalSemanticValueLocus,
        right: PreparedLexicalSemanticValueLocus,
        relation: PreparedLexicalSemanticRelation,
    },
    Finish(
        PreparedLexicalSemanticObjectLocus,
        PreparedLexicalSemanticObjectLocus,
        PreparedLexicalSemanticRelation,
    ),
    Expand {
        left: PreparedLexicalSemanticObjectLocus,
        right: PreparedLexicalSemanticObjectLocus,
        next_child: usize,
        arity: usize,
        exact_prefix: usize,
        relation: PreparedLexicalSemanticRelation,
    },
    Install {
        left: PreparedLexicalSemanticObjectLocus,
        right: PreparedLexicalSemanticObjectLocus,
        arity: usize,
        exact_prefix: usize,
        relation: PreparedLexicalSemanticRelation,
    },
}

/// Semantic relation carried by every pair task.
///
/// Map keys occupy the first `pair_count` semantic children and always use an
/// exact relation, even while the map values use BEAM equivalent equality or
/// arithmetic ordering.
/// Keeping the relation in the task and visit key also makes shared subgraphs
/// safe when one object is reached through both a key and a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PreparedLexicalSemanticRelation {
    ExactEquality,
    EquivalentEquality,
    TotalOrder,
    ArithmeticOrder,
    LoaderMapKeyOrder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedLexicalSemanticPairVisit {
    Active,
    Done,
}

/// A variable-width scalar operation resumed from one exact semantic locus.
///
/// The cursor stores offsets only. Each resume borrows the current scalar
/// payload again from its exact source, so binary bytes, bigint limbs, atom
/// names, and identity payloads never escape their lexical owners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedLexicalSemanticScalarCursor {
    Pair {
        left: PreparedLexicalSemanticValueLocus,
        right: PreparedLexicalSemanticValueLocus,
        offset: u64,
        relation: PreparedLexicalSemanticRelation,
    },
    HeaderPair {
        left: PreparedLexicalSemanticObjectLocus,
        right: PreparedLexicalSemanticObjectLocus,
        field: usize,
        offset: u64,
        relation: PreparedLexicalSemanticRelation,
    },
}

/// Current physical HAMT leaf admitted by the existing representation
/// snapshot. The node route and ordinal are source-free across collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreparedLexicalHashEntryAdmission {
    node: ResidentMapHashNode<PreparedLexicalSemanticObjectLocus>,
    index: usize,
    ordinal: usize,
    pair_count: usize,
    role: OtpHashEntryRole,
}

/// One lexical item lent by a bounded resident-list walk.
#[doc(hidden)]
pub enum RegionSetListItem<'owner> {
    /// One proper-list spine element.
    Element(RegionSetTermRef<'owner>),
    /// The final non-list tail of an improper list.
    ImproperTail(RegionSetTermRef<'owner>),
}

/// How one bounded resident-list walk ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetListVisit {
    /// The list ended at nil.
    Proper {
        /// Number of proper-list elements lent.
        elements: usize,
    },
    /// The list ended at a non-list tail, which was lent once.
    Improper {
        /// Number of proper-list elements lent.
        elements: usize,
    },
    /// The visitor requested an early stop.
    Stopped {
        /// Number of proper-list elements lent.
        elements: usize,
    },
    /// The caller-requested element bound was reached first.
    Limit {
        /// Number of proper-list elements lent.
        elements: usize,
    },
    /// One owner-validated cons cell repeated in the same spine.
    Cycle {
        /// Number of proper-list elements lent.
        elements: usize,
    },
}

/// Structural role through which one depth-first lexical walk reached a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetTermWalkEdge {
    /// The selected root.
    Root,
    /// One selected tuple element.
    TupleElement { index: usize },
    /// The head of one selected cons cell.
    ListHead,
    /// The tail of one selected cons cell.
    ListTail,
}

/// One non-escaping event in a depth-first lexical term walk.
#[doc(hidden)]
pub enum RegionSetTermWalkEvent<'owner> {
    /// A value is entering the active path.
    Enter {
        /// Structural role from its parent.
        edge: RegionSetTermWalkEdge,
        /// Value lent only for this callback invocation.
        value: RegionSetTermRef<'owner>,
    },
    /// A descended value and its selected children have completed.
    Leave {
        /// Structural role from its parent.
        edge: RegionSetTermWalkEdge,
    },
}

/// Closed child-selection vocabulary for a lexical term walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetTermWalkControl {
    /// Do not inspect children of this value.
    Skip,
    /// Descend into one tuple element.
    TupleElement { index: usize },
    /// Descend into the head and then tail of one cons cell.
    ListCell,
    /// Stop without inspecting another value.
    Stop,
}

/// How one lexical depth-first walk ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetTermWalkVisit {
    /// Every selected child completed.
    Complete { entered: usize },
    /// The callback stopped the walk.
    Stopped { entered: usize },
    /// A compound value repeated on its own active path.
    Cycle { entered: usize },
}

#[derive(Clone, Copy)]
enum RegionSetTermWalkFrame {
    Enter {
        word: ExecutionWord,
        edge: RegionSetTermWalkEdge,
    },
    Leave {
        edge: RegionSetTermWalkEdge,
        identity: RegionSetTermWalkIdentity,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RegionSetTermWalkIdentity {
    Direct(DirectSpace, usize),
    LiteralArea {
        reference: ExternalReference,
        generation: DescriptorSlotGeneration,
    },
}

/// One host-owned numeric observation from a lexical resident term.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub enum RegionSetNumber {
    /// Signed small integer.
    Small(i64),
    /// Canonical arbitrary-precision integer.
    BigInt(NumBigInt),
    /// Finite floating-point value.
    Float(f64),
}

/// Purpose-bound integer classification for selected bit-syntax sizing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetBinarySizeInteger {
    /// One nonnegative integer representable by the sizing accumulator.
    Nonnegative(u64),
    /// One negative integer, which is a BEAM `badarg` size.
    Negative,
    /// One positive integer above the sizing accumulator's range.
    PositiveOverflow,
    /// A floating-point number, which is not an integer size.
    NotInteger,
}

/// Allocation-free sign and magnitude classification of one resident integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetIntegerSignMagnitude {
    /// Zero or a positive integer representable by one machine word.
    Nonnegative(u64),
    /// A negative integer whose absolute magnitude fits one machine word.
    Negative(u64),
    /// A positive integer wider than one machine word.
    PositiveOverflow,
    /// A negative integer wider than one machine word.
    NegativeOverflow,
    /// A floating-point number.
    Float,
    /// Any nonnumeric term family.
    NotInteger,
}

enum ResidentSelectValScalar<'owner> {
    Small(i64),
    BigInt(&'owner ResidentBigIntDescriptor),
    Float(u64),
    Atom(u32),
    Other,
}

enum ResidentSelectValOwnedScalar {
    Small(i64),
    BigInt(NumBigInt),
    Float(u64),
    Atom(u32),
    Other,
}

/// Structural classification from an owner-internal resident list projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetResidentListCell {
    /// The source is `[]`.
    Nil,
    /// The source was a cons. The caller-provided source and head slots were
    /// atomically filled with its tail and head respectively.
    Cons,
    /// The source is neither `[]` nor a cons.
    Improper,
}

/// The checked storage backing for a resident native record view.
#[doc(hidden)]
enum RegionSetNativeRecordValues<'owner> {
    Descriptor(&'owner ResidentNativeRecordDescriptor),
    LiteralArea(LiteralAreaObjectView<'owner>),
}

/// Borrowed metadata and field layout for one exact resident native record.
///
/// The view never exposes execution words or descriptor storage. It is lent
/// only through [`RegionSetTermRef::with_native_record`], so neither metadata
/// addresses nor the source owner can escape the lexical read.
#[doc(hidden)]
pub struct RegionSetNativeRecordRef<'owner> {
    source: &'owner LiveB5Source<'owner>,
    values: RegionSetNativeRecordValues<'owner>,
    field_count: usize,
    definition: ResidentNativeRecordDefinition<'owner>,
}

/// Rootless callable metadata for one exact resident fun value.
///
/// The projection owns only canonical identity and scalar fields. Captured
/// values remain in the RegionSet and can move into caller-owned root slots
/// only through [`RegionSetOwner::project_owner_fun_environment_into`].
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct RegionSetFunMetadata {
    module: AtomIndex,
    function: AtomIndex,
    creator: Option<Pid>,
    new_uniq: Option<[u8; 16]>,
    arity: u32,
    fun_label: u32,
    index: u32,
    old_index: i32,
    old_uniq: u32,
    kind: FunKind,
    environment_len: usize,
}

/// One lexical, owner-joined read-only view of an execution word.
///
/// The view carries no construction, mutation, collection, raw-word, child
/// storage, or owner projection. Child views are lent only to higher-ranked
/// callbacks, so no direct address can outlive the exact immutable owner
/// borrow that validates it. Tuple and cons projections can reuse the
/// admission's immutable published-source witness within that loan.
#[doc(hidden)]
pub struct RegionSetTermRef<'owner> {
    owner: &'owner RegionSetOwner,
    source: Option<&'owner LiveB5Source<'owner>>,
    word: ExecutionWord,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Borrowed projection of one exact tuple within a single term read.
///
/// The tuple's checked storage coordinate is retained only for this callback.
/// Each child remains under the same immutable source and is lent through its
/// own `RegionSetTermRef`.
pub struct RegionSetTupleRef<'loan> {
    owner: &'loan RegionSetOwner,
    source: Option<&'loan LiveB5Source<'loan>>,
    coordinate: Option<RegionSetTupleCoordinate>,
    arity: usize,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

#[derive(Clone, Copy)]
enum RegionSetTupleCoordinate {
    Direct(DirectSpace, usize),
    LiteralArea {
        reference: ExternalReference,
        generation: DescriptorSlotGeneration,
    },
}

/// Refusal of an exact lexical map-field lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegionSetMapLookupRejection {
    /// The caller's synchronous candidate bound is too small.
    Limit {
        /// Number of candidates requiring admission.
        pair_count: usize,
        /// Maximum admitted candidates.
        limit: usize,
    },
    /// The original source cannot be projected.
    Projection(RegionSetTermProjectionRejection),
}

/// Nonowning lexical field view over resident or immutable Store-backed terms.
///
/// This view cannot be retained, sent, pinned, or converted to a resident word.
#[doc(hidden)]
pub struct RegionSetMapValueRef<'view> {
    source: &'view SocketMessageSource<'view>,
    value: SemanticValue<'view, SocketMessageObject<'view>>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

#[derive(Clone, Copy)]
enum LexicalMapKey<'key> {
    Atom(&'key str),
    Binary(&'key [u8]),
}

/// One lexical read loan that can reuse a qualified immutable B5 source
/// across several argument reads.
///
/// The source opens lazily on the first owner-backed word. Each word is still
/// decoded and qualified at its own read, and every view is confined to its
/// higher-ranked callback. The loan is read-only and must end before any heap
/// mutation, collection, or resident handoff.
#[doc(hidden)]
pub struct RegionSetTermReadLoan<'owner> {
    owner: &'owner RegionSetOwner,
    // The segment's qualified core, when the loan runs under one.
    qualified_core: Option<&'owner RegionSetCore>,
    source: std::cell::OnceCell<LiveB5Source<'owner>>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Move-only transaction-local reference to one owner-joined resident value.
///
/// A pin carries no projection or publication API. Its only consumer joins it
/// back to the exact RegionSet marker while preparing one atomic term build.
#[doc(hidden)]
#[must_use = "a resident pin must enter one prepared build or retire"]
pub struct RegionSetPinnedTerm {
    stamp: PublicationTargetReceipt,
    word: ExecutionWord,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Inert custody of a pin while its complete resident owner changes thread.
///
/// This move-only carrier exposes no word, projection, or publication API.
/// It does not retain the heap and can rejoin only the exact original owner
/// generation and publication epoch. The caller must move the complete resident
/// and its inventoried heap separately before resuming any operation.
#[doc(hidden)]
#[must_use = "a transferred pin must rejoin its original owner or retire"]
pub struct RegionSetPinnedTermTransfer {
    stamp: PublicationTargetReceipt,
    word: ExecutionWord,
}

/// Empty custody storage qualified for one exact original pin.
/// It owns no heap or root and exposes no word or projection authority.
#[doc(hidden)]
pub struct RegionSetPinnedTermOwnerTransferStorage {
    stamp: PublicationTargetReceipt,
    word: ExecutionWord,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}
/// Original local inverse qualification for one exact transferred pin.
#[doc(hidden)]
pub struct RegionSetPinnedTermOwnerRestoreStorage {
    stamp: PublicationTargetReceipt,
    word: ExecutionWord,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}
impl RegionSetPinnedTerm {
    /// Consume the exact pin after complete-holder borrowed preflight.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: RegionSetPinnedTermOwnerTransferStorage,
    ) -> RegionSetPinnedTermTransfer {
        assert!(
            self.stamp.same_publication(&storage.stamp) && self.word == storage.word,
            "pin custody storage belongs to its exact original pin"
        );
        let Self {
            stamp,
            word,
            _thread_bound: _,
        } = self;
        RegionSetPinnedTermTransfer { stamp, word }
    }
}
impl RegionSetPinnedTermTransfer {
    /// Restore after all holders qualify in the same uncollected owner install.
    /// Storage admission or validation and this consumption must occur before
    /// collection or execution changes the original publication.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: RegionSetPinnedTermOwnerRestoreStorage,
    ) -> RegionSetPinnedTerm {
        assert!(
            self.stamp.same_publication(&storage.stamp) && self.word == storage.word,
            "pin inverse belongs to its exact original pin"
        );
        let Self { stamp, word } = self;
        RegionSetPinnedTerm {
            stamp,
            word,
            _thread_bound: PhantomData,
        }
    }
}
impl RegionSetOwner {
    /// Qualify the original pin and retain both local empty custody directions.
    ///
    /// # Errors
    /// Returns canonical lease, publication or root refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_pinned_term_owner_transfer_storage(
        &self,
        lease: &SchedulerTermLease,
        pin: &RegionSetPinnedTerm,
    ) -> Result<
        (
            RegionSetPinnedTermOwnerTransferStorage,
            RegionSetPinnedTermOwnerRestoreStorage,
        ),
        RegionSetPinnedTermTransferRejection,
    > {
        self.validate_pin_transfer(lease, pin)?;
        Ok((
            RegionSetPinnedTermOwnerTransferStorage {
                stamp: pin.stamp.clone(),
                word: pin.word,
                _thread_bound: PhantomData,
            },
            RegionSetPinnedTermOwnerRestoreStorage {
                stamp: pin.stamp.clone(),
                word: pin.word,
                _thread_bound: PhantomData,
            },
        ))
    }
    /// Qualify original flight custody before destination holder restoration.
    ///
    /// # Errors
    /// Returns canonical lease, publication or root refusal with flight unchanged.
    #[doc(hidden)]
    pub fn prepare_pinned_term_owner_restore_storage(
        &self,
        lease: &SchedulerTermLease,
        flight: &RegionSetPinnedTermTransfer,
    ) -> Result<RegionSetPinnedTermOwnerRestoreStorage, RegionSetPinnedTermTransferRejection> {
        self.validate_pinned_term_owner_restore(lease, flight)?;
        Ok(RegionSetPinnedTermOwnerRestoreStorage {
            stamp: flight.stamp.clone(),
            word: flight.word,
            _thread_bound: PhantomData,
        })
    }
    /// Revalidate the exact flight for allocation-free source inverse restoration.
    ///
    /// # Errors
    /// Returns canonical lease, publication or root refusal without consumption.
    #[doc(hidden)]
    pub fn validate_pinned_term_owner_restore(
        &self,
        lease: &SchedulerTermLease,
        flight: &RegionSetPinnedTermTransfer,
    ) -> Result<(), RegionSetPinnedTermTransferRejection> {
        let pin = RegionSetPinnedTerm {
            stamp: flight.stamp.clone(),
            word: flight.word,
            _thread_bound: PhantomData,
        };
        self.validate_pin_transfer(lease, &pin)
    }
}
/// Why a pin cannot enter or leave inert transfer custody.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetPinnedTermTransferRejection {
    /// The scheduler lease does not qualify the original term domain.
    TermDomain(TermDomainClockRejection),
    /// The original pin no longer qualifies the exact owner publication.
    Pin(RegionSetPinnedTermBatchRejection),
}

/// Exact transaction-local resident root words with retained allocation origin.
///
/// A fitting append only borrows these words. A capacity miss or refusal keeps
/// this same allocation in the caller's pending build until the complete-root
/// fallback has prepared its separate moving cohort.
#[doc(hidden)]
#[must_use = "the pinned root scratch must enter its prepared build or retire"]
pub struct RegionSetPinnedRootScratch(BuildBox<ExecutionWord>);

/// Why a transaction-local resident pin could not rejoin its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetPinnedTermRejection {
    /// The pin belongs to another term domain.
    ForeignDomain,
    /// The pin names another RegionSet generation.
    OwnerGenerationMismatch,
    /// The pin names an earlier lexical owner epoch.
    ScopeEpochMismatch,
    /// The captured word no longer validates as a root of this owner.
    StaleRoot(RegionRootValidationRejection),
}

/// Why an ordered pin cohort could not become private transaction scratch.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetPinnedTermBatchRejection {
    /// One pin failed exact owner requalification.
    Pin {
        /// Pin ordinal in caller order.
        index: usize,
        /// Exact requalification rejection.
        rejection: RegionSetPinnedTermRejection,
    },
    /// The complete inventory iterator disagreed with its sealed count.
    CompleteRootCountMismatch {
        /// Count sealed by the complete inventory owner.
        expected: usize,
        /// Number of roots produced by the iterator.
        observed: usize,
    },
    /// Exact combined scratch could not be allocated.
    Allocation,
}

/// Source-free, bounded projection of one resident map. `Limit` is distinct
/// from `NotMap`, so a lexical BIF cannot mistake an oversized valid map for
/// a malformed argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegionSetBoundedMapProjection {
    /// The source is not a map.
    NotMap,
    /// A valid map exceeds the caller's requested projection bound.
    Limit {
        /// Exact number of source key-value pairs.
        pair_count: usize,
    },
    /// Source-free projections of every bounded key-value pair.
    Pairs(Vec<(LexicalBoundedMapField, LexicalBoundedMapField)>),
}

struct TermBuildSemanticSource<'source> {
    values: &'source [TermBuildValue],
    nodes: &'source [TermBuildNode],
    root: usize,
}

/// Source census of a canonical map's keys, counted per key.
///
/// One exact comparison inspects only two keys, so the comparison budget is
/// charged from the largest single key rather than from the whole map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CanonicalMapSourceWork {
    /// Sum of every key's own census.
    total: usize,
    /// Census of the single most expensive key.
    largest_key: usize,
}

enum PreparedTermBuildRootBinding {
    ExistingScratch(Box<[usize]>),
    // Transient pins occupy one checked suffix of the complete inventory.
    // Keeping its bounds avoids allocating a disposable ordinal array.
    ExistingRange(std::ops::Range<usize>),
    ImportedRoles(usize),
    ExistingThenImported {
        ordinals: Box<[usize]>,
        imported: usize,
    },
}

/// Typed prepublication rejection from one Fragment root-batch import.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetFragmentInstallRejection {
    /// The scheduler lease belongs to another term domain.
    TermDomain(TermDomainClockRejection),
    /// One existing root does not belong to this exact owner.
    Root {
        /// Root ordinal in the complete mutable receiver inventory.
        index: usize,
        /// Exact shallow owner or word rejection.
        rejection: RegionRootValidationRejection,
    },
    /// The unique Fragment and destination belong to different VMs.
    DestinationVmMismatch,
    /// A shared owned Fragment root belongs to another VM.
    SourceVmMismatch,
    /// The unique Fragment or its manifest-backed graph was malformed.
    InvalidSource,
    /// The declared destination cohort disagrees with the Fragment root batch.
    ExportedRootCountMismatch {
        /// Destination slots reserved before the transaction.
        expected: usize,
        /// Roots declared by the sealed Fragment.
        observed: usize,
    },
    /// A checked representation or accounting bound was exceeded.
    Capacity,
    /// Checked base plus imported binary payload words overflowed.
    YoungBinaryVHeapAccountingOverflow,
    /// Scratch or replacement allocation failed before publication.
    AllocationFailure,
    /// A uniquely owned published RegionSet violated its storage invariant.
    OwnerStorageInvariant,
    /// An injected or caught internal preparation panic prevented publication.
    PreparationPanicked,
}

/// Failed Fragment root-batch import with exact source-retirement status.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetFragmentInstallFailure {
    /// Exact prepublication rejection.
    pub rejection: RegionSetFragmentInstallRejection,
    /// The consumed Fragment source panicked while retiring.
    pub retirement_incident: bool,
}

/// Typed prepublication rejection from one RegionSet root-batch detach.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetFragmentDetachRejection {
    /// The scheduler lease belongs to another term domain.
    TermDomain(TermDomainClockRejection),
    /// One source root does not belong to this exact RegionSet owner.
    Root {
        /// Root ordinal in the complete source cohort.
        index: usize,
        /// Exact shallow owner or word rejection.
        rejection: RegionRootValidationRejection,
    },
    /// The source cohort is empty and cannot form a unique Fragment owner.
    ZeroRoots,
    /// Scratch or immutable backing allocation failed before publication.
    AllocationFailure,
    /// A checked representation bound was exceeded.
    Capacity,
    /// The current bounded inverse copier does not yet admit this term family.
    UnsupportedFamily(TermFamily),
    /// One source term could not be represented as canonical Fragment storage.
    Word(FragmentStorageWordError),
    /// Structural sealing rejected the unpublished inverse-copy candidate.
    Structural(StructuralFragmentSealRejection),
    /// Structural backing proof preparation rejected sealed output.
    StructuralBacking(FragmentBackingRejection),
    /// The joined VM-local Fragment lifecycle rejected publication.
    Fragment(FragmentBuildRejection),
    /// Shared backing or complete owned-root admission was refused.
    Publication(OwnedTermPublicationRejection),
    /// A uniquely owned source RegionSet violated its storage invariant.
    OwnerStorageInvariant,
}

/// Typed rejection from detaching one exact process-owned value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetDetachedTermDetachRejection {
    /// The source word is malformed, stale, foreign, or not a BEAM value.
    Source(RegionSetTermRefRejection),
    /// The source value could not be classified without exposing its word.
    Projection(RegionSetTermProjectionRejection),
    /// The compound graph could not be copied into one unique Fragment.
    Fragment(RegionSetFragmentDetachRejection),
    /// The one-root detach did not retain its exact selected root.
    RootCardinality,
}

/// Synchronous detached-term result with the work drained from its session.
#[doc(hidden)]
pub struct RegionSetDetachedTermDetachStep {
    pub work_performed: usize,
    pub result: Result<DetachedTerm, RegionSetDetachedTermDetachRejection>,
}

/// Exact planning, structural, and retained-storage observation from one
/// successful RegionSet root-batch detach.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetFragmentDetachReport {
    /// Heap entries retained by the borrowed lazy source projection.
    ///
    /// The selected projection is allocation-free and touches descriptor
    /// locator metadata only when that exact descriptor is reached.
    pub source_projection_plan_capacity: usize,
    /// Requested heap bytes retained by the borrowed lazy source projection.
    pub source_projection_requested_bytes: usize,
    /// Roots exported in the caller's original cohort order.
    pub exported_roots: usize,
    /// Output objects sealed by the selected copy purpose.
    /// Ordinary detach preserves source sharing; persistent literal edges
    /// produce independent flat copies below each literal occurrence.
    pub copied_objects: usize,
    /// Initialized term words retained by the Fragment segment.
    pub segment_live_words: usize,
    /// Manifest owner loci acquired by the detached Fragment.
    pub manifest_leases: usize,
    /// Maximum simultaneous pending source words in the sparse traversal.
    pub traversal_work_peak_len: usize,
    /// Allocated pending-word capacity retained during traversal.
    pub traversal_work_capacity: usize,
    /// Allocated discovery-order node capacity retained during planning.
    pub reachable_node_capacity: usize,
    /// Allocated sparse coordinate-index capacity retained during planning.
    ///
    /// The hash-table control layout is intentionally opaque. This
    /// exact entry-capacity axis is reported separately from typed Vec payload
    /// bytes rather than fabricating an allocator-byte total.
    pub reachable_index_capacity: usize,
    /// Allocated qualified binary-slot index capacity retained during planning.
    pub binary_carrier_index_capacity: usize,
    /// Move-only binary owner plans retained before manifest publication.
    pub binary_manifest_plan_capacity: usize,
    /// Maximum requested bytes represented by simultaneous typed Vec element
    /// capacities owned by the inverse-copy planner.
    pub planner_vec_payload_requested_bytes_peak: usize,
    /// Physical bytes retained by exact detached literal-origin metadata.
    pub literal_origin_metadata_requested_bytes: usize,
    /// Allocations retained by exact detached literal-origin metadata.
    pub literal_origin_metadata_requested_allocations: usize,
    /// Exact structural validation, transient, and retained-backing report.
    pub structural: StructuralFragmentSealReport,
    /// Exact requested bytes retained by the sealed structural backing.
    pub retained_structural_requested_bytes: u64,
    /// Exact allocations retained by the sealed structural backing.
    pub retained_structural_requested_allocations: u64,
    /// Exact requested bytes retained by the joined manifest and its owners.
    pub retained_manifest_requested_bytes: u64,
    /// Exact allocations retained by the joined manifest and its owners.
    pub retained_manifest_requested_allocations: u64,
    /// Semantic retained-binary byte charge across the joined manifest.
    pub retained_manifest_binary_bytes: u64,
}

/// Complete successful RegionSet root-batch detach.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetFragmentDetachCommit {
    /// One move-only Fragment owning the complete exported root cohort.
    pub fragment: SealedUniqueFragment,
    /// Exact scalar observation from the inverse-copy plan.
    pub report: RegionSetFragmentDetachReport,
    #[cfg(test)]
    active_writable_slots: Box<[usize]>,
}

#[derive(Debug)]
enum RegionSetDetachedMessageRole {
    Inline(DetachedInlineTerm),
    FragmentRoot(usize),
}

enum RegionSetDetachedMessageRolePlan {
    Inline(DetachedInlineTerm),
    Compound(ExecutionWord),
}

type RegionSetDetachedIoReplyPlan = (Ref, RegionSetDetachedMessageRolePlan, bool);
type RegionSetDetachedMessagePlan = (
    RegionSetDetachedMessageRolePlan,
    Option<RegionSetDetachedIoReplyPlan>,
);

#[derive(Debug)]
struct RegionSetDetachedIoReply {
    reply_as: Ref,
    body: RegionSetDetachedMessageRole,
    positive_integer: bool,
}

/// One source-scoped process message detach with typed semantic roles.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetDetachedMessageCommit {
    fragment: Option<SealedUniqueFragment>,
    report: Option<RegionSetFragmentDetachReport>,
    payload: RegionSetDetachedMessageRole,
    live_label: Option<RegionSetDetachedMessageRole>,
    io_reply: Option<RegionSetDetachedIoReply>,
}

/// One opaque ordinary mailbox payload and optional live trace label.
///
/// At most one unique Fragment owns every compound role. Exact inline roles
/// retain no Fragment. The role coordinates stay private and can only be
/// consumed by the RegionSet mailbox installer.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetDetachedMailboxCohort {
    fragment: Option<SealedUniqueFragment>,
    report: Option<RegionSetFragmentDetachReport>,
    payload: RegionSetDetachedMessageRole,
    live_label: Option<RegionSetDetachedMessageRole>,
}

impl RegionSetDetachedMailboxCohort {
    /// Whether this cohort owns a live sequential-trace label role.
    #[must_use]
    pub fn has_live_label(&self) -> bool {
        self.live_label.is_some()
    }
}

impl RegionSetDetachedMessageCommit {
    /// Borrow the same-VM Internal ReplyAs identity, when classified.
    #[must_use]
    pub fn io_reply_as(&self) -> Option<&Ref> {
        self.io_reply.as_ref().map(|reply| &reply.reply_as)
    }

    /// Consume the whole cohort for ordinary mailbox installation.
    ///
    /// Reply-body metadata is discarded, but a body reachable through the
    /// payload remains part of the payload graph. Only Payload and optional
    /// SeqTraceLabel roles are later exported to resident holder slots.
    #[must_use]
    pub fn into_mailbox(self) -> RegionSetDetachedMailboxCohort {
        RegionSetDetachedMailboxCohort {
            fragment: self.fragment,
            report: self.report,
            payload: self.payload,
            live_label: self.live_label,
        }
    }

    /// Consume a classified io reply into its matched `ReplyAs` identity,
    /// selected value, whether the reply is a positive integer, and the
    /// optional Fragment detach report (inline-only cohorts have none).
    ///
    /// The source-scoped classifier already validated every Fragment role,
    /// so the compound arm is infallible. Consuming an inline body retires the
    /// optional payload and label Fragment immediately.
    ///
    /// # Panics
    ///
    /// Panics only if the internal message classifier retained a compound body
    /// without its sealed Fragment or recorded an unresolvable typed root.
    #[must_use]
    pub fn into_selected_reply(
        self,
    ) -> Option<(
        Ref,
        DetachedTerm,
        bool,
        Option<RegionSetFragmentDetachReport>,
    )> {
        let Self {
            fragment,
            report,
            payload: _,
            live_label: _,
            io_reply,
        } = self;
        let reply = io_reply?;
        let detached = match reply.body {
            RegionSetDetachedMessageRole::Inline(inline) => {
                drop(fragment);
                DetachedTerm::from_inline(inline)
            }
            RegionSetDetachedMessageRole::FragmentRoot(index) => fragment
                .expect("a compound ReplyBody role retains one Fragment")
                .into_detached_root(index)
                .expect("a sealed typed ReplyBody role remains resolvable"),
        };
        Some((reply.reply_as, detached, reply.positive_integer, report))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
enum RegionSetFragmentDetachFaultPoint {
    TraversalWorkAllocation,
    ReachableNodeAllocation,
    ReachableIndexAllocation,
    BinaryCarrierIndexAllocation,
    WordBackingAllocation,
    ObjectLedgerAllocation,
    RootBackingAllocation,
    SegmentBackingAllocation,
    ManifestPlanAllocation,
    AfterManifestOwnerClone(usize),
    StructuralObjectIndexAllocation,
    StructuralColorAllocation,
    StructuralWorklistAllocation,
    StructuralSealedSegmentAllocation,
    StructuralStartIndexAllocation,
    StructuralCounterOverflow,
    LifecycleManifestAllocation,
    LifecycleAfterJoin,
    LifecycleSealPublication,
}

#[derive(Clone, Copy, Debug, Default)]
struct RegionSetFragmentDetachFaultSelector {
    selected: Option<RegionSetFragmentDetachFaultPoint>,
}

impl RegionSetFragmentDetachFaultSelector {
    #[cfg(test)]
    const fn selected(point: RegionSetFragmentDetachFaultPoint) -> Self {
        Self {
            selected: Some(point),
        }
    }

    fn check(
        self,
        point: RegionSetFragmentDetachFaultPoint,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        if self.selected == Some(point) {
            Err(RegionSetFragmentDetachRejection::AllocationFailure)
        } else {
            Ok(())
        }
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    fn matches(self, point: RegionSetFragmentDetachFaultPoint) -> bool {
        self.selected == Some(point)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct B5RelocationReport {
    previous: CanonicalDescriptor,
    replacement: CanonicalDescriptor,
    roots_rewritten: usize,
    interior_words_rewritten: usize,
    direct_references_rewritten: usize,
    cold_references_validated: usize,
    region_set_allocations_live_before_swap: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct B5CollectionReport {
    previous: CanonicalDescriptor,
    replacement: CanonicalDescriptor,
    reachable_young_objects: usize,
    reachable_young_words: usize,
    reachable_old_objects: usize,
    reachable_old_words: usize,
    reachable_descriptors: usize,
    roots_rewritten: usize,
    interior_words_rewritten: usize,
    direct_references_rewritten: usize,
    cold_references_rewritten: usize,
    region_set_allocations_live_before_swap: usize,
    binary_vheap: B5BinaryVHeapScan,
    promoted_heap_words: usize,
    promoted_binary_words: usize,
    young_binary_policy_words: usize,
    promoted_binary_policy_words: usize,
    excluded: RegionSetCollectionExcludedReachability,
}

/// Exact reachable BinRef-equivalent totals produced by the live private B5
/// scanner. Its physical usage feeds [`RegionSetCollectionReport`], whose
/// `ProcessHeap` consumer settles the complete process-owned binary-vheap
/// policy after the RegionSet swap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct B5BinaryVHeapScan {
    young_words: usize,
    old_words: usize,
    young_leases: usize,
    old_leases: usize,
}

impl B5BinaryVHeapScan {
    fn checked_add(self, delta: Self) -> Result<Self, B5RelocationRejection> {
        let mut sum = self;
        fold_binary_lease_charge(
            BinaryLeaseGeneration::Young,
            delta.young_words,
            delta.young_leases,
            &mut sum,
        )?;
        fold_binary_lease_charge(
            BinaryLeaseGeneration::Old,
            delta.old_words,
            delta.old_leases,
            &mut sum,
        )?;
        Ok(sum)
    }

    fn checked_difference(self, before: Self) -> Result<Self, B5RelocationRejection> {
        let subtract = |after: usize, before: usize| {
            after
                .checked_sub(before)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)
        };
        Ok(Self {
            young_words: subtract(self.young_words, before.young_words)?,
            old_words: subtract(self.old_words, before.old_words)?,
            young_leases: subtract(self.young_leases, before.young_leases)?,
            old_leases: subtract(self.old_leases, before.old_leases)?,
        })
    }

    fn after_collection(
        self,
        mode: B5CollectionMode,
        young_survivors: Self,
    ) -> Result<Self, B5RelocationRejection> {
        match mode {
            B5CollectionMode::Preserve => Ok(self),
            B5CollectionMode::Minor => Ok(Self {
                young_words: self
                    .young_words
                    .checked_sub(young_survivors.young_words)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                old_words: self
                    .old_words
                    .checked_add(young_survivors.young_words)
                    .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                        generation: BinaryLeaseGeneration::Old,
                    })?,
                young_leases: self
                    .young_leases
                    .checked_sub(young_survivors.young_leases)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                old_leases: self
                    .old_leases
                    .checked_add(young_survivors.young_leases)
                    .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                        generation: BinaryLeaseGeneration::Old,
                    })?,
            }),
            B5CollectionMode::Full | B5CollectionMode::Hibernate => Ok(Self {
                young_words: self.young_words.checked_add(self.old_words).ok_or(
                    B5RelocationRejection::BinaryVHeapAccountingOverflow {
                        generation: BinaryLeaseGeneration::Young,
                    },
                )?,
                old_words: 0,
                young_leases: self.young_leases.checked_add(self.old_leases).ok_or(
                    B5RelocationRejection::BinaryVHeapAccountingOverflow {
                        generation: BinaryLeaseGeneration::Young,
                    },
                )?,
                old_leases: 0,
            }),
        }
    }
}

#[derive(Clone)]
struct B5Reachability {
    young_object_starts: BuildVec<u8>,
    old_object_starts: BuildVec<u8>,
    descriptors: BuildVec<u8>,
    minor_cold: Option<collection::YoungColdMarks>,
    binary_policy_credit: [usize; 2],
    binary_policy_charge: [usize; 2],
    young_binary_policy_survivors: usize,
    binary_charge_descriptor_start: usize,
    binary_vheap: B5BinaryVHeapScan,
    young_binary_survivors: B5BinaryVHeapScan,
}

impl B5Reachability {
    fn object_marks_mut(&mut self, space: DirectSpace) -> &mut [u8] {
        match space {
            DirectSpace::Young => &mut self.young_object_starts,
            DirectSpace::Old => &mut self.old_object_starts,
        }
    }

    fn object_marks(&self, space: DirectSpace) -> &[u8] {
        match space {
            DirectSpace::Young => &self.young_object_starts,
            DirectSpace::Old => &self.old_object_starts,
        }
    }
}

#[derive(Default)]
struct B5RelocationWork {
    roots_rewritten: usize,
    interior_words_rewritten: usize,
    direct_references_rewritten: usize,
    cold_references_validated: usize,
}

struct PreparedB5Relocation {
    draft: B5Draft,
    roots: Box<[ExecutionWord]>,
    report: B5RelocationReport,
    retirement: B5RetirementPlan,
}

struct PreparedB5CollectionTrace {
    generation: RegionOwnerGeneration,
    descriptor: CanonicalDescriptor,
    mode: B5CollectionMode,
    reachability: B5Reachability,
    excluded: RegionSetCollectionExcludedReachability,
    excluded_full_binary_policy_words: usize,
    // Exact source projections retained as scalars after admission. Collection
    // sizing keeps every marked family charge; committed occupancy keeps the
    // existing ordinary census families.
    marked_geometry: Option<B5MarkedCollectionGeometry>,
    retained_fragment_starts: Vec<u8>,
    retained_fragment_cold: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct B5MarkedCollectionGeometry {
    // Full collection-accounting projection used by limits and sizing.
    marked_heap_words: RegionSetHeapWordObservation,
    // Exact committed semantic occupancy.
    ordinary_heap_words: RegionSetHeapWordObservation,
    destination_young_words: usize,
}

enum PreparedB5CollectionAttempt {
    Ready(PreparedB5Collection),
    Deferred(PreparedB5CollectionTrace),
}

/// A one-use original collection trace awaiting admission. It holds only
/// validated coordinates and planning scratch, never a second heap owner.
/// The original complete roots must remain retained until it is consumed.
#[doc(hidden)]
pub struct RegionSetDeferredCollection {
    identity: RegionRootScanIdentity,
    kind: RegionSetCollectionKind,
    roots: Box<[ExecutionWord]>,
    trace: Option<PreparedB5CollectionTrace>,
}

impl core::fmt::Debug for RegionSetDeferredCollection {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("RegionSetDeferredCollection")
            .field("identity", &self.identity)
            .field("root_count", &self.roots.len())
            .finish_non_exhaustive()
    }
}

enum PreparedB5CollectionCandidate {
    Replacement(RegionSetOwner),
    GrowingMinor {
        candidate: RegionSetOwner,
        minor: PreparedB5Minor,
    },
    RetainedMinor {
        destination: collection::RetainedYoungCollectionDraft,
        minor: PreparedB5Minor,
    },
}

enum PreparedB5MinorDestination {
    Growing(RegionSetOwner),
    Retained(collection::RetainedYoungCollectionDraft),
}

struct PreparedB5Collection {
    candidate: PreparedB5CollectionCandidate,
    roots: Vec<ExecutionWord>,
    report: B5CollectionReport,
    retirement: B5RetirementPlan,
    retained_fragment_spans: Box<[RegionSetLiteralAreaFragmentSpan]>,
}

struct PreparedB5Minor {
    descriptor: CanonicalDescriptor,
    retained_young: Option<(usize, usize)>,
    promoted_words: Vec<ObjectStorageWord>,
    promoted_starts: Vec<DirectStartMetadata>,
    cold_word_patches: Vec<PreparedB5MinorColdWordPatch>,
    slot_updates: Vec<PreparedB5MinorSlotUpdate>,
    dead_slots: Vec<(usize, DescriptorSlotGeneration)>,
}

struct PreparedB5MinorColdPatches {
    word_patches: Vec<PreparedB5MinorColdWordPatch>,
    slot_updates: Vec<PreparedB5MinorSlotUpdate>,
    dead_slots: Vec<(usize, DescriptorSlotGeneration)>,
}

#[derive(Clone, Copy)]
struct PreparedB5MinorColdWordPatch {
    slot: usize,
    child: usize,
    word: ExecutionWord,
}

#[derive(Clone, Copy)]
struct PreparedB5MinorSlotUpdate {
    slot: usize,
    age: HeapObjectAge,
    placement: HeapObjectPlacement,
    binary_generation: Option<BinaryLeaseGeneration>,
    settle_magic: bool,
}

struct PreparedFragmentHeapCopy {
    candidate: RegionSetOwner,
    existing_roots: Box<[ExecutionWord]>,
    exported_roots: Box<[ExecutionWord]>,
    imported_binary_vheap: B5BinaryVHeapScan,
    replacement_young_binary_words: usize,
    replacement_old_binary_words: usize,
    retirement: B5RetirementPlan,
    imported_allocation_words: usize,
    placement: HeapObjectPlacement,
    match_lease_pins: smallvec::SmallVec<[usize; 1]>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "transaction-local copy plan avoids an extra heap allocation on nonmoving tails"
)]
enum PreparedFragmentCopy {
    Replacement(PreparedFragmentHeapCopy),
    DirectGraphAppend(PreparedDirectFragmentAppend),
}

struct PreparedDirectFragmentAppend {
    tail: PreparedTermBuildTail<'static>,
    starts: Box<[DirectStartShape]>,
    private_map_starts: Box<[usize]>,
    exported_roots: Box<[ExecutionWord]>,
    binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    imported_binary_vheap: B5BinaryVHeapScan,
    replacement_young_binary_words: usize,
    imported_allocation_words: usize,
    match_lease_pins: smallvec::SmallVec<[usize; 1]>,
}

struct MultiFragmentHeapCopySuccess {
    owner: RegionSetOwner,
    existing_roots: Box<[ExecutionWord]>,
    exported_roots: Box<[ExecutionWord]>,
    cohort_outputs: Option<RegionSetTermBuildOutputs>,
    source_root_counts: Box<[usize]>,
    imported_binary_vheap: B5BinaryVHeapScan,
    replacement_young_binary_words: usize,
    replacement_old_binary_words: usize,
    retirement_incident: Option<B5RetirementIncident>,
    imported_allocation_words: usize,
    literal_area_admissions: Vec<ResidentLiteralAreaAdmission>,
    placed_in_fragment: bool,
    fragment_span: Option<RegionSetLiteralAreaFragmentSpan>,
}

struct MultiFragmentHeapCopyFailure {
    owner: RegionSetOwner,
    rejection: FragmentHeapCopyRejection,
    retirement_incident: Option<B5RetirementIncident>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "transaction-local plans retain allocator custody without another allocation"
)]
enum MultiFragmentOutputPlan {
    ExportSelectedRoots {
        expected: usize,
        incoming_message_copy: Option<IncomingOwnedMessageCopy>,
    },
    ImportedTermBuild {
        roles: Box<[PreparedImportedTermBuildRole]>,
        plan: PreparedGraphTermBuild,
    },
    GetMapElements(GetMapElementsBuildPlan),
}

enum GetMapElementsBuildRoot {
    Resident { root_ordinal: usize },
    Imported(PersistentMapPairBuildRoot),
}

#[expect(
    dead_code,
    reason = "payload is shown through Debug diagnostics and never read by code"
)]
enum PendingGetMapElementsBuildRoot {
    Resident { pin_ordinal: usize },
    Imported(PendingPersistentMapPairRoot),
}

struct GetMapElementsBuildPlan {
    roots: Box<[GetMapElementsBuildRoot]>,
}

enum PersistentMapPairBuildRoot {
    Inline(ExecutionWord),
    Fragment { source: usize, root: usize },
}

enum PendingPersistentMapPairRoot {
    Inline(ExecutionWord),
    Fragment(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
enum OwnedTermImportBatchFaultPoint {
    BeforeOutputScratch,
    BeforeSourceTransitScratch,
    BeforeSourceAdmission(usize),
    AfterSourcePlan(usize),
    AfterCumulativeLayout,
    Copy(FragmentHeapCopyFaultPoint),
}

#[derive(Default)]
struct OwnedTermImportBatchFaultSelector {
    #[cfg(test)]
    selected: Option<OwnedTermImportBatchFaultPoint>,
}

impl OwnedTermImportBatchFaultSelector {
    #[cfg(test)]
    const fn selected(point: OwnedTermImportBatchFaultPoint) -> Self {
        Self {
            selected: Some(point),
        }
    }

    fn check(
        &self,
        #[cfg_attr(not(test), allow(unused_variables))] point: OwnedTermImportBatchFaultPoint,
    ) -> Result<(), FragmentHeapCopyRejection> {
        #[cfg(test)]
        if self.selected == Some(point) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        Ok(())
    }

    fn copy_selector(&self) -> FragmentHeapCopyFaultSelector {
        #[cfg(test)]
        if let Some(OwnedTermImportBatchFaultPoint::Copy(point)) = self.selected {
            return FragmentHeapCopyFaultSelector::selected(point);
        }
        FragmentHeapCopyFaultSelector::default()
    }
}

struct PreparedRegionSetTermBuild {
    cohort_outputs: Option<RegionSetTermBuildOutputs>,
    candidate: RegionSetOwner,
    existing_roots: Box<[ExecutionWord]>,
    exported_root: ExecutionWord,
    fragment_words: usize,
    fragment_span: Option<RegionSetLiteralAreaFragmentSpan>,
    constructed_objects: usize,
    constructed_words: usize,
    allocation_words: usize,
    replacement_young_binary_words: usize,
    replacement_old_binary_words: usize,
    retirement: B5RetirementPlan,
    active_writable_alias: Option<PreparedActiveWritableAlias>,
    match_lease_pins: smallvec::SmallVec<[usize; 1]>,
}

#[derive(Clone)]
struct B5RetirementPlan {
    publication: PublicationTargetReceipt,
    #[cfg(feature = "test-observability")]
    requested_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum B5RetirementIncident {
    Descriptor(usize),
    FragmentSource,
    StagedDestination,
}

const COLLECTION_UNMAPPED: usize = usize::MAX;

struct DirectCollectionPlan {
    source_space: DirectSpace,
    source_start: usize,
    source_end: usize,
    destination_by_source_start: Vec<usize>,
    destination_starts: Vec<DirectStartMetadata>,
    live_spans: Vec<(usize, usize)>,
    destination_space: DirectSpace,
    destination_offset: usize,
    live_words: usize,
    fragment_words: usize,
    live_objects: usize,
}

struct ColdCollectionPlan {
    minor: Option<collection::YoungColdDestinations>,
    destination_by_source_slot: Vec<usize>,
    destination_generations: Vec<DescriptorSlotGeneration>,
    record_kinds: Vec<DescriptorRecordKind>,
}

struct B5CollectionPlan {
    young_survivors: DirectCollectionPlan,
    young_allocations: DirectCollectionPlan,
    retained_fragments: Option<DirectCollectionPlan>,
    old: DirectCollectionPlan,
    cold: ColdCollectionPlan,
    mode: B5CollectionMode,
    literal_release: Option<LiteralReleaseSelection>,
    literal_area_forwarding: collection::LiteralAreaForwarding,
    preserve_old: bool,
    retain_young: bool,
    retained_fragment_cold: Vec<u8>,
}

struct LiteralReleaseSelection {
    area: ResidentLiteralArea,
    cold: Vec<u8>,
    // Candidate validation only. The release commit does not settle binary
    // vheap policy credit; that remains with the next ordinary Full GC.
    binary_vheap: B5BinaryVHeapScan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum B5CollectionMode {
    Preserve,
    Minor,
    Full,
    Hibernate,
}

/// Selected production collection transition for one stopped process heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetCollectionKind {
    /// Preserve old space and promote every reachable young object into it.
    Minor,
    /// Rebuild every reachable object into fresh young space.
    Full,
    /// Rebuild every reachable object into exact fresh young space.
    Hibernate,
}

impl From<RegionSetCollectionKind> for B5CollectionMode {
    fn from(kind: RegionSetCollectionKind) -> Self {
        match kind {
            RegionSetCollectionKind::Minor => Self::Minor,
            RegionSetCollectionKind::Full => Self::Full,
            RegionSetCollectionKind::Hibernate => Self::Hibernate,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum DirectStartShape {
    Vacant = 0,
    Interior = 1,
    Boxed = 2,
    Cons = 3,
}

impl DirectStartShape {
    #[inline]
    fn from_bits(bits: u8) -> Result<Self, B5ProjectionRejection> {
        match bits {
            0 => Ok(Self::Vacant),
            1 => Ok(Self::Interior),
            2 => Ok(Self::Boxed),
            3 => Ok(Self::Cons),
            _ => unreachable!("two packed bits cover every start shape"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectStartMetadata {
    shape: DirectStartShape,
    placement: HeapObjectPlacement,
    private_map_allocation: bool,
}

#[derive(Clone, Copy)]
struct DirectAllocationCoordinate {
    space: DirectSpace,
    index: usize,
    metadata: DirectStartMetadata,
}

impl DirectStartMetadata {
    #[inline]
    fn allocated(shape: DirectStartShape, placement: HeapObjectPlacement) -> Self {
        Self {
            shape,
            placement: if matches!(shape, DirectStartShape::Boxed | DirectStartShape::Cons) {
                placement
            } else {
                HeapObjectPlacement::Heap
            },
            private_map_allocation: false,
        }
    }

    #[inline]
    fn heap(shape: DirectStartShape) -> Self {
        Self {
            shape,
            placement: HeapObjectPlacement::Heap,
            private_map_allocation: false,
        }
    }

    #[inline]
    fn private_map_allocation(shape: DirectStartShape, placement: HeapObjectPlacement) -> Self {
        Self {
            shape,
            placement,
            private_map_allocation: true,
        }
    }

    #[inline]
    fn bits(self) -> u8 {
        self.shape as u8
            | ((self.placement == HeapObjectPlacement::Fragment) as u8) << 2
            | (self.private_map_allocation as u8) << 3
    }

    #[inline]
    fn from_bits(bits: u8) -> Result<Self, B5ProjectionRejection> {
        let shape = DirectStartShape::from_bits(bits & 0b11)?;
        let private_map_allocation = bits & 0b1000 != 0;
        let placement = if bits & 0b0100 == 0 {
            HeapObjectPlacement::Heap
        } else {
            if !matches!(shape, DirectStartShape::Boxed | DirectStartShape::Cons) {
                return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
            }
            HeapObjectPlacement::Fragment
        };
        if private_map_allocation
            && !matches!(shape, DirectStartShape::Boxed | DirectStartShape::Cons)
        {
            return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
        }
        Ok(Self {
            shape,
            placement,
            private_map_allocation,
        })
    }
}

#[cfg(test)]
struct FreshDirectInput {
    words: Box<[ObjectStorageWord]>,
    starts: Box<[DirectStartShape]>,
    capacity: usize,
}

#[cfg(test)]
impl FreshDirectInput {
    fn empty() -> Self {
        Self {
            words: Box::new([]),
            starts: Box::new([]),
            capacity: 0,
        }
    }

    fn len(&self) -> usize {
        self.words.len()
    }

    fn capacity(&self) -> usize {
        self.capacity
    }
}

#[cfg(test)]
struct FreshB5Input {
    young: FreshDirectInput,
    old: FreshDirectInput,
    resident_descriptors: Box<[Option<ResidentDescriptorInput>]>,
    descriptor_capacity: usize,
}

#[cfg(test)]
impl FreshB5Input {
    fn empty() -> Self {
        Self {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        }
    }

    fn is_header_only(&self) -> bool {
        self.young.capacity() == 0 && self.old.capacity() == 0 && self.descriptor_capacity == 0
    }

    fn descriptor_len(&self) -> Result<usize, B5BuildRejection> {
        Ok(self.resident_descriptors.len())
    }

    fn validate_external_domains(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<(), B5BuildRejection> {
        for (index, input) in self.resident_descriptors.iter().enumerate() {
            let input = input
                .as_ref()
                .ok_or(B5BuildRejection::MissingDescriptorInput)?;
            if let ResidentDescriptorInput::MagicRef(descriptor) = input {
                descriptor.get().validate_lease(lease).map_err(|_| {
                    B5BuildRejection::ForeignInternalMagicRef {
                        one_based_slot: index + 1,
                    }
                })?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct DescriptorRecordPlan {
    kind: DescriptorRecordKind,
    index: usize,
}

struct ColdSlotAppendPlan {
    indices: smallvec::SmallVec<[usize; 1]>,
    cold_len: usize,
}

fn prepare_cold_slot_append(
    source: &LiveB5Source<'_>,
    count: usize,
) -> Result<Option<ColdSlotAppendPlan>, B5BuildRejection> {
    let core = source.core;
    let reused = count.min(core.free_cold_slots.len());
    let appended = count - reused;
    if appended
        > core
            .descriptor
            .cold_capacity
            .saturating_sub(core.cold.len())
    {
        return Ok(None);
    }
    let cold_len = core
        .cold
        .len()
        .checked_add(appended)
        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
    let mut indices = smallvec::SmallVec::<[usize; 1]>::new();
    indices
        .try_reserve_exact(count)
        .map_err(|_| B5BuildRejection::AllocationFailure)?;
    for offset in 0..reused {
        let free_index = core.free_cold_slots[core.free_cold_slots.len() - 1 - offset] as usize;
        if !core.cold_is_vacant(free_index) {
            return Err(B5BuildRejection::MissingDescriptorInput);
        }
        indices.push(free_index);
    }
    indices.extend(core.cold.len()..cold_len);
    Ok(Some(ColdSlotAppendPlan { indices, cold_len }))
}

struct B5LayoutPlan {
    descriptor: Option<CanonicalDescriptor>,
    records: Box<[DescriptorRecordPlan]>,
}

impl B5LayoutPlan {
    #[cfg(test)]
    fn prepare(input: &FreshB5Input) -> Result<Self, B5BuildRejection> {
        validate_direct_input(&input.young, DirectSpace::Young)?;
        validate_direct_input(&input.old, DirectSpace::Old)?;
        let descriptor_len = input.descriptor_len()?;
        if descriptor_len > input.descriptor_capacity {
            return Err(B5BuildRejection::ColdLengthExceedsCapacity {
                len: descriptor_len,
                capacity: input.descriptor_capacity,
            });
        }
        if input.descriptor_capacity > MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize {
            return Err(B5BuildRejection::ColdSlotLimitExceeded(
                input.descriptor_capacity,
            ));
        }

        let descriptor = (!input.is_header_only()).then_some(CanonicalDescriptor {
            young_len: input.young.len(),
            young_fragment_words: 0,
            young_survivor_words: 0,
            young_capacity: input.young.capacity(),
            old_len: input.old.len(),
            old_capacity: input.old.capacity(),
            cold_len: descriptor_len,
            cold_capacity: input.descriptor_capacity,
        });
        let mut kinds = Vec::new();
        kinds
            .try_reserve_exact(descriptor_len)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        for input in &input.resident_descriptors {
            kinds.push(
                input
                    .as_ref()
                    .ok_or(B5BuildRejection::MissingDescriptorInput)?
                    .kind(),
            );
        }
        Self::prepare_descriptor(descriptor, &kinds)
    }

    fn prepare_descriptor(
        descriptor: Option<CanonicalDescriptor>,
        kinds: &[DescriptorRecordKind],
    ) -> Result<Self, B5BuildRejection> {
        if let Some(descriptor) = descriptor {
            validate_canonical_descriptor_for_build(descriptor)?;
            if descriptor.cold_len != kinds.len() {
                return Err(B5BuildRejection::MissingDescriptorInput);
            }
        } else if !kinds.is_empty() {
            return Err(B5BuildRejection::MissingDescriptorInput);
        }
        let mut records = Vec::new();
        records
            .try_reserve_exact(kinds.len())
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        for (index, &kind) in kinds.iter().enumerate() {
            records.push(DescriptorRecordPlan { kind, index });
        }
        Ok(Self {
            descriptor,
            records: finish_exact_box(records, kinds.len())
                .map_err(|_| B5BuildRejection::AllocationFailure)?,
        })
    }
}

#[inline(always)]
fn qualified_direct_coord(
    core: &RegionSetCore,
    reference: DirectReference,
    location: RelocationWordLocation,
) -> Result<(DirectSpace, usize, DirectKind), B5RelocationRejection> {
    let address = usize::try_from(reference.address())
        .map_err(|_| B5RelocationRejection::DirectOutsideOwner { location })?;
    let expected = match reference.kind() {
        DirectKind::Boxed => DirectStartShape::Boxed,
        DirectKind::Cons => DirectStartShape::Cons,
    };
    for space in [DirectSpace::Young, DirectSpace::Old] {
        let direct = core.direct(space);
        let Some(delta) = direct.byte_offset(address) else {
            continue;
        };
        if !delta.is_multiple_of(size_of::<ObjectStorageWord>()) {
            return Err(B5RelocationRejection::DirectNotExactStart { location });
        }
        let index = delta / size_of::<ObjectStorageWord>();
        let metadata = direct.start(index)?;
        let observed = metadata.shape;
        if observed != expected {
            if observed == DirectStartShape::Interior || observed == DirectStartShape::Vacant {
                return Err(B5RelocationRejection::DirectNotExactStart { location });
            }
            return Err(B5RelocationRejection::DirectShapeMismatch { location });
        }
        if metadata.private_map_allocation {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        return Ok((space, index, reference.kind()));
    }
    Err(B5RelocationRejection::DirectOutsideOwner { location })
}

struct LiveB5Source<'owner> {
    core: &'owner RegionSetCore,
    descriptor: CanonicalDescriptor,
    // A segment keeps the matching domain alive for this source loan.
    domain_pinned: bool,
}

impl<'owner> LiveB5Source<'owner> {
    fn open(owner: &'owner RegionSetOwner) -> Result<Self, B5RelocationRejection> {
        Self::open_region_set_detach(owner)
    }

    fn from_core(core: &'owner RegionSetCore) -> Result<Self, B5RelocationRejection> {
        core.validate_geometry()?;
        Ok(Self {
            core,
            descriptor: core.descriptor,
            domain_pinned: false,
        })
    }

    #[inline]
    fn from_qualified_core(core: &'owner RegionSetCore) -> Self {
        Self {
            core,
            descriptor: core.descriptor,
            domain_pinned: true,
        }
    }

    #[inline]
    fn open_detach_in(
        owner: &'owner RegionSetOwner,
        qualified_core: Option<&'owner RegionSetCore>,
    ) -> Result<Self, B5RelocationRejection> {
        match qualified_core {
            Some(core) => Ok(Self::from_qualified_core(core)),
            None => Self::open_region_set_detach(owner),
        }
    }

    fn open_region_set_detach(
        owner: &'owner RegionSetOwner,
    ) -> Result<Self, B5RelocationRejection> {
        #[cfg(feature = "test-observability")]
        crate::storage_access_observation::note_source_opening();
        let core = owner.live_header()?;
        core.validate_geometry()?;
        Ok(Self {
            core,
            descriptor: core.descriptor,
            domain_pinned: false,
        })
    }

    fn literal_origin_for_fragment(
        fragment: &FragmentHeapCopySource,
        root: ResolvedFragmentRoot,
    ) -> Option<(&ImmutableLiteralSourceOrigin, ResolvedFragmentRoot)> {
        // Internal PID and Port are BEAM immediates. Their private B5 packing
        // records cannot retain a pointer into a literal area or select its
        // release Major. The existing local-payload validator distinguishes
        // them from manifest-joined external identities, which remain boxed.
        if matches!(
            root.shape(),
            FragmentObjectShape::Pid | FragmentObjectShape::Port
        ) && fragment.storage().identity_projection(root).is_ok()
        {
            return None;
        }
        if let Some(origin) = fragment.immutable_literal_source_origin() {
            // A table-value role supersedes any older detached provenance in
            // its backing. Retirement cannot reveal that former origin again.
            return fragment
                .can_borrow_literal_origin(origin)
                .then_some((origin, root));
        }
        let entries = fragment.detached_module_literal_origins();
        // Direct scans win for small origin vectors; measured imports cross
        // over to binary search above this bound without another index.
        const DIRECT_SCAN_ORIGIN_LIMIT: usize = 64;
        if entries.len() <= DIRECT_SCAN_ORIGIN_LIMIT {
            return entries
                .iter()
                .find(|entry| {
                    entry.detached_root == root.root_location()
                        && fragment.can_borrow_literal_origin(&entry.origin)
                })
                .map(|entry| (&entry.origin, entry.source_root));
        }
        let index = entries
            .binary_search_by_key(&root.root_location().same_backing_selector(), |entry| {
                entry.detached_root.same_backing_selector()
            })
            .ok()?;
        let entry = &entries[index];
        fragment
            .can_borrow_literal_origin(&entry.origin)
            .then_some((&entry.origin, entry.source_root))
    }

    fn lookup_literal_area_coordinate_charging(
        &self,
        vm: &crate::vm_identity::VmIdentityDomain,
        fragment: &FragmentHeapCopySource,
        root: ResolvedFragmentRoot,
        mut charge: impl FnMut(usize),
    ) -> Result<Option<LiteralResidentCoordinate>, FragmentHeapCopyRejection> {
        charge(
            fragment
                .detached_module_literal_origins()
                .len()
                .saturating_add(1)
                .saturating_mul(128),
        );
        let Some((origin, source_root)) = Self::literal_origin_for_fragment(fragment, root) else {
            return Ok(None);
        };
        if !origin.belongs_to_vm(vm) {
            return Err(FragmentHeapCopyRejection::Admission(
                FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
            ));
        }
        let Some(area) = fragment
            .literal_area_for_origin(origin)
            .filter(|area| area.contains_public_root(source_root))
        else {
            return Ok(None);
        };
        let Some(slot) = self.lookup_literal_area_slot(area)? else {
            return Ok(None);
        };
        let word = area
            .external_word_for_root(slot, source_root)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
        let DecodedExecutionWord::External(reference) = word
            .decode()
            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
        else {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        };
        Ok(Some(LiteralResidentCoordinate::Cold {
            kind: reference.kind(),
            slot: reference.owner_slot(),
            offset: reference.word_offset(),
        }))
    }

    fn lookup_literal_area_slot(
        &self,
        area: &ResidentLiteralArea,
    ) -> Result<Option<u32>, FragmentHeapCopyRejection> {
        self.core.lookup_literal_area_slot(area)
    }

    fn lookup_planned_literal_origin(
        vm: &crate::vm_identity::VmIdentityDomain,
        fragment: &FragmentHeapCopySource,
        root: ResolvedFragmentRoot,
        previous: (&[FragmentHeapCopySource], &[FragmentCopyPlan]),
    ) -> Result<Option<LiteralResidentCoordinate>, FragmentHeapCopyRejection> {
        let Some((origin, source_root)) = Self::literal_origin_for_fragment(fragment, root) else {
            return Ok(None);
        };
        if !origin.belongs_to_vm(vm) {
            return Err(FragmentHeapCopyRejection::Admission(
                FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
            ));
        }
        if previous.0.len() != previous.1.len() {
            return Err(FragmentHeapCopyRejection::InvalidRoot);
        }
        for (prior_fragment, plan) in previous.0.iter().zip(previous.1) {
            for object in plan.objects() {
                let Some((prior_origin, prior_root)) =
                    Self::literal_origin_for_fragment(prior_fragment, object.root)
                else {
                    continue;
                };
                if source_root != prior_root || !origin.same_source(prior_origin) {
                    continue;
                }
                return Ok(Some(
                    object.reused.unwrap_or(match object.placement {
                        FragmentCopyPlacement::LocalPid { id, serial } => {
                            LiteralResidentCoordinate::LocalPid { id, serial }
                        }
                        FragmentCopyPlacement::EmptyTuple => LiteralResidentCoordinate::EmptyTuple,
                        FragmentCopyPlacement::Direct { index, kind } => {
                            LiteralResidentCoordinate::Direct {
                                space: DirectSpace::Young,
                                index,
                                kind,
                            }
                        }
                        FragmentCopyPlacement::Cold { zero_based_slot } => {
                            LiteralResidentCoordinate::Cold {
                                kind: ExternalKind::Boxed,
                                slot: u32::try_from(
                                    zero_based_slot
                                        .checked_add(1)
                                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                )
                                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                                offset: 0,
                            }
                        }
                        FragmentCopyPlacement::LiteralArea {
                            zero_based_slot,
                            root,
                        } => LiteralResidentCoordinate::Cold {
                            kind: match root.root_shape() {
                                FragmentRootShape::Boxed => ExternalKind::Boxed,
                                FragmentRootShape::Cons => ExternalKind::Cons,
                            },
                            slot: u32::try_from(
                                zero_based_slot
                                    .checked_add(1)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            )
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                            offset: root.word_offset(),
                        },
                    }),
                ));
            }
        }
        Ok(None)
    }

    fn record_kinds(&self) -> impl ExactSizeIterator<Item = DescriptorRecordKind> + '_ {
        self.core.cold.iter().map(|slot| slot.record.kind())
    }

    fn direct_root_word(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let metadata = self.start_metadata(space, index)?;
        if metadata.private_map_allocation {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                location: RelocationWordLocation::Direct { space, index },
            });
        }
        let kind = match metadata.shape {
            DirectStartShape::Cons => DirectKind::Cons,
            DirectStartShape::Boxed => DirectKind::Boxed,
            observed => {
                return Err(B5RelocationRejection::InvalidDirectStart {
                    space,
                    index,
                    observed,
                });
            }
        };
        let pointer = destination_direct_pointer(self.core, space, index)?;
        ExecutionWord::direct(pointer, kind).map_err(|error| {
            B5RelocationRejection::InvalidExecutionWord {
                location: RelocationWordLocation::Direct { space, index },
                error,
            }
        })
    }

    /// Use the same typed cold boundary for implicit Old roots and exact
    /// attached Fragment allocations. Binary leases and literal
    /// areas must never be manufactured as public External roots.
    fn cold_collection_root(
        &self,
        index: usize,
        age: HeapObjectAge,
        placement: Option<HeapObjectPlacement>,
    ) -> Result<Option<ImplicitOldColdRoot>, B5RelocationRejection> {
        let (slot, plan, record) = self.record_pointer(index)?;
        if plan.kind == DescriptorRecordKind::Vacant
            || slot.age != age
            || placement.is_some_and(|expected| slot.placement != expected)
        {
            return Ok(None);
        }
        let root = match plan.kind {
            DescriptorRecordKind::Vacant => unreachable!("vacant slots are not roots"),
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: the exact live slot and record kind select this
                // initialized lease for the immutable source loan.
                let descriptor = record.binary_lease();
                descriptor.validate_process_ownership()?;
                ImplicitOldColdRoot::BinaryLease(ValidatedBinaryLease {
                    root_identity: descriptor.owner().root_identity(),
                    writable_active: descriptor.writable_active(),
                    borrowed_immutable: descriptor.borrowed_immutable(),
                    slot_index: index,
                    slot_generation: slot.generation,
                    retained_words: descriptor.retained_words(),
                    policy_credited_words: descriptor.policy_credited_words(),
                    policy_charge_words: descriptor.policy_charge_words(),
                    generation: descriptor.generation(),
                    age: slot.age,
                })
            }
            DescriptorRecordKind::ResidentLiteralArea => {
                let _ = record.literal_area();
                ImplicitOldColdRoot::LiteralArea
            }
            _ => {
                let one_based_slot =
                    u32::try_from(index + 1).map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?;
                let word = ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0)
                    .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                        location: RelocationWordLocation::Root(0),
                        error,
                    })?;
                ImplicitOldColdRoot::Word(word)
            }
        };
        Ok(Some(root))
    }

    /// Prove the owner's term domain live, unless a segment already holds it.
    #[inline]
    fn ensure_domain_live(&self) -> Result<(), TermDomainClockRejection> {
        if self.domain_pinned {
            Ok(())
        } else {
            self.marker().validate_domain_liveness()
        }
    }

    fn marker(&self) -> &PublicationTargetMarker {
        &self.core.marker
    }

    fn retirement_plan(&self) -> B5RetirementPlan {
        B5RetirementPlan {
            publication: self.marker().pin_receipt(),
            #[cfg(feature = "test-observability")]
            requested_bytes: self.core.requested_bytes(),
        }
    }

    #[inline]
    fn word(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> Result<ObjectStorageWord, B5RelocationRejection> {
        self.core.direct(space).word(index).map_err(Into::into)
    }

    #[inline]
    fn start_metadata(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> Result<DirectStartMetadata, B5RelocationRejection> {
        self.core.direct(space).start(index).map_err(Into::into)
    }

    #[inline]
    fn start(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> Result<DirectStartShape, B5RelocationRejection> {
        self.start_metadata(space, index).map(|start| start.shape)
    }

    fn slot(&self, index: usize) -> Result<ColdDescriptorSlot, B5RelocationRejection> {
        self.record_pointer(index).map(|(slot, _, _)| slot)
    }

    // Old ordinary records retain their coordinates during Minor. Qualify the
    // public reference without projecting their cold payload or children.
    fn is_qualified_old_external(
        &self,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<bool, B5RelocationRejection> {
        let index = usize::try_from(reference.owner_slot() - 1)
            .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
        let cold = self
            .core
            .cold
            .get(index)
            .filter(|_| index < self.descriptor.cold_len)
            .ok_or(B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
        if cold.age != HeapObjectAge::Old {
            return Ok(false);
        }
        match cold.record.kind() {
            DescriptorRecordKind::ResidentLiteralArea => {
                self.literal_area_binding(reference, location)?;
            }
            DescriptorRecordKind::Vacant => {
                return Err(B5RelocationRejection::ExternalSlotOutOfBounds { location });
            }
            DescriptorRecordKind::ResidentBinaryLease => {
                return Err(B5RelocationRejection::BinaryLeaseEscaped { location });
            }
            _ => {
                if reference.kind() != ExternalKind::Boxed {
                    return Err(B5RelocationRejection::ExternalShapeMismatch { location });
                }
                if reference.word_offset() != 0 {
                    return Err(B5RelocationRejection::ExternalOffsetNotRoot {
                        location,
                        offset: reference.word_offset(),
                    });
                }
            }
        }
        Ok(true)
    }

    fn record_pointer(
        &self,
        index: usize,
    ) -> Result<(ColdDescriptorSlot, DescriptorRecordPlan, &'owner ColdRecord), B5RelocationRejection>
    {
        if index >= self.descriptor.cold_len {
            return Err(B5ProjectionRejection::SlotOutOfBounds.into());
        }
        let record = self
            .core
            .cold
            .get(index)
            .ok_or(B5ProjectionRejection::SlotOutOfBounds)?;
        let kind = record.record.kind();
        let slot = ColdDescriptorSlot {
            generation: record.generation,
            age: record.age,
            placement: record.placement,
        };
        Ok((slot, DescriptorRecordPlan { kind, index }, &record.record))
    }

    fn young_range_is_vacant(
        &self,
        start: usize,
        end: usize,
    ) -> Result<bool, B5RelocationRejection> {
        if start > end || end > self.descriptor.young_capacity {
            return Ok(false);
        }
        for index in start..end {
            if self.start(DirectSpace::Young, index)? != DirectStartShape::Vacant
                || !matches!(
                    self.word(DirectSpace::Young, index)?.decode_control(),
                    Ok(ObjectStorageControl::Uninitialized)
                )
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[inline]
    fn direct_coordinate(
        &self,
        reference: DirectReference,
        location: RelocationWordLocation,
    ) -> Result<(DirectSpace, usize, DirectKind), B5RelocationRejection> {
        qualified_direct_coord(self.core, reference, location)
    }

    #[inline]
    fn direct_allocation_coordinate(
        &self,
        reference: DirectReference,
        location: RelocationWordLocation,
    ) -> Result<DirectAllocationCoordinate, B5RelocationRejection> {
        let address = usize::try_from(reference.address())
            .map_err(|_| B5RelocationRejection::DirectOutsideOwner { location })?;
        for space in [DirectSpace::Young, DirectSpace::Old] {
            let Some(delta) = self.core.direct(space).byte_offset(address) else {
                continue;
            };
            if !delta.is_multiple_of(size_of::<ObjectStorageWord>()) {
                return Err(B5RelocationRejection::DirectNotExactStart { location });
            }
            let index = delta / size_of::<ObjectStorageWord>();
            let expected = match reference.kind() {
                DirectKind::Boxed => DirectStartShape::Boxed,
                DirectKind::Cons => DirectStartShape::Cons,
            };
            let metadata = self.start_metadata(space, index)?;
            let observed = metadata.shape;
            if observed == DirectStartShape::Interior || observed == DirectStartShape::Vacant {
                return Err(B5RelocationRejection::DirectNotExactStart { location });
            }
            if observed != expected {
                return Err(B5RelocationRejection::DirectShapeMismatch { location });
            }
            return Ok(DirectAllocationCoordinate {
                space,
                index,
                metadata,
            });
        }
        Err(B5RelocationRejection::DirectOutsideOwner { location })
    }

    fn literal_area_binding(
        &self,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<(ColdDescriptorSlot, &'owner ResidentLiteralArea), B5RelocationRejection> {
        let (slot, area, root) = self.literal_area_binding_parts(reference, location)?;
        if !area.contains_public_root(root) {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        Ok((slot, area))
    }

    fn literal_area_private_map_binding(
        &self,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<(ColdDescriptorSlot, &'owner ResidentLiteralArea), B5RelocationRejection> {
        let (slot, area, root) = self.literal_area_binding_parts(reference, location)?;
        if !area
            .fragment_storage()
            .is_private_map_allocation(root)
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
        {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        Ok((slot, area))
    }

    fn literal_area_map_binding(
        &self,
        reference: ExternalReference,
        kind: DirectMapAllocationKind,
        location: RelocationWordLocation,
    ) -> Result<(ColdDescriptorSlot, &'owner ResidentLiteralArea), B5RelocationRejection> {
        match kind {
            DirectMapAllocationKind::FlatMap { .. } | DirectMapAllocationKind::HamtHead { .. } => {
                self.literal_area_binding(reference, location)
            }
            DirectMapAllocationKind::Bitmap { .. }
            | DirectMapAllocationKind::Leaf
            | DirectMapAllocationKind::Collision { .. } => {
                self.literal_area_private_map_binding(reference, location)
            }
        }
    }

    pub(super) fn literal_area_binding_parts(
        &self,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<
        (
            ColdDescriptorSlot,
            &'owner ResidentLiteralArea,
            ResolvedFragmentRoot,
        ),
        B5RelocationRejection,
    > {
        let index = usize::try_from(
            reference
                .owner_slot()
                .checked_sub(1)
                .ok_or(B5RelocationRejection::ExternalSlotOutOfBounds { location })?,
        )
        .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
        if index >= self.descriptor.cold_len {
            return Err(B5RelocationRejection::ExternalSlotOutOfBounds { location });
        }
        let (slot, plan, record) = self.record_pointer(index)?;
        if plan.kind != DescriptorRecordKind::ResidentLiteralArea
            || record.kind() != DescriptorRecordKind::ResidentLiteralArea
        {
            return Err(B5RelocationRejection::ExternalShapeMismatch { location });
        }
        let area = record.literal_area();
        let root = area.resolve_external_root(reference).ok_or(
            B5RelocationRejection::ExternalOffsetNotRoot {
                location,
                offset: reference.word_offset(),
            },
        )?;
        Ok((slot, area, root))
    }

    fn validate_external(
        &self,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<(), B5RelocationRejection> {
        self.with_validated_external(reference, location, |_, _, _| ())
    }

    fn with_validated_external<R>(
        &self,
        reference: ExternalReference,
        location: RelocationWordLocation,
        consume: impl FnOnce(ColdDescriptorSlot, DescriptorRecordPlan, &'owner ColdRecord) -> R,
    ) -> Result<R, B5RelocationRejection> {
        let index = usize::try_from(reference.owner_slot() - 1)
            .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
        if index >= self.descriptor.cold_len {
            return Err(B5RelocationRejection::ExternalSlotOutOfBounds { location });
        }
        let (slot, plan, record) = self.record_pointer(index)?;
        let literal_area = plan.kind == DescriptorRecordKind::ResidentLiteralArea;
        if reference.kind() != ExternalKind::Boxed
            && !(literal_area && reference.kind() == ExternalKind::Cons)
        {
            return Err(B5RelocationRejection::ExternalShapeMismatch { location });
        }
        if reference.word_offset() != 0 && plan.kind != DescriptorRecordKind::ResidentLiteralArea {
            return Err(B5RelocationRejection::ExternalOffsetNotRoot {
                location,
                offset: reference.word_offset(),
            });
        }
        match plan.kind {
            DescriptorRecordKind::Vacant => {
                return Err(B5RelocationRejection::ExternalSlotOutOfBounds { location });
            }
            DescriptorRecordKind::ResidentBigInt => {
                // SAFETY: the trusted slot kind and exact record plan select
                // the concrete initialized payload.
                let payload = record.big_int();
                if self.domain_pinned {
                    debug_assert!(payload.validate().is_ok());
                } else {
                    payload
                        .validate()
                        .map_err(DescriptorPayloadRejection::BigInt)?;
                }
            }
            DescriptorRecordKind::ResidentRef => {
                // SAFETY: same trusted concrete-record premise. Borrowing the
                // typed identity proves that its retained lease remains live.
                let _ = record.reference();
            }
            DescriptorRecordKind::ResidentMagicRef => {
                // SAFETY: same trusted concrete-record premise. Validation
                // rechecks any Internal identity against the live B5 marker;
                // External identity leases remain self-contained.
                let payload = record.magic_ref();
                if self.domain_pinned {
                    debug_assert!(payload.validate_marker(self.marker()).is_ok());
                } else {
                    payload
                        .validate_marker(self.marker())
                        .map_err(DescriptorPayloadRejection::MagicRef)?;
                }
            }
            DescriptorRecordKind::ResidentFun => {
                // SAFETY: same trusted concrete-record premise.
                let payload = record.fun();
                if self.domain_pinned {
                    debug_assert!(payload.validate_marker(self.marker()).is_ok());
                } else {
                    payload.validate_marker(self.marker())?;
                }
            }
            DescriptorRecordKind::ResidentPort => {
                // SAFETY: same trusted concrete-record premise.
                let _ = record.port();
            }
            DescriptorRecordKind::ResidentResource => {
                // SAFETY: same trusted concrete-record premise. Borrowing the
                // complete descriptor keeps the exact resource Arc live.
                let _ = record.resource();
            }
            DescriptorRecordKind::ResidentPid => {
                // SAFETY: same trusted concrete-record premise.
                let _ = record.pid();
            }
            DescriptorRecordKind::ResidentLiteralArea => {
                let area = record.literal_area();
                let root = area.resolve_external_root(reference).ok_or(
                    B5RelocationRejection::ExternalOffsetNotRoot {
                        location,
                        offset: reference.word_offset(),
                    },
                )?;
                if !area.contains_public_root(root) {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
            }
            DescriptorRecordKind::ResidentBinaryLease => {
                return Err(B5RelocationRejection::BinaryLeaseEscaped { location });
            }
            DescriptorRecordKind::ResidentMatchContext => {
                self.project_match_context(index)?;
            }
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: the trusted slot kind and exact record plan select
                // the concrete initialized payload.
                let payload = record.native_record();
                if self.domain_pinned {
                    debug_assert!(payload.validate().is_ok());
                } else {
                    payload.validate()?;
                }
            }
        }
        Ok(consume(slot, plan, record))
    }

    fn project_match_context(
        &self,
        index: usize,
    ) -> Result<&ResidentMatchContextDescriptor, B5RelocationRejection> {
        let (_, plan, record) = self.record_pointer(index)?;
        if plan.kind != DescriptorRecordKind::ResidentMatchContext {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                location: RelocationWordLocation::Root(0),
            });
        }
        // SAFETY: record_pointer qualifies the initialized record extent and
        // the checked kind selects this complete typed cursor record. The
        // borrow cannot outlive this immutable source.
        let context = record.match_context();
        context
            .validate_cursor()
            .map_err(DescriptorPayloadRejection::MatchContext)?;
        Ok(context)
    }

    fn validate_binary_window(
        &self,
        space: DirectSpace,
        index: usize,
        header: crate::execution_word::ObjectHeader,
    ) -> Result<ValidatedBinaryWindow, B5RelocationRejection> {
        self.validate_binary_window_with_lease(space, index, header)
            .map(|(window, _)| window)
    }

    // A Young window can retain an Old support lease. Its admitted window
    // already owns the payload proof, while Minor keeps the exact slot and
    // generation unchanged and need not inspect the Old backing again.
    fn validate_collection_binary_window(
        &self,
        space: DirectSpace,
        index: usize,
        header: crate::execution_word::ObjectHeader,
        young_only: bool,
    ) -> Result<CollectionBinaryWindow, B5RelocationRejection> {
        if young_only && space == DirectSpace::Young {
            let payload = usize::try_from(header.payload_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            let end = index
                .checked_add(1)
                .and_then(|n| n.checked_add(payload))
                .filter(|end| *end <= self.descriptor.young_len)
                .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
            if payload >= 2 {
                let mode = self.word(space, index + 1)?.raw();
                let active = matches!(
                    mode,
                    BINARY_WINDOW_ACTIVE_WRITABLE | BINARY_WINDOW_TEMP_INLINE
                );
                if matches!(mode, BINARY_WINDOW_LEASED | BINARY_WINDOW_MATCH_BACKING) || active {
                    let expected_payload = if mode == BINARY_WINDOW_TEMP_INLINE {
                        fresh_inline_writer_words(self.word(space, index + 2)?.raw())
                            .and_then(|words| words.checked_sub(1))
                            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?
                    } else if active {
                        6
                    } else {
                        5
                    };
                    if payload != expected_payload {
                        return Err(DescriptorPayloadRejection::BinaryWindow(
                            BinaryWindowPayloadRejection::WrongPayloadWords,
                        )
                        .into());
                    }
                    for field_index in index + 1..end {
                        let observed = self.start(space, field_index)?;
                        if observed != DirectStartShape::Interior {
                            return Err(B5RelocationRejection::InvalidDirectStart {
                                space,
                                index: field_index,
                                observed,
                            });
                        }
                    }
                    let bit_len = self.word(space, index + 2)?.raw();
                    if !matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary)
                        || (header.kind() == ObjectKind::Binary) != bit_len.is_multiple_of(8)
                    {
                        return Err(DescriptorPayloadRejection::BinaryWindow(
                            BinaryWindowPayloadRejection::NoncanonicalFamilyLength,
                        )
                        .into());
                    }
                    if active && self.word(space, index + 4)?.raw() == 0 {
                        return Err(DescriptorPayloadRejection::BinaryWindow(
                            BinaryWindowPayloadRejection::LeaseSlotGeneration,
                        )
                        .into());
                    }
                    let reference_offset = if active { 5 } else { 4 };
                    let location = RelocationWordLocation::Direct {
                        space,
                        index: index + reference_offset,
                    };
                    let word = self
                        .word(space, index + reference_offset)?
                        .decode_execution()
                        .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                            location,
                            error,
                        })?;
                    let DecodedExecutionWord::External(reference) =
                        word.decode().map_err(|error| {
                            B5RelocationRejection::InvalidExecutionWord { location, error }
                        })?
                    else {
                        return Err(DescriptorPayloadRejection::BinaryWindow(
                            BinaryWindowPayloadRejection::LeaseReferenceShape,
                        )
                        .into());
                    };
                    if reference.kind() != ExternalKind::Boxed || reference.word_offset() != 0 {
                        return Err(DescriptorPayloadRejection::BinaryWindow(
                            BinaryWindowPayloadRejection::LeaseReferenceShape,
                        )
                        .into());
                    }
                    let slot = usize::try_from(reference.owner_slot() - 1).map_err(|_| {
                        DescriptorPayloadRejection::BinaryWindow(
                            BinaryWindowPayloadRejection::LeaseSlotOutOfBounds,
                        )
                    })?;
                    let generation = DescriptorSlotGeneration(
                        NonZeroU64::new(self.word(space, index + reference_offset + 1)?.raw())
                            .ok_or(DescriptorPayloadRejection::BinaryWindow(
                                BinaryWindowPayloadRejection::LeaseSlotGeneration,
                            ))?,
                    );
                    let record = self
                        .core
                        .cold
                        .get(slot)
                        .filter(|_| slot < self.descriptor.cold_len)
                        .ok_or(DescriptorPayloadRejection::BinaryWindow(
                            BinaryWindowPayloadRejection::LeaseSlotOutOfBounds,
                        ))?;
                    if record.age == HeapObjectAge::Old {
                        if record.generation != generation {
                            return Err(DescriptorPayloadRejection::BinaryWindow(
                                BinaryWindowPayloadRejection::LeaseSlotGeneration,
                            )
                            .into());
                        }
                        if record.record.kind() != DescriptorRecordKind::ResidentBinaryLease {
                            return Err(DescriptorPayloadRejection::BinaryWindow(
                                BinaryWindowPayloadRejection::LeaseRecordKind(record.record.kind()),
                            )
                            .into());
                        }
                        return Ok(CollectionBinaryWindow::RetainedOld { slot, generation });
                    }
                }
            }
        }
        self.validate_binary_window(space, index, header)
            .map(CollectionBinaryWindow::Projected)
    }

    // Keep the already validated lease inside this immutable source borrow.
    // Byte lending needs its backing immediately after checking the window.
    fn validate_binary_window_with_lease(
        &self,
        space: DirectSpace,
        index: usize,
        header: crate::execution_word::ObjectHeader,
    ) -> Result<(ValidatedBinaryWindow, Option<ResidentBinaryLeaseRef<'_>>), B5RelocationRejection>
    {
        let kind = header.kind();
        if !matches!(kind, ObjectKind::Binary | ObjectKind::BitBinary) {
            return Err(DescriptorPayloadRejection::BinaryWindow(
                BinaryWindowPayloadRejection::NoncanonicalFamilyLength,
            )
            .into());
        }
        let payload_words = usize::try_from(header.payload_words()).map_err(|_| {
            DescriptorPayloadRejection::BinaryWindow(
                BinaryWindowPayloadRejection::WrongPayloadWords,
            )
        })?;
        let end = index
            .checked_add(1)
            .and_then(|start| start.checked_add(payload_words))
            .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
        let live_len = match space {
            DirectSpace::Young => self.descriptor.young_len,
            DirectSpace::Old => self.descriptor.old_len,
        };
        if end > live_len {
            return Err(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index });
        }
        self.core
            .direct(space)
            .validate_interior_range(space, index + 1, end)?;
        if payload_words < 2 {
            return Err(DescriptorPayloadRejection::BinaryWindow(
                BinaryWindowPayloadRejection::WrongPayloadWords,
            )
            .into());
        }
        let mode = self.word(space, index + 1)?.raw();
        let bit_len = self.word(space, index + 2)?.raw();
        let canonical_family = match kind {
            ObjectKind::Binary => bit_len.is_multiple_of(8),
            ObjectKind::BitBinary => !bit_len.is_multiple_of(8),
            _ => unreachable!("the binary family was checked above"),
        };
        if !canonical_family {
            return Err(DescriptorPayloadRejection::BinaryWindow(
                BinaryWindowPayloadRejection::NoncanonicalFamilyLength,
            )
            .into());
        }

        match mode {
            BINARY_WINDOW_INLINE | BINARY_WINDOW_PADDED_INLINE => {
                if bit_len > BINARY_INLINE_BITS_LIMIT {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::InlineLengthLimit,
                    )
                    .into());
                }
                let data_words = usize::try_from(bit_len.div_ceil(64)).map_err(|_| {
                    DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::WrongPayloadWords,
                    )
                })?;
                let expected_payload = if mode == BINARY_WINDOW_PADDED_INLINE {
                    fresh_inline_writer_words(bit_len)
                        .and_then(|words| words.checked_sub(1))
                        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?
                } else {
                    2 + data_words
                };
                if payload_words != expected_payload {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::WrongPayloadWords,
                    )
                    .into());
                }
                if mode == BINARY_WINDOW_PADDED_INLINE {
                    for padding in index + 3 + data_words..end {
                        if self.word(space, padding)?.raw() != 0 {
                            return Err(DescriptorPayloadRejection::BinaryWindow(
                                BinaryWindowPayloadRejection::InlinePadding,
                            )
                            .into());
                        }
                    }
                }
                let tail = bit_len % 64;
                if tail != 0 {
                    let last = self.word(space, index + 2 + data_words)?.raw();
                    let significant = u64::MAX << (64 - tail);
                    if last & !significant != 0 {
                        return Err(DescriptorPayloadRejection::BinaryWindow(
                            BinaryWindowPayloadRejection::InlinePadding,
                        )
                        .into());
                    }
                }
                Ok((
                    ValidatedBinaryWindow {
                        bit_len,
                        bit_start: None,
                        active_writable_epoch: None,
                        lease: None,
                    },
                    None,
                ))
            }
            BINARY_WINDOW_LEASED
            | BINARY_WINDOW_MATCH_BACKING
            | BINARY_WINDOW_ACTIVE_WRITABLE
            | BINARY_WINDOW_TEMP_INLINE => {
                let active_writable = matches!(
                    mode,
                    BINARY_WINDOW_ACTIVE_WRITABLE | BINARY_WINDOW_TEMP_INLINE
                );
                let expected_payload = if mode == BINARY_WINDOW_TEMP_INLINE {
                    fresh_inline_writer_words(bit_len)
                        .and_then(|words| words.checked_sub(1))
                        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?
                } else if active_writable {
                    6
                } else {
                    5
                };
                if payload_words != expected_payload {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::WrongPayloadWords,
                    )
                    .into());
                }
                let bit_start = self.word(space, index + 3)?.raw();
                let active_writable_epoch = if active_writable {
                    Some(
                        NonZeroU64::new(self.word(space, index + 4)?.raw())
                            .map(NonZeroU64::get)
                            .ok_or(DescriptorPayloadRejection::BinaryWindow(
                                BinaryWindowPayloadRejection::LeaseSlotGeneration,
                            ))?,
                    )
                } else {
                    None
                };
                let reference_offset = if active_writable { 5 } else { 4 };
                let generation_offset = if active_writable { 6 } else { 5 };
                let location = RelocationWordLocation::Direct {
                    space,
                    index: index + reference_offset,
                };
                let reference_word = self
                    .word(space, index + reference_offset)?
                    .decode_execution()
                    .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                        location,
                        error,
                    })?;
                let DecodedExecutionWord::External(reference) =
                    reference_word.decode().map_err(|error| {
                        B5RelocationRejection::InvalidExecutionWord { location, error }
                    })?
                else {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::LeaseReferenceShape,
                    )
                    .into());
                };
                if reference.kind() != ExternalKind::Boxed {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::LeaseReferenceShape,
                    )
                    .into());
                }
                if reference.word_offset() != 0 {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::LeaseReferenceOffset(reference.word_offset()),
                    )
                    .into());
                }
                let slot_index = usize::try_from(reference.owner_slot() - 1).map_err(|_| {
                    DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::LeaseSlotOutOfBounds,
                    )
                })?;
                let expected_generation = DescriptorSlotGeneration(
                    NonZeroU64::new(self.word(space, index + generation_offset)?.raw()).ok_or(
                        DescriptorPayloadRejection::BinaryWindow(
                            BinaryWindowPayloadRejection::LeaseSlotGeneration,
                        ),
                    )?,
                );
                let (slot, plan, record) =
                    self.record_pointer(slot_index)
                        .map_err(|error| match error {
                            B5RelocationRejection::Source(
                                B5ProjectionRejection::SlotOutOfBounds,
                            ) => DescriptorPayloadRejection::BinaryWindow(
                                BinaryWindowPayloadRejection::LeaseSlotOutOfBounds,
                            )
                            .into(),
                            other => other,
                        })?;
                if plan.kind != DescriptorRecordKind::ResidentBinaryLease {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::LeaseRecordKind(plan.kind),
                    )
                    .into());
                }
                if slot.generation != expected_generation {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::LeaseSlotGeneration,
                    )
                    .into());
                }
                // SAFETY: the checked slot kind and record plan select this
                // complete ordinary lease record.
                let lease = record.binary_lease();
                lease.validate_process_ownership()?;
                // A LEASED window is a volatile read-only view and may name an
                // active descriptor without inheriting writer authority.
                // ACTIVE windows remain readable after pinning; only the
                // purpose-specific append transaction requires an exact
                // current active epoch.
                if active_writable_epoch.is_some_and(|epoch| {
                    lease.writable_epoch() == 0 || epoch > lease.writable_epoch()
                }) {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::LeaseSlotGeneration,
                    )
                    .into());
                }
                let lease_bits = lease.owner().accessible_bit_len().ok_or(
                    DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::BitExtentOverflow,
                    ),
                )?;
                if lease.writable_epoch() == 0
                    && bit_len <= BINARY_INLINE_BITS_LIMIT
                    && !lease.owner().is_iovec_copied()
                    && (!lease.owner().is_forced_retained()
                        || bit_start != 0
                        || bit_len != lease_bits)
                {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::SmallLeaseMustBeForcedWhole,
                    )
                    .into());
                }
                let bit_end = bit_start.checked_add(bit_len).ok_or(
                    DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::BitExtentOverflow,
                    ),
                )?;
                if bit_end > lease_bits {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::WindowOutsideLease,
                    )
                    .into());
                }
                Ok((
                    ValidatedBinaryWindow {
                        bit_len,
                        bit_start: Some(bit_start),
                        active_writable_epoch,
                        lease: Some(ValidatedBinaryLease {
                            root_identity: lease.owner().root_identity(),
                            writable_active: lease.writable_active(),
                            borrowed_immutable: lease.borrowed_immutable(),
                            slot_index,
                            slot_generation: expected_generation,
                            retained_words: lease.retained_words(),
                            policy_credited_words: lease.policy_credited_words(),
                            policy_charge_words: lease.policy_charge_words(),
                            generation: lease.generation(),
                            age: slot.age,
                        }),
                    },
                    Some(lease),
                ))
            }
            other => Err(DescriptorPayloadRejection::BinaryWindow(
                BinaryWindowPayloadRejection::UnknownStorageMode(other),
            )
            .into()),
        }
    }

    fn validate_match_context_source(
        &self,
        context: &ResidentMatchContextDescriptor,
        location: RelocationWordLocation,
    ) -> Result<(), B5RelocationRejection> {
        if let DecodedExecutionWord::External(reference) = context
            .source
            .decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
        {
            context
                .validate_cursor()
                .map_err(DescriptorPayloadRejection::MatchContext)?;
            let view = LiteralAreaObjectView::at(self, reference, location)?;
            let root = view
                .area()
                .select_internal_root(view.root())
                .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
            let projection = root
                .joined_binary_projection(view.root())
                .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
            let (_, bits) = validate_fragment_binary_projection(&projection)
                .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
            if context.bit_end > bits {
                return Err(DescriptorPayloadRejection::MatchContext(
                    MatchContextPayloadRejection::EndOutsideSource,
                )
                .into());
            }
            return Ok(());
        }
        self.validated_match_context_window(context, location)
            .map(|_| ())
    }

    // Keep the checked coordinates and window within this immutable source.
    // Preparation reuses this result instead of validating its source twice.
    fn validated_match_context_window(
        &self,
        context: &ResidentMatchContextDescriptor,
        location: RelocationWordLocation,
    ) -> Result<(DirectSpace, usize, ValidatedBinaryWindow), B5RelocationRejection> {
        context
            .validate_cursor()
            .map_err(DescriptorPayloadRejection::MatchContext)?;
        let decoded = context
            .source
            .decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?;
        let DecodedExecutionWord::Direct(reference) = decoded else {
            return Err(DescriptorPayloadRejection::MatchContext(
                MatchContextPayloadRejection::SourceNotDirectBinary,
            )
            .into());
        };
        let (space, index, kind) = self.direct_coordinate(reference, location)?;
        if kind != DirectKind::Boxed {
            return Err(DescriptorPayloadRejection::MatchContext(
                MatchContextPayloadRejection::SourceNotDirectBinary,
            )
            .into());
        }
        let header = match self.word(space, index)?.decode_control() {
            Ok(ObjectStorageControl::Header(header))
                if matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) =>
            {
                header
            }
            _ => {
                return Err(DescriptorPayloadRejection::MatchContext(
                    MatchContextPayloadRejection::SourceNotDirectBinary,
                )
                .into());
            }
        };
        let source = self.validate_binary_window(space, index, header)?;
        if context.bit_end > source.bit_len {
            return Err(DescriptorPayloadRejection::MatchContext(
                MatchContextPayloadRejection::EndOutsideSource,
            )
            .into());
        }
        Ok((space, index, source))
    }

    #[inline]
    fn rewrite_execution_word(
        &self,
        word: ExecutionWord,
        location: RelocationWordLocation,
        destination_base: &RegionSetCore,
        work: &mut B5RelocationWork,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let decoded = word
            .decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?;
        let rewritten = match decoded {
            DecodedExecutionWord::Direct(reference) => {
                let (space, index, kind) = self.direct_coordinate(reference, location)?;
                let pointer = destination_direct_pointer(destination_base, space, index)?;
                work.direct_references_rewritten = work
                    .direct_references_rewritten
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                ExecutionWord::direct(pointer, kind).map_err(|error| {
                    B5RelocationRejection::InvalidExecutionWord { location, error }
                })?
            }
            DecodedExecutionWord::External(reference) => {
                self.validate_external(reference, location)?;
                work.cold_references_validated = work
                    .cold_references_validated
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                word
            }
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => word,
        };
        Ok(rewritten)
    }

    fn rewrite_collected_execution_word(
        &self,
        word: ExecutionWord,
        location: RelocationWordLocation,
        destination_base: &RegionSetCore,
        collection: &B5CollectionPlan,
        work: &mut B5RelocationWork,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        match word
            .decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
        {
            DecodedExecutionWord::Direct(reference) => {
                let (space, source_index, kind) = self.direct_coordinate(reference, location)?;
                if collection.preserve_old && space == DirectSpace::Old {
                    return Ok(word);
                }
                let direct = collection.direct(space, source_index);
                let destination_index = direct
                    .destination_by_source_start
                    .get(source_index - direct.source_start)
                    .copied()
                    .filter(|index| *index != COLLECTION_UNMAPPED)
                    .ok_or(
                        B5RelocationRejection::ReachableDirectObjectMissingFromCollection {
                            space,
                            source_index,
                        },
                    )?;
                let pointer = collection.destination_pointer(
                    self,
                    destination_base,
                    direct.destination_space,
                    destination_index,
                )?;
                work.direct_references_rewritten = work
                    .direct_references_rewritten
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                ExecutionWord::direct(pointer, kind).map_err(|error| {
                    B5RelocationRejection::InvalidExecutionWord { location, error }
                })
            }
            DecodedExecutionWord::External(reference) => {
                if let Some(rewritten) = collection.rewrite_selected_literal_area_value(
                    self,
                    reference,
                    location,
                    destination_base,
                    work,
                )? {
                    return Ok(rewritten);
                }
                if collection.preserve_old && self.is_qualified_old_external(reference, location)? {
                    return Ok(word);
                }
                self.validate_external(reference, location)?;
                let source_index = usize::try_from(reference.owner_slot() - 1)
                    .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
                let destination_index = collection.cold_destination(self, source_index)?;
                let one_based = u32::try_from(
                    destination_index
                        .checked_add(1)
                        .ok_or(B5ProjectionRejection::SlotOutOfBounds)?,
                )
                .map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?;
                work.cold_references_validated = work
                    .cold_references_validated
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                ExecutionWord::external(reference.kind(), one_based, reference.word_offset())
                    .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                        location,
                        error,
                    })
            }
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => Ok(word),
        }
    }
}

fn destination_direct_pointer(
    destination: &RegionSetCore,
    space: DirectSpace,
    index: usize,
) -> Result<NonNull<ObjectStorageWord>, B5ProjectionRejection> {
    destination.direct(space).pointer(index)
}

#[cfg(test)]
fn validate_direct_input(
    input: &FreshDirectInput,
    space: DirectSpace,
) -> Result<(), B5BuildRejection> {
    if input.words.len() != input.starts.len() {
        return Err(B5BuildRejection::DirectStartCount {
            space,
            words: input.words.len(),
            starts: input.starts.len(),
        });
    }
    if input.len() > input.capacity() {
        return Err(B5BuildRejection::DirectLengthExceedsCapacity {
            space,
            len: input.len(),
            capacity: input.capacity(),
        });
    }
    if u64::try_from(input.capacity()).map_or(true, |len| len > MAX_PROCESS_HEAP_WORDS) {
        return Err(B5BuildRejection::DirectWordLimitExceeded {
            space,
            words: input.capacity(),
        });
    }
    let owner_words = u64::try_from(input.words.len()).map_err(|_| {
        B5BuildRejection::DirectWordLimitExceeded {
            space,
            words: input.words.len(),
        }
    })?;
    let mut occupied_until = 0_usize;
    for (index, shape) in input.starts.iter().copied().enumerate() {
        if index < occupied_until {
            if shape != DirectStartShape::Interior {
                return Err(B5BuildRejection::InvalidDirectStart { space, index });
            }
            continue;
        }
        occupied_until = match shape {
            DirectStartShape::Boxed => {
                let Ok(ObjectStorageControl::Header(header)) = input.words[index].decode_control()
                else {
                    return Err(B5BuildRejection::InvalidDirectStart { space, index });
                };
                usize::try_from(
                    header
                        .checked_end_word(index as u64, owner_words)
                        .map_err(|_| B5BuildRejection::InvalidDirectStart { space, index })?,
                )
                .map_err(|_| B5BuildRejection::InvalidDirectStart { space, index })?
            }
            DirectStartShape::Cons => index
                .checked_add(2)
                .filter(|end| *end <= input.words.len())
                .ok_or(B5BuildRejection::InvalidDirectStart { space, index })?,
            DirectStartShape::Vacant | DirectStartShape::Interior => {
                return Err(B5BuildRejection::InvalidDirectStart { space, index });
            }
        };
    }
    Ok(())
}

fn validate_canonical_descriptor(
    descriptor: CanonicalDescriptor,
) -> Result<(), B5ProjectionRejection> {
    if descriptor.young_len > descriptor.young_capacity {
        return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
    }
    if descriptor.young_fragment_words
        > descriptor
            .young_len
            .saturating_sub(descriptor.young_survivor_words)
    {
        return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
    }
    if descriptor.young_survivor_words > descriptor.young_len {
        return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
    }
    if descriptor.old_len > descriptor.old_capacity {
        return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
    }
    if descriptor.old_capacity != 0
        && descriptor
            .old_len
            .checked_add(descriptor.young_len)
            .is_none_or(|physical_len| physical_len > descriptor.old_capacity)
    {
        return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
    }
    if descriptor.cold_len > descriptor.cold_capacity
        || descriptor.cold_capacity > MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize
    {
        return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
    }
    if u64::try_from(descriptor.young_capacity)
        .map_or(true, |capacity| capacity > MAX_PROCESS_HEAP_WORDS)
        || u64::try_from(descriptor.old_capacity)
            .map_or(true, |capacity| capacity > MAX_PROCESS_HEAP_WORDS)
    {
        return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
    }
    Ok(())
}

fn validate_canonical_descriptor_for_build(
    descriptor: CanonicalDescriptor,
) -> Result<(), B5BuildRejection> {
    validate_canonical_descriptor(descriptor).map_err(|_| B5BuildRejection::InvalidAllocationLayout)
}

fn packed_start_bytes(words: usize) -> Result<usize, B5BuildRejection> {
    words
        .checked_add(STARTS_PER_BYTE - 1)
        .map(|rounded| rounded / STARTS_PER_BYTE)
        .ok_or(B5BuildRejection::InvalidAllocationLayout)
}

fn packed_start_bytes_projection(words: usize) -> Result<usize, B5ProjectionRejection> {
    words
        .checked_add(STARTS_PER_BYTE - 1)
        .map(|rounded| rounded / STARTS_PER_BYTE)
        .ok_or(B5ProjectionRejection::InvalidCanonicalDescriptor)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DirectSpace {
    Young,
    Old,
}

#[derive(Clone, Copy)]
enum DirectRelocationTail {
    PreserveCapacity,
    AppendAtLiveEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DescriptorInputRejection {
    BigInt(BigIntPayloadRejection),
    MatchContext(MatchContextPayloadRejection),
    NativeRecordDefinitionMissing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DescriptorPayloadRejection {
    BigInt(BigIntPayloadRejection),
    MagicRef(MagicRefDescriptorRejection),
    InvalidFun,
    BinaryLease(BinaryOwnerLeaseRejection),
    BorrowedBinaryWriter,
    BinaryWindow(BinaryWindowPayloadRejection),
    MatchContext(MatchContextPayloadRejection),
    NativeRecordDefinitionMissing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MagicRefDescriptorRejection {
    ForeignVm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinaryWindowPayloadRejection {
    WrongPayloadWords,
    UnknownStorageMode(u64),
    NoncanonicalFamilyLength,
    InlineLengthLimit,
    InlinePadding,
    SmallLeaseMustBeForcedWhole,
    LeaseReferenceShape,
    LeaseReferenceOffset(u64),
    LeaseSlotOutOfBounds,
    LeaseRecordKind(DescriptorRecordKind),
    LeaseSlotGeneration,
    BitExtentOverflow,
    WindowOutsideLease,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchContextPayloadRejection {
    CursorPastEnd,
    SourceNotDirectBinary,
    EndOutsideSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BigIntPayloadRejection {
    EmptyMagnitude,
    LeadingZeroLimb,
}

#[derive(Debug)]
#[expect(
    dead_code,
    reason = "payload is shown through Debug diagnostics and never read by code"
)]
enum B5BuildRejection {
    TermDomain(TermDomainClockRejection),
    DirectStartCount {
        space: DirectSpace,
        words: usize,
        starts: usize,
    },
    DirectWordLimitExceeded {
        space: DirectSpace,
        words: usize,
    },
    DirectLengthExceedsCapacity {
        space: DirectSpace,
        len: usize,
        capacity: usize,
    },
    InvalidDirectStart {
        space: DirectSpace,
        index: usize,
    },
    ColdLengthExceedsCapacity {
        len: usize,
        capacity: usize,
    },
    ColdSlotLimitExceeded(usize),
    ForeignInternalMagicRef {
        one_based_slot: usize,
    },
    MissingDescriptorInput,
    InternalPidDescriptor,
    InternalRefDescriptor,
    InvalidAllocationLayout,
    AllocationFailure,
    #[cfg(test)]
    Injected(BuildFaultPoint),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum B5ProjectionRejection {
    Closed,
    InvalidCanonicalDescriptor,
    AllocationExtentMismatch,
    IndexOutOfBounds,
    NotExactStart {
        expected: DirectStartShape,
        observed: DirectStartShape,
    },
    SlotOutOfBounds,
    OwnerGenerationMismatch {
        expected: RegionOwnerGeneration,
        observed: RegionOwnerGeneration,
    },
    ScopeEpochMismatch {
        expected: TermScopeEpoch,
        observed: TermScopeEpoch,
    },
    SlotGenerationMismatch {
        expected: DescriptorSlotGeneration,
        observed: DescriptorSlotGeneration,
    },
    RecordKindMismatch {
        expected: DescriptorRecordKind,
        observed: DescriptorRecordKind,
    },
    DetachedDescriptorRequiresTypedProjection {
        kind: DescriptorRecordKind,
    },
    DescriptorPayload(DescriptorPayloadRejection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct B5Growth {
    young_capacity: usize,
    old_capacity: usize,
    cold_capacity: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelocationSection {
    Young,
    Old,
    Cold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelocationWordLocation {
    Root(usize),
    Direct {
        space: DirectSpace,
        index: usize,
    },
    DescriptorChild {
        one_based_slot: NonZeroU32,
        index: usize,
    },
}

#[derive(Debug)]
#[expect(
    dead_code,
    reason = "payload is shown through Debug diagnostics and never read by code"
)]
enum B5RelocationRejection {
    InvalidDirectRef {
        space: DirectSpace,
        index: usize,
    },
    InvalidDirectFloat {
        space: DirectSpace,
        index: usize,
    },
    Source(B5ProjectionRejection),
    Build(B5BuildRejection),
    CapacityShrink {
        section: RelocationSection,
        current: usize,
        requested: usize,
    },
    NoCapacityGrowth,
    TraversalAllocationFailure,
    TraversalBoundExceeded,
    BinaryVHeapAccountingOverflow {
        generation: BinaryLeaseGeneration,
    },
    PersistentMap(PersistentMapRejection),
    DescriptorSlotGenerationExhausted {
        source_slot: usize,
        destination_slot: usize,
    },
    ReachableDirectObjectMissingFromCollection {
        space: DirectSpace,
        source_index: usize,
    },
    ReachableDescriptorMissingFromCollection {
        source_slot: usize,
    },
    CandidateReachabilityMismatch,
    DirectFamilyRequiresDescriptor {
        space: DirectSpace,
        index: usize,
        family: TermFamily,
        descriptor: DescriptorRecordKind,
    },
    InvalidDirectStart {
        space: DirectSpace,
        index: usize,
        observed: DirectStartShape,
    },
    DirectObjectOutsideLiveExtent {
        space: DirectSpace,
        index: usize,
    },
    InvalidObjectStorage {
        space: DirectSpace,
        index: usize,
        error: ExecutionWordError,
    },
    NoncanonicalDirectTail {
        space: DirectSpace,
        index: usize,
    },
    InvalidExecutionWord {
        location: RelocationWordLocation,
        error: ExecutionWordError,
    },
    BinaryLeaseEscaped {
        location: RelocationWordLocation,
    },
    PrivateDescriptorEscaped {
        location: RelocationWordLocation,
    },
    DirectOutsideOwner {
        location: RelocationWordLocation,
    },
    DirectNotExactStart {
        location: RelocationWordLocation,
    },
    DirectShapeMismatch {
        location: RelocationWordLocation,
    },
    ExternalSlotOutOfBounds {
        location: RelocationWordLocation,
    },
    ExternalOffsetNotRoot {
        location: RelocationWordLocation,
        offset: u64,
    },
    ExternalShapeMismatch {
        location: RelocationWordLocation,
    },
    RootAllocationFailure,
    DescriptorAllocationFailure {
        one_based_slot: NonZeroU32,
    },
    #[cfg(test)]
    Injected(RelocationFaultPoint),
}

impl From<B5ProjectionRejection> for B5RelocationRejection {
    fn from(rejection: B5ProjectionRejection) -> Self {
        Self::Source(rejection)
    }
}

impl From<B5BuildRejection> for B5RelocationRejection {
    fn from(rejection: B5BuildRejection) -> Self {
        Self::Build(rejection)
    }
}

impl From<DescriptorPayloadRejection> for B5RelocationRejection {
    fn from(rejection: DescriptorPayloadRejection) -> Self {
        Self::Source(B5ProjectionRejection::DescriptorPayload(rejection))
    }
}

fn map_root_storage_rejection(rejection: B5RelocationRejection) -> RegionRootValidationRejection {
    match rejection {
        B5RelocationRejection::InvalidExecutionWord { error, .. } => {
            RegionRootValidationRejection::Word(error)
        }
        B5RelocationRejection::DirectOutsideOwner { .. } => {
            RegionRootValidationRejection::DirectOutsideOwner
        }
        B5RelocationRejection::DirectNotExactStart { .. } => {
            RegionRootValidationRejection::DirectNotObjectStart
        }
        B5RelocationRejection::DirectShapeMismatch { .. } => {
            RegionRootValidationRejection::DirectShapeMismatch
        }
        B5RelocationRejection::ExternalSlotOutOfBounds { .. }
        | B5RelocationRejection::Source(B5ProjectionRejection::SlotOutOfBounds) => {
            RegionRootValidationRejection::ExternalSlotMissing
        }
        B5RelocationRejection::ExternalOffsetNotRoot { .. } => {
            RegionRootValidationRejection::ExternalCoordinateOutsideBacking
        }
        B5RelocationRejection::ExternalShapeMismatch { .. } => {
            RegionRootValidationRejection::ExternalShapeMismatch
        }
        B5RelocationRejection::Source(B5ProjectionRejection::DescriptorPayload(_))
        | B5RelocationRejection::BinaryLeaseEscaped { .. }
        | B5RelocationRejection::PrivateDescriptorEscaped { .. } => {
            RegionRootValidationRejection::ExternalMalformedObject
        }
        B5RelocationRejection::Source(_)
        | B5RelocationRejection::Build(_)
        | B5RelocationRejection::CapacityShrink { .. }
        | B5RelocationRejection::NoCapacityGrowth
        | B5RelocationRejection::InvalidDirectFloat { .. }
        | B5RelocationRejection::InvalidDirectRef { .. }
        | B5RelocationRejection::TraversalAllocationFailure
        | B5RelocationRejection::TraversalBoundExceeded
        | B5RelocationRejection::BinaryVHeapAccountingOverflow { .. }
        | B5RelocationRejection::PersistentMap(_)
        | B5RelocationRejection::DescriptorSlotGenerationExhausted { .. }
        | B5RelocationRejection::ReachableDirectObjectMissingFromCollection { .. }
        | B5RelocationRejection::ReachableDescriptorMissingFromCollection { .. }
        | B5RelocationRejection::CandidateReachabilityMismatch
        | B5RelocationRejection::DirectFamilyRequiresDescriptor { .. }
        | B5RelocationRejection::InvalidDirectStart { .. }
        | B5RelocationRejection::DirectObjectOutsideLiveExtent { .. }
        | B5RelocationRejection::InvalidObjectStorage { .. }
        | B5RelocationRejection::NoncanonicalDirectTail { .. }
        | B5RelocationRejection::RootAllocationFailure
        | B5RelocationRejection::DescriptorAllocationFailure { .. } => {
            RegionRootValidationRejection::OwnerStorageMalformed
        }
        #[cfg(test)]
        B5RelocationRejection::Injected(_) => RegionRootValidationRejection::OwnerStorageMalformed,
    }
}

fn map_production_collection_rejection(
    rejection: B5RelocationRejection,
) -> RegionSetCollectionRejection {
    match rejection {
        B5RelocationRejection::TraversalAllocationFailure
        | B5RelocationRejection::RootAllocationFailure
        | B5RelocationRejection::DescriptorAllocationFailure { .. }
        | B5RelocationRejection::Build(B5BuildRejection::AllocationFailure) => {
            RegionSetCollectionRejection::AllocationFailure
        }
        _ => RegionSetCollectionRejection::OwnerStorageInvariant,
    }
}

fn map_fragment_install_rejection(
    rejection: FragmentHeapCopyRejection,
) -> RegionSetFragmentInstallRejection {
    match rejection {
        FragmentHeapCopyRejection::TermDomain(rejection) => {
            RegionSetFragmentInstallRejection::TermDomain(rejection)
        }
        FragmentHeapCopyRejection::Transfer(
            UniqueFragmentTransferRejection::DestinationVmMismatch,
        ) => RegionSetFragmentInstallRejection::DestinationVmMismatch,
        FragmentHeapCopyRejection::Admission(
            FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
        ) => RegionSetFragmentInstallRejection::SourceVmMismatch,
        FragmentHeapCopyRejection::Allocation => {
            RegionSetFragmentInstallRejection::AllocationFailure
        }
        FragmentHeapCopyRejection::Capacity => RegionSetFragmentInstallRejection::Capacity,
        FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow => {
            RegionSetFragmentInstallRejection::YoungBinaryVHeapAccountingOverflow
        }
        FragmentHeapCopyRejection::ExportedRootCountMismatch { expected, observed } => {
            RegionSetFragmentInstallRejection::ExportedRootCountMismatch { expected, observed }
        }
        FragmentHeapCopyRejection::PreparationPanicked => {
            RegionSetFragmentInstallRejection::PreparationPanicked
        }
        #[cfg(test)]
        FragmentHeapCopyRejection::Injected(_) => {
            RegionSetFragmentInstallRejection::PreparationPanicked
        }
        FragmentHeapCopyRejection::Destination => {
            RegionSetFragmentInstallRejection::OwnerStorageInvariant
        }
        FragmentHeapCopyRejection::Admission(_)
        | FragmentHeapCopyRejection::Transfer(_)
        | FragmentHeapCopyRejection::InvalidRoot
        | FragmentHeapCopyRejection::InvalidReference
        | FragmentHeapCopyRejection::InvalidNumeric
        | FragmentHeapCopyRejection::InvalidNativeRecord
        | FragmentHeapCopyRejection::InvalidBinary
        | FragmentHeapCopyRejection::InvalidResource
        | FragmentHeapCopyRejection::InvalidMagicRef
        | FragmentHeapCopyRejection::NonTermField
        | FragmentHeapCopyRejection::DuplicateObject
        | FragmentHeapCopyRejection::Cycle
        | FragmentHeapCopyRejection::Word(_)
        | FragmentHeapCopyRejection::Projection(_)
        | FragmentHeapCopyRejection::MapSemantics(_) => {
            RegionSetFragmentInstallRejection::InvalidSource
        }
    }
}

fn map_fragment_import_scan_rejection(
    rejection: B5RelocationRejection,
) -> FragmentHeapCopyRejection {
    match rejection {
        B5RelocationRejection::TraversalAllocationFailure => FragmentHeapCopyRejection::Allocation,
        B5RelocationRejection::BinaryVHeapAccountingOverflow {
            generation: BinaryLeaseGeneration::Young,
        } => FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow,
        _ => FragmentHeapCopyRejection::Destination,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelocationFaultPoint {
    BeforePlanning,
    AfterReachability,
    BeforeAllocation,
    AfterHeader,
    AfterDescriptor,
    AfterYoungWord(usize),
    AfterYoungStartByte(usize),
    AfterOldWord(usize),
    AfterOldStartByte(usize),
    BeforeRootAllocation,
    AfterRootRewrite(usize),
    BeforeDescriptorAllocation(usize),
    AfterDescriptorPayloadClone(usize),
    AfterDescriptorChildRewrite {
        one_based_slot: usize,
        completed: usize,
    },
    AfterDescriptorRecord(usize),
    AfterDescriptorSlot(usize),
    BeforeCandidateValidation,
    AfterCandidateValidation,
    BeforeSwap,
    BeforeCollectionPlan,
}

#[derive(Default)]
struct RelocationFaultSelector {
    #[cfg(test)]
    selected: Option<RelocationFaultPoint>,
}

impl RelocationFaultSelector {
    fn has_any_fault(&self) -> bool {
        #[cfg(test)]
        {
            self.selected.is_some()
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    #[cfg(test)]
    const fn selected(point: RelocationFaultPoint) -> Self {
        Self {
            selected: Some(point),
        }
    }

    fn check(&self, point: RelocationFaultPoint) -> Result<(), B5RelocationRejection> {
        #[cfg(test)]
        if self.selected == Some(point) {
            return Err(B5RelocationRejection::Injected(point));
        }
        #[cfg(not(test))]
        let _ = point;
        Ok(())
    }
}

impl From<DescriptorPayloadRejection> for B5ProjectionRejection {
    fn from(rejection: DescriptorPayloadRejection) -> Self {
        Self::DescriptorPayload(rejection)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuildFaultPoint {
    BeforeAllocation,
    AfterHeader,
    AfterDescriptor,
    AfterYoungWord(usize),
    AfterYoungStartByte(usize),
    AfterOldWord(usize),
    AfterOldStartByte(usize),
    AfterDescriptorRecord(usize),
    AfterDescriptorSlot(usize),
    BeforePublication,
    CorruptLayoutControlBeforeValidation,
    CorruptSlotControlBeforeValidation,
}

#[derive(Default)]
#[cfg(test)]
struct FaultSelector {
    #[cfg(test)]
    selected: Option<BuildFaultPoint>,
}

#[cfg(test)]
impl FaultSelector {
    #[cfg(test)]
    const fn selected(point: BuildFaultPoint) -> Self {
        Self {
            selected: Some(point),
        }
    }

    #[cfg(test)]
    fn check(&self, point: BuildFaultPoint) -> Result<(), B5BuildRejection> {
        if self.selected == Some(point) {
            return Err(B5BuildRejection::Injected(point));
        }
        Ok(())
    }

    #[cfg(test)]
    fn matches(&self, point: BuildFaultPoint) -> bool {
        self.selected == Some(point)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TestLifecycleSnapshot {
    allocation_attempts: usize,
    // Safe core value constructions and retirements, not allocator calls.
    allocations: usize,
    deallocations: usize,
    initialized_records_dropped: usize,
    hostile_panic_payload_drops: usize,
    close_terminalizations: usize,
    drop_terminalizations: usize,
    exhaustion_terminalizations: usize,
    direct_projections: usize,
    cold_directory_reads: usize,
    relocation_attempts: usize,
    relocation_commits: usize,
    fragment_copy_attempts: usize,
    fragment_copy_commits: usize,
    fragment_nested_memo_comparisons: usize,
    contained_resource_retirement_incidents: usize,
    draft_descriptor_retirement_incidents: usize,
}

#[cfg(test)]
thread_local! {
    static TEST_LIFECYCLE: std::cell::Cell<TestLifecycleSnapshot> =
        const { std::cell::Cell::new(TestLifecycleSnapshot {
            allocation_attempts: 0,
            allocations: 0,
            deallocations: 0,
            initialized_records_dropped: 0,
            hostile_panic_payload_drops: 0,
            close_terminalizations: 0,
            drop_terminalizations: 0,
            exhaustion_terminalizations: 0,
            direct_projections: 0,
            cold_directory_reads: 0,
            relocation_attempts: 0,
            relocation_commits: 0,
            fragment_copy_attempts: 0,
            fragment_copy_commits: 0,
            fragment_nested_memo_comparisons: 0,
            contained_resource_retirement_incidents: 0,
            draft_descriptor_retirement_incidents: 0,
        }) };
    static DRAFT_RECORD_DROP_PANIC: std::cell::RefCell<
        Option<DescriptorRecordKind>
    > = const { std::cell::RefCell::new(None) };
    static TERM_BUILDER_RESOURCE_RESERVE_FAULT: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

#[cfg(test)]
fn arm_term_builder_resource_reserve_fault() {
    TERM_BUILDER_RESOURCE_RESERVE_FAULT.with(|fault| {
        assert!(
            !fault.replace(true),
            "the resource reserve fault is one-shot"
        );
    });
}

#[cfg(test)]
fn take_term_builder_resource_reserve_fault() -> bool {
    TERM_BUILDER_RESOURCE_RESERVE_FAULT.with(|fault| fault.replace(false))
}

#[cfg(test)]
fn arm_draft_record_drop_panic(kind: DescriptorRecordKind) {
    DRAFT_RECORD_DROP_PANIC.with(|selected| {
        let previous = selected.borrow_mut().replace(kind);
        assert!(
            previous.is_none(),
            "the draft record panic hook is one-shot"
        );
    });
}

#[cfg(test)]
struct DraftRecordDropPanicPayload;

#[cfg(test)]
impl Drop for DraftRecordDropPanicPayload {
    fn drop(&mut self) {
        update_test_lifecycle(|snapshot| snapshot.hostile_panic_payload_drops += 1);
        panic!("a draft-retirement panic payload must be forgotten");
    }
}

#[cfg(test)]
fn update_test_lifecycle(update: impl FnOnce(&mut TestLifecycleSnapshot)) {
    TEST_LIFECYCLE.with(|cell| {
        let mut snapshot = cell.get();
        update(&mut snapshot);
        cell.set(snapshot);
    });
}

#[cfg(test)]
fn reset_test_lifecycle() {
    TEST_LIFECYCLE.with(|cell| cell.set(TestLifecycleSnapshot::default()));
}

#[cfg(test)]
fn test_lifecycle() -> TestLifecycleSnapshot {
    TEST_LIFECYCLE.with(std::cell::Cell::get)
}

// Move-only preparation carriers dispatched by the same checked tail writer.
enum PreparedTermBuildTailRecord {
    PendingBigInt { node_index: usize },
    Resident(ColdRecord),
}

// One combined admission supplies physical seats for both imported and
// generated records. Generated logical ordinals remap through that same cohort.
#[derive(Clone, Copy)]
struct ImportedTermTail<'a> {
    roots: &'a [ExecutionWord],
    direct_end: usize,
    logical_cold_end: usize,
    fragment_records: &'a [DescriptorRecordPlan],
    generated_slots: &'a [usize],
}

/// Initialized unpublished facts for one fitting resident term tail.
// Exact immutable preflight output. It stays private and is consumed by the
// original owner commit immediately after its source loan ends.
struct PreparedTermBuildTailStage {
    placement: HeapObjectPlacement,
    publication: PublicationTargetReceipt,
    descriptor: CanonicalDescriptor,
    young_end: usize,
    cold_end: usize,
    fragment_span: Option<RegionSetLiteralAreaFragmentSpan>,
    words: BuildVec<ObjectStorageWord>,
    records: BuildVec<(
        DescriptorRecordPlan,
        Option<PreparedTermBuildTailRecord>,
        ColdDescriptorSlot,
    )>,
    pending_magic: BuildVec<(usize, usize)>,
    exported_root: ExecutionWord,
    replacement_young_binary_words: usize,
    match_lease_pins: smallvec::SmallVec<[usize; 1]>,
}

type BinaryMatchSourceQualification = (ExecutionWord, ValidatedBinaryWindow, Option<(u64, u64)>);

struct QualifiedBinaryMatchSource<'loan, 'owner> {
    source: &'loan LiveB5Source<'owner>,
    root: ExecutionWord,
    binary_word: ExecutionWord,
    window: ValidatedBinaryWindow,
    cursor: Option<(u64, u64)>,
}

// Planned starts use the existing metadata bits, retaining one byte per word
// and the original width of move-only build carriers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlannedDirectStart(u8);

impl PlannedDirectStart {
    fn public(shape: DirectStartShape) -> Self {
        Self(DirectStartMetadata::heap(shape).bits())
    }
    fn private(shape: DirectStartShape) -> Self {
        Self(DirectStartMetadata::private_map_allocation(shape, HeapObjectPlacement::Heap).bits())
    }
    fn metadata(self, placement: HeapObjectPlacement) -> DirectStartMetadata {
        let mut metadata = DirectStartMetadata::from_bits(self.0)
            .expect("a private plan emits checked start metadata");
        if matches!(
            metadata.shape,
            DirectStartShape::Boxed | DirectStartShape::Cons
        ) {
            metadata.placement = placement;
        }
        metadata
    }
    fn shape(self) -> DirectStartShape {
        self.metadata(HeapObjectPlacement::Heap).shape
    }
    fn is_private(self) -> bool {
        self.metadata(HeapObjectPlacement::Heap)
            .private_map_allocation
    }
}

enum PreparedTermTailStarts<'plan> {
    Borrowed(&'plan [DirectStartShape]),
    Planned(&'plan [PlannedDirectStart]),
    Fragment {
        shapes: &'plan [DirectStartShape],
        private_map_starts: &'plan [usize],
    },
    Owned(BuildVec<DirectStartMetadata>),
}

impl PreparedTermTailStarts<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Borrowed(starts) => starts.len(),
            Self::Planned(starts) => starts.len(),
            Self::Fragment { shapes, .. } => shapes.len(),
            Self::Owned(starts) => starts.len(),
        }
    }
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

type PreparedTermTailRecord = (
    DescriptorRecordPlan,
    Option<PreparedTermBuildTailRecord>,
    ColdDescriptorSlot,
);

struct PreparedTermBuildTail<
    'plan,
    Words = BuildVec<ObjectStorageWord>,
    Records = BuildVec<PreparedTermTailRecord>,
> {
    placement: HeapObjectPlacement,
    publication: PublicationTargetReceipt,
    descriptor: CanonicalDescriptor,
    young_end: usize,
    cold_end: usize,
    words: Words,
    starts: PreparedTermTailStarts<'plan>,
    records: Records,
    literal_area_slot_reservation: Option<physical::LiteralAreaSlots>,
}

impl<Words, Records: AsRef<[PreparedTermTailRecord]>> PreparedTermBuildTail<'_, Words, Records> {
    fn prepare_literal_area_slots(
        &mut self,
        source: &LiveB5Source<'_>,
    ) -> Result<(), FragmentHeapCopyRejection> {
        let count = self
            .records
            .as_ref()
            .iter()
            .filter(|(plan, _, _)| plan.kind == DescriptorRecordKind::ResidentLiteralArea)
            .count();
        self.literal_area_slot_reservation = source
            .core
            .prepare_literal_area_slot_capacity(count)
            .map_err(map_fragment_build_rejection)?;
        Ok(())
    }
}

fn remap_cold_append_word(
    source: &LiveB5Source<'_>,
    first_logical_slot: usize,
    slots: &[usize],
    word: ExecutionWord,
) -> Result<(ExecutionWord, Option<DescriptorSlotGeneration>), B5RelocationRejection> {
    let DecodedExecutionWord::External(reference) =
        word.decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                location: RelocationWordLocation::Root(0),
                error,
            })?
    else {
        return Ok((word, None));
    };
    if reference.kind() != ExternalKind::Boxed {
        return Ok((word, None));
    }
    let logical_index = usize::try_from(reference.owner_slot())
        .ok()
        .and_then(|slot| slot.checked_sub(1))
        .ok_or(B5RelocationRejection::ExternalSlotOutOfBounds {
            location: RelocationWordLocation::Root(0),
        })?;
    let Some(ordinal) = logical_index
        .checked_sub(first_logical_slot)
        .filter(|ordinal| *ordinal < slots.len())
    else {
        return Ok((word, None));
    };
    let destination = slots[ordinal];
    let generation = source
        .core
        .cold
        .get(destination)
        .map_or(DescriptorSlotGeneration::INITIAL, |slot| slot.generation);
    let one_based = u32::try_from(
        destination
            .checked_add(1)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
    )
    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
    let rewritten =
        ExecutionWord::external(ExternalKind::Boxed, one_based, reference.word_offset()).map_err(
            |error| B5RelocationRejection::InvalidExecutionWord {
                location: RelocationWordLocation::Root(0),
                error,
            },
        )?;
    Ok((rewritten, Some(generation)))
}

fn remap_prepared_term_build_tail_slots(
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    first_logical_slot: usize,
    slots: &[usize],
    words: &mut [ObjectStorageWord],
    records: &mut [(
        DescriptorRecordPlan,
        Option<PreparedTermBuildTailRecord>,
        ColdDescriptorSlot,
    )],
    exported_root: &mut ExecutionWord,
) -> Result<(), RegionSetTermBuildRejection> {
    let remap_value = |value: usize, word: &mut ExecutionWord| {
        let Some(PreparedTermBuildValue::Node(node_index)) = plan.values.get(value) else {
            return Ok(());
        };
        let Some(TermBuildNodePlacement::Cold { ordinal }) = plan.node_placements.get(*node_index)
        else {
            return Ok(());
        };
        if *ordinal >= slots.len() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let (rewritten, generation) =
            remap_cold_append_word(source, first_logical_slot, slots, *word)
                .map_err(map_term_build_relocation_rejection)?;
        if generation.is_none() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        *word = rewritten;
        Ok(())
    };

    for (node, placement) in plan.nodes.iter().zip(plan.node_placements.iter()) {
        match (node, placement) {
            (TermBuildNode::Cons { head, tail }, TermBuildNodePlacement::Direct { offset, .. }) => {
                for (field, value) in [*head, *tail].into_iter().enumerate() {
                    let word_slot = words
                        .get(offset + field)
                        .copied()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .decode_execution()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let mut word_slot = word_slot;
                    remap_value(value, &mut word_slot)?;
                    words[offset + field] = ObjectStorageWord::execution(word_slot);
                }
            }
            (TermBuildNode::Tuple { fields }, TermBuildNodePlacement::Direct { offset, .. }) => {
                for (field, value) in fields.iter().copied().enumerate() {
                    let word_slot = words
                        .get(offset + 1 + field)
                        .copied()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .decode_execution()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let mut word_slot = word_slot;
                    remap_value(value, &mut word_slot)?;
                    words[offset + 1 + field] = ObjectStorageWord::execution(word_slot);
                }
            }
            (
                TermBuildNode::HamtMap { children, route },
                TermBuildNodePlacement::Direct { offset, .. },
            ) => {
                let base = offset
                    .checked_sub(route.head_offset())
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let mut outcome = Ok(());
                route.visit_leaves(|pair, leaf| {
                    if outcome.is_err() {
                        return;
                    }
                    outcome = (|| {
                        for side in 0..2 {
                            let position = base + leaf + side;
                            let slot = words
                                .get_mut(position)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                            let mut word = slot
                                .decode_execution()
                                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                            remap_value(children[pair * 2 + side], &mut word)?;
                            *slot = ObjectStorageWord::execution(word);
                        }
                        Ok(())
                    })();
                });
                outcome?;
            }
            (
                TermBuildNode::FlatMap {
                    pair_count,
                    children,
                },
                TermBuildNodePlacement::Direct { offset, .. },
            ) => {
                if children.len()
                    != pair_count
                        .checked_mul(2)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let value_base = offset
                    .checked_add(3)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let key_base = value_base
                    .checked_add(*pair_count)
                    .and_then(|index| index.checked_add(1))
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                for pair in 0..*pair_count {
                    for (value, base) in [
                        (children[pair * 2 + 1], value_base),
                        (children[pair * 2], key_base),
                    ] {
                        let position = base
                            .checked_add(pair)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let word_slot = words
                            .get_mut(position)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let mut word = word_slot
                            .decode_execution()
                            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        remap_value(value, &mut word)?;
                        *word_slot = ObjectStorageWord::execution(word);
                    }
                }
            }
            (
                TermBuildNode::Binary {
                    payload: Some(TermBuildBinaryPayload::Leased(binary)),
                    ..
                },
                TermBuildNodePlacement::Binary { offset, .. },
            ) => {
                let lease_word = offset + 4 + usize::from(binary.writable_active);
                let word_slot = words
                    .get(lease_word)
                    .copied()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    .decode_execution()
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let (rewritten, generation) =
                    remap_cold_append_word(source, first_logical_slot, slots, word_slot)
                        .map_err(map_term_build_relocation_rejection)?;
                if generation.is_none() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                words[lease_word] = ObjectStorageWord::execution(rewritten);
                words[lease_word + 1] = ObjectStorageWord::from_raw(
                    generation
                        .expect("the leased descriptor maps to a prepared cold slot")
                        .get(),
                );
            }
            _ => {}
        }
    }

    for (ordinal, (record_plan, record, _)) in records.iter_mut().enumerate() {
        record_plan.index = *slots
            .get(ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let Some(record) = record.as_mut() else {
            continue;
        };
        let rewrite_child = |word: &mut ExecutionWord| {
            *word = remap_cold_append_word(source, first_logical_slot, slots, *word)
                .map_err(map_term_build_relocation_rejection)?
                .0;
            Ok::<_, RegionSetTermBuildRejection>(())
        };
        match record {
            PreparedTermBuildTailRecord::PendingBigInt { .. } => {}
            PreparedTermBuildTailRecord::Resident(record) => match record {
                ColdRecord::Fun(record) => {
                    for word in &mut record.children.slots {
                        rewrite_child(word)?;
                    }
                }
                ColdRecord::MatchContext(record) => rewrite_child(&mut record.source)?,
                ColdRecord::NativeRecord(record) => {
                    for word in &mut record.children.slots {
                        rewrite_child(word)?;
                    }
                }
                _ => {}
            },
        }
    }

    *exported_root = remap_cold_append_word(source, first_logical_slot, slots, *exported_root)
        .map_err(map_term_build_relocation_rejection)?
        .0;
    Ok(())
}

struct B5Draft {
    core: Option<ControlBox<RegionSetCore, OriginAllocator>>,
    plan: B5LayoutPlan,
    new_object_placement: HeapObjectPlacement,
}

impl B5Draft {
    fn new(
        plan: B5LayoutPlan,
        marker: PublicationTargetMarker,
        allocator: OriginAllocator,
    ) -> Result<Self, B5BuildRejection> {
        let mut core =
            RegionSetCore::prepare(marker, plan.descriptor.unwrap_or_default(), allocator)?;
        let area_count = plan
            .records
            .iter()
            .filter(|record| record.kind == DescriptorRecordKind::ResidentLiteralArea)
            .count();
        if let Some(slots) = core.prepare_literal_area_slot_capacity(area_count)? {
            core.literal_area_slots = slots;
        }
        Ok(Self {
            core: Some(core),
            plan,
            new_object_placement: HeapObjectPlacement::Heap,
        })
    }

    fn core(&self) -> &RegionSetCore {
        self.core
            .as_deref()
            .expect("a private draft retains its core")
    }

    fn literal_area_binding(
        &self,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<(ColdDescriptorSlot, &ResidentLiteralArea), B5RelocationRejection> {
        let index = usize::try_from(
            reference
                .owner_slot()
                .checked_sub(1)
                .ok_or(B5RelocationRejection::ExternalSlotOutOfBounds { location })?,
        )
        .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
        if index >= self.core().descriptor.cold_len {
            return Err(B5RelocationRejection::ExternalSlotOutOfBounds { location });
        }
        let slot = self
            .core()
            .cold
            .get(index)
            .ok_or(B5ProjectionRejection::SlotOutOfBounds)?;
        let plan = self
            .plan
            .records
            .get(index)
            .ok_or(B5ProjectionRejection::SlotOutOfBounds)?;
        if plan.index != index
            || plan.kind != DescriptorRecordKind::ResidentLiteralArea
            || slot.record.kind() != DescriptorRecordKind::ResidentLiteralArea
        {
            return Err(B5RelocationRejection::ExternalShapeMismatch { location });
        }
        let area = slot.record.literal_area();
        let root = area.resolve_external_root(reference).ok_or(
            B5RelocationRejection::ExternalOffsetNotRoot {
                location,
                offset: reference.word_offset(),
            },
        )?;
        if !area.contains_public_root(root) {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        Ok((
            ColdDescriptorSlot {
                generation: slot.generation,
                age: slot.age,
                placement: slot.placement,
            },
            area,
        ))
    }

    fn core_mut(&mut self) -> &mut RegionSetCore {
        self.core
            .as_deref_mut()
            .expect("a private draft retains its core")
    }

    fn validate_before_publication(
        &self,
        expected_descriptor: Option<CanonicalDescriptor>,
    ) -> Result<(), B5BuildRejection> {
        let core = self.core();
        core.validate_geometry()
            .map_err(|_| B5BuildRejection::InvalidAllocationLayout)?;
        if core.descriptor != expected_descriptor.unwrap_or_default()
            || core.cold.len() != self.plan.records.len()
        {
            return Err(B5BuildRejection::InvalidAllocationLayout);
        }
        for (index, (slot, plan)) in core.cold.iter().zip(&self.plan.records).enumerate() {
            if slot.record.kind() != plan.kind || plan.index != index {
                return Err(B5BuildRejection::MissingDescriptorInput);
            }
        }
        Ok(())
    }

    fn publish(mut self) -> Result<RegionSetOwner, B5RelocationRejection> {
        let mut owner = RegionSetOwner {
            core: self.core.take(),
        };
        let stock = collection::semantic_heap_observation(&owner, None, None, None)?.0;
        owner
            .core
            .as_deref_mut()
            .expect("a private draft retains its core")
            .heap_word_stock = stock;
        Ok(owner)
    }

    fn publish_with_heap_word_stock(
        mut self,
        stock: RegionSetHeapWordObservation,
    ) -> RegionSetOwner {
        let mut owner = RegionSetOwner {
            core: self.core.take(),
        };
        owner
            .core
            .as_deref_mut()
            .expect("a private draft retains its core")
            .heap_word_stock = stock;
        owner
    }
}

impl Drop for B5Draft {
    fn drop(&mut self) {
        if let Some(core) = self.core.as_mut() {
            let _incident = core.retire_records();
            #[cfg(test)]
            if _incident.is_some() {
                update_test_lifecycle(|snapshot| {
                    snapshot.draft_descriptor_retirement_incidents += 1
                });
            }
        }
    }
}

impl RegionSetOwner {
    /// Terminal placeholder while a transaction owns the complete owner.
    fn withdrawn() -> Self {
        Self { core: None }
    }

    /// Move the complete owner through one allocation-free transaction.
    /// Unwinding drops the moved owner through its contained terminal path and
    /// leaves this holder withdrawn instead of restoring a partial owner.
    fn with_owned<R>(&mut self, operation: impl FnOnce(Self) -> (Self, R)) -> R {
        let owner = std::mem::replace(self, Self::withdrawn());
        let (owner, result) = operation(owner);
        *self = owner;
        result
    }

    /// Construct the sole empty RegionSet for one production process heap.
    ///
    /// The scheduler lease supplies the VM-wide term-domain clock. The
    /// returned move-only owner contains the complete heap authority; it
    /// retains neither the lease nor a second domain owner.
    ///
    /// # Errors
    ///
    /// Returns a typed term-domain, allocation, or layout rejection before
    /// publishing an owner.
    #[doc(hidden)]
    pub fn new_empty(lease: &SchedulerTermLease) -> Result<Self, RegionSetOwnerBuildRejection> {
        Self::build_empty(lease)
    }

    /// Build an empty owner with explicit young and cold capacities.
    ///
    /// # Errors
    ///
    /// Returns a typed term-domain, allocation, or layout rejection before
    /// publishing an owner.
    #[doc(hidden)]
    pub fn new_with_capacity(
        lease: &SchedulerTermLease,
        young_capacity: usize,
        cold_capacity: usize,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        let marker = lease
            .mint_publication_target_marker()
            .map_err(RegionSetOwnerBuildRejection::TermDomain)?;
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.allocation_attempts += 1);
        let defaults = CanonicalDescriptor::default();
        let descriptor = CanonicalDescriptor {
            young_capacity: young_capacity.max(defaults.young_capacity),
            cold_capacity: cold_capacity.max(defaults.cold_capacity),
            ..defaults
        };
        let core = RegionSetCore::prepare(marker, descriptor, capture_allocator())
            .map_err(map_empty_build_rejection)?;
        Ok(Self { core: Some(core) })
    }

    /// Mint the nil value under this exact process owner.
    ///
    /// The returned word is inert. It does not carry owner access and remains
    /// usable only while a surrounding process scope retains this owner.
    #[doc(hidden)]
    #[must_use]
    pub const fn nil_word(&self) -> ExecutionWord {
        let _ = self;
        ExecutionWord::nil()
    }

    /// Mint the canonical zero-word empty tuple under this exact process owner.
    #[doc(hidden)]
    #[must_use]
    pub const fn empty_tuple_word(&self) -> ExecutionWord {
        let _ = self;
        ExecutionWord::empty_tuple()
    }

    /// Mint the interpreter-private non-value sentinel under this exact
    /// process owner.
    ///
    /// The sentinel is lawful only in interpreter control slots such as X0
    /// during catch transfer. It is never a BEAM value and term projection
    /// continues to reject it.
    #[doc(hidden)]
    #[must_use]
    pub const fn non_value_word(&self) -> ExecutionWord {
        let _ = self;
        ExecutionWord::non_value()
    }

    /// Mint one signed small integer under this exact process owner.
    ///
    /// # Errors
    ///
    /// Rejects values outside the signed i60 immediate range.
    #[doc(hidden)]
    #[inline(always)]
    pub fn small_word(&self, value: i64) -> Result<ExecutionWord, ExecutionWordError> {
        let _ = self;
        ExecutionWord::small(value)
    }

    /// Encode a borrowed Internal PID in this exact owner's VM.
    ///
    /// No identity owner is cloned. The surrounding process scope retains the
    /// heap and its VM proof until the returned inert word is published.
    ///
    /// # Errors
    /// Rejects a closed owner, foreign or External identity, or invalid ID.
    #[doc(hidden)]
    #[inline]
    pub fn local_pid_word(
        &self,
        identity: &Pid,
    ) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
        let core = self
            .core
            .as_ref()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let (id, serial) = identity
            .internal_parts_in_vm(&core.vm)
            .ok_or(RegionSetTermBuildRejection::PidIdentity)?;
        ExecutionWord::local_pid(id, serial).map_err(|_| RegionSetTermBuildRejection::PidIdentity)
    }

    /// Mint one canonical atom immediate under this exact process owner.
    ///
    /// # Errors
    ///
    /// Rejects an atom index outside the execution-word payload.
    #[doc(hidden)]
    #[inline]
    pub fn atom_word(&self, atom: &crate::AtomIndex) -> Result<ExecutionWord, ExecutionWordError> {
        let _ = self;
        ExecutionWord::atom(atom.index())
    }

    fn current_descriptor(&self) -> Result<CanonicalDescriptor, B5ProjectionRejection> {
        Ok(self.live_header()?.descriptor)
    }

    /// Return both occupied direct-word extents from one checked physical header.
    ///
    /// This immutable projection retains no descriptor or lifecycle authority.
    ///
    /// # Panics
    ///
    /// Panics if the owner is closed or its published header is malformed.
    #[doc(hidden)]
    #[must_use]
    pub fn generation_word_lens(&self) -> (usize, usize) {
        let descriptor = self
            .current_descriptor()
            .expect("a published RegionSet retains a valid canonical descriptor");
        (descriptor.young_len, descriptor.old_len)
    }

    /// Return `(young_contiguous, young_total, old_total, young_survivors)` excluding imported module literals.
    ///
    /// This completes in O(1) from the published descriptor.
    #[doc(hidden)]
    #[must_use]
    pub fn semantic_direct_word_lens(&self) -> (usize, usize, usize, usize) {
        let (young_total, old_total) = self.generation_word_lens();
        (
            self.young_heap_word_len(),
            young_total,
            old_total,
            self.young_survivor_word_len(),
        )
    }

    /// Return semantic direct young and old word lengths, excluding imported module literals.
    ///
    /// This completes in O(1) from the published descriptor.
    #[doc(hidden)]
    #[must_use]
    pub fn semantic_direct_young_and_old_word_len(&self) -> (usize, usize) {
        let (young_contiguous, _, old_total, _) = self.semantic_direct_word_lens();
        (young_contiguous, old_total)
    }

    /// Return semantic generation word lengths (young_words, old_words), excluding imported module literals.
    ///
    /// This completes in O(1) from the published descriptor.
    #[doc(hidden)]
    #[must_use]
    pub fn semantic_generation_word_lens(&self) -> (usize, usize) {
        let (_, young_total, old_total, _) = self.semantic_direct_word_lens();
        (young_total, old_total)
    }

    /// Return semantic young survivor direct-word length (mature prefix), excluding imported module literals.
    ///
    /// This completes in O(1) from the published descriptor.
    #[doc(hidden)]
    #[must_use]
    pub fn semantic_young_survivor_word_len(&self) -> usize {
        self.semantic_direct_word_lens().3
    }

    /// Observe the committed ordinary heap-word stock and original mature prefix.
    ///
    /// The stock follows the current census contract and is maintained at
    /// publication boundaries. It is not cumulative construction work or a
    /// complete count of every cold record family. The exact directory census
    /// remains the publication and test oracle.
    ///
    /// # Panics
    /// Panics if the published owner geometry is invalid.
    #[doc(hidden)]
    #[must_use]
    pub fn heap_word_observation(&self) -> RegionSetHeapWordObservation {
        self.heap_word_observation_in(None)
    }

    fn heap_word_observation_in(
        &self,
        qualified_core: Option<&RegionSetCore>,
    ) -> RegionSetHeapWordObservation {
        if let Some(core) = qualified_core {
            return core.heap_word_stock;
        }
        LiveB5Source::open_region_set_detach(self)
            .expect("published ordinary objects retain qualified semantic extents");
        self.core
            .as_deref()
            .expect("a borrowed RegionSet owner retains one live core")
            .heap_word_stock
    }

    /// Return the list of live refc binaries for `process_info(Pid, binary)`.
    #[doc(hidden)]
    #[must_use]
    pub fn collect_live_binary_process_info(&self) -> Vec<(usize, usize, usize)> {
        collection::collect_live_binary_process_info(self)
    }

    /// Return occupied cold record storage in machine words.
    ///
    /// Vacant reserve, direct regions and descriptor slots are excluded.
    /// Typed payloads occupy fixed-size enum seats and selected payload boxes.
    /// Exact box extents are maintained at publication and withdrawal; no
    /// directory walk occurs.
    ///
    /// # Panics
    ///
    /// Panics if the owner is closed or its published record extents are malformed.
    #[doc(hidden)]
    #[must_use]
    pub fn occupied_cold_record_words(&self) -> usize {
        self.occupied_cold_record_words_in(None)
    }

    fn occupied_cold_record_words_in(&self, qualified_core: Option<&RegionSetCore>) -> usize {
        let source = LiveB5Source::open_detach_in(self, qualified_core)
            .expect("a published RegionSet retains checked physical storage");
        let bytes = source
            .core
            .cold_occupied
            .checked_mul(size_of::<ColdRecord>())
            .expect("occupied cold payload bytes fit the original record extent");
        let bytes = bytes
            .checked_add(source.core.boxed_record_bytes())
            .expect("prepared cold capacity bounds occupied payload bytes");
        bytes.div_ceil(size_of::<ExecutionWord>())
    }

    /// Return the exact occupied young direct-word extent.
    ///
    /// # Panics
    ///
    /// Panics if the uniquely owned published RegionSet header is malformed.
    #[doc(hidden)]
    #[must_use]
    pub fn young_word_len(&self) -> usize {
        self.current_descriptor()
            .expect("a published RegionSet retains a valid canonical descriptor")
            .young_len
    }

    /// Return the original mature prefix in young direct-word units.
    ///
    /// Physical growth preserves this ordinal. Fresh appends do not advance
    /// it; successful collection publishes the surviving young prefix.
    /// Cold-object semantic occupancy remains a separate stopped observation.
    ///
    /// # Panics
    ///
    /// Panics if the published RegionSet header is malformed.
    #[doc(hidden)]
    #[must_use]
    pub fn young_survivor_word_len(&self) -> usize {
        self.current_descriptor()
            .expect("a published RegionSet retains its original mature prefix")
            .young_survivor_words
    }

    /// Return the direct young words retained as message fragments.
    ///
    /// # Panics
    /// Panics if the published RegionSet header is malformed.
    #[doc(hidden)]
    #[must_use]
    pub fn young_fragment_word_len(&self) -> usize {
        self.current_descriptor()
            .expect("a published RegionSet retains its descriptor")
            .young_fragment_words
    }

    /// Read direct words occupying the original contiguous young block.
    /// Physical fragment storage remains owned and rooted by this RegionSet.
    ///
    /// # Panics
    /// Panics if the published descriptor has inconsistent occupied extents.
    #[doc(hidden)]
    #[must_use]
    pub fn young_heap_word_len(&self) -> usize {
        let descriptor = self
            .current_descriptor()
            .expect("a published RegionSet retains its descriptor");
        descriptor
            .young_len
            .checked_sub(descriptor.young_fragment_words)
            .expect("fragment words are part of young storage")
    }

    /// Return the exact occupied old direct-word extent.
    ///
    /// # Panics
    ///
    /// Panics if the uniquely owned published RegionSet header is malformed.
    #[doc(hidden)]
    #[must_use]
    pub fn old_word_len(&self) -> usize {
        self.current_descriptor()
            .expect("a published RegionSet retains a valid canonical descriptor")
            .old_len
    }

    /// Compact both direct generations and the cold descriptor cohort from
    /// one complete stopped mutable root view.
    ///
    /// Root slots are rewritten only after the replacement owner publishes.
    /// Any prepublication failure restores this exact owner and leaves every
    /// caller slot unchanged.
    ///
    /// # Errors
    ///
    /// Returns the first prepublication domain, root, allocation, or storage
    /// rejection. The owner remains installed in every result. A retirement
    /// incident after publication is reported only by the committed outcome.
    #[doc(hidden)]
    pub fn compact_stopped_roots(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
    ) -> Result<RegionSetCollectionCommit, RegionSetCollectionRejection> {
        self.compact_stopped_roots_with_excluded_range(lease, kind, roots, None)
    }

    /// Whether installed metadata may contain a literal-area-backed value.
    ///
    /// This is only a fast rejection before an exact reachable-root detach.
    /// A literal-area binding has no persistent/module discriminator, so any
    /// such binding is conservatively included. The root detach determines
    /// actual reachability and provenance.
    #[doc(hidden)]
    pub fn has_persistent_literal_origins(&self) -> bool {
        self.live_header().is_ok_and(|header| {
            header
                .cold
                .iter()
                .take(header.descriptor.cold_len)
                .any(|slot| slot.record.kind() == DescriptorRecordKind::ResidentLiteralArea)
        })
    }

    /// Whether installed metadata may reference this exact literal area.
    ///
    /// This is a fast negative for a caller without a complete root inventory.
    /// It does not prove reachability or grant permission to release the area.
    #[doc(hidden)]
    #[must_use]
    pub fn may_reference_literal_area(&self, area: &ResidentLiteralArea) -> bool {
        self.live_header().is_ok_and(|header| {
            header
                .cold
                .iter()
                .take(header.descriptor.cold_len)
                .any(|slot| {
                    slot.record.kind() == DescriptorRecordKind::ResidentLiteralArea
                        && slot.record.literal_area().same_source(area)
                })
        })
    }

    /// Copy this retired binding's resident literal objects into OLD.
    ///
    /// The target must complete its ordinary Major first and retain the same
    /// exclusive source through this operation. Other objects keep their age;
    /// aliases are rewritten by the original complete-root relocation plan.
    /// Actual binary leases become owned, without settling process-vheap
    /// credit or completed-GC counters here.
    ///
    /// # Errors
    ///
    /// Returns source, root or allocation refusal before changing the owner
    /// or any caller root. The original release capability remains borrowed.
    ///
    /// # Panics
    ///
    /// Panics if the prepared relocation loses its original source owner.
    #[doc(hidden)]
    pub fn copy_retired_persistent_literals(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        release: &super::super::persistent_term_store::ResidentPersistentTermRelease,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetCollectionRejection> {
        let Some(area) = release.area() else {
            return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
        };
        self.copy_retired_literal_area(lease, roots, area)
    }

    /// Relocate one retired immutable literal area into owned OLD storage.
    ///
    /// The source stays retained until the caller completes every target.
    /// This operation follows the original complete Major and preserves the
    /// area-relative sharing graph while rewriting only qualified roots.
    #[doc(hidden)]
    pub fn copy_retired_literal_area(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        area: &ResidentLiteralArea,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetCollectionRejection> {
        self.copy_retired_literal_area_with_fragment_source(
            lease,
            roots,
            area,
            &literal_area_scan::NoRetainedFragments,
        )
    }

    /// Preserve every selected off-heap carrier's attached allocations while
    /// materializing this retired area. Refreshed receipts publish with the
    /// same owner commit and retain their original carrier order.
    #[doc(hidden)]
    pub fn copy_retired_literal_area_with_fragment_source(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        area: &ResidentLiteralArea,
        fragments: &dyn RegionSetRetainedFragmentSource,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetCollectionRejection> {
        self.copy_retired_literal_area_with_fragments_and_faults(
            lease,
            roots,
            area,
            fragments,
            None,
            &RelocationFaultSelector::default(),
        )
    }

    /// Copy retired literal edges and preserve the active merge's proof only
    /// through this original, allocation-free relocation commit.
    ///
    /// # Errors
    /// Rejects changed original roots, an unready area or refused preparation
    /// without changing the source owner, roots or merge proof.
    #[doc(hidden)]
    pub fn copy_retired_literal_area_with_flat_merge_refresh(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        area: &ResidentLiteralArea,
        fragments: &dyn RegionSetRetainedFragmentSource,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetCollectionRejection> {
        self.copy_retired_literal_area_with_fragments_and_faults(
            lease,
            roots,
            area,
            fragments,
            flat_merge,
            &RelocationFaultSelector::default(),
        )
    }

    #[cfg(test)]
    fn copy_retired_persistent_literals_with_faults(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        release: &super::super::persistent_term_store::ResidentPersistentTermRelease,
        faults: &RelocationFaultSelector,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetCollectionRejection> {
        let Some(area) = release.area() else {
            return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
        };
        self.copy_retired_literal_area_with_faults(lease, roots, area, faults)
    }

    #[cfg(test)]
    fn copy_retired_literal_area_with_faults(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        area: &ResidentLiteralArea,
        faults: &RelocationFaultSelector,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetCollectionRejection> {
        self.copy_retired_literal_area_with_fragments_and_faults(
            lease,
            roots,
            area,
            &literal_area_scan::NoRetainedFragments,
            None,
            faults,
        )
    }

    fn copy_retired_literal_area_with_fragments_and_faults(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        area: &ResidentLiteralArea,
        fragments: &dyn RegionSetRetainedFragmentSource,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
        faults: &RelocationFaultSelector,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetCollectionRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetCollectionRejection::TermDomain)?;
        if let Some(refresh) = &flat_merge {
            refresh
                .validate(self, &identity, roots)
                .map_err(|_| RegionSetCollectionRejection::DeferredSourceChanged)?;
        }
        if !area.is_retiring()
            || area.outstanding_admissions() != 0
            || !area.belongs_to_vm(&lease.vm_identity_domain())
        {
            return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
        }
        for (index, root) in roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|rejection| RegionSetCollectionRejection::Root { index, rejection })?;
        }
        if self.is_empty() == Ok(true) {
            if fragments.retained_fragment_count() != 0 {
                return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
            }
            return Ok(RegionSetLiteralReleaseCommit {
                retirement_incident: false,
                message_progress: Box::new([]),
                budget_yield: false,
                retained_fragment_spans: Box::new([]),
            });
        }
        let source = LiveB5Source::open(self).map_err(map_production_collection_rejection)?;
        // Major leaves ordinary direct allocations in the survivor prefix.
        // Attached fragments keep their separate Fresh suffix through Major.
        if source.descriptor.old_len != 0
            || source
                .descriptor
                .young_len
                .checked_sub(source.descriptor.young_fragment_words)
                != Some(source.descriptor.young_survivor_words)
        {
            return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
        }
        let mut trace = match self
            .prepare_stopped_collection_with_admission(
                Some(lease),
                roots,
                B5CollectionMode::Preserve,
                None,
                faults,
                |_| false,
                |_| unreachable!("literal release only retains the original trace"),
            )
            .map_err(map_production_collection_rejection)?
        {
            PreparedB5CollectionAttempt::Deferred(trace) => trace,
            PreparedB5CollectionAttempt::Ready(_) => unreachable!("literal copy retains its trace"),
        };
        let prepared = self
            .finish_stopped_collection_trace_with_fragments(
                Some(lease),
                roots,
                source,
                &mut trace,
                0,
                Some(area),
                fragments,
                faults,
            )
            .map_err(map_production_collection_rejection)?;
        self.with_owned(|owner| {
            let success = owner.commit_prepared_collection(prepared);
            if let Some(refresh) = flat_merge {
                refresh.refresh(&success.owner, lease, &success.roots);
            }
            roots.copy_from_slice(&success.roots);
            let result = Ok(RegionSetLiteralReleaseCommit {
                retirement_incident: success.retirement_incident.is_some(),
                message_progress: Box::new([]),
                budget_yield: false,
                retained_fragment_spans: success.retained_fragment_spans,
            });
            (success.owner, result)
        })
    }

    /// Compact from one complete root view while attributing graph
    /// reachability exclusive to one contiguous root subrange.
    ///
    /// The range is validated before the owner is withdrawn. It affects only
    /// the scalar report; every root remains live and is rewritten normally.
    #[doc(hidden)]
    pub fn compact_stopped_roots_with_excluded_range(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
        excluded: Option<RegionSetCollectionRootRange>,
    ) -> Result<RegionSetCollectionCommit, RegionSetCollectionRejection> {
        self.compact_stopped_roots_with_collection_admission(lease, kind, roots, excluded, |_| true)
            .map(|commit| commit.expect("unconditional collection admission cannot refuse"))
    }

    /// Admit the original stopped collection after exact root attribution and
    /// before allocating its replacement. A false answer leaves source roots,
    /// generation and backing unchanged and returns no collection commit.
    /// The callback receives only the original scalar exclusion report.
    ///
    /// # Errors
    ///
    /// Returns the original domain, root, allocation or storage rejection
    /// without publishing a replacement or rewriting caller roots.
    #[doc(hidden)]
    pub fn compact_stopped_roots_with_collection_admission(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
        excluded: Option<RegionSetCollectionRootRange>,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
    ) -> Result<Option<RegionSetCollectionCommit>, RegionSetCollectionRejection> {
        self.compact_stopped_roots_with_retained_admission(lease, kind, roots, excluded, admit)
            .map(Result::ok)
    }

    /// Retain the original trace on admission refusal so the same collection
    /// can resume without another reachability walk. Until the plan resumes
    /// or is discarded, the caller must keep the source heap and its complete
    /// root inventory quiescent. Scalar source validation does not authorize
    /// in-place mutation between these operations.
    /// Admission receives only the original scalar exclusion report.
    /// This preserves admission and reachability semantics; resumption still
    /// uses the original checked layout and complete candidate validation.
    ///
    /// # Errors
    /// Returns original domain, root, allocation and storage refusals before
    /// publication. A deferred result leaves source ownership unchanged.
    #[doc(hidden)]
    pub fn compact_stopped_roots_with_retained_admission(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
        excluded: Option<RegionSetCollectionRootRange>,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
    ) -> Result<
        Result<RegionSetCollectionCommit, RegionSetDeferredCollection>,
        RegionSetCollectionRejection,
    > {
        self.compact_stopped_roots_with_admitted_layout(lease, kind, roots, excluded, admit, |_| 0)
    }

    /// Select physical geometry only after original exclusion-only admission.
    /// A deferred trace retains no geometry decision or borrowed callback.
    ///
    /// # Errors
    /// Returns allocation or validation refusal without publishing the candidate.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "original admission and post-allow geometry have distinct failure boundaries"
    )]
    pub fn compact_stopped_roots_with_admitted_layout(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
        excluded: Option<RegionSetCollectionRootRange>,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<
        Result<RegionSetCollectionCommit, RegionSetDeferredCollection>,
        RegionSetCollectionRejection,
    > {
        self.compact_stopped_roots_with_admitted_layout_and_fragments(
            lease,
            kind,
            roots,
            excluded.map(RegionSetCollectionRootSelection::Range),
            &literal_area_scan::NoRetainedFragments,
            admit,
            select_layout,
        )
    }

    /// Run the original collection with a semantic root selection and exact
    /// off-heap carrier receipts. The selected roots affect only exclusive
    /// admission; the receipts retain whole attached allocation components.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the original collection has separate semantic and physical sources"
    )]
    pub fn compact_stopped_roots_with_admitted_layout_and_fragments(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
        excluded: Option<RegionSetCollectionRootSelection<'_>>,
        fragments: &dyn RegionSetRetainedFragmentSource,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<
        Result<RegionSetCollectionCommit, RegionSetDeferredCollection>,
        RegionSetCollectionRejection,
    > {
        self.compact_stopped_roots_with_flat_merge_refresh(
            lease,
            kind,
            roots,
            excluded,
            fragments,
            None,
            admit,
            select_layout,
        )
    }

    /// Collect with reusable workspace lent by the actual scheduler worker.
    ///
    /// Complete roots, admission, Fragment remaps and flat-merge refresh keep
    /// their ordinary transaction. The workspace retains only cleared buffers.
    ///
    /// # Errors
    /// Returns the same precommit domain, root, admission and storage refusals
    /// as ordinary collection, leaving the original owner unchanged.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn compact_stopped_roots_with_scratch(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
        excluded: Option<RegionSetCollectionRootSelection<'_>>,
        fragments: &dyn RegionSetRetainedFragmentSource,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
        scratch: &mut RegionSetGcScratch,
    ) -> Result<
        Result<RegionSetCollectionCommit, RegionSetDeferredCollection>,
        RegionSetCollectionRejection,
    > {
        self.compact_stopped_roots_with_flat_merge_refresh_inner_in_scratch(
            lease,
            kind,
            roots,
            excluded,
            fragments,
            flat_merge,
            admit,
            select_layout,
            RelocationFaultSelector::default(),
            scratch,
        )
    }

    /// Collect and refresh an active Flat merge only from the actual original
    /// and rewritten root buffers. Raw semantic refresh cannot carry its proof.
    ///
    /// # Errors
    /// Rejects changed original sources, root layout or collection preparation
    /// without changing the owner, roots or merge proof.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn compact_stopped_roots_with_flat_merge_refresh(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
        excluded: Option<RegionSetCollectionRootSelection<'_>>,
        fragments: &dyn RegionSetRetainedFragmentSource,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<
        Result<RegionSetCollectionCommit, RegionSetDeferredCollection>,
        RegionSetCollectionRejection,
    > {
        self.compact_stopped_roots_with_flat_merge_refresh_inner(
            lease,
            kind,
            roots,
            excluded,
            fragments,
            flat_merge,
            admit,
            select_layout,
            RelocationFaultSelector::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn compact_stopped_roots_with_flat_merge_refresh_inner(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
        excluded: Option<RegionSetCollectionRootSelection<'_>>,
        fragments: &dyn RegionSetRetainedFragmentSource,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
        faults: RelocationFaultSelector,
    ) -> Result<
        Result<RegionSetCollectionCommit, RegionSetDeferredCollection>,
        RegionSetCollectionRejection,
    > {
        self.compact_stopped_roots_with_flat_merge_refresh_inner_in_scratch(
            lease,
            kind,
            roots,
            excluded,
            fragments,
            flat_merge,
            admit,
            select_layout,
            faults,
            &mut RegionSetGcScratch::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn compact_stopped_roots_with_flat_merge_refresh_inner_in_scratch(
        &mut self,
        lease: &SchedulerTermLease,
        kind: RegionSetCollectionKind,
        roots: &mut [ExecutionWord],
        excluded: Option<RegionSetCollectionRootSelection<'_>>,
        fragments: &dyn RegionSetRetainedFragmentSource,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
        faults: RelocationFaultSelector,
        scratch: &mut RegionSetGcScratch,
    ) -> Result<
        Result<RegionSetCollectionCommit, RegionSetDeferredCollection>,
        RegionSetCollectionRejection,
    > {
        match excluded {
            Some(RegionSetCollectionRootSelection::Range(range))
                if range.checked_end(roots.len()).is_none() =>
            {
                return Err(RegionSetCollectionRejection::RootRange {
                    start: range.start,
                    len: range.len,
                    roots: roots.len(),
                });
            }
            Some(RegionSetCollectionRootSelection::Placements(placements))
                if placements.len() != roots.len() =>
            {
                return Err(RegionSetCollectionRejection::RootRange {
                    start: 0,
                    len: placements.len(),
                    roots: roots.len(),
                });
            }
            _ => {}
        }
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetCollectionRejection::TermDomain)?;
        if let Some(refresh) = &flat_merge {
            refresh
                .validate(self, &identity, roots)
                .map_err(|_| RegionSetCollectionRejection::DeferredSourceChanged)?;
        }
        {
            // This identity was minted from the same unchanged owner above.
            // Keep one lazy checked source for the complete input validation;
            // end its immutable loan before taking the owning transaction.
            let mut source = None;
            for (index, root) in roots.iter().copied().enumerate() {
                self.shallow_validate_root_word_with_open_source_after_identity(
                    &identity,
                    root,
                    &mut source,
                )
                .map_err(|rejection| RegionSetCollectionRejection::Root { index, rejection })?;
            }
        }
        self.with_owned(|owner| {
            match owner.collect_stopped_inner_with_fragments_in_scratch(
                Some(lease),
                &mut *roots,
                kind.into(),
                excluded,
                faults,
                fragments,
                admit,
                select_layout,
                scratch,
            ) {
                Ok(B5CollectionOutcome::Collected(success)) => {
                    if let Some(refresh) = flat_merge {
                        refresh.refresh(&success.owner, lease, success.roots);
                    }
                    let report = RegionSetCollectionReport {
                        reachable_young_objects: success.report.reachable_young_objects,
                        reachable_young_words: success.report.reachable_young_words,
                        reachable_old_objects: success.report.reachable_old_objects,
                        reachable_old_words: success.report.reachable_old_words,
                        reachable_descriptors: success.report.reachable_descriptors,
                        roots_rewritten: success.report.roots_rewritten,
                        young_binary_words: success.report.binary_vheap.young_words,
                        old_binary_words: success.report.binary_vheap.old_words,
                        promoted_heap_words: success.report.promoted_heap_words,
                        promoted_binary_words: success.report.promoted_binary_words,
                        young_binary_policy_words: success.report.young_binary_policy_words,
                        promoted_binary_policy_words: success.report.promoted_binary_policy_words,
                        young_binary_leases: success.report.binary_vheap.young_leases,
                        old_binary_leases: success.report.binary_vheap.old_leases,
                        excluded: success.report.excluded,
                    };
                    let result = Ok(Ok(RegionSetCollectionCommit {
                        report,
                        retirement_incident: success.retirement_incident.is_some(),
                        retained_fragment_spans: success.retained_fragment_spans,
                    }));
                    (success.owner, result)
                }
                Ok(B5CollectionOutcome::Refused {
                    owner,
                    roots: original_roots,
                    trace,
                }) => {
                    // Only a deferred trace needs an owned frozen root copy.
                    // Failure here still leaves the original source unchanged.
                    let mut input = Vec::new();
                    if input.try_reserve_exact(original_roots.len()).is_err()
                        || !has_exact_capacity(&input, original_roots.len())
                    {
                        return (owner, Err(RegionSetCollectionRejection::AllocationFailure));
                    }
                    input.extend_from_slice(original_roots);
                    let input = match finish_exact_box(input, original_roots.len()) {
                        Ok(input) => input,
                        Err(_) => {
                            return (owner, Err(RegionSetCollectionRejection::AllocationFailure));
                        }
                    };
                    let result = Ok(Err(RegionSetDeferredCollection {
                        identity,
                        kind,
                        roots: input,
                        trace,
                    }));
                    (owner, result)
                }
                Err(failure) => {
                    let result = Err(map_production_collection_rejection(failure.rejection));
                    (failure.owner, result)
                }
            }
        })
    }

    /// Consume the same original mark state after collection admission.
    ///
    /// The source heap and complete roots must remain quiescent from the
    /// deferred result until this call. A fresh lexical loan may restore that
    /// same owner; it must not mutate objects while the marks are retained.
    ///
    /// # Errors
    /// Returns the unchanged deferred plan on domain, changed-source,
    /// allocation or storage refusal. Caller roots remain unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the same move-only mark plan without another allocation"
    )]
    pub fn resume_deferred_collection(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        deferred: RegionSetDeferredCollection,
    ) -> Result<
        RegionSetCollectionCommit,
        (RegionSetDeferredCollection, RegionSetCollectionRejection),
    > {
        self.resume_deferred_collection_with_layout(lease, roots, deferred, |_| 0)
    }

    /// Select admitted geometry from the same original deferred marks.
    ///
    /// # Errors
    /// Returns the unchanged trace on source, geometry or candidate refusal.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "return the original move-only trace on refusal"
    )]
    pub fn resume_deferred_collection_with_layout(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        deferred: RegionSetDeferredCollection,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<
        RegionSetCollectionCommit,
        (RegionSetDeferredCollection, RegionSetCollectionRejection),
    > {
        self.resume_deferred_collection_with_layout_and_fragments(
            lease,
            roots,
            deferred,
            &literal_area_scan::NoRetainedFragments,
            select_layout,
        )
    }

    /// Resume the original frozen mark trace with current exact carrier loans.
    /// The source and every root must remain quiescent since first admission.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original deferred trace without allocating or changing its custody"
    )]
    pub fn resume_deferred_collection_with_layout_and_fragments(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        deferred: RegionSetDeferredCollection,
        fragments: &dyn RegionSetRetainedFragmentSource,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<
        RegionSetCollectionCommit,
        (RegionSetDeferredCollection, RegionSetCollectionRejection),
    > {
        self.resume_deferred_collection_with_flat_merge_refresh(
            lease,
            roots,
            deferred,
            fragments,
            None,
            select_layout,
        )
    }

    /// Resume original collection marks with the active merge loan validated
    /// against the unchanged source, then refresh only from actual output roots.
    ///
    /// # Errors
    /// Returns the original deferred marks on source or preparation refusal.
    /// The owner, roots and merge proof remain unchanged.
    #[doc(hidden)]
    #[allow(clippy::result_large_err, clippy::too_many_arguments)]
    pub fn resume_deferred_collection_with_flat_merge_refresh(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        deferred: RegionSetDeferredCollection,
        fragments: &dyn RegionSetRetainedFragmentSource,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<
        RegionSetCollectionCommit,
        (RegionSetDeferredCollection, RegionSetCollectionRejection),
    > {
        let kind = deferred.kind;
        self.resume_deferred_collection_as(
            lease,
            roots,
            deferred,
            kind,
            fragments,
            flat_merge,
            select_layout,
        )
    }

    /// Resume a deferred Minor as Full after the GC owner selects its policy.
    /// On refusal the retained trace and its matching effective kind return.
    #[doc(hidden)]
    #[allow(clippy::result_large_err, clippy::too_many_arguments)]
    pub fn resume_deferred_collection_as(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        mut deferred: RegionSetDeferredCollection,
        effective_kind: RegionSetCollectionKind,
        fragments: &dyn RegionSetRetainedFragmentSource,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<
        RegionSetCollectionCommit,
        (RegionSetDeferredCollection, RegionSetCollectionRejection),
    > {
        if deferred.kind != effective_kind
            && !(deferred.kind == RegionSetCollectionKind::Minor
                && effective_kind == RegionSetCollectionKind::Full)
        {
            return Err((
                deferred,
                RegionSetCollectionRejection::DeferredSourceChanged,
            ));
        }
        let identity = match self.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(error) => return Err((deferred, RegionSetCollectionRejection::TermDomain(error))),
        };
        if !deferred.identity.same_owner_generation(&identity) || roots != deferred.roots.as_ref() {
            return Err((
                deferred,
                RegionSetCollectionRejection::DeferredSourceChanged,
            ));
        }
        if let Some(refresh) = &flat_merge
            && refresh.validate(self, &identity, roots).is_err()
        {
            return Err((
                deferred,
                RegionSetCollectionRejection::DeferredSourceChanged,
            ));
        }
        let prepared = if let Some(trace) = deferred.trace.as_mut() {
            let source = match LiveB5Source::open(self) {
                Ok(source) => source,
                Err(error) => return Err((deferred, map_production_collection_rejection(error))),
            };
            if trace.descriptor != source.descriptor
                || trace.generation != source.marker().generation()
            {
                return Err((
                    deferred,
                    RegionSetCollectionRejection::DeferredSourceChanged,
                ));
            }
            if let Err(error) = self.retarget_collection_trace(
                &source,
                roots,
                trace,
                effective_kind.into(),
                fragments,
            ) {
                return Err((deferred, map_production_collection_rejection(error)));
            }
            deferred.kind = effective_kind;
            let facts = match self.marked_collection_facts_with_fragments(&source, trace, fragments)
            {
                Ok(facts) => facts,
                Err(error) => return Err((deferred, map_production_collection_rejection(error))),
            };
            let floor = select_layout(facts);
            match self.finish_stopped_collection_trace_with_fragments(
                Some(lease),
                roots,
                source,
                trace,
                floor,
                None,
                fragments,
                &RelocationFaultSelector::default(),
            ) {
                Ok(prepared) => Some(prepared),
                Err(error) => return Err((deferred, map_production_collection_rejection(error))),
            }
        } else {
            deferred.kind = effective_kind;
            if self.is_empty() != Ok(true) {
                return Err((
                    deferred,
                    RegionSetCollectionRejection::DeferredSourceChanged,
                ));
            }
            if fragments.retained_fragment_count() != 0 {
                return Err((
                    deferred,
                    RegionSetCollectionRejection::DeferredSourceChanged,
                ));
            }
            let floor = select_layout(RegionSetCollectionMarkedFacts::default());
            if floor != 0
                && matches!(
                    deferred.kind,
                    RegionSetCollectionKind::Minor | RegionSetCollectionKind::Full
                )
            {
                match self.prepare_stopped_collection_with_admission(
                    Some(lease),
                    roots,
                    deferred.kind.into(),
                    None,
                    &RelocationFaultSelector::default(),
                    |_| true,
                    |_| floor,
                ) {
                    Ok(PreparedB5CollectionAttempt::Ready(prepared)) => Some(prepared),
                    Ok(PreparedB5CollectionAttempt::Deferred(_)) => {
                        unreachable!("the original empty collection is admitted")
                    }
                    Err(error) => {
                        return Err((deferred, map_production_collection_rejection(error)));
                    }
                }
            } else {
                None
            }
        };
        self.with_owned(|owner| {
            let success = if let Some(prepared) = prepared {
                owner.commit_prepared_collection(prepared)
            } else {
                // Header-only owners have no reachability walk or destination.
                owner
                    .collect_stopped_inner_with_admission(
                        Some(lease),
                        deferred.roots,
                        deferred.kind.into(),
                        None,
                        RelocationFaultSelector::default(),
                        |_| true,
                        |_| 0,
                    )
                    .map(|outcome| match outcome {
                        B5CollectionOutcome::Collected(success) => {
                            success.map_roots(|roots| roots.into_vec())
                        }
                        B5CollectionOutcome::Refused { .. } => {
                            unreachable!("unconditional empty collection admission")
                        }
                    })
                    .unwrap_or_else(|_| unreachable!("the exact header-only source remains valid"))
            };
            if let Some(refresh) = flat_merge {
                refresh.refresh(&success.owner, lease, &success.roots);
            }
            roots.copy_from_slice(&success.roots);
            let result = Ok(RegionSetCollectionCommit {
                report: RegionSetCollectionReport {
                    reachable_young_objects: success.report.reachable_young_objects,
                    reachable_young_words: success.report.reachable_young_words,
                    reachable_old_objects: success.report.reachable_old_objects,
                    reachable_old_words: success.report.reachable_old_words,
                    reachable_descriptors: success.report.reachable_descriptors,
                    roots_rewritten: success.report.roots_rewritten,
                    young_binary_words: success.report.binary_vheap.young_words,
                    old_binary_words: success.report.binary_vheap.old_words,
                    promoted_heap_words: success.report.promoted_heap_words,
                    promoted_binary_words: success.report.promoted_binary_words,
                    young_binary_policy_words: success.report.young_binary_policy_words,
                    promoted_binary_policy_words: success.report.promoted_binary_policy_words,
                    young_binary_leases: success.report.binary_vheap.young_leases,
                    old_binary_leases: success.report.binary_vheap.old_leases,
                    excluded: success.report.excluded,
                },
                retirement_incident: success.retirement_incident.is_some(),
                retained_fragment_spans: success.retained_fragment_spans,
            });
            (success.owner, result)
        })
    }

    fn commit_active_writable_alias(
        &mut self,
        result_index: usize,
        alias: PreparedActiveWritableAlias,
        tail: &OwnedBitstringBytes,
        prepared_growth: Option<BinaryOwnerLease>,
    ) -> u64 {
        let result_header = ObjectStorageWord::header(alias.kind, 6)
            .expect("the fixed active writable window header remains representable");
        let core = self
            .core
            .as_mut()
            .expect("a stopped writer retains its original core");
        let slot = &mut core.cold[alias.source_slot_index];
        assert_eq!(slot.generation, alias.source_slot_generation);
        let descriptor = slot
            .record
            .binary_lease_mut()
            .expect("a checked active writer retains its full descriptor");
        assert!(descriptor.admits_writer_epoch(alias.source_epoch));
        assert!(prepared_growth.is_some() || descriptor.owner.active_writable_is_uniquely_owned());
        assert!(!descriptor.borrowed_immutable);
        let original_words = descriptor.retained_words();
        let generation = descriptor.generation;
        let copied_bits = descriptor
            .owner
            .append_active_writable(&tail.bytes, tail.bit_len, prepared_growth)
            .expect("all fallible append storage was prepared before publication");
        descriptor.writable_epoch = alias.result_epoch;
        descriptor.writable_active = true;
        descriptor
            .validate()
            .expect("the committed writable descriptor remains coherent");
        let replacement_words = descriptor.retained_words();
        descriptor.policy_credited_words = descriptor
            .policy_credited_words
            .checked_sub(original_words)
            .and_then(|words| words.checked_add(replacement_words))
            .expect("writable growth retains its original policy charge");
        core.update_binary_backing_stock(generation, original_words, replacement_words);
        core.young.words[result_index] = result_header;
        core.young.words[result_index + 2] = ObjectStorageWord::from_raw(alias.result_bit_len);
        core.young.words[result_index + 4] = ObjectStorageWord::from_raw(alias.result_epoch);
        copied_bits
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::type_complexity,
        reason = "one append transaction selects local or complete root coverage"
    )]
    fn install_active_writable_append_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        source_root_ordinal: usize,
        tail: OwnedBitstringBytes,
        mode: RegionSetWritableAppendMode,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        nonmoving_only: bool,
    ) -> Result<
        Result<RegionSetWritableAppendCommit, (Box<[ExecutionWord]>, OwnedBitstringBytes)>,
        RegionSetWritableAppendFailure,
    > {
        let reject = |existing_roots, tail, rejection| RegionSetWritableAppendFailure {
            existing_roots,
            tail,
            rejection,
        };
        let Some(source_word) = existing_roots.get(source_root_ordinal).copied() else {
            return Err(reject(
                existing_roots,
                tail,
                RegionSetWritableAppendRejection::SourceOrdinal,
            ));
        };
        let identity = match self.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::Build(
                        RegionSetTermBuildRejection::TermDomain(rejection),
                    ),
                ));
            }
        };
        for (index, root) in existing_roots.iter().copied().enumerate() {
            if let Err(rejection) = self.shallow_validate_root_word(&identity, root) {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Root {
                        index,
                        rejection,
                    }),
                ));
            }
        }

        let tail_bits = tail.bit_len;
        // The published owner already establishes the cold directory. Qualify
        // the selected window here; moving fallback validates the full source.
        let source = match LiveB5Source::open_region_set_detach(self) {
            Ok(source) => source,
            Err(rejection) => {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::Build(map_term_build_relocation_rejection(
                        rejection,
                    )),
                ));
            }
        };
        let checked_empty_tail = tail_bits == 0 && mode == RegionSetWritableAppendMode::Checked;
        let map_projection_rejection = |rejection| match rejection {
            RegionSetTermProjectionRejection::Allocation => RegionSetTermBuildRejection::Allocation,
            _ => RegionSetTermBuildRejection::OwnerStorageInvariant,
        };
        let (space, source_index, window, area_source, source_bit_len) = match source_word.decode()
        {
            Ok(DecodedExecutionWord::Direct(reference)) => {
                let (space, source_index, direct_kind) = match source
                    .direct_coordinate(reference, RelocationWordLocation::Root(source_root_ordinal))
                {
                    Ok(locus) => locus,
                    Err(rejection) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(
                                map_term_build_relocation_rejection(rejection),
                            ),
                        ));
                    }
                };
                if direct_kind != DirectKind::Boxed {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::NotBitstring,
                    ));
                }
                let header = match source.word(space, source_index) {
                    Ok(word) => match word.decode_control() {
                        Ok(ObjectStorageControl::Header(header)) => header,
                        Ok(_) | Err(_) => {
                            return Err(reject(
                                existing_roots,
                                tail,
                                RegionSetWritableAppendRejection::NotBitstring,
                            ));
                        }
                    },
                    Err(rejection) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(
                                map_term_build_relocation_rejection(rejection),
                            ),
                        ));
                    }
                };
                if !matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::NotBitstring,
                    ));
                }
                let window = match source.validate_binary_window(space, source_index, header) {
                    Ok(window) => window,
                    Err(rejection) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(
                                map_term_build_relocation_rejection(rejection),
                            ),
                        ));
                    }
                };
                (
                    Some(space),
                    Some(source_index),
                    Some(window),
                    None,
                    window.bit_len,
                )
            }
            Ok(DecodedExecutionWord::External(reference)) if checked_empty_tail => {
                let view = match term_ref::literal_area_object_view(
                    self,
                    &source,
                    reference,
                    reference.kind(),
                ) {
                    Ok(Some(view)) => view,
                    Ok(None) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::NotBitstring,
                        ));
                    }
                    Err(rejection) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(map_projection_rejection(
                                rejection,
                            )),
                        ));
                    }
                };
                match term_ref::literal_area_binary_match_bit_len(&view) {
                    Ok(Some(_)) => {
                        return Ok(Ok(RegionSetWritableAppendCommit {
                            rewritten_existing_roots: None,
                            exported_root: source_word,
                            copied_bits: 0,
                            replacement_young_binary_words: binary_vheap_base.young_binary_words,
                            replacement_old_binary_words: binary_vheap_base.old_binary_words,
                            retirement_incident: false,
                            allocation_words: 0,
                        }));
                    }
                    Ok(None) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::NotBitstring,
                        ));
                    }
                    Err(rejection) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(map_projection_rejection(
                                rejection,
                            )),
                        ));
                    }
                }
            }
            Ok(DecodedExecutionWord::External(reference)) => {
                let descriptor_kind = match (|| {
                    source
                        .validate_external(
                            reference,
                            RelocationWordLocation::Root(source_root_ordinal),
                        )
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    let slot = NonZeroU32::new(reference.owner_slot())
                        .ok_or(RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                    self.descriptor_reference_in_source(slot, Some(&source))
                        .map(|qualified| qualified.kind)
                        .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)
                })() {
                    Ok(kind) => kind,
                    Err(rejection) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(map_projection_rejection(
                                rejection,
                            )),
                        ));
                    }
                };
                if descriptor_kind != DescriptorRecordKind::ResidentLiteralArea {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::NotBitstring,
                    ));
                }
                let term = RegionSetTermRef {
                    owner: self,
                    source: Some(&source),
                    word: source_word,
                    _thread_bound: PhantomData,
                };
                let mut qualification = None;
                let prepared = match term
                    .prepare_binary_match_source_with_window(&source, &mut qualification)
                {
                    Ok(Some(prepared)) => prepared,
                    Ok(None) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::NotBitstring,
                        ));
                    }
                    Err(rejection) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(map_projection_rejection(
                                rejection,
                            )),
                        ));
                    }
                };
                let prepared = match prepared.into_owned() {
                    Ok(prepared) => prepared,
                    Err(rejection) => {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(map_projection_rejection(
                                rejection,
                            )),
                        ));
                    }
                };
                let bit_len = prepared.bit_len;
                (None, None, None, Some(prepared), bit_len)
            }
            Ok(_) | Err(_) => {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::NotBitstring,
                ));
            }
        };
        let Some(result_bit_len) = source_bit_len.checked_add(tail_bits) else {
            return Err(reject(
                existing_roots,
                tail,
                RegionSetWritableAppendRejection::SystemLimit,
            ));
        };
        if result_bit_len > BINARY_SYSTEM_LIMIT_BITS {
            return Err(reject(
                existing_roots,
                tail,
                RegionSetWritableAppendRejection::SystemLimit,
            ));
        }
        if checked_empty_tail {
            return Ok(Ok(RegionSetWritableAppendCommit {
                rewritten_existing_roots: None,
                exported_root: source_word,
                copied_bits: 0,
                replacement_young_binary_words: binary_vheap_base.young_binary_words,
                replacement_old_binary_words: binary_vheap_base.old_binary_words,
                retirement_incident: false,
                allocation_words: 0,
            }));
        }

        if nonmoving_only {
            let Some(end) = source.descriptor.young_len.checked_add(7) else {
                return Ok(Err((existing_roots, tail)));
            };
            if end > source.descriptor.young_capacity
                || !collection::direct_tail_fits(source.descriptor, end)
            {
                return Ok(Err((existing_roots, tail)));
            }
            for index in source.descriptor.young_len..end {
                let vacant = source
                    .start(DirectSpace::Young, index)
                    .map(|start| start == DirectStartShape::Vacant)
                    .unwrap_or(false)
                    && source.word(DirectSpace::Young, index).is_ok_and(|word| {
                        matches!(
                            word.decode_control(),
                            Ok(ObjectStorageControl::Uninitialized)
                        )
                    });
                if !vacant {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::Build(
                            RegionSetTermBuildRejection::OwnerStorageInvariant,
                        ),
                    ));
                }
            }
        }
        let current = match window {
            Some(window) => match (window.active_writable_epoch, window.lease) {
                (Some(source_epoch), Some(source_lease)) if window.bit_start == Some(0) => {
                    let (_, record_plan, record) =
                        match source.record_pointer(source_lease.slot_index) {
                            Ok(record) => record,
                            Err(rejection) => {
                                return Err(reject(
                                    existing_roots,
                                    tail,
                                    RegionSetWritableAppendRejection::Build(
                                        map_term_build_relocation_rejection(rejection),
                                    ),
                                ));
                            }
                        };
                    if record_plan.kind != DescriptorRecordKind::ResidentBinaryLease {
                        None
                    } else {
                        let descriptor = record.binary_lease();
                        if descriptor.admits_writer_epoch(source_epoch)
                            && descriptor.owner().accessible_bit_len() == Some(window.bit_len)
                        {
                            let uniquely_owned =
                                descriptor.owner().active_writable_is_uniquely_owned();
                            let Some(result_epoch) = source_epoch.checked_add(1) else {
                                return Err(reject(
                                    existing_roots,
                                    tail,
                                    RegionSetWritableAppendRejection::SystemLimit,
                                ));
                            };
                            let prepared_growth = match descriptor
                                .owner()
                                .prepare_active_writable_growth(&tail.bytes, tail_bits)
                            {
                                Ok(growth) => growth,
                                Err(()) => {
                                    return Err(reject(
                                        existing_roots,
                                        tail,
                                        RegionSetWritableAppendRejection::Build(
                                            RegionSetTermBuildRejection::Allocation,
                                        ),
                                    ));
                                }
                            };
                            Some((
                                source_lease,
                                source_epoch,
                                result_epoch,
                                descriptor.generation(),
                                descriptor.retained_words(),
                                uniquely_owned,
                                prepared_growth,
                            ))
                        } else {
                            None
                        }
                    }
                }
                _ => None,
            },
            None => None,
        };
        if current.is_none() {
            let mut inline_bytes = Vec::new();
            let seeded_owner = if let Some(area_source) = area_source.as_ref() {
                BinaryOwnerLease::try_seed_active_writable(
                    area_source.bytes(),
                    area_source.backing_bit_start(),
                    source_bit_len,
                    &tail.bytes,
                    tail_bits,
                    result_bit_len,
                    match mode {
                        RegionSetWritableAppendMode::Checked => ActiveWritableSeedCapacity::Checked,
                        RegionSetWritableAppendMode::Private => ActiveWritableSeedCapacity::Private,
                    },
                )
            } else if let Some(window) = window {
                if let (Some(bit_start), Some(source_lease)) = (window.bit_start, window.lease) {
                    let (_, record_plan, record) =
                        match source.record_pointer(source_lease.slot_index) {
                            Ok(record) => record,
                            Err(rejection) => {
                                return Err(reject(
                                    existing_roots,
                                    tail,
                                    RegionSetWritableAppendRejection::Build(
                                        map_term_build_relocation_rejection(rejection),
                                    ),
                                ));
                            }
                        };
                    if record_plan.kind != DescriptorRecordKind::ResidentBinaryLease {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(
                                RegionSetTermBuildRejection::OwnerStorageInvariant,
                            ),
                        ));
                    }
                    let descriptor = record.binary_lease();
                    BinaryOwnerLease::try_seed_active_writable(
                        descriptor.owner().accessible_bytes(),
                        bit_start,
                        source_bit_len,
                        &tail.bytes,
                        tail_bits,
                        result_bit_len,
                        match mode {
                            RegionSetWritableAppendMode::Checked => {
                                ActiveWritableSeedCapacity::Checked
                            }
                            RegionSetWritableAppendMode::Private => {
                                ActiveWritableSeedCapacity::Private
                            }
                        },
                    )
                } else if window.bit_start.is_none() && window.lease.is_none() {
                    let (Some(space), Some(source_index)) = (space, source_index) else {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(
                                RegionSetTermBuildRejection::OwnerStorageInvariant,
                            ),
                        ));
                    };
                    let byte_len = match usize::try_from(source_bit_len.div_ceil(8)) {
                        Ok(byte_len) => byte_len,
                        Err(_) => {
                            return Err(reject(
                                existing_roots,
                                tail,
                                RegionSetWritableAppendRejection::SystemLimit,
                            ));
                        }
                    };
                    if inline_bytes.try_reserve_exact(byte_len).is_err() {
                        return Err(reject(
                            existing_roots,
                            tail,
                            RegionSetWritableAppendRejection::Build(
                                RegionSetTermBuildRejection::Allocation,
                            ),
                        ));
                    }
                    for data_index in 0..byte_len.div_ceil(BEAM_WORD_BYTES) {
                        let Some(data_word_index) = source_index
                            .checked_add(3)
                            .and_then(|index| index.checked_add(data_index))
                        else {
                            return Err(reject(
                                existing_roots,
                                tail,
                                RegionSetWritableAppendRejection::SystemLimit,
                            ));
                        };
                        let word = match source.word(space, data_word_index) {
                            Ok(word) => word,
                            Err(rejection) => {
                                return Err(reject(
                                    existing_roots,
                                    tail,
                                    RegionSetWritableAppendRejection::Build(
                                        map_term_build_relocation_rejection(rejection),
                                    ),
                                ));
                            }
                        };
                        let packed = word.raw().to_be_bytes();
                        let remaining = byte_len - inline_bytes.len();
                        inline_bytes.extend_from_slice(&packed[..remaining.min(BEAM_WORD_BYTES)]);
                    }
                    debug_assert_eq!(inline_bytes.len(), byte_len);
                    BinaryOwnerLease::try_seed_active_writable(
                        &inline_bytes,
                        0,
                        source_bit_len,
                        &tail.bytes,
                        tail_bits,
                        result_bit_len,
                        match mode {
                            RegionSetWritableAppendMode::Checked => {
                                ActiveWritableSeedCapacity::Checked
                            }
                            RegionSetWritableAppendMode::Private => {
                                ActiveWritableSeedCapacity::Private
                            }
                        },
                    )
                } else {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::Build(
                            RegionSetTermBuildRejection::OwnerStorageInvariant,
                        ),
                    ));
                }
            } else {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::Build(
                        RegionSetTermBuildRejection::OwnerStorageInvariant,
                    ),
                ));
            };
            let seeded_owner = match seeded_owner {
                Ok(owner) => owner,
                Err(()) => {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::Build(
                            RegionSetTermBuildRejection::Allocation,
                        ),
                    ));
                }
            };
            let descriptor =
                ResidentBinaryLeaseDescriptor::from_seeded_active_writable(seeded_owner)
                    .expect("the fallible active seed returns one validated owner");
            let result_retained_words = descriptor.retained_words();
            let plan = match PreparedTermBuildPlan::build(0, |builder, roots| {
                assert!(roots.is_empty());
                let result = builder.seeded_active_writable_binary(
                    descriptor,
                    result_bit_len,
                    TermBuildBinarySource::Refc,
                )?;
                builder.select_result(result)
            }) {
                Ok(plan) => plan,
                Err(rejection) => {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::Build(rejection),
                    ));
                }
            };
            let plan = match plan.prepare_with_root_binding(
                |_atom| -> Result<AtomIndex, core::convert::Infallible> {
                    unreachable!("the active writable seed contains no atoms")
                },
                PreparedTermBuildRootBinding::ExistingScratch(Box::new([])),
            ) {
                Ok(plan) => plan,
                Err(TermBuildPlanPreparationRejection::Allocation) => {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::Build(
                            RegionSetTermBuildRejection::Allocation,
                        ),
                    ));
                }
                Err(
                    TermBuildPlanPreparationRejection::RootMapArity { .. }
                    | TermBuildPlanPreparationRejection::AtomIdentity
                    | TermBuildPlanPreparationRejection::ImmediateWord(_),
                ) => {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::Build(
                            RegionSetTermBuildRejection::OwnerStorageInvariant,
                        ),
                    ));
                }
                Err(TermBuildPlanPreparationRejection::AtomResolution(never)) => match never {},
            };
            let PreparedTermBuildRecipe::Graph(mut plan) = plan.recipe else {
                unreachable!("an active writable seed retains its graph recipe");
            };
            let Some(replacement_young_binary_words) = binary_vheap_base
                .young_binary_words
                .checked_add(result_retained_words)
            else {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Capacity),
                ));
            };
            // This branch has just created one independent epoch-1 active
            // descriptor. Its vacant tail may fit in the current owner even
            // when the original source has other roots. Reuse the original
            // exact tail preflight and commit instead of relocating those
            // roots into a replacement owner.
            let stage = match Self::prepare_term_tail_in_source(
                lease,
                &existing_roots,
                &mut plan,
                binary_vheap_base,
                &source,
                None,
                None,
            ) {
                Ok(stage) => stage,
                Err(rejection) => {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::Build(rejection),
                    ));
                }
            };
            if let Some(stage) = stage {
                let commit =
                    self.finish_prepared_term_tail_stage(&mut plan, binary_vheap_base, stage);
                return Ok(Ok(RegionSetWritableAppendCommit {
                    rewritten_existing_roots: None,
                    exported_root: commit.exported_root,
                    copied_bits: source_bit_len,
                    replacement_young_binary_words: commit.replacement_young_binary_words,
                    replacement_old_binary_words: commit.replacement_old_binary_words,
                    retirement_incident: false,
                    allocation_words: commit.allocation_words,
                }));
            }
            // Only the complete installer may relocate when the seeded result
            // misses the existing owner's direct or cold tail.
            if nonmoving_only {
                return Ok(Err((existing_roots, tail)));
            }
            let prepared = match self.prepare_term_build_candidate(
                lease,
                &existing_roots,
                plan,
                replacement_young_binary_words,
                binary_vheap_base.old_binary_words,
            ) {
                Ok(prepared) => prepared,
                Err(rejection) => {
                    return Err(reject(
                        existing_roots,
                        tail,
                        RegionSetWritableAppendRejection::Build(rejection),
                    ));
                }
            };
            let PreparedRegionSetTermBuild {
                cohort_outputs,
                mut candidate,
                existing_roots: rewritten_existing_roots,
                exported_root,
                fragment_words: _,
                fragment_span: _,
                constructed_objects: _,
                constructed_words: _,
                allocation_words,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement,
                active_writable_alias,
                match_lease_pins,
            } = prepared;
            assert!(cohort_outputs.is_none());
            assert!(active_writable_alias.is_none());
            assert!(match_lease_pins.is_empty());
            let retirement_incident = self.commit_stopped_replacement(
                &mut candidate,
                retirement,
                "a copied active writable result publishes one replacement owner",
            );
            return Ok(Ok(RegionSetWritableAppendCommit {
                rewritten_existing_roots: Some(rewritten_existing_roots),
                exported_root,
                copied_bits: source_bit_len,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement_incident: retirement_incident.is_some(),
                allocation_words,
            }));
        }
        let Some((
            source_lease,
            source_epoch,
            result_epoch,
            generation,
            source_retained_words,
            uniquely_owned,
            prepared_growth,
        )) = current
        else {
            unreachable!("the copying branch returns before current-writer relocation");
        };
        let window = window.expect("a current active writer has a direct source window");
        let result_retained_words = prepared_growth
            .as_ref()
            .map_or(source_retained_words, |owner| {
                owner.retained_byte_charge() / BEAM_WORD_BYTES
            });
        let (replacement_young_binary_words, replacement_old_binary_words) = match generation {
            BinaryLeaseGeneration::Young => (
                binary_vheap_base
                    .young_binary_words
                    .checked_sub(source_retained_words)
                    .and_then(|words| words.checked_add(result_retained_words)),
                Some(binary_vheap_base.old_binary_words),
            ),
            BinaryLeaseGeneration::Old => (
                Some(binary_vheap_base.young_binary_words),
                binary_vheap_base
                    .old_binary_words
                    .checked_sub(source_retained_words)
                    .and_then(|words| words.checked_add(result_retained_words)),
            ),
        };
        let (Some(replacement_young_binary_words), Some(replacement_old_binary_words)) =
            (replacement_young_binary_words, replacement_old_binary_words)
        else {
            return Err(reject(
                existing_roots,
                tail,
                RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Capacity),
            ));
        };
        // The current descriptor stays in place when the seven-word result
        // fits the vacant young tail and either its backing is unique or its
        // replacement is prepared for copy-on-write.
        // All fallible preparation precedes both tail publication and append.
        let fitting = (|| -> Result<_, RegionSetTermBuildRejection> {
            if !uniquely_owned && prepared_growth.is_none() {
                return Ok(None);
            }
            let descriptor = source.descriptor;
            let Some(young_end) = descriptor.young_len.checked_add(7) else {
                return Ok(None);
            };
            if young_end > descriptor.young_capacity
                || !collection::direct_tail_fits(descriptor, young_end)
            {
                return Ok(None);
            }
            for index in descriptor.young_len..young_end {
                if source
                    .start(DirectSpace::Young, index)
                    .map_err(map_term_build_relocation_rejection)?
                    != DirectStartShape::Vacant
                    || !matches!(
                        source
                            .word(DirectSpace::Young, index)
                            .map_err(map_term_build_relocation_rejection)?
                            .decode_control(),
                        Ok(ObjectStorageControl::Uninitialized)
                    )
                {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                }
            }
            let (_, record_plan, _) = source
                .record_pointer(source_lease.slot_index)
                .map_err(map_term_build_relocation_rejection)?;
            if record_plan.kind != DescriptorRecordKind::ResidentBinaryLease {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            let pointer =
                destination_direct_pointer(source.core, DirectSpace::Young, descriptor.young_len)
                    .map_err(|rejection| map_term_build_relocation_rejection(rejection.into()))?;
            let exported_root = ExecutionWord::direct(pointer, DirectKind::Boxed)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            let slot = source_lease
                .slot_index
                .checked_add(1)
                .and_then(|slot| u32::try_from(slot).ok())
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let lease_word = ExecutionWord::external(ExternalKind::Boxed, slot, 0)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            let mut words = BuildVec::new_in(capture_allocator());
            words
                .try_reserve_exact(7)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            words.extend([
                ObjectStorageWord::header(
                    if window.bit_len.is_multiple_of(8) {
                        ObjectKind::Binary
                    } else {
                        ObjectKind::BitBinary
                    },
                    6,
                )
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                ObjectStorageWord::from_raw(BINARY_WINDOW_ACTIVE_WRITABLE),
                ObjectStorageWord::from_raw(window.bit_len),
                ObjectStorageWord::from_raw(0),
                ObjectStorageWord::from_raw(source_epoch),
                ObjectStorageWord::execution(lease_word),
                ObjectStorageWord::from_raw(source_lease.slot_generation.get()),
            ]);
            Ok(Some((descriptor, young_end, words, exported_root)))
        })();
        let fitting = match fitting {
            Ok(fitting) => fitting,
            Err(rejection) => {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::Build(rejection),
                ));
            }
        };
        if let Some((descriptor, young_end, words, exported_root)) = fitting {
            let alias = PreparedActiveWritableAlias {
                direct_offset: 0,
                source_root_ordinal,
                source_slot_index: source_lease.slot_index,
                source_slot_generation: source_lease.slot_generation,
                source_epoch,
                result_epoch,
                result_bit_len,
                kind: if result_bit_len.is_multiple_of(8) {
                    ObjectKind::Binary
                } else {
                    ObjectKind::BitBinary
                },
            };
            let starts = [
                DirectStartShape::Boxed,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
            ];
            let prepared_tail = PreparedTermBuildTail {
                placement: HeapObjectPlacement::Heap,
                publication: source.marker().pin_receipt(),
                descriptor,
                young_end,
                cold_end: descriptor.cold_len,
                words,
                starts: PreparedTermTailStarts::Borrowed(&starts),
                records: BuildVec::new_in(capture_allocator()),
                literal_area_slot_reservation: None,
            };
            self.commit_prepared_term_tail(prepared_tail);
            let copied_bits = self.commit_active_writable_alias(
                descriptor.young_len,
                alias,
                &tail,
                prepared_growth,
            );
            return Ok(Ok(RegionSetWritableAppendCommit {
                rewritten_existing_roots: None,
                exported_root,
                copied_bits,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement_incident: false,
                allocation_words: match mode {
                    RegionSetWritableAppendMode::Checked => ERL_SUB_BITS_WORDS,
                    RegionSetWritableAppendMode::Private => 0,
                },
            }));
        }
        if nonmoving_only {
            return Ok(Err((existing_roots, tail)));
        }
        let allocator = capture_allocator();
        let mut starts = BuildVec::new_in(allocator.clone());
        if starts.try_reserve_exact(7).is_err() {
            return Err(reject(
                existing_roots,
                tail,
                RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Allocation),
            ));
        }
        starts.extend(
            [
                DirectStartShape::Boxed,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
                DirectStartShape::Interior,
            ]
            .map(PlannedDirectStart::public),
        );
        let direct_starts = match finish_exact_build_box(starts, 7) {
            Ok(starts) => starts,
            Err(_) => {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::Build(
                        RegionSetTermBuildRejection::Allocation,
                    ),
                ));
            }
        };
        let mut values = BuildVec::new_in(allocator.clone());
        if values.try_reserve_exact(1).is_err() {
            return Err(reject(
                existing_roots,
                tail,
                RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Allocation),
            ));
        }
        values.push(PreparedTermBuildValue::Inline(ExecutionWord::nil()));
        let values = match finish_exact_build_box(values, 1) {
            Ok(values) => values,
            Err(_) => {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::Build(
                        RegionSetTermBuildRejection::Allocation,
                    ),
                ));
            }
        };
        let plan = PreparedGraphTermBuild {
            cohort_outputs: None,
            values,
            nodes: BuildVec::new_in(allocator.clone()),
            root: 0,
            node_placements: BuildVec::new_in(allocator.clone()).into_boxed_slice(),
            direct_starts,
            direct_words: 7,
            allocation_words: 0,
            cold_descriptors: 0,
            young_binary_words: 0,
            message_purpose: TermBuildMessagePurpose::Ordinary,
            active_writable_alias: Some(PreparedActiveWritableAlias {
                direct_offset: 0,
                source_root_ordinal,
                source_slot_index: source_lease.slot_index,
                source_slot_generation: source_lease.slot_generation,
                source_epoch,
                result_epoch,
                result_bit_len,
                kind: if result_bit_len.is_multiple_of(8) {
                    ObjectKind::Binary
                } else {
                    ObjectKind::BitBinary
                },
            }),
        };
        let prepared = match self.prepare_term_build_candidate(
            lease,
            &existing_roots,
            plan,
            replacement_young_binary_words,
            replacement_old_binary_words,
        ) {
            Ok(prepared) => prepared,
            Err(rejection) => {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::Build(rejection),
                ));
            }
        };
        let PreparedRegionSetTermBuild {
            cohort_outputs,
            mut candidate,
            existing_roots: rewritten_existing_roots,
            exported_root,
            fragment_words: _,
            fragment_span: _,
            constructed_objects: _,
            constructed_words: _,
            allocation_words: _,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement,
            active_writable_alias,
            match_lease_pins,
        } = prepared;
        assert!(cohort_outputs.is_none());
        assert!(match_lease_pins.is_empty());
        let active_writable_alias = active_writable_alias
            .expect("an active writable append prepares exactly one result window");
        let retirement_incident = self.commit_stopped_replacement(
            &mut candidate,
            retirement,
            "an active writable alias publishes one replacement owner",
        );
        let result_index = {
            let source = LiveB5Source::open(self)
                .expect("a published active writable replacement remains valid");
            let (_, record_plan, _) = source
                .record_pointer(source_lease.slot_index)
                .expect("the active writable descriptor relocates at its exact slot");
            assert_eq!(record_plan.kind, DescriptorRecordKind::ResidentBinaryLease);
            let DecodedExecutionWord::Direct(reference) = exported_root
                .decode()
                .expect("the active writable result remains a direct word")
            else {
                panic!("the active writable result remains a direct word");
            };
            let (space, index, kind) = source
                .direct_coordinate(
                    reference,
                    RelocationWordLocation::Root(existing_roots.len()),
                )
                .expect("the active writable result remains in the replacement owner");
            assert_eq!(space, DirectSpace::Young);
            assert_eq!(kind, DirectKind::Boxed);
            index
        };
        let copied_bits = self.commit_active_writable_alias(
            result_index,
            active_writable_alias,
            &tail,
            prepared_growth,
        );
        {
            let source = LiveB5Source::open(self)
                .expect("the completed active writable append remains valid");
            let DecodedExecutionWord::Direct(reference) = exported_root
                .decode()
                .expect("the completed active writable result remains direct")
            else {
                panic!("the completed active writable result remains direct");
            };
            let (space, index, kind) = source
                .direct_coordinate(
                    reference,
                    RelocationWordLocation::Root(existing_roots.len()),
                )
                .expect("the completed active writable result remains reachable");
            assert_eq!(kind, DirectKind::Boxed);
            let header = match source
                .word(space, index)
                .expect("the completed active writable header remains readable")
                .decode_control()
                .expect("the completed active writable header remains valid")
            {
                ObjectStorageControl::Header(header) => header,
                _ => panic!("the completed active writable result remains boxed"),
            };
            let window = source
                .validate_binary_window(space, index, header)
                .expect("the completed active writable window remains coherent");
            assert_eq!(window.bit_len, result_bit_len);
            assert_eq!(window.active_writable_epoch, Some(result_epoch));
        }
        Ok(Ok(RegionSetWritableAppendCommit {
            rewritten_existing_roots: Some(rewritten_existing_roots),
            exported_root,
            copied_bits,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident: retirement_incident.is_some(),
            allocation_words: match mode {
                RegionSetWritableAppendMode::Checked => ERL_SUB_BITS_WORDS,
                RegionSetWritableAppendMode::Private => 0,
            },
        }))
    }

    /// Qualify one stopped owner's current active writer and borrow the exact
    /// lease descriptor it names, together with the window's bit length.
    ///
    /// Publication already validated the typed cold inventory; this joins only the
    /// exact current window and lease descriptor.
    fn active_writable_descriptor(
        &mut self,
        writer: ExecutionWord,
    ) -> Result<(u64, &mut ResidentBinaryLeaseDescriptor), RegionSetWritableTailFinishRejection>
    {
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| RegionSetWritableTailFinishRejection::OwnerStorageInvariant)?;
        let DecodedExecutionWord::Direct(reference) = writer
            .decode()
            .map_err(|_| RegionSetWritableTailFinishRejection::InvalidWriter)?
        else {
            return Err(RegionSetWritableTailFinishRejection::InvalidWriter);
        };
        let (space, index, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetWritableTailFinishRejection::InvalidWriter)?;
        if kind != DirectKind::Boxed {
            return Err(RegionSetWritableTailFinishRejection::InvalidWriter);
        }
        let header = match source
            .word(space, index)
            .map_err(|_| RegionSetWritableTailFinishRejection::InvalidWriter)?
            .decode_control()
            .map_err(|_| RegionSetWritableTailFinishRejection::InvalidWriter)?
        {
            ObjectStorageControl::Header(header)
                if matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) =>
            {
                header
            }
            _ => return Err(RegionSetWritableTailFinishRejection::InvalidWriter),
        };
        let window = source
            .validate_binary_window(space, index, header)
            .map_err(|_| RegionSetWritableTailFinishRejection::InvalidWriter)?;
        let (Some(epoch), Some(lease), Some(0)) =
            (window.active_writable_epoch, window.lease, window.bit_start)
        else {
            return Err(RegionSetWritableTailFinishRejection::InvalidWriter);
        };
        let (_, record_plan, _) = source
            .record_pointer(lease.slot_index)
            .map_err(|_| RegionSetWritableTailFinishRejection::OwnerStorageInvariant)?;
        if record_plan.kind != DescriptorRecordKind::ResidentBinaryLease {
            return Err(RegionSetWritableTailFinishRejection::OwnerStorageInvariant);
        }
        let slot_index = lease.slot_index;
        let bit_len = window.bit_len;
        let slot = self
            .core
            .as_mut()
            .ok_or(RegionSetWritableTailFinishRejection::OwnerStorageInvariant)?
            .cold
            .get_mut(slot_index)
            .ok_or(RegionSetWritableTailFinishRejection::OwnerStorageInvariant)?;
        let descriptor = slot
            .record
            .binary_lease_mut()
            .ok_or(RegionSetWritableTailFinishRejection::InvalidWriter)?;
        if !descriptor.admits_writer_epoch(epoch) {
            return Err(RegionSetWritableTailFinishRejection::InvalidWriter);
        }
        Ok((bit_len, descriptor))
    }

    fn visit_unread_descriptor_fields(
        source: &LiveB5Source<'_>,
        index: usize,
        mut visit: impl FnMut(usize, &[ExecutionWord]) -> Result<(), FragmentHeapCopyRejection>,
    ) -> Result<(), FragmentHeapCopyRejection> {
        let (_, plan, record) = source
            .record_pointer(index)
            .map_err(map_fragment_relocation_rejection)?;
        // SAFETY: the original checked record pointer qualifies its complete
        // concrete kind and extent for this immutable source loan. No pointer
        // or field reference escapes this lexical visit.
        {
            match plan.kind {
                DescriptorRecordKind::ResidentNativeRecord => {
                    let value = record.native_record();
                    value
                        .validate()
                        .map_err(|e| map_fragment_relocation_rejection(e.into()))?;
                    visit(index, &value.children.slots)
                }
                DescriptorRecordKind::ResidentFun => {
                    let value = record.fun();
                    value
                        .validate_marker(source.marker())
                        .map_err(|e| map_fragment_relocation_rejection(e.into()))?;
                    visit(index, &value.children.slots)
                }
                DescriptorRecordKind::ResidentMatchContext => {
                    let value = record.match_context();
                    visit(index, core::slice::from_ref(&value.source))
                }
                _ => Ok(()),
            }
        }
    }

    fn graft_unread_descriptor_field(&mut self, index: usize, child: usize, copied: ExecutionWord) {
        let core = self
            .core
            .as_mut()
            .expect("completed Preserve append retains its original core");
        let record = &mut core
            .cold
            .get_mut(index)
            .expect("prevalidated field retains its descriptor ordinal")
            .record;
        match record.kind() {
            DescriptorRecordKind::ResidentNativeRecord => {
                record.native_record_mut().children.slots[child] = copied;
            }
            DescriptorRecordKind::ResidentFun => {
                record.fun_mut().children.slots[child] = copied;
            }
            DescriptorRecordKind::ResidentMatchContext => {
                assert_eq!(child, 0);
                record.match_context_mut().source = copied;
            }
            _ => unreachable!("only original resident execution fields are grafted"),
        }
    }

    fn graft_unread_literal_field(
        &mut self,
        space: DirectSpace,
        index: usize,
        copied: ExecutionWord,
    ) {
        let core = self
            .core
            .as_mut()
            .expect("the completed append retains its original core");
        let live_len = match space {
            DirectSpace::Young => core.descriptor.young_len,
            DirectSpace::Old => core.descriptor.old_len,
        };
        assert!(index < live_len);
        core.direct_mut(space).words[index] = ObjectStorageWord::execution(copied);
    }

    fn try_commit_prepared_term_tail<
        Words: AsRef<[ObjectStorageWord]>,
        Records: AsMut<[PreparedTermTailRecord]>,
    >(
        &mut self,
        tail: PreparedTermBuildTail<'_, Words, Records>,
    ) -> Result<(), (B5RelocationRejection, bool)> {
        let PreparedTermBuildTail {
            placement,
            publication,
            descriptor,
            young_end,
            cold_end,
            words,
            starts,
            mut records,
            literal_area_slot_reservation,
        } = tail;
        let records = records.as_mut();
        // An all-inline or wholly reused graph has no physical tail to
        // publish. Its initialized core and buffer geometry remain unchanged.
        if words.as_ref().is_empty() && starts.is_empty() && records.is_empty() {
            assert_eq!(young_end, descriptor.young_len);
            assert_eq!(cold_end, descriptor.cold_len);
            return Ok(());
        }
        let core = self
            .core
            .as_deref()
            .expect("a prepared tail retains its original core");
        assert!(
            core.marker.same_domain(&publication)
                && core.marker.generation() == publication.generation()
                && core.marker.epoch() == publication.epoch()
        );
        assert_eq!(core.descriptor, descriptor);
        if !collection::direct_tail_fits(descriptor, young_end) {
            return Err((
                B5BuildRejection::DirectLengthExceedsCapacity {
                    space: DirectSpace::Old,
                    len: descriptor.old_len.saturating_add(young_end),
                    capacity: descriptor.old_capacity,
                }
                .into(),
                false,
            ));
        }
        core.validate_geometry()
            .expect("a prepared tail retains its admitted buffers");
        assert!(young_end <= descriptor.young_capacity && cold_end <= descriptor.cold_capacity);
        assert_eq!(words.as_ref().len(), young_end - descriptor.young_len);
        assert_eq!(starts.len(), words.as_ref().len());
        assert!(cold_end >= descriptor.cold_len);
        assert!(records.iter().all(|(plan, _, _)| plan.index < cold_end));
        let young_fragment_words = descriptor.young_fragment_words
            + if placement == HeapObjectPlacement::Fragment {
                young_end - descriptor.young_len
            } else {
                0
            };
        {
            let core = self
                .core
                .as_deref_mut()
                .expect("a prepared tail retains its original core");
            if let Some(slots) = literal_area_slot_reservation {
                assert_eq!(slots.as_slice(), core.literal_area_slots.as_slice());
                core.literal_area_slots = slots;
            }
            let area_count = records
                .iter()
                .filter(|(plan, _, _)| plan.kind == DescriptorRecordKind::ResidentLiteralArea)
                .count();
            assert!(
                area_count <= core.literal_area_slots.capacity() - core.literal_area_slots.len()
            );
            for (plan, record, slot) in records.iter_mut() {
                assert_eq!(slot.age, HeapObjectAge::Fresh);
                slot.placement = placement;
                let record = match record
                    .take()
                    .expect("every prepared tail record is filled before publication")
                {
                    PreparedTermBuildTailRecord::Resident(record) => record,
                    PreparedTermBuildTailRecord::PendingBigInt { .. } => {
                        unreachable!("pending bigint limbs move before tail publication")
                    }
                };
                write_resident_descriptor_record_at(core, *plan, record)
                    .expect("the prepared record retains its checked slot and kind");
                let generation = core.cold[plan.index].generation;
                write_initialized_descriptor_slot_at(
                    core,
                    plan.index,
                    ColdDescriptorSlot {
                        generation,
                        age: slot.age,
                        placement: slot.placement,
                    },
                );
            }
            core.young.words[descriptor.young_len..young_end].copy_from_slice(words.as_ref());
            match &starts {
                PreparedTermTailStarts::Borrowed(starts) => {
                    for (offset, &shape) in starts.iter().enumerate() {
                        core.young
                            .set_start(
                                descriptor.young_len + offset,
                                DirectStartMetadata::allocated(shape, placement),
                            )
                            .expect("the prepared tail retains its admitted start range");
                    }
                }
                PreparedTermTailStarts::Planned(starts) => {
                    for (offset, start) in starts.iter().enumerate() {
                        core.young
                            .set_start(descriptor.young_len + offset, start.metadata(placement))
                            .expect("the prepared tail retains its admitted start range");
                    }
                }
                PreparedTermTailStarts::Fragment {
                    shapes,
                    private_map_starts,
                } => {
                    for (offset, &shape) in shapes.iter().enumerate() {
                        let metadata = if private_map_starts.binary_search(&offset).is_ok() {
                            DirectStartMetadata::private_map_allocation(shape, placement)
                        } else {
                            DirectStartMetadata::allocated(shape, placement)
                        };
                        core.young
                            .set_start(descriptor.young_len + offset, metadata)
                            .expect("the prepared tail retains its admitted start range");
                    }
                }
                PreparedTermTailStarts::Owned(starts) => {
                    for (offset, &metadata) in starts.iter().enumerate() {
                        core.young
                            .set_start(descriptor.young_len + offset, metadata)
                            .expect("the prepared tail retains its admitted start range");
                    }
                }
            }
            core.descriptor = CanonicalDescriptor {
                young_len: young_end,
                young_fragment_words,
                cold_len: cold_end,
                ..descriptor
            };
        }
        let core = self
            .core
            .as_deref_mut()
            .expect("a live RegionSet owner retains one core");
        if descriptor.young_len < young_end {
            let direct_delta = collection::appended_direct_heap_word_stock(
                core,
                DirectSpace::Young,
                descriptor.young_len,
                young_end,
            )
            .expect("a prepared direct tail retains exact object boundaries");
            core.add_heap_word_stock(direct_delta);
        }
        if !records.is_empty() {
            let cold_delta = collection::appended_cold_heap_word_stock_for_slots(
                core,
                records.iter().map(|(plan, _, _)| plan.index),
            )
            .expect("a prepared cold tail retains its checked semantic extents");
            core.add_heap_word_stock(cold_delta);
        }
        Ok(())
    }

    /// Convert the finalized fresh writer to its inline result in the same
    /// admitted Direct extent. The rooted writer retains its original address,
    /// placement and generation. Its now-unreferenced support lease remains
    /// under ordinary RegionSet custody until collection.
    #[doc(hidden)]
    pub fn finalize_fresh_inline_writer_in_place(
        &mut self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetTermProjectionRejection> {
        let invalid = || RegionSetTermProjectionRejection::OwnerStorageMalformed;
        let (space, index, extent, bytes, byte_len) = {
            let source = LiveB5Source::open(self).map_err(|_| invalid())?;
            let DecodedExecutionWord::Direct(reference) = writer.decode().map_err(|_| invalid())?
            else {
                return Err(invalid());
            };
            let (space, index, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?;
            if kind != DirectKind::Boxed
                || source.word(space, index + 1).map_err(|_| invalid())?.raw()
                    != BINARY_WINDOW_TEMP_INLINE
            {
                return Err(invalid());
            }
            let ObjectStorageControl::Header(header) = source
                .word(space, index)
                .map_err(|_| invalid())?
                .decode_control()
                .map_err(|_| invalid())?
            else {
                return Err(invalid());
            };
            let window = source
                .validate_binary_window(space, index, header)
                .map_err(|_| invalid())?;
            let lease = window.lease.ok_or_else(invalid)?;
            let (_, _, record) = source
                .record_pointer(lease.slot_index)
                .map_err(|_| invalid())?;
            let descriptor = record.binary_lease();
            if descriptor.purpose() != BinaryLeasePurpose::TemporaryInline
                || descriptor.writable_active()
                || window.bit_start != Some(0)
            {
                return Err(invalid());
            }
            let byte_len = usize::try_from(window.bit_len.div_ceil(8)).map_err(|_| invalid())?;
            let original = descriptor.owner().accessible_bytes();
            if byte_len > 64 || original.len() != byte_len {
                return Err(invalid());
            }
            let extent = fresh_inline_writer_words(window.bit_len).ok_or_else(invalid)?;
            let mut bytes = [0u8; 64];
            bytes[..byte_len].copy_from_slice(original);
            (space, index, extent, bytes, byte_len)
        };
        let core = self.core.as_deref_mut().ok_or_else(invalid)?;
        let direct = core.direct_mut(space);
        // All bounds and start tags were checked above. No allocation or
        // fallible operation occurs after the first control write.
        direct.words[index + 1] = ObjectStorageWord::from_raw(BINARY_WINDOW_PADDED_INLINE);
        for word_offset in 3..extent {
            let byte_offset = (word_offset - 3) * BEAM_WORD_BYTES;
            let mut chunk = [0u8; BEAM_WORD_BYTES];
            let count = byte_len.saturating_sub(byte_offset).min(BEAM_WORD_BYTES);
            chunk[..count].copy_from_slice(&bytes[byte_offset..byte_offset + count]);
            direct.words[index + word_offset] =
                ObjectStorageWord::from_raw(u64::from_be_bytes(chunk));
        }
        Ok(())
    }

    fn pin_active_writable_slots(&mut self, slots: &[usize]) {
        let step = self.try_pin_active_writable_slots(slots);
        step.result
            .expect("a published detach source remains a valid owner");
    }

    fn try_pin_active_writable_slots(
        &mut self,
        slots: &[usize],
    ) -> RegionSetFragmentDetachStep<()> {
        let mut work_performed = 0usize;
        let result = (|| {
            if slots.is_empty() {
                return Ok(());
            }

            {
                let source = LiveB5Source::open_region_set_detach(self)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                work_performed = work_performed.saturating_add(1);
                for &slot_index in slots {
                    work_performed = work_performed.saturating_add(1);
                    let (_, plan, _) = source
                        .record_pointer(slot_index)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    if plan.kind != DescriptorRecordKind::ResidentBinaryLease {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                }
                // Full validation and every selected-kind check finish before the
                // first pin mutates a descriptor.
            }

            let core = self
                .core
                .as_mut()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            for &slot_index in slots {
                work_performed = work_performed.saturating_add(1);
                let record = &mut core
                    .cold
                    .get_mut(slot_index)
                    .expect("all pin targets passed complete prevalidation")
                    .record;
                if record.binary_lease().writable_active() {
                    let descriptor = record
                        .binary_lease_mut()
                        .expect("an active writer retains its full descriptor");
                    assert!(!descriptor.borrowed_immutable);
                    let before = descriptor.retained_words();
                    let generation = descriptor.generation;
                    descriptor.pin_after_detach();
                    let after = descriptor.retained_words();
                    core.update_binary_backing_stock(generation, before, after);
                }
            }
            Ok(())
        })();
        RegionSetFragmentDetachStep {
            work_performed,
            result,
        }
    }

    fn validate_active_writable_slots(
        &self,
        slots: &[usize],
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        let source = LiveB5Source::open(self)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        for slot_index in slots.iter().copied() {
            let (_, plan, _) = source
                .record_pointer(slot_index)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            if plan.kind != DescriptorRecordKind::ResidentBinaryLease {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
        }
        Ok(())
    }

    pub(super) fn build_empty(
        lease: &SchedulerTermLease,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        let marker = lease
            .mint_publication_target_marker()
            .map_err(RegionSetOwnerBuildRejection::TermDomain)?;
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.allocation_attempts += 1);
        let core =
            RegionSetCore::prepare(marker, CanonicalDescriptor::default(), capture_allocator())
                .map_err(map_empty_build_rejection)?;
        Ok(Self { core: Some(core) })
    }

    /// Discard every value in a private, root-free construction owner.
    ///
    /// No root, pin, detached session or semantic workspace may survive this
    /// call. Direct buffers retain their capacity. Their previous live prefixes
    /// are cleared to preserve canonical vacant tails for later fitting writes
    /// and replacement drafts. Cold payloads retire individually before their
    /// directory is reused. The returned pair is (reusable, retirement incident).
    /// Clock exhaustion retires the core instead of recycling its identity.
    ///
    /// # Errors
    /// Returns a foreign-lease refusal without changing the owner.
    ///
    /// # Panics
    /// Panics if the owner has already closed or its published geometry
    /// violates the initialized-buffer invariant.
    #[doc(hidden)]
    pub fn reset_for_scratch_build(
        &mut self,
        lease: &SchedulerTermLease,
    ) -> Result<(bool, bool), TermDomainClockRejection> {
        self.root_scan_identity(lease)?;
        let core = self
            .core
            .as_deref_mut()
            .expect("a qualified scratch owner is live");
        let marker = core.marker.next_for_stopped_relocation(lease);
        let layout_generation = core.layout_generation.checked_add(1);
        let (Ok(marker), Some(layout_generation)) = (marker, layout_generation) else {
            let mut core = self.core.take().expect("the scratch core retires once");
            let incident = core.retire_records().is_some();
            drop(core);
            return Ok((false, incident));
        };
        for (buffer, live_len) in [
            (&mut core.young, core.descriptor.young_len),
            (&mut core.old, core.descriptor.old_len),
        ] {
            buffer.words[..live_len].fill(ObjectStorageWord::uninitialized());
            buffer
                .fill_starts(
                    0,
                    live_len,
                    DirectStartMetadata::heap(DirectStartShape::Vacant),
                )
                .expect("the former live prefix fits its retained buffer");
        }
        let incident = core.retire_records().is_some();
        core.marker = marker;
        core.layout_generation = layout_generation;
        core.young_cold_order_revision = 0;
        core.descriptor = CanonicalDescriptor {
            young_capacity: core.descriptor.young_capacity,
            old_capacity: core.descriptor.old_capacity,
            cold_capacity: core.descriptor.cold_capacity,
            ..CanonicalDescriptor::default()
        };
        core.heap_word_stock = RegionSetHeapWordObservation::default();
        core.physical_binary_stock = B5BinaryVHeapScan::default();
        core.old_direct_object_count = 0;
        Ok((true, incident))
    }

    /// Capture the exact non-authoritative identity for one lexical root scan.
    ///
    /// This reads the marker in the live owner core and does not advance the
    /// owner-local publication revision.
    ///
    /// # Errors
    ///
    /// Returns [`TermDomainClockRejection::DomainMismatch`] when `lease`
    /// belongs to another term domain.
    #[doc(hidden)]
    pub fn root_scan_identity(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<RegionRootScanIdentity, TermDomainClockRejection> {
        let marker = &self
            .core
            .as_ref()
            .expect("a borrowed RegionSet owner retains one live core")
            .marker;
        marker
            .root_scan_stamp(lease)
            .map(|stamp| RegionRootScanIdentity { stamp })
    }

    /// Validate scalar publication against this owner's exact domain and the
    /// ordinary destination publication clocks without allocating or mutating.
    ///
    /// # Errors
    ///
    /// Returns the ordinary destination admission rejection for a foreign
    /// lease, a closing or terminal domain, or a terminal VM identity.
    #[doc(hidden)]
    pub fn validate_term_publication(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<(), TermDomainClockRejection> {
        self.publication_marker()
            .map_err(|_| TermDomainClockRejection::DomainMismatch)?
            .fragment_heap_copy_destination(lease)
            .map(|_| ())
    }

    fn lexical_root_scan_identity(
        &self,
        vm: &VmIdentityDomain,
    ) -> Result<RegionRootScanIdentity, TermDomainClockRejection> {
        let marker = &self
            .core
            .as_ref()
            .expect("a borrowed RegionSet owner retains one live core")
            .marker;
        marker
            .root_scan_stamp_for_vm(vm)
            .map(|stamp| RegionRootScanIdentity { stamp })
    }

    fn validate_root_scan_identity(
        &self,
        identity: &RegionRootScanIdentity,
    ) -> Result<(), RegionRootValidationRejection> {
        let marker = &self
            .core
            .as_ref()
            .ok_or(RegionRootValidationRejection::OwnerStorageMalformed)?
            .marker;
        if !marker.same_domain(&identity.stamp) {
            return Err(RegionRootValidationRejection::DomainMismatch);
        }
        if marker.generation() != identity.stamp.generation() {
            return Err(RegionRootValidationRejection::OwnerGenerationMismatch {
                owner: marker.generation(),
                admitted: identity.stamp.generation(),
            });
        }
        if marker.epoch() != identity.stamp.epoch() {
            return Err(RegionRootValidationRejection::ScopeEpochMismatch {
                owner: marker.epoch(),
                admitted: identity.stamp.epoch(),
            });
        }

        Ok(())
    }

    /// Withdraw a pin into inert custody under its original owner and lease.
    ///
    /// No heap mutation, root remapping, or publication occurs. Refusal retains
    /// the unchanged pin, and success preserves its original weak receipt.
    ///
    /// # Errors
    /// Returns exact lease or pin refusal together with the original pin.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original pin"
    )]
    pub fn prepare_pinned_term_owner_transfer(
        &self,
        lease: &SchedulerTermLease,
        pin: RegionSetPinnedTerm,
    ) -> Result<
        RegionSetPinnedTermTransfer,
        (RegionSetPinnedTermTransferRejection, RegionSetPinnedTerm),
    > {
        if let Err(rejection) = self.validate_pin_transfer(lease, &pin) {
            return Err((rejection, pin));
        }
        let RegionSetPinnedTerm {
            stamp,
            word,
            _thread_bound: _,
        } = pin;
        Ok(RegionSetPinnedTermTransfer { stamp, word })
    }

    /// Restore a transferred pin after its original heap has been seated.
    ///
    /// Requalification preserves the original receipt instead of issuing a new
    /// pin against a different heap or a changed publication.
    ///
    /// # Errors
    /// Returns exact refusal with the unchanged transfer carrier.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original transfer carrier"
    )]
    pub fn restore_pinned_term_owner_transfer(
        &self,
        lease: &SchedulerTermLease,
        transfer: RegionSetPinnedTermTransfer,
    ) -> Result<
        RegionSetPinnedTerm,
        (
            RegionSetPinnedTermTransferRejection,
            RegionSetPinnedTermTransfer,
        ),
    > {
        let RegionSetPinnedTermTransfer { stamp, word } = transfer;
        let pin = RegionSetPinnedTerm {
            stamp,
            word,
            _thread_bound: PhantomData,
        };
        if let Err(rejection) = self.validate_pin_transfer(lease, &pin) {
            let RegionSetPinnedTerm {
                stamp,
                word,
                _thread_bound: _,
            } = pin;
            return Err((rejection, RegionSetPinnedTermTransfer { stamp, word }));
        }
        Ok(pin)
    }

    fn validate_pin_transfer(
        &self,
        lease: &SchedulerTermLease,
        pin: &RegionSetPinnedTerm,
    ) -> Result<(), RegionSetPinnedTermTransferRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetPinnedTermTransferRejection::TermDomain)?;
        self.validate_pinned_terms(&identity, core::iter::once(pin))
            .map_err(RegionSetPinnedTermTransferRejection::Pin)
    }

    #[cfg(test)]
    fn advance_scope_epoch_for_test(
        &mut self,
        lease: &SchedulerTermLease,
    ) -> Result<TermScopeEpoch, TermDomainClockRejection> {
        self.core
            .as_mut()
            .expect("a borrowed RegionSet owner retains one live core")
            .marker
            .advance_scope_epoch(lease)
    }

    /// Initialize a checked fresh layout after its input domains are validated.
    #[cfg(test)]
    fn build_fresh_with_plan(
        lease: &SchedulerTermLease,
        mut input: FreshB5Input,
        plan: B5LayoutPlan,
        faults: FaultSelector,
        observe_heap_stock: bool,
    ) -> Result<Self, B5BuildRejection> {
        let expected_descriptor = plan.descriptor;
        let marker = lease
            .mint_publication_target_marker()
            .map_err(B5BuildRejection::TermDomain)?;
        #[cfg(test)]
        {
            update_test_lifecycle(|snapshot| snapshot.allocation_attempts += 1);
            faults.check(BuildFaultPoint::BeforeAllocation)?;
        }

        let mut draft = B5Draft::new(plan, marker, capture_allocator())?;
        #[cfg(test)]
        {
            faults.check(BuildFaultPoint::AfterHeader)?;
            if expected_descriptor.is_some() {
                faults.check(BuildFaultPoint::AfterDescriptor)?;
            }
        }
        initialize_direct_words(
            &mut draft,
            DirectSpace::Young,
            &input.young.words,
            input.young.capacity(),
            &faults,
        )?;
        initialize_start_bytes(&mut draft, DirectSpace::Young, &input.young.starts, &faults)?;
        initialize_direct_words(
            &mut draft,
            DirectSpace::Old,
            &input.old.words,
            input.old.capacity(),
            &faults,
        )?;
        initialize_start_bytes(&mut draft, DirectSpace::Old, &input.old.starts, &faults)?;
        for index in 0..draft.plan.records.len() {
            let record = ColdRecord::prepare(
                input.resident_descriptors[index]
                    .take()
                    .ok_or(B5BuildRejection::MissingDescriptorInput)?,
                draft.core().cold.allocator(),
            )?;
            let age = match &record {
                binary @ (ColdRecord::BinaryLease(_) | ColdRecord::WritableBinaryLease(_)) => {
                    HeapObjectAge::from_binary_generation(binary.binary_lease().generation())
                }
                _ => HeapObjectAge::Fresh,
            };
            let record_plan = draft.plan.records[index];
            write_resident_descriptor_record_at(draft.core_mut(), record_plan, record)?;
            #[cfg(test)]
            faults.check(BuildFaultPoint::AfterDescriptorRecord(index + 1))?;
            let core = draft.core_mut();
            let generation = core.cold[index].generation;
            let placement = core.cold[index].placement;
            core.set_slot_metadata_without_reindex(index, generation, age, placement);
            #[cfg(test)]
            faults.check(BuildFaultPoint::AfterDescriptorSlot(index + 1))?;
        }
        draft.core_mut().rebuild_young_cold_slots();
        #[cfg(test)]
        {
            faults.check(BuildFaultPoint::BeforePublication)?;
            if faults.matches(BuildFaultPoint::CorruptLayoutControlBeforeValidation) {
                draft.core_mut().descriptor.young_capacity += 1;
            }
            if faults.matches(BuildFaultPoint::CorruptSlotControlBeforeValidation) {
                draft.core_mut().descriptor.cold_len += 1;
            }
        }
        draft.validate_before_publication(expected_descriptor)?;
        if observe_heap_stock {
            let source =
                LiveB5Source::from_core(draft.core()).map_err(map_draft_publish_build_rejection)?;
            let mut index = 0;
            let mut old_objects = 0usize;
            while index < source.descriptor.old_len {
                index = direct_object_end(&source, DirectSpace::Old, index)
                    .map_err(map_draft_publish_build_rejection)?;
                old_objects = old_objects
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            }
            draft.core_mut().old_direct_object_count = old_objects;
            draft.publish().map_err(map_draft_publish_build_rejection)
        } else {
            // Deliberately malformed scanner fixtures need to reach their
            // rejecting consumer without asking construction-time occupancy
            // observation to validate them first.
            Ok(draft.publish_with_heap_word_stock(RegionSetHeapWordObservation::default()))
        }
    }

    fn prepare_term_build_candidate(
        &self,
        lease: &SchedulerTermLease,
        existing_roots: &[ExecutionWord],
        mut plan: PreparedGraphTermBuild,
        replacement_young_binary_words: usize,
        replacement_old_binary_words: usize,
    ) -> Result<PreparedRegionSetTermBuild, RegionSetTermBuildRejection> {
        let source = LiveB5Source::open(self).map_err(map_term_build_relocation_rejection)?;
        normalize_term_build_flat_atoms(&mut plan, existing_roots, &[])?;
        let match_lease_pins = prepare_match_lease_pins(&source, &plan, existing_roots, None)?;
        let new_placement = match plan.message_purpose {
            TermBuildMessagePurpose::Ordinary => HeapObjectPlacement::Heap,
            TermBuildMessagePurpose::Incoming(None) => HeapObjectPlacement::Fragment,
            TermBuildMessagePurpose::Incoming(Some(allocation)) => {
                allocation.placement(plan.direct_message_copy_words())
            }
        };
        retain_term_build_identities(&source, lease, &mut plan.nodes)?;
        for index in source.descriptor.young_len..source.descriptor.young_capacity {
            if source
                .start(DirectSpace::Young, index)
                .map_err(map_term_build_relocation_rejection)?
                != DirectStartShape::Vacant
                || !matches!(
                    source
                        .word(DirectSpace::Young, index)
                        .map_err(map_term_build_relocation_rejection)?
                        .decode_control(),
                    Ok(ObjectStorageControl::Uninitialized)
                )
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        let young_len = source
            .descriptor
            .young_len
            .checked_add(plan.direct_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let cold_len = source
            .descriptor
            .cold_len
            .checked_add(plan.cold_descriptors)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let young_capacity = if young_len > source.descriptor.young_capacity {
            Self::term_build_growth_capacity(source.descriptor, plan.direct_words)?
        } else {
            source.descriptor.young_capacity
        };
        let descriptor = CanonicalDescriptor {
            young_len,
            young_fragment_words: source
                .descriptor
                .young_fragment_words
                .checked_add(if new_placement == HeapObjectPlacement::Fragment {
                    plan.direct_words
                } else {
                    0
                })
                .ok_or(RegionSetTermBuildRejection::Capacity)?,
            young_survivor_words: source.descriptor.young_survivor_words,
            young_capacity,
            old_len: source.descriptor.old_len,
            old_capacity: collection::physical_old_capacity(
                source.descriptor.old_capacity,
                source.descriptor.old_len,
                young_capacity,
            )
            .map_err(map_term_build_relocation_rejection)?,
            cold_len,
            cold_capacity: Self::term_build_cold_capacity(source.descriptor, cold_len)?,
        };
        validate_canonical_descriptor_for_build(descriptor)
            .map_err(map_term_build_build_rejection)?;
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(cold_len)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_capacity(&record_kinds, cold_len) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        record_kinds.extend(source.record_kinds());
        for node in &plan.nodes {
            match node {
                TermBuildNode::Ref { identity } if !identity.is_internal() => {
                    record_kinds.push(DescriptorRecordKind::ResidentRef);
                }
                TermBuildNode::Ref { .. } => {}
                TermBuildNode::MagicRef { descriptor } => {
                    if descriptor.is_none() {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    }
                    record_kinds.push(DescriptorRecordKind::ResidentMagicRef);
                }
                TermBuildNode::Port { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentPort);
                }
                TermBuildNode::Resource { descriptor } => {
                    if descriptor.is_none() {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    }
                    record_kinds.push(DescriptorRecordKind::ResidentResource);
                }
                TermBuildNode::Pid { identity } if !identity.is_internal() => {
                    record_kinds.push(DescriptorRecordKind::ResidentPid);
                }
                TermBuildNode::Fun { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentFun);
                }
                TermBuildNode::BigInt { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentBigInt);
                }
                TermBuildNode::Float { .. } => {}
                TermBuildNode::NativeRecord { .. } | TermBuildNode::NativeRecordUpdate { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentNativeRecord);
                }
                TermBuildNode::MatchContext { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentMatchContext);
                }
                TermBuildNode::Binary { payload, .. } => {
                    let payload = payload
                        .as_ref()
                        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    if payload.is_leased() {
                        record_kinds.push(DescriptorRecordKind::ResidentBinaryLease);
                    }
                }
                TermBuildNode::Pid { .. }
                | TermBuildNode::Cons { .. }
                | TermBuildNode::Tuple { .. }
                | TermBuildNode::TupleUpdate { .. }
                | TermBuildNode::FlatMap { .. }
                | TermBuildNode::HamtMap { .. }
                | TermBuildNode::BinaryView { .. } => {}
            }
        }
        if record_kinds.len() != cold_len {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let layout = B5LayoutPlan::prepare_descriptor(Some(descriptor), &record_kinds)
            .map_err(map_term_build_build_rejection)?;
        let faults = RelocationFaultSelector::default();
        let mut draft = begin_stopped_replacement(
            Some(lease),
            &source,
            Some(descriptor),
            layout,
            &faults,
            None,
            None,
        )
        .map_err(map_term_build_relocation_rejection)?;
        draft.new_object_placement = new_placement;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            DirectSpace::Young,
            descriptor.young_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::AppendAtLiveEnd,
        )
        .map_err(map_term_build_relocation_rejection)?;
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            DirectSpace::Old,
            descriptor.old_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_term_build_relocation_rejection)?;
        let rewritten_existing_roots =
            rewrite_stopped_roots(existing_roots, &source, draft.core(), &faults, &mut work)
                .map_err(map_term_build_relocation_rejection)?;
        initialize_relocated_descriptors(&mut draft, &source, None, &faults, &mut work)
            .map_err(map_term_build_relocation_rejection)?;

        if let Some(alias) = plan.active_writable_alias.as_ref() {
            let source_word = existing_roots
                .get(alias.source_root_ordinal)
                .copied()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let DecodedExecutionWord::Direct(reference) = source_word
                .decode()
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            else {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            };
            let (space, source_index, direct_kind) = source
                .direct_coordinate(
                    reference,
                    RelocationWordLocation::Root(alias.source_root_ordinal),
                )
                .map_err(map_term_build_relocation_rejection)?;
            if direct_kind != DirectKind::Boxed {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            let source_header = match source
                .word(space, source_index)
                .map_err(map_term_build_relocation_rejection)?
                .decode_control()
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            {
                ObjectStorageControl::Header(header) => header,
                _ => return Err(RegionSetTermBuildRejection::OwnerStorageInvariant),
            };
            if !matches!(
                source_header.kind(),
                ObjectKind::Binary | ObjectKind::BitBinary
            ) {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            let source_window = source
                .validate_binary_window(space, source_index, source_header)
                .map_err(map_term_build_relocation_rejection)?;
            let source_lease = source_window
                .lease
                .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            if source_window.bit_start != Some(0)
                || source_window.active_writable_epoch != Some(alias.source_epoch)
                || source_lease.slot_index != alias.source_slot_index
                || source_lease.slot_generation != alias.source_slot_generation
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            let (_, source_plan, source_record) = source
                .record_pointer(source_lease.slot_index)
                .map_err(map_term_build_relocation_rejection)?;
            if source_plan.kind != DescriptorRecordKind::ResidentBinaryLease {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            let source_descriptor = source_record.binary_lease();
            if !source_descriptor.admits_writer_epoch(alias.source_epoch)
                || source_descriptor.owner().accessible_bit_len() != Some(source_window.bit_len)
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }

            let destination_index = source
                .descriptor
                .young_len
                .checked_add(alias.direct_offset)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let one_based_slot = alias
                .source_slot_index
                .checked_add(1)
                .and_then(|slot| u32::try_from(slot).ok())
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let lease_reference =
                ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            let words = [
                ObjectStorageWord::header(source_header.kind(), 6)
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                ObjectStorageWord::from_raw(BINARY_WINDOW_ACTIVE_WRITABLE),
                ObjectStorageWord::from_raw(source_window.bit_len),
                ObjectStorageWord::from_raw(0),
                ObjectStorageWord::from_raw(alias.source_epoch),
                ObjectStorageWord::execution(lease_reference),
                ObjectStorageWord::from_raw(alias.source_slot_generation.get()),
            ];
            for (word_offset, word) in words.into_iter().enumerate() {
                write_relocated_direct_word(
                    &mut draft,
                    DirectSpace::Young,
                    destination_index
                        .checked_add(word_offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    word,
                    &faults,
                )
                .map_err(map_term_build_relocation_rejection)?;
            }
        }

        for node_index in 0..plan.nodes.len() {
            let node = &plan.nodes[node_index];
            let placement = *plan
                .node_placements
                .get(node_index)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            match node {
                TermBuildNode::Ref { identity } if identity.is_internal() => {
                    local_ref::initialize_term_build_local_ref(
                        &mut draft,
                        source.descriptor.young_len,
                        placement,
                        identity,
                        &faults,
                    )?;
                }
                TermBuildNode::Ref { identity } => {
                    let destination_index =
                        cold_descriptor_destination(placement, source.descriptor.cold_len)?;
                    install_initial_term_build_descriptor(
                        &mut draft,
                        destination_index,
                        ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                            identity: identity.clone(),
                        }),
                        &faults,
                    )?;
                }
                TermBuildNode::MagicRef { .. } => {
                    let destination_index =
                        cold_descriptor_destination(placement, source.descriptor.cold_len)?;
                    let TermBuildNode::MagicRef { descriptor } = &mut plan.nodes[node_index] else {
                        unreachable!("the selected node retains its descriptor family");
                    };
                    let descriptor = descriptor
                        .take()
                        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    install_initial_term_build_descriptor(
                        &mut draft,
                        destination_index,
                        ResidentDescriptorInput::MagicRef(descriptor),
                        &faults,
                    )?;
                }
                TermBuildNode::Port { identity } => {
                    let destination_index =
                        cold_descriptor_destination(placement, source.descriptor.cold_len)?;
                    install_initial_term_build_descriptor(
                        &mut draft,
                        destination_index,
                        ResidentDescriptorInput::Port(ResidentPortDescriptor {
                            identity: identity.clone(),
                        }),
                        &faults,
                    )?;
                }
                TermBuildNode::Resource { .. } => {
                    let destination_index =
                        cold_descriptor_destination(placement, source.descriptor.cold_len)?;
                    let TermBuildNode::Resource { descriptor } = &mut plan.nodes[node_index] else {
                        unreachable!("the selected node retains its descriptor family");
                    };
                    let descriptor = descriptor
                        .take()
                        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    install_initial_term_build_descriptor(
                        &mut draft,
                        destination_index,
                        ResidentDescriptorInput::Resource(descriptor),
                        &faults,
                    )?;
                }
                TermBuildNode::Pid { identity } => {
                    if matches!(placement, TermBuildNodePlacement::LocalPid { .. }) {
                        continue;
                    }
                    let destination_index =
                        cold_descriptor_destination(placement, source.descriptor.cold_len)?;
                    install_initial_term_build_descriptor(
                        &mut draft,
                        destination_index,
                        ResidentDescriptorInput::Pid(ResidentPidDescriptor {
                            identity: identity.clone(),
                        }),
                        &faults,
                    )?;
                }
                TermBuildNode::Fun {
                    module,
                    function,
                    creator,
                    env,
                    new_uniq,
                    arity,
                    fun_label,
                    index,
                    old_index,
                    old_uniq,
                    carrier,
                } => {
                    let TermBuildNodePlacement::Cold { ordinal } = placement else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_fun(
                        &mut draft,
                        &source,
                        &plan,
                        existing_roots,
                        &[],
                        *module,
                        *function,
                        creator.as_ref(),
                        env,
                        *new_uniq,
                        *arity,
                        *fun_label,
                        *index,
                        *old_index,
                        *old_uniq,
                        *carrier,
                        source.descriptor.young_len,
                        source.descriptor.cold_len,
                        ordinal,
                        &faults,
                        &mut work,
                    )?;
                }
                TermBuildNode::NativeRecordUpdate {
                    source: record_source,
                    module,
                    name,
                    is_exported,
                    field_count,
                    updates,
                } => {
                    let TermBuildNodePlacement::Cold { ordinal } = placement else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_native_record_update(
                        &mut draft,
                        &source,
                        &plan,
                        existing_roots,
                        &[],
                        *record_source,
                        *module,
                        *name,
                        *is_exported,
                        *field_count,
                        updates,
                        source.descriptor.young_len,
                        source.descriptor.cold_len,
                        ordinal,
                        &faults,
                        &mut work,
                    )?;
                }
                TermBuildNode::Cons { head, tail } => {
                    let TermBuildNodePlacement::Direct {
                        offset,
                        kind: DirectKind::Cons,
                    } = placement
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    let destination_index = source
                        .descriptor
                        .young_len
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    for (offset, value) in [*head, *tail].into_iter().enumerate() {
                        let field_index = destination_index
                            .checked_add(offset)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let word = resolve_term_build_value(
                            &plan,
                            existing_roots,
                            &[],
                            value,
                            &source,
                            draft.core(),
                            source.descriptor.young_len,
                            source.descriptor.cold_len,
                            RelocationWordLocation::Direct {
                                space: DirectSpace::Young,
                                index: field_index,
                            },
                            &mut work,
                        )?;
                        write_relocated_direct_word(
                            &mut draft,
                            DirectSpace::Young,
                            field_index,
                            ObjectStorageWord::execution(word),
                            &faults,
                        )
                        .map_err(map_term_build_relocation_rejection)?;
                    }
                }
                TermBuildNode::Tuple { fields } => {
                    if fields.is_empty() && matches!(placement, TermBuildNodePlacement::EmptyTuple)
                    {
                        continue;
                    }
                    let TermBuildNodePlacement::Direct {
                        offset,
                        kind: DirectKind::Boxed,
                    } = placement
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    let destination_index = source
                        .descriptor
                        .young_len
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let payload_words = u64::try_from(fields.len())
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    let header = ObjectStorageWord::header(ObjectKind::Tuple, payload_words)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    write_relocated_direct_word(
                        &mut draft,
                        DirectSpace::Young,
                        destination_index,
                        header,
                        &faults,
                    )
                    .map_err(map_term_build_relocation_rejection)?;
                    for (offset, value) in fields.iter().copied().enumerate() {
                        let field_index = destination_index
                            .checked_add(offset)
                            .and_then(|index| index.checked_add(1))
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let word = resolve_term_build_value(
                            &plan,
                            existing_roots,
                            &[],
                            value,
                            &source,
                            draft.core(),
                            source.descriptor.young_len,
                            source.descriptor.cold_len,
                            RelocationWordLocation::Direct {
                                space: DirectSpace::Young,
                                index: field_index,
                            },
                            &mut work,
                        )?;
                        write_relocated_direct_word(
                            &mut draft,
                            DirectSpace::Young,
                            field_index,
                            ObjectStorageWord::execution(word),
                            &faults,
                        )
                        .map_err(map_term_build_relocation_rejection)?;
                    }
                }
                TermBuildNode::TupleUpdate {
                    source: tuple_source,
                    fields,
                } => {
                    let offset = match placement {
                        TermBuildNodePlacement::EmptyTuple if fields.is_empty() => 0,
                        TermBuildNodePlacement::Direct {
                            offset,
                            kind: DirectKind::Boxed,
                        } => offset,
                        _ => return Err(RegionSetTermBuildRejection::OwnerStorageInvariant),
                    };
                    initialize_term_build_tuple_update(
                        &mut draft,
                        &source,
                        &plan,
                        existing_roots,
                        &[],
                        *tuple_source,
                        fields,
                        source.descriptor.young_len,
                        source.descriptor.cold_len,
                        offset,
                        &faults,
                        &mut work,
                    )?;
                }
                TermBuildNode::BigInt { .. } => {
                    let destination_index =
                        cold_descriptor_destination(placement, source.descriptor.cold_len)?;
                    let TermBuildNode::BigInt { sign, limbs } = &mut plan.nodes[node_index] else {
                        unreachable!("the selected node retains its bigint family");
                    };
                    let record = ResidentDescriptorInput::BigInt(
                        ResidentBigIntDescriptor::new(*sign, core::mem::take(limbs))
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    );
                    install_initial_term_build_descriptor(
                        &mut draft,
                        destination_index,
                        record,
                        &faults,
                    )?;
                }
                TermBuildNode::Float { bits } => {
                    initialize_term_build_float(
                        &mut draft,
                        source.descriptor.young_len,
                        placement,
                        *bits,
                        &faults,
                    )?;
                }
                TermBuildNode::HamtMap { children, route } => {
                    let TermBuildNodePlacement::Direct {
                        offset,
                        kind: DirectKind::Boxed,
                    } = placement
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_hamt_map(
                        &mut draft,
                        &source,
                        &plan,
                        existing_roots,
                        &[],
                        children,
                        route,
                        source.descriptor.young_len,
                        source.descriptor.cold_len,
                        offset,
                        &faults,
                        &mut work,
                    )?;
                }
                TermBuildNode::FlatMap {
                    pair_count,
                    children,
                } => {
                    let TermBuildNodePlacement::Direct {
                        offset,
                        kind: DirectKind::Boxed,
                    } = placement
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_flat_map(
                        &mut draft,
                        &source,
                        &plan,
                        existing_roots,
                        &[],
                        *pair_count,
                        children,
                        source.descriptor.young_len,
                        source.descriptor.cold_len,
                        offset,
                        &faults,
                        &mut work,
                    )?;
                }
                TermBuildNode::NativeRecord {
                    definition,
                    module,
                    name,
                    is_exported,
                    field_names,
                    fields,
                    ..
                } => {
                    let TermBuildNodePlacement::Cold { ordinal } = placement else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_native_record(
                        &mut draft,
                        &source,
                        &plan,
                        existing_roots,
                        &[],
                        *definition,
                        *module,
                        *name,
                        *is_exported,
                        field_names,
                        fields,
                        source.descriptor.young_len,
                        source.descriptor.cold_len,
                        ordinal,
                        &faults,
                        &mut work,
                    )?;
                }
                TermBuildNode::MatchContext {
                    source: context_source,
                    expected,
                    bit_position,
                    bit_end,
                } => {
                    let TermBuildNodePlacement::Cold { ordinal } = placement else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_match_context(
                        &mut draft,
                        &source,
                        &plan,
                        existing_roots,
                        &[],
                        *context_source,
                        expected.as_ref(),
                        *bit_position,
                        *bit_end,
                        source.descriptor.young_len,
                        source.descriptor.cold_len,
                        ordinal,
                        &faults,
                        &mut work,
                    )?;
                }
                TermBuildNode::BinaryView {
                    expected,
                    source: value,
                    kind,
                    bit_start,
                    bit_len,
                    is_match_context_backing,
                } => {
                    let TermBuildNodePlacement::Direct { offset, .. } = placement else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    let index = source
                        .descriptor
                        .young_len
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let mut words = term_build_binary_view_words(
                        &source,
                        &plan,
                        existing_roots,
                        *value,
                        expected,
                        *kind,
                        *bit_start,
                        *bit_len,
                        *is_match_context_backing,
                        &mut work,
                    )?;
                    if *is_match_context_backing {
                        words[1] = ObjectStorageWord::from_raw(BINARY_WINDOW_MATCH_BACKING);
                    }
                    for (offset, word) in words.into_iter().enumerate() {
                        write_relocated_direct_word(
                            &mut draft,
                            DirectSpace::Young,
                            index + offset,
                            word,
                            &faults,
                        )
                        .map_err(map_term_build_relocation_rejection)?;
                    }
                }
                TermBuildNode::Binary {
                    kind,
                    bit_start,
                    bit_len,
                    source: provenance,
                    ..
                } => {
                    let (kind, bit_start, bit_len) = (*kind, *bit_start, *bit_len);

                    let temporary_inline = *provenance == TermBuildBinarySource::TemporaryWritable
                        && bit_len <= BINARY_INLINE_BITS_LIMIT;
                    let TermBuildNodePlacement::Binary {
                        offset,
                        lease_ordinal,
                    } = placement
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    let TermBuildNode::Binary { payload, .. } = &mut plan.nodes[node_index] else {
                        unreachable!("the selected node retains its binary family");
                    };
                    let payload = payload
                        .take()
                        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    let destination_index = source
                        .descriptor
                        .young_len
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    if let Some(lease_ordinal) = lease_ordinal {
                        let TermBuildBinaryPayload::Leased(descriptor) = payload else {
                            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                        };
                        let descriptor_index = source
                            .descriptor
                            .cold_len
                            .checked_add(lease_ordinal)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let active_epoch = if descriptor.writable_active {
                            descriptor.writable_epoch
                        } else {
                            0
                        };
                        install_initial_term_build_descriptor(
                            &mut draft,
                            descriptor_index,
                            ResidentDescriptorInput::BinaryLease(descriptor),
                            &faults,
                        )?;
                        let one_based_slot = descriptor_index
                            .checked_add(1)
                            .and_then(|slot| u32::try_from(slot).ok())
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let reference =
                            ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0)
                                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        let extent = if temporary_inline {
                            fresh_inline_writer_words(bit_len)
                                .ok_or(RegionSetTermBuildRejection::Capacity)?
                        } else if active_epoch == 0 {
                            6
                        } else {
                            7
                        };
                        let mut words = Vec::with_capacity(extent);
                        words.push(
                            ObjectStorageWord::header(kind, (extent - 1) as u64)
                                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                        );
                        words.push(ObjectStorageWord::from_raw(if temporary_inline {
                            BINARY_WINDOW_TEMP_INLINE
                        } else if active_epoch == 0 {
                            BINARY_WINDOW_LEASED
                        } else {
                            BINARY_WINDOW_ACTIVE_WRITABLE
                        }));
                        words.push(ObjectStorageWord::from_raw(bit_len));
                        words.push(ObjectStorageWord::from_raw(bit_start));
                        if active_epoch != 0 {
                            words.push(ObjectStorageWord::from_raw(active_epoch));
                        }
                        words.push(ObjectStorageWord::execution(reference));
                        words.push(ObjectStorageWord::from_raw(
                            DescriptorSlotGeneration::INITIAL.get(),
                        ));
                        words.resize(extent, ObjectStorageWord::from_raw(0));
                        for (word_offset, word) in words.into_iter().enumerate() {
                            write_relocated_direct_word(
                                &mut draft,
                                DirectSpace::Young,
                                destination_index
                                    .checked_add(word_offset)
                                    .ok_or(RegionSetTermBuildRejection::Capacity)?,
                                word,
                                &faults,
                            )
                            .map_err(map_term_build_relocation_rejection)?;
                        }
                    } else {
                        let TermBuildBinaryPayload::Inline(payload) = payload else {
                            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                        };
                        if bit_start != 0 {
                            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                        }
                        let data_words = payload.bytes.len().div_ceil(BEAM_WORD_BYTES);
                        let header = ObjectStorageWord::header(
                            kind,
                            u64::try_from(
                                2_usize
                                    .checked_add(data_words)
                                    .ok_or(RegionSetTermBuildRejection::Capacity)?,
                            )
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                        )
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                        for (word_offset, word) in [
                            header,
                            ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE),
                            ObjectStorageWord::from_raw(bit_len),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            write_relocated_direct_word(
                                &mut draft,
                                DirectSpace::Young,
                                destination_index
                                    .checked_add(word_offset)
                                    .ok_or(RegionSetTermBuildRejection::Capacity)?,
                                word,
                                &faults,
                            )
                            .map_err(map_term_build_relocation_rejection)?;
                        }
                        for (data_index, chunk) in payload.bytes.chunks(BEAM_WORD_BYTES).enumerate()
                        {
                            let mut packed = [0_u8; BEAM_WORD_BYTES];
                            packed[..chunk.len()].copy_from_slice(chunk);
                            write_relocated_direct_word(
                                &mut draft,
                                DirectSpace::Young,
                                destination_index
                                    .checked_add(3)
                                    .and_then(|index| index.checked_add(data_index))
                                    .ok_or(RegionSetTermBuildRejection::Capacity)?,
                                ObjectStorageWord::from_raw(u64::from_be_bytes(packed)),
                                &faults,
                            )
                            .map_err(map_term_build_relocation_rejection)?;
                        }
                    }
                }
            }
        }
        if plan.nodes.iter().any(|node| {
            matches!(
                node,
                TermBuildNode::Binary {
                    payload: Some(_),
                    ..
                }
            )
        }) {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        if faults.has_any_fault() {
            for index in young_len..descriptor.young_capacity {
                write_relocated_direct_word(
                    &mut draft,
                    DirectSpace::Young,
                    index,
                    ObjectStorageWord::uninitialized(),
                    &faults,
                )
                .map_err(map_term_build_relocation_rejection)?;
            }
        }
        initialize_term_build_starts(
            &mut draft,
            &source,
            &plan.direct_starts,
            descriptor.young_capacity,
            descriptor.young_len,
            &faults,
        )?;
        let exported_root = if let Some(alias) = plan.active_writable_alias.as_ref() {
            let index = source
                .descriptor
                .young_len
                .checked_add(alias.direct_offset)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let pointer = destination_direct_pointer(draft.core(), DirectSpace::Young, index)
                .map_err(|rejection| {
                    map_term_build_relocation_rejection(B5RelocationRejection::from(rejection))
                })?;
            ExecutionWord::direct(pointer, DirectKind::Boxed)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
        } else {
            resolve_term_build_value(
                &plan,
                existing_roots,
                &[],
                plan.root,
                &source,
                draft.core(),
                source.descriptor.young_len,
                source.descriptor.cold_len,
                RelocationWordLocation::Root(existing_roots.len()),
                &mut work,
            )?
        };
        resolve_term_build_cohort_outputs(
            &mut plan,
            existing_roots,
            &[],
            &source,
            draft.core(),
            source.descriptor.young_len,
            source.descriptor.cold_len,
            &mut work,
        )?;
        draft
            .validate_before_publication(Some(descriptor))
            .map_err(map_term_build_build_rejection)?;
        let candidate = draft
            .publish()
            .map_err(map_term_build_relocation_rejection)?;
        let candidate_source =
            LiveB5Source::open(&candidate).map_err(map_term_build_relocation_rejection)?;
        let output_roots = plan
            .cohort_outputs
            .as_ref()
            .and_then(|outputs| outputs.words.as_deref())
            .unwrap_or(core::slice::from_ref(&exported_root));
        let reachability = trace_b5_reachability(&candidate_source, output_roots)
            .map_err(map_term_build_relocation_rejection)?;
        for placement in plan.node_placements.iter().copied() {
            let reachable = match placement {
                TermBuildNodePlacement::EmptyTuple | TermBuildNodePlacement::LocalPid { .. } => {
                    true
                }
                TermBuildNodePlacement::Direct { offset, .. } => {
                    let index = source
                        .descriptor
                        .young_len
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    reachability.object_marks(DirectSpace::Young).get(index) == Some(&1)
                }
                TermBuildNodePlacement::Cold { ordinal } => {
                    let index = source
                        .descriptor
                        .cold_len
                        .checked_add(ordinal)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    reachability.descriptors.get(index) == Some(&1)
                }
                TermBuildNodePlacement::Binary { offset, .. } => {
                    let index = source
                        .descriptor
                        .young_len
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    reachability.object_marks(DirectSpace::Young).get(index) == Some(&1)
                }
            };
            if !reachable {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        if let Some(alias) = plan.active_writable_alias.as_ref() {
            let index = source
                .descriptor
                .young_len
                .checked_add(alias.direct_offset)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            if reachability.object_marks(DirectSpace::Young).get(index) != Some(&1)
                || reachability.descriptors.get(alias.source_slot_index) != Some(&1)
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        let active_writable_alias = plan.active_writable_alias.take();
        let cohort_outputs = plan
            .cohort_outputs
            .take()
            .and_then(|outputs| outputs.words)
            .map(|words| RegionSetTermBuildOutputs::from_vec(words.into_vec()));
        let fragment_span = if new_placement == HeapObjectPlacement::Fragment
            && (candidate_source.descriptor.young_len > source.descriptor.young_len
                || candidate_source.descriptor.cold_len > source.descriptor.cold_len)
        {
            let cold_count = candidate_source
                .descriptor
                .cold_len
                .checked_sub(source.descriptor.cold_len)
                .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            let mut cold_loci = BuildVec::new_in(capture_allocator());
            cold_loci
                .try_reserve_exact(cold_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for index in source.descriptor.cold_len..candidate_source.descriptor.cold_len {
                let (slot, _, _) = candidate_source
                    .record_pointer(index)
                    .map_err(map_term_build_relocation_rejection)?;
                cold_loci.push((index, slot.generation));
            }
            let cold_loci = finish_exact_build_box(cold_loci, cold_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            Some(RegionSetLiteralAreaFragmentSpan::from_committed_tail(
                candidate_source.marker().generation(),
                candidate_source.core.layout_generation,
                source.descriptor.young_len,
                candidate_source.descriptor.young_len,
                cold_loci,
            )?)
        } else {
            None
        };
        Ok(PreparedRegionSetTermBuild {
            cohort_outputs,
            candidate,
            existing_roots: rewritten_existing_roots,
            exported_root,
            fragment_words: if fragment_span.is_some() {
                plan.allocation_words
            } else {
                0
            },
            fragment_span,
            constructed_objects: plan
                .node_placements
                .iter()
                .filter(|placement| {
                    !matches!(
                        placement,
                        TermBuildNodePlacement::EmptyTuple
                            | TermBuildNodePlacement::LocalPid { .. }
                    )
                })
                .count()
                + usize::from(active_writable_alias.is_some()),
            constructed_words: plan.direct_words,
            allocation_words: plan.allocation_words,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement: source.retirement_plan(),
            active_writable_alias,
            match_lease_pins,
        })
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    fn project_direct(
        &self,
        space: DirectSpace,
        index: usize,
        expected_shape: DirectStartShape,
    ) -> Result<ObjectStorageWord, B5ProjectionRejection> {
        let core = self.live_header()?;
        core.validate_geometry()?;
        let len = match space {
            DirectSpace::Young => core.descriptor.young_len,
            DirectSpace::Old => core.descriptor.old_len,
        };
        if index >= len {
            return Err(B5ProjectionRejection::IndexOutOfBounds);
        }
        let observed_shape = core.direct(space).start(index)?.shape;
        if observed_shape != expected_shape {
            return Err(B5ProjectionRejection::NotExactStart {
                expected: expected_shape,
                observed: observed_shape,
            });
        }
        let word = core.direct(space).word(index)?;
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.direct_projections += 1);
        Ok(word)
    }

    fn descriptor_reference(
        &self,
        one_based_slot: NonZeroU32,
    ) -> Result<DescriptorReference, B5ProjectionRejection> {
        self.descriptor_reference_in_source(one_based_slot, None)
    }

    fn descriptor_reference_in_source(
        &self,
        one_based_slot: NonZeroU32,
        source: Option<&LiveB5Source<'_>>,
    ) -> Result<DescriptorReference, B5ProjectionRejection> {
        let (slot, kind, _) = self.descriptor_locus_for_projection(one_based_slot, source)?;
        let (owner_generation, scope_epoch) = self.owner_identity()?;
        Ok(DescriptorReference {
            one_based_slot,
            owner_generation,
            scope_epoch,
            generation: slot.generation,
            kind,
        })
    }

    fn project_descriptor(
        &self,
        reference: DescriptorReference,
    ) -> Result<ResidentDescriptorView<'_>, B5ProjectionRejection> {
        self.project_descriptor_in_source(reference, None)
    }

    fn project_descriptor_in_source(
        &self,
        reference: DescriptorReference,
        source: Option<&LiveB5Source<'_>>,
    ) -> Result<ResidentDescriptorView<'_>, B5ProjectionRejection> {
        let (owner_generation, scope_epoch) = self.owner_identity()?;
        if owner_generation != reference.owner_generation {
            return Err(B5ProjectionRejection::OwnerGenerationMismatch {
                expected: reference.owner_generation,
                observed: owner_generation,
            });
        }
        if scope_epoch != reference.scope_epoch {
            return Err(B5ProjectionRejection::ScopeEpochMismatch {
                expected: reference.scope_epoch,
                observed: scope_epoch,
            });
        }
        let (slot, observed_kind, record) =
            self.descriptor_locus_for_projection(reference.one_based_slot, source)?;
        self.project_descriptor_at_checked_locus(reference, slot, observed_kind, record)
    }

    // Only private checked-locus producers invoke this projection. No locus
    // is retained beyond its immutable owner/source borrow.
    fn project_descriptor_at_checked_locus<'record>(
        &self,
        reference: DescriptorReference,
        slot: ColdDescriptorSlot,
        observed_kind: DescriptorRecordKind,
        record: &'record ColdRecord,
    ) -> Result<ResidentDescriptorView<'record>, B5ProjectionRejection> {
        if slot.generation != reference.generation {
            return Err(B5ProjectionRejection::SlotGenerationMismatch {
                expected: reference.generation,
                observed: slot.generation,
            });
        }
        if observed_kind != reference.kind {
            return Err(B5ProjectionRejection::RecordKindMismatch {
                expected: reference.kind,
                observed: observed_kind,
            });
        }
        match observed_kind {
            DescriptorRecordKind::Vacant => Err(B5ProjectionRejection::SlotOutOfBounds),
            DescriptorRecordKind::ResidentBigInt => {
                // SAFETY: the qualified slot kind, exact checked record start,
                // alignment, and complete extent select this concrete type.
                let descriptor = record.big_int();
                descriptor
                    .validate()
                    .map_err(DescriptorPayloadRejection::BigInt)?;
                Ok(ResidentDescriptorView::BigInt(descriptor))
            }
            DescriptorRecordKind::ResidentRef => {
                // SAFETY: same qualified concrete-record premise.
                Ok(ResidentDescriptorView::Ref(record.reference()))
            }
            DescriptorRecordKind::ResidentMagicRef => {
                // SAFETY: same qualified concrete-record premise.
                let descriptor = record.magic_ref();
                descriptor
                    .validate_marker(self.publication_marker()?)
                    .map_err(DescriptorPayloadRejection::MagicRef)?;
                Ok(ResidentDescriptorView::MagicRef(descriptor))
            }
            DescriptorRecordKind::ResidentFun => Err(
                B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection {
                    kind: observed_kind,
                },
            ),
            DescriptorRecordKind::ResidentPort => {
                // SAFETY: same qualified concrete-record premise.
                Ok(ResidentDescriptorView::Port(record.port()))
            }
            DescriptorRecordKind::ResidentResource => {
                // SAFETY: same qualified concrete-record premise.
                Ok(ResidentDescriptorView::Resource(record.resource()))
            }
            DescriptorRecordKind::ResidentPid => {
                // SAFETY: same qualified concrete-record premise.
                Ok(ResidentDescriptorView::Pid(record.pid()))
            }
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: the qualified slot kind and checked record extent
                // select one concrete ordinary lease.
                let descriptor = record.binary_lease();
                descriptor.validate_process_ownership()?;
                Ok(ResidentDescriptorView::BinaryLease(descriptor))
            }
            DescriptorRecordKind::ResidentMatchContext => {
                // SAFETY: same qualified concrete-record premise.
                let descriptor = record.match_context();
                descriptor
                    .validate_cursor()
                    .map_err(DescriptorPayloadRejection::MatchContext)?;
                Ok(ResidentDescriptorView::MatchContext(descriptor))
            }
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: the qualified slot kind, exact checked record start,
                // alignment, and complete extent select this concrete type.
                let descriptor = record.native_record();
                descriptor.validate()?;
                Ok(ResidentDescriptorView::NativeRecord(descriptor))
            }
            DescriptorRecordKind::ResidentLiteralArea => Err(
                B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection {
                    kind: observed_kind,
                },
            ),
        }
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    fn project_fun_descriptor(
        &self,
        reference: DescriptorReference,
    ) -> Result<ResidentFunProjection<'_>, B5ProjectionRejection> {
        self.project_fun_descriptor_in_source(reference, None)
    }

    fn project_fun_descriptor_in_source(
        &self,
        reference: DescriptorReference,
        source: Option<&LiveB5Source<'_>>,
    ) -> Result<ResidentFunProjection<'_>, B5ProjectionRejection> {
        let (owner_generation, scope_epoch) = self.owner_identity()?;
        if owner_generation != reference.owner_generation {
            return Err(B5ProjectionRejection::OwnerGenerationMismatch {
                expected: reference.owner_generation,
                observed: owner_generation,
            });
        }
        if scope_epoch != reference.scope_epoch {
            return Err(B5ProjectionRejection::ScopeEpochMismatch {
                expected: reference.scope_epoch,
                observed: scope_epoch,
            });
        }
        let (slot, observed_kind, record) =
            self.descriptor_locus_for_projection(reference.one_based_slot, source)?;
        if slot.generation != reference.generation {
            return Err(B5ProjectionRejection::SlotGenerationMismatch {
                expected: reference.generation,
                observed: slot.generation,
            });
        }
        if observed_kind != reference.kind {
            return Err(B5ProjectionRejection::RecordKindMismatch {
                expected: reference.kind,
                observed: observed_kind,
            });
        }
        if observed_kind != DescriptorRecordKind::ResidentFun {
            return Err(B5ProjectionRejection::RecordKindMismatch {
                expected: DescriptorRecordKind::ResidentFun,
                observed: observed_kind,
            });
        }
        // SAFETY: the qualified slot kind, exact checked record start,
        // alignment, and complete extent select this resident Fun record.
        let descriptor = record.fun();
        descriptor.validate_marker(self.publication_marker()?)?;
        Ok(ResidentFunProjection {
            module: &descriptor.module,
            function: &descriptor.function,
            creator: descriptor.creator.as_ref(),
            environment: &descriptor.children.slots,
            new_uniq: descriptor.new_uniq.as_ref(),
            arity: descriptor.arity,
            fun_label: descriptor.fun_label,
            index: descriptor.index,
            old_index: descriptor.old_index,
            old_uniq: descriptor.old_uniq,
            kind: descriptor.kind(),
        })
    }

    fn scan_binary_vheap(
        &self,
        roots: &[ExecutionWord],
    ) -> Result<B5BinaryVHeapScan, B5RelocationRejection> {
        let source = LiveB5Source::open(self)?;
        scan_reachable_binary_leases(&source, roots)
    }

    // Semantic readers may reuse only a checked source of this exact immutable
    // owner. Raw pointers cannot enter the typed projection through this seam.
    fn descriptor_locus_for_projection(
        &self,
        one_based_slot: NonZeroU32,
        source: Option<&LiveB5Source<'_>>,
    ) -> Result<(ColdDescriptorSlot, DescriptorRecordKind, &ColdRecord), B5ProjectionRejection>
    {
        let core = self.live_header()?;
        if source.is_some_and(|source| !core::ptr::eq(source.core, core)) {
            return Err(B5ProjectionRejection::AllocationExtentMismatch);
        }
        self.validated_descriptor_locus(one_based_slot)
    }

    fn validated_descriptor_locus(
        &self,
        one_based_slot: NonZeroU32,
    ) -> Result<(ColdDescriptorSlot, DescriptorRecordKind, &ColdRecord), B5ProjectionRejection>
    {
        let core = self.live_header()?;
        core.validate_geometry()?;
        let index = usize::try_from(one_based_slot.get() - 1)
            .map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?;
        let record = core
            .cold
            .get(index)
            .ok_or(B5ProjectionRejection::SlotOutOfBounds)?;
        let kind = record.record.kind();
        let slot = ColdDescriptorSlot {
            generation: record.generation,
            age: record.age,
            placement: record.placement,
        };
        Ok((slot, kind, &record.record))
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    fn close(mut self) {
        self.retire(TerminalReason::Close);
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    fn terminalize_exhausted(mut self) {
        self.retire(TerminalReason::Exhaustion);
    }

    fn retire(&mut self, reason: TerminalReason) {
        let Some(mut core) = self.core.take() else {
            return;
        };
        let _incident = core.retire_records();
        drop(core);
        #[cfg(not(test))]
        let _ = reason;
        #[cfg(test)]
        update_test_lifecycle(|snapshot| match reason {
            TerminalReason::Close => snapshot.close_terminalizations += 1,
            TerminalReason::Drop => snapshot.drop_terminalizations += 1,
            TerminalReason::Exhaustion => snapshot.exhaustion_terminalizations += 1,
        });
    }

    pub(in crate::execution_word::region_set::storage) fn live_header(
        &self,
    ) -> Result<&RegionSetCore, B5ProjectionRejection> {
        self.core.as_deref().ok_or(B5ProjectionRejection::Closed)
    }

    #[cfg(test)]
    pub(in crate::execution_word::region_set::storage) fn live_core_mut(
        &mut self,
    ) -> Result<&mut RegionSetCore, B5ProjectionRejection> {
        self.core
            .as_deref_mut()
            .ok_or(B5ProjectionRejection::Closed)
    }

    fn owner_identity(
        &self,
    ) -> Result<(RegionOwnerGeneration, TermScopeEpoch), B5ProjectionRejection> {
        let marker = &self.live_header()?.marker;
        Ok((marker.generation(), marker.epoch()))
    }

    fn publication_marker(&self) -> Result<&PublicationTargetMarker, B5ProjectionRejection> {
        Ok(&self.live_header()?.marker)
    }

    #[cfg(test)]
    fn direct_execution_word_for_test(
        &self,
        space: DirectSpace,
        index: usize,
        kind: DirectKind,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let source = LiveB5Source::open(self)?;
        let location = RelocationWordLocation::Direct { space, index };
        let expected = match kind {
            DirectKind::Boxed => DirectStartShape::Boxed,
            DirectKind::Cons => DirectStartShape::Cons,
        };
        if source.start(space, index)? != expected {
            return Err(B5RelocationRejection::DirectShapeMismatch { location });
        }
        ExecutionWord::direct(source.core.direct(space).pointer(index)?, kind)
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })
    }

    #[cfg(test)]
    fn direct_address_word_for_test(
        &self,
        space: DirectSpace,
        index: usize,
        kind: DirectKind,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let core = self.live_header()?;
        ExecutionWord::direct(core.direct(space).pointer(index)?, kind).map_err(|error| {
            B5RelocationRejection::InvalidExecutionWord {
                location: RelocationWordLocation::Direct { space, index },
                error,
            }
        })
    }

    #[cfg(test)]
    fn overwrite_direct_execution_for_test(
        &mut self,
        space: DirectSpace,
        index: usize,
        word: ExecutionWord,
    ) -> Result<(), B5RelocationRejection> {
        let core = self.live_core_mut()?;
        let observed = core.direct(space).start(index)?.shape;
        if !matches!(
            observed,
            DirectStartShape::Cons | DirectStartShape::Interior
        ) {
            return Err(B5RelocationRejection::InvalidDirectStart {
                space,
                index,
                observed,
            });
        }
        core.direct_mut(space).words[index] = ObjectStorageWord::execution(word);
        Ok(())
    }

    #[cfg(test)]
    fn overwrite_descriptor_child_for_test(
        &mut self,
        one_based_slot: NonZeroU32,
        index: usize,
        word: ExecutionWord,
    ) -> Result<(), B5ProjectionRejection> {
        self.validated_descriptor_locus(one_based_slot)?;
        let record = &mut self.live_core_mut()?.cold[one_based_slot.get() as usize - 1].record;
        let children: &mut [ExecutionWord] = match record.kind() {
            DescriptorRecordKind::ResidentFun => &mut record.fun_mut().children.slots,
            DescriptorRecordKind::ResidentNativeRecord => {
                &mut record.native_record_mut().children.slots
            }
            DescriptorRecordKind::ResidentMatchContext if index == 0 => {
                record.match_context_mut().source = word;
                return Ok(());
            }
            _ => return Err(B5ProjectionRejection::IndexOutOfBounds),
        };
        *children
            .get_mut(index)
            .ok_or(B5ProjectionRejection::IndexOutOfBounds)? = word;
        Ok(())
    }

    #[cfg(test)]
    fn overwrite_direct_tail_for_test(
        &mut self,
        space: DirectSpace,
        index: usize,
        word: ObjectStorageWord,
    ) -> Result<(), B5RelocationRejection> {
        let core = self.live_core_mut()?;
        let len = match space {
            DirectSpace::Young => core.descriptor.young_len,
            DirectSpace::Old => core.descriptor.old_len,
        };
        if index < len || index >= core.direct(space).words.len() {
            return Err(B5ProjectionRejection::IndexOutOfBounds.into());
        }
        core.direct_mut(space).words[index] = word;
        Ok(())
    }

    #[cfg(test)]
    fn corrupt_cold_length_for_test(
        &mut self,
        index: usize,
    ) -> Result<usize, B5RelocationRejection> {
        let core = self.live_core_mut()?;
        core.validate_geometry()?;
        if index >= core.cold.len() {
            return Err(B5ProjectionRejection::SlotOutOfBounds.into());
        }
        let original = core.descriptor.cold_len;
        core.descriptor.cold_len = original
            .checked_sub(1)
            .ok_or(B5ProjectionRejection::SlotOutOfBounds)?;
        Ok(original)
    }

    #[cfg(test)]
    fn restore_cold_length_for_test(
        &mut self,
        index: usize,
        original: usize,
    ) -> Result<(), B5RelocationRejection> {
        let core = self.live_core_mut()?;
        if index >= core.cold.len() || original != core.cold.len() {
            return Err(B5ProjectionRejection::SlotOutOfBounds.into());
        }
        core.descriptor.cold_len = original;
        core.validate_geometry()?;
        Ok(())
    }
}

fn map_empty_build_rejection(rejection: B5BuildRejection) -> RegionSetOwnerBuildRejection {
    match rejection {
        B5BuildRejection::TermDomain(rejection) => {
            RegionSetOwnerBuildRejection::TermDomain(rejection)
        }
        B5BuildRejection::AllocationFailure => RegionSetOwnerBuildRejection::AllocationFailure,
        B5BuildRejection::DirectStartCount { .. }
        | B5BuildRejection::DirectWordLimitExceeded { .. }
        | B5BuildRejection::DirectLengthExceedsCapacity { .. }
        | B5BuildRejection::InvalidDirectStart { .. }
        | B5BuildRejection::ColdLengthExceedsCapacity { .. }
        | B5BuildRejection::ColdSlotLimitExceeded(_)
        | B5BuildRejection::ForeignInternalMagicRef { .. }
        | B5BuildRejection::MissingDescriptorInput
        | B5BuildRejection::InternalRefDescriptor
        | B5BuildRejection::InternalPidDescriptor
        | B5BuildRejection::InvalidAllocationLayout => {
            RegionSetOwnerBuildRejection::EmptyLayoutInvariant
        }
        #[cfg(test)]
        B5BuildRejection::Injected(_) => RegionSetOwnerBuildRejection::EmptyLayoutInvariant,
    }
}

#[cfg(test)]
fn map_draft_publish_build_rejection(rejection: B5RelocationRejection) -> B5BuildRejection {
    match rejection {
        B5RelocationRejection::Build(rejection) => rejection,
        B5RelocationRejection::TraversalAllocationFailure
        | B5RelocationRejection::RootAllocationFailure
        | B5RelocationRejection::DescriptorAllocationFailure { .. } => {
            B5BuildRejection::AllocationFailure
        }
        _ => B5BuildRejection::InvalidAllocationLayout,
    }
}

impl Drop for RegionSetOwner {
    fn drop(&mut self) {
        self.retire(TerminalReason::Drop);
    }
}

fn begin_stopped_replacement(
    lease: Option<&SchedulerTermLease>,
    source: &LiveB5Source<'_>,
    descriptor: Option<CanonicalDescriptor>,
    plan: B5LayoutPlan,
    faults: &RelocationFaultSelector,
    collection: Option<&B5CollectionPlan>,
    _imports: Option<(&[FragmentHeapCopySource], &[FragmentCopyPlan])>,
) -> Result<B5Draft, B5RelocationRejection> {
    faults.check(RelocationFaultPoint::BeforeAllocation)?;
    let marker = match lease {
        Some(lease) => source.marker().next_for_stopped_relocation(lease),
        #[cfg(test)]
        None => source.marker().next_for_stopped_relocation_for_test(),
        #[cfg(not(test))]
        None => unreachable!("production replacement retains one scheduler lease"),
    }
    .map_err(B5BuildRejection::TermDomain)?;
    #[cfg(test)]
    update_test_lifecycle(|snapshot| snapshot.allocation_attempts += 1);
    let mut draft = B5Draft::new(plan, marker, source.core.young.words.allocator().clone())?;
    draft.core_mut().young_cold_order_revision = source.core.young_cold_order_revision;
    draft.core_mut().old_direct_object_count = source.core.old_direct_object_count;
    draft.core_mut().layout_generation = if collection.is_some() {
        source
            .core
            .layout_generation
            .checked_add(1)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?
    } else {
        source.core.layout_generation
    };
    faults.check(RelocationFaultPoint::AfterHeader)?;
    if descriptor.is_some() {
        faults.check(RelocationFaultPoint::AfterDescriptor)?;
    }
    Ok(draft)
}

#[derive(Clone, Copy)]
enum TerminalReason {
    Close,
    Drop,
    Exhaustion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct DescriptorReference {
    one_based_slot: NonZeroU32,
    owner_generation: RegionOwnerGeneration,
    scope_epoch: TermScopeEpoch,
    generation: DescriptorSlotGeneration,
    kind: DescriptorRecordKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ValidatedBinaryLease {
    root_identity: usize,
    writable_active: bool,
    borrowed_immutable: bool,
    slot_index: usize,
    slot_generation: DescriptorSlotGeneration,
    retained_words: usize,
    policy_credited_words: usize,
    policy_charge_words: usize,
    generation: BinaryLeaseGeneration,
    age: HeapObjectAge,
}

enum ImplicitOldColdRoot {
    Word(ExecutionWord),
    BinaryLease(ValidatedBinaryLease),
    LiteralArea,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CollectionBinaryWindow {
    RetainedOld {
        slot: usize,
        generation: DescriptorSlotGeneration,
    },
    Projected(ValidatedBinaryWindow),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ValidatedBinaryWindow {
    bit_len: u64,
    bit_start: Option<u64>,
    active_writable_epoch: Option<u64>,
    lease: Option<ValidatedBinaryLease>,
}

enum ResidentDescriptorView<'owner> {
    BigInt(&'owner ResidentBigIntDescriptor),
    Ref(&'owner ResidentRefDescriptor),
    MagicRef(&'owner ResidentMagicRefDescriptor),
    Port(&'owner ResidentPortDescriptor),
    Resource(&'owner ResidentResourceDescriptor),
    Pid(&'owner ResidentPidDescriptor),
    BinaryLease(ResidentBinaryLeaseRef<'owner>),
    MatchContext(&'owner ResidentMatchContextDescriptor),
    NativeRecord(&'owner ResidentNativeRecordDescriptor),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LiveResidentSemanticObject {
    Direct {
        space: DirectSpace,
        start: usize,
    },
    Descriptor(DescriptorReference),
    LiteralArea {
        reference: ExternalReference,
        generation: DescriptorSlotGeneration,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LiveSemanticObject {
    Resident(LiveResidentSemanticObject),
}

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_ROOT_BANK_PAIR_SECOND_CHILD: Cell<bool> = const { Cell::new(false) };
    static ROOT_BANK_PAIR_SECOND_CHILD_FAULT_TRIGGERED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
struct RootBankPairSecondChildFaultGuard;

#[doc(hidden)]
/// One nonmoving owner loan for a yielding map semantic pair.
///
/// The loan keeps an immutable source projection.
/// It never retains semantic root slices or VM wire identity across calls.
pub struct RegionSetSemanticPairLoan<'owner> {
    owner: &'owner RegionSetOwner,
    open_source: Option<LiveB5Source<'owner>>,
    lexical_root_scan_identity: Option<RegionRootScanIdentity>,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl RegionSetSemanticPairLoan<'_> {
    /// Advance a comparison over this owner's inventoried resident seed roots.
    /// Literal-origin payloads remain under their original B5 ownership. This
    /// entry never admits a separately activated operand or module substitute.
    ///
    /// # Errors
    /// Returns the original comparison, root-admission or source refusal.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn advance_resident_with_root_bank(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        seed_roots: [ExecutionWord; 2],
        semantic_roots: &mut Vec<ExecutionWord>,
        purpose: PreparedLexicalSemanticPurpose,
        work_budget: usize,
        allow_root_reservation: impl FnMut(usize) -> bool,
    ) -> Result<
        PreparedMapUpdateCandidateSemanticRootBankStep,
        PreparedMapUpdateCandidateSemanticRootBankFailure,
    > {
        if !matches!(
            purpose,
            PreparedLexicalSemanticPurpose::ExactEquality
                | PreparedLexicalSemanticPurpose::EquivalentEquality
                | PreparedLexicalSemanticPurpose::ArithmeticOrder
                | PreparedLexicalSemanticPurpose::TotalOrder
        ) {
            return Err(
                PreparedMapUpdateCandidateSemanticRootBankFailure::Candidate(
                    PreparedMapUpdateCandidateSemanticFailure {
                        rejection: PreparedMapUpdateCandidateSemanticRejection::Semantic(
                            PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                        ),
                        work_charged: 0,
                    },
                ),
            );
        }
        self.advance_with_resident_root_bank(
            lease,
            update_generation,
            workspace,
            seed_roots,
            semantic_roots,
            PreparedLexicalSemanticAuthority::Resident(lease),
            purpose,
            PreparedLexicalSemanticOperandRef::Resident(seed_roots[0]),
            Some(0),
            None,
            PreparedLexicalSemanticOperandRef::Resident(seed_roots[1]),
            Some(1),
            None,
            work_budget,
            allow_root_reservation,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_with_resident_root_bank(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        seed_roots: [ExecutionWord; 2],
        semantic_roots: &mut Vec<ExecutionWord>,
        authority: PreparedLexicalSemanticAuthority<'_, '_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        left_resident_role: Option<usize>,
        left_activated_ordinal: Option<usize>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        right_resident_role: Option<usize>,
        right_activated_ordinal: Option<usize>,
        work_budget: usize,
        mut allow_root_reservation: impl FnMut(usize) -> bool,
    ) -> Result<
        PreparedMapUpdateCandidateSemanticRootBankStep,
        PreparedMapUpdateCandidateSemanticRootBankFailure,
    > {
        if matches!(authority, PreparedLexicalSemanticAuthority::Resident(_)) {
            self.owner
                .root_scan_identity(lease)
                .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        }
        if !lease.belongs_to_vm(&authority.vm()) {
            return Err(PreparedMapUpdateCandidateSemanticRootBankFailure::Plan(
                PreparedMapUpdateSemanticPlanRejection::TermDomain(
                    TermDomainClockRejection::DomainMismatch,
                ),
            ));
        }
        let identity = match self.lexical_root_scan_identity.as_ref() {
            Some(identity) => identity.clone(),
            None => {
                let identity = self
                    .owner
                    .lexical_root_scan_identity(&authority.vm())
                    .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
                self.lexical_root_scan_identity = Some(identity.clone());
                identity
            }
        };

        let step_receipt = |work_charged: usize| work_charged.max(1);
        let mut work = 0usize;
        loop {
            let remaining = work_budget.saturating_sub(work);
            if remaining == 0 {
                return Ok(PreparedMapUpdateCandidateSemanticRootBankStep {
                    progress: PreparedMapUpdateCandidateSemanticProgress::Pending {
                        work_charged: 0,
                    },
                    work,
                });
            }
            let progress = self
                .advance_with_root_admission(
                    lease,
                    update_generation,
                    workspace,
                    PreparedMapUpdateResidentRootSet::new(&seed_roots, semantic_roots),
                    authority,
                    purpose,
                    left,
                    left_resident_role,
                    left_activated_ordinal,
                    right,
                    right_resident_role,
                    right_activated_ordinal,
                    remaining,
                    true,
                )
                .map_err(PreparedMapUpdateCandidateSemanticRootBankFailure::Candidate)?;
            if let Some(prefix) = workspace.routed_lookup_retained_root_prefix() {
                let retained = prefix
                    .checked_sub(seed_roots.len())
                    .filter(|retained| *retained <= semantic_roots.len())
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)?;
                semantic_roots.truncate(retained);
            }
            match progress {
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                } => {
                    let receipt = step_receipt(work_charged);
                    let source_role = need.source_role();
                    if !workspace.expects_resident_semantic_root(&need) {
                        return Err(
                            PreparedMapUpdateCandidateSemanticRootBankFailure::RootAdmission(
                                PreparedMapUpdateSemanticPlanRejection::Candidate,
                            ),
                        );
                    }
                    let source =
                        resident_semantic_root_word(&seed_roots, semantic_roots, source_role)
                            .map_err(
                                PreparedMapUpdateCandidateSemanticRootBankFailure::RootAdmission,
                            )?;
                    if !allow_root_reservation(1) || semantic_roots.try_reserve(1).is_err() {
                        return Err(PreparedMapUpdateSemanticPlanRejection::Allocation.into());
                    }
                    let ordinal = semantic_roots.len();
                    semantic_roots.push(ExecutionWord::nil());
                    let resolved = self
                        .fulfill_lexical_root_bank_child(
                            &identity,
                            source,
                            update_generation,
                            source_role,
                            &need,
                            &mut semantic_roots[ordinal],
                        )
                        .map_err(
                            PreparedMapUpdateCandidateSemanticRootBankFailure::RootFulfillment,
                        );
                    if let Err(rejection) = resolved {
                        semantic_roots[ordinal] = ExecutionWord::nil();
                        semantic_roots.truncate(ordinal);
                        if rejection
                            == PreparedMapUpdateCandidateSemanticRootBankFailure::RootFulfillment(
                                PreparedMapUpdateSemanticPlanRejection::Allocation,
                            )
                        {
                            return Ok(PreparedMapUpdateCandidateSemanticRootBankStep {
                                progress: PreparedMapUpdateCandidateSemanticProgress::Pending {
                                    work_charged,
                                },
                                work: work.saturating_add(receipt),
                            });
                        }
                        return Err(rejection);
                    }
                    if workspace
                        .bind_resident_semantic_root(
                            &need,
                            ordinal
                                .checked_add(seed_roots.len())
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?,
                        )
                        .is_err()
                    {
                        semantic_roots[ordinal] = ExecutionWord::nil();
                        semantic_roots.truncate(ordinal);
                        return Err(PreparedMapUpdateSemanticPlanRejection::Candidate.into());
                    }
                    work = work.saturating_add(receipt);
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                    work_charged,
                    needs,
                } => {
                    if !workspace.expects_resident_semantic_root_pair(&needs) {
                        return Err(
                            PreparedMapUpdateCandidateSemanticRootBankFailure::RootAdmission(
                                PreparedMapUpdateSemanticPlanRejection::Candidate,
                            ),
                        );
                    }
                    let source_roles = [needs[0].source_role(), needs[1].source_role()];
                    let sources = [
                        resident_semantic_root_word(&seed_roots, semantic_roots, source_roles[0])
                            .map_err(
                            PreparedMapUpdateCandidateSemanticRootBankFailure::RootAdmission,
                        )?,
                        resident_semantic_root_word(&seed_roots, semantic_roots, source_roles[1])
                            .map_err(
                            PreparedMapUpdateCandidateSemanticRootBankFailure::RootAdmission,
                        )?,
                    ];
                    let receipt = step_receipt(work_charged);
                    if !allow_root_reservation(2) || semantic_roots.try_reserve(2).is_err() {
                        let first = workspace
                            .downgrade_resident_semantic_root_pair_to_single(&needs)
                            .map_err(|_| {
                                PreparedMapUpdateCandidateSemanticRootBankFailure::RootAdmission(
                                    PreparedMapUpdateSemanticPlanRejection::Candidate,
                                )
                            })?;
                        let source_role = first.source_role();
                        let source =
                            resident_semantic_root_word(&seed_roots, semantic_roots, source_role)
                                .map_err(
                                PreparedMapUpdateCandidateSemanticRootBankFailure::RootAdmission,
                            )?;
                        if !allow_root_reservation(1) || semantic_roots.try_reserve(1).is_err() {
                            return Err(PreparedMapUpdateSemanticPlanRejection::Allocation.into());
                        }
                        let ordinal = semantic_roots.len();
                        semantic_roots.push(ExecutionWord::nil());
                        let resolved = self
                            .fulfill_lexical_root_bank_child(
                                &identity,
                                source,
                                update_generation,
                                source_role,
                                &first,
                                &mut semantic_roots[ordinal],
                            )
                            .map_err(
                                PreparedMapUpdateCandidateSemanticRootBankFailure::RootFulfillment,
                            );
                        if let Err(rejection) = resolved {
                            semantic_roots[ordinal] = ExecutionWord::nil();
                            semantic_roots.truncate(ordinal);
                            if rejection
                                == PreparedMapUpdateCandidateSemanticRootBankFailure::RootFulfillment(
                                    PreparedMapUpdateSemanticPlanRejection::Allocation,
                                )
                            {
                                return Ok(PreparedMapUpdateCandidateSemanticRootBankStep {
                                    progress: PreparedMapUpdateCandidateSemanticProgress::Pending {
                                        work_charged,
                                    },
                                    work: work.saturating_add(receipt),
                                });
                            }
                            return Err(rejection);
                        }
                        if workspace
                            .bind_resident_semantic_root(
                                &first,
                                ordinal
                                    .checked_add(seed_roots.len())
                                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?,
                            )
                            .is_err()
                        {
                            semantic_roots[ordinal] = ExecutionWord::nil();
                            semantic_roots.truncate(ordinal);
                            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate.into());
                        }
                        work = work.saturating_add(receipt);
                    } else {
                        let first_ordinal = semantic_roots.len();
                        let second_ordinal = first_ordinal
                            .checked_add(1)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        semantic_roots.push(ExecutionWord::nil());
                        semantic_roots.push(ExecutionWord::nil());
                        let first = self
                            .fulfill_lexical_root_bank_child(
                                &identity,
                                sources[0],
                                update_generation,
                                source_roles[0],
                                &needs[0],
                                &mut semantic_roots[first_ordinal],
                            )
                            .map_err(
                                PreparedMapUpdateCandidateSemanticRootBankFailure::RootFulfillment,
                            );
                        let (attempts, failure) = match first {
                            Err(rejection) => (1usize, Some(rejection)),
                            Ok(()) => {
                                let second = {
                                    #[cfg(test)]
                                    {
                                        if take_root_bank_pair_second_child_fault() {
                                            Err(PreparedMapUpdateSemanticPlanRejection::Allocation)
                                        } else {
                                            self.fulfill_lexical_root_bank_child(
                                                &identity,
                                                sources[1],
                                                update_generation,
                                                source_roles[1],
                                                &needs[1],
                                                &mut semantic_roots[second_ordinal],
                                            )
                                        }
                                    }
                                    #[cfg(not(test))]
                                    {
                                        self.fulfill_lexical_root_bank_child(
                                            &identity,
                                            sources[1],
                                            update_generation,
                                            source_roles[1],
                                            &needs[1],
                                            &mut semantic_roots[second_ordinal],
                                        )
                                    }
                                }
                                .map_err(
                                PreparedMapUpdateCandidateSemanticRootBankFailure::RootFulfillment,
                                );
                                match second {
                                    Ok(()) => (2, None),
                                    Err(rejection) => (2, Some(rejection)),
                                }
                            }
                        };
                        if let Some(rejection) = failure {
                            semantic_roots[first_ordinal..=second_ordinal]
                                .fill(ExecutionWord::nil());
                            semantic_roots.truncate(first_ordinal);
                            if rejection
                                == PreparedMapUpdateCandidateSemanticRootBankFailure::RootFulfillment(
                                    PreparedMapUpdateSemanticPlanRejection::Allocation,
                                )
                            {
                                return Ok(PreparedMapUpdateCandidateSemanticRootBankStep {
                                    progress: PreparedMapUpdateCandidateSemanticProgress::Pending {
                                        work_charged,
                                    },
                                    work: work
                                        .saturating_add(receipt)
                                        .saturating_add(attempts.saturating_sub(1)),
                                });
                            }
                            return Err(rejection);
                        }
                        let roles = [
                            first_ordinal
                                .checked_add(seed_roots.len())
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?,
                            second_ordinal
                                .checked_add(seed_roots.len())
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?,
                        ];
                        if workspace
                            .bind_resident_semantic_root_pair(&needs, roles)
                            .is_err()
                        {
                            semantic_roots[first_ordinal..=second_ordinal]
                                .fill(ExecutionWord::nil());
                            semantic_roots.truncate(first_ordinal);
                            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate.into());
                        }
                        work = work.saturating_add(receipt).saturating_add(1);
                    }
                }
                other => {
                    let receipt = semantic_progress_receipt(&other);
                    return Ok(PreparedMapUpdateCandidateSemanticRootBankStep {
                        progress: other,
                        work: work.saturating_add(receipt),
                    });
                }
            }
            if work >= work_budget {
                return Ok(PreparedMapUpdateCandidateSemanticRootBankStep {
                    progress: PreparedMapUpdateCandidateSemanticProgress::Pending {
                        work_charged: work,
                    },
                    work,
                });
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static ROOTED_SEMANTIC_PARENT_PROJECTION_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ROOTED_SEMANTIC_PARENT_PROJECTION_MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One operation-scoped semantic source over a single live resident root.
///
/// The source retains no execution word beyond the lexical owner borrow and
/// projects typed resident and literal values on demand.
#[derive(Clone, Copy)]
struct CachedDirectFlatMapOrder {
    space: DirectSpace,
    start: usize,
    pair_count: u8,
    keys: LiveResidentSemanticObject,
    keys_direct: Option<(DirectSpace, usize)>,
    physical_by_canonical: [u8; 32],
}

struct LiveRegionSemanticSource<'owner> {
    owner: &'owner RegionSetOwner,
    source: LiveRegionSemanticStorage<'owner>,
    root: ExecutionWord,
    // This VM's wire identity, read the first time an identity-bearing value
    // needs it. Class, shape and element reads never do (the identity is a
    // dynamic observation, not part of the heap).
    wire_identity: std::cell::OnceCell<Result<(Atom, u32), ()>>,
    flat_map_cache: std::cell::Cell<Option<CachedDirectFlatMapOrder>>,
}

enum LiveRegionSemanticStorage<'owner> {
    Owned(LiveB5Source<'owner>),
    Borrowed(&'owner LiveB5Source<'owner>),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SocketMessageObject<'source> {
    Live(LiveSemanticObject),
    Persistent(SocketPersistentObject<'source>),
}

/// A lexical, borrow-only graph join for complete resident and persistent
/// reads, including socket message grammar and exact hashing. Unlike the
/// yielding semantic workspace, it never constructs a forest or root set.
struct SocketMessageSource<'source> {
    live: LiveRegionSemanticSource<'source>,
}

struct RootedLiveRegionSemanticSource<'source> {
    source: LiveRegionSemanticSource<'source>,
    roots: PreparedMapUpdateResidentRootSet<'source>,
    root_role: usize,
    identities: &'source HashMap<LiveSemanticObject, usize>,
    map_schedules: &'source [PreparedMapUpdateResidentMapSchedule],
    map_schedule_indices: &'source HashMap<usize, usize>,
}

enum PreparedLexicalSemanticSource<'source> {
    Resident(LiveRegionSemanticSource<'source>),
    RootedResident(RootedLiveRegionSemanticSource<'source>),
    Activated(&'source ActivatedModuleLiteralTermRef<'source>),
}

enum PreparedLexicalScalarPairStep {
    Pending { next_offset: u64 },
    Equality(bool),
    Ordering(Ordering),
}

enum PreparedLexicalHeaderPairStep {
    Pending { field: usize, next_offset: u64 },
    Equality(bool),
    Ordering(Ordering),
}

enum PreparedLexicalNamePairStep {
    Pending { next_offset: u64 },
    Done(bool),
}

enum PreparedLexicalNameOrderStep {
    Pending { next_offset: u64 },
    Done(Ordering),
}

fn validate_growth_capacity(
    section: RelocationSection,
    current: usize,
    requested: usize,
) -> Result<(), B5RelocationRejection> {
    if requested < current {
        return Err(B5RelocationRejection::CapacityShrink {
            section,
            current,
            requested,
        });
    }
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "the stopped-copy initializer keeps each source, destination, fault, work, and tail authority explicit"
)]
fn initialize_relocated_direct_space(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    destination_capacity: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
    tail: DirectRelocationTail,
) -> Result<(), B5RelocationRejection> {
    let (live_len, source_capacity) = match space {
        DirectSpace::Young => (
            source.descriptor.young_len,
            source.descriptor.young_capacity,
        ),
        DirectSpace::Old => (source.descriptor.old_len, source.descriptor.old_capacity),
    };

    let mut index = 0_usize;
    while index < live_len {
        let start = source.start(space, index)?;
        if let Some(end) =
            collection::relocate_direct_map_allocation(draft, source, space, index, faults, work)?
        {
            index = end;
            continue;
        }
        match start {
            DirectStartShape::Boxed => {
                let stored = source.word(space, index)?;
                let header = match stored.decode_control() {
                    Ok(ObjectStorageControl::Header(header)) => header,
                    Err(error) => {
                        return Err(B5RelocationRejection::InvalidObjectStorage {
                            space,
                            index,
                            error,
                        });
                    }
                    Ok(_) => {
                        return Err(B5RelocationRejection::InvalidDirectStart {
                            space,
                            index,
                            observed: start,
                        });
                    }
                };
                let family = object_family(header.kind());
                let binary_window = match b5_family_admission(family) {
                    B5FamilyAdmission::DirectFloat => {
                        source.direct_float_bits(space, index, header)?;
                        None
                    }
                    B5FamilyAdmission::DirectRef => {
                        source.direct_ref_payload(space, index, header)?;
                        None
                    }
                    B5FamilyAdmission::DirectTuple | B5FamilyAdmission::DirectFlatMap => None,
                    B5FamilyAdmission::DirectHamt => {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                    B5FamilyAdmission::DirectBinaryWindow => {
                        Some(source.validate_binary_window(space, index, header)?)
                    }
                    B5FamilyAdmission::ResidentDescriptor(descriptor) => {
                        return Err(B5RelocationRejection::DirectFamilyRequiresDescriptor {
                            space,
                            index,
                            family,
                            descriptor,
                        });
                    }
                    B5FamilyAdmission::Immediate | B5FamilyAdmission::DirectCons => {
                        unreachable!("a header kind cannot classify as an immediate or cons")
                    }
                };
                let end = usize::try_from(
                    header
                        .checked_end_word(index as u64, live_len as u64)
                        .map_err(|_| B5RelocationRejection::DirectObjectOutsideLiveExtent {
                            space,
                            index,
                        })?,
                )
                .map_err(|_| {
                    B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index }
                })?;
                if !faults.has_any_fault() {
                    let src_direct = source.core.direct(space);
                    src_direct.validate_interior_range(space, index + 1, end)?;
                    let payload_len = end - (index + 1);
                    if binary_window.is_some()
                        || matches!(family, TermFamily::Float | TermFamily::Ref)
                    {
                        let dst_words = &mut draft.core_mut().direct_mut(space).words[index..end];
                        dst_words.copy_from_slice(&src_direct.words[index..end]);
                    } else {
                        draft.core_mut().direct_mut(space).words[index] = stored;
                        let exec_start = if family == TermFamily::FlatMap {
                            draft.core_mut().direct_mut(space).words[index + 1] =
                                src_direct.words[index + 1];
                            index + 2
                        } else {
                            index + 1
                        };
                        for field_index in exec_start..end {
                            let location = RelocationWordLocation::Direct {
                                space,
                                index: field_index,
                            };
                            let execution = src_direct.words[field_index]
                                .decode_execution()
                                .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                                    location,
                                    error,
                                })?;
                            let rewritten = source.rewrite_execution_word(
                                execution,
                                location,
                                draft.core(),
                                work,
                            )?;
                            draft.core_mut().direct_mut(space).words[field_index] =
                                ObjectStorageWord::execution(rewritten);
                        }
                    }
                    work.interior_words_rewritten = work
                        .interior_words_rewritten
                        .checked_add(payload_len)
                        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                } else {
                    write_relocated_direct_word(draft, space, index, stored, faults)?;
                    for field_index in index + 1..end {
                        if source.start(space, field_index)? != DirectStartShape::Interior {
                            return Err(B5RelocationRejection::InvalidDirectStart {
                                space,
                                index: field_index,
                                observed: source.start(space, field_index)?,
                            });
                        }
                        if binary_window.is_some()
                            || matches!(family, TermFamily::Float | TermFamily::Ref)
                            || (family == TermFamily::FlatMap && field_index == index + 1)
                        {
                            write_relocated_direct_word(
                                draft,
                                space,
                                field_index,
                                source.word(space, field_index)?,
                                faults,
                            )?;
                        } else {
                            let location = RelocationWordLocation::Direct {
                                space,
                                index: field_index,
                            };
                            let execution = source
                                .word(space, field_index)?
                                .decode_execution()
                                .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                                    location,
                                    error,
                                })?;
                            let rewritten = source.rewrite_execution_word(
                                execution,
                                location,
                                draft.core(),
                                work,
                            )?;
                            write_relocated_direct_word(
                                draft,
                                space,
                                field_index,
                                ObjectStorageWord::execution(rewritten),
                                faults,
                            )?;
                        }
                        work.interior_words_rewritten = work
                            .interior_words_rewritten
                            .checked_add(1)
                            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                    }
                }
                if binary_window.and_then(|window| window.lease).is_some() {
                    work.cold_references_validated = work
                        .cold_references_validated
                        .checked_add(1)
                        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                }
                index = end;
            }
            DirectStartShape::Cons => {
                let end = index
                    .checked_add(2)
                    .filter(|end| *end <= live_len)
                    .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
                if !faults.has_any_fault() {
                    let src_direct = source.core.direct(space);
                    let observed_tail = source.start(space, index + 1)?;
                    if observed_tail != DirectStartShape::Interior {
                        return Err(B5RelocationRejection::InvalidDirectStart {
                            space,
                            index: index + 1,
                            observed: observed_tail,
                        });
                    }
                    for field_index in index..end {
                        let location = RelocationWordLocation::Direct {
                            space,
                            index: field_index,
                        };
                        let execution =
                            src_direct.words[field_index]
                                .decode_execution()
                                .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                                    location,
                                    error,
                                })?;
                        let rewritten = source.rewrite_execution_word(
                            execution,
                            location,
                            draft.core(),
                            work,
                        )?;
                        draft.core_mut().direct_mut(space).words[field_index] =
                            ObjectStorageWord::execution(rewritten);
                    }
                    work.interior_words_rewritten = work
                        .interior_words_rewritten
                        .checked_add(2)
                        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                } else {
                    for field_index in index..end {
                        let expected_start = if field_index == index {
                            DirectStartShape::Cons
                        } else {
                            DirectStartShape::Interior
                        };
                        let observed = source.start(space, field_index)?;
                        if observed != expected_start {
                            return Err(B5RelocationRejection::InvalidDirectStart {
                                space,
                                index: field_index,
                                observed,
                            });
                        }
                        let location = RelocationWordLocation::Direct {
                            space,
                            index: field_index,
                        };
                        let execution = source
                            .word(space, field_index)?
                            .decode_execution()
                            .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                                location,
                                error,
                            })?;
                        let rewritten = source.rewrite_execution_word(
                            execution,
                            location,
                            draft.core(),
                            work,
                        )?;
                        write_relocated_direct_word(
                            draft,
                            space,
                            field_index,
                            ObjectStorageWord::execution(rewritten),
                            faults,
                        )?;
                        work.interior_words_rewritten = work
                            .interior_words_rewritten
                            .checked_add(1)
                            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                    }
                }
                index = end;
            }
            DirectStartShape::Vacant | DirectStartShape::Interior => {
                return Err(B5RelocationRejection::InvalidDirectStart {
                    space,
                    index,
                    observed: start,
                });
            }
        }
    }

    if matches!(tail, DirectRelocationTail::AppendAtLiveEnd) {
        return Ok(());
    }
    // Fresh drafts already contain canonical vacant words and start bytes.
    // Preserve the detailed per-index rejection below for malformed tails and
    // the original write checkpoints whenever a fault is armed.
    let source_buffer = source.core.direct(space);
    let first_full_byte = live_len.div_ceil(STARTS_PER_BYTE);
    let tail_starts_clear = (live_len % STARTS_PER_BYTE == 0
        || source_buffer.starts[live_len / STARTS_PER_BYTE] >> START_BITS == 0)
        && source_buffer.starts[first_full_byte..]
            .iter()
            .all(|byte| *byte == 0);
    if !faults.has_any_fault()
        && destination_capacity >= source_capacity
        && tail_starts_clear
        && source_buffer.words[live_len..source_capacity]
            .iter()
            .all(|word| *word == ObjectStorageWord::uninitialized())
    {
        let destination = draft.core_mut().direct_mut(space);
        let live_bytes = live_len.div_ceil(STARTS_PER_BYTE);
        destination.starts[..live_bytes].copy_from_slice(&source_buffer.starts[..live_bytes]);
        return Ok(());
    }
    for tail_index in live_len..source_capacity {
        let observed = source.start(space, tail_index)?;
        if observed != DirectStartShape::Vacant {
            return Err(B5RelocationRejection::InvalidDirectStart {
                space,
                index: tail_index,
                observed,
            });
        }
        if !matches!(
            source.word(space, tail_index)?.decode_control(),
            Ok(ObjectStorageControl::Uninitialized)
        ) {
            return Err(B5RelocationRejection::NoncanonicalDirectTail {
                space,
                index: tail_index,
            });
        }
        write_relocated_direct_word(
            draft,
            space,
            tail_index,
            ObjectStorageWord::uninitialized(),
            faults,
        )?;
    }
    for tail_index in source_capacity..destination_capacity {
        write_relocated_direct_word(
            draft,
            space,
            tail_index,
            ObjectStorageWord::uninitialized(),
            faults,
        )?;
    }

    initialize_relocated_start_bytes(draft, source, space, destination_capacity, faults)
}

#[allow(
    clippy::too_many_arguments,
    reason = "collection keeps source, destination, marks, faults, and work explicit"
)]
fn initialize_collected_direct_space(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    direct: &DirectCollectionPlan,
    collection: &B5CollectionPlan,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    let space = direct.source_space;
    let mut destination_index = direct.destination_offset;
    for &(source_index, end) in &direct.live_spans {
        let mapped = direct.destination_by_source_start[source_index - direct.source_start];
        if mapped != destination_index {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        if let Some(view) = DirectMapAllocationView::at(source, space, source_index)? {
            let map_end = view.end();
            if map_end != end {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            collection::rewrite_collected_direct_map_allocation(
                draft,
                source,
                &view,
                direct.destination_space,
                destination_index,
                collection,
                faults,
                work,
            )?;
            destination_index = destination_index
                .checked_add(map_end - source_index)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            continue;
        }
        match source.start(space, source_index)? {
            DirectStartShape::Cons => {
                for field_index in source_index..end {
                    let location = RelocationWordLocation::Direct {
                        space,
                        index: field_index,
                    };
                    let child = source
                        .word(space, field_index)?
                        .decode_execution()
                        .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                            location,
                            error,
                        })?;
                    let rewritten = source.rewrite_collected_execution_word(
                        child,
                        location,
                        draft.core(),
                        collection,
                        work,
                    )?;
                    write_relocated_direct_word(
                        draft,
                        direct.destination_space,
                        destination_index,
                        ObjectStorageWord::execution(rewritten),
                        faults,
                    )?;
                    destination_index += 1;
                    work.interior_words_rewritten = work
                        .interior_words_rewritten
                        .checked_add(1)
                        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                }
            }
            DirectStartShape::Boxed => {
                let stored = source.word(space, source_index)?;
                let header = match stored.decode_control() {
                    Ok(ObjectStorageControl::Header(header)) => header,
                    Err(error) => {
                        return Err(B5RelocationRejection::InvalidObjectStorage {
                            space,
                            index: source_index,
                            error,
                        });
                    }
                    Ok(_) => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
                };
                let family = object_family(header.kind());
                let binary = match b5_family_admission(family) {
                    B5FamilyAdmission::DirectFloat => {
                        source.direct_float_bits(space, source_index, header)?;
                        None
                    }
                    B5FamilyAdmission::DirectRef => {
                        source.direct_ref_payload(space, source_index, header)?;
                        None
                    }
                    B5FamilyAdmission::DirectTuple | B5FamilyAdmission::DirectFlatMap => None,
                    B5FamilyAdmission::DirectHamt => {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                    B5FamilyAdmission::DirectBinaryWindow => {
                        Some(source.validate_collection_binary_window(
                            space,
                            source_index,
                            header,
                            collection.preserve_old,
                        )?)
                    }
                    B5FamilyAdmission::ResidentDescriptor(descriptor) => {
                        return Err(B5RelocationRejection::DirectFamilyRequiresDescriptor {
                            space,
                            index: source_index,
                            family,
                            descriptor,
                        });
                    }
                    B5FamilyAdmission::Immediate | B5FamilyAdmission::DirectCons => {
                        unreachable!("a boxed object is neither immediate nor cons")
                    }
                };
                write_relocated_direct_word(
                    draft,
                    direct.destination_space,
                    destination_index,
                    stored,
                    faults,
                )?;
                destination_index += 1;
                for field_index in source_index + 1..end {
                    let destination_word = if let Some(window) = binary {
                        match window {
                            CollectionBinaryWindow::RetainedOld { .. } => {
                                source.word(space, field_index)?
                            }
                            CollectionBinaryWindow::Projected(window) => {
                                collected_binary_window_word(
                                    source,
                                    space,
                                    source_index,
                                    field_index,
                                    window,
                                    collection,
                                )?
                            }
                        }
                    } else if matches!(family, TermFamily::Float | TermFamily::Ref)
                        || (family == TermFamily::FlatMap && field_index == source_index + 1)
                    {
                        source.word(space, field_index)?
                    } else {
                        let location = RelocationWordLocation::Direct {
                            space,
                            index: field_index,
                        };
                        let child = source
                            .word(space, field_index)?
                            .decode_execution()
                            .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                                location,
                                error,
                            })?;
                        ObjectStorageWord::execution(source.rewrite_collected_execution_word(
                            child,
                            location,
                            draft.core(),
                            collection,
                            work,
                        )?)
                    };
                    write_relocated_direct_word(
                        draft,
                        direct.destination_space,
                        destination_index,
                        destination_word,
                        faults,
                    )?;
                    destination_index += 1;
                    work.interior_words_rewritten = work
                        .interior_words_rewritten
                        .checked_add(1)
                        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                }
                if binary.is_some_and(|window| match window {
                    CollectionBinaryWindow::RetainedOld { .. } => true,
                    CollectionBinaryWindow::Projected(window) => window.lease.is_some(),
                }) {
                    work.cold_references_validated = work
                        .cold_references_validated
                        .checked_add(1)
                        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                }
            }
            DirectStartShape::Vacant | DirectStartShape::Interior => {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
        }
    }
    if destination_index
        != direct
            .destination_offset
            .checked_add(direct.live_words)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?
    {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    Ok(())
}

fn collected_binary_window_word(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    object_index: usize,
    field_index: usize,
    window: ValidatedBinaryWindow,
    collection: &B5CollectionPlan,
) -> Result<ObjectStorageWord, B5RelocationRejection> {
    let Some(lease) = window.lease else {
        return source.word(space, field_index);
    };
    let reference_offset = if window.active_writable_epoch.is_some() {
        5
    } else {
        4
    };
    let generation_offset = reference_offset + 1;
    if field_index == object_index + reference_offset {
        let destination_slot = collection.cold_destination(source, lease.slot_index)?;
        let one_based = u32::try_from(
            destination_slot
                .checked_add(1)
                .ok_or(B5ProjectionRejection::SlotOutOfBounds)?,
        )
        .map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?;
        return ExecutionWord::external(ExternalKind::Boxed, one_based, 0)
            .map(ObjectStorageWord::execution)
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                location: RelocationWordLocation::Direct {
                    space,
                    index: field_index,
                },
                error,
            });
    }
    if field_index == object_index + generation_offset {
        let generation = collection.cold_generation(source, lease.slot_index)?;
        return Ok(ObjectStorageWord::from_raw(generation.get()));
    }
    source.word(space, field_index)
}

fn initialize_collected_direct_tails_and_starts(
    draft: &mut B5Draft,
    descriptor: CanonicalDescriptor,
    collection: &B5CollectionPlan,
    faults: &RelocationFaultSelector,
) -> Result<(), B5RelocationRejection> {
    let faulted = faults.has_any_fault();
    for space in [DirectSpace::Young, DirectSpace::Old] {
        let (live_len, capacity) = match space {
            DirectSpace::Young => (descriptor.young_len, descriptor.young_capacity),
            DirectSpace::Old => (descriptor.old_len, descriptor.old_capacity),
        };
        let bytes = if faulted {
            draft.core().direct(space).starts.len()
        } else {
            live_len.div_ceil(STARTS_PER_BYTE)
        };
        if faulted {
            for index in live_len..capacity {
                write_relocated_direct_word(
                    draft,
                    space,
                    index,
                    ObjectStorageWord::uninitialized(),
                    faults,
                )?;
            }
        }
        for byte_index in 0..bytes {
            let packed = pack_start_byte(byte_index, |index| {
                Ok::<_, B5RelocationRejection>(
                    (index < capacity).then(|| collection.destination_start(space, index)),
                )
            })?;
            write_relocated_start_byte(draft, space, byte_index, packed)?;
            faults.check(match space {
                DirectSpace::Young => RelocationFaultPoint::AfterYoungStartByte(byte_index + 1),
                DirectSpace::Old => RelocationFaultPoint::AfterOldStartByte(byte_index + 1),
            })?;
        }
    }
    Ok(())
}

fn write_relocated_direct_word(
    draft: &mut B5Draft,
    space: DirectSpace,
    index: usize,
    word: ObjectStorageWord,
    faults: &RelocationFaultSelector,
) -> Result<(), B5RelocationRejection> {
    let slot = draft
        .core_mut()
        .direct_mut(space)
        .words
        .get_mut(index)
        .ok_or(B5ProjectionRejection::IndexOutOfBounds)?;
    *slot = word;
    faults.check(match space {
        DirectSpace::Young => RelocationFaultPoint::AfterYoungWord(index + 1),
        DirectSpace::Old => RelocationFaultPoint::AfterOldWord(index + 1),
    })
}

fn initialize_relocated_start_bytes(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    capacity: usize,
    faults: &RelocationFaultSelector,
) -> Result<(), B5RelocationRejection> {
    let bytes = draft.core().direct(space).starts.len();
    let live_len = match space {
        DirectSpace::Young => source.descriptor.young_len,
        DirectSpace::Old => source.descriptor.old_len,
    };
    for byte_index in 0..bytes {
        let packed = pack_start_byte(byte_index, |index| {
            let shape = if index < live_len {
                source.start_metadata(space, index)?
            } else {
                DirectStartMetadata::heap(DirectStartShape::Vacant)
            };
            Ok::<_, B5RelocationRejection>((index < capacity).then_some(shape))
        })?;
        write_relocated_start_byte(draft, space, byte_index, packed)?;
        faults.check(match space {
            DirectSpace::Young => RelocationFaultPoint::AfterYoungStartByte(byte_index + 1),
            DirectSpace::Old => RelocationFaultPoint::AfterOldStartByte(byte_index + 1),
        })?;
    }
    Ok(())
}

fn write_relocated_start_byte(
    draft: &mut B5Draft,
    space: DirectSpace,
    byte_index: usize,
    packed: u8,
) -> Result<(), B5RelocationRejection> {
    let slot = draft
        .core_mut()
        .direct_mut(space)
        .starts
        .get_mut(byte_index)
        .ok_or(B5ProjectionRejection::IndexOutOfBounds)?;
    *slot = packed;
    Ok(())
}

fn rewrite_stopped_roots(
    roots: &[ExecutionWord],
    source: &LiveB5Source<'_>,
    destination_base: &RegionSetCore,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<Box<[ExecutionWord]>, B5RelocationRejection> {
    rewrite_roots(roots, source, destination_base, None, faults, work)
}

#[allow(
    clippy::too_many_arguments,
    reason = "root rewriting keeps every relocation authority explicit"
)]
fn rewrite_roots(
    roots: &[ExecutionWord],
    source: &LiveB5Source<'_>,
    destination_base: &RegionSetCore,
    collection: Option<&B5CollectionPlan>,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<Box<[ExecutionWord]>, B5RelocationRejection> {
    faults.check(RelocationFaultPoint::BeforeRootAllocation)?;
    let mut rewritten = Vec::new();
    rewritten
        .try_reserve_exact(roots.len())
        .map_err(|_| B5RelocationRejection::RootAllocationFailure)?;
    if !has_exact_capacity(&rewritten, roots.len()) {
        return Err(B5RelocationRejection::RootAllocationFailure);
    }
    rewrite_root_words(
        roots,
        source,
        destination_base,
        collection,
        faults,
        work,
        &mut rewritten,
    )?;
    finish_exact_box(rewritten, roots.len())
        .map_err(|_| B5RelocationRejection::RootAllocationFailure)
}

#[allow(
    clippy::too_many_arguments,
    reason = "one root writer preserves original source, destination, fault and work authorities"
)]
fn rewrite_root_words(
    roots: &[ExecutionWord],
    source: &LiveB5Source<'_>,
    destination_base: &RegionSetCore,
    collection: Option<&B5CollectionPlan>,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
    rewritten: &mut Vec<ExecutionWord>,
) -> Result<(), B5RelocationRejection> {
    for (index, word) in roots.iter().copied().enumerate() {
        let location = RelocationWordLocation::Root(index);
        rewritten.push(match collection {
            None => source.rewrite_execution_word(word, location, destination_base, work)?,
            Some(collection) => source.rewrite_collected_execution_word(
                word,
                location,
                destination_base,
                collection,
                work,
            )?,
        });
        work.roots_rewritten = work
            .roots_rewritten
            .checked_add(1)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        faults.check(RelocationFaultPoint::AfterRootRewrite(index + 1))?;
    }
    Ok(())
}

fn initialize_relocated_descriptors(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    collection: Option<&B5CollectionPlan>,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    for source_index in 0..source.descriptor.cold_len {
        let destination_index = match collection {
            Some(collection) => {
                let mapped = collection.cold.destination_by_source_slot[source_index];
                if mapped == COLLECTION_UNMAPPED {
                    continue;
                }
                mapped
            }
            None => source_index,
        };
        let one_based_slot = NonZeroU32::new(
            u32::try_from(source_index + 1).map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?,
        )
        .expect("a one-based descriptor slot is nonzero");
        faults.check(RelocationFaultPoint::BeforeDescriptorAllocation(
            destination_index + 1,
        ))?;
        let (source_slot, source_plan, source_record) = source.record_pointer(source_index)?;
        let destination_generation = collection.map_or(source_slot.generation, |collection| {
            collection.cold.destination_generations[destination_index]
        });
        if source_plan.kind == DescriptorRecordKind::Vacant {
            if collection.is_some()
                || draft
                    .plan
                    .records
                    .get(destination_index)
                    .is_none_or(|plan| {
                        plan.kind != DescriptorRecordKind::Vacant || plan.index != destination_index
                    })
            {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            draft.core_mut().append_vacant(destination_generation);
            faults.check(RelocationFaultPoint::AfterDescriptorRecord(
                destination_index + 1,
            ))?;
            faults.check(RelocationFaultPoint::AfterDescriptorSlot(
                destination_index + 1,
            ))?;
            continue;
        }
        let destination_age = collection.map_or(source_slot.age, |collection| {
            collection.relocated_age(source_index, source_slot.age)
        });
        let destination_placement = collection.map_or(source_slot.placement, |collection| {
            collection.relocated_placement(source_index, source_slot.placement)
        });
        if source_plan.kind == DescriptorRecordKind::ResidentLiteralArea {
            let source_area = source_record.literal_area();
            let destination_plan = draft.plan.records[destination_index];
            if destination_plan.kind != DescriptorRecordKind::ResidentLiteralArea {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            faults.check(RelocationFaultPoint::AfterDescriptorPayloadClone(
                destination_index + 1,
            ))?;
            write_resident_descriptor_record_at(
                draft.core_mut(),
                destination_plan,
                ColdRecord::LiteralArea(source_area.clone()),
            )?;
            faults.check(RelocationFaultPoint::AfterDescriptorRecord(
                destination_index + 1,
            ))?;
            initialize_relocated_descriptor_slot(
                draft,
                destination_index,
                destination_generation,
                destination_age,
                destination_placement,
                destination_plan,
                faults,
            )?;
            continue;
        }
        let record = match source_plan.kind {
            DescriptorRecordKind::ResidentBigInt => {
                // SAFETY: the validated source plan selects this complete
                // concrete record for the duration of the source borrow.
                let source_descriptor = source_record.big_int();
                source_descriptor
                    .validate()
                    .map_err(DescriptorPayloadRejection::BigInt)?;
                let mut limbs = Vec::new();
                limbs
                    .try_reserve_exact(source_descriptor.limbs.len())
                    .map_err(|_| B5RelocationRejection::DescriptorAllocationFailure {
                        one_based_slot,
                    })?;
                if !has_exact_capacity(&limbs, source_descriptor.limbs.len()) {
                    return Err(B5RelocationRejection::DescriptorAllocationFailure {
                        one_based_slot,
                    });
                }
                limbs.extend_from_slice(&source_descriptor.limbs);
                ResidentDescriptorInput::BigInt(ResidentBigIntDescriptor {
                    limbs: finish_exact_box(limbs, source_descriptor.limbs.len()).map_err(
                        |_| B5RelocationRejection::DescriptorAllocationFailure { one_based_slot },
                    )?,
                    sign: source_descriptor.sign,
                })
            }
            DescriptorRecordKind::ResidentRef => {
                // SAFETY: same validated concrete-record premise. Cloning the
                // exact identity retains its VM or external-incarnation lease.
                let source_descriptor = source_record.reference();
                ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                    identity: source_descriptor.identity.clone(),
                })
            }
            DescriptorRecordKind::ResidentMagicRef => {
                // SAFETY: same validated concrete-record premise. Cloning
                // retains the exact Ref provenance and opaque payload shell,
                // including its optional save hook, without invoking it.
                let source_descriptor = source_record.magic_ref();
                source_descriptor
                    .validate_marker(source.marker())
                    .map_err(DescriptorPayloadRejection::MagicRef)?;
                let mut descriptor = ContainedMagicRefDescriptor::duplicate(source_descriptor);
                if collection.is_some_and(|plan| {
                    plan.mode != B5CollectionMode::Preserve
                        && plan.retained_cold_mark(source_index) == 0
                }) {
                    descriptor
                        .0
                        .as_mut()
                        .expect("duplicated magic shell")
                        .policy_settled = true;
                }
                ResidentDescriptorInput::MagicRef(descriptor)
            }
            DescriptorRecordKind::ResidentFun => {
                // SAFETY: same validated concrete-record premise. The copied
                // record remains value-only; its ordered children are the only
                // rewritten execution edges.
                let source_descriptor = source_record.fun();
                source_descriptor.validate_marker(source.marker())?;
                let children = rewrite_descriptor_children(
                    &source_descriptor.children.slots,
                    one_based_slot,
                    source,
                    draft.core(),
                    collection,
                    faults,
                    work,
                )?;
                ResidentDescriptorInput::Fun(ResidentFunDescriptor {
                    module: source_descriptor.module.clone(),
                    function: source_descriptor.function.clone(),
                    creator: source_descriptor.creator.clone(),
                    children: ResidentChildren::new(children),
                    new_uniq: source_descriptor.new_uniq,
                    arity: source_descriptor.arity,
                    fun_label: source_descriptor.fun_label,
                    index: source_descriptor.index,
                    old_index: source_descriptor.old_index,
                    old_uniq: source_descriptor.old_uniq,
                    carrier: source_descriptor.carrier,
                })
            }
            DescriptorRecordKind::ResidentPort => {
                // SAFETY: same validated concrete-record premise.
                let source_descriptor = source_record.port();
                ResidentDescriptorInput::Port(ResidentPortDescriptor {
                    identity: source_descriptor.identity.clone(),
                })
            }
            DescriptorRecordKind::ResidentResource => {
                // SAFETY: same validated concrete-record premise. Cloning the
                // exact ResourceRef retains the same Arc allocation identity
                // and explicit-close state without invoking close.
                let source_descriptor = source_record.resource();
                ResidentDescriptorInput::Resource(ContainedResourceDescriptor::new(
                    source_descriptor.resource.clone(),
                ))
            }
            DescriptorRecordKind::ResidentPid => {
                // SAFETY: same validated concrete-record premise.
                let source_descriptor = source_record.pid();
                ResidentDescriptorInput::Pid(ResidentPidDescriptor {
                    identity: source_descriptor.identity.clone(),
                })
            }
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: the validated source plan selects this complete
                // concrete lease for the source borrow.
                let source_descriptor = source_record.binary_lease();
                source_descriptor.validate_process_ownership()?;
                ResidentDescriptorInput::BinaryLease(ResidentBinaryLeaseDescriptor {
                    owner: source_descriptor.owner().clone_exact(),
                    generation: collection.map_or(source_descriptor.generation(), |collection| {
                        collection.relocated_binary_generation(source_index, source_slot.age)
                    }),
                    writable_epoch: source_descriptor.writable_epoch(),
                    writable_active: source_descriptor.writable_active(),
                    borrowed_immutable: source_descriptor.borrowed_immutable()
                        && !collection.is_some_and(|plan| plan.releases_cold(source_index)),
                    policy_credited_words: if collection.is_some_and(|plan| {
                        matches!(
                            plan.mode,
                            B5CollectionMode::Full | B5CollectionMode::Hibernate
                        )
                    }) && !source_descriptor.borrowed_immutable()
                    {
                        source_descriptor.policy_charge_words()
                    } else {
                        source_descriptor.policy_credited_words()
                    },
                    purpose: source_descriptor.purpose(),
                })
            }
            DescriptorRecordKind::ResidentMatchContext => {
                // SAFETY: the validated source plan selects this complete
                // concrete match cursor for the source borrow.
                let source_descriptor = source_record.match_context();
                source_descriptor
                    .validate_cursor()
                    .map_err(DescriptorPayloadRejection::MatchContext)?;
                source.validate_match_context_source(
                    source_descriptor,
                    RelocationWordLocation::DescriptorChild {
                        one_based_slot,
                        index: 0,
                    },
                )?;
                let location = RelocationWordLocation::DescriptorChild {
                    one_based_slot,
                    index: 0,
                };
                let rewritten = match collection {
                    Some(collection) => collection.rewrite_match_context_source(
                        source,
                        source_descriptor.source,
                        location,
                        draft.core(),
                        work,
                    )?,
                    None => source.rewrite_execution_word(
                        source_descriptor.source,
                        location,
                        draft.core(),
                        work,
                    )?,
                };
                work.interior_words_rewritten = work
                    .interior_words_rewritten
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                faults.check(RelocationFaultPoint::AfterDescriptorChildRewrite {
                    one_based_slot: one_based_slot.get() as usize,
                    completed: 1,
                })?;
                ResidentDescriptorInput::MatchContext(ResidentMatchContextDescriptor {
                    source: rewritten,
                    bit_position: Cell::new(source_descriptor.bit_position.get()),
                    bit_end: source_descriptor.bit_end,
                })
            }
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: the validated source plan selects this complete
                // concrete record for the duration of the source borrow.
                let source_descriptor = source_record.native_record();
                source_descriptor.validate()?;
                let children = rewrite_descriptor_children(
                    &source_descriptor.children.slots,
                    one_based_slot,
                    source,
                    draft.core(),
                    collection,
                    faults,
                    work,
                )?;
                ResidentDescriptorInput::NativeRecord(ResidentNativeRecordDescriptor {
                    children: ResidentChildren::new(children),
                })
            }
            DescriptorRecordKind::ResidentLiteralArea => {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            DescriptorRecordKind::Vacant => {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
        };
        faults.check(RelocationFaultPoint::AfterDescriptorPayloadClone(
            destination_index + 1,
        ))?;

        let destination_plan = draft.plan.records[destination_index];
        write_resident_descriptor_record(draft, destination_index, record)?;
        faults.check(RelocationFaultPoint::AfterDescriptorRecord(
            destination_index + 1,
        ))?;
        initialize_relocated_descriptor_slot(
            draft,
            destination_index,
            destination_generation,
            destination_age,
            destination_placement,
            destination_plan,
            faults,
        )?;
    }
    if collection.is_none() {
        // Ordinary replacement preserves every original slot and its age.
        // Keep its actual membership order, including prior swap removals;
        // incoming records append after this prefix in the same reserved Vec.
        let destination = &mut draft.core_mut().young_cold_slots;
        assert!(destination.capacity() >= source.core.young_cold_slots.len());
        destination.clear();
        destination.extend_from_slice(&source.core.young_cold_slots);
    } else if collection.is_some_and(|plan| plan.literal_release.is_none()) {
        draft.core_mut().rebuild_young_cold_slots();
    }
    Ok(())
}

fn initialize_relocated_descriptor_slot(
    draft: &mut B5Draft,
    index: usize,
    generation: DescriptorSlotGeneration,
    age: HeapObjectAge,
    placement: HeapObjectPlacement,
    destination_plan: DescriptorRecordPlan,
    faults: &RelocationFaultSelector,
) -> Result<(), B5RelocationRejection> {
    let core = draft.core_mut();
    let slot = core
        .cold
        .get(index)
        .ok_or(B5ProjectionRejection::SlotOutOfBounds)?;
    if slot.record.kind() != destination_plan.kind || destination_plan.index != index {
        return Err(B5BuildRejection::MissingDescriptorInput.into());
    }
    core.set_slot_metadata_without_reindex(index, generation, age, placement);
    faults.check(RelocationFaultPoint::AfterDescriptorSlot(index + 1))
}

/// Write a slot whose vacant extent and initialized record are already checked.
fn write_initialized_descriptor_slot_at(
    core: &mut RegionSetCore,
    index: usize,
    metadata: ColdDescriptorSlot,
) {
    core.set_slot_metadata_without_reindex(
        index,
        metadata.generation,
        metadata.age,
        metadata.placement,
    );
}

fn initialize_fragment_descriptor(
    draft: &mut B5Draft,
    index: usize,
    imported_ordinal: usize,
    record: ResidentDescriptorInput,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    let record_plan = write_resident_descriptor_record(draft, index, record)
        .map_err(map_fragment_build_rejection)?;
    copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedRecord(
        imported_ordinal,
    ))?;
    copy_faults.check(FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(
        imported_ordinal,
    ))?;
    let placement = draft.new_object_placement;
    initialize_relocated_descriptor_slot(
        draft,
        index,
        DescriptorSlotGeneration::INITIAL,
        HeapObjectAge::Fresh,
        placement,
        record_plan,
        &RelocationFaultSelector::default(),
    )
    .map_err(map_fragment_relocation_rejection)?;
    copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedSlot(
        imported_ordinal,
    ))
}

fn leased_binary_window_words(
    kind: ObjectKind,
    bit_len: u64,
    bit_start: u64,
    zero_based_slot: usize,
    slot_generation: DescriptorSlotGeneration,
) -> Result<[ObjectStorageWord; 6], FragmentHeapCopyRejection> {
    let one_based_slot = u32::try_from(
        zero_based_slot
            .checked_add(1)
            .ok_or(FragmentHeapCopyRejection::Capacity)?,
    )
    .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
    let reference = ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0)
        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
    Ok([
        ObjectStorageWord::header(kind, 5).map_err(|_| FragmentHeapCopyRejection::Capacity)?,
        ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED),
        ObjectStorageWord::from_raw(bit_len),
        ObjectStorageWord::from_raw(bit_start),
        ObjectStorageWord::execution(reference),
        ObjectStorageWord::from_raw(slot_generation.get()),
    ])
}

#[allow(
    clippy::too_many_arguments,
    reason = "binary initialization keeps every checked destination offset and fault boundary explicit"
)]
fn initialize_fragment_binary(
    draft: &mut B5Draft,
    direct_index: usize,
    binary: &fragment_copy::PreparedFragmentBinary,
    lease_slot: Option<usize>,
    initializes_binary_lease: bool,
    plan: &mut FragmentCopyPlan,
    first_imported_direct_index: usize,
    descriptor_plan_base: usize,
    first_imported_descriptor_slot: usize,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    fn write_word(
        draft: &mut B5Draft,
        first_imported_direct_index: usize,
        direct_index: usize,
        offset: usize,
        word: ObjectStorageWord,
        copy_faults: &FragmentHeapCopyFaultSelector,
    ) -> Result<(), FragmentHeapCopyRejection> {
        write_relocated_direct_word(
            draft,
            DirectSpace::Young,
            direct_index + offset,
            word,
            &RelocationFaultSelector::default(),
        )
        .map_err(map_fragment_relocation_rejection)?;
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
            direct_index
                .checked_sub(first_imported_direct_index)
                .and_then(|index| index.checked_add(offset))
                .and_then(|index| index.checked_add(1))
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
        ))
    }

    match binary {
        fragment_copy::PreparedFragmentBinary::Inline {
            kind,
            bit_len,
            data,
        } => {
            if lease_slot.is_some() || initializes_binary_lease {
                return Err(FragmentHeapCopyRejection::InvalidBinary);
            }
            let metadata = [
                ObjectStorageWord::header(
                    *kind,
                    u64::try_from(2_usize + data.len())
                        .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                )
                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE),
                ObjectStorageWord::from_raw(*bit_len),
            ];
            for (offset, word) in metadata.into_iter().enumerate() {
                write_word(
                    draft,
                    first_imported_direct_index,
                    direct_index,
                    offset,
                    word,
                    copy_faults,
                )?;
            }
            for (data_index, raw) in data.iter().copied().enumerate() {
                write_word(
                    draft,
                    first_imported_direct_index,
                    direct_index,
                    3_usize
                        .checked_add(data_index)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                    ObjectStorageWord::from_raw(raw),
                    copy_faults,
                )?;
            }
        }
        fragment_copy::PreparedFragmentBinary::Leased {
            kind,
            bit_len,
            bit_start,
        } => {
            let zero_based_slot = lease_slot.ok_or(FragmentHeapCopyRejection::InvalidBinary)?;
            let imported_ordinal = zero_based_slot
                .checked_sub(first_imported_descriptor_slot)
                .and_then(|index| index.checked_add(1))
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            if initializes_binary_lease {
                let record = plan.take_binary_descriptor(zero_based_slot, descriptor_plan_base)?;
                initialize_fragment_descriptor(
                    draft,
                    zero_based_slot,
                    imported_ordinal,
                    record,
                    copy_faults,
                )?;
            } else if draft.core().cold.len() <= zero_based_slot
                || !plan.binary_descriptor_was_consumed(zero_based_slot, descriptor_plan_base)
                || draft
                    .plan
                    .records
                    .get(zero_based_slot)
                    .map(|record| record.kind)
                    != Some(DescriptorRecordKind::ResidentBinaryLease)
            {
                return Err(FragmentHeapCopyRejection::InvalidBinary);
            }
            let words = leased_binary_window_words(
                *kind,
                *bit_len,
                *bit_start,
                zero_based_slot,
                DescriptorSlotGeneration::INITIAL,
            )?;
            for (offset, word) in words.into_iter().enumerate() {
                write_word(
                    draft,
                    first_imported_direct_index,
                    direct_index,
                    offset,
                    word,
                    copy_faults,
                )?;
            }
        }
    }
    Ok(())
}

fn map_fragment_relocation_rejection(
    rejection: B5RelocationRejection,
) -> FragmentHeapCopyRejection {
    match rejection {
        B5RelocationRejection::Build(B5BuildRejection::AllocationFailure)
        | B5RelocationRejection::RootAllocationFailure
        | B5RelocationRejection::TraversalAllocationFailure
        | B5RelocationRejection::DescriptorAllocationFailure { .. } => {
            FragmentHeapCopyRejection::Allocation
        }
        B5RelocationRejection::Build(B5BuildRejection::InvalidAllocationLayout)
        | B5RelocationRejection::Build(B5BuildRejection::DirectWordLimitExceeded { .. })
        | B5RelocationRejection::Build(B5BuildRejection::ColdSlotLimitExceeded(_)) => {
            FragmentHeapCopyRejection::Capacity
        }
        #[cfg(test)]
        B5RelocationRejection::Injected(point) => {
            FragmentHeapCopyRejection::Injected(FragmentHeapCopyFaultPoint::Existing(point))
        }
        _ => FragmentHeapCopyRejection::Destination,
    }
}

fn map_fragment_build_rejection(rejection: B5BuildRejection) -> FragmentHeapCopyRejection {
    match rejection {
        B5BuildRejection::AllocationFailure => FragmentHeapCopyRejection::Allocation,
        B5BuildRejection::InvalidAllocationLayout
        | B5BuildRejection::DirectWordLimitExceeded { .. }
        | B5BuildRejection::ColdSlotLimitExceeded(_)
        | B5BuildRejection::ColdLengthExceedsCapacity { .. }
        | B5BuildRejection::DirectLengthExceedsCapacity { .. } => {
            FragmentHeapCopyRejection::Capacity
        }
        _ => FragmentHeapCopyRejection::Destination,
    }
}

fn retain_term_build_identities(
    source: &LiveB5Source<'_>,
    lease: &SchedulerTermLease,
    nodes: &mut [TermBuildNode],
) -> Result<(), RegionSetTermBuildRejection> {
    // Validate every Internal carrier before qualifying any External one. The
    // owned plan retains admitted memberships until the no-fallible publication
    // tail or contained rollback. No resident descriptor is changed here.
    validate_term_build_identities(source, nodes)?;
    let vm = lease.vm_identity_domain();
    if !source.marker().belongs_to_vm(&vm) {
        return Err(RegionSetTermBuildRejection::TermDomain(
            TermDomainClockRejection::DomainMismatch,
        ));
    }
    for node in nodes {
        match node {
            TermBuildNode::Ref { identity } if !identity.is_internal() => {
                *identity = identity
                    .retained_in(&vm)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            }
            TermBuildNode::MagicRef { descriptor } => {
                let descriptor = descriptor
                    .as_mut()
                    .and_then(|descriptor| descriptor.0.as_mut())
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                if let Some(resource) = descriptor.payload.downcast_ref::<ResourceRef>() {
                    descriptor.identity = vm
                        .mint_or_reuse_builtin_resource_magic_ref(
                            descriptor.identity.words(),
                            resource,
                        )
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                } else {
                    descriptor.identity = descriptor
                        .identity
                        .retained_in(&vm)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                }
            }
            TermBuildNode::Port { identity } => {
                *identity = identity
                    .retained_in(&vm)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            }
            TermBuildNode::Pid { identity } => {
                *identity = identity
                    .retained_in(&vm)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_term_build_identities(
    source: &LiveB5Source<'_>,
    nodes: &[TermBuildNode],
) -> Result<(), RegionSetTermBuildRejection> {
    for node in nodes {
        let (domain, rejection) = match node {
            TermBuildNode::Ref { identity } => (
                identity.internal_domain(),
                RegionSetTermBuildRejection::RefIdentity,
            ),
            TermBuildNode::MagicRef { descriptor } => {
                let descriptor = descriptor
                    .as_ref()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                if descriptor
                    .get()
                    .payload
                    .downcast_ref::<ResourceRef>()
                    .is_some()
                {
                    continue;
                }
                (
                    descriptor.get().identity.internal_domain(),
                    RegionSetTermBuildRejection::RefIdentity,
                )
            }
            TermBuildNode::Port { identity } => (
                identity.internal_domain(),
                RegionSetTermBuildRejection::PortIdentity,
            ),
            TermBuildNode::Pid { identity } => (
                identity.internal_domain(),
                RegionSetTermBuildRejection::PidIdentity,
            ),
            TermBuildNode::Fun {
                creator: Some(creator),
                ..
            } => (
                creator.internal_domain(),
                RegionSetTermBuildRejection::PidIdentity,
            ),
            TermBuildNode::Fun { creator: None, .. } => continue,
            TermBuildNode::Resource { .. }
            | TermBuildNode::Cons { .. }
            | TermBuildNode::Tuple { .. }
            | TermBuildNode::TupleUpdate { .. }
            | TermBuildNode::FlatMap { .. }
            | TermBuildNode::HamtMap { .. }
            | TermBuildNode::NativeRecord { .. }
            | TermBuildNode::NativeRecordUpdate { .. }
            | TermBuildNode::BigInt { .. }
            | TermBuildNode::Float { .. }
            | TermBuildNode::Binary { .. }
            | TermBuildNode::MatchContext { .. }
            | TermBuildNode::BinaryView { .. } => continue,
        };
        if domain.is_some_and(|vm| !source.marker().belongs_to_vm(vm)) {
            return Err(rejection);
        }
    }
    Ok(())
}

fn map_term_build_build_rejection(rejection: B5BuildRejection) -> RegionSetTermBuildRejection {
    match rejection {
        B5BuildRejection::TermDomain(rejection) => {
            RegionSetTermBuildRejection::TermDomain(rejection)
        }
        B5BuildRejection::AllocationFailure => RegionSetTermBuildRejection::Allocation,
        B5BuildRejection::InvalidAllocationLayout
        | B5BuildRejection::DirectWordLimitExceeded { .. }
        | B5BuildRejection::DirectLengthExceedsCapacity { .. }
        | B5BuildRejection::ColdSlotLimitExceeded(_)
        | B5BuildRejection::ColdLengthExceedsCapacity { .. } => {
            RegionSetTermBuildRejection::Capacity
        }
        _ => RegionSetTermBuildRejection::OwnerStorageInvariant,
    }
}

fn map_term_build_relocation_rejection(
    rejection: B5RelocationRejection,
) -> RegionSetTermBuildRejection {
    match rejection {
        B5RelocationRejection::Build(rejection) => map_term_build_build_rejection(rejection),
        B5RelocationRejection::RootAllocationFailure
        | B5RelocationRejection::TraversalAllocationFailure
        | B5RelocationRejection::DescriptorAllocationFailure { .. } => {
            RegionSetTermBuildRejection::Allocation
        }
        B5RelocationRejection::BinaryVHeapAccountingOverflow { .. } => {
            RegionSetTermBuildRejection::Capacity
        }
        _ => RegionSetTermBuildRejection::OwnerStorageInvariant,
    }
}

fn map_term_build_fragment_rejection(
    rejection: RegionSetTermBuildRejection,
) -> FragmentHeapCopyRejection {
    match rejection {
        RegionSetTermBuildRejection::TermDomain(rejection) => {
            FragmentHeapCopyRejection::TermDomain(rejection)
        }
        RegionSetTermBuildRejection::Capacity => FragmentHeapCopyRejection::Capacity,
        RegionSetTermBuildRejection::Allocation => FragmentHeapCopyRejection::Allocation,
        RegionSetTermBuildRejection::InvalidBuiltTerm
        | RegionSetTermBuildRejection::FlatMapKeyOrder
        | RegionSetTermBuildRejection::ResultSelection
        | RegionSetTermBuildRejection::UnreachableNode
        | RegionSetTermBuildRejection::ExistingValue(_)
        | RegionSetTermBuildRejection::TupleUpdateSource { .. }
        | RegionSetTermBuildRejection::AtomIdentity
        | RegionSetTermBuildRejection::RefIdentity
        | RegionSetTermBuildRejection::PortIdentity
        | RegionSetTermBuildRejection::PidIdentity => FragmentHeapCopyRejection::InvalidReference,
        RegionSetTermBuildRejection::Root { .. }
        | RegionSetTermBuildRejection::EncodeFenced
        | RegionSetTermBuildRejection::OwnerStorageInvariant => {
            FragmentHeapCopyRejection::Destination
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "cohort outputs share the exact existing graph writer qualification"
)]
fn resolve_term_build_cohort_outputs(
    plan: &mut PreparedGraphTermBuild,
    roots: &[ExecutionWord],
    imported_roots: &[ExecutionWord],
    source: &LiveB5Source<'_>,
    destination_base: &RegionSetCore,
    first_direct_index: usize,
    first_descriptor_index: usize,
    work: &mut B5RelocationWork,
) -> Result<(), RegionSetTermBuildRejection> {
    let Some(mut outputs) = plan.cohort_outputs.take() else {
        return Ok(());
    };
    let mut words = outputs
        .words
        .take()
        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let attempt = (|| {
        for (ordinal, (slot, value)) in words
            .iter_mut()
            .zip(outputs.values.iter().copied())
            .enumerate()
        {
            *slot = resolve_term_build_value(
                plan,
                roots,
                imported_roots,
                value,
                source,
                destination_base,
                first_direct_index,
                first_descriptor_index,
                RelocationWordLocation::Root(
                    roots
                        .len()
                        .checked_add(ordinal)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?,
                ),
                work,
            )?;
        }
        Ok(())
    })();
    if let Err(failure) = attempt {
        words.fill(ExecutionWord::nil());
        outputs.words = Some(words);
        plan.cohort_outputs = Some(outputs);
        return Err(failure);
    }
    outputs.words = Some(words);
    plan.cohort_outputs = Some(outputs);
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "value resolution keeps the sealed plan and exact relocation destination evidence explicit"
)]
fn resolve_term_build_value(
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    value: usize,
    source: &LiveB5Source<'_>,
    destination_base: &RegionSetCore,
    first_direct_index: usize,
    first_descriptor_index: usize,
    location: RelocationWordLocation,
    work: &mut B5RelocationWork,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    match plan
        .values
        .get(value)
        .copied()
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
    {
        PreparedTermBuildValue::ExistingRoot(ordinal) => {
            let word = existing_roots
                .get(ordinal)
                .copied()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            source
                .rewrite_execution_word(word, location, destination_base, work)
                .map_err(map_term_build_relocation_rejection)
        }
        PreparedTermBuildValue::ImportedRole(ordinal) => imported_module_literals
            .get(ordinal)
            .copied()
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm),
        PreparedTermBuildValue::Inline(word) => Ok(word),
        PreparedTermBuildValue::Node(node) => {
            let placement = plan
                .node_placements
                .get(node)
                .copied()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            match placement {
                TermBuildNodePlacement::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
                TermBuildNodePlacement::LocalPid { id, serial } => {
                    ExecutionWord::local_pid(id, serial)
                        .map_err(|_| RegionSetTermBuildRejection::PidIdentity)
                }
                TermBuildNodePlacement::Direct { offset, kind } => {
                    let index = first_direct_index
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let pointer =
                        destination_direct_pointer(destination_base, DirectSpace::Young, index)
                            .map_err(|rejection| {
                                map_term_build_relocation_rejection(B5RelocationRejection::from(
                                    rejection,
                                ))
                            })?;
                    ExecutionWord::direct(pointer, kind)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)
                }
                TermBuildNodePlacement::Cold { ordinal } => {
                    let one_based = first_descriptor_index
                        .checked_add(ordinal)
                        .and_then(|index| index.checked_add(1))
                        .and_then(|index| u32::try_from(index).ok())
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    ExecutionWord::external(ExternalKind::Boxed, one_based, 0)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)
                }
                TermBuildNodePlacement::Binary { offset, .. } => {
                    let index = first_direct_index
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let pointer =
                        destination_direct_pointer(destination_base, DirectSpace::Young, index)
                            .map_err(|rejection| {
                                map_term_build_relocation_rejection(B5RelocationRejection::from(
                                    rejection,
                                ))
                            })?;
                    ExecutionWord::direct(pointer, DirectKind::Boxed)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)
                }
            }
        }
    }
}

fn resolve_immediate_term_build_value(
    plan: &PreparedGraphTermBuild,
    value: usize,
    existing_roots: &[ExecutionWord],
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    match plan
        .values
        .get(value)
        .copied()
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
    {
        PreparedTermBuildValue::ExistingRoot(ordinal) => existing_roots
            .get(ordinal)
            .copied()
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm),
        PreparedTermBuildValue::ImportedRole(_) => {
            Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
        }
        PreparedTermBuildValue::Inline(word) => Ok(word),
        PreparedTermBuildValue::Node(node) => match plan.node_placements.get(node) {
            Some(TermBuildNodePlacement::EmptyTuple) => Ok(ExecutionWord::empty_tuple()),
            Some(TermBuildNodePlacement::LocalPid { id, serial }) => {
                ExecutionWord::local_pid(*id, *serial)
                    .map_err(|_| RegionSetTermBuildRejection::PidIdentity)
            }
            _ => Err(RegionSetTermBuildRejection::OwnerStorageInvariant),
        },
    }
}

fn resolve_term_build_atom(
    plan: &PreparedGraphTermBuild,
    value: usize,
) -> Result<AtomIndex, RegionSetTermBuildRejection> {
    let PreparedTermBuildValue::Inline(word) = plan
        .values
        .get(value)
        .copied()
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
    else {
        return Err(RegionSetTermBuildRejection::AtomIdentity);
    };
    let DecodedExecutionWord::Atom(index) = word
        .decode()
        .map_err(|_| RegionSetTermBuildRejection::AtomIdentity)?
    else {
        return Err(RegionSetTermBuildRejection::AtomIdentity);
    };
    crate::atom_registry::resolve(index)
        .map(|entry| entry.atom_index().clone())
        .ok_or(RegionSetTermBuildRejection::AtomIdentity)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the exact lexical source and original writer inputs stay explicit"
)]
fn qualify_term_build_binary_view_source_with_loan(
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    roots: &[ExecutionWord],
    value: usize,
    expected: &BinaryViewSourceExpectation,
    bit_start: u64,
    bit_len: u64,
    allow_writable: bool,
    qualified: Option<&QualifiedBinaryMatchSource<'_, '_>>,
) -> Result<(ExecutionWord, ValidatedBinaryWindow), RegionSetTermBuildRejection> {
    if let Some(qualified) = qualified {
        let same_root = match plan.values.get(value) {
            Some(PreparedTermBuildValue::ExistingRoot(ordinal)) => {
                roots.get(*ordinal) == Some(&qualified.root)
            }
            _ => false,
        };
        if same_root && core::ptr::eq(source, qualified.source) {
            let window = qualified.window;
            let lease = window
                .lease
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            if qualified.cursor != expected.context_cursor
                || window.bit_start != Some(expected.bit_start)
                || window.bit_len != expected.bit_len
                || (!allow_writable && window.active_writable_epoch.is_some())
                || (!allow_writable && lease.writable_active)
                || lease.root_identity != expected.owner.root_identity()
                || bit_start
                    .checked_add(bit_len)
                    .is_none_or(|end| end > window.bit_len)
            {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            return Ok((qualified.binary_word, window));
        }
    }
    qualify_term_build_binary_view_source(
        source,
        plan,
        roots,
        value,
        expected,
        bit_start,
        bit_len,
        allow_writable,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "source qualification retains the exact root and window facts"
)]
fn qualify_term_build_binary_view_source(
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    roots: &[ExecutionWord],
    value: usize,
    expected: &BinaryViewSourceExpectation,
    bit_start: u64,
    bit_len: u64,
    allow_writable: bool,
) -> Result<(ExecutionWord, ValidatedBinaryWindow), RegionSetTermBuildRejection> {
    let Some(PreparedTermBuildValue::ExistingRoot(ordinal)) = plan.values.get(value) else {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    };
    let mut word = roots
        .get(*ordinal)
        .copied()
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    let location = RelocationWordLocation::Root(*ordinal);
    let mut context_cursor = None;
    if let DecodedExecutionWord::External(reference) = word
        .decode()
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
    {
        source
            .validate_external(reference, location)
            .map_err(map_term_build_relocation_rejection)?;
        let index = usize::try_from(reference.owner_slot())
            .ok()
            .and_then(|slot| slot.checked_sub(1))
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let context = source
            .project_match_context(index)
            .map_err(map_term_build_relocation_rejection)?;
        source
            .validate_match_context_source(context, location)
            .map_err(map_term_build_relocation_rejection)?;
        context_cursor = Some((context.bit_position.get(), context.bit_end));
        word = context.source;
    }
    let DecodedExecutionWord::Direct(reference) = word
        .decode()
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
    else {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    };
    let (space, index, direct_kind) = source
        .direct_coordinate(reference, location)
        .map_err(map_term_build_relocation_rejection)?;
    if direct_kind != DirectKind::Boxed {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    let ObjectStorageControl::Header(header) = source
        .word(space, index)
        .map_err(map_term_build_relocation_rejection)?
        .decode_control()
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
    else {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    };
    let window = source
        .validate_binary_window(space, index, header)
        .map_err(map_term_build_relocation_rejection)?;
    if context_cursor != expected.context_cursor
        || window.bit_start != Some(expected.bit_start)
        || window.bit_len != expected.bit_len
        || (!allow_writable && window.active_writable_epoch.is_some())
        || bit_start
            .checked_add(bit_len)
            .is_none_or(|end| end > window.bit_len)
    {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    let lease = window
        .lease
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    if lease.root_identity != expected.owner.root_identity()
        || (!allow_writable && lease.writable_active)
    {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    Ok((word, window))
}

fn prepare_match_lease_pins(
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    roots: &[ExecutionWord],
    qualified: Option<&QualifiedBinaryMatchSource<'_, '_>>,
) -> Result<smallvec::SmallVec<[usize; 1]>, RegionSetTermBuildRejection> {
    let mut slots = smallvec::SmallVec::new();
    for node in &plan.nodes {
        let TermBuildNode::BinaryView {
            expected,
            source: value,
            bit_start,
            bit_len,
            is_match_context_backing: true,
            ..
        } = node
        else {
            continue;
        };
        let (_, window) = qualify_term_build_binary_view_source_with_loan(
            source, plan, roots, *value, expected, *bit_start, *bit_len, true, qualified,
        )?;
        let lease = window
            .lease
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        if lease.writable_active {
            slots
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            slots.push(lease.slot_index);
        }
    }
    Ok(slots)
}

#[allow(
    clippy::too_many_arguments,
    reason = "one native-record descriptor keeps metadata, children, and relocation evidence explicit"
)]
fn initialize_term_build_native_record(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    definition: usize,
    module: usize,
    name: usize,
    is_exported: bool,
    field_names: &[usize],
    fields: &[usize],
    first_direct_index: usize,
    first_descriptor_index: usize,
    descriptor_ordinal: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), RegionSetTermBuildRejection> {
    let (destination_index, one_based_slot) =
        term_build_descriptor_slot(first_descriptor_index, descriptor_ordinal)?;
    let child_count = fields
        .len()
        .checked_add(1)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let mut children = Vec::new();
    children
        .try_reserve_exact(child_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_capacity(&children, child_count) {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    children.push(resolve_term_build_value(
        plan,
        existing_roots,
        imported_module_literals,
        definition,
        source,
        draft.core(),
        first_direct_index,
        first_descriptor_index,
        RelocationWordLocation::DescriptorChild {
            one_based_slot,
            index: 0,
        },
        work,
    )?);
    for (index, field) in fields.iter().copied().enumerate() {
        children.push(resolve_term_build_value(
            plan,
            existing_roots,
            imported_module_literals,
            field,
            source,
            draft.core(),
            first_direct_index,
            first_descriptor_index,
            RelocationWordLocation::DescriptorChild {
                one_based_slot,
                index: index + 1,
            },
            work,
        )?);
    }
    let definition = ResidentNativeRecordDefinition::new(
        NativeRecordDefinitionSource::Draft(draft),
        children[0],
        fields.len(),
    )
    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    definition.validate_fields(fields.len())?;
    if definition.module() != &resolve_term_build_atom(plan, module)?
        || definition.name() != &resolve_term_build_atom(plan, name)?
        || definition.is_exported() != is_exported
        || field_names.len() != fields.len()
    {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    for (index, field) in field_names.iter().copied().enumerate() {
        if definition
            .atom(5 + index)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            != &resolve_term_build_atom(plan, field)?
        {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
    }
    let children = finish_exact_box(children, child_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let record = ResidentDescriptorInput::NativeRecord(
        ResidentNativeRecordDescriptor::new(children)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
    );
    install_initial_term_build_descriptor(draft, destination_index, record, faults)
}

#[allow(
    clippy::too_many_arguments,
    reason = "a binary view qualifies the original root and exact relocation destination"
)]
fn term_build_binary_view_words(
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    roots: &[ExecutionWord],
    value: usize,
    expected: &BinaryViewSourceExpectation,
    kind: ObjectKind,
    bit_start: u64,
    bit_len: u64,
    allow_writable: bool,
    work: &mut B5RelocationWork,
) -> Result<[ObjectStorageWord; 6], RegionSetTermBuildRejection> {
    term_build_binary_view_words_with_loan(
        source,
        plan,
        roots,
        value,
        expected,
        kind,
        bit_start,
        bit_len,
        allow_writable,
        work,
        None,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the exact lexical source and original writer inputs stay explicit"
)]
fn term_build_binary_view_words_with_loan(
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    roots: &[ExecutionWord],
    value: usize,
    expected: &BinaryViewSourceExpectation,
    kind: ObjectKind,
    bit_start: u64,
    bit_len: u64,
    allow_writable: bool,
    work: &mut B5RelocationWork,
    qualified: Option<&QualifiedBinaryMatchSource<'_, '_>>,
) -> Result<[ObjectStorageWord; 6], RegionSetTermBuildRejection> {
    let (_, window) = qualify_term_build_binary_view_source_with_loan(
        source,
        plan,
        roots,
        value,
        expected,
        bit_start,
        bit_len,
        allow_writable,
        qualified,
    )?;
    let lease = window
        .lease
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    let absolute_start = window
        .bit_start
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
        .checked_add(bit_start)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let slot = u32::try_from(lease.slot_index)
        .ok()
        .and_then(|slot| slot.checked_add(1))
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let lease_word = ExecutionWord::external(ExternalKind::Boxed, slot, 0)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    // Ordinary build relocation preserves every original cold slot and its
    // generation. validate_binary_window has already qualified this private
    // lease edge; validate_external deliberately rejects it as an escaped root.
    // Collection separately rewrites these edges through its compacting map.
    work.cold_references_validated = work
        .cold_references_validated
        .checked_add(1)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    Ok([
        ObjectStorageWord::header(kind, 5).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED),
        ObjectStorageWord::from_raw(bit_len),
        ObjectStorageWord::from_raw(absolute_start),
        ObjectStorageWord::execution(lease_word),
        ObjectStorageWord::from_raw(lease.slot_generation.get()),
    ])
}

#[allow(
    clippy::too_many_arguments,
    reason = "the original context recipe qualifies one source edge in the actual destination"
)]
fn resolve_term_build_match_context_source(
    plan: &PreparedGraphTermBuild,
    roots: &[ExecutionWord],
    imported: &[ExecutionWord],
    value: usize,
    expected: Option<&MatchContextSourceExpectation>,
    source: &LiveB5Source<'_>,
    destination_base: &RegionSetCore,
    first_direct_index: usize,
    first_descriptor_index: usize,
    location: RelocationWordLocation,
    work: &mut B5RelocationWork,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    resolve_term_build_match_context_source_with_loan(
        plan,
        roots,
        imported,
        value,
        expected,
        source,
        destination_base,
        first_direct_index,
        first_descriptor_index,
        location,
        work,
        None,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the exact lexical source and original writer inputs stay explicit"
)]
fn resolve_term_build_match_context_source_with_loan(
    plan: &PreparedGraphTermBuild,
    roots: &[ExecutionWord],
    imported: &[ExecutionWord],
    value: usize,
    expected: Option<&MatchContextSourceExpectation>,
    source: &LiveB5Source<'_>,
    destination_base: &RegionSetCore,
    first_direct_index: usize,
    first_descriptor_index: usize,
    location: RelocationWordLocation,
    work: &mut B5RelocationWork,
    qualified: Option<&QualifiedBinaryMatchSource<'_, '_>>,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    if let Some(MatchContextSourceExpectation::Area {
        bit_len,
        context_cursor,
        backing,
    }) = expected
    {
        let Some(PreparedTermBuildValue::ExistingRoot(ordinal)) = plan.values.get(value) else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        let mut word = *roots
            .get(*ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let location = RelocationWordLocation::Root(*ordinal);
        if let Some(cursor) = context_cursor {
            let DecodedExecutionWord::External(reference) = word
                .decode()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
            else {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            };
            source
                .validate_external(reference, location)
                .map_err(map_term_build_relocation_rejection)?;
            let context = source
                .project_match_context((reference.owner_slot() - 1) as usize)
                .map_err(map_term_build_relocation_rejection)?;
            if (context.bit_position.get(), context.bit_end) != *cursor {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            word = context.source;
        }
        let DecodedExecutionWord::External(reference) = word
            .decode()
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
        else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        let view = LiteralAreaObjectView::at(source, reference, location)
            .map_err(map_term_build_relocation_rejection)?;
        let root = view
            .area()
            .select_internal_root(view.root())
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let projection = root
            .joined_binary_projection(view.root())
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let (_, actual_bits) = validate_fragment_binary_projection(&projection)?;
        if actual_bits != *bit_len {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        use crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection;
        match (backing, projection) {
            (
                MatchAreaBackingExpectation::Inline(expected),
                JoinedFragmentBinaryProjection::Inline { data, .. },
            ) => {
                let byte_len = usize::try_from(bit_len.div_ceil(8))
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                for (index, byte) in expected.iter().take(byte_len).enumerate() {
                    let word = data
                        .get(index / BEAM_WORD_BYTES)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    if (word.scalar_payload_bits() >> (56 - (index % BEAM_WORD_BYTES) * 8)) as u8
                        != *byte
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                }
            }
            (
                MatchAreaBackingExpectation::Leased {
                    owner: expected,
                    bit_start: expected_start,
                },
                JoinedFragmentBinaryProjection::Leased {
                    owner, bit_start, ..
                },
            ) if *expected_start == bit_start
                && expected.root_identity() == owner.root_identity() => {}
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        }
        source
            .rewrite_execution_word(word, location, destination_base, work)
            .map_err(map_term_build_relocation_rejection)
    } else if let Some(MatchContextSourceExpectation::Inline {
        bytes,
        bit_len,
        context_cursor,
    }) = expected
    {
        let Some(PreparedTermBuildValue::ExistingRoot(ordinal)) = plan.values.get(value) else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        let mut word = *roots
            .get(*ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let location = RelocationWordLocation::Root(*ordinal);
        let mut cursor = None;
        if let DecodedExecutionWord::External(reference) = word
            .decode()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
        {
            source
                .validate_external(reference, location)
                .map_err(map_term_build_relocation_rejection)?;
            let context = source
                .project_match_context((reference.owner_slot() - 1) as usize)
                .map_err(map_term_build_relocation_rejection)?;
            source
                .validate_match_context_source(context, location)
                .map_err(map_term_build_relocation_rejection)?;
            cursor = Some((context.bit_position.get(), context.bit_end));
            word = context.source;
        }
        let DecodedExecutionWord::Direct(reference) = word
            .decode()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
        else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        let (space, index, kind) = source
            .direct_coordinate(reference, location)
            .map_err(map_term_build_relocation_rejection)?;
        if kind != DirectKind::Boxed || cursor != *context_cursor {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let ObjectStorageControl::Header(header) = source
            .word(space, index)
            .map_err(map_term_build_relocation_rejection)?
            .decode_control()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
        else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        let window = source
            .validate_binary_window(space, index, header)
            .map_err(map_term_build_relocation_rejection)?;
        if window.lease.is_some() || window.bit_len != *bit_len {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let byte_len = usize::try_from(bit_len.div_ceil(8))
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        for (offset, expected) in bytes.iter().take(byte_len).enumerate() {
            let raw = source
                .word(space, index + 3 + offset / BEAM_WORD_BYTES)
                .map_err(map_term_build_relocation_rejection)?
                .raw();
            if (raw >> (56 - (offset % BEAM_WORD_BYTES) * 8)) as u8 != *expected {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
        }
        source
            .rewrite_execution_word(word, location, destination_base, work)
            .map_err(map_term_build_relocation_rejection)
    } else if let Some(MatchContextSourceExpectation::Leased(expected)) = expected {
        if expected.context_cursor.is_none() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let (word, _) = qualify_term_build_binary_view_source_with_loan(
            source,
            plan,
            roots,
            value,
            expected,
            0,
            expected.bit_len,
            false,
            qualified,
        )?;
        source
            .rewrite_execution_word(word, location, destination_base, work)
            .map_err(map_term_build_relocation_rejection)
    } else {
        resolve_term_build_value(
            plan,
            roots,
            imported,
            value,
            source,
            destination_base,
            first_direct_index,
            first_descriptor_index,
            location,
            work,
        )
    }
}

/// Destination index and one-based slot of one fused cold-descriptor ordinal.
fn term_build_descriptor_slot(
    first_descriptor_index: usize,
    descriptor_ordinal: usize,
) -> Result<(usize, NonZeroU32), RegionSetTermBuildRejection> {
    let destination_index = first_descriptor_index
        .checked_add(descriptor_ordinal)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let one_based_slot = destination_index
        .checked_add(1)
        .and_then(|slot| u32::try_from(slot).ok())
        .and_then(NonZeroU32::new)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    Ok((destination_index, one_based_slot))
}

/// Destination index of the cold descriptor placed for one build node.
fn cold_descriptor_destination(
    placement: TermBuildNodePlacement,
    first_descriptor_index: usize,
) -> Result<usize, RegionSetTermBuildRejection> {
    let TermBuildNodePlacement::Cold { ordinal } = placement else {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    };
    first_descriptor_index
        .checked_add(ordinal)
        .ok_or(RegionSetTermBuildRejection::Capacity)
}

fn initialize_term_build_float(
    draft: &mut B5Draft,
    first_direct_index: usize,
    placement: TermBuildNodePlacement,
    bits: u64,
    faults: &RelocationFaultSelector,
) -> Result<(), RegionSetTermBuildRejection> {
    let TermBuildNodePlacement::Direct {
        offset,
        kind: DirectKind::Boxed,
    } = placement
    else {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    };
    if !f64::from_bits(bits).is_finite() {
        return Err(RegionSetTermBuildRejection::Capacity);
    }
    let start = first_direct_index
        .checked_add(offset)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let header = ObjectStorageWord::header(ObjectKind::Float, 1)
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
    for (offset, value) in [header, ObjectStorageWord::from_raw(bits)]
        .into_iter()
        .enumerate()
    {
        write_relocated_direct_word(draft, DirectSpace::Young, start + offset, value, faults)
            .map_err(map_term_build_relocation_rejection)?;
    }
    Ok(())
}

/// Write one descriptor record and publish its initial-generation cold slot.
#[inline]
fn install_initial_term_build_descriptor(
    draft: &mut B5Draft,
    destination_index: usize,
    record: ResidentDescriptorInput,
    faults: &RelocationFaultSelector,
) -> Result<(), RegionSetTermBuildRejection> {
    let destination_plan = write_resident_descriptor_record(draft, destination_index, record)
        .map_err(map_term_build_build_rejection)?;
    let placement = draft.new_object_placement;
    initialize_relocated_descriptor_slot(
        draft,
        destination_index,
        DescriptorSlotGeneration::INITIAL,
        HeapObjectAge::Fresh,
        placement,
        destination_plan,
        faults,
    )
    .map_err(map_term_build_relocation_rejection)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the fused descriptor build keeps source and destination geometry explicit"
)]
fn initialize_term_build_match_context(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    context_source: usize,
    expected: Option<&MatchContextSourceExpectation>,
    bit_position: u64,
    bit_end: u64,
    first_direct_index: usize,
    first_descriptor_index: usize,
    descriptor_ordinal: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), RegionSetTermBuildRejection> {
    let (destination_index, one_based_slot) =
        term_build_descriptor_slot(first_descriptor_index, descriptor_ordinal)?;
    let source_word = resolve_term_build_match_context_source(
        plan,
        existing_roots,
        imported_module_literals,
        context_source,
        expected,
        source,
        draft.core(),
        first_direct_index,
        first_descriptor_index,
        RelocationWordLocation::DescriptorChild {
            one_based_slot,
            index: 0,
        },
        work,
    )?;
    let record = ResidentDescriptorInput::MatchContext(
        ResidentMatchContextDescriptor::new(source_word, bit_position, bit_end)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
    );
    install_initial_term_build_descriptor(draft, destination_index, record, faults)
}

fn initialized_draft_native_record(
    draft: &B5Draft,
    word: ExecutionWord,
) -> Result<&ResidentNativeRecordDescriptor, RegionSetTermBuildRejection> {
    let DecodedExecutionWord::External(reference) = word
        .decode()
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
    else {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    };
    if reference.kind() != ExternalKind::Boxed || reference.word_offset() != 0 {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let index = usize::try_from(reference.owner_slot())
        .ok()
        .and_then(|slot| slot.checked_sub(1))
        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let record = draft
        .core()
        .cold
        .get(index)
        .filter(|slot| slot.record.kind() == DescriptorRecordKind::ResidentNativeRecord)
        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    let descriptor = record.record.native_record();
    descriptor
        .validate()
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    Ok(descriptor)
}

#[allow(
    clippy::too_many_arguments,
    reason = "one shallow native-record update keeps source, metadata, destination, and relocation evidence explicit"
)]
fn initialize_term_build_native_record_update(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    record_source: usize,
    module: usize,
    name: usize,
    is_exported: bool,
    field_count: usize,
    updates: &[(usize, usize)],
    first_direct_index: usize,
    first_descriptor_index: usize,
    descriptor_ordinal: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), RegionSetTermBuildRejection> {
    let (destination_index, one_based_slot) =
        term_build_descriptor_slot(first_descriptor_index, descriptor_ordinal)?;
    let source_word = resolve_term_build_value(
        plan,
        existing_roots,
        imported_module_literals,
        record_source,
        source,
        draft.core(),
        first_direct_index,
        first_descriptor_index,
        RelocationWordLocation::DescriptorChild {
            one_based_slot,
            index: 0,
        },
        work,
    )?;
    let source_record = initialized_draft_native_record(draft, source_word)?;
    let definition = ResidentNativeRecordDefinition::new(
        NativeRecordDefinitionSource::Draft(draft),
        source_record.definition(),
        field_count,
    )
    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    if definition.module() != &resolve_term_build_atom(plan, module)?
        || definition.name() != &resolve_term_build_atom(plan, name)?
        || definition.is_exported() != is_exported
        || source_record.field_count() != field_count
    {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let child_count = field_count
        .checked_add(1)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let mut children = Vec::new();
    children
        .try_reserve_exact(child_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_capacity(&children, child_count) {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    // Preserve the exact definition edge, including its source provenance.
    children.extend_from_slice(&source_record.children.slots);
    for (field, value) in updates.iter().copied() {
        let physical = definition
            .value_index(field)
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?
            + 1;
        let child = children
            .get_mut(physical)
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        *child = resolve_term_build_value(
            plan,
            existing_roots,
            imported_module_literals,
            value,
            source,
            draft.core(),
            first_direct_index,
            first_descriptor_index,
            RelocationWordLocation::DescriptorChild {
                one_based_slot,
                index: physical,
            },
            work,
        )?;
    }
    let record = ResidentDescriptorInput::NativeRecord(
        ResidentNativeRecordDescriptor::new(
            finish_exact_box(children, child_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
        )
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
    );
    install_initial_term_build_descriptor(draft, destination_index, record, faults)
}

#[allow(
    clippy::too_many_arguments,
    reason = "one fun descriptor keeps logical identity, environment, and relocation evidence explicit"
)]
fn initialize_term_build_fun(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    module: usize,
    function: usize,
    creator: Option<&Pid>,
    env: &[usize],
    new_uniq: Option<[u8; 16]>,
    arity: u32,
    fun_label: u32,
    index: u32,
    old_index: i32,
    old_uniq: u32,
    carrier: FunCarrier,
    first_direct_index: usize,
    first_descriptor_index: usize,
    descriptor_ordinal: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), RegionSetTermBuildRejection> {
    let (destination_index, one_based_slot) =
        term_build_descriptor_slot(first_descriptor_index, descriptor_ordinal)?;
    let mut children = Vec::new();
    children
        .try_reserve_exact(env.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_capacity(&children, env.len()) {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    for (child_index, child) in env.iter().copied().enumerate() {
        children.push(resolve_term_build_value(
            plan,
            existing_roots,
            imported_module_literals,
            child,
            source,
            draft.core(),
            first_direct_index,
            first_descriptor_index,
            RelocationWordLocation::DescriptorChild {
                one_based_slot,
                index: child_index,
            },
            work,
        )?);
    }
    let children = finish_exact_box(children, env.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let descriptor = ResidentFunDescriptor {
        module: resolve_term_build_atom(plan, module)?,
        function: resolve_term_build_atom(plan, function)?,
        creator: creator.cloned(),
        children: ResidentChildren::new(children),
        new_uniq,
        arity,
        fun_label,
        index,
        old_index,
        old_uniq,
        carrier,
    };
    descriptor
        .validate_marker(source.marker())
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    install_initial_term_build_descriptor(
        draft,
        destination_index,
        ResidentDescriptorInput::Fun(descriptor),
        faults,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "one flat-map descriptor keeps its destination and relocation evidence explicit"
)]
fn initialize_term_build_flat_map(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    pair_count: usize,
    staged_children: &[usize],
    first_direct_index: usize,
    first_descriptor_index: usize,
    map_offset: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), RegionSetTermBuildRejection> {
    let child_count = pair_count
        .checked_mul(2)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    if staged_children.len() != child_count {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let map_words = pair_count
        .checked_add(3)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let key_tuple_words = if pair_count == 0 {
        0
    } else {
        pair_count
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?
    };
    let map_index = first_direct_index
        .checked_add(map_offset)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let key_tuple_index = map_index
        .checked_add(map_words)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let map_payload = pair_count
        .checked_add(2)
        .and_then(|words| u64::try_from(words).ok())
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let tuple_arity =
        u64::try_from(pair_count).map_err(|_| RegionSetTermBuildRejection::Capacity)?;
    let keys_word = if pair_count == 0 {
        ExecutionWord::empty_tuple()
    } else {
        let keys_pointer =
            destination_direct_pointer(draft.core(), DirectSpace::Young, key_tuple_index).map_err(
                |error| map_term_build_relocation_rejection(B5RelocationRejection::from(error)),
            )?;
        ExecutionWord::direct(keys_pointer, DirectKind::Boxed)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
    };
    write_relocated_direct_word(
        draft,
        DirectSpace::Young,
        map_index,
        ObjectStorageWord::header(ObjectKind::FlatMap, map_payload)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        faults,
    )
    .map_err(map_term_build_relocation_rejection)?;
    write_relocated_direct_word(
        draft,
        DirectSpace::Young,
        map_index + 1,
        ObjectStorageWord::from_raw(
            u64::try_from(pair_count).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        ),
        faults,
    )
    .map_err(map_term_build_relocation_rejection)?;
    write_relocated_direct_word(
        draft,
        DirectSpace::Young,
        map_index + 2,
        ObjectStorageWord::execution(keys_word),
        faults,
    )
    .map_err(map_term_build_relocation_rejection)?;
    if pair_count != 0 {
        write_relocated_direct_word(
            draft,
            DirectSpace::Young,
            key_tuple_index,
            ObjectStorageWord::header(ObjectKind::Tuple, tuple_arity)
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
            faults,
        )
        .map_err(map_term_build_relocation_rejection)?;
    }
    for pair in 0..pair_count {
        let key = resolve_term_build_value(
            plan,
            existing_roots,
            imported_module_literals,
            staged_children[pair * 2],
            source,
            draft.core(),
            first_direct_index,
            first_descriptor_index,
            RelocationWordLocation::Direct {
                space: DirectSpace::Young,
                index: key_tuple_index + 1 + pair,
            },
            work,
        )?;
        let value = resolve_term_build_value(
            plan,
            existing_roots,
            imported_module_literals,
            staged_children[pair * 2 + 1],
            source,
            draft.core(),
            first_direct_index,
            first_descriptor_index,
            RelocationWordLocation::Direct {
                space: DirectSpace::Young,
                index: map_index + 3 + pair,
            },
            work,
        )?;
        write_relocated_direct_word(
            draft,
            DirectSpace::Young,
            key_tuple_index + 1 + pair,
            ObjectStorageWord::execution(key),
            faults,
        )
        .map_err(map_term_build_relocation_rejection)?;
        write_relocated_direct_word(
            draft,
            DirectSpace::Young,
            map_index + 3 + pair,
            ObjectStorageWord::execution(value),
            faults,
        )
        .map_err(map_term_build_relocation_rejection)?;
    }
    if map_words.checked_add(key_tuple_words).is_none() {
        return Err(RegionSetTermBuildRejection::Capacity);
    }
    Ok(())
}

fn initialized_draft_direct_coordinate(
    draft: &B5Draft,
    reference: DirectReference,
) -> Result<(DirectSpace, usize), RegionSetTermBuildRejection> {
    if reference.kind() != DirectKind::Boxed {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let address = usize::try_from(reference.address())
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    for space in [DirectSpace::Young, DirectSpace::Old] {
        let Some(delta) = draft.core().direct(space).byte_offset(address) else {
            continue;
        };
        if !delta.is_multiple_of(size_of::<ObjectStorageWord>()) {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let index = delta / size_of::<ObjectStorageWord>();
        read_initialized_draft_direct_word(draft, space, index)?;
        return Ok((space, index));
    }
    Err(RegionSetTermBuildRejection::OwnerStorageInvariant)
}

fn read_initialized_draft_direct_word(
    draft: &B5Draft,
    space: DirectSpace,
    index: usize,
) -> Result<ObjectStorageWord, RegionSetTermBuildRejection> {
    let word = draft
        .core()
        .direct(space)
        .word(index)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    if matches!(
        word.decode_control(),
        Ok(ObjectStorageControl::Uninitialized)
    ) {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    Ok(word)
}

#[allow(
    clippy::too_many_arguments,
    reason = "one shallow tuple update keeps its exact source cohort, destination, and relocation evidence explicit"
)]
fn initialize_term_build_tuple_update(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    tuple_source: usize,
    fields: &[Option<usize>],
    first_direct_index: usize,
    first_descriptor_index: usize,
    node_offset: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), RegionSetTermBuildRejection> {
    let destination_index = first_direct_index
        .checked_add(node_offset)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let tuple_word = resolve_term_build_value(
        plan,
        existing_roots,
        imported_module_literals,
        tuple_source,
        source,
        draft.core(),
        first_direct_index,
        first_descriptor_index,
        RelocationWordLocation::Direct {
            space: DirectSpace::Young,
            index: destination_index,
        },
        work,
    )?;
    if tuple_word == ExecutionWord::empty_tuple() {
        return if fields.is_empty() {
            Ok(())
        } else {
            Err(RegionSetTermBuildRejection::TupleUpdateSource {
                expected: fields.len(),
                observed: Some(0),
            })
        };
    }
    let tuple_word_location = RelocationWordLocation::Direct {
        space: DirectSpace::Young,
        index: destination_index,
    };
    let (source_direct, literal_area_source, source_arity) = match tuple_word
        .decode()
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
    {
        DecodedExecutionWord::Direct(reference) => {
            if reference.kind() != DirectKind::Boxed {
                return Err(RegionSetTermBuildRejection::TupleUpdateSource {
                    expected: fields.len(),
                    observed: None,
                });
            }
            let (space, index) = initialized_draft_direct_coordinate(draft, reference)?;
            let header = read_initialized_draft_direct_word(draft, space, index)?
                .decode_control()
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            let ObjectStorageControl::Header(header) = header else {
                return Err(RegionSetTermBuildRejection::TupleUpdateSource {
                    expected: fields.len(),
                    observed: None,
                });
            };
            if header.kind() != ObjectKind::Tuple {
                return Err(RegionSetTermBuildRejection::TupleUpdateSource {
                    expected: fields.len(),
                    observed: None,
                });
            }
            let arity = usize::try_from(header.payload_words())
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            (Some((space, index)), None, arity)
        }
        DecodedExecutionWord::External(reference) => {
            let view = LiteralAreaObjectView::at_draft(draft, reference, tuple_word_location)
                .map_err(|rejection| match rejection {
                    B5RelocationRejection::ExternalShapeMismatch { .. } => {
                        RegionSetTermBuildRejection::TupleUpdateSource {
                            expected: fields.len(),
                            observed: None,
                        }
                    }
                    rejection => map_term_build_relocation_rejection(rejection),
                })?;
            if view.shape() != FragmentObjectShape::Tuple {
                return Err(RegionSetTermBuildRejection::TupleUpdateSource {
                    expected: fields.len(),
                    observed: None,
                });
            }
            let arity = view
                .physical_words()
                .checked_sub(1)
                .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            (None, Some(reference), arity)
        }
        _ => {
            return Err(RegionSetTermBuildRejection::TupleUpdateSource {
                expected: fields.len(),
                observed: None,
            });
        }
    };
    if source_arity != fields.len() {
        return Err(RegionSetTermBuildRejection::TupleUpdateSource {
            expected: fields.len(),
            observed: Some(source_arity),
        });
    }

    if fields.is_empty() {
        return Ok(());
    }
    let payload_words =
        u64::try_from(fields.len()).map_err(|_| RegionSetTermBuildRejection::Capacity)?;
    let header = ObjectStorageWord::header(ObjectKind::Tuple, payload_words)
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
    write_relocated_direct_word(draft, DirectSpace::Young, destination_index, header, faults)
        .map_err(map_term_build_relocation_rejection)?;
    for (offset, update) in fields.iter().copied().enumerate() {
        let field_index = destination_index
            .checked_add(offset)
            .and_then(|index| index.checked_add(1))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let word = if let Some(update) = update {
            resolve_term_build_value(
                plan,
                existing_roots,
                imported_module_literals,
                update,
                source,
                draft.core(),
                first_direct_index,
                first_descriptor_index,
                RelocationWordLocation::Direct {
                    space: DirectSpace::Young,
                    index: field_index,
                },
                work,
            )?
        } else if let Some(reference) = literal_area_source {
            let view = LiteralAreaObjectView::at_draft(draft, reference, tuple_word_location)
                .map_err(map_term_build_relocation_rejection)?;
            view.public_value_at(offset + 1, tuple_word_location)
                .map_err(map_term_build_relocation_rejection)?
                .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?
        } else {
            let (source_space, source_index) =
                source_direct.ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            read_initialized_draft_direct_word(
                draft,
                source_space,
                source_index
                    .checked_add(offset)
                    .and_then(|index| index.checked_add(1))
                    .ok_or(RegionSetTermBuildRejection::Capacity)?,
            )?
            .decode_execution()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
        };
        write_relocated_direct_word(
            draft,
            DirectSpace::Young,
            field_index,
            ObjectStorageWord::execution(word),
            faults,
        )
        .map_err(map_term_build_relocation_rejection)?;
    }
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "one fused draft keeps existing roots, imported roles, placement bases, and relocation evidence explicit"
)]
fn initialize_term_build_nodes(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &mut PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    first_direct_index: usize,
    first_descriptor_index: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    normalize_term_build_flat_atoms(plan, existing_roots, imported_module_literals)?;
    // The sole fused caller validates every payload while preparing record
    // kinds before opening this draft. Remaining nodes keep their plan guards.
    for node_index in 0..plan.nodes.len() {
        let node = &plan.nodes[node_index];
        let placement = *plan
            .node_placements
            .get(node_index)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        match node {
            TermBuildNode::Ref { identity } if identity.is_internal() => {
                local_ref::initialize_term_build_local_ref(
                    draft,
                    first_direct_index,
                    placement,
                    identity,
                    faults,
                )?;
            }
            TermBuildNode::Ref { identity } => {
                let destination_index =
                    cold_descriptor_destination(placement, first_descriptor_index)?;
                install_initial_term_build_descriptor(
                    draft,
                    destination_index,
                    ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                        identity: identity.clone(),
                    }),
                    faults,
                )?;
            }
            TermBuildNode::MagicRef { .. } => {
                let destination_index =
                    cold_descriptor_destination(placement, first_descriptor_index)?;
                let TermBuildNode::MagicRef { descriptor } = &mut plan.nodes[node_index] else {
                    unreachable!("the selected node retains its descriptor family");
                };
                let descriptor = descriptor
                    .take()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                install_initial_term_build_descriptor(
                    draft,
                    destination_index,
                    ResidentDescriptorInput::MagicRef(descriptor),
                    faults,
                )?;
            }
            TermBuildNode::Port { identity } => {
                let destination_index =
                    cold_descriptor_destination(placement, first_descriptor_index)?;
                install_initial_term_build_descriptor(
                    draft,
                    destination_index,
                    ResidentDescriptorInput::Port(ResidentPortDescriptor {
                        identity: identity.clone(),
                    }),
                    faults,
                )?;
            }
            TermBuildNode::Resource { .. } => {
                let destination_index =
                    cold_descriptor_destination(placement, first_descriptor_index)?;
                let TermBuildNode::Resource { descriptor } = &mut plan.nodes[node_index] else {
                    unreachable!("the selected node retains its descriptor family");
                };
                let descriptor = descriptor
                    .take()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                install_initial_term_build_descriptor(
                    draft,
                    destination_index,
                    ResidentDescriptorInput::Resource(descriptor),
                    faults,
                )?;
            }
            TermBuildNode::Pid { identity } => {
                if matches!(placement, TermBuildNodePlacement::LocalPid { .. }) {
                    continue;
                }
                let destination_index =
                    cold_descriptor_destination(placement, first_descriptor_index)?;
                install_initial_term_build_descriptor(
                    draft,
                    destination_index,
                    ResidentDescriptorInput::Pid(ResidentPidDescriptor {
                        identity: identity.clone(),
                    }),
                    faults,
                )?;
            }
            TermBuildNode::Fun {
                module,
                function,
                creator,
                env,
                new_uniq,
                arity,
                fun_label,
                index,
                old_index,
                old_uniq,
                carrier,
            } => {
                let TermBuildNodePlacement::Cold { ordinal } = placement else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_fun(
                    draft,
                    source,
                    plan,
                    existing_roots,
                    imported_module_literals,
                    *module,
                    *function,
                    creator.as_ref(),
                    env,
                    *new_uniq,
                    *arity,
                    *fun_label,
                    *index,
                    *old_index,
                    *old_uniq,
                    *carrier,
                    first_direct_index,
                    first_descriptor_index,
                    ordinal,
                    faults,
                    work,
                )?;
            }
            TermBuildNode::Cons { head, tail } => {
                let TermBuildNodePlacement::Direct {
                    offset,
                    kind: DirectKind::Cons,
                } = placement
                else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                let destination_index = first_direct_index
                    .checked_add(offset)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                for (offset, value) in [*head, *tail].into_iter().enumerate() {
                    let field_index = destination_index
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let word = resolve_term_build_value(
                        plan,
                        existing_roots,
                        imported_module_literals,
                        value,
                        source,
                        draft.core(),
                        first_direct_index,
                        first_descriptor_index,
                        RelocationWordLocation::Direct {
                            space: DirectSpace::Young,
                            index: field_index,
                        },
                        work,
                    )?;
                    write_relocated_direct_word(
                        draft,
                        DirectSpace::Young,
                        field_index,
                        ObjectStorageWord::execution(word),
                        faults,
                    )
                    .map_err(map_term_build_relocation_rejection)?;
                }
            }
            TermBuildNode::Tuple { fields } => {
                if fields.is_empty() && matches!(placement, TermBuildNodePlacement::EmptyTuple) {
                    continue;
                }
                let TermBuildNodePlacement::Direct {
                    offset,
                    kind: DirectKind::Boxed,
                } = placement
                else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                let destination_index = first_direct_index
                    .checked_add(offset)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let payload_words = u64::try_from(fields.len())
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                let header = ObjectStorageWord::header(ObjectKind::Tuple, payload_words)
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                write_relocated_direct_word(
                    draft,
                    DirectSpace::Young,
                    destination_index,
                    header,
                    faults,
                )
                .map_err(map_term_build_relocation_rejection)?;
                for (offset, value) in fields.iter().copied().enumerate() {
                    let field_index = destination_index
                        .checked_add(offset)
                        .and_then(|index| index.checked_add(1))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let word = resolve_term_build_value(
                        plan,
                        existing_roots,
                        imported_module_literals,
                        value,
                        source,
                        draft.core(),
                        first_direct_index,
                        first_descriptor_index,
                        RelocationWordLocation::Direct {
                            space: DirectSpace::Young,
                            index: field_index,
                        },
                        work,
                    )?;
                    write_relocated_direct_word(
                        draft,
                        DirectSpace::Young,
                        field_index,
                        ObjectStorageWord::execution(word),
                        faults,
                    )
                    .map_err(map_term_build_relocation_rejection)?;
                }
            }
            TermBuildNode::TupleUpdate {
                source: tuple_source,
                fields,
            } => {
                let offset = match placement {
                    TermBuildNodePlacement::EmptyTuple if fields.is_empty() => 0,
                    TermBuildNodePlacement::Direct {
                        offset,
                        kind: DirectKind::Boxed,
                    } => offset,
                    _ => return Err(RegionSetTermBuildRejection::OwnerStorageInvariant),
                };
                initialize_term_build_tuple_update(
                    draft,
                    source,
                    plan,
                    existing_roots,
                    imported_module_literals,
                    *tuple_source,
                    fields,
                    first_direct_index,
                    first_descriptor_index,
                    offset,
                    faults,
                    work,
                )?;
            }
            TermBuildNode::BigInt { .. } => {
                let destination_index =
                    cold_descriptor_destination(placement, first_descriptor_index)?;
                let TermBuildNode::BigInt { sign, limbs } = &mut plan.nodes[node_index] else {
                    unreachable!("the selected node retains its bigint family");
                };
                let record = ResidentDescriptorInput::BigInt(
                    ResidentBigIntDescriptor::new(*sign, core::mem::take(limbs))
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                );
                install_initial_term_build_descriptor(draft, destination_index, record, faults)?;
            }
            TermBuildNode::Float { bits } => {
                initialize_term_build_float(draft, first_direct_index, placement, *bits, faults)?;
            }
            TermBuildNode::HamtMap { children, route } => {
                let TermBuildNodePlacement::Direct {
                    offset,
                    kind: DirectKind::Boxed,
                } = placement
                else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_hamt_map(
                    draft,
                    source,
                    plan,
                    existing_roots,
                    imported_module_literals,
                    children,
                    route,
                    first_direct_index,
                    first_descriptor_index,
                    offset,
                    faults,
                    work,
                )?;
            }
            TermBuildNode::FlatMap {
                pair_count,
                children,
            } => {
                let TermBuildNodePlacement::Direct {
                    offset,
                    kind: DirectKind::Boxed,
                } = placement
                else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_flat_map(
                    draft,
                    source,
                    plan,
                    existing_roots,
                    imported_module_literals,
                    *pair_count,
                    children,
                    first_direct_index,
                    first_descriptor_index,
                    offset,
                    faults,
                    work,
                )?;
            }
            TermBuildNode::NativeRecord {
                definition,
                module,
                name,
                is_exported,
                field_names,
                fields,
                ..
            } => {
                let TermBuildNodePlacement::Cold { ordinal } = placement else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_native_record(
                    draft,
                    source,
                    plan,
                    existing_roots,
                    imported_module_literals,
                    *definition,
                    *module,
                    *name,
                    *is_exported,
                    field_names,
                    fields,
                    first_direct_index,
                    first_descriptor_index,
                    ordinal,
                    faults,
                    work,
                )?;
            }
            TermBuildNode::NativeRecordUpdate {
                source: record_source,
                module,
                name,
                is_exported,
                field_count,
                updates,
            } => {
                let TermBuildNodePlacement::Cold { ordinal } = placement else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_native_record_update(
                    draft,
                    source,
                    plan,
                    existing_roots,
                    imported_module_literals,
                    *record_source,
                    *module,
                    *name,
                    *is_exported,
                    *field_count,
                    updates,
                    first_direct_index,
                    first_descriptor_index,
                    ordinal,
                    faults,
                    work,
                )?;
            }
            TermBuildNode::MatchContext {
                source: context_source,
                expected,
                bit_position,
                bit_end,
            } => {
                let TermBuildNodePlacement::Cold { ordinal } = placement else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_match_context(
                    draft,
                    source,
                    plan,
                    existing_roots,
                    imported_module_literals,
                    *context_source,
                    expected.as_ref(),
                    *bit_position,
                    *bit_end,
                    first_direct_index,
                    first_descriptor_index,
                    ordinal,
                    faults,
                    work,
                )?;
            }
            TermBuildNode::BinaryView {
                expected,
                source: value,
                kind,
                bit_start,
                bit_len,
                is_match_context_backing,
            } => {
                let TermBuildNodePlacement::Direct { offset, .. } = placement else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                let index = first_direct_index
                    .checked_add(offset)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let mut words = term_build_binary_view_words(
                    source,
                    plan,
                    existing_roots,
                    *value,
                    expected,
                    *kind,
                    *bit_start,
                    *bit_len,
                    *is_match_context_backing,
                    work,
                )?;
                if *is_match_context_backing {
                    words[1] = ObjectStorageWord::from_raw(BINARY_WINDOW_MATCH_BACKING);
                }
                for (offset, word) in words.into_iter().enumerate() {
                    write_relocated_direct_word(
                        draft,
                        DirectSpace::Young,
                        index + offset,
                        word,
                        faults,
                    )
                    .map_err(map_term_build_relocation_rejection)?;
                }
            }
            TermBuildNode::Binary {
                kind,
                bit_start,
                bit_len,
                payload,
                source: provenance,
            } => {
                if payload.is_none() {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                }
                let kind = *kind;
                let bit_start = *bit_start;
                let bit_len = *bit_len;

                let temporary_inline = *provenance == TermBuildBinarySource::TemporaryWritable
                    && bit_len <= BINARY_INLINE_BITS_LIMIT;
                let TermBuildNodePlacement::Binary {
                    offset,
                    lease_ordinal,
                } = placement
                else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                let TermBuildNode::Binary { payload, .. } = &mut plan.nodes[node_index] else {
                    unreachable!("the selected node retains its binary family");
                };
                let payload = payload
                    .take()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                let destination_index = first_direct_index
                    .checked_add(offset)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                if let Some(lease_ordinal) = lease_ordinal {
                    let TermBuildBinaryPayload::Leased(descriptor) = payload else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    let descriptor_index = first_descriptor_index
                        .checked_add(lease_ordinal)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let active_epoch = if descriptor.writable_active {
                        descriptor.writable_epoch
                    } else {
                        0
                    };
                    install_initial_term_build_descriptor(
                        draft,
                        descriptor_index,
                        ResidentDescriptorInput::BinaryLease(descriptor),
                        faults,
                    )?;
                    let one_based_slot = descriptor_index
                        .checked_add(1)
                        .and_then(|slot| u32::try_from(slot).ok())
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let reference = ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    let mut words = [ObjectStorageWord::uninitialized(); 7];
                    let extent = if temporary_inline {
                        fresh_inline_writer_words(bit_len)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?
                    } else if active_epoch == 0 {
                        6
                    } else {
                        7
                    };
                    words[0] = ObjectStorageWord::header(kind, (extent - 1) as u64)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    words[1] = ObjectStorageWord::from_raw(if temporary_inline {
                        BINARY_WINDOW_TEMP_INLINE
                    } else if active_epoch == 0 {
                        BINARY_WINDOW_LEASED
                    } else {
                        BINARY_WINDOW_ACTIVE_WRITABLE
                    });
                    words[2] = ObjectStorageWord::from_raw(bit_len);
                    words[3] = ObjectStorageWord::from_raw(bit_start);
                    let reference_offset = if active_epoch == 0 { 4 } else { 5 };
                    if active_epoch != 0 {
                        words[4] = ObjectStorageWord::from_raw(active_epoch);
                    }
                    words[reference_offset] = ObjectStorageWord::execution(reference);
                    words[reference_offset + 1] =
                        ObjectStorageWord::from_raw(DescriptorSlotGeneration::INITIAL.get());
                    for (word_offset, word) in
                        words.into_iter().take(reference_offset + 2).enumerate()
                    {
                        write_relocated_direct_word(
                            draft,
                            DirectSpace::Young,
                            destination_index
                                .checked_add(word_offset)
                                .ok_or(RegionSetTermBuildRejection::Capacity)?,
                            word,
                            faults,
                        )
                        .map_err(map_term_build_relocation_rejection)?;
                    }
                    for word_offset in reference_offset + 2..extent {
                        write_relocated_direct_word(
                            draft,
                            DirectSpace::Young,
                            destination_index
                                .checked_add(word_offset)
                                .ok_or(RegionSetTermBuildRejection::Capacity)?,
                            ObjectStorageWord::from_raw(0),
                            faults,
                        )
                        .map_err(map_term_build_relocation_rejection)?;
                    }
                } else {
                    let TermBuildBinaryPayload::Inline(payload) = payload else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    if bit_start != 0 {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    }
                    let data_words = payload.bytes.len().div_ceil(BEAM_WORD_BYTES);
                    let header = ObjectStorageWord::header(
                        kind,
                        u64::try_from(
                            2_usize
                                .checked_add(data_words)
                                .ok_or(RegionSetTermBuildRejection::Capacity)?,
                        )
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    )
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    for (word_offset, word) in [
                        header,
                        ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE),
                        ObjectStorageWord::from_raw(bit_len),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        write_relocated_direct_word(
                            draft,
                            DirectSpace::Young,
                            destination_index
                                .checked_add(word_offset)
                                .ok_or(RegionSetTermBuildRejection::Capacity)?,
                            word,
                            faults,
                        )
                        .map_err(map_term_build_relocation_rejection)?;
                    }
                    for (data_index, chunk) in payload.bytes.chunks(BEAM_WORD_BYTES).enumerate() {
                        let mut packed = [0_u8; BEAM_WORD_BYTES];
                        packed[..chunk.len()].copy_from_slice(chunk);
                        write_relocated_direct_word(
                            draft,
                            DirectSpace::Young,
                            destination_index
                                .checked_add(3)
                                .and_then(|index| index.checked_add(data_index))
                                .ok_or(RegionSetTermBuildRejection::Capacity)?,
                            ObjectStorageWord::from_raw(u64::from_be_bytes(packed)),
                            faults,
                        )
                        .map_err(map_term_build_relocation_rejection)?;
                    }
                }
            }
        }
    }
    resolve_term_build_cohort_outputs(
        plan,
        existing_roots,
        imported_module_literals,
        source,
        draft.core(),
        first_direct_index,
        first_descriptor_index,
        work,
    )?;
    resolve_term_build_value(
        plan,
        existing_roots,
        imported_module_literals,
        plan.root,
        source,
        draft.core(),
        first_direct_index,
        first_descriptor_index,
        RelocationWordLocation::Root(existing_roots.len()),
        work,
    )
}

fn initialize_term_build_starts(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    direct_starts: &[PlannedDirectStart],
    young_capacity: usize,
    young_len: usize,
    faults: &RelocationFaultSelector,
) -> Result<(), RegionSetTermBuildRejection> {
    let bytes = if faults.has_any_fault() {
        draft.core().young.starts.len()
    } else {
        young_len.div_ceil(STARTS_PER_BYTE)
    };
    for byte_index in 0..bytes {
        let packed = pack_start_byte(byte_index, |index| {
            if index >= young_capacity {
                return Ok(None);
            }
            let shape = if index < source.descriptor.young_len {
                source
                    .start_metadata(DirectSpace::Young, index)
                    .map_err(map_term_build_relocation_rejection)?
            } else if index < young_len {
                direct_starts
                    .get(index - source.descriptor.young_len)
                    .copied()
                    .map(|start| start.metadata(draft.new_object_placement))
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?
            } else {
                DirectStartMetadata::heap(DirectStartShape::Vacant)
            };
            Ok::<_, RegionSetTermBuildRejection>(Some(shape))
        })?;
        write_relocated_start_byte(draft, DirectSpace::Young, byte_index, packed)
            .map_err(map_term_build_relocation_rejection)?;
        faults
            .check(RelocationFaultPoint::AfterYoungStartByte(byte_index + 1))
            .map_err(map_term_build_relocation_rejection)?;
    }
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "multi-source initialization keeps each plan's exact cumulative loci explicit"
)]
fn initialize_fragment_copy_objects(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    fragment: &FragmentHeapCopySource,
    plan: &mut FragmentCopyPlan,
    first_imported_direct_index: usize,
    descriptor_plan_base: usize,
    first_imported_descriptor_slot: usize,
    copy_faults: &FragmentHeapCopyFaultSelector,
    graph_words: &[(usize, BuildVec<ObjectStorageWord>)],
) -> Result<(), FragmentHeapCopyRejection> {
    let mut next_graph = 0;
    for object_index in 0..plan.objects().len() {
        let object = plan.objects()[object_index];
        if object.reused.is_some() {
            continue;
        }
        match object.placement {
            FragmentCopyPlacement::LocalPid { .. } | FragmentCopyPlacement::EmptyTuple => {}
            FragmentCopyPlacement::Direct { index, kind } => {
                if let Some((graph_object, words)) = graph_words.get(next_graph)
                    && *graph_object == object_index
                {
                    let graph = plan
                        .copied_map_graph(object_index, object.root)
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    if kind != DirectKind::Boxed
                        || index != graph.root_index
                        || words.len() != graph.physical_words
                    {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    for (offset, word) in words.iter().enumerate() {
                        let destination = graph
                            .base
                            .checked_add(offset)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        write_relocated_direct_word(
                            draft,
                            DirectSpace::Young,
                            destination,
                            *word,
                            &RelocationFaultSelector::default(),
                        )
                        .map_err(map_fragment_relocation_rejection)?;
                        copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                            destination
                                .checked_sub(source.descriptor.young_len)
                                .and_then(|index| index.checked_add(1))
                                .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        ))?;
                    }
                    next_graph += 1;
                    continue;
                }
                if object.root.shape() == FragmentObjectShape::Ref {
                    let payload = fragment_copy::fragment_local_ref(fragment, object.root)?
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    if kind != DirectKind::Boxed {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    for (offset, word) in payload
                        .object_words()
                        .map_err(|_| FragmentHeapCopyRejection::Capacity)?
                        [..payload.physical_words()]
                        .iter()
                        .copied()
                        .enumerate()
                    {
                        let destination = index
                            .checked_add(offset)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        write_relocated_direct_word(
                            draft,
                            DirectSpace::Young,
                            destination,
                            word,
                            &RelocationFaultSelector::default(),
                        )
                        .map_err(map_fragment_relocation_rejection)?;
                        copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                            destination
                                .checked_sub(source.descriptor.young_len)
                                .and_then(|index| index.checked_add(1))
                                .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        ))?;
                    }
                    continue;
                }
                if object.root.shape() == FragmentObjectShape::Float {
                    if kind != DirectKind::Boxed {
                        return Err(FragmentHeapCopyRejection::InvalidNumeric);
                    }
                    let bits = fragment_copy::fragment_float_bits(fragment, object.root)?;
                    let header = ObjectStorageWord::header(ObjectKind::Float, 1)
                        .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                    for (offset, word) in [header, ObjectStorageWord::from_raw(bits)]
                        .into_iter()
                        .enumerate()
                    {
                        let destination = index
                            .checked_add(offset)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        write_relocated_direct_word(
                            draft,
                            DirectSpace::Young,
                            destination,
                            word,
                            &RelocationFaultSelector::default(),
                        )
                        .map_err(map_fragment_relocation_rejection)?;
                        copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                            destination
                                .checked_sub(source.descriptor.young_len)
                                .and_then(|index| index.checked_add(1))
                                .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        ))?;
                    }
                    continue;
                }
                if let Some(binary) = plan.take_binary_input(object_index)? {
                    if kind != DirectKind::Boxed {
                        return Err(FragmentHeapCopyRejection::InvalidBinary);
                    }
                    initialize_fragment_binary(
                        draft,
                        index,
                        &binary,
                        object.binary_lease_slot,
                        object.initializes_binary_lease,
                        plan,
                        first_imported_direct_index,
                        descriptor_plan_base,
                        first_imported_descriptor_slot,
                        copy_faults,
                    )?;
                    continue;
                }
                let fields = fragment
                    .storage()
                    .object_fields(object.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                match kind {
                    DirectKind::Boxed => match object.root.shape() {
                        FragmentObjectShape::HamtMap => {
                            let raw = fragment
                                .storage()
                                .detach_object_words(object.root)
                                .map_err(FragmentHeapCopyRejection::Projection)?;
                            let links = fragment
                                .storage()
                                .hamt_node_children(object.root)
                                .map_err(FragmentHeapCopyRejection::Projection)?;
                            let private = fragment
                                .storage()
                                .is_private_map_allocation(object.root)
                                .map_err(FragmentHeapCopyRejection::Projection)?;
                            let controls = if private { 1 } else { 2 };
                            let expected_words = links
                                .len()
                                .checked_add(controls)
                                .and_then(|words| words.checked_add(1))
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            if raw.len() != expected_words || raw.get(1 + controls..) != Some(links)
                            {
                                return Err(FragmentHeapCopyRejection::InvalidReference);
                            }
                            let payload_words = u64::try_from(raw.len() - 1)
                                .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                            let header =
                                ObjectStorageWord::header(ObjectKind::HamtMap, payload_words)
                                    .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                            write_relocated_direct_word(
                                draft,
                                DirectSpace::Young,
                                index,
                                header,
                                &RelocationFaultSelector::default(),
                            )
                            .map_err(map_fragment_relocation_rejection)?;
                            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                                index
                                    .checked_sub(source.descriptor.young_len)
                                    .and_then(|index| index.checked_add(1))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            ))?;
                            for (offset, control) in
                                raw[1..1 + controls].iter().copied().enumerate()
                            {
                                let destination = index
                                    .checked_add(offset)
                                    .and_then(|index| index.checked_add(1))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                                write_relocated_direct_word(
                                    draft,
                                    DirectSpace::Young,
                                    destination,
                                    ObjectStorageWord::from_raw(control.raw()),
                                    &RelocationFaultSelector::default(),
                                )
                                .map_err(map_fragment_relocation_rejection)?;
                                copy_faults.check(
                                    FragmentHeapCopyFaultPoint::AfterImportedWord(
                                        destination
                                            .checked_sub(source.descriptor.young_len)
                                            .and_then(|index| index.checked_add(1))
                                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                    ),
                                )?;
                            }
                            for (offset, field) in links.iter().copied().enumerate() {
                                let word = fragment_message_field_word(
                                    fragment,
                                    plan,
                                    object_index,
                                    offset,
                                    field,
                                    draft.core(),
                                )?;
                                let destination = index
                                    .checked_add(controls)
                                    .and_then(|index| index.checked_add(1))
                                    .and_then(|index| index.checked_add(offset))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                                write_relocated_direct_word(
                                    draft,
                                    DirectSpace::Young,
                                    destination,
                                    ObjectStorageWord::execution(word),
                                    &RelocationFaultSelector::default(),
                                )
                                .map_err(map_fragment_relocation_rejection)?;
                                copy_faults.check(
                                    FragmentHeapCopyFaultPoint::AfterImportedWord(
                                        destination
                                            .checked_sub(source.descriptor.young_len)
                                            .and_then(|index| index.checked_add(1))
                                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                    ),
                                )?;
                            }
                        }
                        FragmentObjectShape::FlatMap => {
                            let pair_count = fragment
                                .storage()
                                .structural_map_projection(object.root)
                                .map_err(FragmentHeapCopyRejection::Projection)?
                                .pair_count();
                            if fields.len() != pair_count.saturating_add(1) {
                                return Err(FragmentHeapCopyRejection::InvalidReference);
                            }
                            let payload_words = fields
                                .len()
                                .checked_add(1)
                                .and_then(|words| u64::try_from(words).ok())
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            let header =
                                ObjectStorageWord::header(ObjectKind::FlatMap, payload_words)
                                    .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                            write_relocated_direct_word(
                                draft,
                                DirectSpace::Young,
                                index,
                                header,
                                &RelocationFaultSelector::default(),
                            )
                            .map_err(map_fragment_relocation_rejection)?;
                            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                                index
                                    .checked_sub(source.descriptor.young_len)
                                    .and_then(|index| index.checked_add(1))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            ))?;
                            let count_index = index
                                .checked_add(1)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            write_relocated_direct_word(
                                draft,
                                DirectSpace::Young,
                                count_index,
                                ObjectStorageWord::from_raw(
                                    u64::try_from(pair_count)
                                        .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                                ),
                                &RelocationFaultSelector::default(),
                            )
                            .map_err(map_fragment_relocation_rejection)?;
                            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                                count_index
                                    .checked_sub(source.descriptor.young_len)
                                    .and_then(|index| index.checked_add(1))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            ))?;
                            for (offset, field) in fields.iter().copied().enumerate() {
                                let word = fragment_message_field_word(
                                    fragment,
                                    plan,
                                    object_index,
                                    offset,
                                    field,
                                    draft.core(),
                                )?;
                                let destination = index
                                    .checked_add(2)
                                    .and_then(|index| index.checked_add(offset))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                                write_relocated_direct_word(
                                    draft,
                                    DirectSpace::Young,
                                    destination,
                                    ObjectStorageWord::execution(word),
                                    &RelocationFaultSelector::default(),
                                )
                                .map_err(map_fragment_relocation_rejection)?;
                                copy_faults.check(
                                    FragmentHeapCopyFaultPoint::AfterImportedWord(
                                        destination
                                            .checked_sub(source.descriptor.young_len)
                                            .and_then(|index| index.checked_add(1))
                                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                    ),
                                )?;
                            }
                        }
                        FragmentObjectShape::Tuple => {
                            let header = ObjectStorageWord::header(
                                ObjectKind::Tuple,
                                u64::try_from(fields.len())
                                    .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                            )
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                            write_relocated_direct_word(
                                draft,
                                DirectSpace::Young,
                                index,
                                header,
                                &RelocationFaultSelector::default(),
                            )
                            .map_err(map_fragment_relocation_rejection)?;
                            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                                index
                                    .checked_sub(source.descriptor.young_len)
                                    .and_then(|index| index.checked_add(1))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            ))?;
                            for (offset, field) in fields.iter().enumerate() {
                                let word = fragment_message_field_word(
                                    fragment,
                                    plan,
                                    object_index,
                                    offset,
                                    *field,
                                    draft.core(),
                                )?;
                                let destination = index
                                    .checked_add(offset)
                                    .and_then(|index| index.checked_add(1))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                                write_relocated_direct_word(
                                    draft,
                                    DirectSpace::Young,
                                    destination,
                                    ObjectStorageWord::execution(word),
                                    &RelocationFaultSelector::default(),
                                )
                                .map_err(map_fragment_relocation_rejection)?;
                                copy_faults.check(
                                    FragmentHeapCopyFaultPoint::AfterImportedWord(
                                        destination
                                            .checked_sub(source.descriptor.young_len)
                                            .and_then(|index| index.checked_add(1))
                                            .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                    ),
                                )?;
                            }
                        }
                        _ => return Err(FragmentHeapCopyRejection::InvalidReference),
                    },
                    DirectKind::Cons => {
                        for (offset, field) in fields.iter().enumerate() {
                            let word = fragment_message_field_word(
                                fragment,
                                plan,
                                object_index,
                                offset,
                                *field,
                                draft.core(),
                            )?;
                            write_relocated_direct_word(
                                draft,
                                DirectSpace::Young,
                                index + offset,
                                ObjectStorageWord::execution(word),
                                &RelocationFaultSelector::default(),
                            )
                            .map_err(map_fragment_relocation_rejection)?;
                            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                                index
                                    .checked_sub(source.descriptor.young_len)
                                    .and_then(|index| index.checked_add(offset))
                                    .and_then(|index| index.checked_add(1))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            ))?;
                        }
                    }
                }
            }
            FragmentCopyPlacement::LiteralArea {
                zero_based_slot,
                root: area_root,
            } => {
                let (origin, source_root) =
                    LiveB5Source::literal_origin_for_fragment(fragment, object.root)
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                if source_root != area_root {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                let area = fragment
                    .literal_area_for_origin(origin)
                    .filter(|area| area.contains_public_root(area_root))
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                let plan_index = zero_based_slot.checked_sub(descriptor_plan_base);
                let owns_descriptor = plan_index
                    .and_then(|index| plan.descriptor_inputs.get(index))
                    .is_some_and(Option::is_some);
                if owns_descriptor {
                    let prepared =
                        plan.take_descriptor_input(zero_based_slot, descriptor_plan_base)?;
                    let PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::LiteralArea(
                        prepared_area,
                    )) = prepared
                    else {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    };
                    if !prepared_area.same_source(area) {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    let imported_ordinal = zero_based_slot
                        .checked_sub(first_imported_descriptor_slot)
                        .and_then(|index| index.checked_add(1))
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    initialize_fragment_descriptor(
                        draft,
                        zero_based_slot,
                        imported_ordinal,
                        ResidentDescriptorInput::LiteralArea(prepared_area),
                        copy_faults,
                    )?;
                } else {
                    let slot = draft
                        .core()
                        .cold
                        .get(zero_based_slot)
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    if slot.record.kind() != DescriptorRecordKind::ResidentLiteralArea
                        || !slot.record.literal_area().same_source(area)
                    {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                }
            }
            FragmentCopyPlacement::Cold { zero_based_slot } => {
                let imported_ordinal = zero_based_slot
                    .checked_sub(first_imported_descriptor_slot)
                    .and_then(|index| index.checked_add(1))
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let prepared = plan.take_descriptor_input(zero_based_slot, descriptor_plan_base)?;
                let record = match prepared {
                    PreparedFragmentDescriptor::Resident(record) => record,
                    PreparedFragmentDescriptor::NativeRecord(mut record) => {
                        let child_count = record.source_children.len();
                        for (index, field) in record.source_children.iter().copied().enumerate() {
                            record.destination_children.push(fragment_term_word(
                                fragment,
                                plan,
                                field,
                                draft.core(),
                            )?);
                            copy_faults.check(
                                FragmentHeapCopyFaultPoint::AfterImportedNativeRecordChild {
                                    record: imported_ordinal,
                                    child: index
                                        .checked_add(1)
                                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                },
                            )?;
                        }
                        if record.destination_children.len() != child_count
                            || record.destination_children.capacity() != child_count
                        {
                            return Err(FragmentHeapCopyRejection::Allocation);
                        }
                        copy_faults.check_allocation(
                            FragmentHeapCopyFaultPoint::BeforeNativeRecordDestinationChildrenBox,
                        )?;
                        let children = finish_exact_box(record.destination_children, child_count)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        ResidentDescriptorInput::NativeRecord(
                            ResidentNativeRecordDescriptor::new(children)
                                .map_err(|_| FragmentHeapCopyRejection::InvalidNativeRecord)?,
                        )
                    }
                    PreparedFragmentDescriptor::Fun(mut fun) => {
                        let child_count = fun.source_children.len();
                        for (index, field) in fun.source_children.iter().copied().enumerate() {
                            fun.destination_children.push(fragment_term_word(
                                fragment,
                                plan,
                                field,
                                draft.core(),
                            )?);
                            copy_faults.check(
                                FragmentHeapCopyFaultPoint::AfterImportedFunChild {
                                    fun: imported_ordinal,
                                    child: index
                                        .checked_add(1)
                                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                },
                            )?;
                        }
                        if fun.destination_children.len() != child_count
                            || fun.destination_children.capacity() != child_count
                        {
                            return Err(FragmentHeapCopyRejection::Allocation);
                        }
                        copy_faults.check_allocation(
                            FragmentHeapCopyFaultPoint::BeforeFunDestinationChildrenBox,
                        )?;
                        let children = finish_exact_box(fun.destination_children, child_count)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        let descriptor = ResidentFunDescriptor {
                            module: fun.module,
                            function: fun.function,
                            creator: fun.creator,
                            children: ResidentChildren::new(children),
                            new_uniq: fun.new_uniq,
                            arity: fun.arity,
                            fun_label: fun.fun_label,
                            index: fun.index,
                            old_index: fun.old_index,
                            old_uniq: fun.old_uniq,
                            carrier: fun.carrier,
                        };
                        descriptor.validate().map_err(|_| {
                            FragmentHeapCopyRejection::Projection(
                                FragmentProjectionRejection::MalformedObject,
                            )
                        })?;
                        ResidentDescriptorInput::Fun(descriptor)
                    }
                    PreparedFragmentDescriptor::CopiedMap(_) => {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                };
                initialize_fragment_descriptor(
                    draft,
                    zero_based_slot,
                    imported_ordinal,
                    record,
                    copy_faults,
                )?;
            }
        }
    }
    if next_graph != graph_words.len() {
        return Err(FragmentHeapCopyRejection::InvalidReference);
    }
    Ok(())
}

fn initialize_multi_fragment_starts(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plans: &[FragmentCopyPlan],
    additional_starts: &[PlannedDirectStart],
    young_capacity: usize,
    young_len: usize,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    let first_imported_byte = source.descriptor.young_len / STARTS_PER_BYTE;
    let imported_end_byte = young_len
        .checked_add(STARTS_PER_BYTE - 1)
        .ok_or(FragmentHeapCopyRejection::Capacity)?
        / STARTS_PER_BYTE;
    let mut imported_starts = plans
        .iter()
        .flat_map(|plan| {
            plan.direct_starts
                .iter()
                .enumerate()
                .map(|(offset, shape)| {
                    (
                        *shape,
                        plan.private_map_starts.binary_search(&offset).is_ok(),
                    )
                })
        })
        .chain(
            additional_starts
                .iter()
                .copied()
                .map(|start| (start.shape(), start.is_private())),
        );
    let bytes = if copy_faults.has_any_fault() {
        draft.core().young.starts.len()
    } else {
        imported_end_byte
    };
    for byte_index in 0..bytes {
        let packed = pack_start_byte(byte_index, |index| {
            if index >= young_capacity {
                return Ok(None);
            }
            let shape = if index < source.descriptor.young_len {
                source
                    .start_metadata(DirectSpace::Young, index)
                    .map_err(map_fragment_relocation_rejection)?
            } else if index < young_len {
                let (shape, private_map_allocation) = imported_starts
                    .next()
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                if private_map_allocation {
                    DirectStartMetadata::private_map_allocation(shape, draft.new_object_placement)
                } else {
                    DirectStartMetadata::allocated(shape, draft.new_object_placement)
                }
            } else {
                DirectStartMetadata::heap(DirectStartShape::Vacant)
            };
            Ok::<_, FragmentHeapCopyRejection>(Some(shape))
        })?;
        write_relocated_start_byte(draft, DirectSpace::Young, byte_index, packed)
            .map_err(map_fragment_relocation_rejection)?;
        if young_len > source.descriptor.young_len
            && byte_index >= first_imported_byte
            && byte_index < imported_end_byte
        {
            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedStartByte(
                byte_index
                    .checked_sub(first_imported_byte)
                    .and_then(|index| index.checked_add(1))
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
            ))?;
        }
    }
    Ok(())
}

fn fragment_message_field_word(
    fragment: &FragmentHeapCopySource,
    plan: &FragmentCopyPlan,
    object: usize,
    field_index: usize,
    field: FragmentStorageWord,
    destination_base: &RegionSetCore,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    if let Some(child) = plan.message_child(object, field_index)? {
        return fragment_object_word(
            plan.objects()
                .get(child)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?,
            destination_base,
        );
    }
    fragment_term_word(fragment, plan, field, destination_base)
}

fn fragment_term_word(
    fragment: &FragmentHeapCopySource,
    plan: &FragmentCopyPlan,
    word: crate::FragmentStorageWord,
    destination_base: &RegionSetCore,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    match word.decode().map_err(FragmentHeapCopyRejection::Word)? {
        DecodedFragmentStorageWord::Small(value) => {
            ExecutionWord::small(value).map_err(|_| FragmentHeapCopyRejection::InvalidReference)
        }
        DecodedFragmentStorageWord::Atom(index) => {
            ExecutionWord::atom(index).map_err(|_| FragmentHeapCopyRejection::InvalidReference)
        }
        DecodedFragmentStorageWord::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
        DecodedFragmentStorageWord::Nil => Ok(ExecutionWord::nil()),
        DecodedFragmentStorageWord::Header(_) => Err(FragmentHeapCopyRejection::NonTermField),
        DecodedFragmentStorageWord::Local(reference) => {
            let root = fragment
                .storage()
                .resolve_reference(reference)
                .map_err(FragmentHeapCopyRejection::Projection)?;
            fragment_root_word(plan, root, destination_base)
        }
    }
}

fn fragment_root_word(
    plan: &FragmentCopyPlan,
    root: ResolvedFragmentRoot,
    destination_base: &RegionSetCore,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    fragment_placed_word(
        plan.reused_coordinate(root)?,
        plan.placement(root)?,
        destination_base,
    )
}

fn fragment_object_word(
    object: &PlannedFragmentObject,
    destination_base: &RegionSetCore,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    fragment_placed_word(object.reused, object.placement, destination_base)
}

fn fragment_placed_word(
    reused: Option<LiteralResidentCoordinate>,
    placement: FragmentCopyPlacement,
    destination_base: &RegionSetCore,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    if let Some(coordinate) = reused {
        return match coordinate {
            LiteralResidentCoordinate::LocalPid { id, serial } => {
                ExecutionWord::local_pid(id, serial)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
            }
            LiteralResidentCoordinate::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
            LiteralResidentCoordinate::Direct { space, index, kind } => {
                let pointer = destination_direct_pointer(destination_base, space, index)
                    .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                ExecutionWord::direct(pointer, kind)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
            }
            LiteralResidentCoordinate::Cold { kind, slot, offset } => {
                ExecutionWord::external(kind, slot, offset)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
            }
        };
    }
    match placement {
        FragmentCopyPlacement::LocalPid { id, serial } => ExecutionWord::local_pid(id, serial)
            .map_err(|_| FragmentHeapCopyRejection::InvalidReference),
        FragmentCopyPlacement::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
        FragmentCopyPlacement::Direct { index, kind } => {
            let pointer = destination_direct_pointer(destination_base, DirectSpace::Young, index)
                .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
            ExecutionWord::direct(pointer, kind)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
        }
        FragmentCopyPlacement::Cold { zero_based_slot } => {
            let one_based = u32::try_from(
                zero_based_slot
                    .checked_add(1)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
            )
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
            ExecutionWord::external(ExternalKind::Boxed, one_based, 0)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
        }
        FragmentCopyPlacement::LiteralArea {
            zero_based_slot,
            root,
        } => {
            let one_based = u32::try_from(
                zero_based_slot
                    .checked_add(1)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
            )
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
            let kind = match root.root_shape() {
                FragmentRootShape::Boxed => ExternalKind::Boxed,
                FragmentRootShape::Cons => ExternalKind::Cons,
            };
            ExecutionWord::external(kind, one_based, root.word_offset())
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
        }
    }
}

fn append_fragment_copy_roots(
    plan: &FragmentCopyPlan,
    draft: &B5Draft,
    roots: &mut Vec<ExecutionWord>,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    for index in plan.exported() {
        let object = plan
            .objects()
            .get(*index)
            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
        roots.push(fragment_object_word(object, draft.core())?);
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterExportedRoot(roots.len()))?;
    }
    Ok(())
}

fn persistent_map_pair_build_root_word(
    root: &PersistentMapPairBuildRoot,
    plans: &[FragmentCopyPlan],
    draft: &B5Draft,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    match root {
        PersistentMapPairBuildRoot::Inline(word) => Ok(*word),
        PersistentMapPairBuildRoot::Fragment { source, root } => {
            let plan = plans
                .get(*source)
                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
            let object = plan
                .exported()
                .get(*root)
                .and_then(|object| plan.objects().get(*object))
                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
            fragment_object_word(object, draft.core())
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the stopped descriptor rewrite keeps both owner loci and fault progress explicit"
)]
fn rewrite_descriptor_children(
    children: &[ExecutionWord],
    one_based_slot: NonZeroU32,
    source: &LiveB5Source<'_>,
    destination_base: &RegionSetCore,
    collection: Option<&B5CollectionPlan>,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<Box<[ExecutionWord]>, B5RelocationRejection> {
    let mut rewritten = Vec::new();
    rewritten
        .try_reserve_exact(children.len())
        .map_err(|_| B5RelocationRejection::DescriptorAllocationFailure { one_based_slot })?;
    if !has_exact_capacity(&rewritten, children.len()) {
        return Err(B5RelocationRejection::DescriptorAllocationFailure { one_based_slot });
    }
    for (index, word) in children.iter().copied().enumerate() {
        let location = RelocationWordLocation::DescriptorChild {
            one_based_slot,
            index,
        };
        rewritten.push(match collection {
            Some(collection) => source.rewrite_collected_execution_word(
                word,
                location,
                destination_base,
                collection,
                work,
            )?,
            None => source.rewrite_execution_word(word, location, destination_base, work)?,
        });
        work.interior_words_rewritten = work
            .interior_words_rewritten
            .checked_add(1)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        faults.check(RelocationFaultPoint::AfterDescriptorChildRewrite {
            one_based_slot: one_based_slot.get() as usize,
            completed: index + 1,
        })?;
    }
    finish_exact_box(rewritten, children.len())
        .map_err(|_| B5RelocationRejection::DescriptorAllocationFailure { one_based_slot })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionSetDetachCoordinate {
    LocalPid {
        id: u32,
        serial: u32,
    },
    Fragment {
        identity: crate::execution_word::UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
    },
    OriginalMap(OriginalMapAllocation),
    Direct {
        space: DirectSpace,
        index: usize,
    },
    Descriptor {
        slot_index: usize,
        slot_generation: DescriptorSlotGeneration,
        word_offset: u64,
        shape: FragmentRootShape,
    },
}

impl std::hash::Hash for RegionSetDetachCoordinate {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match self {
            Self::LocalPid { id, serial } => {
                4_u8.hash(state);
                id.hash(state);
                serial.hash(state);
            }
            Self::Fragment { identity, object } => {
                2_u8.hash(state);
                identity.hash(state);
                object.hash(state);
            }
            Self::OriginalMap(identity) => {
                3_u8.hash(state);
                identity.hash(state);
            }
            Self::Direct { space, index } => {
                0_u8.hash(state);
                space.hash(state);
                index.hash(state);
            }
            Self::Descriptor {
                slot_index,
                slot_generation,
                word_offset,
                shape,
            } => {
                1_u8.hash(state);
                slot_index.hash(state);
                slot_generation.hash(state);
                word_offset.hash(state);
                (*shape as u8).hash(state);
            }
        }
    }
}

impl RegionSetDetachCoordinate {
    fn descriptor(
        slot_index: usize,
        slot_generation: DescriptorSlotGeneration,
        reference: ExternalReference,
    ) -> Self {
        Self::Descriptor {
            slot_index,
            slot_generation,
            word_offset: reference.word_offset(),
            shape: match reference.kind() {
                ExternalKind::Boxed => FragmentRootShape::Boxed,
                ExternalKind::Cons => FragmentRootShape::Cons,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum RegionSetDetachManifestMode {
    ExternalRef { manifest_id: NonZeroU32 },
    ExternalPort { manifest_id: NonZeroU32 },
    ExternalPid { manifest_id: NonZeroU32 },
    Resource { manifest_id: NonZeroU32 },
    Magic { manifest_id: NonZeroU32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RegionSetDetachBinaryLeaseKey {
    Resident {
        slot_index: usize,
        slot_generation: DescriptorSlotGeneration,
        word_offset: u64,
    },
    Fragment {
        identity: crate::execution_word::UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
    },
}

#[derive(Clone, Copy, Debug)]
enum RegionSetDetachBinaryMode {
    Inline,
    Carrier {
        key: RegionSetDetachBinaryLeaseKey,
        manifest_id: NonZeroU32,
    },
    Alias {
        key: RegionSetDetachBinaryLeaseKey,
        carrier_ordinal: usize,
    },
}

#[derive(Clone)]
struct RegionSetDetachNode {
    copy: Option<selected_send_copy::CopyNode>,
    /// Exact source selection for this reachable object.
    ///
    /// Resident selections remain stopped-collection roots and rebuild their
    /// coordinates after collection. Original selections borrow immutable
    /// forest owners by real identity and locus; they require no heap remap.
    selection: RegionSetDetachSelection,
    source_path: RegionSetDetachSourcePath,
    coordinate: RegionSetDetachCoordinate,
    shape: FragmentObjectShape,
    source_span: usize,
    field_count: usize,
    fragment_span: usize,
    offset: WordOffset,
    binary: Option<RegionSetDetachBinaryMode>,
    manifest: Option<RegionSetDetachManifestMode>,
}

/// First-discovery relation used to reselect source words after collection.
/// Parent ordinals make refresh linear in the cohort without copying a full
/// root-to-node path into every node.
#[derive(Clone, Copy)]
enum RegionSetDetachSourcePath {
    Root(usize),
    Field { parent: usize, index: usize },
}

// Private traversal controls retain the admitting allocation origin through
// refresh, semantic materialization, seal, and cancellation. Payload owners
// and supplied root containers keep their existing ownership.
type DetachMap<K, V> = hashbrown::HashMap<K, V, CoordinateHashState, OriginAllocator>;
type DetachCarrierIntoIter =
    hashbrown::hash_map::IntoIter<RegionSetDetachBinaryLeaseKey, usize, OriginAllocator>;

/// Hasher for traversal indexes keyed by heap coordinates and slot numbers.
///
/// These keys come from the traversed graph's own positions, not from an
/// external namespace, so the map needs a cheap multiplicative mix and not
/// SipHash's collision resistance. A message copy builds one such index per
/// send, and the keyed hash was a measurable share of the copy.
#[derive(Clone, Copy, Default)]
struct CoordinateHashState;

struct CoordinateHasher(u64);

impl std::hash::BuildHasher for CoordinateHashState {
    type Hasher = CoordinateHasher;

    fn build_hasher(&self) -> CoordinateHasher {
        CoordinateHasher(0)
    }
}

impl CoordinateHasher {
    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl std::hash::Hasher for CoordinateHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.mix(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.mix(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.mix(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.mix(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.mix(value as u64);
    }
}

struct RegionSetDetachTraversal {
    copy: Option<SelectedSendCopyObservation>,
    /// A new persistent-term area copies literals rather than retaining
    /// their old module or table-value qualification.
    copy_literals: bool,
    root_cursor: usize,
    root_count: usize,
    work: BuildVec<RegionSetDetachWorkItem>,
    nodes: BuildVec<RegionSetDetachNode>,
    resident_roots: usize,
    refresh: Option<RegionSetDetachRefresh>,
    index: DetachMap<RegionSetDetachCoordinate, usize>,
    binary_carriers: DetachMap<RegionSetDetachBinaryLeaseKey, usize>,
    manifest_lease_count: usize,
    next_word_offset: usize,
    work_peak_len: usize,
    work_capacity: usize,
}

enum RegionSetDetachWorkItem {
    Fields { parent: usize, next: usize },
}

#[derive(Clone, Copy)]
enum RegionSetDetachRootSet<'roots> {
    Resident(&'roots [ExecutionWord]),
    Selected(&'roots [RegionSetDetachSelection]),
}

impl RegionSetDetachRootSet<'_> {
    fn len(self) -> usize {
        match self {
            Self::Resident(roots) => roots.len(),
            Self::Selected(roots) => roots.len(),
        }
    }

    fn get(self, index: usize) -> Option<RegionSetDetachSelection> {
        match self {
            Self::Resident(roots) => roots
                .get(index)
                .copied()
                .map(RegionSetDetachSelection::Resident),
            Self::Selected(roots) => roots.get(index).copied(),
        }
    }
}

struct RegionSetDetachRefresh {
    observed: RegionRootScanIdentity,
    cursor: usize,
    alias_cursor: usize,
    index: DetachMap<RegionSetDetachCoordinate, usize>,
    binary_carriers: DetachMap<RegionSetDetachBinaryLeaseKey, usize>,
}

/// One status from a bounded Fragment detach session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetFragmentDetachProgress {
    Pending,
    Ready,
}

/// Physical work completed by one detach step, including a failed step.
#[doc(hidden)]
pub struct RegionSetFragmentDetachStep<T = RegionSetFragmentDetachProgress> {
    pub work_performed: usize,
    pub result: Result<T, RegionSetFragmentDetachRejection>,
}

/// Why the immutable root publication phase could not start.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetFragmentDetachPreparationFailure {
    /// Sealing or carrier-relation preparation rejected before publication.
    Detach(RegionSetFragmentDetachRejection),
    /// Shared-root lifecycle or root-vector admission was refused.
    Publication(OwnedTermPublicationRejection),
}

/// Move-only detach transaction retained between bounded source and output steps.
///
/// Every live source execution word remains in this opaque owner until sealing
/// consumes it. Callers expose those words to stopped collection only through
/// [`Self::visit_roots_mut`]. No Fragment manifest is published by a progress
/// step.
#[doc(hidden)]
#[must_use = "a resumable session must resume, transfer, or retire"]
pub struct RegionSetFragmentDetachSessionIn<C: PinCustody> {
    core: ControlBox<[RegionSetFragmentDetachCore; 1], OriginAllocator>,
    _custody: PhantomData<C>,
}

/// Private operation storage shared by seated, transferred and cancelled custody.
struct RegionSetFragmentDetachCore {
    original: Option<SelectedOwnedSendState>,
    identity: RegionRootScanIdentity,
    roots: Vec<ExecutionWord>,
    completion: RegionSetFragmentDetachCompletion,
    traversal: Option<RegionSetDetachTraversal>,
    output: Option<RegionSetDetachOutputPreparation>,
    prepared_output: Option<RegionSetDetachPreparedSource>,
    seal_storage: Option<FragmentStorageSealSessionStorage>,
    backing_preparation: Option<FragmentBackingPreparationSession>,
    proof_parts: Option<FragmentProofParts>,
    manifest_preparation: Option<FragmentDetachManifestPreparation>,
    manifest: Option<LocalFragmentManifest>,
    local_preparation: Option<FragmentLocalPreparationSession>,
    pending_building_retirement: Option<LocalFragmentBuildingRetirement>,
    origin_install_storage: Option<FragmentDetachedOriginsPreparationStorage>,
    pending_unique_fragment: Option<SealedUniqueFragment>,
    structural_report: Option<StructuralFragmentSealReport>,
    retained_structural: Option<(u64, u64)>,
    publication_report: Option<RegionSetFragmentDetachReport>,
    publication: Option<RegionSetFragmentDetachPublication>,
    output_refresh: Option<RegionSetDetachOutputRefresh>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionSetFragmentDetachCompletion {
    UniqueFragment,
    OwnedRootGroup,
    SelectedOwned,
}

struct RegionSetDetachPreparedSource {
    traversal: RegionSetDetachTraversal,
    manifest_entries:
        Option<super::super::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    literal_origins: Option<BuildBox<DetachedModuleLiteralOrigin>>,
    active_writable_carriers: Box<[usize]>,
    accounting: RegionSetDetachOutputAccounting,
}

struct RegionSetDetachOutputRefresh {
    observed: RegionRootScanIdentity,
    phase: RegionSetDetachOutputRefreshPhase,
    batch: usize,
    cursor: usize,
    alias_batch: usize,
    alias_cursor: usize,
    carrier_batch: usize,
    carrier_cursor: usize,
    carrier_preferences: [Vec<usize>; 2],
    carrier_entries: [Option<DetachCarrierIntoIter>; 2],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RegionSetDetachOutputRefreshPhase {
    CaptureCarriers,
    Nodes,
    Carriers,
    Aliases,
}

#[doc(hidden)]
pub type RegionSetFragmentDetachSession = RegionSetFragmentDetachSessionIn<Seated>;

/// Inert custody of the unchanged detach transaction and its original roots.
/// Moving this value grants no projection or root remapping authority.
#[doc(hidden)]
pub type RegionSetFragmentDetachSessionTransfer = RegionSetFragmentDetachSessionIn<Detached>;

/// Prepared immutable roots paired with the refreshed source carrier relation.
#[doc(hidden)]
#[must_use = "finish the prepared cohort and pin, or retire the publication"]
pub struct RegionSetFragmentDetachPublication {
    identity: RegionRootScanIdentity,
    refresh_identity: Option<RegionRootScanIdentity>,
    refresh_cursor: usize,
    roots: Vec<ExecutionWord>,
    traversal: RegionSetDetachTraversal,
    active_carriers: Box<[usize]>,
    active_slots: Vec<usize>,
    active_carrier_cursor: usize,
    root_preparation: Option<OwnedTermRootGroupPreparation>,
    root_group: Option<OwnedTermRootGroup>,
    root_group_prepared: bool,
    unique_fragment: Option<SealedUniqueFragment>,
    report: RegionSetFragmentDetachReport,
}

impl RegionSetFragmentDetachPublication {
    /// Move the completed selected-send observation beside the owned output.
    /// This acquires no literal claims and does not authorize publication.
    #[doc(hidden)]
    pub fn take_selected_send_copy_observation(&mut self) -> Option<SelectedSendCopyObservation> {
        self.traversal.copy.take()
    }

    /// Visit source roots retained while the immutable output is prepared.
    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ExecutionWord),
    ) {
        for root in &mut self.roots {
            visit(root);
        }
        for node in &mut self.traversal.nodes {
            if let Some(word) = node.selection.resident_word_mut() {
                visit(word);
            }
        }
    }

    /// Exact source-root count exposed during immutable publication.
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.roots.len() + self.traversal.resident_roots
    }

    /// Publish one immutable root capability.
    ///
    /// # Errors
    ///
    /// Returns a publication rejection if sharing, root resolution, or
    /// publication accounting fails. The partial preparation retains custody.
    pub fn advance_owned_root_publication(
        &mut self,
    ) -> Result<bool, OwnedTermPublicationRejection> {
        if self.root_group_prepared {
            return Ok(true);
        }
        if self.root_preparation.is_none() {
            let unique =
                self.unique_fragment
                    .take()
                    .ok_or(OwnedTermPublicationRejection::Roots(
                        SharedRootPublicationRejection::InvalidRoot,
                    ))?;
            match unique.prepare_owned_roots_recoverable() {
                Ok(preparation) => self.root_preparation = Some(preparation),
                Err((unique, rejection)) => {
                    self.unique_fragment = Some(unique);
                    return Err(rejection);
                }
            }
            return Ok(false);
        }
        let preparation =
            self.root_preparation
                .as_mut()
                .ok_or(OwnedTermPublicationRejection::Roots(
                    SharedRootPublicationRejection::InvalidRoot,
                ))?;
        if !preparation
            .advance_one()
            .map_err(OwnedTermPublicationRejection::Roots)?
        {
            return Ok(false);
        }
        self.root_group = Some(
            self.root_preparation
                .take()
                .and_then(OwnedTermRootGroupPreparation::finish)
                .ok_or(OwnedTermPublicationRejection::Roots(
                    SharedRootPublicationRejection::InvalidRoot,
                ))?,
        );
        self.root_group_prepared = true;
        Ok(true)
    }

    /// Requalify one writable source carrier before the atomic pin tail.
    ///
    /// # Errors
    ///
    /// Returns a detach rejection if the retained source relation no longer
    /// resolves to the expected writable binary carrier.
    pub fn advance_writable_carrier_preparation(
        &mut self,
        owner: &RegionSetOwner,
    ) -> Result<bool, RegionSetFragmentDetachRejection> {
        if self.active_carrier_cursor == self.active_carriers.len() {
            return Ok(true);
        }
        let ordinal = self.active_carriers[self.active_carrier_cursor];
        let node = self
            .traversal
            .nodes
            .get(ordinal)
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let Some(RegionSetDetachBinaryMode::Carrier {
            key:
                RegionSetDetachBinaryLeaseKey::Resident {
                    slot_index,
                    slot_generation,
                    word_offset: 0,
                },
            ..
        }) = node.binary
        else {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        };
        let source = LiveB5Source::open_region_set_detach(owner)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let (slot, plan, _) = source
            .record_pointer(slot_index)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        if slot.generation != slot_generation
            || plan.kind != DescriptorRecordKind::ResidentBinaryLease
        {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        owner.validate_active_writable_slots(&[slot_index])?;
        self.active_slots.push(slot_index);
        self.active_carrier_cursor += 1;
        Ok(self.active_carrier_cursor == self.active_carriers.len())
    }

    /// Move the complete published root group into its ordered iterator.
    #[must_use]
    pub fn take_owned_roots(&mut self) -> Option<OwnedTermIter> {
        self.root_group.take().map(OwnedTermRootGroup::into_terms)
    }

    /// Requalify one source node after collection while retaining output work.
    pub fn refresh_one_after_collection(
        &mut self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> RegionSetFragmentDetachStep {
        let mut work_performed = 0usize;
        let result = (|| {
            let observed = owner
                .root_scan_identity(lease)
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            if self.refresh_identity.is_none() && self.identity.same_publication(&observed) {
                return Ok(RegionSetFragmentDetachProgress::Ready);
            }
            if self
                .refresh_identity
                .as_ref()
                .is_none_or(|refresh| !refresh.same_publication(&observed))
            {
                self.refresh_identity = Some(observed.clone());
                self.refresh_cursor = 0;
                self.active_slots.clear();
                self.active_carrier_cursor = 0;
            }
            if self.traversal.nodes.is_empty() {
                self.identity = observed;
                self.refresh_identity = None;
                return Ok(RegionSetFragmentDetachProgress::Ready);
            }
            if self.refresh_cursor == self.traversal.nodes.len() {
                self.identity = observed;
                self.refresh_identity = None;
                self.active_carrier_cursor = self.active_slots.len();
                return Ok(RegionSetFragmentDetachProgress::Ready);
            }

            work_performed = 1;
            let source = LiveB5Source::open_region_set_detach(owner)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let ordinal = self.refresh_cursor;
            refresh_detach_node_after_collection(
                &source,
                &self.roots,
                &mut self.traversal.nodes,
                ordinal,
            )?;
            let node = &self.traversal.nodes[ordinal];
            if self.active_carriers.get(self.active_slots.len()).copied() == Some(ordinal) {
                let Some(RegionSetDetachBinaryMode::Carrier {
                    key: RegionSetDetachBinaryLeaseKey::Resident { slot_index, .. },
                    ..
                }) = node.binary
                else {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                };
                self.active_slots.push(slot_index);
            }
            self.refresh_cursor += 1;
            if self.refresh_cursor == self.traversal.nodes.len() {
                self.identity = observed;
                self.refresh_identity = None;
                self.active_carrier_cursor = self.active_slots.len();
                Ok(RegionSetFragmentDetachProgress::Ready)
            } else {
                Ok(RegionSetFragmentDetachProgress::Pending)
            }
        })();
        RegionSetFragmentDetachStep {
            work_performed,
            result,
        }
    }
}

/// Allocation-free conversion receipt for the original owner publication.
/// This grants no root or heap authority and contains no session buffers.
#[doc(hidden)]
pub struct RegionSetFragmentDetachSessionStorage<D: PinCustody> {
    identity: RegionRootScanIdentity,
    _custody: PhantomData<D>,
}

#[doc(hidden)]
pub type RegionSetFragmentDetachSessionOwnerTransferStorage =
    RegionSetFragmentDetachSessionStorage<Detached>;
#[doc(hidden)]
pub type RegionSetFragmentDetachSessionOwnerRestoreStorage =
    RegionSetFragmentDetachSessionStorage<Seated>;

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<RegionSetFragmentDetachSessionTransfer>();
};

/// Inert owners withdrawn from a cancelled detach transaction.
///
/// This carrier cannot resolve a source, visit roots, retain an execution
/// seat, or resume the transaction. Partial owners remain here until
/// post-loan retirement.
#[doc(hidden)]
pub struct RegionSetFragmentDetachCancellation {
    core: ControlBox<[RegionSetFragmentDetachCore; 1], OriginAllocator>,
}

#[derive(Clone, Copy)]
struct RegionSetDetachDirectPlan {
    shape: FragmentObjectShape,
    source_span: usize,
    fragment_span: usize,
    field_count: usize,
    binary_window: Option<ValidatedBinaryWindow>,
}

struct RegionSetDetachDescriptorPlan {
    shape: FragmentObjectShape,
    fragment_span: usize,
    manifest: Option<RegionSetDetachManifestMode>,
    field_count: usize,
}

fn detach_descriptor_plan(
    source: &LiveB5Source<'_>,
    reference: ExternalReference,
    location: RelocationWordLocation,
    slot_index: usize,
    slot_generation: DescriptorSlotGeneration,
    manifest_lease_count: &mut usize,
) -> Result<RegionSetDetachDescriptorPlan, RegionSetFragmentDetachRejection> {
    let (slot, plan, record) = source
        .record_pointer(slot_index)
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    if slot.generation != slot_generation {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    match plan.kind {
        DescriptorRecordKind::Vacant => {
            Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
        }
        DescriptorRecordKind::ResidentBigInt => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized BigInt descriptor for the lifetime of `source`.
            let descriptor = record.big_int();
            descriptor
                .validate()
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::BigInt,
                fragment_span: descriptor
                    .limbs
                    .len()
                    .checked_add(2)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                manifest: None,
                field_count: 0,
            })
        }
        DescriptorRecordKind::ResidentRef => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized ordinary Ref descriptor for the lifetime of `source`.
            let descriptor = record.reference();
            let local = descriptor
                .identity
                .internal_domain()
                .is_some_and(|vm| source.marker().belongs_to_vm(vm));
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::Ref,
                fragment_span: if local {
                    descriptor
                        .identity
                        .ids()
                        .len()
                        .checked_add(1)
                        .ok_or(RegionSetFragmentDetachRejection::Capacity)?
                } else {
                    3
                },
                manifest: if local {
                    None
                } else {
                    Some(RegionSetDetachManifestMode::ExternalRef {
                        manifest_id: next_detach_manifest_id(manifest_lease_count)?,
                    })
                },
                field_count: 0,
            })
        }
        DescriptorRecordKind::ResidentPort => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized Port descriptor for the lifetime of `source`.
            let descriptor = record.port();
            let local = descriptor
                .identity
                .internal_domain()
                .is_some_and(|vm| source.marker().belongs_to_vm(vm));
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::Port,
                fragment_span: if local { 2 } else { 3 },
                manifest: if local {
                    None
                } else {
                    Some(RegionSetDetachManifestMode::ExternalPort {
                        manifest_id: next_detach_manifest_id(manifest_lease_count)?,
                    })
                },
                field_count: 0,
            })
        }
        DescriptorRecordKind::ResidentPid => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized Pid descriptor for the lifetime of `source`.
            let descriptor = record.pid();
            let local = descriptor
                .identity
                .internal_domain()
                .is_some_and(|vm| source.marker().belongs_to_vm(vm));
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::Pid,
                fragment_span: 3,
                manifest: if local {
                    None
                } else {
                    Some(RegionSetDetachManifestMode::ExternalPid {
                        manifest_id: next_detach_manifest_id(manifest_lease_count)?,
                    })
                },
                field_count: 0,
            })
        }
        DescriptorRecordKind::ResidentMagicRef => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized MagicRef descriptor for the lifetime of `source`.
            let descriptor = record.magic_ref();
            descriptor
                .validate_marker(source.marker())
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::MagicRef,
                fragment_span: 2,
                manifest: Some(RegionSetDetachManifestMode::Magic {
                    manifest_id: next_detach_manifest_id(manifest_lease_count)?,
                }),
                field_count: 0,
            })
        }
        DescriptorRecordKind::ResidentResource => Ok(RegionSetDetachDescriptorPlan {
            shape: FragmentObjectShape::Resource,
            fragment_span: 2,
            manifest: Some(RegionSetDetachManifestMode::Resource {
                manifest_id: next_detach_manifest_id(manifest_lease_count)?,
            }),
            field_count: 0,
        }),
        DescriptorRecordKind::ResidentFun => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized dormant Fun descriptor for the lifetime of `source`.
            let descriptor = record.fun();
            descriptor
                .validate_marker(source.marker())
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::Fun,
                fragment_span: descriptor
                    .children
                    .len()
                    .checked_add(FRAGMENT_FUN_METADATA_WORDS + 1)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                manifest: None,
                field_count: descriptor.children.len(),
            })
        }
        DescriptorRecordKind::ResidentNativeRecord => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized NativeRecord descriptor for the lifetime of `source`.
            let descriptor = record.native_record();
            descriptor
                .validate()
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::NativeRecord,
                fragment_span: descriptor
                    .children
                    .len()
                    .checked_add(1)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                manifest: None,
                field_count: descriptor.children.len(),
            })
        }
        DescriptorRecordKind::ResidentBinaryLease => Err(
            RegionSetFragmentDetachRejection::UnsupportedFamily(TermFamily::Binary),
        ),
        DescriptorRecordKind::ResidentMatchContext => Err(
            RegionSetFragmentDetachRejection::UnsupportedFamily(TermFamily::MatchContext),
        ),
        DescriptorRecordKind::ResidentLiteralArea => {
            let view = LiteralAreaObjectView::at(source, reference, location)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let shape = view.shape();
            let span = view.physical_words();
            let area = view.area();
            let root = view.root();
            let manifest = match shape {
                FragmentObjectShape::Resource => {
                    area.joined_resource_identity(root)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    Some(RegionSetDetachManifestMode::Resource {
                        manifest_id: next_detach_manifest_id(manifest_lease_count)?,
                    })
                }
                FragmentObjectShape::MagicRef => {
                    area.joined_local_magic_identity(root)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    Some(RegionSetDetachManifestMode::Magic {
                        manifest_id: next_detach_manifest_id(manifest_lease_count)?,
                    })
                }
                FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid
                    if area
                        .joined_external_identity_semantic(root)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                        .is_some() =>
                {
                    let manifest_id = next_detach_manifest_id(manifest_lease_count)?;
                    Some(match shape {
                        FragmentObjectShape::Ref => {
                            RegionSetDetachManifestMode::ExternalRef { manifest_id }
                        }
                        FragmentObjectShape::Port => {
                            RegionSetDetachManifestMode::ExternalPort { manifest_id }
                        }
                        FragmentObjectShape::Pid => {
                            RegionSetDetachManifestMode::ExternalPid { manifest_id }
                        }
                        _ => {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        }
                    })
                }
                _ => None,
            };
            let field_count = match shape {
                FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
                    let kind = LiteralAreaMapAllocationView::public_value_kind(
                        source, reference, location,
                    )
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    let _ = LiteralAreaMapAllocationView::at(source, reference, kind, location)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    match kind {
                        DirectMapAllocationKind::FlatMap { pair_count } => pair_count
                            .checked_add(1)
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                        DirectMapAllocationKind::HamtHead { bitmap, .. } => {
                            bitmap.count_ones() as usize
                        }
                        _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                    }
                }
                FragmentObjectShape::Cons => 2,
                FragmentObjectShape::Tuple | FragmentObjectShape::NativeRecord => span
                    .checked_sub(1)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                FragmentObjectShape::Fun => span
                    .checked_sub(1 + FRAGMENT_FUN_METADATA_WORDS)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                FragmentObjectShape::Float
                | FragmentObjectShape::BigInt
                | FragmentObjectShape::Ref
                | FragmentObjectShape::Port
                | FragmentObjectShape::Pid
                | FragmentObjectShape::Binary
                | FragmentObjectShape::BitBinary
                | FragmentObjectShape::Resource
                | FragmentObjectShape::MagicRef => 0,
            };
            Ok(RegionSetDetachDescriptorPlan {
                shape,
                fragment_span: span,
                manifest,
                field_count,
            })
        }
    }
}

fn trace_resident_detach_cohort(
    allocator: OriginAllocator,
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    faults: RegionSetFragmentDetachFaultSelector,
    copy_literals: bool,
) -> Result<RegionSetDetachTraversal, RegionSetFragmentDetachRejection> {
    trace_region_set_detach_source(
        allocator,
        RegionSetDetachSource::Resident(source),
        RegionSetDetachRootSet::Resident(roots),
        faults,
        copy_literals,
    )
}

fn new_region_set_detach_traversal(
    allocator: OriginAllocator,
    root_count: usize,
    copy_literals: bool,
) -> RegionSetDetachTraversal {
    let work = BuildVec::new_in(allocator.clone());
    let nodes = BuildVec::new_in(allocator.clone());
    let index = DetachMap::with_hasher_in(Default::default(), allocator.clone());
    let binary_carriers = DetachMap::with_hasher_in(Default::default(), allocator.clone());
    RegionSetDetachTraversal {
        copy: None,
        copy_literals,
        root_cursor: 0,
        root_count,
        work,
        nodes,
        resident_roots: 0,
        refresh: None,
        index,
        binary_carriers,
        manifest_lease_count: 0,
        next_word_offset: 0,
        work_peak_len: 0,
        work_capacity: 0,
    }
}

fn region_set_detach_traversal_complete(traversal: &RegionSetDetachTraversal) -> bool {
    traversal.root_cursor == traversal.root_count && traversal.work.is_empty()
}

fn trace_region_set_detach_source(
    allocator: OriginAllocator,
    source_view: RegionSetDetachSource<'_, '_>,
    roots: RegionSetDetachRootSet<'_>,
    faults: RegionSetFragmentDetachFaultSelector,
    copy_literals: bool,
) -> Result<RegionSetDetachTraversal, RegionSetFragmentDetachRejection> {
    let mut traversal = new_region_set_detach_traversal(allocator, roots.len(), copy_literals);
    while advance_region_set_detach_traversal(source_view, roots, &mut traversal, faults)? {}
    Ok(traversal)
}

/// Visit one root or one source field. Work items retain node ordinals and field
/// indexes so collection refresh can resolve the source through current parents.
fn advance_region_set_detach_traversal(
    source_view: RegionSetDetachSource<'_, '_>,
    roots: RegionSetDetachRootSet<'_>,
    traversal: &mut RegionSetDetachTraversal,
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<bool, RegionSetFragmentDetachRejection> {
    let (selection, location, source_path) =
        if let Some(RegionSetDetachWorkItem::Fields { parent, next }) = traversal.work.pop() {
            let parent_node = traversal
                .nodes
                .get(parent)
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            if next == parent_node.field_count && traversal.copy.is_some() {
                let path = parent_node.source_path;
                let mut subtotal = parent_node
                    .copy
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                subtotal.complete = true;
                traversal.nodes[parent].copy = Some(subtotal);
                selected_send_copy::add_occurrence(traversal, path, subtotal)?;
                return Ok(true);
            }
            if next >= parent_node.field_count {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            if next + 1 < parent_node.field_count || traversal.copy.is_some() {
                reserve_detach_vec(
                    &mut traversal.work,
                    1,
                    faults,
                    RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                )?;
                traversal.work.push(RegionSetDetachWorkItem::Fields {
                    parent,
                    next: next + 1,
                });
            }
            let (selection, location) = source_view.field(parent_node, next)?;
            (
                selection,
                location,
                RegionSetDetachSourcePath::Field {
                    parent,
                    index: next,
                },
            )
        } else if traversal.root_cursor < roots.len() {
            let root_index = traversal.root_cursor;
            traversal.root_cursor += 1;
            (
                roots
                    .get(root_index)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                RelocationWordLocation::Root(root_index),
                RegionSetDetachSourcePath::Root(root_index),
            )
        } else {
            traversal.work_capacity = traversal.work.capacity();
            return Ok(false);
        };

    let Some(coordinate) = source_view.coordinate(selection, location)? else {
        traversal.work_peak_len = traversal.work_peak_len.max(traversal.work.len());
        traversal.work_capacity = traversal.work.capacity();
        return Ok(true);
    };
    if let Some(ordinal) = traversal.index.get(&coordinate).copied() {
        if !matches!(selection, RegionSetDetachSelection::Resident(_)) {
            let inherited = match selection {
                RegionSetDetachSelection::Fragment {
                    inherited_literal, ..
                }
                | RegionSetDetachSelection::OriginalMap {
                    inherited_literal, ..
                } => inherited_literal,
                _ => false,
            };
            if inherited {
                match &mut traversal.nodes[ordinal].selection {
                    RegionSetDetachSelection::Fragment {
                        inherited_literal, ..
                    }
                    | RegionSetDetachSelection::OriginalMap {
                        inherited_literal, ..
                    } => *inherited_literal = true,
                    _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                }
            }
        }
        if let Some(subtotal) = traversal.nodes[ordinal].copy {
            selected_send_copy::add_occurrence(traversal, source_path, subtotal)?;
        }
        traversal.work_peak_len = traversal.work_peak_len.max(traversal.work.len());
        traversal.work_capacity = traversal.work.capacity();
        return Ok(true);
    }

    let ordinal = traversal.nodes.len();
    let (shape, source_span, fragment_span, field_count, manifest, binary_key) = match selection {
        RegionSetDetachSelection::Resident(word) => {
            let RegionSetDetachSource::Resident(source) = source_view else {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            };
            match word
                .decode()
                .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?
            {
                DecodedExecutionWord::LocalPid { .. } => {
                    (FragmentObjectShape::Pid, 0, 3, 0, None, None)
                }
                DecodedExecutionWord::External(reference) => {
                    source
                        .validate_external(reference, location)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    let slot_index = usize::try_from(reference.owner_slot() - 1)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    let (slot, record_plan, _record) = source
                        .record_pointer(slot_index)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    let descriptor = detach_descriptor_plan(
                        source,
                        reference,
                        location,
                        slot_index,
                        slot.generation,
                        &mut traversal.manifest_lease_count,
                    )?;
                    let binary_key = if record_plan.kind
                        == DescriptorRecordKind::ResidentLiteralArea
                        && matches!(
                            descriptor.shape,
                            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                        ) {
                        let (_, area) = source
                            .literal_area_binding(reference, location)
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        let root = area
                            .resolve_external_root(reference)
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        let original = area
                            .select_internal_root(root)
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        match original.joined_binary_projection(root).map_err(|_| {
                                RegionSetFragmentDetachRejection::OwnerStorageInvariant
                            })? {
                                crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection::Inline { .. } => None,
                                crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection::Leased { carrier, .. } => {
                                    Some(RegionSetDetachBinaryLeaseKey::Fragment {
                                        identity: original.fragment_identity_for_literal_reuse(),
                                        object: carrier,
                                    })
                                }
                            }
                    } else {
                        None
                    };
                    (
                        descriptor.shape,
                        if matches!(
                            descriptor.shape,
                            FragmentObjectShape::Cons | FragmentObjectShape::Tuple
                        ) {
                            descriptor.fragment_span
                        } else {
                            0
                        },
                        descriptor.fragment_span,
                        descriptor.field_count,
                        descriptor.manifest,
                        binary_key,
                    )
                }
                DecodedExecutionWord::Direct(reference) => {
                    let (space, source_index, _) = source
                        .direct_coordinate(reference, location)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    let direct = detach_direct_plan(source, space, source_index)?;
                    let binary_key =
                        direct
                            .binary_window
                            .and_then(|window| window.lease)
                            .map(|lease| RegionSetDetachBinaryLeaseKey::Resident {
                                slot_index: lease.slot_index,
                                slot_generation: lease.slot_generation,
                                word_offset: 0,
                            });
                    (
                        direct.shape,
                        direct.source_span,
                        direct.fragment_span,
                        direct.field_count,
                        None,
                        binary_key,
                    )
                }
                DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::EmptyTuple
                | DecodedExecutionWord::Nil
                | DecodedExecutionWord::NonValue => {
                    traversal.work_peak_len = traversal.work_peak_len.max(traversal.work.len());
                    traversal.work_capacity = traversal.work.capacity();
                    return Ok(true);
                }
            }
        }
        _ => {
            let plan = match selection {
                RegionSetDetachSelection::PrivateMap(link) => {
                    let RegionSetDetachSource::Resident(source) = source_view else {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    };
                    detach_private_map_plan(source, link)?
                }
                _ => source_view.original_plan(selection, &mut traversal.manifest_lease_count)?,
            };
            let binary_key = if matches!(
                plan.shape,
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
            ) {
                source_view.original_binary_key(selection)?
            } else {
                None
            };
            (
                plan.shape,
                plan.fragment_span,
                plan.fragment_span,
                plan.field_count,
                plan.manifest,
                binary_key,
            )
        }
    };

    reserve_detach_vec(
        &mut traversal.nodes,
        1,
        faults,
        RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
    )?;
    if traversal.index.capacity() == traversal.index.len() {
        faults.check(RegionSetFragmentDetachFaultPoint::ReachableIndexAllocation)?;
        traversal
            .index
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    }
    let offset = WordOffset::new(
        u64::try_from(traversal.next_word_offset)
            .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
    )
    .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?;
    let is_binary = matches!(
        shape,
        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
    );
    let binary = detach_binary_mode(
        is_binary,
        binary_key,
        ordinal,
        &mut traversal.binary_carriers,
        &mut traversal.manifest_lease_count,
        faults,
    )?;
    traversal.resident_roots += usize::from(selection.resident_word().is_ok());
    let mut node = RegionSetDetachNode {
        copy: None,
        selection,
        source_path,
        coordinate,
        shape,
        source_span,
        field_count,
        fragment_span,
        offset,
        binary,
        manifest,
    };
    if let Some(copy) = &mut traversal.copy {
        node.copy = Some(selected_send_copy::begin_node(source_view, &node, copy)?);
    }
    traversal.nodes.push(node);
    if traversal.index.insert(coordinate, ordinal).is_some() {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    traversal.next_word_offset = traversal
        .next_word_offset
        .checked_add(fragment_span)
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    if field_count == 0
        && let Some(subtotal) = traversal.nodes[ordinal].copy
    {
        selected_send_copy::add_occurrence(traversal, source_path, subtotal)?;
    }
    if field_count > 0 {
        #[cfg(feature = "test-observability")]
        if traversal.work.len() == traversal.work.capacity()
            && crate::storage_access_observation::refuse_detach_child_work_allocation()
        {
            return Err(RegionSetFragmentDetachRejection::AllocationFailure);
        }
        reserve_detach_vec(
            &mut traversal.work,
            1,
            faults,
            RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
        )?;
        traversal.work.push(RegionSetDetachWorkItem::Fields {
            parent: ordinal,
            next: 0,
        });
    }
    traversal.work_peak_len = traversal.work_peak_len.max(traversal.work.len());
    traversal.work_capacity = traversal.work.capacity();
    Ok(true)
}

// The table is invocation-local and leaves discovery order and the trace index intact.
fn detached_literal_origin_candidate(
    source_view: RegionSetDetachSource<'_, '_>,
    node: &RegionSetDetachNode,
) -> Result<
    Option<(ImmutableLiteralSourceOrigin, ResolvedFragmentRoot)>,
    RegionSetFragmentDetachRejection,
> {
    let source = match source_view {
        RegionSetDetachSource::Original(original) => {
            if source_view.is_private_map_allocation(node)? {
                return Ok(None);
            }
            return Ok(original
                .selected_origin(node)
                .filter(|origin| origin.borrowable)
                .map(|origin| (origin.origin.clone(), origin.source_root)));
        }
        RegionSetDetachSource::Resident(source) => source,
    };
    let RegionSetDetachSelection::Resident(word) = node.selection else {
        return Ok(None);
    };
    if let RegionSetDetachCoordinate::Descriptor {
        slot_index,
        slot_generation,
        ..
    } = node.coordinate
        && let Ok(DecodedExecutionWord::External(reference)) = word.decode()
        && usize::try_from(
            reference
                .owner_slot()
                .checked_sub(1)
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
        )
        .ok()
            == Some(slot_index)
    {
        let (slot, plan, _) = source
            .record_pointer(slot_index)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
            if slot.generation != slot_generation
                || RegionSetDetachCoordinate::descriptor(slot_index, slot.generation, reference)
                    != node.coordinate
            {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            let (_, area) = source
                .literal_area_binding(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let source_root = area
                .resolve_external_root(reference)
                .filter(|root| area.contains_public_root(*root))
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let origin =
                ImmutableLiteralSourceOrigin::from_resident_area(area.clone(), source_root)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            return Ok(Some((origin, source_root)));
        }
    }
    Ok(None)
}

#[cfg(test)]
fn seal_region_set_detach_traversal(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    roots: &[ExecutionWord],
    traversal: RegionSetDetachTraversal,
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<RegionSetFragmentDetachCommit, RegionSetFragmentDetachRejection> {
    let source = LiveB5Source::open_region_set_detach(owner)
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    seal_region_set_detach_source(&source, lease, roots, traversal, faults)
}

#[cfg(test)]
fn seal_region_set_detach_source(
    source: &LiveB5Source<'_>,
    lease: &SchedulerTermLease,
    roots: &[ExecutionWord],
    traversal: RegionSetDetachTraversal,
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<RegionSetFragmentDetachCommit, RegionSetFragmentDetachRejection> {
    seal_region_set_detach_borrowed_source(
        RegionSetDetachSource::Resident(source),
        RegionSetDetachPublication::Resident(lease),
        roots.len(),
        |index| RegionSetDetachSelection::Resident(roots[index]),
        traversal,
        faults,
    )
}

fn start_region_set_detach_seal(
    candidate: FragmentStorageSealCandidate,
    faults: RegionSetFragmentDetachFaultSelector,
) -> FragmentStorageSealSession {
    #[cfg(test)]
    {
        let structural_fault = if faults
            .matches(RegionSetFragmentDetachFaultPoint::StructuralObjectIndexAllocation)
        {
            Some(RegionSetDetachStructuralFault::ObjectIndexAllocation)
        } else if faults.matches(RegionSetFragmentDetachFaultPoint::StructuralColorAllocation) {
            Some(RegionSetDetachStructuralFault::ColorAllocation)
        } else if faults.matches(RegionSetFragmentDetachFaultPoint::StructuralWorklistAllocation) {
            Some(RegionSetDetachStructuralFault::WorklistAllocation)
        } else if faults
            .matches(RegionSetFragmentDetachFaultPoint::StructuralSealedSegmentAllocation)
        {
            Some(RegionSetDetachStructuralFault::SealedSegmentAllocation)
        } else if faults.matches(RegionSetFragmentDetachFaultPoint::StructuralStartIndexAllocation)
        {
            Some(RegionSetDetachStructuralFault::StartIndexAllocation)
        } else if faults.matches(RegionSetFragmentDetachFaultPoint::StructuralCounterOverflow) {
            Some(RegionSetDetachStructuralFault::CounterOverflow)
        } else {
            None
        };
        match structural_fault {
            Some(fault) => candidate.start_seal_region_set_detach_with_fault(fault),
            None => candidate.start_seal(),
        }
    }
    #[cfg(not(test))]
    {
        let _ = faults;
        candidate.start_seal()
    }
}

fn seal_region_set_detach_borrowed_source(
    source_view: RegionSetDetachSource<'_, '_>,
    publication: RegionSetDetachPublication<'_>,
    root_count: usize,
    root_at: impl Fn(usize) -> RegionSetDetachSelection,
    traversal: RegionSetDetachTraversal,
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<RegionSetFragmentDetachCommit, RegionSetFragmentDetachRejection> {
    let vm = publication.vm();
    let mut preparation = RegionSetDetachOutputPreparation::new(traversal, root_count, faults);
    while let RegionSetDetachOutputProgress::Pending = preparation
        .advance(source_view, &root_at, &vm, usize::MAX)
        .result?
    {}
    let detach_output::RegionSetDetachPreparedPayload {
        traversal,
        segments,
        fragment_roots,
        manifest_entries,
        literal_origins,
        active_writable_carriers: mut active_writable_slots,
        accounting,
    } = preparation.take_ready();
    // Stable source ordinals are translated only under the current owner
    // borrow. The pinning owner validates the complete cohort before mutation.
    for ordinal in &mut active_writable_slots {
        let node = traversal
            .nodes
            .get(*ordinal)
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let Some(RegionSetDetachBinaryMode::Carrier {
            key:
                RegionSetDetachBinaryLeaseKey::Resident {
                    slot_index,
                    slot_generation,
                    word_offset: 0,
                },
            ..
        }) = node.binary
        else {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        };
        let RegionSetDetachSource::Resident(source) = source_view else {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        };
        let (slot, plan, _) = source
            .record_pointer(slot_index)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        if slot.generation != slot_generation
            || plan.kind != DescriptorRecordKind::ResidentBinaryLease
        {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        *ordinal = slot_index;
    }
    let RegionSetDetachOutputAccounting {
        literal_origin_metadata_requested_bytes,
        literal_origin_metadata_requested_allocations,
        exported_roots,
        copied_objects: object_count,
        segment_live_words: word_count,
        manifest_leases: manifest_lease_count,
        traversal_work_peak_len: work_peak_len,
        traversal_work_capacity: work_capacity,
        reachable_node_capacity,
        reachable_index_capacity,
        binary_carrier_index_capacity,
        binary_manifest_plan_capacity,
        planner_vec_payload_requested_bytes_peak,
    } = accounting;
    let candidate = FragmentStorageSealCandidate::from_region_set_detach(segments, fragment_roots);
    let mut seal = start_region_set_detach_seal(candidate, faults);
    let structural = loop {
        match seal
            .advance(usize::MAX)
            .result
            .map_err(|error| RegionSetFragmentDetachRejection::Structural(error.reason()))?
        {
            FragmentStorageSealProgress::Pending => {}
            FragmentStorageSealProgress::Ready => break seal.take_ready(),
        }
    };
    let (proof, structural) = structural.into_parts();
    let fragment = publication.seal(proof, manifest_entries, faults);
    let mut fragment = fragment.map_err(RegionSetFragmentDetachRejection::Fragment)?;
    fragment
        .install_detached_module_literal_origins(literal_origins)
        .map_err(RegionSetFragmentDetachRejection::Fragment)?;
    let (
        retained_manifest_requested_bytes,
        retained_manifest_requested_allocations,
        retained_manifest_binary_bytes,
    ) = fragment.region_set_detach_retained_manifest_accounting();
    let (retained_backing_requested_bytes, retained_backing_requested_allocations) =
        fragment.region_set_detach_retained_backing_accounting();
    let retained_structural_requested_bytes = retained_backing_requested_bytes;
    let retained_structural_requested_allocations = retained_backing_requested_allocations;
    Ok(RegionSetFragmentDetachCommit {
        fragment,
        #[cfg(test)]
        active_writable_slots,
        report: RegionSetFragmentDetachReport {
            literal_origin_metadata_requested_bytes,
            literal_origin_metadata_requested_allocations,
            source_projection_plan_capacity: 0,
            source_projection_requested_bytes: 0,
            exported_roots,
            copied_objects: object_count,
            segment_live_words: word_count,
            manifest_leases: manifest_lease_count,
            traversal_work_peak_len: work_peak_len,
            traversal_work_capacity: work_capacity,
            reachable_node_capacity,
            reachable_index_capacity,
            binary_carrier_index_capacity,
            binary_manifest_plan_capacity,
            planner_vec_payload_requested_bytes_peak,
            structural,
            retained_structural_requested_bytes,
            retained_structural_requested_allocations,
            retained_manifest_requested_bytes,
            retained_manifest_requested_allocations,
            retained_manifest_binary_bytes,
        },
    })
}

fn resident_detach_map_kind(
    source: &LiveB5Source<'_>,
    node: &RegionSetDetachNode,
) -> Result<Option<DirectMapAllocationKind>, RegionSetFragmentDetachRejection> {
    let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
    match node.selection {
        RegionSetDetachSelection::PrivateMap(link) => {
            let kind = match link {
                DirectMapAllocationLink::Process { space, start, kind } => {
                    let view = DirectMapAllocationView::at(source, space, start)
                        .map_err(|_| invalid())?
                        .filter(|view| view.is_private() && view.kind() == kind)
                        .ok_or_else(invalid)?;
                    let _ = view;
                    kind
                }
                DirectMapAllocationLink::LiteralArea {
                    reference,
                    generation,
                    kind,
                } => {
                    if !matches!(
                        kind,
                        DirectMapAllocationKind::Bitmap { .. }
                            | DirectMapAllocationKind::Leaf
                            | DirectMapAllocationKind::Collision { .. }
                    ) {
                        return Err(invalid());
                    }
                    let view = LiteralAreaMapAllocationView::at(
                        source,
                        reference,
                        kind,
                        RelocationWordLocation::Root(0),
                    )
                    .map_err(|_| invalid())?;
                    if view.generation() != generation {
                        return Err(invalid());
                    }
                    kind
                }
            };
            Ok(Some(kind))
        }
        RegionSetDetachSelection::Resident(word) => {
            if let RegionSetDetachCoordinate::Direct { space, index } = node.coordinate
                && let Some(view) =
                    DirectMapAllocationView::at(source, space, index).map_err(|_| invalid())?
            {
                if view.is_private() {
                    return Err(invalid());
                }
                return Ok(Some(view.kind()));
            }
            let RegionSetDetachCoordinate::Descriptor {
                slot_index,
                slot_generation,
                ..
            } = node.coordinate
            else {
                return Ok(None);
            };
            let DecodedExecutionWord::External(reference) = word.decode().map_err(|_| invalid())?
            else {
                return Ok(None);
            };
            let (slot, plan, _) = source.record_pointer(slot_index).map_err(|_| invalid())?;
            if slot.generation != slot_generation {
                return Err(invalid());
            }
            if plan.kind != DescriptorRecordKind::ResidentLiteralArea {
                return Ok(None);
            }
            LiteralAreaMapAllocationView::public_root_kind(
                source,
                reference,
                RelocationWordLocation::Root(0),
            )
            .map_err(|_| invalid())
        }
        _ => Ok(None),
    }
}

/// Normalize actual inherited literals through the same pair detach transaction.
/// The caller keeps both original roles until its final kernel handoff settles.
pub(in crate::execution_word) fn copy_persistent_binding_original_roots(
    publication: &crate::FragmentVmDomain,
    key: &PersistentRoot,
    value: &PersistentRoot,
    force_copy: bool,
) -> Result<Option<(PersistentRoot, PersistentRoot)>, PersistentMapRejection> {
    if key.as_inline().is_some() && value.as_inline().is_some() {
        return Ok(None);
    }
    let forest =
        PersistentSemanticForest::from_persistent_binding_roots(key.clone(), value.clone())?;
    let original = RegionSetOriginalDetachSource::new(&forest)
        .map_err(map_persistent_binding_copy_rejection)?;
    let source = RegionSetDetachSource::Original(&original);
    let faults = RegionSetFragmentDetachFaultSelector::default();
    let mut roots = BuildVec::new_in(capture_allocator());
    roots
        .try_reserve_exact(2)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "persistent binding copy roots",
        })?;
    let mut roles = [None; 2];
    let mut normalized_immediates = [None, None];
    for (role, root) in [key, value].into_iter().enumerate() {
        if root.as_inline().is_some() {
            continue;
        }
        let selection = source
            .original_projection(forest.literal_root_projection(role)?)
            .map_err(map_persistent_binding_copy_rejection)?;
        if let RegionSetDetachSelection::Immediate(word) = selection {
            if word
                .decode()
                .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
                != DecodedFragmentStorageWord::EmptyTuple
            {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            normalized_immediates[role] = Some(PortableImmediate::empty_tuple());
            continue;
        }
        roles[role] = Some(roots.len());
        roots.push(selection);
    }
    let retained_role = |role: usize, original: &PersistentRoot| {
        normalized_immediates[role].as_ref().map_or_else(
            || original.clone(),
            |value| PersistentRoot::inline(value.clone()),
        )
    };
    let normalized_pair = || {
        normalized_immediates
            .iter()
            .any(Option::is_some)
            .then(|| (retained_role(0, key), retained_role(1, value)))
    };
    if roots.is_empty() {
        return Ok(normalized_pair());
    }
    let traversal = trace_region_set_detach_source(
        capture_allocator(),
        source,
        RegionSetDetachRootSet::Selected(&roots),
        faults,
        true,
    )
    .map_err(map_persistent_binding_copy_rejection)?;
    let mut has_literal = false;
    for node in &traversal.nodes {
        has_literal |= source
            .is_literal(node)
            .map_err(map_persistent_binding_copy_rejection)?;
    }
    if !has_literal && !force_copy {
        return Ok(normalized_pair());
    }
    let detached = seal_region_set_detach_borrowed_source(
        source,
        RegionSetDetachPublication::Original(publication),
        roots.len(),
        |index| roots[index],
        traversal,
        faults,
    )
    .map_err(map_persistent_binding_copy_rejection)?;
    let shared = detached
        .fragment
        .into_shared()
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "persistent binding shared copy",
        })?;
    let outputs = shared
        .publish_roots()
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "persistent binding copy publication",
        })?
        .into_roots();
    drop(shared);
    let mut outputs = outputs.into_iter();
    let key = if roles[0].is_some() {
        PersistentRoot::from_owned_semantic_fragment(outputs.next().expect("one copied key role"))
    } else {
        retained_role(0, key)
    };
    let value = if roles[1].is_some() {
        PersistentRoot::from_owned_semantic_fragment(outputs.next().expect("one copied value role"))
    } else {
        retained_role(1, value)
    };
    assert!(outputs.next().is_none());
    Ok(Some((key, value)))
}

fn map_persistent_binding_copy_rejection(
    rejection: RegionSetFragmentDetachRejection,
) -> PersistentMapRejection {
    match rejection {
        RegionSetFragmentDetachRejection::AllocationFailure => PersistentMapRejection::Storage {
            stage: "persistent binding literal copy",
        },
        RegionSetFragmentDetachRejection::Capacity => PersistentMapRejection::CounterOverflow,
        RegionSetFragmentDetachRejection::Fragment(
            FragmentBuildRejection::DomainClosed | FragmentBuildRejection::VmTerminal,
        ) => PersistentMapRejection::PublicationClosed,
        RegionSetFragmentDetachRejection::Fragment(FragmentBuildRejection::ManifestStorage) => {
            PersistentMapRejection::Storage {
                stage: "persistent binding copy manifest",
            }
        }
        _ => PersistentMapRejection::InvalidFragmentProjection,
    }
}

/// Transient tracing work, shared by public words and checked private map
/// links. Neither queue contains borrowed storage or a graph owner.
struct B5TraceQueue {
    words: BuildVec<(ExecutionWord, RelocationWordLocation)>,
    maps: BuildVec<(DirectMapAllocationLink, RelocationWordLocation)>,
}

impl B5TraceQueue {
    fn new_in(allocator: OriginAllocator) -> Self {
        Self {
            words: BuildVec::new_in(allocator.clone()),
            maps: BuildVec::new_in(allocator),
        }
    }
}

impl core::ops::Deref for B5TraceQueue {
    type Target = BuildVec<(ExecutionWord, RelocationWordLocation)>;
    fn deref(&self) -> &Self::Target {
        &self.words
    }
}

impl core::ops::DerefMut for B5TraceQueue {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.words
    }
}

type PreparedB5ReachabilityTrace = (B5Reachability, B5TraceQueue, usize);

#[allow(
    clippy::too_many_arguments,
    reason = "the trace carries its bounded queue and source-qualified roots"
)]
fn extend_b5_reachability(
    source: &LiveB5Source<'_>,
    reachability: &mut B5Reachability,
    queue: &mut B5TraceQueue,
    cursor: &mut usize,
    traversal_bound: usize,
    roots: impl IntoIterator<Item = (ExecutionWord, RelocationWordLocation)>,
) -> Result<(), B5RelocationRejection> {
    let B5TraceQueue {
        words: pending,
        maps: private_map_work,
    } = queue;
    for (word, location) in roots {
        push_b5_trace_work(pending, traversal_bound, (word, location))?;
    }

    while *cursor < pending.len() {
        let (word, location) = pending[*cursor];
        *cursor += 1;
        match word
            .decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
        {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => {}
            DecodedExecutionWord::Direct(reference) => {
                let coordinate = source.direct_allocation_coordinate(reference, location)?;
                if reachability.is_young_only() && coordinate.space == DirectSpace::Old {
                    if coordinate.metadata.private_map_allocation {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    continue;
                }
                if let Some(view) =
                    DirectMapAllocationView::at(source, coordinate.space, coordinate.index)?
                {
                    if view.is_private() {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    let visited = reachability.object_marks_mut(coordinate.space);
                    if std::mem::replace(&mut visited[coordinate.index], 1) != 0 {
                        continue;
                    }
                    trace_direct_map_fields(&view, pending, private_map_work, traversal_bound)?;
                    drain_b5_private_map_work(
                        source,
                        reachability,
                        pending,
                        private_map_work,
                        traversal_bound,
                    )?;
                    continue;
                }
                if coordinate.metadata.private_map_allocation {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                let (space, index, kind) = source.direct_coordinate(reference, location)?;
                let visited = reachability.object_marks_mut(space);
                if std::mem::replace(&mut visited[index], 1) != 0 {
                    continue;
                }
                match kind {
                    DirectKind::Cons => {
                        let end = index.checked_add(2).filter(|end| {
                            *end <= match space {
                                DirectSpace::Young => source.descriptor.young_len,
                                DirectSpace::Old => source.descriptor.old_len,
                            }
                        });
                        let end =
                            end.ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent {
                                space,
                                index,
                            })?;
                        for field_index in index..end {
                            let expected = if field_index == index {
                                DirectStartShape::Cons
                            } else {
                                DirectStartShape::Interior
                            };
                            let observed = source.start(space, field_index)?;
                            if observed != expected {
                                return Err(B5RelocationRejection::InvalidDirectStart {
                                    space,
                                    index: field_index,
                                    observed,
                                });
                            }
                            let field_location = RelocationWordLocation::Direct {
                                space,
                                index: field_index,
                            };
                            let child = source
                                .word(space, field_index)?
                                .decode_execution()
                                .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                                    location: field_location,
                                    error,
                                })?;
                            push_b5_trace_work(pending, traversal_bound, (child, field_location))?;
                        }
                    }
                    DirectKind::Boxed => {
                        let stored = source.word(space, index)?;
                        let header = match stored.decode_control() {
                            Ok(ObjectStorageControl::Header(header)) => header,
                            Err(error) => {
                                return Err(B5RelocationRejection::InvalidObjectStorage {
                                    space,
                                    index,
                                    error,
                                });
                            }
                            Ok(_) => {
                                return Err(B5RelocationRejection::InvalidDirectStart {
                                    space,
                                    index,
                                    observed: DirectStartShape::Boxed,
                                });
                            }
                        };
                        let family = object_family(header.kind());
                        match b5_family_admission(family) {
                            B5FamilyAdmission::DirectFloat => {
                                source.direct_float_bits(space, index, header)?;
                            }
                            B5FamilyAdmission::DirectRef => {
                                source.direct_ref_payload(space, index, header)?;
                            }
                            B5FamilyAdmission::DirectTuple => {
                                let end = usize::try_from(
                                    header
                                        .checked_end_word(
                                            index as u64,
                                            match space {
                                                DirectSpace::Young => {
                                                    source.descriptor.young_len as u64
                                                }
                                                DirectSpace::Old => {
                                                    source.descriptor.old_len as u64
                                                }
                                            },
                                        )
                                        .map_err(|_| {
                                            B5RelocationRejection::DirectObjectOutsideLiveExtent {
                                                space,
                                                index,
                                            }
                                        })?,
                                )
                                .map_err(|_| {
                                    B5RelocationRejection::DirectObjectOutsideLiveExtent {
                                        space,
                                        index,
                                    }
                                })?;
                                for field_index in index + 1..end {
                                    let observed = source.start(space, field_index)?;
                                    if observed != DirectStartShape::Interior {
                                        return Err(B5RelocationRejection::InvalidDirectStart {
                                            space,
                                            index: field_index,
                                            observed,
                                        });
                                    }
                                    let field_location = RelocationWordLocation::Direct {
                                        space,
                                        index: field_index,
                                    };
                                    let child = source
                                        .word(space, field_index)?
                                        .decode_execution()
                                        .map_err(|error| {
                                            B5RelocationRejection::InvalidExecutionWord {
                                                location: field_location,
                                                error,
                                            }
                                        })?;
                                    push_b5_trace_work(
                                        pending,
                                        traversal_bound,
                                        (child, field_location),
                                    )?;
                                }
                            }
                            B5FamilyAdmission::DirectFlatMap => {
                                let payload = usize::try_from(header.payload_words())
                                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
                                let pair_count = payload
                                    .checked_sub(2)
                                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                                let count_word = source.word(space, index + 1)?;
                                if count_word.raw()
                                    != u64::try_from(pair_count).map_err(|_| {
                                        B5RelocationRejection::TraversalBoundExceeded
                                    })?
                                {
                                    return Err(
                                        B5RelocationRejection::CandidateReachabilityMismatch,
                                    );
                                }
                                let end = usize::try_from(
                                    header
                                        .checked_end_word(
                                            index as u64,
                                            match space {
                                                DirectSpace::Young => {
                                                    source.descriptor.young_len as u64
                                                }
                                                DirectSpace::Old => {
                                                    source.descriptor.old_len as u64
                                                }
                                            },
                                        )
                                        .map_err(|_| {
                                            B5RelocationRejection::DirectObjectOutsideLiveExtent {
                                                space,
                                                index,
                                            }
                                        })?,
                                )
                                .map_err(|_| {
                                    B5RelocationRejection::DirectObjectOutsideLiveExtent {
                                        space,
                                        index,
                                    }
                                })?;
                                for field_index in (index + 2..end).rev() {
                                    if source.start(space, field_index)?
                                        != DirectStartShape::Interior
                                    {
                                        return Err(
                                            B5RelocationRejection::CandidateReachabilityMismatch,
                                        );
                                    }
                                    let field_location = RelocationWordLocation::Direct {
                                        space,
                                        index: field_index,
                                    };
                                    let child = source
                                        .word(space, field_index)?
                                        .decode_execution()
                                        .map_err(|error| {
                                            B5RelocationRejection::InvalidExecutionWord {
                                                location: field_location,
                                                error,
                                            }
                                        })?;
                                    push_b5_trace_work(
                                        pending,
                                        traversal_bound,
                                        (child, field_location),
                                    )?;
                                }
                            }
                            B5FamilyAdmission::DirectHamt => {
                                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                            }
                            B5FamilyAdmission::DirectBinaryWindow => {
                                match source.validate_collection_binary_window(
                                    space,
                                    index,
                                    header,
                                    reachability.is_young_only(),
                                )? {
                                    CollectionBinaryWindow::RetainedOld { .. } => {}
                                    CollectionBinaryWindow::Projected(window) => {
                                        if let Some(lease) = window.lease {
                                            reachability.mark_binary_lease(lease)?;
                                        }
                                    }
                                }
                            }
                            B5FamilyAdmission::ResidentDescriptor(descriptor) => {
                                return Err(
                                    B5RelocationRejection::DirectFamilyRequiresDescriptor {
                                        space,
                                        index,
                                        family,
                                        descriptor,
                                    },
                                );
                            }
                            B5FamilyAdmission::Immediate | B5FamilyAdmission::DirectCons => {
                                unreachable!("a boxed header cannot classify as immediate or cons")
                            }
                        }
                    }
                }
            }
            DecodedExecutionWord::External(reference) => {
                let index = usize::try_from(reference.owner_slot() - 1)
                    .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
                if index >= source.descriptor.cold_len {
                    return Err(B5RelocationRejection::ExternalSlotOutOfBounds { location });
                }
                if reachability.is_young_only()
                    && source.is_qualified_old_external(reference, location)?
                {
                    continue;
                }
                let (slot, plan, record) = source.record_pointer(index)?;
                if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
                    // The exact source-qualified object start is the root.
                    // Its immutable children stay in the area and are never
                    // process-heap work for this collector.
                    source.literal_area_binding(reference, location)?;
                } else {
                    if reference.kind() != ExternalKind::Boxed {
                        return Err(B5RelocationRejection::ExternalShapeMismatch { location });
                    }
                    if reference.word_offset() != 0 {
                        return Err(B5RelocationRejection::ExternalOffsetNotRoot {
                            location,
                            offset: reference.word_offset(),
                        });
                    }
                }
                match plan.kind {
                    DescriptorRecordKind::Vacant => {
                        return Err(B5RelocationRejection::ExternalSlotOutOfBounds { location });
                    }
                    DescriptorRecordKind::ResidentBinaryLease => {
                        return Err(B5RelocationRejection::BinaryLeaseEscaped { location });
                    }
                    _ => {}
                }
                if std::mem::replace(reachability.cold_mark_mut(index)?, 1) != 0 {
                    continue;
                }
                let one_based_slot = NonZeroU32::new(reference.owner_slot())
                    .expect("an external reference has a nonzero slot");
                match plan.kind {
                    DescriptorRecordKind::Vacant => {
                        unreachable!("a vacant descriptor cannot be marked as a root")
                    }
                    DescriptorRecordKind::ResidentBigInt => {
                        // SAFETY: checked record kind and extent select this
                        // complete initialized payload.
                        let integer = record.big_int();
                        integer
                            .validate()
                            .map_err(DescriptorPayloadRejection::BigInt)?;
                    }
                    DescriptorRecordKind::ResidentRef
                    | DescriptorRecordKind::ResidentPort
                    | DescriptorRecordKind::ResidentPid
                    | DescriptorRecordKind::ResidentResource => {}
                    DescriptorRecordKind::ResidentMagicRef => {
                        // SAFETY: checked record kind and extent select this
                        // complete payload-bearing reference owner.
                        let magic = record.magic_ref();
                        magic
                            .validate_marker(source.marker())
                            .map_err(DescriptorPayloadRejection::MagicRef)?;
                        if index >= reachability.binary_charge_descriptor_start {
                            reachability.mark_magic_policy(magic, slot.age)?;
                        }
                    }
                    DescriptorRecordKind::ResidentFun => {
                        // SAFETY: checked record kind and extent select this
                        // complete value-only fun and its ordered children.
                        let descriptor = record.fun();
                        descriptor.validate_marker(source.marker())?;
                        for (child_index, child) in
                            descriptor.children.slots.iter().copied().enumerate()
                        {
                            push_b5_trace_work(
                                pending,
                                traversal_bound,
                                (
                                    child,
                                    RelocationWordLocation::DescriptorChild {
                                        one_based_slot,
                                        index: child_index,
                                    },
                                ),
                            )?;
                        }
                    }
                    DescriptorRecordKind::ResidentBinaryLease => {
                        unreachable!("support-only leases are rejected before visitation")
                    }
                    DescriptorRecordKind::ResidentMatchContext => {
                        // SAFETY: same checked concrete-record premise.
                        let descriptor = record.match_context();
                        let source_location = RelocationWordLocation::DescriptorChild {
                            one_based_slot,
                            index: 0,
                        };
                        source.validate_match_context_source(descriptor, source_location)?;
                        push_b5_trace_work(
                            pending,
                            traversal_bound,
                            (descriptor.source, source_location),
                        )?;
                    }
                    DescriptorRecordKind::ResidentNativeRecord => {
                        // SAFETY: same checked concrete-record premise.
                        let descriptor = record.native_record();
                        descriptor.validate()?;
                        for (child_index, child) in
                            descriptor.children.slots.iter().copied().enumerate()
                        {
                            push_b5_trace_work(
                                pending,
                                traversal_bound,
                                (
                                    child,
                                    RelocationWordLocation::DescriptorChild {
                                        one_based_slot,
                                        index: child_index,
                                    },
                                ),
                            )?;
                        }
                    }
                    DescriptorRecordKind::ResidentLiteralArea => {
                        // The binding was source-qualified before its mark;
                        // no area-local child is a process-heap root here.
                        continue;
                    }
                }
            }
        }
    }
    Ok(())
}

fn trace_direct_map_fields(
    view: &DirectMapAllocationView<'_, '_>,
    pending: &mut BuildVec<(ExecutionWord, RelocationWordLocation)>,
    private_map_work: &mut BuildVec<(DirectMapAllocationLink, RelocationWordLocation)>,
    traversal_bound: usize,
) -> Result<(), B5RelocationRejection> {
    view.visit_fields(|field| match field {
        DirectMapAllocationField::PublicValue { location, value } => {
            push_b5_trace_work(pending, traversal_bound, (value, location))
        }
        DirectMapAllocationField::PrivateMapLink { location, target } => {
            push_b5_map_link_work(private_map_work, traversal_bound, (target, location))
        }
    })
}

/// Mark and visit typed private map allocations without manufacturing public
/// ExecutionWords for their starts. Public fields join the ordinary trace
/// queue, while private links remain source-qualified work.
#[allow(
    clippy::too_many_arguments,
    reason = "private-root tracing keeps its queue, identity marks, bound, and census inputs explicit"
)]
fn extend_b5_private_map_roots(
    source: &LiveB5Source<'_>,
    reachability: &mut B5Reachability,
    queue: &mut B5TraceQueue,
    cursor: &mut usize,
    traversal_bound: usize,
    roots: impl IntoIterator<Item = (DirectSpace, usize)>,
) -> Result<(), B5RelocationRejection> {
    let B5TraceQueue {
        words: pending,
        maps: private_map_work,
    } = queue;
    for (space, start) in roots {
        let view = DirectMapAllocationView::at(source, space, start)?
            .filter(DirectMapAllocationView::is_private)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped {
                location: RelocationWordLocation::Direct {
                    space,
                    index: start,
                },
            })?;
        push_b5_map_link_work(
            private_map_work,
            traversal_bound,
            (
                DirectMapAllocationLink::Process {
                    space,
                    start,
                    kind: view.kind(),
                },
                RelocationWordLocation::Direct {
                    space,
                    index: start,
                },
            ),
        )?;
    }
    drain_b5_private_map_work(
        source,
        reachability,
        pending,
        private_map_work,
        traversal_bound,
    )?;
    extend_b5_reachability(
        source,
        reachability,
        queue,
        cursor,
        traversal_bound,
        core::iter::empty(),
    )
}

fn drain_b5_private_map_work(
    source: &LiveB5Source<'_>,
    reachability: &mut B5Reachability,
    pending: &mut BuildVec<(ExecutionWord, RelocationWordLocation)>,
    private_map_work: &mut BuildVec<(DirectMapAllocationLink, RelocationWordLocation)>,
    traversal_bound: usize,
) -> Result<(), B5RelocationRejection> {
    while let Some((link, link_location)) = private_map_work.pop() {
        match link {
            DirectMapAllocationLink::Process { space, start, kind } => {
                if reachability.is_young_only() && space == DirectSpace::Old {
                    let metadata = source.start_metadata(space, start)?;
                    let expected = match kind {
                        DirectMapAllocationKind::Leaf => DirectStartShape::Cons,
                        DirectMapAllocationKind::Bitmap { .. }
                        | DirectMapAllocationKind::Collision { .. } => DirectStartShape::Boxed,
                        _ => {
                            return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                                location: link_location,
                            });
                        }
                    };
                    if !metadata.private_map_allocation || metadata.shape != expected {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                            location: link_location,
                        });
                    }
                    continue;
                }
                let visited = reachability.object_marks_mut(space);
                if std::mem::replace(&mut visited[start], 1) != 0 {
                    continue;
                }
                let private_view = DirectMapAllocationView::at(source, space, start)?.ok_or(
                    B5RelocationRejection::PrivateDescriptorEscaped {
                        location: link_location,
                    },
                )?;
                if !private_view.is_private() || private_view.kind() != kind {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                        location: link_location,
                    });
                }
                trace_direct_map_fields(&private_view, pending, private_map_work, traversal_bound)?;
            }
            DirectMapAllocationLink::LiteralArea {
                reference,
                generation,
                kind,
            } => {
                if !matches!(
                    kind,
                    DirectMapAllocationKind::Bitmap { .. }
                        | DirectMapAllocationKind::Leaf
                        | DirectMapAllocationKind::Collision { .. }
                ) {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                        location: link_location,
                    });
                }
                let (slot, _) = source.literal_area_map_binding(reference, kind, link_location)?;
                if slot.generation != generation {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                        location: link_location,
                    });
                }
                let index = usize::try_from(reference.owner_slot() - 1).map_err(|_| {
                    B5RelocationRejection::ExternalSlotOutOfBounds {
                        location: link_location,
                    }
                })?;
                if !reachability.is_young_only() || slot.age != HeapObjectAge::Old {
                    let marked = reachability.cold_mark_mut(index)?;
                    *marked = 1;
                }
            }
        }
    }
    Ok(())
}

fn push_b5_map_link_work(
    pending: &mut BuildVec<(DirectMapAllocationLink, RelocationWordLocation)>,
    bound: usize,
    work: (DirectMapAllocationLink, RelocationWordLocation),
) -> Result<(), B5RelocationRejection> {
    if pending.len() >= bound {
        return Err(B5RelocationRejection::TraversalBoundExceeded);
    }
    if pending.len() == pending.capacity() {
        let target = pending.capacity().saturating_mul(2).max(1).min(bound);
        pending
            .try_reserve_exact(target - pending.len())
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    }
    pending.push(work);
    Ok(())
}

fn reachable_cold_heap_words(
    source: &LiveB5Source<'_>,
    descriptor_marks: &[u8],
    literal_marks: Option<&B5Reachability>,
) -> Result<B5ReachableColdHeapWords, B5RelocationRejection> {
    let mut cold = B5ReachableColdHeapWords::default();
    for index in 0..source.descriptor.cold_len {
        let is_marked = descriptor_marks.get(index).copied().unwrap_or(0) == 1;
        let is_literal = literal_marks
            .is_some_and(|marks| marks.descriptors.get(index).copied().unwrap_or(0) != 0);
        if is_marked && !is_literal {
            let (slot, plan, record) = source.record_pointer(index)?;
            let count = match plan.kind {
                DescriptorRecordKind::ResidentBigInt => {
                    let integer = record.big_int();
                    integer
                        .validate()
                        .map_err(DescriptorPayloadRejection::BigInt)?;
                    Some(
                        normalized_bigint_heap_words(integer.limbs.len())
                            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentRef => {
                    let descriptor = record.reference();
                    Some(
                        usize::try_from(descriptor.identity.beam_heap_words())
                            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentPort => {
                    let descriptor = record.port();
                    Some(
                        usize::try_from(descriptor.identity.beam_heap_words())
                            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentPid => {
                    let descriptor = record.pid();
                    Some(
                        usize::try_from(descriptor.identity.beam_heap_words())
                            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentFun => {
                    let fun = record.fun();
                    fun.validate_marker(source.marker())?;
                    Some(
                        fun.carrier
                            .heap_words(fun.children.len())
                            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentNativeRecord => {
                    let descriptor = record.native_record();
                    descriptor.validate()?;
                    Some(
                        descriptor
                            .field_count()
                            .checked_add(RECORD_INST_HEADER_WORDS)
                            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentMagicRef | DescriptorRecordKind::ResidentResource => {
                    Some(ERTS_MAGIC_REF_WORDS)
                }
                DescriptorRecordKind::ResidentMatchContext => Some(ERL_SUB_BITS_WORDS),
                // The opaque literal binding has no ordinary heap extent.
                // Its Fragment receipt may outlive co-aging with a heap head.
                DescriptorRecordKind::ResidentLiteralArea => None,
                DescriptorRecordKind::ResidentBinaryLease => {
                    // SAFETY: the qualified slot kind and checked record extent
                    // select the original concrete lease in this source loan.
                    let descriptor = record.binary_lease();
                    descriptor.validate_process_ownership()?;
                    (!descriptor.borrowed_immutable()
                        && descriptor.purpose() == BinaryLeasePurpose::Ordinary)
                        .then_some(3)
                }
                DescriptorRecordKind::Vacant => None,
            };
            if let Some(count) = count {
                cold.marked_heap_words
                    .include_cold(slot.age, slot.placement, count)?;
            }
        }
    }
    Ok(cold)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct B5ReachableColdHeapWords {
    // Includes every marked cold family that the collector currently charges.
    marked_heap_words: RegionSetHeapWordObservation,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct B5ReachabilityTotals {
    young_direct_words: usize,
    young_survivor_direct_words: usize,
    old_direct_words: usize,
    // Complete physical extent, including retained imported-literal words.
    destination_young_words: usize,
    binary_vheap: B5BinaryVHeapScan,
    young_binary_survivors: B5BinaryVHeapScan,
    binary_policy_credit: [usize; 2],
    binary_policy_charge: [usize; 2],
    young_binary_policy_survivors: usize,
    marked_heap_words: RegionSetHeapWordObservation,
}

impl B5ReachabilityTotals {
    fn marked_geometry(self) -> Result<B5MarkedCollectionGeometry, B5RelocationRejection> {
        Ok(B5MarkedCollectionGeometry {
            marked_heap_words: self.marked_heap_words,
            ordinary_heap_words: self.marked_heap_words,
            destination_young_words: self.destination_young_words,
        })
    }
}

fn b5_trace_traversal_bound(
    source: &LiveB5Source<'_>,
    root_count: usize,
) -> Result<usize, B5RelocationRejection> {
    let mut bound = root_count
        .checked_add(source.descriptor.young_len)
        .and_then(|bound| bound.checked_add(source.descriptor.old_len))
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    for index in 0..source.descriptor.cold_len {
        let (_, plan, record) = source.record_pointer(index)?;
        let children = match plan.kind {
            DescriptorRecordKind::Vacant => 0,
            DescriptorRecordKind::ResidentBigInt => {
                // SAFETY: checked concrete-record premise.
                record
                    .big_int()
                    .validate()
                    .map_err(DescriptorPayloadRejection::BigInt)?;
                0
            }
            DescriptorRecordKind::ResidentRef
            | DescriptorRecordKind::ResidentPort
            | DescriptorRecordKind::ResidentResource
            | DescriptorRecordKind::ResidentPid => 0,
            DescriptorRecordKind::ResidentMagicRef => {
                // SAFETY: checked concrete-record premise.
                record
                    .magic_ref()
                    .validate_marker(source.marker())
                    .map_err(DescriptorPayloadRejection::MagicRef)?;
                0
            }
            DescriptorRecordKind::ResidentFun => {
                // SAFETY: checked concrete-record premise.
                let descriptor = record.fun();
                descriptor.validate_marker(source.marker())?;
                descriptor.children.len()
            }
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: checked concrete-record premise.
                record.binary_lease().validate_process_ownership()?;
                0
            }
            DescriptorRecordKind::ResidentMatchContext => {
                // SAFETY: checked concrete-record premise.
                record
                    .match_context()
                    .validate_cursor()
                    .map_err(DescriptorPayloadRejection::MatchContext)?;
                1
            }
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: checked concrete-record premise.
                let descriptor = record.native_record();
                descriptor.validate()?;
                descriptor.children.len()
            }
            // An area binding has no process-owned child fields. Its object
            // graph remains under the immutable Fragment owner.
            DescriptorRecordKind::ResidentLiteralArea => 0,
        };
        bound = bound
            .checked_add(children)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    }
    Ok(bound)
}

fn zeroed_trace_marks(
    len: usize,
    allocator: OriginAllocator,
) -> Result<BuildVec<u8>, B5RelocationRejection> {
    let mut marks = BuildVec::new_in(allocator);
    marks
        .try_reserve_exact(len)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    marks.resize(len, 0);
    Ok(marks)
}

#[inline(always)]
fn push_b5_trace_work(
    pending: &mut BuildVec<(ExecutionWord, RelocationWordLocation)>,
    bound: usize,
    work: (ExecutionWord, RelocationWordLocation),
) -> Result<(), B5RelocationRejection> {
    if work.0.is_canonical_b5_trace_noop() {
        return Ok(());
    }
    if pending.len() >= bound {
        return Err(B5RelocationRejection::TraversalBoundExceeded);
    }
    if pending.len() == pending.capacity() {
        reserve_b5_trace_work(pending, bound)?;
    }
    pending.push(work);
    Ok(())
}

#[cold]
fn reserve_b5_trace_work(
    pending: &mut BuildVec<(ExecutionWord, RelocationWordLocation)>,
    bound: usize,
) -> Result<(), B5RelocationRejection> {
    let target = pending.capacity().saturating_mul(2).max(1).min(bound);
    pending
        .try_reserve_exact(target - pending.len())
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    Ok(())
}

fn fold_binary_lease_charge(
    generation: BinaryLeaseGeneration,
    retained_words: usize,
    lease_count: usize,
    report: &mut B5BinaryVHeapScan,
) -> Result<(), B5RelocationRejection> {
    match generation {
        BinaryLeaseGeneration::Young => {
            let words = report
                .young_words
                .checked_add(retained_words)
                .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow { generation })?;
            let leases = report
                .young_leases
                .checked_add(lease_count)
                .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow { generation })?;
            report.young_words = words;
            report.young_leases = leases;
        }
        BinaryLeaseGeneration::Old => {
            let words = report
                .old_words
                .checked_add(retained_words)
                .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow { generation })?;
            let leases = report
                .old_leases
                .checked_add(lease_count)
                .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow { generation })?;
            report.old_words = words;
            report.old_leases = leases;
        }
    }
    Ok(())
}

#[cfg(test)]
fn initialize_direct_words(
    draft: &mut B5Draft,
    space: DirectSpace,
    words: &[ObjectStorageWord],
    capacity: usize,
    faults: &FaultSelector,
) -> Result<(), B5BuildRejection> {
    if capacity != draft.core().direct(space).words.len() {
        return Err(B5BuildRejection::InvalidAllocationLayout);
    }
    for index in 0..capacity {
        draft.core_mut().direct_mut(space).words[index] = words
            .get(index)
            .copied()
            .unwrap_or_else(ObjectStorageWord::uninitialized);
        #[cfg(test)]
        faults.check(match space {
            DirectSpace::Young => BuildFaultPoint::AfterYoungWord(index + 1),
            DirectSpace::Old => BuildFaultPoint::AfterOldWord(index + 1),
        })?;
    }
    #[cfg(not(test))]
    let _ = faults;
    Ok(())
}

/// Pack one prefix byte of object starts and original placement.
///
/// `shape_at` yields `None` for a slot past the capacity, whose bits stay zero.
#[inline]
fn pack_start_byte<E>(
    byte_index: usize,
    mut shape_at: impl FnMut(usize) -> Result<Option<DirectStartMetadata>, E>,
) -> Result<u8, E> {
    let mut packed = 0_u8;
    for within_byte in 0..STARTS_PER_BYTE {
        let index = byte_index * STARTS_PER_BYTE + within_byte;
        if let Some(shape) = shape_at(index)? {
            packed |= shape.bits() << (within_byte * START_BITS);
        }
    }
    Ok(packed)
}

#[cfg(test)]
fn initialize_start_bytes(
    draft: &mut B5Draft,
    space: DirectSpace,
    starts: &[DirectStartShape],
    faults: &FaultSelector,
) -> Result<(), B5BuildRejection> {
    let capacity = draft.core().direct(space).words.len();
    let byte_len = draft.core().direct(space).starts.len();
    for byte_index in 0..byte_len {
        let packed = pack_start_byte(byte_index, |index| {
            Ok::<_, B5BuildRejection>((index < capacity).then(|| {
                DirectStartMetadata::heap(
                    starts
                        .get(index)
                        .copied()
                        .unwrap_or(DirectStartShape::Vacant),
                )
            }))
        })?;
        draft.core_mut().direct_mut(space).starts[byte_index] = packed;
        #[cfg(test)]
        faults.check(match space {
            DirectSpace::Young => BuildFaultPoint::AfterYoungStartByte(byte_index + 1),
            DirectSpace::Old => BuildFaultPoint::AfterOldStartByte(byte_index + 1),
        })?;
    }
    #[cfg(not(test))]
    let _ = faults;
    Ok(())
}

fn write_resident_descriptor_record(
    draft: &mut B5Draft,
    index: usize,
    record: ResidentDescriptorInput,
) -> Result<DescriptorRecordPlan, B5BuildRejection> {
    let plan = *draft
        .plan
        .records
        .get(index)
        .ok_or(B5BuildRejection::MissingDescriptorInput)?;
    let record = ColdRecord::prepare(record, draft.core().cold.allocator())?;
    write_resident_descriptor_record_at(draft.core_mut(), plan, record)?;
    Ok(plan)
}

fn write_resident_descriptor_record_at(
    core: &mut RegionSetCore,
    plan: DescriptorRecordPlan,
    record: ColdRecord,
) -> Result<(), B5BuildRejection> {
    if plan.kind != record.kind()
        || plan.index > core.cold.len()
        || plan.index >= core.descriptor.cold_capacity
    {
        return Err(B5BuildRejection::MissingDescriptorInput);
    }
    if plan.index == core.cold.len() {
        core.append_record(physical::ColdSlot {
            generation: DescriptorSlotGeneration::INITIAL,
            age: HeapObjectAge::Fresh,
            placement: HeapObjectPlacement::Heap,
            record,
        });
    } else if !core.reuse_vacant_record(plan.index, record) {
        return Err(B5BuildRejection::MissingDescriptorInput);
    }
    Ok(())
}

fn drop_cold_record(record: ColdRecord) {
    #[cfg(test)]
    let kind = record.kind();
    match record {
        ColdRecord::Resource(record) => drop(ControlBox::into_inner(record).into_inner()),
        ColdRecord::WritableBinaryLease(record) => drop(ControlBox::into_inner(record)),
        ColdRecord::MagicRef(record) => drop(ControlBox::into_inner(record).into_inner()),
        record => drop(record),
    }
    #[cfg(test)]
    {
        update_test_lifecycle(|snapshot| snapshot.initialized_records_dropped += 1);
        let selected_kind = DRAFT_RECORD_DROP_PANIC.with(|selected| {
            let mut selected = selected.borrow_mut();
            match selected.as_ref() {
                Some(selected_kind) if *selected_kind == kind => selected.take(),
                _ => None,
            }
        });
        if selected_kind.is_some() {
            std::panic::panic_any(DraftRecordDropPanicPayload);
        }
    }
}

impl ResidentBinaryLeaseRef<'_> {
    #[inline]
    fn validate(self) -> Result<(), BinaryOwnerLeaseRejection> {
        if self.writable_active() {
            self.owner().validate_active_writable()?;
            if self.writable_epoch() == 0 {
                return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
            }
        } else {
            self.owner().validate()?;
        }
        let bits = self
            .owner()
            .accessible_bit_len()
            .ok_or(BinaryOwnerLeaseRejection::BitExtentOverflow)?;
        let accessible_bytes = u64::try_from(self.owner().accessible_bytes().len())
            .map_err(|_| BinaryOwnerLeaseRejection::BitExtentOverflow)?;
        if bits.div_ceil(8) != accessible_bytes {
            return Err(BinaryOwnerLeaseRejection::BitExtentOverflow);
        }
        Ok(())
    }
    #[inline]
    fn validate_process_ownership(self) -> Result<(), DescriptorPayloadRejection> {
        self.validate()
            .map_err(DescriptorPayloadRejection::BinaryLease)?;
        if self.borrowed_immutable() && (self.writable_active() || self.writable_epoch() != 0) {
            return Err(DescriptorPayloadRejection::BorrowedBinaryWriter);
        }
        Ok(())
    }
    #[inline]
    fn retained_words(self) -> usize {
        self.owner().retained_byte_charge() / BEAM_WORD_BYTES
    }
    #[inline]
    fn policy_charge_words(self) -> usize {
        if self.borrowed_immutable() || self.purpose() == BinaryLeasePurpose::TemporaryInline {
            0
        } else {
            self.owner().referenced_byte_size() / BEAM_WORD_BYTES
        }
    }
    #[inline]
    fn admits_writer_epoch(self, epoch: u64) -> bool {
        !self.borrowed_immutable()
            && self.writable_active()
            && epoch != 0
            && epoch == self.writable_epoch()
    }
}

#[cfg(test)]
mod tests;
