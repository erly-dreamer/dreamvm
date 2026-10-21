//! Coallocated process-heap storage and checked value operations.
//!
//! `RegionSetOwner` owns one allocation containing its header, direct words,
//! object-start marks, cold descriptor directory and typed records.
//! `dreamvm-gc::ProcessHeap` embeds one owner and
//! reaches it only through purpose-scoped construction, projection, build,
//! transfer, root, and collection operations. Immutable checked readers validate
//! the selected coordinates, descriptor generations and payloads under the
//! original owner borrow. Raw allocation and destruction remain in this module.
//!
//! Tuple and cons fields live in direct word storage. Numeric, identity,
//! callable, binary, match-context, native-record, Resource and MagicRef
//! payloads use typed descriptors. Flat maps retain ordered resident children;
//! HAMT descriptors retain an immutable `PersistentMapStore`, with detached or
//! hybrid semantic views for their backing and resident overlay children.
//!
//! Build and import transactions prepare and validate their complete output
//! before publishing initialized lengths. Fitting tails preserve existing
//! coordinates; stopped growth and collection relocate live graphs and rewrite
//! the supplied roots before replacing the allocation. Refusal preserves the
//! original owner, and retirement releases each retained payload once.

mod binary_match;
#[cfg(test)]
#[path = "storage/binary_match_range_evidence.rs"]
mod binary_match_range_evidence;
use binary_match::{BinaryMatchLease, PreparedResidentBinaryMatchBacking};
pub use binary_match::{RegionSetScalarBinaryMatch, ResidentBinaryMatchSource};
mod custody;
use custody::{Detached, PinCustody, Seated, validate_semantic_transfer_identity};
mod direct_copy;
mod message_binary;
mod message_flat_map;
pub use direct_copy::RegionSetGraphCopyCommitLoan;
mod flat_copy_size;
mod fragment_copy;
mod shared_copy_size;
mod term_build;
#[cfg(test)]
use term_build::{SelectedTermBuildMapPhase, SelectedTermBuildMapSort, SelectedTermBuildPending};
pub use term_build::{
    SelectedTermBuildProgress, SelectedTermBuildSession, SelectedTermBuildSessionTransfer,
    SelectedTermBuildStep,
};
mod collection;
mod detach;
mod etf_read;
mod exact_equality;
pub use etf_read::{
    RegionSetEtfEncodeIdentity, RegionSetEtfEncodeMapCursor, RegionSetEtfEncodeOutputSource,
    RegionSetEtfEncodeValue,
};
mod inline_exact;
mod persistent_literal_copy;
pub use inline_exact::{RegionSetInlineMapKey, RegionSetInlineMapQuery};
mod lexical_semantic;
mod map_update;
mod message_map_copy;
mod owner_fragment;
mod owner_import;
mod owner_map_point;
mod owner_map_semantic;
mod owner_read;
mod owner_term_build;
mod portable_hash;
mod segment;
mod semantic_pair;
use segment::SegmentGeometry;
pub use segment::{RegionSetSegment, RegionSetSegmentMut, RegionSetSegmentState};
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
    advance_detach_hybrid_materializer, detach_descriptor_family, detach_direct_plan,
    detach_hybrid_generation, detach_region_set_root_batch, detach_vec_payload_bytes,
    encode_detached_execution_word, encode_detached_execution_word_with_occurrence,
    next_detach_manifest_id, prepare_detach_hybrid_materializer,
    refresh_detach_traversal_after_collection, reserve_detach_vec, trace_region_set_detach_cohort,
    validate_detach_binary_lease_key,
};
#[cfg(test)]
use lexical_semantic::validate_lexical_hash_object_arity;
use lexical_semantic::{
    compare_flat_lookup_immediate_tuple, compare_flat_lookup_immediate_word,
    compare_flat_point_immediate_tuple_order, finish_lexical_semantic_pair,
    map_lexical_semantic_rejection, reject_lexical_semantic_pair,
};
use map_update::{
    is_immediate_execution_word, map_map_update_plan_rejection,
    map_map_update_point_build_rejection, map_map_update_point_persistent_rejection,
    map_map_update_point_relocation_rejection, map_overlay_query_rejection,
    map_update_same_portable_word, resident_semantic_root_word, semantic_progress_receipt,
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
    map_term_build_semantic_rejection,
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
use std::alloc::{Layout, alloc, dealloc};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Weak};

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
    BINARY_SYSTEM_LIMIT_BITS, BinaryOwnerLease, BinaryOwnerLeaseRejection,
    BinaryOwnerLeaseRepackFailure, BinaryStorage,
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

use self::fragment_copy::{
    FragmentCopyPlacement, FragmentCopyPlan, FragmentHeapCopyFaultPoint,
    FragmentHeapCopyFaultSelector, FragmentHeapCopyRejection, LiteralResidentCoordinate,
    PlannedFragmentObject, PreparedCopiedFlatMap, PreparedCopiedMapField, PreparedCopiedMapRows,
    PreparedFragmentDescriptor, PreparedFragmentFlatMap,
};
#[cfg(test)]
use self::fragment_copy::{FragmentCopyPlanningReport, ModuleLiteralHamtPlanningReport};
use super::super::AtomResolver;
use super::super::fragment_lifecycle::{
    DetachedInlineTerm, DetachedModuleLiteralOrigin, DetachedTerm, DetachedTermStorage,
    FragmentHeapCopyAdmissionFailure, FragmentHeapCopyAdmissionRejection, FragmentHeapCopySource,
    FragmentHeapCopyTransferFailure, FragmentHeapCopyTransferRejection, FragmentHeapCopyTransit,
    ImmutableLiteralSourceOrigin, IncomingOwnedMessageCopy, OwnedTerm,
    OwnedTermImportBatchPreparationRejection, PreparedOwnedTerm, PreparedOwnedTermCohort,
    PreparedOwnedTermImportBatch, PreparedOwnedTermImportRole, PreparedOwnedTermStorage,
    PreparedSharedModuleLiteralImport, PreparedSharedOwnedTermImport,
    RegionSetDetachBinaryManifestEntry, SealedUniqueFragment, SelectedUniqueFragmentRoot,
    SelectedUniqueFragmentRootBatch, SharedFragmentRoot, SharedRootPublicationRejection,
    UniqueFragmentTransferRejection,
};
#[cfg(test)]
use super::super::fragment_lifecycle::{
    arm_fragment_heap_copy_admission_panic_for_test,
    arm_fragment_heap_copy_rejection_panic_for_test, arm_fragment_heap_copy_retire_panic_for_test,
    arm_fragment_heap_copy_transfer_panic_for_test,
};
use super::super::otp_internal_hash_source;
use super::super::persistent_map::{
    PersistentMapPairRoot, PersistentRoot, PersistentTermValueSource, PortableImmediate,
};
use super::super::persistent_map_store::{
    CanonicalBigInt, CanonicalSmall, ExactFiniteFloat, ExactMapKeySemanticSource, FixedMapKeyState,
    LexicalBoundedMapField, LexicalSocketAddress, LexicalSocketControlMessage, LexicalSocketField,
    LexicalSocketIovPrefix, MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES, OwnedSemanticPairCursor,
    OwnedSemanticPairProgress, PersistentMapCensusScratchReport,
    PersistentMapExternalLeaseObservation, PersistentMapObservation, PersistentMapRejection,
    PersistentMapSnapshotBorrowedSelection, PersistentMapSnapshotCheckpoint,
    PersistentMapSnapshotDirection, PersistentMapSnapshotImport, PersistentMapSnapshotRole,
    PersistentMapSnapshotSelection, PersistentMapStore, PersistentMapUpdateQueryRoute,
    PersistentNestedStoreEdge, PersistentSemanticForest, PersistentSemanticPlan,
    PersistentSemanticPlanBindingSession, PreparedSemanticObject, PreparedSemanticOperation,
    ReachableSemanticBindingFamily, ReachableSemanticBindingNeed, SemanticBinary,
    SemanticBinarySource, SemanticCanonicalIdentity, SemanticEquality, SemanticLocalIdentity,
    SemanticObjectHeader, SemanticResourceIdentity, SemanticScalar, SemanticValue, SemanticWork,
    SocketPersistentObject, compare_scalars, hash_scalar, lexical_atom_map_scalar,
    lexical_binary_bit_len, lexical_bounded_map_field, lexical_bounded_persistent_root,
    lexical_callable_arity, lexical_exact_f64, lexical_fconv_f64, lexical_function_arity_argument,
    lexical_is_tagged_tuple, lexical_otp_utf_sizing_role, lexical_project_iodata,
    lexical_project_persistent_iodata, lexical_socket_address, lexical_socket_controls,
    lexical_socket_iov_prefix, lexical_visit_persistent_list, lexical_visit_projected_list,
    scalar_equal_with, scalar_rank, semantic_compare_prepared_operation,
    semantic_container_copy_words, semantic_hash_prepared_operation,
    semantic_scalar_flat_copy_words, socket_persistent_field, socket_persistent_header,
    socket_persistent_native_field, socket_persistent_root_value,
};
#[cfg(test)]
use super::super::persistent_map_store::{
    PersistentMapFault, arm_fault as arm_persistent_map_fault, arm_semantic_reserve_fault,
    clear_semantic_reserve_fault, semantic_equal_prepared_operation,
};
use super::super::persistent_map_store::{
    lexical_push_binary, lexical_push_float, lexical_push_integer,
};
use super::super::portable_hash_stream::PortableHashVisitor;
#[cfg(test)]
use super::super::structural_fragment::RegionSetDetachStructuralFault;
use super::super::structural_fragment::{
    FRAGMENT_EXTERNAL_IDENTITY_MARKER, FRAGMENT_FUN_METADATA_WORDS, FragmentBigIntSign,
    FragmentObjectShape, FragmentObjectStart, FragmentProjectionRejection, FragmentRootLocation,
    FragmentRootShape, FragmentStorageSealCandidate, ResolvedFragmentRoot,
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
use crate::otp_hamt::{
    BulkKeySemantics, Entry as OtpHamtEntry, KeySemantics, MapKeyHash64, MapKeyHasher64,
    OtpHamtAllocationIdentity, OtpHamtConsumingVisitor, OtpHamtCursorCheckpoint, OtpHamtError,
    OtpHamtMap, OtpHamtPhysicalEvent, OtpHamtQueryRoute, OtpHamtTopologyRewriteMemo, PreplannedRow,
    lexical_atom_hasher, lexical_tuple_hasher,
};

const B5_FORMAT_TAG: u64 = 0b001;
const B5_FORMAT_TAG_MASK: u64 = 0b111;
const DESCRIPTOR_KIND_SHIFT: u32 = 56;
const DESCRIPTOR_WORD_OFFSET_MASK: u64 = (1_u64 << DESCRIPTOR_KIND_SHIFT) - 1;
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

// OTP-29.0.5 erl_bits.h ERL_SUB_BITS_SIZE on 64-bit BEAM:
// size in words of an ErlSubBits (5 words).
pub(super) const ERL_SUB_BITS_WORDS: usize = 5;

// OTP-29.0.5 erl_bits.h ERL_REFC_BITS_SIZE on 64-bit BEAM:
// size in words needed to describe an off-heap binary as a term on the process heap
// (BinRef (3) + ErlSubBits (5) = 8 words).
pub(super) const ERL_REFC_BITS_WORDS: usize = 8;

// OTP-29.0.5 erl_fun.h ERL_FUN_SIZE on 64-bit BEAM:
// size in words of ErlFunThing header (2 words).
pub(super) const ERL_FUN_WORDS: usize = 2;

// OTP-29.0.5 erl_map.h MAP_HEADER_FLATMAP_SZ on 64-bit BEAM:
// size in words of flatmap header (3 words).
pub(super) const MAP_HEADER_FLATMAP_WORDS: usize = 3;

// OTP-29.0.5 erl_record.h RECORD_INST_SIZE(0) on 64-bit BEAM:
// size in words of native record instance header (2 words).
pub(super) const RECORD_INST_HEADER_WORDS: usize = 2;

// OTP-29.0.5 erl_nfunc_sched.h / global.h ERTS_MAGIC_REF_THING_SIZE on 64-bit BEAM:
// size in words of magic ref / resource (3 words).
pub(super) const ERTS_MAGIC_REF_WORDS: usize = 3;

/// Exact typed bits for one finite floating-point value.
#[derive(Clone, Copy)]
#[repr(transparent)]
struct ResidentFloatDescriptor {
    bits: u64,
}

impl ResidentFloatDescriptor {
    fn new(value: f64) -> Result<Self, DescriptorInputRejection> {
        let descriptor = Self {
            bits: value.to_bits(),
        };
        descriptor
            .validate()
            .map_err(DescriptorInputRejection::Float)?;
        Ok(descriptor)
    }

    fn validate(&self) -> Result<(), FloatPayloadRejection> {
        if f64::from_bits(self.bits).is_finite() {
            Ok(())
        } else {
            Err(FloatPayloadRejection::NonFinite)
        }
    }
}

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
}

impl ResidentMagicRefDescriptor {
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
    fn new(identity: Ref, payload: MagicPayload) -> Self {
        Self(Some(ResidentMagicRefDescriptor { identity, payload }))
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
    kind: FunKind,
}

impl ResidentFunDescriptor {
    fn validate(&self) -> Result<(), DescriptorPayloadRejection> {
        if self.kind == FunKind::Local
            && (self.arity > u32::from(u8::MAX)
                || self.children.len() > usize::from(u8::MAX)
                || self
                    .creator
                    .as_ref()
                    .is_some_and(|creator| creator.id() != 0 || creator.serial() != 0))
        {
            return Err(DescriptorPayloadRejection::InvalidFun);
        }
        if self.kind == FunKind::External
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
}

impl ResidentBinaryLeaseDescriptor {
    fn from_validated_owner(generation: BinaryLeaseGeneration, owner: BinaryOwnerLease) -> Self {
        Self {
            owner,
            generation,
            writable_epoch: 0,
            writable_active: false,
            borrowed_immutable: false,
        }
    }

    fn try_active_writable(capacity: usize) -> Result<Self, ()> {
        Ok(Self {
            owner: BinaryOwnerLease::try_active_writable(capacity)?,
            generation: BinaryLeaseGeneration::Young,
            writable_epoch: 1,
            writable_active: true,
            borrowed_immutable: false,
        })
    }

    fn from_seeded_active_writable(owner: BinaryOwnerLease) -> Result<Self, ()> {
        owner.validate_active_writable().map_err(|_| ())?;
        Ok(Self {
            owner,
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
        Ok(Self {
            owner,
            generation,
            writable_epoch: 0,
            writable_active: false,
            borrowed_immutable: false,
        })
    }

    fn validate(&self) -> Result<(), BinaryOwnerLeaseRejection> {
        if self.writable_active {
            self.owner.validate_active_writable()?;
            if self.writable_epoch == 0 {
                return Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch);
            }
        } else {
            self.owner.validate()?;
        }
        let bits = self
            .owner
            .accessible_bit_len()
            .ok_or(BinaryOwnerLeaseRejection::BitExtentOverflow)?;
        let accessible_bytes = u64::try_from(self.owner.accessible_bytes().len())
            .map_err(|_| BinaryOwnerLeaseRejection::BitExtentOverflow)?;
        if bits.div_ceil(8) != accessible_bytes {
            return Err(BinaryOwnerLeaseRejection::BitExtentOverflow);
        }
        Ok(())
    }

    fn validate_process_ownership(&self) -> Result<(), DescriptorPayloadRejection> {
        self.validate()
            .map_err(DescriptorPayloadRejection::BinaryLease)?;
        if self.borrowed_immutable && (self.writable_active || self.writable_epoch != 0) {
            return Err(DescriptorPayloadRejection::BorrowedBinaryWriter);
        }
        Ok(())
    }

    fn retained_words(&self) -> usize {
        self.owner.retained_byte_charge() / BEAM_WORD_BYTES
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
        !self.borrowed_immutable
            && self.writable_active
            && epoch != 0
            && epoch == self.writable_epoch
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
/// `source` must resolve to a direct Binary or BitBinary window in the same
/// owner. The scanner validates that typed edge and rewrites it during stopped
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

/// Physical order retained by a resident flat map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
enum FlatMapPhysicalOrder {
    CanonicalAtBuild = 1,
    RetainedLifecycleOrder = 2,
}

/// Exact resident child owner for one flat map.
#[repr(C)]
struct ResidentFlatMapDescriptor {
    children: ResidentChildren,
    pair_count: usize,
    order: FlatMapPhysicalOrder,
}

impl ResidentFlatMapDescriptor {
    fn new(
        pair_count: usize,
        order: FlatMapPhysicalOrder,
        children: Box<[ExecutionWord]>,
    ) -> Result<Self, DescriptorInputRejection> {
        let expected = pair_count
            .checked_mul(2)
            .ok_or(DescriptorInputRejection::ChildCountOverflow)?;
        if children.len() != expected {
            return Err(DescriptorInputRejection::FlatMapChildCount {
                pair_count,
                children: children.len(),
            });
        }
        Ok(Self {
            children: ResidentChildren::new(children),
            pair_count,
            order,
        })
    }

    fn validate(&self) -> Result<(), DescriptorPayloadRejection> {
        let expected = self
            .pair_count
            .checked_mul(2)
            .ok_or(DescriptorPayloadRejection::ChildCountOverflow)?;
        if self.children.len() != expected {
            return Err(DescriptorPayloadRejection::FlatMapChildCount {
                pair_count: self.pair_count,
                children: self.children.len(),
            });
        }
        Ok(())
    }
}

/// Exact resident child and field-name owner for one native record.
#[repr(C)]
struct ResidentNativeRecordDescriptor {
    module: AtomIndex,
    name: AtomIndex,
    field_names: Box<[AtomIndex]>,
    children: ResidentChildren,
    is_exported: bool,
}

impl ResidentNativeRecordDescriptor {
    fn new(
        module: AtomIndex,
        name: AtomIndex,
        is_exported: bool,
        field_names: Box<[AtomIndex]>,
        children: Box<[ExecutionWord]>,
    ) -> Result<Self, DescriptorInputRejection> {
        if field_names.len() != children.len() {
            return Err(DescriptorInputRejection::NativeRecordChildCount {
                field_names: field_names.len(),
                children: children.len(),
            });
        }
        Ok(Self {
            module,
            name,
            field_names,
            children: ResidentChildren::new(children),
            is_exported,
        })
    }

    fn validate(&self) -> Result<(), DescriptorPayloadRejection> {
        if self.field_names.len() != self.children.len() {
            return Err(DescriptorPayloadRejection::NativeRecordChildCount {
                field_names: self.field_names.len(),
                children: self.children.len(),
            });
        }
        Ok(())
    }
}

/// Immutable HAMT owner selected by `persistent-map-store-v1`.
///
/// A detached record owns one strong edge to the already-validated Store and
/// one edge to its prepublication semantic forest. The forest retains only the
/// exact immutable Store roots and canonical topology needed by lexical reads;
/// it never reconstructs a HAMT or owns the RegionSet. A purpose-private
/// unpublished Hybrid candidate instead owns the immutable Store base, a
/// semantic plan, and an overlay whose tokens name separately traced
/// `ResidentMapOriginDescriptor` key and value words in this RegionSet.
/// Relocation retains the immutable edges and rewrites every resident origin
/// token through the destination inventory. Fresh descriptors start Young;
/// stopped relocation and collection preserve the owner-local binary-lease
/// generation carried by an existing record.
#[repr(C)]
struct HamtDescriptor {
    store: Arc<PersistentMapStore>,
    semantic: HamtSemanticAuthority,
    origins: Arc<ResidentMapOriginOverlay>,
    generation: BinaryLeaseGeneration,
}

enum HamtSemanticAuthority {
    Detached {
        forest: Arc<PersistentSemanticForest>,
        root: usize,
    },
    Hybrid {
        plan: Arc<PersistentSemanticPlan>,
    },
}

impl HamtSemanticAuthority {
    fn retain_for_relocation(&self) -> Self {
        match self {
            Self::Detached { forest, root } => Self::Detached {
                forest: Arc::clone(forest),
                root: *root,
            },
            Self::Hybrid { plan } => Self::Hybrid {
                plan: Arc::clone(plan),
            },
        }
    }
}

/// One process-local key/value pair retained by a resident HAMT overlay.
///
/// The private external tokens stored by the HAMT never project as BEAM
/// values. They select one exact child in this descriptor and carry the slot
/// generation that qualified the token when the overlay was built. Ordinary
/// stopped replacement preserves the slot and generation. Collection rebuilds
/// both the descriptor and every token that names it.
#[repr(C)]
struct ResidentMapOriginDescriptor {
    children: [ExecutionWord; 2],
}

impl ResidentMapOriginDescriptor {
    const KEY_OFFSET: u64 = 1;
    const VALUE_OFFSET: u64 = 2;

    const fn new(children: [ExecutionWord; 2]) -> Self {
        Self { children }
    }

    fn child(&self, offset: u64) -> Option<ExecutionWord> {
        let index = match offset {
            Self::KEY_OFFSET => 0,
            Self::VALUE_OFFSET => 1,
            _ => return None,
        };
        self.children.get(index).copied()
    }
}

/// Exact owner-relative token stored in one process-local HAMT overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResidentMapOriginToken {
    word: ExecutionWord,
    generation: DescriptorSlotGeneration,
}

#[derive(Clone, Copy)]
enum ResidentMapOriginRole {
    Key,
    Value,
}

impl ResidentMapOriginRole {
    const fn offset(self) -> u64 {
        match self {
            Self::Key => ResidentMapOriginDescriptor::KEY_OFFSET,
            Self::Value => ResidentMapOriginDescriptor::VALUE_OFFSET,
        }
    }
}

/// Persistent process-local overlay for changed HAMT entries.
///
/// The detached base Store and this overlay have disjoint key sets. Updating
/// a base key first prunes it from the Store, then inserts the exact incoming
/// origin here. This invariant prevents an overlay from retaining superseded
/// base values or binary leases.
struct ResidentMapOriginOverlay {
    map: OtpHamtMap<ResidentMapOriginToken, ResidentMapOriginToken>,
    lineage: Option<Arc<ResidentMapOriginLineage>>,
}

struct ResidentMapOriginLineage;

impl ResidentMapOriginOverlay {
    const fn empty() -> Self {
        Self {
            map: OtpHamtMap::new(),
            lineage: None,
        }
    }

    fn changed(map: OtpHamtMap<ResidentMapOriginToken, ResidentMapOriginToken>) -> Self {
        Self {
            map,
            lineage: Some(Arc::new(ResidentMapOriginLineage)),
        }
    }

    #[cfg(test)]
    fn hybrid_for_test(map: OtpHamtMap<ResidentMapOriginToken, ResidentMapOriginToken>) -> Self {
        Self::changed(map)
    }

    const fn len(&self) -> usize {
        self.map.len()
    }

    const fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn entries(
        &self,
    ) -> impl Iterator<Item = &OtpHamtEntry<ResidentMapOriginToken, ResidentMapOriginToken>> + '_
    {
        self.map.iter()
    }

    fn observe(&self) -> Result<ResidentMapOriginOverlayObservation, PersistentMapRejection> {
        let mut observation = ResidentMapOriginOverlayObservation {
            overlay_arc_edges: 1,
            known_allocations: 1,
            known_payload_bytes: size_of::<Self>(),
            logical_entries: self.len(),
            arc_header_bytes_unavailable: true,
            allocator_header_bytes_unavailable: true,
            ..ResidentMapOriginOverlayObservation::default()
        };
        if self.lineage.is_some() {
            observation.lineage_arc_edges = 1;
            observation.known_allocations = observation
                .known_allocations
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            observation.known_payload_bytes = observation
                .known_payload_bytes
                .checked_add(size_of::<ResidentMapOriginLineage>())
                .ok_or(PersistentMapRejection::CounterOverflow)?;
        }
        let mut content = MapKeyHasher64::new();
        self.len().hash(&mut content);
        for event in self.map.physical_events() {
            if let Some(identity) = event.allocation_identity() {
                identity.hash(&mut content);
            }
            match event {
                OtpHamtPhysicalEvent::Empty
                | OtpHamtPhysicalEvent::HeadEnd
                | OtpHamtPhysicalEvent::BitmapEnd
                | OtpHamtPhysicalEvent::CollisionEnd
                | OtpHamtPhysicalEvent::CollisionSequenceEnd => {}
                OtpHamtPhysicalEvent::HeadBitmapStart {
                    bitmap,
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    observation.head_allocations = observation
                        .head_allocations
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_allocations = observation
                        .known_allocations
                        .checked_add(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_payload_bytes = observation
                        .known_payload_bytes
                        .checked_add(child_bytes)
                        .and_then(|bytes| bytes.checked_add(node_bytes))
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    bitmap.hash(&mut content);
                    child_count.hash(&mut content);
                }
                OtpHamtPhysicalEvent::HeadArray16Start {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    observation.head_allocations = observation
                        .head_allocations
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_allocations = observation
                        .known_allocations
                        .checked_add(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_payload_bytes = observation
                        .known_payload_bytes
                        .checked_add(child_bytes)
                        .and_then(|bytes| bytes.checked_add(node_bytes))
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    child_count.hash(&mut content);
                }
                OtpHamtPhysicalEvent::BitmapStart {
                    bitmap,
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    observation.bitmap_allocations = observation
                        .bitmap_allocations
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_allocations = observation
                        .known_allocations
                        .checked_add(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_payload_bytes = observation
                        .known_payload_bytes
                        .checked_add(child_bytes)
                        .and_then(|bytes| bytes.checked_add(node_bytes))
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    bitmap.hash(&mut content);
                    child_count.hash(&mut content);
                }
                OtpHamtPhysicalEvent::CollisionStart {
                    hash,
                    len,
                    node_bytes,
                    ..
                } => {
                    observation.collision_allocations = observation
                        .collision_allocations
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_allocations = observation
                        .known_allocations
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_payload_bytes = observation
                        .known_payload_bytes
                        .checked_add(node_bytes)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    hash.hash(&mut content);
                    len.hash(&mut content);
                }
                OtpHamtPhysicalEvent::CollisionSequenceLeafStart {
                    entry_count,
                    entry_bytes,
                    node_bytes,
                    ..
                } => {
                    observation.collision_sequence_leaf_allocations = observation
                        .collision_sequence_leaf_allocations
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_allocations = observation
                        .known_allocations
                        .checked_add(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_payload_bytes = observation
                        .known_payload_bytes
                        .checked_add(node_bytes)
                        .and_then(|bytes| bytes.checked_add(entry_bytes))
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    entry_count.hash(&mut content);
                }
                OtpHamtPhysicalEvent::CollisionSequenceBranchStart {
                    child_count,
                    child_bytes,
                    node_bytes,
                    ..
                } => {
                    observation.collision_sequence_branch_allocations = observation
                        .collision_sequence_branch_allocations
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_allocations = observation
                        .known_allocations
                        .checked_add(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_payload_bytes = observation
                        .known_payload_bytes
                        .checked_add(node_bytes)
                        .and_then(|bytes| bytes.checked_add(child_bytes))
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    child_count.hash(&mut content);
                }
                OtpHamtPhysicalEvent::Entry(entry) => {
                    observation.entry_allocations = observation
                        .entry_allocations
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_allocations = observation
                        .known_allocations
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    observation.known_payload_bytes = observation
                        .known_payload_bytes
                        .checked_add(size_of::<
                            OtpHamtEntry<ResidentMapOriginToken, ResidentMapOriginToken>,
                        >())
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    entry.hash().hash(&mut content);
                    for (role, token) in [entry.key(), entry.value()].into_iter().enumerate() {
                        role.hash(&mut content);
                        observation.resident_roots = observation
                            .resident_roots
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?;
                        token.word.raw().hash(&mut content);
                        token.generation.get().hash(&mut content);
                    }
                }
            }
        }
        if observation.entry_allocations != observation.logical_entries {
            return Err(PersistentMapRejection::InvalidHamtInvariant {
                message: "resident HAMT overlay entry count differs from logical length",
            });
        }
        observation.content_fingerprint = content.finish();
        Ok(observation)
    }
}

impl Drop for ResidentMapOriginOverlay {
    fn drop(&mut self) {
        if self.map.is_empty() {
            return;
        }
        let map = core::mem::take(&mut self.map);
        let mut visitor = OtpHamtConsumingVisitor::new(map);
        visitor.drain(|_, _, _| {});
    }
}

impl HamtDescriptor {
    fn fresh(store: Arc<PersistentMapStore>) -> Result<Self, PersistentMapRejection> {
        let semantic = Arc::new(PersistentSemanticForest::from_store(Arc::clone(&store))?);
        Ok(Self {
            store,
            semantic: HamtSemanticAuthority::Detached {
                forest: semantic,
                root: 0,
            },
            origins: Arc::new(ResidentMapOriginOverlay::empty()),
            generation: BinaryLeaseGeneration::Young,
        })
    }

    fn activated(
        store: Arc<PersistentMapStore>,
        semantic: Arc<PersistentSemanticForest>,
        semantic_root: usize,
    ) -> Result<Self, PersistentMapRejection> {
        semantic.validate_root(semantic_root)?;
        Ok(Self {
            store,
            semantic: HamtSemanticAuthority::Detached {
                forest: semantic,
                root: semantic_root,
            },
            origins: Arc::new(ResidentMapOriginOverlay::empty()),
            generation: BinaryLeaseGeneration::Young,
        })
    }

    fn relocated(
        store: Arc<PersistentMapStore>,
        semantic: HamtSemanticAuthority,
        origins: Arc<ResidentMapOriginOverlay>,
        generation: BinaryLeaseGeneration,
    ) -> Self {
        Self {
            store,
            semantic,
            origins,
            generation,
        }
    }

    #[cfg(test)]
    fn with_generation_for_test(
        store: Arc<PersistentMapStore>,
        generation: BinaryLeaseGeneration,
    ) -> Self {
        let semantic = Arc::new(
            PersistentSemanticForest::from_store(Arc::clone(&store))
                .expect("a test Store has valid semantic topology"),
        );
        Self::relocated(
            store,
            HamtSemanticAuthority::Detached {
                forest: semantic,
                root: 0,
            },
            Arc::new(ResidentMapOriginOverlay::empty()),
            generation,
        )
    }

    fn validate_vm(&self, marker: &PublicationTargetMarker) -> Result<(), HamtDescriptorRejection> {
        if !marker.belongs_to_vm(self.store.vm_domain()) {
            return Err(HamtDescriptorRejection::ForeignVm);
        }
        match (
            &self.semantic,
            self.origins.is_empty(),
            self.origins.lineage.as_ref(),
        ) {
            (HamtSemanticAuthority::Detached { .. }, true, None)
            | (HamtSemanticAuthority::Hybrid { .. }, _, Some(_)) => Ok(()),
            (HamtSemanticAuthority::Detached { .. }, _, _)
            | (HamtSemanticAuthority::Hybrid { .. }, _, _) => {
                Err(HamtDescriptorRejection::SemanticAuthorityMismatch)
            }
        }
    }

    fn detached_semantic(
        &self,
    ) -> Result<(&PersistentSemanticForest, usize), PersistentMapRejection> {
        match &self.semantic {
            HamtSemanticAuthority::Detached { forest, root } if self.origins.is_empty() => {
                Ok((forest, *root))
            }
            HamtSemanticAuthority::Detached { .. } | HamtSemanticAuthority::Hybrid { .. } => {
                Err(PersistentMapRejection::SemanticContract {
                    message: "hybrid resident HAMT requires composite semantic authority",
                })
            }
        }
    }

    fn logical_len(&self) -> Result<usize, PersistentMapRejection> {
        self.store
            .len()
            .checked_add(self.origins.len())
            .ok_or(PersistentMapRejection::CounterOverflow)
    }

    fn semantic_plan(&self) -> &Arc<PersistentSemanticPlan> {
        match &self.semantic {
            HamtSemanticAuthority::Detached { forest, .. } => forest.semantic_plan(),
            HamtSemanticAuthority::Hybrid { plan } => plan,
        }
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    fn observe(&self) -> Result<HamtDescriptorObservation, PersistentMapRejection> {
        let census = self.store.external_lease_census()?;
        let (
            semantic_forest_arc_edges,
            semantic_plan_arc_edges,
            semantic_store_arc_edges,
            known_semantic_payload_bytes,
        ) = match &self.semantic {
            HamtSemanticAuthority::Detached { forest, .. } => (
                1,
                0,
                forest.retained_store_arc_edges(),
                forest.retained_known_payload_bytes(),
            ),
            HamtSemanticAuthority::Hybrid { plan } => {
                (0, 1, 0, plan.observation().retained_known_payload_bytes)
            }
        };
        Ok(HamtDescriptorObservation {
            descriptor_record_bytes: size_of::<Self>(),
            binary_lease_generation: self.generation,
            store_arc_edges: 1,
            semantic_forest_arc_edges,
            semantic_plan_arc_edges,
            semantic_store_arc_edges,
            store_allocations: 1,
            known_store_payload_bytes: size_of::<PersistentMapStore>(),
            known_semantic_payload_bytes,
            origins: self.origins.observe()?,
            arc_header_bytes_unavailable: true,
            allocator_header_bytes_unavailable: true,
            rss_unavailable: true,
            store: census.physical,
            binary_leases: census.observation,
            binary_lease_census_scratch: census.scratch,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HamtDescriptorRejection {
    ForeignVm,
    SemanticAuthorityMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HamtDescriptorObservation {
    descriptor_record_bytes: usize,
    binary_lease_generation: BinaryLeaseGeneration,
    store_arc_edges: usize,
    semantic_forest_arc_edges: usize,
    semantic_plan_arc_edges: usize,
    semantic_store_arc_edges: usize,
    store_allocations: usize,
    known_store_payload_bytes: usize,
    known_semantic_payload_bytes: usize,
    origins: ResidentMapOriginOverlayObservation,
    arc_header_bytes_unavailable: bool,
    allocator_header_bytes_unavailable: bool,
    rss_unavailable: bool,
    store: PersistentMapObservation,
    binary_leases: PersistentMapExternalLeaseObservation,
    binary_lease_census_scratch: PersistentMapCensusScratchReport,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ResidentMapOriginOverlayObservation {
    overlay_arc_edges: usize,
    lineage_arc_edges: usize,
    logical_entries: usize,
    head_allocations: usize,
    bitmap_allocations: usize,
    collision_allocations: usize,
    collision_sequence_leaf_allocations: usize,
    collision_sequence_branch_allocations: usize,
    entry_allocations: usize,
    known_allocations: usize,
    known_payload_bytes: usize,
    resident_roots: usize,
    content_fingerprint: u64,
    arc_header_bytes_unavailable: bool,
    allocator_header_bytes_unavailable: bool,
}

/// Preparation-only carrier for separately typed resident records.
///
/// The enum is consumed while the raw allocation is private. The published
/// owner contains concrete records at their checked offsets, not this enum.
enum ResidentDescriptorInput {
    BigInt(ResidentBigIntDescriptor),
    Float(ResidentFloatDescriptor),
    Ref(ResidentRefDescriptor),
    MagicRef(ContainedMagicRefDescriptor),
    Port(ResidentPortDescriptor),
    Resource(ContainedResourceDescriptor),
    Pid(ResidentPidDescriptor),
    Fun(ResidentFunDescriptor),
    FlatMap(ResidentFlatMapDescriptor),
    MapOrigin(ResidentMapOriginDescriptor),
    BinaryLease(ResidentBinaryLeaseDescriptor),
    MatchContext(ResidentMatchContextDescriptor),
    NativeRecord(ResidentNativeRecordDescriptor),
}

impl ResidentDescriptorInput {
    const fn kind(&self) -> DescriptorRecordKind {
        match self {
            Self::BigInt(_) => DescriptorRecordKind::ResidentBigInt,
            Self::Float(_) => DescriptorRecordKind::ResidentFloat,
            Self::Ref(_) => DescriptorRecordKind::ResidentRef,
            Self::MagicRef(_) => DescriptorRecordKind::ResidentMagicRef,
            Self::Port(_) => DescriptorRecordKind::ResidentPort,
            Self::Resource(_) => DescriptorRecordKind::ResidentResource,
            Self::Pid(_) => DescriptorRecordKind::ResidentPid,
            Self::Fun(_) => DescriptorRecordKind::ResidentFun,
            Self::FlatMap(_) => DescriptorRecordKind::ResidentFlatMap,
            Self::MapOrigin(_) => DescriptorRecordKind::ResidentMapOrigin,
            Self::BinaryLease(_) => DescriptorRecordKind::ResidentBinaryLease,
            Self::MatchContext(_) => DescriptorRecordKind::ResidentMatchContext,
            Self::NativeRecord(_) => DescriptorRecordKind::ResidentNativeRecord,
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
    ResidentBigInt = 0x81,
    ResidentFloat = 0x82,
    ResidentRef = 0x83,
    ResidentMagicRef = 0x84,
    ResidentFun = 0x85,
    ResidentPort = 0x86,
    ResidentResource = 0x87,
    ResidentPid = 0x88,
    ResidentFlatMap = 0x8a,
    HamtMap = 0x8b,
    ResidentBinaryLease = 0x8c,
    ResidentMapOrigin = 0x8d,
    ResidentMatchContext = 0x8e,
    ResidentNativeRecord = 0x8f,
}

impl DescriptorRecordKind {
    const ALL: [Self; 14] = [
        Self::ResidentBigInt,
        Self::ResidentFloat,
        Self::ResidentRef,
        Self::ResidentMagicRef,
        Self::ResidentFun,
        Self::ResidentPort,
        Self::ResidentResource,
        Self::ResidentPid,
        Self::ResidentFlatMap,
        Self::HamtMap,
        Self::ResidentBinaryLease,
        Self::ResidentMapOrigin,
        Self::ResidentMatchContext,
        Self::ResidentNativeRecord,
    ];

    const fn code(self) -> u8 {
        self as u8
    }

    fn from_code(code: u8) -> Result<Self, DescriptorControlRejection> {
        match code {
            0x81 => Ok(Self::ResidentBigInt),
            0x82 => Ok(Self::ResidentFloat),
            0x83 => Ok(Self::ResidentRef),
            0x84 => Ok(Self::ResidentMagicRef),
            0x85 => Ok(Self::ResidentFun),
            0x86 => Ok(Self::ResidentPort),
            0x87 => Ok(Self::ResidentResource),
            0x88 => Ok(Self::ResidentPid),
            0x8a => Ok(Self::ResidentFlatMap),
            0x8b => Ok(Self::HamtMap),
            0x8c => Ok(Self::ResidentBinaryLease),
            0x8d => Ok(Self::ResidentMapOrigin),
            0x8e => Ok(Self::ResidentMatchContext),
            0x8f => Ok(Self::ResidentNativeRecord),
            _ => Err(DescriptorControlRejection::UnknownRecordKind(code)),
        }
    }

    const fn layout(self) -> Layout {
        match self {
            Self::ResidentBigInt => Layout::new::<ResidentBigIntDescriptor>(),
            Self::ResidentFloat => Layout::new::<ResidentFloatDescriptor>(),
            Self::ResidentRef => Layout::new::<ResidentRefDescriptor>(),
            Self::ResidentMagicRef => Layout::new::<ResidentMagicRefDescriptor>(),
            Self::ResidentFun => Layout::new::<ResidentFunDescriptor>(),
            Self::ResidentPort => Layout::new::<ResidentPortDescriptor>(),
            Self::ResidentResource => Layout::new::<ResidentResourceDescriptor>(),
            Self::ResidentPid => Layout::new::<ResidentPidDescriptor>(),
            Self::ResidentFlatMap => Layout::new::<ResidentFlatMapDescriptor>(),
            Self::HamtMap => Layout::new::<HamtDescriptor>(),
            Self::ResidentBinaryLease => Layout::new::<ResidentBinaryLeaseDescriptor>(),
            Self::ResidentMapOrigin => Layout::new::<ResidentMapOriginDescriptor>(),
            Self::ResidentMatchContext => Layout::new::<ResidentMatchContextDescriptor>(),
            Self::ResidentNativeRecord => Layout::new::<ResidentNativeRecordDescriptor>(),
        }
    }
}

/// Closed B5 placement decision for every current term family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum B5FamilyAdmission {
    Immediate,
    DirectCons,
    DirectTuple,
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
        TermFamily::Float => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFloat)
        }
        TermFamily::Ref => B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentRef),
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
        TermFamily::FlatMap => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFlatMap)
        }
        TermFamily::HamtMap => B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::HamtMap),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
struct PackedDescriptorRecordLocator(NonZeroU64);

impl PackedDescriptorRecordLocator {
    fn new(kind: DescriptorRecordKind, byte_offset: usize) -> Result<Self, B5BuildRejection> {
        let layout = kind.layout();
        if layout.align() > align_of::<B5Header>() {
            return Err(B5BuildRejection::UnsupportedRecordAlignment {
                kind,
                alignment: layout.align(),
            });
        }
        if !byte_offset.is_multiple_of(align_of::<u64>()) {
            return Err(B5BuildRejection::DescriptorControl(
                DescriptorControlRejection::UnalignedRecordOffset(byte_offset),
            ));
        }
        let word_offset = byte_offset / size_of::<u64>();
        let word_offset =
            u64::try_from(word_offset).map_err(|_| B5BuildRejection::InvalidAllocationLayout)?;
        if word_offset > DESCRIPTOR_WORD_OFFSET_MASK {
            return Err(B5BuildRejection::InvalidAllocationLayout);
        }
        let raw = (u64::from(kind.code()) << DESCRIPTOR_KIND_SHIFT) | word_offset;
        Ok(Self(NonZeroU64::new(raw).expect(
            "a nonzero descriptor kind makes the locator nonzero",
        )))
    }

    fn decode(self) -> Result<(DescriptorRecordKind, usize), DescriptorControlRejection> {
        let raw = self.0.get();
        let kind = DescriptorRecordKind::from_code((raw >> DESCRIPTOR_KIND_SHIFT) as u8)?;
        let word_offset = raw & DESCRIPTOR_WORD_OFFSET_MASK;
        let byte_offset = usize::try_from(word_offset)
            .ok()
            .and_then(|offset| offset.checked_mul(size_of::<u64>()))
            .ok_or(DescriptorControlRejection::RecordOffsetOverflow)?;
        Ok((kind, byte_offset))
    }

    /// Byte offset of a locator that retirement prevalidation already decoded.
    fn trusted_byte_offset(self) -> usize {
        (self.0.get() & DESCRIPTOR_WORD_OFFSET_MASK) as usize * size_of::<u64>()
    }

    fn trusted_kind(self) -> DescriptorRecordKind {
        DescriptorRecordKind::from_code((self.0.get() >> DESCRIPTOR_KIND_SHIFT) as u8)
            .expect("a published B5 slot retains its validated record kind")
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct ColdDescriptorSlot {
    generation: DescriptorSlotGeneration,
    locator: PackedDescriptorRecordLocator,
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
    assert!(size_of::<PackedDescriptorRecordLocator>() == 8);
    assert!(size_of::<ColdDescriptorSlot>() == 24);
    assert!(align_of::<ColdDescriptorSlot>() == 8);
    assert!(size_of::<ResidentChildren>() == 16);
    assert!(size_of::<ResidentBigIntDescriptor>() == 24);
    assert!(size_of::<ResidentFloatDescriptor>() == 8);
    assert!(size_of::<ResidentRefDescriptor>() == 40);
    assert!(size_of::<MagicPayload>() == 24);
    assert!(size_of::<ResidentMagicRefDescriptor>() == 64);
    assert!(align_of::<ResidentMagicRefDescriptor>() == 8);
    assert!(size_of::<ContainedMagicRefDescriptor>() == 64);
    assert!(size_of::<ResidentFunDescriptor>() == 136);
    assert!(align_of::<ResidentFunDescriptor>() == 8);
    assert!(size_of::<ResidentPortDescriptor>() == 24);
    assert!(size_of::<ResidentResourceDescriptor>() == 32);
    assert!(align_of::<ResidentResourceDescriptor>() == 8);
    assert!(size_of::<ResidentPidDescriptor>() == 24);
    assert!(size_of::<ResidentFlatMapDescriptor>() == 32);
    assert!(size_of::<HamtDescriptor>() == 40);
    assert!(size_of::<ResidentMapOriginDescriptor>() == 16);
    assert!(align_of::<HamtDescriptor>() == 8);
    assert!(size_of::<ResidentBinaryLeaseDescriptor>() == 48);
    assert!(size_of::<ResidentMatchContextDescriptor>() == 24);
    assert!(size_of::<ResidentNativeRecordDescriptor>() == 88);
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

/// Trusted allocation format and requested byte size.
#[derive(Clone, Copy)]
#[repr(transparent)]
struct LayoutFormatWord(NonZeroU64);

impl LayoutFormatWord {
    fn encode(layout: Layout) -> Result<Self, B5BuildRejection> {
        if layout.align() != align_of::<B5Header>() || !layout.size().is_multiple_of(layout.align())
        {
            return Err(B5BuildRejection::InvalidAllocationLayout);
        }
        let size =
            u64::try_from(layout.size()).map_err(|_| B5BuildRejection::InvalidAllocationLayout)?;
        if size & B5_FORMAT_TAG_MASK != 0 {
            return Err(B5BuildRejection::InvalidAllocationLayout);
        }
        let raw = size | B5_FORMAT_TAG;
        Ok(Self(
            NonZeroU64::new(raw).expect("the B5 format tag is nonzero"),
        ))
    }

    fn decode(self) -> Result<Layout, LayoutControlRejection> {
        let raw = self.0.get();
        if raw & B5_FORMAT_TAG_MASK != B5_FORMAT_TAG {
            return Err(LayoutControlRejection::UnknownFormatTag(
                raw & B5_FORMAT_TAG_MASK,
            ));
        }
        let size = usize::try_from(raw & !B5_FORMAT_TAG_MASK)
            .map_err(|_| LayoutControlRejection::InvalidSize)?;
        if size < size_of::<B5Header>() || size % align_of::<B5Header>() != 0 {
            return Err(LayoutControlRejection::InvalidSize);
        }
        Layout::from_size_align(size, align_of::<B5Header>())
            .map_err(|_| LayoutControlRejection::InvalidSize)
    }
}

/// The selected header and weak literal provenance metadata under ADR 0049.
#[repr(C)]
struct B5Header {
    marker: PublicationTargetMarker,
    layout_format: LayoutFormatWord,
    // Coordinates are weak metadata, never additional collection roots.
    literal_origins: Vec<ResidentLiteralOrigin>,
}

const _: () = {
    assert!(size_of::<PublicationTargetMarker>() == 24);
    assert!(align_of::<PublicationTargetMarker>() == 8);
    assert!(size_of::<B5Header>() == 56);
    assert!(align_of::<B5Header>() == 8);
    assert!(size_of::<CanonicalDescriptor>() == 64);
    assert!(align_of::<CanonicalDescriptor>() == 8);
};

#[derive(Clone, Copy)]
#[repr(transparent)]
struct B5Handle(NonNull<B5Header>);

/// Canonical move-only owner of one selected B5 allocation.
///
/// Construction and collection remain private. The type is re-exported only
/// so the scheduler's higher-ranked root admission can borrow the exact owner
/// that the eventual atomic `ProcessHeap` holder will consume.
#[doc(hidden)]
pub struct RegionSetOwner {
    handle: Option<B5Handle>,
}

#[derive(Clone)]
struct ResidentLiteralOrigin {
    origin: ImmutableLiteralSourceOrigin,
    source_root: ResolvedFragmentRoot,
    word: ExecutionWord,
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

// SAFETY: `RegionSetOwner` is the sole published owner of the allocation named
// by its optional handle. Moving the owner transfers that unique destruction
// authority without moving the allocation or changing the provenance retained
// by `NonNull<B5Header>`. Every initialized value that can live in the
// allocation is required to be `Send` by `assert_published_storage_is_send`
// below. Partial drafts and raw handles do not implement `Send`, and every
// projection or mutation operation borrows the owner, so no access authority
// can coexist with its move. The owner remains `!Sync`; destination-thread
// access still requires exclusive owner authority, and final retirement drops
// every initialized record before deallocating the allocation exactly once.
unsafe impl Send for RegionSetOwner {}

const fn assert_published_storage_is_send(kind: DescriptorRecordKind) {
    const fn assert_send<T: Send>() {}

    assert_send::<B5Header>();
    assert_send::<CanonicalDescriptor>();
    assert_send::<LayoutFormatWord>();
    assert_send::<ObjectStorageWord>();
    assert_send::<ExecutionWord>();
    assert_send::<ColdDescriptorSlot>();
    assert_send::<PackedDescriptorRecordLocator>();

    match kind {
        DescriptorRecordKind::ResidentBigInt => assert_send::<ResidentBigIntDescriptor>(),
        DescriptorRecordKind::ResidentFloat => assert_send::<ResidentFloatDescriptor>(),
        DescriptorRecordKind::ResidentRef => assert_send::<ResidentRefDescriptor>(),
        DescriptorRecordKind::ResidentMagicRef => assert_send::<ResidentMagicRefDescriptor>(),
        DescriptorRecordKind::ResidentFun => assert_send::<ResidentFunDescriptor>(),
        DescriptorRecordKind::ResidentPort => assert_send::<ResidentPortDescriptor>(),
        DescriptorRecordKind::ResidentResource => assert_send::<ResidentResourceDescriptor>(),
        DescriptorRecordKind::ResidentPid => assert_send::<ResidentPidDescriptor>(),
        DescriptorRecordKind::ResidentFlatMap => assert_send::<ResidentFlatMapDescriptor>(),
        DescriptorRecordKind::HamtMap => assert_send::<HamtDescriptor>(),
        DescriptorRecordKind::ResidentMapOrigin => {
            assert_send::<ResidentMapOriginDescriptor>();
        }
        DescriptorRecordKind::ResidentBinaryLease => {
            assert_send::<ResidentBinaryLeaseDescriptor>();
        }
        DescriptorRecordKind::ResidentMatchContext => {
            assert_send::<ResidentMatchContextDescriptor>();
        }
        DescriptorRecordKind::ResidentNativeRecord => {
            assert_send::<ResidentNativeRecordDescriptor>();
        }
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
enum B5CollectionOutcome {
    Collected(B5CollectionSuccess),
    Refused {
        owner: RegionSetOwner,
        roots: Box<[ExecutionWord]>,
        trace: Option<PreparedB5CollectionTrace>,
    },
}

struct B5CollectionSuccess {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    report: B5CollectionReport,
    retirement_incident: Option<B5RetirementIncident>,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "exercised only by the dreamvm-term tests")
)]
struct B5CollectionFailure {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    rejection: B5RelocationRejection,
}

#[derive(Clone, Copy)]
enum MapUpdatePointRootCoverage {
    Local,
    Complete,
}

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
    Append {
        result: HamtDescriptor,
        origin: Option<ResidentMapOriginDescriptor>,
        result_plan: DescriptorRecordPlan,
        origin_plan: Option<DescriptorRecordPlan>,
        result_word: ExecutionWord,
        result_root_ordinal: usize,
        new_cold_len: usize,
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
    /// Actual charged young-survivor payload words promoted by this Minor.
    /// Older owned leases can retain a separate process-policy credit.
    pub promoted_binary_words: usize,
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
/// Direct objects and normalized boxed integers contribute once per object.
/// Other cold families remain outside this census. This is an observation of
/// the published owner, not cumulative construction work or physical backing.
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
    /// Young direct words reached only from the selected roots after GC.
    pub young_direct_words_after: usize,
    /// Old direct words reached only from the selected roots after GC.
    pub old_direct_words_after: usize,
    /// Young binary payload words reached only from the selected roots after
    /// GC.
    pub young_binary_words_after: usize,
    /// Old binary payload words reached only from the selected roots after GC.
    pub old_binary_words_after: usize,
}

/// Irreversible successful RegionSet collection publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetCollectionCommit {
    /// Exact generation, graph, root, and virtual-heap observations.
    pub report: RegionSetCollectionReport,
    /// Retirement of an unreachable contained payload panicked after the
    /// replacement owner became authoritative.
    pub retirement_incident: bool,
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
    Integer(NumBigInt),
    Float(f64),
    Binary { bit_start: u64, bit_len: u64 },
}

impl PreparedResidentBinaryMatchValue {
    /// Encode one saved match position without exposing the numeric backend.
    #[must_use]
    pub fn position(bit_position: u64) -> Self {
        Self::Integer(NumBigInt::from(bit_position))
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

impl RegionSetRootAdmissionView<'_> {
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
        let decoded = word.decode().map_err(RegionRootValidationRejection::Word)?;
        match decoded {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => Ok(RegionRootLocus::Immediate),
            DecodedExecutionWord::Direct(reference) => {
                if self.source.is_none() {
                    self.source = Some(
                        LiveB5Source::open_region_set_detach(self.owner)
                            .map_err(map_root_storage_rejection)?,
                    );
                }
                self.source
                    .as_ref()
                    .ok_or(RegionRootValidationRejection::OwnerStorageMalformed)?
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(map_root_storage_rejection)?;
                Ok(RegionRootLocus::Direct)
            }
            DecodedExecutionWord::External(reference) => {
                if self.source.is_none() {
                    self.source = Some(
                        LiveB5Source::open_region_set_detach(self.owner)
                            .map_err(map_root_storage_rejection)?,
                    );
                }
                self.source
                    .as_ref()
                    .ok_or(RegionRootValidationRejection::OwnerStorageMalformed)?
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(map_root_storage_rejection)?;
                Ok(RegionRootLocus::External)
            }
        }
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

impl RetainedBinaryRange {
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
                Some(descriptor.owner.refc_info())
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
                descriptor.owner.native_resource_lease()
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
        let PreparedResidentBinaryMatchBacking::Leased {
            descriptor,
            bit_start,
        } = &self.source.backing
        else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        let bit_start = bit_start
            .checked_add(self.bit_start)
            .and_then(|n| n.checked_add(start))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if !bit_start.is_multiple_of(8) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        Self::from_source(
            RetainedBinaryRangeOrigin::Source,
            PreparedResidentBinaryMatchSource {
                root_alias_eligible: false,
                original_context_cursor: None,
                backing: PreparedResidentBinaryMatchBacking::Leased {
                    descriptor: BinaryMatchLease::Owned(
                        ResidentBinaryLeaseDescriptor::from_validated_owner(
                            BinaryLeaseGeneration::Young,
                            descriptor.owner.clone_exact(),
                        ),
                    ),
                    bit_start,
                },
                bit_len,
                bit_position: 0,
                bit_end: bit_len,
            },
        )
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
        use crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection;
        let (backing, bit_len) = match projection {
            JoinedFragmentBinaryProjection::Inline { bit_len, data, .. } => {
                let len = usize::try_from(bit_len.div_ceil(8))
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(len)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for word in data {
                    let packed = word.scalar_payload_bits().to_be_bytes();
                    let remaining = len - bytes.len();
                    bytes.extend_from_slice(&packed[..remaining.min(packed.len())]);
                }
                if bytes.len() != len {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                (
                    PreparedResidentBinaryMatchBacking::Inline(OwnedBinaryBytes::from_vec(bytes)),
                    bit_len,
                )
            }
            JoinedFragmentBinaryProjection::Leased {
                bit_len,
                bit_start,
                owner,
                ..
            } => {
                let owner = owner
                    .clone_pinned_exact()
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                (
                    PreparedResidentBinaryMatchBacking::Leased {
                        descriptor: BinaryMatchLease::Owned(
                            ResidentBinaryLeaseDescriptor::from_validated_owner(
                                BinaryLeaseGeneration::Young,
                                owner,
                            ),
                        ),
                        bit_start,
                    },
                    bit_len,
                )
            }
        };
        Self::from_source(
            RetainedBinaryRangeOrigin::Source,
            PreparedResidentBinaryMatchSource {
                root_alias_eligible: false,
                original_context_cursor: None,
                backing,
                bit_len,
                bit_position: 0,
                bit_end: bit_len,
            },
        )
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
                        .owner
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
    Node(usize),
}

#[derive(Clone, Copy)]
enum PreparedTermBuildValue {
    ExistingRoot(usize),
    ImportedRole(usize),
    Inline(ExecutionWord),
    Node(usize),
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
        kind: FunKind,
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
        expected: Option<BinaryViewSourceExpectation>,
        bit_position: u64,
        bit_end: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TermBuildBinarySource {
    Refc,
    ExtractedSlice,
    TemporaryWritable,
    MatchContextBacking,
}

enum TermBuildBinaryPayload {
    Inline(OwnedBinaryBytes),
    Leased(ResidentBinaryLeaseDescriptor),
}

#[derive(Clone, Copy)]
enum TermBuildNodePlacement {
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
    /// Cohort outputs require existing inventoried source pins, not fused imports.
    CohortImportedSource,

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
    cohort_outputs: Option<PreparedTermBuildCohortOutputs>,
    values: BuildVec<TermBuildValue>,
    nodes: BuildVec<TermBuildNode>,
    root: usize,
    local_root_count: usize,
    node_placements: BuildBox<TermBuildNodePlacement>,
    direct_starts: BuildBox<DirectStartShape>,
    direct_words: usize,
    allocation_words: usize,
    cold_descriptors: usize,
    young_binary_words: usize,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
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
    cohort_outputs: Option<PreparedTermBuildCohortOutputs>,
    values: BuildVec<TermBuildValue>,
    nodes: BuildVec<TermBuildNode>,
    root: usize,
    local_root_count: usize,
    node_placements: BuildBox<TermBuildNodePlacement>,
    direct_starts: BuildBox<DirectStartShape>,
    direct_words: usize,
    allocation_words: usize,
    cold_descriptors: usize,
    young_binary_words: usize,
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
    cohort_outputs: Option<PreparedTermBuildCohortOutputScratch>,
    values: BuildBox<PreparedTermBuildValue>,
    nodes: BuildVec<TermBuildNode>,
    root: usize,
    node_placements: BuildBox<TermBuildNodePlacement>,
    direct_starts: BuildBox<DirectStartShape>,
    direct_words: usize,
    allocation_words: usize,
    cold_descriptors: usize,
    young_binary_words: usize,
    message_purpose: TermBuildMessagePurpose,
    active_writable_alias: Option<PreparedActiveWritableAlias>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Inert custody of the exact destination-resolved recipe during whole-owner transfer.
/// This carrier exposes no roots or publication and must rejoin the original heap.
#[doc(hidden)]
#[must_use = "a prepared build must restore or retire"]
pub struct PreparedTermBuildTransfer {
    cohort_outputs: Option<PreparedTermBuildCohortOutputScratch>,
    values: BuildBox<PreparedTermBuildValue>,
    nodes: BuildVec<TermBuildNode>,
    root: usize,
    node_placements: BuildBox<TermBuildNodePlacement>,
    direct_starts: BuildBox<DirectStartShape>,
    direct_words: usize,
    allocation_words: usize,
    cold_descriptors: usize,
    young_binary_words: usize,
    message_purpose: TermBuildMessagePurpose,
    active_writable_alias: Option<PreparedActiveWritableAlias>,
}

impl PreparedTermBuildTransfer {
    /// Restore only after the enclosing receipt rejoins the exact original publication.
    #[doc(hidden)]
    pub fn restore(self) -> PreparedTermBuild {
        let Self {
            cohort_outputs,
            values,
            nodes,
            root,
            node_placements,
            direct_starts,
            direct_words,
            allocation_words,
            cold_descriptors,
            young_binary_words,
            message_purpose,
            active_writable_alias,
        } = self;
        PreparedTermBuild {
            cohort_outputs,
            values,
            nodes,
            root,
            node_placements,
            direct_starts,
            direct_words,
            allocation_words,
            cold_descriptors,
            young_binary_words,
            message_purpose,
            active_writable_alias,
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

/// One destination-resolved OwnedTerm cohort plus its enclosing build.
///
/// Imported roles remain private builder inputs. The purpose type can publish
/// only the enclosing selected result through one RegionSet replacement.
#[doc(hidden)]
#[must_use = "a prepared owned-term build must install or retire"]
pub struct PreparedOwnedTermTermBuild {
    imported: PreparedImportedTermBuild,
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
    cohort_outputs: Option<PreparedTermBuildCohortOutputs>,
    local_root_count: usize,
    values: BuildVec<TermBuildValue>,
    nodes: BuildVec<TermBuildNode>,
    root: Option<usize>,
    _brand: PhantomData<fn(&'build mut ()) -> &'build mut ()>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

/// Exact work envelope for canonical map staging.
///
/// The caller owns the scheduler-facing policy. Pair admission, stable merge
/// ordering, duplicate collapse, and each exact semantic comparison consume
/// this finite envelope before a map node can enter the build plan.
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

/// Opaque allocation-free physical progress through one retained map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct RegionSetPersistentMapSnapshotCheckpoint {
    inner: PersistentMapSnapshotCheckpoint,
}

impl RegionSetPersistentMapSnapshotCheckpoint {
    /// Start one representation-order snapshot.
    #[must_use]
    pub const fn initial() -> Self {
        Self {
            inner: PersistentMapSnapshotCheckpoint::Initial,
        }
    }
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

/// Successful atomic destination build.
#[derive(Debug)]
#[doc(hidden)]
pub struct RegionSetTermBuildCommit {
    /// Ordered transaction outputs, present only for a cohort plan.
    #[doc(hidden)]
    pub cohort_outputs: Option<Box<[ExecutionWord]>>,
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
    /// Rewritten complete preexisting roots after the sole owner replacement.
    pub rewritten_existing_roots: Box<[ExecutionWord]>,
    /// Exact destination-owned enclosing result root.
    pub exported_root: ExecutionWord,
    /// Imported role graph and binary virtual-heap observation.
    pub report: RegionSetFragmentInstallReport,
    /// Number of direct objects constructed around the imported roles.
    pub constructed_objects: usize,
    /// Number of direct words constructed around the imported roles.
    pub constructed_words: usize,
    /// Newly constructed tuple/cons, identity and boxed-integer BEAM words.
    pub allocation_words: usize,
    /// A contained old or imported-source owner panicked after publication.
    pub retirement_incident: bool,
}

/// One purpose-bound immutable map snapshot step.
#[derive(Debug)]
#[doc(hidden)]
pub enum RegionSetPersistentMapSnapshotStep {
    /// The exact Store snapshot is empty or already exhausted.
    End,
    /// One selected root was consed directly onto the accumulator.
    Advanced {
        commit: RegionSetTermBuildCommit,
        next_checkpoint: RegionSetPersistentMapSnapshotCheckpoint,
        has_more: bool,
    },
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
    hash_tasks: Vec<PreparedLexicalSemanticHashTask>,
    hash_seen: HashMap<PreparedLexicalSemanticObjectLocus, PreparedLexicalSemanticHashVisit>,
    hash_returned: Option<u64>,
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
    hybrid_semantics: Vec<PreparedLexicalSemanticWorkspaceStorage<D>>,
    hybrid_schedules: Vec<PreparedMapUpdateHybridScheduleIn<D>>,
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
    qualification: Option<Arc<()>>,
    matches: Vec<PreparedGetMapElementsMatchedValue>,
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
    qualification: Arc<()>,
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

/// Publication-bound semantic plan retained for one selected map update.
///
/// The receipt owns only the payload-owner-free plan and weak immutable Store
/// identity. It exposes neither the source word nor any Store, Fragment,
/// descriptor, origin overlay, or candidate root. The current inventoried
/// source is revalidated on every use, so collection may rewrite the source
/// word and overlay allocation without invalidating charged logical progress.
#[doc(hidden)]
pub struct PreparedMapUpdateSemanticPlanReceipt {
    update_generation: u64,
    source_role: usize,
    plan: Arc<PersistentSemanticPlan>,
    source_store: Weak<PersistentMapStore>,
}

struct PreparedRoutedMapLookup {
    generation: u64,
    map_role: usize,
    key: PreparedMapUpdateSemanticReceiptSource,
    purpose: PreparedLexicalSemanticPurpose,
    qualification: Arc<()>,
    receipt: PreparedMapUpdateSemanticPlanReceipt,
    stage: PreparedRoutedMapLookupStage,
    candidate_role: Option<usize>,
}

#[derive(Clone, Copy)]
enum PreparedRoutedMapLookupStage {
    Hash,
    Collision { hash: u64, candidate: usize },
    Matched { hash: u64, candidate: usize },
}

/// Physical source family selected for one resident map update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedMapUpdateSourceKind {
    NonMap,
    Flat,
    Hamt,
}

/// Exact overlay-first collision counts for one current HAMT route.
///
/// The report contains no Store, descriptor, token, or topology authority.
/// It is valid only for the revalidated semantic receipt and current source
/// passed to the call that produced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PreparedMapUpdateCandidateRouteReport {
    overlay_candidates: usize,
    base_candidates: usize,
}

/// Source-free logical route for one postvalidation point mutation.
///
/// Candidate ordinals and the missing-key insertion position are qualified
/// only by the route counts and depths retained beside the receipt. The
/// stopped installer rebuilds those routes from the current inventoried map
/// and creates every physical path copy before publishing one owner swap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedMapUpdatePointRoute {
    Overlay {
        candidate: usize,
    },
    Base {
        candidate: usize,
        insertion: usize,
    },
    Missing {
        insertion: usize,
    },
    FlatReplace {
        pair: usize,
        pair_count: usize,
    },
    FlatInsert {
        insertion: usize,
        pair_count: usize,
    },
    FlatPromote {
        insertion: usize,
        pair_count: usize,
    },
    /// Remove one selected Flat-map pair after exact key matching.
    FlatRemove {
        pair: usize,
        pair_count: usize,
    },
    /// Remove one exact resident overlay candidate.
    OverlayRemove {
        candidate: usize,
    },
    /// Remove one exact persistent-store candidate.
    BaseRemove {
        candidate: usize,
    },
    /// An absent key returns the unchanged source map.
    RemoveMissing,
}

/// Move-only exact hashes for the resident keys in one Flat-to-HAMT point.
///
/// The holder computes one hash per bounded semantic slice and transfers the
/// complete vector only while the stopped point transaction is in flight.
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
    overlay_candidate_count: usize,
    overlay_depth: usize,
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
/// Only logical route metadata and sparse owner bindings persist. The exact
/// Store and resident-origin overlay routes are reborrowed for each bounded
/// call and never enter this workspace. The scheduler may retain this value in
/// the map-update holder across a collection after the rewritten source,
/// immutable plan and Store, and logical routes requalify exactly. It clears
/// on a changed logical route or candidate and before terminal retirement.
#[doc(hidden)]
#[must_use = "a resumable session must resume, transfer, or retire"]
pub struct PreparedMapUpdateCandidateSemanticWorkspaceIn<C: PinCustody> {
    receipt_update_generation: Option<u64>,
    routed_lookup: Option<PreparedRoutedMapLookup>,
    receipt_source: Option<PreparedMapUpdateSemanticReceiptSource>,
    receipt_pair: Option<(
        PreparedMapUpdateSemanticReceiptSource,
        PreparedMapUpdateSemanticReceiptSource,
    )>,
    receipt_plan: Weak<PersistentSemanticPlan>,
    receipt_store: Weak<PersistentMapStore>,
    route_hash: Option<MapKeyHash64>,
    route_base_candidate_count: Option<usize>,
    route_base_depth: Option<usize>,
    route_overlay_candidate_count: Option<usize>,
    route_overlay_depth: Option<usize>,
    candidate: Option<usize>,
    pending_resident_root: Option<PreparedMapUpdateResidentSemanticRootNeed>,
    pending_resident_role: Option<usize>,
    pending_resident_root_after_pair: Option<PreparedMapUpdateResidentSemanticRootNeed>,
    pending_resident_role_after_pair: Option<usize>,
    resident_publication: Option<RegionRootScanIdentity>,
    resident_identities: HashMap<LiveSemanticObject, usize>,
    resident_roles: Vec<usize>,
    pending_resident_identity_capacity: bool,
    flat_snapshot_entry: Option<PreparedMapUpdateFlatSnapshotEntry>,
    hybrid_schedules: Vec<PreparedMapUpdateHybridScheduleIn<C>>,
    cancellation_bindings: Vec<PersistentSemanticPlanBindingSession>,
    hybrid_schedule_indices: HashMap<usize, usize>,
    pending_hybrid_schedule: Option<PreparedMapUpdatePendingHybridSchedule>,
    pending_binding_parent_role: Option<usize>,
    pending_binding_task_target: Option<PreparedMapUpdateSemanticTaskTarget>,
    pending_root_binding: Option<ReachableSemanticBindingFamily>,
    pending_binding_need: Option<ReachableSemanticBindingNeed>,
    bindings: PersistentSemanticPlanBindingSession,
    semantic: PreparedLexicalSemanticWorkspaceIn<C>,
}

#[doc(hidden)]
pub type PreparedMapUpdateCandidateSemanticWorkspace =
    PreparedMapUpdateCandidateSemanticWorkspaceIn<Seated>;

/// Inert custody of the unchanged candidate routes, bindings and semantic work.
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

/// The exact sparse owner family whose source-free capacity must grow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum PreparedMapUpdateSemanticBindingCapacity {
    Fragment,
    NestedStore,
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
    NeedBindingCapacity {
        work_charged: usize,
        family: PreparedMapUpdateSemanticBindingCapacity,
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
    NeedHybridScheduleCapacity {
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
    /// Reduction receipt for all semantic work and root resolutions performed
    /// by this call, using the resident comparison's original accounting.
    pub reductions: usize,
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
    /// Preserve the immutable Store order followed by the Hybrid overlay.
    Representation,
    /// Produce the stable exact BEAM key order used by deterministic encoders.
    ExactKey,
}

/// Source-free entry for one resident map snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PreparedResidentMapSnapshotEntry {
    checkpoint: Option<PreparedMapUpdateHybridEntryCheckpoint>,
    key_role: Option<usize>,
    value_role: Option<usize>,
}

/// Source-free overlay-key prefix selected from one representation snapshot.
/// Each need is requalified by the stopped owner before any cons is written.
#[doc(hidden)]
pub struct PreparedResidentScalarOverlaySnapshotBatch {
    source_role: usize,
    position: usize,
    pair_count: usize,
    needs: Box<[PreparedMapUpdateResidentSemanticRootNeed]>,
}

/// One scalar overlay prefix committed under the complete process inventory.
#[doc(hidden)]
pub struct RegionSetScalarOverlaySnapshotBatchCommit {
    pub commit: RegionSetTermBuildCommit,
    pub associations: usize,
    pub has_more: bool,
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
    NeedBindingCapacity {
        work_charged: usize,
        family: PreparedMapUpdateSemanticBindingCapacity,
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

type PreparedMapUpdateCandidateRoute<'receipt> = (
    &'receipt Arc<PersistentSemanticPlan>,
    PersistentMapUpdateQueryRoute,
    OtpHamtQueryRoute<ResidentMapOriginToken, ResidentMapOriginToken>,
);

/// Owner-free logical receipt for one resident overlay candidate key.
///
/// The receipt contains no execution word, descriptor reference, origin
/// token, Store owner, or RegionSet owner. It may cross a collection because
/// fulfillment rederives the exact current overlay route from the inventoried
/// source root before publishing a child into an inventoried placeholder.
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
    HybridOrder(usize),
    Snapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PreparedMapUpdateHybridEntrySide {
    Key,
    Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedMapUpdateHybridEntryCheckpoint {
    Base(PersistentMapSnapshotCheckpoint),
    Overlay(OtpHamtCursorCheckpoint),
}

#[derive(Clone)]
struct PreparedMapUpdateHybridVersion {
    store: Weak<PersistentMapStore>,
    plan: Weak<PersistentSemanticPlan>,
    overlay: PreparedMapUpdateHybridOverlayVersion,
    base_len: usize,
    overlay_len: usize,
    logical_len: usize,
}

#[derive(Clone)]
enum PreparedMapUpdateHybridOverlayVersion {
    Detached,
    Hybrid {
        origins: Weak<ResidentMapOriginOverlay>,
        lineage: Weak<ResidentMapOriginLineage>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreparedMapUpdateHybridScheduleEntry {
    checkpoint: PreparedMapUpdateHybridEntryCheckpoint,
    key_role: Option<usize>,
    value_role: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreparedMapUpdateFlatSnapshotEntry {
    parent_role: usize,
    pair: usize,
    pair_count: usize,
    key_role: Option<usize>,
    value_role: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedMapUpdateHybridScheduleState {
    DiscoverBase(PersistentMapSnapshotCheckpoint),
    DiscoverOverlay {
        next: Option<OtpHamtCursorCheckpoint>,
        visited: usize,
    },
    Order {
        sorted: usize,
        low: usize,
        high: usize,
    },
    ReadyOrdered,
    ReadyUnordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedMapUpdateHybridScheduleMode {
    Ordered,
    UnorderedHash,
}

struct PreparedMapUpdateHybridScheduleIn<C: PinCustody> {
    parent_role: usize,
    requester: PreparedMapUpdateSemanticTaskTarget,
    version: PreparedMapUpdateHybridVersion,
    entries: Vec<PreparedMapUpdateHybridScheduleEntry>,
    state: PreparedMapUpdateHybridScheduleState,
    mode: PreparedMapUpdateHybridScheduleMode,
    bindings: PersistentSemanticPlanBindingSession,
    order_semantic: PreparedLexicalSemanticWorkspaceIn<C>,
}

type PreparedMapUpdateHybridSchedule = PreparedMapUpdateHybridScheduleIn<Seated>;

#[derive(Clone)]
struct PreparedMapUpdatePendingHybridSchedule {
    parent_role: usize,
    requester: PreparedMapUpdateSemanticTaskTarget,
    version: PreparedMapUpdateHybridVersion,
    mode: PreparedMapUpdateHybridScheduleMode,
}

#[derive(Clone)]
enum PreparedMapUpdateResidentSemanticRootLocus {
    OverlayCandidate {
        hash: MapKeyHash64,
        candidate: usize,
        base_candidate_count: usize,
        base_depth: usize,
        overlay_candidate_count: usize,
        overlay_depth: usize,
        plan: Weak<PersistentSemanticPlan>,
        store: Weak<PersistentMapStore>,
    },
    ObjectField {
        parent_role: usize,
        field: usize,
        loader_order: bool,
        task: PreparedMapUpdateResidentSemanticTaskSide,
        target: PreparedMapUpdateSemanticTaskTarget,
    },
    HybridEntry {
        parent_role: usize,
        pair: usize,
        pair_count: usize,
        side: PreparedMapUpdateHybridEntrySide,
        checkpoint: PreparedMapUpdateHybridEntryCheckpoint,
        version: PreparedMapUpdateHybridVersion,
        task: PreparedMapUpdateResidentSemanticTaskSide,
        target: PreparedMapUpdateSemanticTaskTarget,
    },
    SnapshotEntry {
        parent_role: usize,
        pair: usize,
        pair_count: usize,
        side: PreparedMapUpdateHybridEntrySide,
        checkpoint: PreparedMapUpdateHybridEntryCheckpoint,
        version: PreparedMapUpdateHybridVersion,
    },
    FlatSnapshotEntry {
        parent_role: usize,
        pair: usize,
        pair_count: usize,
        side: PreparedMapUpdateHybridEntrySide,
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
    AdvancedHybridSchedule,
    NeedPairCapacity {
        required_tasks: usize,
        required_seen: usize,
    },
    NeedHybridScheduleCapacity,
    NeedBindingCapacity(PreparedMapUpdateSemanticBindingCapacity),
    NeedResidentRoot(PreparedMapUpdateResidentSemanticRootNeed),
    NeedResidentRootPair([PreparedMapUpdateResidentSemanticRootNeed; 2]),
}

enum PreparedHybridScheduleStep {
    Ready,
    Advanced,
    NeedCapacity,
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
    Activated(Arc<()>),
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
    fn matches_activated_key(&self, qualification: &Arc<()>) -> bool {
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
    RootedStore {
        role: usize,
        object: PreparedSemanticObject,
    },
    HybridBase {
        role: usize,
        pair: usize,
        side: PreparedMapUpdateHybridEntrySide,
        object: PreparedSemanticObject,
    },
    Activated(PreparedSemanticObject),
    Candidate(PreparedSemanticObject),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PreparedLexicalSemanticValueLocus {
    Root,
    RootedRole(usize),
    HybridBaseRoot {
        parent_role: usize,
        pair: usize,
        side: PreparedMapUpdateHybridEntrySide,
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
enum PreparedLexicalSemanticHashTask {
    Value(PreparedLexicalSemanticValueLocus),
    Object {
        object: PreparedLexicalSemanticObjectLocus,
        header: PreparedLexicalSemanticHashHeader,
        arity: usize,
        next: usize,
        state: PreparedLexicalSemanticObjectHashState,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedLexicalSemanticObjectHashState {
    Linear((u64, u64)),
    Map {
        unordered: u64,
        pending_key: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedLexicalSemanticHashHeader {
    Fun(u64),
    Tuple,
    NativeRecord(u64),
    Cons,
    Map(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedLexicalSemanticPairVisit {
    Active,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreparedLexicalSemanticHashVisit {
    Active,
    Done(u64),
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
    Hash {
        value: PreparedLexicalSemanticValueLocus,
        offset: u64,
        state: (u64, u64),
    },
    HeaderPair {
        left: PreparedLexicalSemanticObjectLocus,
        right: PreparedLexicalSemanticObjectLocus,
        field: usize,
        offset: u64,
        relation: PreparedLexicalSemanticRelation,
    },
    HeaderHash {
        object: PreparedLexicalSemanticObjectLocus,
        field: usize,
        offset: u64,
        state: (u64, u64),
    },
}

type PreparedHybridBaseChild = (
    usize,
    usize,
    PreparedMapUpdateHybridEntrySide,
    PreparedSemanticObject,
    usize,
);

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
        identity: (DirectSpace, usize),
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

/// Borrowed metadata and field layout for one exact resident native record.
///
/// The view never exposes execution words or descriptor storage. It is lent
/// only through [`RegionSetTermRef::with_native_record`], so neither metadata
/// addresses nor the source owner can escape the lexical read.
#[doc(hidden)]
pub struct RegionSetNativeRecordRef<'owner> {
    descriptor: &'owner ResidentNativeRecordDescriptor,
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
    // The segment's qualified geometry, when the loan runs under one.
    geometry: Option<SegmentGeometry>,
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
    /// The joined VM-local Fragment lifecycle rejected publication.
    Fragment(FragmentBuildRejection),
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
    promoted_binary_words: usize,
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

// These keys name immutable Stores retained by the original, quiescent
// collection owner. Relocation copies the same Store Arc into the candidate;
// deferred resumption requires that original owner generation and roots.
// The receipts retain no Store and expire with this preparation.
#[derive(Default)]
struct B5CollectionLeaseTotals {
    successful: HashMap<usize, PersistentMapExternalLeaseObservation>,
    #[cfg(all(test, feature = "collection-lease-observation"))]
    reserve_allocation_calls: u64,
    #[cfg(all(test, feature = "collection-lease-observation"))]
    initial_capacity: usize,
}

impl B5CollectionLeaseTotals {
    fn observe(
        &mut self,
        store: &PersistentMapStore,
    ) -> Result<PersistentMapExternalLeaseObservation, B5RelocationRejection> {
        let identity = std::ptr::from_ref(store).addr();
        if let Some(observation) = self.successful.get(&identity) {
            return Ok(*observation);
        }
        let observation = store
            .external_lease_census()
            .map_err(B5RelocationRejection::PersistentMap)?
            .observation;
        #[cfg(all(test, feature = "collection-lease-observation"))]
        let allocations_before = dreamvm_alloc::thread_allocations();
        #[cfg(all(test, feature = "collection-lease-observation"))]
        let reserve =
            dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Other, || {
                self.successful.try_reserve(1)
            });
        #[cfg(not(all(test, feature = "collection-lease-observation")))]
        let reserve = self.successful.try_reserve(1);
        reserve.map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        #[cfg(all(test, feature = "collection-lease-observation"))]
        {
            self.reserve_allocation_calls +=
                dreamvm_alloc::thread_allocations() - allocations_before;
            if self.initial_capacity == 0 {
                self.initial_capacity = self.successful.capacity();
            }
        }
        self.successful.insert(identity, observation);
        Ok(observation)
    }
}

struct PreparedB5CollectionTrace {
    generation: RegionOwnerGeneration,
    descriptor: CanonicalDescriptor,
    mode: B5CollectionMode,
    minor_roots: Vec<ExecutionWord>,
    reachability: B5Reachability,
    lease_totals: B5CollectionLeaseTotals,
    excluded: RegionSetCollectionExcludedReachability,
    // Final original totals already computed for Full/Hibernate exclusion.
    // Keep the fallible generation conversion after admission. No graph or
    // literal mark buffer is retained for geometry alone.
    marked_geometry: Option<(RegionSetHeapWordObservation, usize)>,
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

struct PreparedB5Collection {
    candidate: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    report: B5CollectionReport,
    retirement: B5RetirementPlan,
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
}

enum PreparedFragmentCopy {
    Replacement(PreparedFragmentHeapCopy),
    EmptyMapAppend(PreparedEmptyMapAppend),
    DirectGraphAppend(PreparedDirectFragmentAppend),
}

struct PreparedEmptyMapAppend {
    literal_origins: Option<Vec<ResidentLiteralOrigin>>,
    tail: PreparedTermBuildTail<'static>,
    map: PreparedFragmentFlatMap,
    exported_roots: Box<[ExecutionWord]>,
    binary_vheap_base: RegionSetFragmentInstallVHeapBase,
}

struct PreparedDirectFragmentAppend {
    literal_origins: Option<Vec<ResidentLiteralOrigin>>,
    tail: PreparedTermBuildTail<'static>,
    starts: Box<[DirectStartShape]>,
    exported_roots: Box<[ExecutionWord]>,
    binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    imported_allocation_words: usize,
}

struct MultiFragmentHeapCopySuccess {
    owner: RegionSetOwner,
    existing_roots: Box<[ExecutionWord]>,
    exported_roots: Box<[ExecutionWord]>,
    source_root_counts: Box<[usize]>,
    imported_binary_vheap: B5BinaryVHeapScan,
    replacement_young_binary_words: usize,
    replacement_old_binary_words: usize,
    retirement_incident: Option<B5RetirementIncident>,
    imported_allocation_words: usize,
    placed_in_fragment: bool,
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
        plan: PreparedTermBuild,
    },
    PersistentMapSnapshot(PersistentMapSnapshotBuildPlan),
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

enum PendingPersistentMapSnapshotRole {
    Association {
        key: PendingPersistentMapPairRoot,
        value: PendingPersistentMapPairRoot,
    },
    Root(PendingPersistentMapPairRoot),
}

enum PersistentMapSnapshotBuildRole {
    Association {
        key: PersistentMapPairBuildRoot,
        value: PersistentMapPairBuildRoot,
    },
    Root(PersistentMapPairBuildRoot),
}

struct PersistentMapSnapshotBuildPlan {
    role: PersistentMapSnapshotBuildRole,
    accumulator_root_ordinal: usize,
}

impl PersistentMapSnapshotBuildPlan {
    const fn direct_words(&self) -> usize {
        match &self.role {
            PersistentMapSnapshotBuildRole::Association { .. } => 5,
            PersistentMapSnapshotBuildRole::Root(_) => 2,
        }
    }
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
    cohort_outputs: Option<Box<[ExecutionWord]>>,
    candidate: RegionSetOwner,
    existing_roots: Box<[ExecutionWord]>,
    exported_root: ExecutionWord,
    constructed_objects: usize,
    constructed_words: usize,
    allocation_words: usize,
    replacement_young_binary_words: usize,
    replacement_old_binary_words: usize,
    retirement: B5RetirementPlan,
    active_writable_alias: Option<PreparedActiveWritableAlias>,
}

#[derive(Clone, Copy)]
struct B5RetirementPlan {
    base: NonNull<u8>,
    allocation: Layout,
    cold_len: usize,
    cold_slots_offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum B5RetirementIncident {
    Descriptor(usize),
    Header,
    FragmentSource,
}

struct B5RetirementGuard {
    handle: B5Handle,
    plan: B5RetirementPlan,
    next_record: usize,
    header_pending: bool,
    allocation_pending: bool,
    first_incident: Option<B5RetirementIncident>,
}

impl B5RetirementPlan {
    fn prevalidate(handle: B5Handle) -> Result<Self, B5RelocationRejection> {
        let base = handle.0.cast::<u8>();
        // SAFETY: the sole live handle names the initialized leading header.
        let header = unsafe { &*handle.0.as_ptr() };
        let allocation = header
            .layout_format
            .decode()
            .map_err(B5ProjectionRejection::LayoutControl)?;
        if allocation.size() == size_of::<B5Header>() {
            return Ok(Self {
                base,
                allocation,
                cold_len: 0,
                cold_slots_offset: 0,
            });
        }
        let descriptor = read_canonical_descriptor(base, allocation)?;
        let direct = DirectLayout::reconstruct(descriptor)?;
        if direct.through_cold_slots.size() > allocation.size() {
            return Err(B5ProjectionRejection::AllocationExtentMismatch.into());
        }
        let mut record_layout = direct.through_cold_slots;
        for index in 0..descriptor.cold_len {
            let slot = LiveB5Source::read_slot_raw(
                base,
                allocation,
                direct.cold_slots_offset,
                descriptor.cold_capacity,
                index,
            )?;
            let (kind, observed_offset) = slot.locator.decode()?;
            let (next, expected_offset) = record_layout
                .extend(kind.layout())
                .map_err(|_| B5ProjectionRejection::AllocationExtentMismatch)?;
            if observed_offset != expected_offset {
                return Err(DescriptorControlRejection::WrongRecordOffset {
                    expected: expected_offset,
                    observed: observed_offset,
                }
                .into());
            }
            validate_record_extent(observed_offset, kind.layout(), allocation.size())?;
            record_layout = next;
        }
        if record_layout.pad_to_align().size() > allocation.size() {
            return Err(B5ProjectionRejection::AllocationExtentMismatch.into());
        }
        Ok(Self {
            base,
            allocation,
            cold_len: descriptor.cold_len,
            cold_slots_offset: direct.cold_slots_offset,
        })
    }
}

const COLLECTION_UNMAPPED: usize = usize::MAX;

struct DirectCollectionPlan {
    source_space: DirectSpace,
    source_start: usize,
    source_end: usize,
    destination_by_source_start: Vec<usize>,
    destination_starts: Vec<DirectStartMetadata>,
    destination_space: DirectSpace,
    destination_offset: usize,
    live_words: usize,
    fragment_words: usize,
    live_objects: usize,
}

struct ColdCollectionPlan {
    destination_by_source_slot: Vec<usize>,
    destination_generations: Vec<DescriptorSlotGeneration>,
    record_kinds: Vec<DescriptorRecordKind>,
}

struct B5CollectionPlan {
    young_survivors: DirectCollectionPlan,
    young_allocations: DirectCollectionPlan,
    old: DirectCollectionPlan,
    cold: ColdCollectionPlan,
    mode: B5CollectionMode,
    literal_release: Option<LiteralReleaseSelection>,
}

struct LiteralReleaseSelection {
    source: Arc<super::super::persistent_map::PersistentTermValueSource>,
    cold: Vec<u8>,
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

const _: () = {
    assert!(size_of::<B5Handle>() == 8);
    assert!(align_of::<B5Handle>() == 8);
    assert!(size_of::<Option<B5Handle>>() == 8);
    assert!(size_of::<RegionSetOwner>() == 8);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum DirectStartShape {
    Vacant = 0,
    Interior = 1,
    Boxed = 2,
    Cons = 3,
}

impl DirectStartShape {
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
}

impl DirectStartMetadata {
    fn allocated(shape: DirectStartShape, placement: HeapObjectPlacement) -> Self {
        Self {
            shape,
            placement: if matches!(shape, DirectStartShape::Boxed | DirectStartShape::Cons) {
                placement
            } else {
                HeapObjectPlacement::Heap
            },
        }
    }

    fn heap(shape: DirectStartShape) -> Self {
        Self {
            shape,
            placement: HeapObjectPlacement::Heap,
        }
    }

    fn bits(self) -> u8 {
        self.shape as u8 | ((self.placement == HeapObjectPlacement::Fragment) as u8) << 2
    }

    fn from_bits(bits: u8) -> Result<Self, B5ProjectionRejection> {
        let shape = DirectStartShape::from_bits(bits & 0b11)?;
        let placement = if bits & 0b0100 == 0 {
            HeapObjectPlacement::Heap
        } else {
            if !matches!(shape, DirectStartShape::Boxed | DirectStartShape::Cons) {
                return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
            }
            HeapObjectPlacement::Fragment
        };
        if bits & 0b1000 != 0 {
            return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
        }
        Ok(Self { shape, placement })
    }
}

struct FreshDirectInput {
    words: Box<[ObjectStorageWord]>,
    starts: Box<[DirectStartShape]>,
    capacity: usize,
}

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

struct FreshB5Input {
    young: FreshDirectInput,
    old: FreshDirectInput,
    resident_descriptors: Box<[Option<ResidentDescriptorInput>]>,
    hamt_descriptors: Box<[FreshHamtDescriptorInput]>,
    descriptor_capacity: usize,
}

/// Copy-only preparation metadata identifying one typed input inventory.
///
/// The metadata never owns a descriptor. Resident records and detached HAMT
/// owners therefore retain their distinct access and auto-trait laws through
/// the complete fallible build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FreshDescriptorInputIndex {
    Resident(usize),
    Hamt(usize),
}

/// One detached-only input and its final dense-directory position.
///
/// The inventory is sorted by `slot_index`; all other positions are occupied
/// by the resident inventory in its existing order. This preserves arbitrary
/// physical record order without putting either owner form in an owning enum.
struct FreshHamtDescriptorInput {
    slot_index: usize,
    descriptor: Option<HamtDescriptor>,
}

impl FreshB5Input {
    fn empty() -> Self {
        Self {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        }
    }

    fn is_header_only(&self) -> bool {
        self.young.capacity() == 0 && self.old.capacity() == 0 && self.descriptor_capacity == 0
    }

    fn descriptor_len(&self) -> Result<usize, B5BuildRejection> {
        self.resident_descriptors
            .len()
            .checked_add(self.hamt_descriptors.len())
            .ok_or(B5BuildRejection::InvalidAllocationLayout)
    }

    fn descriptor_input_index(&self, index: usize) -> Option<FreshDescriptorInputIndex> {
        if let Some((hamt_index, _)) = self
            .hamt_descriptors
            .iter()
            .enumerate()
            .find(|(_, input)| input.slot_index == index)
        {
            return Some(FreshDescriptorInputIndex::Hamt(hamt_index));
        }
        let preceding_hamts = self
            .hamt_descriptors
            .iter()
            .take_while(|input| input.slot_index < index)
            .count();
        index
            .checked_sub(preceding_hamts)
            .filter(|index| *index < self.resident_descriptors.len())
            .map(FreshDescriptorInputIndex::Resident)
    }

    fn validate_descriptor_order(&self) -> Result<(), B5BuildRejection> {
        let descriptor_len = self.descriptor_len()?;
        let mut previous: Option<usize> = None;
        for input in &self.hamt_descriptors {
            if input.slot_index >= descriptor_len {
                return Err(B5BuildRejection::HamtDescriptorSlotOutOfBounds {
                    slot_index: input.slot_index,
                    descriptor_len,
                });
            }
            if let Some(previous_slot_index) = previous
                && input.slot_index <= previous_slot_index
            {
                return Err(B5BuildRejection::HamtDescriptorSlotsNotStrictlyIncreasing {
                    previous_slot_index,
                    slot_index: input.slot_index,
                });
            }
            if input.descriptor.is_none() {
                return Err(B5BuildRejection::MissingHamtDescriptor {
                    slot_index: input.slot_index,
                });
            }
            previous = Some(input.slot_index);
        }
        Ok(())
    }

    fn validate_external_domains(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<(), B5BuildRejection> {
        self.validate_descriptor_order()?;
        let descriptor_len = self.descriptor_len()?;
        for dense_index in 0..descriptor_len {
            let one_based_slot = dense_index
                .checked_add(1)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            match self
                .descriptor_input_index(dense_index)
                .ok_or(B5BuildRejection::MissingDescriptorInput)?
            {
                FreshDescriptorInputIndex::Resident(resident_index) => {
                    let input = self
                        .resident_descriptors
                        .get(resident_index)
                        .and_then(Option::as_ref)
                        .ok_or(B5BuildRejection::MissingDescriptorInput)?;
                    if let ResidentDescriptorInput::MagicRef(descriptor) = input {
                        descriptor.get().validate_lease(lease).map_err(|_| {
                            B5BuildRejection::ForeignInternalMagicRef { one_based_slot }
                        })?;
                    }
                }
                FreshDescriptorInputIndex::Hamt(hamt_index) => {
                    let input = self
                        .hamt_descriptors
                        .get(hamt_index)
                        .ok_or(B5BuildRejection::MissingDescriptorInput)?;
                    let descriptor = input.descriptor.as_ref().ok_or(
                        B5BuildRejection::MissingHamtDescriptor {
                            slot_index: input.slot_index,
                        },
                    )?;
                    if !lease.belongs_to_vm(descriptor.store.vm_domain()) {
                        return Err(B5BuildRejection::ForeignPersistentMapStore { one_based_slot });
                    }
                    descriptor.store.external_lease_census().map_err(|error| {
                        B5BuildRejection::PersistentMapStore {
                            one_based_slot,
                            error,
                        }
                    })?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct DescriptorRecordPlan {
    kind: DescriptorRecordKind,
    offset: usize,
}

struct B5LayoutPlan {
    allocation: Layout,
    descriptor_offset: Option<usize>,
    young_words_offset: Option<usize>,
    young_starts_offset: Option<usize>,
    young_start_bytes: usize,
    old_words_offset: Option<usize>,
    old_starts_offset: Option<usize>,
    old_start_bytes: usize,
    cold_slots_offset: Option<usize>,
    records: Box<[DescriptorRecordPlan]>,
}

impl B5LayoutPlan {
    fn prepare(input: &FreshB5Input) -> Result<Self, B5BuildRejection> {
        validate_direct_input(&input.young, DirectSpace::Young)?;
        validate_direct_input(&input.old, DirectSpace::Old)?;
        let descriptor_len = input.descriptor_len()?;
        input.validate_descriptor_order()?;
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
        for index in 0..descriptor_len {
            match input
                .descriptor_input_index(index)
                .ok_or(B5BuildRejection::MissingDescriptorInput)?
            {
                FreshDescriptorInputIndex::Resident(index) => kinds.push(
                    input.resident_descriptors[index]
                        .as_ref()
                        .ok_or(B5BuildRejection::MissingDescriptorInput)?
                        .kind(),
                ),
                FreshDescriptorInputIndex::Hamt(index) => {
                    input.hamt_descriptors[index].descriptor.as_ref().ok_or(
                        B5BuildRejection::MissingHamtDescriptor {
                            slot_index: input.hamt_descriptors[index].slot_index,
                        },
                    )?;
                    kinds.push(DescriptorRecordKind::HamtMap);
                }
            }
        }
        Self::prepare_descriptor(descriptor, &kinds)
    }

    fn prepare_descriptor(
        descriptor: Option<CanonicalDescriptor>,
        kinds: &[DescriptorRecordKind],
    ) -> Result<Self, B5BuildRejection> {
        Self::prepare_descriptor_with_record_reserve(descriptor, kinds, 0)
    }

    /// Back already selected resident directory capacity with typed record
    /// bytes. This does not choose a new slot capacity or affect fresh owners.
    fn resident_record_reserve(
        descriptor: CanonicalDescriptor,
        existing_reserve: usize,
    ) -> Result<usize, B5BuildRejection> {
        let spare = descriptor
            .cold_capacity
            .checked_sub(descriptor.cold_len)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        // Include each append's possible leading alignment padding, regardless
        // of the preceding record's extent. The allocation still needs to
        // satisfy every admitted record alignment.
        let mut record_extent = 0;
        for kind in DescriptorRecordKind::ALL {
            let layout = kind.layout();
            if layout.align() > Layout::new::<B5Header>().align() {
                return Err(B5BuildRejection::InvalidAllocationLayout);
            }
            let extent = layout
                .size()
                .checked_add(layout.align() - 1)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            record_extent = record_extent.max(extent);
        }
        let reserve = spare
            .checked_mul(record_extent)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        Ok(existing_reserve.max(reserve))
    }

    /// Reserve uninitialized bytes after the dense record prefix in the same
    /// B5 allocation. Only a stopped owner transaction may later initialize
    /// that tail and extend `cold_len`; the published record directory still
    /// names exactly the initialized prefix.
    fn prepare_descriptor_with_record_reserve(
        descriptor: Option<CanonicalDescriptor>,
        kinds: &[DescriptorRecordKind],
        record_reserve_bytes: usize,
    ) -> Result<Self, B5BuildRejection> {
        if let Some(descriptor) = descriptor {
            validate_canonical_descriptor_for_build(descriptor)?;
            if descriptor.cold_len != kinds.len() {
                return Err(B5BuildRejection::MissingDescriptorInput);
            }
        } else if !kinds.is_empty() || record_reserve_bytes != 0 {
            return Err(B5BuildRejection::MissingDescriptorInput);
        }

        let header = Layout::new::<B5Header>();
        let Some(descriptor) = descriptor else {
            return Ok(Self {
                allocation: header,
                descriptor_offset: None,
                young_words_offset: None,
                young_starts_offset: None,
                young_start_bytes: 0,
                old_words_offset: None,
                old_starts_offset: None,
                old_start_bytes: 0,
                cold_slots_offset: None,
                records: Box::new([]),
            });
        };

        let (layout, descriptor_offset) = extend(header, Layout::new::<CanonicalDescriptor>())?;
        let (layout, young_words_offset) = extend(
            layout,
            array_layout::<ObjectStorageWord>(descriptor.young_capacity)?,
        )?;
        let young_start_bytes = packed_start_bytes(descriptor.young_capacity)?;
        let (layout, young_starts_offset) = extend(layout, array_layout::<u8>(young_start_bytes)?)?;
        let (layout, old_words_offset) = extend(
            layout,
            array_layout::<ObjectStorageWord>(descriptor.old_capacity)?,
        )?;
        let old_start_bytes = packed_start_bytes(descriptor.old_capacity)?;
        let (layout, old_starts_offset) = extend(layout, array_layout::<u8>(old_start_bytes)?)?;
        let (mut layout, cold_slots_offset) = extend(
            layout,
            array_layout::<ColdDescriptorSlot>(descriptor.cold_capacity)?,
        )?;

        let mut records = Vec::new();
        records
            .try_reserve_exact(kinds.len())
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        if !has_exact_capacity(&records, kinds.len()) {
            return Err(B5BuildRejection::AllocationFailure);
        }
        for &kind in kinds {
            let record_layout = kind.layout();
            if record_layout.align() > header.align() {
                return Err(B5BuildRejection::UnsupportedRecordAlignment {
                    kind,
                    alignment: record_layout.align(),
                });
            }
            let (next, offset) = extend(layout, record_layout)?;
            PackedDescriptorRecordLocator::new(kind, offset)?;
            records.push(DescriptorRecordPlan { kind, offset });
            layout = next;
        }
        let (layout, _) = extend(layout, array_layout::<u8>(record_reserve_bytes)?)?;
        let allocation = layout.pad_to_align();
        LayoutFormatWord::encode(allocation)?;

        Ok(Self {
            allocation,
            descriptor_offset: Some(descriptor_offset),
            young_words_offset: Some(young_words_offset),
            young_starts_offset: Some(young_starts_offset),
            young_start_bytes,
            old_words_offset: Some(old_words_offset),
            old_starts_offset: Some(old_starts_offset),
            old_start_bytes,
            cold_slots_offset: Some(cold_slots_offset),
            records: finish_exact_box(records, kinds.len())
                .map_err(|_| B5BuildRejection::AllocationFailure)?,
        })
    }

    fn canonical_descriptor(&self, input: &FreshB5Input) -> Option<CanonicalDescriptor> {
        self.descriptor_offset.map(|_| CanonicalDescriptor {
            young_len: input.young.len(),
            young_fragment_words: 0,
            young_survivor_words: 0,
            young_capacity: input.young.capacity(),
            old_len: input.old.len(),
            old_capacity: input.old.capacity(),
            cold_len: input
                .descriptor_len()
                .expect("a prepared input retains its checked descriptor length"),
            cold_capacity: input.descriptor_capacity,
        })
    }
}

#[derive(Clone, Copy)]
struct DirectLayout {
    descriptor_offset: usize,
    young_words_offset: usize,
    young_starts_offset: usize,
    young_start_bytes: usize,
    old_words_offset: usize,
    old_starts_offset: usize,
    old_start_bytes: usize,
    cold_slots_offset: usize,
    through_cold_slots: Layout,
}

impl DirectLayout {
    fn reconstruct(descriptor: CanonicalDescriptor) -> Result<Self, B5ProjectionRejection> {
        validate_canonical_descriptor(descriptor)?;
        let header = Layout::new::<B5Header>();
        let (layout, descriptor_offset) =
            extend_projection(header, Layout::new::<CanonicalDescriptor>())?;
        let (layout, young_words_offset) = extend_projection(
            layout,
            array_layout_projection::<ObjectStorageWord>(descriptor.young_capacity)?,
        )?;
        let young_start_bytes = packed_start_bytes_projection(descriptor.young_capacity)?;
        let (layout, young_starts_offset) =
            extend_projection(layout, array_layout_projection::<u8>(young_start_bytes)?)?;
        let (layout, old_words_offset) = extend_projection(
            layout,
            array_layout_projection::<ObjectStorageWord>(descriptor.old_capacity)?,
        )?;
        let old_start_bytes = packed_start_bytes_projection(descriptor.old_capacity)?;
        let (layout, old_starts_offset) =
            extend_projection(layout, array_layout_projection::<u8>(old_start_bytes)?)?;
        let (through_cold_slots, cold_slots_offset) = extend_projection(
            layout,
            array_layout_projection::<ColdDescriptorSlot>(descriptor.cold_capacity)?,
        )?;
        Ok(Self {
            descriptor_offset,
            young_words_offset,
            young_starts_offset,
            young_start_bytes,
            old_words_offset,
            old_starts_offset,
            old_start_bytes,
            cold_slots_offset,
            through_cold_slots,
        })
    }
}

struct LiveB5Source<'owner> {
    base: NonNull<u8>,
    allocation: Layout,
    descriptor: CanonicalDescriptor,
    direct: DirectLayout,
    records: Option<Box<[DescriptorRecordPlan]>>,
    literal_origins: &'owner [ResidentLiteralOrigin],
    // Set only for a source a segment built: the segment holds a strong edge
    // to the owner's term domain, so reads need not prove it live again.
    domain_pinned: bool,
    _owner: PhantomData<&'owner RegionSetOwner>,
}

struct QualifiedResidentMapOrigin<'owner> {
    source_index: usize,
    descriptor: &'owner ResidentMapOriginDescriptor,
    offset: u64,
}

impl<'owner> LiveB5Source<'owner> {
    fn open(owner: &'owner RegionSetOwner) -> Result<Self, B5RelocationRejection> {
        #[cfg(feature = "test-observability")]
        crate::storage_access_observation::note_source_opening();
        let (base, allocation) = owner.live_base_and_layout()?;
        if allocation.size() == size_of::<B5Header>() {
            return Ok(Self {
                base,
                allocation,
                descriptor: CanonicalDescriptor::default(),
                direct: DirectLayout::reconstruct(CanonicalDescriptor::default())?,
                records: Some(Box::new([])),
                literal_origins: &owner.live_header()?.literal_origins,
                domain_pinned: false,
                _owner: PhantomData,
            });
        }
        let descriptor = read_canonical_descriptor(base, allocation)?;
        let direct = DirectLayout::reconstruct(descriptor)?;
        if direct.through_cold_slots.size() > allocation.size() {
            return Err(B5ProjectionRejection::AllocationExtentMismatch.into());
        }

        let mut records = Vec::new();
        records
            .try_reserve_exact(descriptor.cold_len)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        if !has_exact_capacity(&records, descriptor.cold_len) {
            return Err(B5BuildRejection::AllocationFailure.into());
        }
        let mut record_layout = direct.through_cold_slots;
        for index in 0..descriptor.cold_len {
            let slot = Self::read_slot_raw(
                base,
                allocation,
                direct.cold_slots_offset,
                descriptor.cold_capacity,
                index,
            )?;
            let (kind, observed_offset) = slot.locator.decode()?;
            let (next, expected_offset) = record_layout
                .extend(kind.layout())
                .map_err(|_| B5ProjectionRejection::AllocationExtentMismatch)?;
            if observed_offset != expected_offset {
                return Err(DescriptorControlRejection::WrongRecordOffset {
                    expected: expected_offset,
                    observed: observed_offset,
                }
                .into());
            }
            validate_record_extent(observed_offset, kind.layout(), allocation.size())?;
            records.push(DescriptorRecordPlan {
                kind,
                offset: observed_offset,
            });
            record_layout = next;
        }
        if record_layout.pad_to_align().size() > allocation.size() {
            return Err(B5ProjectionRejection::AllocationExtentMismatch.into());
        }

        Ok(Self {
            base,
            allocation,
            descriptor,
            direct,
            records: Some(
                finish_exact_box(records, descriptor.cold_len)
                    .map_err(|_| B5BuildRejection::AllocationFailure)?,
            ),
            literal_origins: &owner.live_header()?.literal_origins,
            domain_pinned: false,
            _owner: PhantomData,
        })
    }

    /// The qualified geometry of this source, for a segment to keep.
    fn geometry(&self) -> SegmentGeometry {
        SegmentGeometry {
            allocation: self.allocation,
            descriptor: self.descriptor,
            direct: self.direct,
        }
    }

    /// Rebuild a detach source from geometry the owner's segment qualified.
    ///
    /// Re-derives the base and the literal-origin slice from the live handle;
    /// the geometry is current because the segment re-qualifies it whenever
    /// the owner could have changed.
    fn from_geometry(
        owner: &'owner RegionSetOwner,
        geometry: &SegmentGeometry,
    ) -> Result<Self, B5RelocationRejection> {
        let handle = owner.handle.ok_or(B5ProjectionRejection::Closed)?;
        Ok(Self {
            base: handle.0.cast::<u8>(),
            allocation: geometry.allocation,
            descriptor: geometry.descriptor,
            direct: geometry.direct,
            records: None,
            literal_origins: &owner.live_header()?.literal_origins,
            domain_pinned: true,
            _owner: PhantomData,
        })
    }

    /// A detach source, from a segment's geometry when it has one.
    fn open_detach_in(
        owner: &'owner RegionSetOwner,
        geometry: Option<&SegmentGeometry>,
    ) -> Result<Self, B5RelocationRejection> {
        match geometry {
            Some(geometry) => Self::from_geometry(owner, geometry),
            None => Self::open_region_set_detach(owner),
        }
    }

    fn open_region_set_detach(
        owner: &'owner RegionSetOwner,
    ) -> Result<Self, B5RelocationRejection> {
        #[cfg(feature = "test-observability")]
        crate::storage_access_observation::note_source_opening();
        let (base, allocation) = owner.live_base_and_layout()?;
        if allocation.size() == size_of::<B5Header>() {
            return Ok(Self {
                base,
                allocation,
                descriptor: CanonicalDescriptor::default(),
                direct: DirectLayout::reconstruct(CanonicalDescriptor::default())?,
                records: None,
                literal_origins: &owner.live_header()?.literal_origins,
                domain_pinned: false,
                _owner: PhantomData,
            });
        }
        let descriptor = read_canonical_descriptor(base, allocation)?;
        let direct = DirectLayout::reconstruct(descriptor)?;
        if direct.through_cold_slots.size() > allocation.size() {
            return Err(B5ProjectionRejection::AllocationExtentMismatch.into());
        }
        Ok(Self {
            base,
            allocation,
            descriptor,
            direct,
            records: None,
            literal_origins: &owner.live_header()?.literal_origins,
            domain_pinned: false,
            _owner: PhantomData,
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
        fragment
            .detached_module_literal_origins()
            .iter()
            .find(|entry| {
                entry.detached_root == root.root_location()
                    && fragment.can_borrow_literal_origin(&entry.origin)
            })
            .map(|entry| (&entry.origin, entry.source_root))
    }

    fn lookup_borrowed_literal_origin(
        &self,
        qualification: &Arc<()>,
        vm: &crate::VmIdentityDomain,
        fragment: crate::execution_word::UniqueFragmentIdentity,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<ExecutionWord>, FragmentHeapCopyRejection> {
        // The search is logarithmic over the origins this process's own
        // literals created, not work proportional to the term, so it charges
        // nothing: a reused literal costs no reductions, as in OTP.
        let first = self.literal_origins.partition_point(|entry| {
            entry
                .origin
                .compare_fragment(fragment)
                .then_with(|| entry.source_root.compare_origin_key(root))
                .is_lt()
        });
        let Some(entry) = self.literal_origins[first..]
            .iter()
            .take_while(|entry| {
                entry
                    .origin
                    .compare_fragment(fragment)
                    .then_with(|| entry.source_root.compare_origin_key(root))
                    .is_eq()
            })
            .find(|entry| {
                entry.source_root == root
                    && entry
                        .origin
                        .matches_borrowed_literal(qualification, vm, fragment)
            })
        else {
            return Ok(None);
        };
        let location = RelocationWordLocation::Root(0);
        match entry
            .word
            .decode()
            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
        {
            DecodedExecutionWord::Direct(reference) => {
                self.direct_coordinate(reference, location)
                    .map_err(map_fragment_relocation_rejection)?;
            }
            DecodedExecutionWord::External(reference) => {
                self.validate_external(reference, location)
                    .map_err(map_fragment_relocation_rejection)?;
            }
            _ => return Err(FragmentHeapCopyRejection::InvalidReference),
        }
        Ok(Some(entry.word))
    }

    fn lookup_literal_origin_charging(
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
        let first = self.literal_origins.partition_point(|entry| {
            charge(128);
            entry
                .origin
                .compare_origin(origin)
                .then_with(|| entry.source_root.compare_origin_key(source_root))
                .is_lt()
        });
        let Some(entry) = self.literal_origins[first..]
            .iter()
            .take_while(|entry| {
                charge(128);
                entry
                    .origin
                    .compare_origin(origin)
                    .then_with(|| entry.source_root.compare_origin_key(source_root))
                    .is_eq()
            })
            .find(|entry| entry.source_root == source_root && entry.origin.same_source(origin))
        else {
            return Ok(None);
        };
        let location = RelocationWordLocation::Root(0);
        match entry
            .word
            .decode()
            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
        {
            DecodedExecutionWord::Direct(reference) => {
                let (space, index, kind) = self
                    .direct_coordinate(reference, location)
                    .map_err(map_fragment_relocation_rejection)?;
                Ok(Some(LiteralResidentCoordinate::Direct {
                    space,
                    index,
                    kind,
                }))
            }
            DecodedExecutionWord::External(reference) => {
                self.validate_external(reference, location)
                    .map_err(map_fragment_relocation_rejection)?;
                Ok(Some(LiteralResidentCoordinate::Cold {
                    kind: reference.kind(),
                    slot: reference.owner_slot(),
                    offset: reference.word_offset(),
                }))
            }
            _ => Err(FragmentHeapCopyRejection::InvalidReference),
        }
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
                    }),
                ));
            }
        }
        Ok(None)
    }

    fn count_new_literal_origins(
        lease: &SchedulerTermLease,
        fragments: &[FragmentHeapCopySource],
        plans: &[FragmentCopyPlan],
    ) -> Result<usize, FragmentHeapCopyRejection> {
        if fragments.len() != plans.len() {
            return Err(FragmentHeapCopyRejection::InvalidRoot);
        }
        let vm = lease.vm_identity_domain();
        let mut additional = 0usize;
        for (fragment, plan) in fragments.iter().zip(plans) {
            for object in plan.objects() {
                if object.reused.is_some() {
                    continue;
                }
                let Some((origin, _)) = Self::literal_origin_for_fragment(fragment, object.root)
                else {
                    continue;
                };
                if !origin.belongs_to_vm(&vm) {
                    return Err(FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
                    ));
                }
                additional = additional
                    .checked_add(1)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
            }
        }
        Ok(additional)
    }

    fn append_prepared_literal_origins(
        origins: &mut Vec<ResidentLiteralOrigin>,
        lease: &SchedulerTermLease,
        fragments: &[FragmentHeapCopySource],
        plans: &[FragmentCopyPlan],
        destination_base: NonNull<u8>,
        destination: &DirectLayout,
    ) -> Result<(), FragmentHeapCopyRejection> {
        let additional = Self::count_new_literal_origins(lease, fragments, plans)?;
        if additional == 0 {
            return Ok(());
        }
        origins
            .try_reserve_exact(additional)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        origins
            .capacity()
            .checked_mul(size_of::<ResidentLiteralOrigin>())
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        for (fragment, plan) in fragments.iter().zip(plans) {
            for object in plan.objects() {
                if object.reused.is_some() {
                    continue;
                }
                let Some((origin, source_root)) =
                    Self::literal_origin_for_fragment(fragment, object.root)
                else {
                    continue;
                };
                let insertion = origins.partition_point(|entry| {
                    entry
                        .origin
                        .compare_origin(origin)
                        .then_with(|| entry.source_root.compare_origin_key(source_root))
                        .is_le()
                });
                origins.insert(
                    insertion,
                    ResidentLiteralOrigin {
                        origin: origin.clone(),
                        source_root,
                        word: fragment_object_word(object, destination_base, destination)?,
                    },
                );
            }
        }
        Ok(())
    }

    fn prepare_selected_literal_origin_append(
        &self,
        lease: &SchedulerTermLease,
        fragments: &[FragmentHeapCopySource],
        plans: &[FragmentCopyPlan],
        mut charge: impl FnMut(usize),
    ) -> Result<Vec<(usize, ResidentLiteralOrigin)>, FragmentHeapCopyRejection> {
        if fragments.len() != plans.len() {
            return Err(FragmentHeapCopyRejection::InvalidRoot);
        }
        let mut rows: Vec<(usize, ResidentLiteralOrigin)> = Vec::new();
        let vm = lease.vm_identity_domain();
        for (fragment, plan) in fragments.iter().zip(plans) {
            for object in plan.objects() {
                charge(128);
                if object.reused.is_some() {
                    continue;
                }
                charge(
                    fragment
                        .detached_module_literal_origins()
                        .len()
                        .saturating_add(1)
                        .saturating_mul(128),
                );
                let Some((origin, source_root)) =
                    Self::literal_origin_for_fragment(fragment, object.root)
                else {
                    continue;
                };
                if !origin.belongs_to_vm(&vm) {
                    return Err(FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::SourceVmMismatch,
                    ));
                }
                if rows.len() == rows.capacity() {
                    charge(
                        rows.len()
                            .saturating_mul(size_of::<(usize, ResidentLiteralOrigin)>()),
                    );
                }
                rows.try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let word = fragment_object_word(object, self.base, &self.direct)?;
                let insertion = rows.partition_point(|(_, entry)| {
                    charge(128);
                    entry
                        .origin
                        .compare_origin(origin)
                        .then_with(|| entry.source_root.compare_origin_key(source_root))
                        .is_le()
                });
                charge(
                    rows.len()
                        .saturating_sub(insertion)
                        .saturating_add(1)
                        .saturating_mul(size_of::<(usize, ResidentLiteralOrigin)>()),
                );
                rows.insert(
                    insertion,
                    (
                        0,
                        ResidentLiteralOrigin {
                            origin: origin.clone(),
                            source_root,
                            word,
                        },
                    ),
                );
            }
        }
        for (ordinal, (index, entry)) in rows.iter_mut().enumerate() {
            let old_index = self.literal_origins.partition_point(|old| {
                charge(128);
                old.origin
                    .compare_origin(&entry.origin)
                    .then_with(|| old.source_root.compare_origin_key(entry.source_root))
                    .is_le()
            });
            *index = old_index
                .checked_add(ordinal)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            charge(
                self.literal_origins
                    .len()
                    .saturating_sub(old_index)
                    .saturating_add(1)
                    .saturating_mul(size_of::<ResidentLiteralOrigin>()),
            );
        }
        Ok(rows)
    }

    fn prepare_nonmoving_literal_origins(
        &self,
        lease: &SchedulerTermLease,
        fragments: &[FragmentHeapCopySource],
        plans: &[FragmentCopyPlan],
    ) -> Result<Option<Vec<ResidentLiteralOrigin>>, FragmentHeapCopyRejection> {
        if Self::count_new_literal_origins(lease, fragments, plans)? == 0 {
            return Ok(None);
        }
        let mut origins = self
            .prepare_literal_origin_relocation(self.base, &self.direct, None)
            .map_err(map_fragment_relocation_rejection)?;
        Self::append_prepared_literal_origins(
            &mut origins,
            lease,
            fragments,
            plans,
            self.base,
            &self.direct,
        )?;
        Ok(Some(origins))
    }

    fn prepare_literal_origin_relocation(
        &self,
        destination_base: NonNull<u8>,
        destination: &DirectLayout,
        collection: Option<&B5CollectionPlan>,
    ) -> Result<Vec<ResidentLiteralOrigin>, B5RelocationRejection> {
        let mut origins = Vec::new();
        origins
            .try_reserve_exact(self.literal_origins.len())
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        origins
            .capacity()
            .checked_mul(size_of::<ResidentLiteralOrigin>())
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        let mut work = B5RelocationWork::default();
        for (ordinal, entry) in self.literal_origins.iter().enumerate() {
            if collection.is_some_and(|plan| {
                plan.literal_release
                    .as_ref()
                    .is_some_and(|release| entry.origin.matches_persistent_source(&release.source))
            }) {
                continue;
            }
            let location = RelocationWordLocation::Root(ordinal);
            let word = if let Some(collection) = collection {
                let mapped = match entry.word.decode().map_err(|error| {
                    B5RelocationRejection::InvalidExecutionWord { location, error }
                })? {
                    DecodedExecutionWord::Direct(reference) => {
                        let (space, index, _) = self.direct_coordinate(reference, location)?;
                        let direct = collection.direct(space, index);
                        direct
                            .destination_by_source_start
                            .get(index - direct.source_start)
                            .copied()
                    }
                    DecodedExecutionWord::External(reference) => {
                        self.validate_external(reference, location)?;
                        collection
                            .cold
                            .destination_by_source_slot
                            .get((reference.owner_slot() - 1) as usize)
                            .copied()
                    }
                    _ => return Err(B5BuildRejection::InvalidAllocationLayout.into()),
                };
                if mapped == Some(COLLECTION_UNMAPPED) {
                    continue;
                }
                self.rewrite_collected_execution_word(
                    entry.word,
                    location,
                    destination_base,
                    destination,
                    collection,
                    &mut work,
                )?
            } else {
                self.rewrite_execution_word(
                    entry.word,
                    location,
                    destination_base,
                    destination,
                    &mut work,
                )?
            };
            origins.push(ResidentLiteralOrigin {
                origin: entry.origin.clone(),
                source_root: entry.source_root,
                word,
            });
        }
        Ok(origins)
    }

    fn record_kinds(&self) -> impl ExactSizeIterator<Item = DescriptorRecordKind> + '_ {
        self.records
            .as_deref()
            .expect("the complete-source projection retains its descriptor directory")
            .iter()
            .map(|record| record.kind)
    }

    fn direct_root_word(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let kind = match self.start(space, index)? {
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
        let pointer = destination_direct_pointer(self.base, &self.direct, space, index)?;
        ExecutionWord::direct(pointer, kind).map_err(|error| {
            B5RelocationRejection::InvalidExecutionWord {
                location: RelocationWordLocation::Direct { space, index },
                error,
            }
        })
    }

    /// Lend an existing old cold allocation to the stopped collector.
    /// Private support records retain their own typed child boundary rather
    /// than becoming external BEAM roots.
    fn implicit_old_cold_root(
        &self,
        index: usize,
    ) -> Result<Option<ImplicitOldColdRoot>, B5RelocationRejection> {
        let (slot, plan, record) = self.record_pointer(index)?;
        if slot.age != HeapObjectAge::Old {
            return Ok(None);
        }
        let root = match plan.kind {
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: the exact live slot and record kind select this
                // initialized lease for the immutable source loan.
                let descriptor =
                    unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
                descriptor.validate_process_ownership()?;
                ImplicitOldColdRoot::BinaryLease(ValidatedBinaryLease {
                    root_identity: descriptor.owner.root_identity(),
                    writable_active: descriptor.writable_active,
                    borrowed_immutable: descriptor.borrowed_immutable,
                    slot_index: index,
                    slot_generation: slot.generation,
                    retained_words: descriptor.retained_words(),
                    generation: descriptor.generation,
                    age: slot.age,
                })
            }
            DescriptorRecordKind::ResidentMapOrigin => {
                // SAFETY: the qualified private record contains only this
                // fixed original child pair. The collector checks each child
                // through the same pending traversal as ordinary roots.
                let descriptor = unsafe { &*record.cast::<ResidentMapOriginDescriptor>().as_ptr() };
                ImplicitOldColdRoot::MapOrigin(descriptor.children)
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
    fn ensure_domain_live(&self) -> Result<(), TermDomainClockRejection> {
        if self.domain_pinned {
            Ok(())
        } else {
            self.marker().validate_domain_liveness()
        }
    }

    fn marker(&self) -> &PublicationTargetMarker {
        // SAFETY: `open` starts from a live owner handle and validates the
        // allocation format. The leading header remains initialized for this
        // source borrow.
        unsafe { &(*self.base.cast::<B5Header>().as_ptr()).marker }
    }

    fn retirement_plan(&self) -> B5RetirementPlan {
        B5RetirementPlan {
            base: self.base,
            allocation: self.allocation,
            cold_len: self.descriptor.cold_len,
            cold_slots_offset: self.direct.cold_slots_offset,
        }
    }

    fn word(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> Result<ObjectStorageWord, B5RelocationRejection> {
        let (capacity, offset) = match space {
            DirectSpace::Young => (
                self.descriptor.young_capacity,
                self.direct.young_words_offset,
            ),
            DirectSpace::Old => (self.descriptor.old_capacity, self.direct.old_words_offset),
        };
        if index >= capacity {
            return Err(B5ProjectionRejection::IndexOutOfBounds.into());
        }
        // Both private constructors reconstruct the complete checked direct
        // layout and verify its extent before lending this immutable source.
        // With index below capacity, its byte arithmetic and alignment follow
        // from that admitted array layout for the lifetime of the borrow.
        let byte_offset = offset + index * size_of::<ObjectStorageWord>();
        // SAFETY: the complete direct capacity is initialized before owner
        // publication, and this address derives from the live allocation.
        Ok(unsafe {
            self.base
                .as_ptr()
                .add(byte_offset)
                .cast::<ObjectStorageWord>()
                .read()
        })
    }

    fn start_metadata(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> Result<DirectStartMetadata, B5RelocationRejection> {
        let (capacity, offset, bytes) = match space {
            DirectSpace::Young => (
                self.descriptor.young_capacity,
                self.direct.young_starts_offset,
                self.direct.young_start_bytes,
            ),
            DirectSpace::Old => (
                self.descriptor.old_capacity,
                self.direct.old_starts_offset,
                self.direct.old_start_bytes,
            ),
        };
        if index >= capacity {
            return Err(B5ProjectionRejection::IndexOutOfBounds.into());
        }
        read_start_metadata(self.base, offset, bytes, index).map_err(Into::into)
    }

    fn start(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> Result<DirectStartShape, B5RelocationRejection> {
        self.start_metadata(space, index).map(|start| start.shape)
    }

    fn slot(&self, index: usize) -> Result<ColdDescriptorSlot, B5RelocationRejection> {
        if index >= self.descriptor.cold_len {
            return Err(B5ProjectionRejection::SlotOutOfBounds.into());
        }
        Self::read_slot_raw(
            self.base,
            self.allocation,
            self.direct.cold_slots_offset,
            self.descriptor.cold_capacity,
            index,
        )
    }

    fn read_slot_raw(
        base: NonNull<u8>,
        allocation: Layout,
        slots_offset: usize,
        capacity: usize,
        index: usize,
    ) -> Result<ColdDescriptorSlot, B5RelocationRejection> {
        if index >= capacity {
            return Err(B5ProjectionRejection::SlotOutOfBounds.into());
        }
        let offset = slots_offset
            .checked_add(
                index
                    .checked_mul(size_of::<ColdDescriptorSlot>())
                    .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
            )
            .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
        validate_record_extent(
            offset,
            Layout::new::<ColdDescriptorSlot>(),
            allocation.size(),
        )?;
        // SAFETY: every slot in the live dense prefix is initialized before
        // publication. Callers never read the reserved cold tail.
        Ok(unsafe {
            base.as_ptr()
                .add(offset)
                .cast::<ColdDescriptorSlot>()
                .read()
        })
    }

    fn unused_record_reserve(&self) -> Result<usize, B5RelocationRejection> {
        // Header-only owners have no canonical descriptor or record section.
        // DirectLayout reconstructs inhabited offsets even for zero capacities,
        // so its section end cannot measure this smaller empty allocation.
        if self.allocation.size() == size_of::<B5Header>() {
            return Ok(0);
        }
        let end = if self.descriptor.cold_len == 0 {
            self.direct.through_cold_slots.size()
        } else {
            let record = self.record_pointer(self.descriptor.cold_len - 1)?.1;
            record
                .offset
                .checked_add(record.kind.layout().size())
                .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?
        };
        self.allocation
            .size()
            .checked_sub(end)
            .ok_or_else(|| B5ProjectionRejection::AllocationExtentMismatch.into())
    }

    fn remaining_record_reserve_after(
        &self,
        additional_kinds: &[DescriptorRecordKind],
    ) -> Result<usize, B5RelocationRejection> {
        let end = self
            .allocation
            .size()
            .checked_sub(self.unused_record_reserve()?)
            .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
        let mut consumed = Layout::from_size_align(end, self.allocation.align())
            .map_err(|_| B5BuildRejection::InvalidAllocationLayout)?;
        for kind in additional_kinds {
            consumed = consumed
                .extend(kind.layout())
                .map_err(|_| B5BuildRejection::InvalidAllocationLayout)?
                .0;
        }
        Ok(self.allocation.size().saturating_sub(consumed.size()))
    }

    fn record_pointer(
        &self,
        index: usize,
    ) -> Result<(ColdDescriptorSlot, DescriptorRecordPlan, NonNull<u8>), B5RelocationRejection>
    {
        let slot = self.slot(index)?;
        let plan = if let Some(records) = &self.records {
            let plan = *records
                .get(index)
                .ok_or(B5ProjectionRejection::SlotOutOfBounds)?;
            let (kind, offset) = slot.locator.decode()?;
            if kind != plan.kind || offset != plan.offset {
                return Err(DescriptorControlRejection::WrongRecordOffset {
                    expected: plan.offset,
                    observed: offset,
                }
                .into());
            }
            plan
        } else {
            // The local projection starts from a safely published,
            // immutable RegionSet. Publication already validated the dense
            // record layout. Decode the selected slot once, and extent-check
            // it unless the segment pinned the domain, which qualified every
            // cold payload when it was installed.
            let (kind, offset) = slot.locator.decode()?;
            if self.domain_pinned {
                debug_assert!(
                    validate_record_extent(offset, kind.layout(), self.allocation.size()).is_ok()
                );
            } else {
                validate_record_extent(offset, kind.layout(), self.allocation.size())?;
            }
            DescriptorRecordPlan { kind, offset }
        };
        // SAFETY: the selected plan above has a validated concrete record
        // extent, and this pointer derives from the still-live allocation base.
        let pointer = unsafe { NonNull::new_unchecked(self.base.as_ptr().add(plan.offset)) };
        Ok((slot, plan, pointer))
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

    fn qualify_resident_map_origin(
        &'owner self,
        enclosing: &HamtDescriptor,
        token: ResidentMapOriginToken,
        role: ResidentMapOriginRole,
        location: RelocationWordLocation,
    ) -> Result<QualifiedResidentMapOrigin<'owner>, B5RelocationRejection> {
        enclosing
            .validate_vm(self.marker())
            .map_err(DescriptorPayloadRejection::HamtMap)?;
        let reference = match token
            .word
            .decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
        {
            DecodedExecutionWord::External(reference)
                if reference.kind() == ExternalKind::Boxed
                    && reference.word_offset() == role.offset() =>
            {
                reference
            }
            _ => {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
        };
        let source_index = usize::try_from(reference.owner_slot() - 1)
            .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
        let (slot, plan, record) = self.record_pointer(source_index)?;
        if plan.kind != DescriptorRecordKind::ResidentMapOrigin
            || slot.generation != token.generation
        {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        // SAFETY: the exact private kind, checked slot generation, record
        // extent, and still-live enclosing RegionSet qualify this payload.
        let descriptor = unsafe { &*record.cast::<ResidentMapOriginDescriptor>().as_ptr() };
        if descriptor.child(reference.word_offset()).is_none() {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        Ok(QualifiedResidentMapOrigin {
            source_index,
            descriptor,
            offset: reference.word_offset(),
        })
    }

    pub(super) fn flat_map_descriptor_children(
        &self,
        slot_index: usize,
    ) -> Result<&[ExecutionWord], RegionSetFragmentDetachRejection> {
        let (_, plan, record) = self
            .record_pointer(slot_index)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        if plan.kind != DescriptorRecordKind::ResidentFlatMap {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        // SAFETY: the qualified slot and exact record kind select one
        // initialized FlatMap descriptor for the lifetime of `self`.
        let descriptor = unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
        descriptor
            .validate()
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        Ok(&descriptor.children.slots)
    }

    fn direct_coordinate(
        &self,
        reference: DirectReference,
        location: RelocationWordLocation,
    ) -> Result<(DirectSpace, usize, DirectKind), B5RelocationRejection> {
        let address = usize::try_from(reference.address())
            .map_err(|_| B5RelocationRejection::DirectOutsideOwner { location })?;
        let offset = address
            .checked_sub(self.base.as_ptr().addr())
            .ok_or(B5RelocationRejection::DirectOutsideOwner { location })?;
        for (space, capacity, words_offset) in [
            (
                DirectSpace::Young,
                self.descriptor.young_capacity,
                self.direct.young_words_offset,
            ),
            (
                DirectSpace::Old,
                self.descriptor.old_capacity,
                self.direct.old_words_offset,
            ),
        ] {
            if capacity == 0 {
                continue;
            }
            // Both source constructors already qualify this complete array
            // layout against the live allocation. Offset subtraction and the
            // word-capacity test retain exact membership without rebuilding
            // that immutable section geometry for every graph reference.
            let Some(delta) = offset.checked_sub(words_offset) else {
                continue;
            };
            if delta / size_of::<ObjectStorageWord>() >= capacity {
                continue;
            }
            if !delta.is_multiple_of(size_of::<ObjectStorageWord>()) {
                return Err(B5RelocationRejection::DirectNotExactStart { location });
            }
            let index = delta / size_of::<ObjectStorageWord>();
            let expected = match reference.kind() {
                DirectKind::Boxed => DirectStartShape::Boxed,
                DirectKind::Cons => DirectStartShape::Cons,
            };
            let observed = self.start(space, index)?;
            if observed == DirectStartShape::Interior || observed == DirectStartShape::Vacant {
                return Err(B5RelocationRejection::DirectNotExactStart { location });
            }
            if observed != expected {
                return Err(B5RelocationRejection::DirectShapeMismatch { location });
            }
            return Ok((space, index, reference.kind()));
        }
        Err(B5RelocationRejection::DirectOutsideOwner { location })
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
        consume: impl FnOnce(ColdDescriptorSlot, DescriptorRecordPlan, NonNull<u8>) -> R,
    ) -> Result<R, B5RelocationRejection> {
        let index = usize::try_from(reference.owner_slot() - 1)
            .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
        if index >= self.descriptor.cold_len {
            return Err(B5RelocationRejection::ExternalSlotOutOfBounds { location });
        }
        if reference.word_offset() != 0 {
            return Err(B5RelocationRejection::ExternalOffsetNotRoot {
                location,
                offset: reference.word_offset(),
            });
        }
        if reference.kind() != ExternalKind::Boxed {
            return Err(B5RelocationRejection::ExternalShapeMismatch { location });
        }
        let (slot, plan, record) = self.record_pointer(index)?;
        match plan.kind {
            DescriptorRecordKind::ResidentBigInt => {
                // SAFETY: the trusted slot kind and exact record plan select
                // the concrete initialized payload.
                let payload = unsafe { &*record.cast::<ResidentBigIntDescriptor>().as_ptr() };
                if self.domain_pinned {
                    debug_assert!(payload.validate().is_ok());
                } else {
                    payload
                        .validate()
                        .map_err(DescriptorPayloadRejection::BigInt)?;
                }
            }
            DescriptorRecordKind::ResidentFloat => {
                // SAFETY: same trusted concrete-record premise.
                let payload = unsafe { &*record.cast::<ResidentFloatDescriptor>().as_ptr() };
                if self.domain_pinned {
                    debug_assert!(payload.validate().is_ok());
                } else {
                    payload
                        .validate()
                        .map_err(DescriptorPayloadRejection::Float)?;
                }
            }
            DescriptorRecordKind::ResidentRef => {
                // SAFETY: same trusted concrete-record premise. Borrowing the
                // typed identity proves that its retained lease remains live.
                let _ = unsafe { &*record.cast::<ResidentRefDescriptor>().as_ptr() };
            }
            DescriptorRecordKind::ResidentMagicRef => {
                // SAFETY: same trusted concrete-record premise. Validation
                // rechecks any Internal identity against the live B5 marker;
                // External identity leases remain self-contained.
                let payload = unsafe { &*record.cast::<ResidentMagicRefDescriptor>().as_ptr() };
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
                let payload = unsafe { &*record.cast::<ResidentFunDescriptor>().as_ptr() };
                if self.domain_pinned {
                    debug_assert!(payload.validate_marker(self.marker()).is_ok());
                } else {
                    payload.validate_marker(self.marker())?;
                }
            }
            DescriptorRecordKind::ResidentPort => {
                // SAFETY: same trusted concrete-record premise.
                let _ = unsafe { &*record.cast::<ResidentPortDescriptor>().as_ptr() };
            }
            DescriptorRecordKind::ResidentResource => {
                // SAFETY: same trusted concrete-record premise. Borrowing the
                // complete descriptor keeps the exact resource Arc live.
                let _ = unsafe { &*record.cast::<ResidentResourceDescriptor>().as_ptr() };
            }
            DescriptorRecordKind::ResidentPid => {
                // SAFETY: same trusted concrete-record premise.
                let _ = unsafe { &*record.cast::<ResidentPidDescriptor>().as_ptr() };
            }
            DescriptorRecordKind::ResidentFlatMap => {
                // SAFETY: the trusted slot kind and exact record plan select
                // the concrete initialized payload.
                let payload = unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
                if self.domain_pinned {
                    debug_assert!(payload.validate().is_ok());
                } else {
                    payload.validate()?;
                }
            }
            DescriptorRecordKind::HamtMap => {
                // SAFETY: the trusted slot kind and exact record plan select
                // this complete detached store edge.
                let payload = unsafe { &*record.cast::<HamtDescriptor>().as_ptr() };
                if self.domain_pinned {
                    debug_assert!(payload.validate_vm(self.marker()).is_ok());
                } else {
                    payload
                        .validate_vm(self.marker())
                        .map_err(DescriptorPayloadRejection::HamtMap)?;
                }
            }
            DescriptorRecordKind::ResidentMapOrigin => {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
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
                let payload = unsafe { &*record.cast::<ResidentNativeRecordDescriptor>().as_ptr() };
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
        let context = unsafe { &*record.cast::<ResidentMatchContextDescriptor>().as_ptr() };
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

    // Keep the already validated lease inside this immutable source borrow.
    // Byte lending needs its backing immediately after checking the window.
    fn validate_binary_window_with_lease(
        &self,
        space: DirectSpace,
        index: usize,
        header: crate::execution_word::ObjectHeader,
    ) -> Result<
        (
            ValidatedBinaryWindow,
            Option<&ResidentBinaryLeaseDescriptor>,
        ),
        B5RelocationRejection,
    > {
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
            BINARY_WINDOW_INLINE => {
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
                if payload_words != 2 + data_words {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::WrongPayloadWords,
                    )
                    .into());
                }
                let tail = bit_len % 64;
                if tail != 0 {
                    let last = self.word(space, end - 1)?.raw();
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
            BINARY_WINDOW_LEASED | BINARY_WINDOW_ACTIVE_WRITABLE => {
                let active_writable = mode == BINARY_WINDOW_ACTIVE_WRITABLE;
                if payload_words != if active_writable { 6 } else { 5 } {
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
                let lease = unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
                lease.validate_process_ownership()?;
                // A LEASED window is a volatile read-only view and may name an
                // active descriptor without inheriting writer authority.
                // ACTIVE windows remain readable after pinning; only the
                // purpose-specific append transaction requires an exact
                // current active epoch.
                if active_writable_epoch
                    .is_some_and(|epoch| lease.writable_epoch == 0 || epoch > lease.writable_epoch)
                {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::LeaseSlotGeneration,
                    )
                    .into());
                }
                let lease_bits = lease.owner.accessible_bit_len().ok_or(
                    DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::BitExtentOverflow,
                    ),
                )?;
                if lease.writable_epoch == 0
                    && bit_len <= BINARY_INLINE_BITS_LIMIT
                    && !lease.owner.is_iovec_copied()
                    && (!lease.owner.is_forced_retained()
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
                            root_identity: lease.owner.root_identity(),
                            writable_active: lease.writable_active,
                            borrowed_immutable: lease.borrowed_immutable,
                            slot_index,
                            slot_generation: expected_generation,
                            retained_words: lease.retained_words(),
                            generation: lease.generation,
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

    fn rewrite_execution_word(
        &self,
        word: ExecutionWord,
        location: RelocationWordLocation,
        destination_base: NonNull<u8>,
        destination: &DirectLayout,
        work: &mut B5RelocationWork,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let decoded = word
            .decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?;
        let rewritten = match decoded {
            DecodedExecutionWord::Direct(reference) => {
                let (space, index, kind) = self.direct_coordinate(reference, location)?;
                let pointer =
                    destination_direct_pointer(destination_base, destination, space, index)?;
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
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => word,
        };
        Ok(rewritten)
    }

    fn rewrite_collected_execution_word(
        &self,
        word: ExecutionWord,
        location: RelocationWordLocation,
        destination_base: NonNull<u8>,
        destination: &DirectLayout,
        collection: &B5CollectionPlan,
        work: &mut B5RelocationWork,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        match word
            .decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
        {
            DecodedExecutionWord::Direct(reference) => {
                let (space, source_index, kind) = self.direct_coordinate(reference, location)?;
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
                let pointer = destination_direct_pointer(
                    destination_base,
                    destination,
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
                self.validate_external(reference, location)?;
                let source_index = usize::try_from(reference.owner_slot() - 1)
                    .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
                let destination_index = collection
                    .cold
                    .destination_by_source_slot
                    .get(source_index)
                    .copied()
                    .filter(|index| *index != COLLECTION_UNMAPPED)
                    .ok_or(
                        B5RelocationRejection::ReachableDescriptorMissingFromCollection {
                            source_slot: source_index,
                        },
                    )?;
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
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => Ok(word),
        }
    }
}

fn destination_direct_pointer(
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
    space: DirectSpace,
    index: usize,
) -> Result<NonNull<ObjectStorageWord>, B5ProjectionRejection> {
    let words_offset = match space {
        DirectSpace::Young => destination.young_words_offset,
        DirectSpace::Old => destination.old_words_offset,
    };
    let byte_offset = words_offset
        .checked_add(
            index
                .checked_mul(size_of::<ObjectStorageWord>())
                .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
        )
        .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
    // SAFETY: callers use a checked destination layout and an index below its
    // live direct extent. The pointer derives from the live allocation.
    Ok(unsafe {
        NonNull::new_unchecked(
            destination_base
                .as_ptr()
                .add(byte_offset)
                .cast::<ObjectStorageWord>(),
        )
    })
}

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

fn array_layout<T>(len: usize) -> Result<Layout, B5BuildRejection> {
    Layout::array::<T>(len).map_err(|_| B5BuildRejection::InvalidAllocationLayout)
}

fn array_layout_projection<T>(len: usize) -> Result<Layout, B5ProjectionRejection> {
    Layout::array::<T>(len).map_err(|_| B5ProjectionRejection::InvalidCanonicalDescriptor)
}

fn extend(base: Layout, next: Layout) -> Result<(Layout, usize), B5BuildRejection> {
    base.extend(next)
        .map_err(|_| B5BuildRejection::InvalidAllocationLayout)
}

fn extend_projection(base: Layout, next: Layout) -> Result<(Layout, usize), B5ProjectionRejection> {
    base.extend(next)
        .map_err(|_| B5ProjectionRejection::InvalidCanonicalDescriptor)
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
    ChildCountOverflow,
    BigInt(BigIntPayloadRejection),
    Float(FloatPayloadRejection),
    FlatMapChildCount { pair_count: usize, children: usize },
    MatchContext(MatchContextPayloadRejection),
    NativeRecordChildCount { field_names: usize, children: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DescriptorPayloadRejection {
    ChildCountOverflow,
    BigInt(BigIntPayloadRejection),
    Float(FloatPayloadRejection),
    MagicRef(MagicRefDescriptorRejection),
    InvalidFun,
    FlatMapChildCount { pair_count: usize, children: usize },
    HamtMap(HamtDescriptorRejection),
    BinaryLease(BinaryOwnerLeaseRejection),
    BorrowedBinaryWriter,
    BinaryWindow(BinaryWindowPayloadRejection),
    MatchContext(MatchContextPayloadRejection),
    NativeRecordChildCount { field_names: usize, children: usize },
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FloatPayloadRejection {
    NonFinite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DescriptorControlRejection {
    UnknownRecordKind(u8),
    UnalignedRecordOffset(usize),
    RecordOffsetOverflow,
    WrongRecordOffset { expected: usize, observed: usize },
    RecordExtentOutOfBounds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayoutControlRejection {
    UnknownFormatTag(u64),
    InvalidSize,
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
    ForeignPersistentMapStore {
        one_based_slot: usize,
    },
    PersistentMapStore {
        one_based_slot: usize,
        error: PersistentMapRejection,
    },
    ForeignInternalMagicRef {
        one_based_slot: usize,
    },
    HamtDescriptorSlotOutOfBounds {
        slot_index: usize,
        descriptor_len: usize,
    },
    HamtDescriptorSlotsNotStrictlyIncreasing {
        previous_slot_index: usize,
        slot_index: usize,
    },
    MissingHamtDescriptor {
        slot_index: usize,
    },
    MissingDescriptorInput,
    UnsupportedRecordAlignment {
        kind: DescriptorRecordKind,
        alignment: usize,
    },
    InvalidAllocationLayout,
    AllocationFailure,
    DescriptorControl(DescriptorControlRejection),
    LayoutControl(LayoutControlRejection),
    #[cfg(test)]
    Injected(BuildFaultPoint),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum B5ProjectionRejection {
    Closed,
    EmptyOwner,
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
    DescriptorControl(DescriptorControlRejection),
    DescriptorPayload(DescriptorPayloadRejection),
    LayoutControl(LayoutControlRejection),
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

impl From<DescriptorControlRejection> for B5RelocationRejection {
    fn from(rejection: DescriptorControlRejection) -> Self {
        Self::Source(B5ProjectionRejection::DescriptorControl(rejection))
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
        B5RelocationRejection::Source(
            B5ProjectionRejection::DescriptorControl(_)
            | B5ProjectionRejection::DescriptorPayload(_),
        )
        | B5RelocationRejection::BinaryLeaseEscaped { .. }
        | B5RelocationRejection::PrivateDescriptorEscaped { .. } => {
            RegionRootValidationRejection::ExternalMalformedObject
        }
        B5RelocationRejection::Source(_)
        | B5RelocationRejection::Build(_)
        | B5RelocationRejection::CapacityShrink { .. }
        | B5RelocationRejection::NoCapacityGrowth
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
    #[cfg(test)]
    const fn selected(point: RelocationFaultPoint) -> Self {
        Self {
            selected: Some(point),
        }
    }

    fn is_selected(&self) -> bool {
        #[cfg(test)]
        {
            self.selected.is_some()
        }
        #[cfg(not(test))]
        {
            false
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

impl From<DescriptorControlRejection> for B5BuildRejection {
    fn from(rejection: DescriptorControlRejection) -> Self {
        Self::DescriptorControl(rejection)
    }
}

impl From<LayoutControlRejection> for B5BuildRejection {
    fn from(rejection: LayoutControlRejection) -> Self {
        Self::LayoutControl(rejection)
    }
}

impl From<DescriptorControlRejection> for B5ProjectionRejection {
    fn from(rejection: DescriptorControlRejection) -> Self {
        Self::DescriptorControl(rejection)
    }
}

impl From<DescriptorPayloadRejection> for B5ProjectionRejection {
    fn from(rejection: DescriptorPayloadRejection) -> Self {
        Self::DescriptorPayload(rejection)
    }
}

impl From<LayoutControlRejection> for B5ProjectionRejection {
    fn from(rejection: LayoutControlRejection) -> Self {
        Self::LayoutControl(rejection)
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
struct FaultSelector {
    #[cfg(test)]
    selected: Option<BuildFaultPoint>,
}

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
    allocations: usize,
    deallocations: usize,
    initialized_records_dropped: usize,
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
    draft_header_retirement_incidents: usize,
}

#[cfg(test)]
thread_local! {
    static TEST_LIFECYCLE: std::cell::Cell<TestLifecycleSnapshot> =
        const { std::cell::Cell::new(TestLifecycleSnapshot {
            allocation_attempts: 0,
            allocations: 0,
            deallocations: 0,
            initialized_records_dropped: 0,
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
            draft_header_retirement_incidents: 0,
        }) };
    static DRAFT_RECORD_DROP_PANIC: std::cell::RefCell<
        Option<(DescriptorRecordKind, Arc<AtomicUsize>)>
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
fn arm_draft_record_drop_panic(kind: DescriptorRecordKind, payload_drops: Arc<AtomicUsize>) {
    DRAFT_RECORD_DROP_PANIC.with(|selected| {
        let previous = selected.borrow_mut().replace((kind, payload_drops));
        assert!(
            previous.is_none(),
            "the draft record panic hook is one-shot"
        );
    });
}

#[cfg(test)]
struct DraftRecordDropPanicPayload {
    drops: Arc<AtomicUsize>,
}

#[cfg(test)]
impl Drop for DraftRecordDropPanicPayload {
    fn drop(&mut self) {
        self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
    Resident(ResidentDescriptorInput),
    Hamt(HamtDescriptor),
}

/// Initialized unpublished facts for one fitting resident term tail.
// Exact immutable preflight output. It stays private and is consumed by the
// original owner commit immediately after its source loan ends.
struct PreparedTermBuildTailStage {
    placement: HeapObjectPlacement,
    base: NonNull<u8>,
    allocation: Layout,
    direct: DirectLayout,
    descriptor: CanonicalDescriptor,
    young_end: usize,
    cold_end: usize,
    words: BuildVec<ObjectStorageWord>,
    records: BuildVec<(
        DescriptorRecordPlan,
        Option<PreparedTermBuildTailRecord>,
        ColdDescriptorSlot,
    )>,
    pending_magic: BuildVec<(usize, usize)>,
    exported_root: ExecutionWord,
    replacement_young_binary_words: usize,
}

type BinaryMatchSourceQualification = (ExecutionWord, ValidatedBinaryWindow, Option<(u64, u64)>);

struct QualifiedBinaryMatchSource<'loan, 'owner> {
    source: &'loan LiveB5Source<'owner>,
    root: ExecutionWord,
    binary_word: ExecutionWord,
    window: ValidatedBinaryWindow,
    cursor: Option<(u64, u64)>,
}

enum PreparedTermTailStarts<'plan> {
    Borrowed(&'plan [DirectStartShape]),
    Tuple(usize),
}

impl PreparedTermTailStarts<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Borrowed(starts) => starts.len(),
            Self::Tuple(words) => *words,
        }
    }
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn at(&self, index: usize) -> DirectStartShape {
        match self {
            Self::Borrowed(starts) => starts[index],
            Self::Tuple(_) if index == 0 => DirectStartShape::Boxed,
            Self::Tuple(_) => DirectStartShape::Interior,
        }
    }
}

struct PreparedSingleTupleTail {
    placement: HeapObjectPlacement,
    base: NonNull<u8>,
    allocation: Layout,
    direct: DirectLayout,
    descriptor: CanonicalDescriptor,
    end: usize,
    result: ExecutionWord,
}

struct PreparedTermBuildTail<'plan, Words = BuildVec<ObjectStorageWord>> {
    placement: HeapObjectPlacement,
    base: NonNull<u8>,
    allocation: Layout,
    direct: DirectLayout,
    descriptor: CanonicalDescriptor,
    young_end: usize,
    cold_end: usize,
    words: Words,
    starts: PreparedTermTailStarts<'plan>,
    records: BuildVec<(
        DescriptorRecordPlan,
        Option<PreparedTermBuildTailRecord>,
        ColdDescriptorSlot,
    )>,
}

struct B5Draft {
    base: Option<NonNull<u8>>,
    layout: Layout,
    plan: B5LayoutPlan,
    new_object_placement: HeapObjectPlacement,
    header_initialized: bool,
    descriptor_initialized: bool,
    young_words_initialized: usize,
    young_start_bytes_initialized: usize,
    old_words_initialized: usize,
    old_start_bytes_initialized: usize,
    descriptor_records_initialized: usize,
    descriptor_slots_initialized: usize,
}

impl B5Draft {
    fn new(base: NonNull<u8>, plan: B5LayoutPlan) -> Self {
        Self {
            base: Some(base),
            layout: plan.allocation,
            plan,
            new_object_placement: HeapObjectPlacement::Heap,
            header_initialized: false,
            descriptor_initialized: false,
            young_words_initialized: 0,
            young_start_bytes_initialized: 0,
            old_words_initialized: 0,
            old_start_bytes_initialized: 0,
            descriptor_records_initialized: 0,
            descriptor_slots_initialized: 0,
        }
    }

    fn base(&self) -> NonNull<u8> {
        self.base
            .expect("a draft retains its allocation until publication")
    }

    fn validate_before_publication(
        &self,
        expected_descriptor: Option<CanonicalDescriptor>,
    ) -> Result<(), B5BuildRejection> {
        if !self.header_initialized {
            return Err(B5BuildRejection::InvalidAllocationLayout);
        }
        let base = self.base();
        // SAFETY: header initialization is recorded only after the complete
        // header has been written at the live allocation base.
        let header = unsafe { &*base.as_ptr().cast::<B5Header>() };
        let observed_layout = header.layout_format.decode()?;
        if observed_layout != self.layout {
            return Err(B5BuildRejection::InvalidAllocationLayout);
        }

        match (expected_descriptor, self.plan.descriptor_offset) {
            (None, None) => {}
            (Some(expected), Some(offset)) if self.descriptor_initialized => {
                // SAFETY: the checked plan reserves a complete canonical
                // descriptor at this offset and the ledger records its write.
                let observed = unsafe {
                    base.as_ptr()
                        .add(offset)
                        .cast::<CanonicalDescriptor>()
                        .read()
                };
                if observed != expected {
                    return Err(B5BuildRejection::InvalidAllocationLayout);
                }
            }
            _ => return Err(B5BuildRejection::InvalidAllocationLayout),
        }

        if self.young_words_initialized
            != self
                .plan
                .canonical_capacity(expected_descriptor, DirectSpace::Young)
            || self.old_words_initialized
                != self
                    .plan
                    .canonical_capacity(expected_descriptor, DirectSpace::Old)
            || self.young_start_bytes_initialized != self.plan.young_start_bytes
            || self.old_start_bytes_initialized != self.plan.old_start_bytes
            || self.descriptor_records_initialized != self.plan.records.len()
            || self.descriptor_slots_initialized != self.plan.records.len()
        {
            return Err(B5BuildRejection::InvalidAllocationLayout);
        }

        let Some(slots_offset) = self.plan.cold_slots_offset else {
            if self.plan.records.is_empty() {
                return Ok(());
            }
            return Err(B5BuildRejection::InvalidAllocationLayout);
        };
        for (index, expected) in self.plan.records.iter().enumerate() {
            // SAFETY: the directory layout reserves every initialized slot,
            // and `ColdDescriptorSlot` is `Copy` and eight-aligned.
            let slot = unsafe {
                base.as_ptr()
                    .add(slots_offset)
                    .cast::<ColdDescriptorSlot>()
                    .add(index)
                    .read()
            };
            let (kind, offset) = slot.locator.decode()?;
            if kind != expected.kind {
                return Err(B5BuildRejection::DescriptorControl(
                    DescriptorControlRejection::UnknownRecordKind(kind.code()),
                ));
            }
            if offset != expected.offset {
                return Err(B5BuildRejection::DescriptorControl(
                    DescriptorControlRejection::WrongRecordOffset {
                        expected: expected.offset,
                        observed: offset,
                    },
                ));
            }
            validate_record_extent(offset, kind.layout(), self.layout.size())?;
        }
        Ok(())
    }

    fn publish(mut self) -> RegionSetOwner {
        let base = self
            .base
            .take()
            .expect("a validated draft has one live allocation");
        let handle = B5Handle(base.cast::<B5Header>());
        RegionSetOwner {
            handle: Some(handle),
        }
    }
}

impl B5LayoutPlan {
    fn canonical_capacity(
        &self,
        descriptor: Option<CanonicalDescriptor>,
        space: DirectSpace,
    ) -> usize {
        descriptor.map_or(0, |descriptor| match space {
            DirectSpace::Young => descriptor.young_capacity,
            DirectSpace::Old => descriptor.old_capacity,
        })
    }
}

impl Drop for B5Draft {
    fn drop(&mut self) {
        let Some(base) = self.base.take() else {
            return;
        };
        while self.descriptor_records_initialized != 0 {
            let index = self.descriptor_records_initialized - 1;
            let record = self.plan.records[index];
            self.descriptor_records_initialized = index;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: the initialized-record prefix is exact and every
                // entry names the concrete type written at its checked offset.
                unsafe { drop_descriptor_record(base, record) };
            }));
            if let Err(payload) = result {
                #[cfg(test)]
                update_test_lifecycle(|snapshot| {
                    snapshot.draft_descriptor_retirement_incidents += 1;
                });
                core::mem::forget(payload);
            }
        }
        if self.header_initialized {
            self.header_initialized = false;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: the header ledger flips only after the complete
                // header, including its drop-bearing marker, was initialized.
                unsafe { base.as_ptr().cast::<B5Header>().drop_in_place() };
            }));
            if let Err(payload) = result {
                #[cfg(test)]
                update_test_lifecycle(|snapshot| {
                    snapshot.draft_header_retirement_incidents += 1;
                });
                core::mem::forget(payload);
            }
        }
        // SAFETY: the draft retains the original trusted allocation layout;
        // rollback never reconstructs it from header or payload bytes.
        unsafe { dealloc(base.as_ptr(), self.layout) };
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.deallocations += 1);
    }
}

impl RegionSetOwner {
    /// Terminal placeholder while a transaction owns the complete owner.
    fn withdrawn() -> Self {
        Self { handle: None }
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
    pub fn small_word(&self, value: i64) -> Result<ExecutionWord, ExecutionWordError> {
        let _ = self;
        ExecutionWord::small(value)
    }

    /// Mint one canonical atom immediate under this exact process owner.
    ///
    /// # Errors
    ///
    /// Rejects an atom index outside the execution-word payload.
    #[doc(hidden)]
    pub fn atom_word(&self, atom: &crate::AtomIndex) -> Result<ExecutionWord, ExecutionWordError> {
        let _ = self;
        ExecutionWord::atom(atom.index())
    }

    fn current_descriptor(&self) -> Result<CanonicalDescriptor, B5ProjectionRejection> {
        let (base, allocation) = self.live_base_and_layout()?;
        if allocation.size() == size_of::<B5Header>() {
            Ok(CanonicalDescriptor::default())
        } else {
            read_canonical_descriptor(base, allocation)
        }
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
    /// When no literal origins are present, this completes in O(1) from the published descriptor.
    #[doc(hidden)]
    #[must_use]
    pub fn semantic_direct_word_lens(&self) -> (usize, usize, usize, usize) {
        if self
            .live_header()
            .map_or(true, |h| h.literal_origins.is_empty())
        {
            let (young_total, old_total) = self.generation_word_lens();
            (
                self.young_heap_word_len(),
                young_total,
                old_total,
                self.young_survivor_word_len(),
            )
        } else {
            collection::semantic_direct_occupancy(self, None)
                .expect("a published RegionSet retains checked physical storage")
        }
    }

    /// Return semantic direct young and old word lengths, excluding imported module literals.
    ///
    /// When no literal origins are present, this completes in O(1) from the published descriptor.
    #[doc(hidden)]
    #[must_use]
    pub fn semantic_direct_young_and_old_word_len(&self) -> (usize, usize) {
        let (young_contiguous, _, old_total, _) = self.semantic_direct_word_lens();
        (young_contiguous, old_total)
    }

    /// Return semantic generation word lengths (young_words, old_words), excluding imported module literals.
    ///
    /// When no literal origins are present, this completes in O(1) from the published descriptor.
    #[doc(hidden)]
    #[must_use]
    pub fn semantic_generation_word_lens(&self) -> (usize, usize) {
        let (_, young_total, old_total, _) = self.semantic_direct_word_lens();
        (young_total, old_total)
    }

    /// Return semantic young survivor direct-word length (mature prefix), excluding imported module literals.
    ///
    /// When no literal origins are present, this completes in O(1) from the published descriptor.
    #[doc(hidden)]
    #[must_use]
    pub fn semantic_young_survivor_word_len(&self) -> usize {
        self.semantic_direct_word_lens().3
    }

    /// Observe qualified semantic occupancy and the original mature prefix.
    ///
    /// The directory walk borrows each qualified numeric or identity record once. Its slot age
    /// selects the generation; reference aliases and cumulative construction
    /// reports do not select occupancy. No graph, workspace or owner is retained.
    ///
    /// # Panics
    /// Panics if the published owner or its checked qualified records are invalid.
    #[doc(hidden)]
    #[must_use]
    pub fn heap_word_observation(&self) -> RegionSetHeapWordObservation {
        self.heap_word_observation_in(None)
    }

    fn heap_word_observation_in(
        &self,
        geometry: Option<&SegmentGeometry>,
    ) -> RegionSetHeapWordObservation {
        collection::semantic_heap_observation(self, None, None, geometry)
            .expect("published ordinary objects retain qualified semantic extents")
            .0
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
    /// Only the first and last records are projected; no directory walk occurs.
    ///
    /// # Panics
    ///
    /// Panics if the owner is closed or its published record extents are malformed.
    #[doc(hidden)]
    #[must_use]
    pub fn occupied_cold_record_words(&self) -> usize {
        self.occupied_cold_record_words_in(None)
    }

    fn occupied_cold_record_words_in(&self, geometry: Option<&SegmentGeometry>) -> usize {
        let source = LiveB5Source::open_detach_in(self, geometry)
            .expect("a published RegionSet retains checked physical storage");
        if source.descriptor.cold_len == 0 {
            return 0;
        }
        let first = source
            .record_pointer(0)
            .expect("a published cold prefix retains its first record")
            .1;
        let record = source
            .record_pointer(source.descriptor.cold_len - 1)
            .expect("a published cold prefix retains its last record")
            .1;
        let bytes = record
            .offset
            .checked_add(record.kind.layout().size())
            .and_then(|end| end.checked_sub(first.offset))
            .expect("published cold record extents form an ordered occupied span");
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

    /// Whether installed metadata can contain a borrowed persistent value.
    ///
    /// This is only a fast rejection before an exact reachable-root detach.
    /// Unreachable origin records never decide process publication eligibility.
    #[doc(hidden)]
    pub fn has_persistent_literal_origins(&self) -> bool {
        self.live_header().is_ok_and(|header| {
            header
                .literal_origins
                .iter()
                .any(|entry| entry.origin.persistent_publication().is_some())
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
        self.copy_retired_persistent_literals_with_faults(
            lease,
            roots,
            release,
            &RelocationFaultSelector::default(),
        )
    }

    fn copy_retired_persistent_literals_with_faults(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        release: &super::super::persistent_term_store::ResidentPersistentTermRelease,
        faults: &RelocationFaultSelector,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetCollectionRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetCollectionRejection::TermDomain)?;
        if release.is_published()
            || !release
                .source()
                .root
                .belongs_to_vm(&lease.vm_identity_domain())
        {
            return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
        }
        for (index, root) in roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|rejection| RegionSetCollectionRejection::Root { index, rejection })?;
        }
        if self.is_empty() == Ok(true) {
            return Ok(RegionSetLiteralReleaseCommit {
                retirement_incident: false,
            });
        }
        let source = LiveB5Source::open(self).map_err(map_production_collection_rejection)?;
        if source.descriptor.old_len != 0
            || source.descriptor.young_survivor_words != source.descriptor.young_len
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
            .finish_stopped_collection_trace(
                Some(lease),
                roots,
                source,
                &mut trace,
                0,
                Some(release.source()),
                faults,
            )
            .map_err(map_production_collection_rejection)?;
        self.with_owned(|owner| {
            let success = owner.commit_prepared_collection(prepared);
            roots.copy_from_slice(&success.roots);
            let result = Ok(RegionSetLiteralReleaseCommit {
                retirement_incident: success.retirement_incident.is_some(),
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
        if let Some(range) = excluded
            && range.checked_end(roots.len()).is_none()
        {
            return Err(RegionSetCollectionRejection::RootRange {
                start: range.start,
                len: range.len,
                roots: roots.len(),
            });
        }
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetCollectionRejection::TermDomain)?;
        for (index, root) in roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|rejection| RegionSetCollectionRejection::Root { index, rejection })?;
        }
        let mut input = Vec::new();
        input
            .try_reserve_exact(roots.len())
            .map_err(|_| RegionSetCollectionRejection::AllocationFailure)?;
        if !has_exact_capacity(&input, roots.len()) {
            return Err(RegionSetCollectionRejection::AllocationFailure);
        }
        input.extend_from_slice(roots);
        let input = finish_exact_box(input, roots.len())
            .map_err(|_| RegionSetCollectionRejection::AllocationFailure)?;

        self.with_owned(|owner| {
            match owner.collect_stopped_inner_with_admission(
                Some(lease),
                input,
                kind.into(),
                excluded,
                RelocationFaultSelector::default(),
                admit,
                select_layout,
            ) {
                Ok(B5CollectionOutcome::Collected(success)) => {
                    roots.copy_from_slice(&success.roots);
                    let report = RegionSetCollectionReport {
                        reachable_young_objects: success.report.reachable_young_objects,
                        reachable_young_words: success.report.reachable_young_words,
                        reachable_old_objects: success.report.reachable_old_objects,
                        reachable_old_words: success.report.reachable_old_words,
                        reachable_descriptors: success.report.reachable_descriptors,
                        roots_rewritten: success.report.roots_rewritten,
                        young_binary_words: success.report.binary_vheap.young_words,
                        old_binary_words: success.report.binary_vheap.old_words,
                        promoted_binary_words: success.report.promoted_binary_words,
                        young_binary_leases: success.report.binary_vheap.young_leases,
                        old_binary_leases: success.report.binary_vheap.old_leases,
                        excluded: success.report.excluded,
                    };
                    let result = Ok(Ok(RegionSetCollectionCommit {
                        report,
                        retirement_incident: success.retirement_incident.is_some(),
                    }));
                    (success.owner, result)
                }
                Ok(B5CollectionOutcome::Refused {
                    owner,
                    roots: original_roots,
                    trace,
                }) => {
                    debug_assert_eq!(roots, original_roots.as_ref());
                    let result = Ok(Err(RegionSetDeferredCollection {
                        identity,
                        kind,
                        roots: original_roots,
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
        mut deferred: RegionSetDeferredCollection,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<
        RegionSetCollectionCommit,
        (RegionSetDeferredCollection, RegionSetCollectionRejection),
    > {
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
            let facts = match self.marked_collection_facts(&source, trace) {
                Ok(facts) => facts,
                Err(error) => return Err((deferred, map_production_collection_rejection(error))),
            };
            let floor = select_layout(facts);
            match self.finish_stopped_collection_trace(
                Some(lease),
                roots,
                source,
                trace,
                floor,
                None,
                &RelocationFaultSelector::default(),
            ) {
                Ok(prepared) => Some(prepared),
                Err(error) => return Err((deferred, map_production_collection_rejection(error))),
            }
        } else {
            if self.is_empty() != Ok(true) {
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
                        B5CollectionOutcome::Collected(success) => success,
                        B5CollectionOutcome::Refused { .. } => {
                            unreachable!("unconditional empty collection admission")
                        }
                    })
                    .unwrap_or_else(|_| unreachable!("the exact header-only source remains valid"))
            };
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
                    promoted_binary_words: success.report.promoted_binary_words,
                    young_binary_leases: success.report.binary_vheap.young_leases,
                    old_binary_leases: success.report.binary_vheap.old_leases,
                    excluded: success.report.excluded,
                },
                retirement_incident: success.retirement_incident.is_some(),
            });
            (success.owner, result)
        })
    }

    fn commit_active_writable_alias(
        mut record: NonNull<ResidentBinaryLeaseDescriptor>,
        result_pointer: NonNull<ObjectStorageWord>,
        alias: PreparedActiveWritableAlias,
        tail: &OwnedBitstringBytes,
        prepared_growth: Option<BinaryOwnerLease>,
    ) -> u64 {
        let result_header = ObjectStorageWord::header(alias.kind, 6)
            .expect("the fixed active writable window header remains representable");
        // SAFETY: both callers hold the exclusive stopped owner after ending
        // its immutable source loan. The exact binary lease record is qualified
        // before tail publication or replacement retirement.
        let descriptor = unsafe { record.as_mut() };
        assert!(descriptor.admits_writer_epoch(alias.source_epoch));
        assert!(
            prepared_growth.is_some() || descriptor.owner.active_writable_is_uniquely_owned(),
            "the backing is unique or its replacement is prepared before append"
        );
        let copied_bits = descriptor
            .owner
            .append_active_writable(&tail.bytes, tail.bit_len, prepared_growth)
            .expect("all fallible append storage was prepared before publication");
        descriptor.writable_epoch = alias.result_epoch;
        descriptor.writable_active = true;
        descriptor
            .validate()
            .expect("the committed active writable descriptor remains coherent");
        // SAFETY: the caller qualifies the uniquely owned current backing or
        // retires the prior owner before this purpose transaction,
        // the process remains stopped throughout this purpose transaction,
        // and the prepared result is one initialized seven-word window. The
        // append above is infallible because every allocation was prepared
        // before mutation. Rewriting these scalar fields is likewise
        // infallible and makes only the new result window current; existing
        // source aliases deliberately retain their old epoch and extent.
        unsafe {
            result_pointer.as_ptr().write(result_header);
            result_pointer
                .as_ptr()
                .add(2)
                .write(ObjectStorageWord::from_raw(alias.result_bit_len));
            result_pointer
                .as_ptr()
                .add(4)
                .write(ObjectStorageWord::from_raw(alias.result_epoch));
        }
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
        let DecodedExecutionWord::Direct(reference) = (match source_word.decode() {
            Ok(decoded) => decoded,
            Err(_) => {
                return Err(reject(
                    existing_roots,
                    tail,
                    RegionSetWritableAppendRejection::NotBitstring,
                ));
            }
        }) else {
            return Err(reject(
                existing_roots,
                tail,
                RegionSetWritableAppendRejection::NotBitstring,
            ));
        };
        let (space, source_index, direct_kind) = match source
            .direct_coordinate(reference, RelocationWordLocation::Root(source_root_ordinal))
        {
            Ok(locus) => locus,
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
                    RegionSetWritableAppendRejection::Build(map_term_build_relocation_rejection(
                        rejection,
                    )),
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
                    RegionSetWritableAppendRejection::Build(map_term_build_relocation_rejection(
                        rejection,
                    )),
                ));
            }
        };
        let Some(result_bit_len) = window.bit_len.checked_add(tail_bits) else {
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
        if tail_bits == 0 && mode == RegionSetWritableAppendMode::Checked {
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
            if end > source.descriptor.young_capacity {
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
        let current = match (window.active_writable_epoch, window.lease) {
            (Some(source_epoch), Some(source_lease)) if window.bit_start == Some(0) => {
                let (_, record_plan, record) = match source.record_pointer(source_lease.slot_index)
                {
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
                    let descriptor =
                        unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
                    if descriptor.admits_writer_epoch(source_epoch)
                        && descriptor.owner.accessible_bit_len() == Some(window.bit_len)
                    {
                        let uniquely_owned = descriptor.owner.active_writable_is_uniquely_owned();
                        let Some(result_epoch) = source_epoch.checked_add(1) else {
                            return Err(reject(
                                existing_roots,
                                tail,
                                RegionSetWritableAppendRejection::SystemLimit,
                            ));
                        };
                        let prepared_growth = match descriptor
                            .owner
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
                            descriptor.generation,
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
        };
        if current.is_none() {
            if nonmoving_only {
                return Ok(Err((existing_roots, tail)));
            }
            let mut inline_bytes = Vec::new();
            let seeded_owner = if let (Some(bit_start), Some(source_lease)) =
                (window.bit_start, window.lease)
            {
                let (_, record_plan, record) = match source.record_pointer(source_lease.slot_index)
                {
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
                let descriptor =
                    unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
                BinaryOwnerLease::try_seed_active_writable(
                    descriptor.owner.accessible_bytes(),
                    bit_start,
                    window.bit_len,
                    &tail.bytes,
                    tail_bits,
                    result_bit_len,
                    match mode {
                        RegionSetWritableAppendMode::Checked => ActiveWritableSeedCapacity::Checked,
                        RegionSetWritableAppendMode::Private => ActiveWritableSeedCapacity::Private,
                    },
                )
            } else if window.bit_start.is_none() && window.lease.is_none() {
                let byte_len = match usize::try_from(window.bit_len.div_ceil(8)) {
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
                    window.bit_len,
                    &tail.bytes,
                    tail_bits,
                    result_bit_len,
                    match mode {
                        RegionSetWritableAppendMode::Checked => ActiveWritableSeedCapacity::Checked,
                        RegionSetWritableAppendMode::Private => ActiveWritableSeedCapacity::Private,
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
            let mut plan = match plan.prepare_with_root_binding(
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
                    | TermBuildPlanPreparationRejection::ImmediateWord(_)
                    | TermBuildPlanPreparationRejection::CohortImportedSource,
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
                drop(source);
                let commit =
                    self.finish_prepared_term_tail_stage(&mut plan, binary_vheap_base, stage);
                return Ok(Ok(RegionSetWritableAppendCommit {
                    rewritten_existing_roots: None,
                    exported_root: commit.exported_root,
                    copied_bits: window.bit_len,
                    replacement_young_binary_words: commit.replacement_young_binary_words,
                    replacement_old_binary_words: commit.replacement_old_binary_words,
                    retirement_incident: false,
                    allocation_words: commit.allocation_words,
                }));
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
                constructed_objects: _,
                constructed_words: _,
                allocation_words,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement,
                active_writable_alias,
            } = prepared;
            assert!(cohort_outputs.is_none());
            assert!(active_writable_alias.is_none());
            let retirement_incident = self.commit_stopped_replacement(
                &mut candidate,
                retirement,
                "a copied active writable result publishes one replacement owner",
            );
            return Ok(Ok(RegionSetWritableAppendCommit {
                rewritten_existing_roots: Some(rewritten_existing_roots),
                exported_root,
                copied_bits: window.bit_len,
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
            if young_end > descriptor.young_capacity {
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
            let (_, record_plan, record) = source
                .record_pointer(source_lease.slot_index)
                .map_err(map_term_build_relocation_rejection)?;
            if record_plan.kind != DescriptorRecordKind::ResidentBinaryLease {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            let pointer = destination_direct_pointer(
                source.base,
                &source.direct,
                DirectSpace::Young,
                descriptor.young_len,
            )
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
                ObjectStorageWord::header(header.kind(), 6)
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                ObjectStorageWord::from_raw(BINARY_WINDOW_ACTIVE_WRITABLE),
                ObjectStorageWord::from_raw(window.bit_len),
                ObjectStorageWord::from_raw(0),
                ObjectStorageWord::from_raw(source_epoch),
                ObjectStorageWord::execution(lease_word),
                ObjectStorageWord::from_raw(source_lease.slot_generation.get()),
            ]);
            Ok(Some((
                descriptor,
                young_end,
                words,
                record.cast::<ResidentBinaryLeaseDescriptor>(),
                pointer,
                exported_root,
            )))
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
        if let Some((descriptor, young_end, words, record, pointer, exported_root)) = fitting {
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
                base: source.base,
                allocation: source.allocation,
                direct: source.direct,
                descriptor,
                young_end,
                cold_end: descriptor.cold_len,
                words,
                starts: PreparedTermTailStarts::Borrowed(&starts),
                records: BuildVec::new_in(capture_allocator()),
            };
            drop(source);
            self.commit_prepared_term_tail(prepared_tail);
            let copied_bits =
                Self::commit_active_writable_alias(record, pointer, alias, &tail, prepared_growth);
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
        starts.extend([
            DirectStartShape::Boxed,
            DirectStartShape::Interior,
            DirectStartShape::Interior,
            DirectStartShape::Interior,
            DirectStartShape::Interior,
            DirectStartShape::Interior,
            DirectStartShape::Interior,
        ]);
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
        let plan = PreparedTermBuild {
            cohort_outputs: None,
            values,
            nodes: BuildVec::new_in(allocator.clone()),
            root: 0,
            node_placements: BuildVec::new_in(allocator).into_boxed_slice(),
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
            _thread_bound: PhantomData,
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
            constructed_objects: _,
            constructed_words: _,
            allocation_words: _,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement,
            active_writable_alias,
        } = prepared;
        assert!(cohort_outputs.is_none());
        let active_writable_alias = active_writable_alias
            .expect("an active writable append prepares exactly one result window");
        let retirement_incident = self.commit_stopped_replacement(
            &mut candidate,
            retirement,
            "an active writable alias publishes one replacement owner",
        );
        let (record, result_pointer) = {
            let source = LiveB5Source::open(self)
                .expect("a published active writable replacement remains valid");
            let (_, record_plan, record) = source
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
            let pointer = destination_direct_pointer(source.base, &source.direct, space, index)
                .expect("the active writable result start remains addressable");
            (record.cast::<ResidentBinaryLeaseDescriptor>(), pointer)
        };
        let copied_bits = Self::commit_active_writable_alias(
            record,
            result_pointer,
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
    /// Publication already validated the dense directory; this joins only the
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
        let (_, record_plan, record) = source
            .record_pointer(lease.slot_index)
            .map_err(|_| RegionSetWritableTailFinishRejection::OwnerStorageInvariant)?;
        if record_plan.kind != DescriptorRecordKind::ResidentBinaryLease {
            return Err(RegionSetWritableTailFinishRejection::OwnerStorageInvariant);
        }
        let mut record = record.cast::<ResidentBinaryLeaseDescriptor>();
        drop(source);
        // SAFETY: the process is stopped, `record_pointer` joined the exact
        // current RegionSet owner above, and no replacement can occur between
        // that qualification and the purpose-bound mutation the caller performs
        // through this borrow of the owner.
        let descriptor = unsafe { record.as_mut() };
        if !descriptor.admits_writer_epoch(epoch) {
            return Err(RegionSetWritableTailFinishRejection::InvalidWriter);
        }
        Ok((window.bit_len, descriptor))
    }

    /// Append one cons into vacant young capacity, from geometry the caller
    /// qualified for this exact owner.
    ///
    /// Returns the new cell and the descriptor it published, or `None` when
    /// the cell does not fit. A miss changes nothing.
    fn append_cons_in_geometry(
        &mut self,
        geometry: &SegmentGeometry,
        head: ExecutionWord,
        tail: ExecutionWord,
    ) -> Option<(ExecutionWord, CanonicalDescriptor)> {
        let (base, direct, descriptor, result) = {
            let source = LiveB5Source::from_geometry(self, geometry).ok()?;
            let descriptor = source.descriptor;
            let next_len = descriptor.young_len.checked_add(2)?;
            if next_len > descriptor.young_capacity
                || source
                    .start(DirectSpace::Young, descriptor.young_len)
                    .ok()?
                    != DirectStartShape::Vacant
                || source
                    .start(DirectSpace::Young, descriptor.young_len + 1)
                    .ok()?
                    != DirectStartShape::Vacant
            {
                return None;
            }
            let pointer = destination_direct_pointer(
                source.base,
                &source.direct,
                DirectSpace::Young,
                descriptor.young_len,
            )
            .ok()?;
            let result = ExecutionWord::direct(pointer, DirectKind::Cons).ok()?;
            (source.base, source.direct, descriptor, result)
        };
        let published = CanonicalDescriptor {
            young_len: descriptor.young_len + 2,
            ..descriptor
        };
        // SAFETY: this is the audited coallocated B5 representation boundary.
        // The published descriptor and direct layout prove both word and
        // packed-start extents lie inside the live allocation. Both starts
        // were checked vacant, and the sole owner remains exclusively borrowed.
        // Root coordinates cannot move during this append. Words and starts
        // become reachable only when the descriptor length is published last.
        // No allocation or fallible work follows the first
        // write, and the old owner and all aliases retain their coordinates.
        unsafe {
            let words = base
                .as_ptr()
                .add(direct.young_words_offset)
                .cast::<ObjectStorageWord>();
            words
                .add(descriptor.young_len)
                .write(ObjectStorageWord::execution(head));
            words
                .add(descriptor.young_len + 1)
                .write(ObjectStorageWord::execution(tail));
            for (index, shape) in [
                (descriptor.young_len, DirectStartShape::Cons),
                (descriptor.young_len + 1, DirectStartShape::Interior),
            ] {
                let packed = base
                    .as_ptr()
                    .add(direct.young_starts_offset + index / STARTS_PER_BYTE);
                let shift = (index % STARTS_PER_BYTE) * START_BITS;
                packed.write(packed.read() | ((shape as u8) << shift));
            }
            base.as_ptr()
                .add(direct.descriptor_offset)
                .cast::<CanonicalDescriptor>()
                .write(published);
        }
        Some((result, published))
    }

    fn try_append_rooted_snapshot_cons(
        &mut self,
        existing_roots: &[ExecutionWord],
        accumulator_root_ordinal: usize,
        item: ExecutionWord,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Option<RegionSetTermBuildCommit> {
        let accumulator = *existing_roots.get(accumulator_root_ordinal)?;
        let geometry = LiveB5Source::open_region_set_detach(self).ok()?.geometry();
        let (result, _) = self.append_cons_in_geometry(&geometry, item, accumulator)?;
        Some(RegionSetTermBuildCommit {
            cohort_outputs: None,
            rewritten_existing_roots: None,
            exported_root: result,
            constructed_objects: 1,
            constructed_words: 2,
            allocation_words: 2,
            fragment_words: 0,
            replacement_young_binary_words: binary_vheap_base.young_binary_words,
            replacement_old_binary_words: binary_vheap_base.old_binary_words,
            retirement_incident: false,
        })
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
        unsafe {
            match plan.kind {
                DescriptorRecordKind::ResidentFlatMap => {
                    let value = &*record.cast::<ResidentFlatMapDescriptor>().as_ptr();
                    value
                        .validate()
                        .map_err(|e| map_fragment_relocation_rejection(e.into()))?;
                    visit(index, &value.children.slots)
                }
                DescriptorRecordKind::ResidentNativeRecord => {
                    let value = &*record.cast::<ResidentNativeRecordDescriptor>().as_ptr();
                    value
                        .validate()
                        .map_err(|e| map_fragment_relocation_rejection(e.into()))?;
                    visit(index, &value.children.slots)
                }
                DescriptorRecordKind::ResidentFun => {
                    let value = &*record.cast::<ResidentFunDescriptor>().as_ptr();
                    value
                        .validate_marker(source.marker())
                        .map_err(|e| map_fragment_relocation_rejection(e.into()))?;
                    visit(index, &value.children.slots)
                }
                DescriptorRecordKind::ResidentMapOrigin => {
                    let value = &*record.cast::<ResidentMapOriginDescriptor>().as_ptr();
                    visit(index, &value.children)
                }
                DescriptorRecordKind::ResidentMatchContext => {
                    let value = &*record.cast::<ResidentMatchContextDescriptor>().as_ptr();
                    visit(index, core::slice::from_ref(&value.source))
                }
                DescriptorRecordKind::HamtMap => {
                    let value = &*record.cast::<HamtDescriptor>().as_ptr();
                    value.validate_vm(source.marker()).map_err(|e| {
                        map_fragment_relocation_rejection(
                            DescriptorPayloadRejection::HamtMap(e).into(),
                        )
                    })?;
                    let one_based_slot = NonZeroU32::new(
                        u32::try_from(index + 1)
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                    )
                    .expect("a checked descriptor has a nonzero ordinal");
                    for entry in value.origins.entries() {
                        for (child, token) in [entry.key(), entry.value()].into_iter().enumerate() {
                            let origin = source
                                .qualify_resident_map_origin(
                                    value,
                                    *token,
                                    if child == 0 {
                                        ResidentMapOriginRole::Key
                                    } else {
                                        ResidentMapOriginRole::Value
                                    },
                                    RelocationWordLocation::DescriptorChild {
                                        one_based_slot,
                                        index: child,
                                    },
                                )
                                .map_err(map_fragment_relocation_rejection)?;
                            visit(origin.source_index, &origin.descriptor.children)?;
                        }
                    }
                    Ok(())
                }
                _ => Ok(()),
            }
        }
    }

    fn graft_unread_descriptor_field(&mut self, index: usize, child: usize, copied: ExecutionWord) {
        let source = LiveB5Source::open_region_set_detach(self)
            .expect("completed Preserve append retains checked records");
        let (_, plan, record) = source
            .record_pointer(index)
            .expect("prevalidated field retains its descriptor ordinal");
        let kind = plan.kind;
        drop(source);
        // SAFETY: the original message scan validates this concrete child slot.
        // Preserve append retains descriptor ordinals/kinds and duplicates their
        // original child arrays. The sole stopped mutable owner excludes other
        // borrows. Only a Copy execution word changes, never an Arc or user owner.
        unsafe {
            match kind {
                DescriptorRecordKind::ResidentFlatMap => {
                    let value = &mut *record.cast::<ResidentFlatMapDescriptor>().as_ptr();
                    value.children.slots[child] = copied;
                }
                DescriptorRecordKind::ResidentNativeRecord => {
                    let value = &mut *record.cast::<ResidentNativeRecordDescriptor>().as_ptr();
                    value.children.slots[child] = copied;
                }
                DescriptorRecordKind::ResidentFun => {
                    let value = &mut *record.cast::<ResidentFunDescriptor>().as_ptr();
                    value.children.slots[child] = copied;
                }
                DescriptorRecordKind::ResidentMapOrigin => {
                    (*record.cast::<ResidentMapOriginDescriptor>().as_ptr()).children[child] =
                        copied;
                }
                DescriptorRecordKind::ResidentMatchContext => {
                    assert_eq!(child, 0);
                    (*record.cast::<ResidentMatchContextDescriptor>().as_ptr()).source = copied;
                }
                _ => unreachable!("only original resident execution fields are grafted"),
            }
        }
    }

    fn graft_unread_literal_field(
        &mut self,
        space: DirectSpace,
        index: usize,
        copied: ExecutionWord,
    ) {
        let source = LiveB5Source::open_region_set_detach(self)
            .expect("the completed append retains its checked owner");
        let offset = match space {
            DirectSpace::Young => source.direct.young_words_offset,
            DirectSpace::Old => source.direct.old_words_offset,
        };
        let base = source.base;
        assert!(
            index
                < match space {
                    DirectSpace::Young => source.descriptor.young_len,
                    DirectSpace::Old => source.descriptor.old_len,
                }
        );
        drop(source);
        // SAFETY: the original stopped message scan validates this execution
        // field before append. Preserve append changes only the allocation base
        // and vacant tail, never this field coordinate. The sole mutable owner
        // excludes intervening collection or publication; ExecutionWord has no
        // destructor. The complete caller roots are already rewritten.
        unsafe {
            base.as_ptr()
                .add(offset)
                .cast::<ObjectStorageWord>()
                .add(index)
                .write(ObjectStorageWord::execution(copied));
        }
    }

    fn reserve_selected_literal_origin_append(
        &mut self,
        additional: usize,
        mut charge: impl FnMut(usize),
    ) -> Result<(), FragmentHeapCopyRejection> {
        if additional == 0 {
            return Ok(());
        }
        let handle = self.handle.ok_or(FragmentHeapCopyRejection::Destination)?;
        // SAFETY: exclusive access to the sole live owner permits capacity
        // admission in its initialized header. No source loan survives here.
        // This is the last fallible step before the existing tail publication.
        let origins = unsafe { &mut (*handle.0.as_ptr()).literal_origins };
        if additional > origins.capacity() - origins.len() {
            charge(
                origins
                    .len()
                    .saturating_mul(size_of::<ResidentLiteralOrigin>()),
            );
        }
        origins
            .try_reserve_exact(additional)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)
    }

    fn commit_prepared_term_tail_with_origin_append<Words: AsRef<[ObjectStorageWord]>>(
        &mut self,
        tail: PreparedTermBuildTail<'_, Words>,
        literal_origins: Option<Vec<ResidentLiteralOrigin>>,
        append: Vec<(usize, ResidentLiteralOrigin)>,
    ) {
        let PreparedTermBuildTail {
            placement,
            base,
            allocation,
            direct,
            descriptor,
            young_end,
            cold_end,
            words,
            starts,
            records,
        } = tail;
        // An all-inline or wholly reused graph has no physical tail to
        // publish. In particular, a header-only owner has no canonical
        // descriptor section, so even forming its backing pointers is invalid.
        if words.as_ref().is_empty()
            && starts.is_empty()
            && records.is_empty()
            && literal_origins.is_none()
            && append.is_empty()
        {
            assert_eq!(young_end, descriptor.young_len);
            assert_eq!(cold_end, descriptor.cold_len);
            return;
        }
        let young_fragment_words = descriptor
            .young_fragment_words
            .checked_add(if placement == HeapObjectPlacement::Fragment {
                young_end - descriptor.young_len
            } else {
                0
            })
            .expect("the checked vacant tail fits its original direct extent");
        for (ordinal, (plan, record, mut slot)) in records.into_iter().enumerate() {
            assert_eq!(slot.age, HeapObjectAge::Fresh);
            slot.placement = placement;
            let record = record.expect("every prepared tail record is filled before publication");
            match record {
                PreparedTermBuildTailRecord::Resident(record) => {
                    write_resident_descriptor_record_at(base, allocation, plan, record)
                        .expect("the prepared record kind and extent were checked before mutation");
                }
                PreparedTermBuildTailRecord::Hamt(record) => {
                    write_hamt_descriptor_record(base, allocation, plan, record)
                        .expect("the prepared HAMT kind and extent were checked before mutation");
                }
            }
            write_initialized_descriptor_slot_at(
                base,
                direct.cold_slots_offset,
                descriptor.cold_len + ordinal,
                slot,
            );
        }
        // SAFETY: the sole B5 owner is exclusively borrowed. Every word,
        // packed start and typed record belongs to a checked vacant tail.
        // All values and slot locators are resolved before the first write.
        // Both initialized lengths publish last, so existing roots keep their
        // exact coordinates and no refusal can expose a partial result.
        unsafe {
            if let Some(origins) = literal_origins {
                (*base.as_ptr().cast::<B5Header>()).literal_origins = origins;
            }
            let origins = &mut (*base.as_ptr().cast::<B5Header>()).literal_origins;
            assert!(append.len() <= origins.capacity() - origins.len());
            for (index, entry) in append {
                origins.insert(index, entry);
            }
            let destination = base
                .as_ptr()
                .add(direct.young_words_offset)
                .cast::<ObjectStorageWord>();
            for (offset, word) in words.as_ref().iter().copied().enumerate() {
                destination.add(descriptor.young_len + offset).write(word);
            }
            for offset in 0..starts.len() {
                let shape = starts.at(offset);
                let index = descriptor.young_len + offset;
                let packed = base
                    .as_ptr()
                    .add(direct.young_starts_offset + index / STARTS_PER_BYTE);
                let shift = (index % STARTS_PER_BYTE) * START_BITS;
                let metadata = DirectStartMetadata::allocated(shape, placement);
                packed.write(packed.read() | (metadata.bits() << shift));
            }
            base.as_ptr()
                .add(direct.descriptor_offset)
                .cast::<CanonicalDescriptor>()
                .write(CanonicalDescriptor {
                    young_len: young_end,
                    young_fragment_words,
                    cold_len: cold_end,
                    ..descriptor
                });
        }
    }

    fn pin_active_writable_slots(&mut self, slots: &[usize]) {
        if slots.is_empty() {
            return;
        }

        {
            let source =
                LiveB5Source::open(self).expect("a published detach source remains a valid owner");
            for &slot_index in slots {
                let (_, plan, _) = source
                    .record_pointer(slot_index)
                    .expect("detach preflight retained an exact descriptor slot");
                assert_eq!(plan.kind, DescriptorRecordKind::ResidentBinaryLease);
            }
            // Full validation and every selected-kind check finish before the
            // first pin mutates a descriptor.
        }

        for &slot_index in slots {
            let mut record = {
                let source = LiveB5Source::open_region_set_detach(self)
                    .expect("a validated published detach source remains available");
                let (_, plan, record) = source
                    .record_pointer(slot_index)
                    .expect("detach preflight retained an exact descriptor slot");
                assert_eq!(plan.kind, DescriptorRecordKind::ResidentBinaryLease);
                record.cast::<ResidentBinaryLeaseDescriptor>()
            };
            // SAFETY: this method holds the sole mutable RegionSet owner and
            // the completed detach preflight supplied each exact initialized
            // BinaryLease slot once. No owner view survives this block.
            let descriptor = unsafe { record.as_mut() };
            descriptor.pin_after_detach();
        }
    }

    pub(super) fn build_empty(
        lease: &SchedulerTermLease,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        Self::build(lease, FreshB5Input::empty()).map_err(map_empty_build_rejection)
    }

    /// Capture the exact non-authoritative identity for one lexical root scan.
    ///
    /// This reads the marker in the live B5 header and does not advance the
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
        let handle = self
            .handle
            .expect("a borrowed RegionSet owner retains one live B5 allocation");
        // SAFETY: a live private handle always names the initialized leading
        // B5 header. Consuming close, collection, and drop cannot coexist with
        // this shared borrow.
        let marker = unsafe { &(*handle.0.as_ptr()).marker };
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

    fn commit_map_update_point_append(
        &mut self,
        result: HamtDescriptor,
        origin: Option<ResidentMapOriginDescriptor>,
        result_plan: DescriptorRecordPlan,
        origin_plan: Option<DescriptorRecordPlan>,
        new_cold_len: usize,
    ) {
        let (base, allocation) = self
            .live_base_and_layout()
            .expect("a stopped map append retains its validated owner");
        let descriptor = read_canonical_descriptor(base, allocation)
            .expect("a stopped map append retains its canonical descriptor");
        assert_eq!(result_plan.kind, DescriptorRecordKind::HamtMap);
        assert_eq!(origin.is_some(), origin_plan.is_some());
        assert_eq!(
            new_cold_len,
            descriptor.cold_len + 1 + usize::from(origin.is_some())
        );
        assert!(new_cold_len <= descriptor.cold_capacity);
        let direct = DirectLayout::reconstruct(descriptor)
            .expect("the published owner retains its checked directory layout");
        let result_slot = ColdDescriptorSlot {
            generation: DescriptorSlotGeneration::INITIAL,
            locator: PackedDescriptorRecordLocator::new(result_plan.kind, result_plan.offset)
                .expect("the prepared map record has a checked locator"),
            age: HeapObjectAge::Fresh,
            placement: HeapObjectPlacement::Heap,
        };
        let origin_slot = origin_plan.map(|plan| ColdDescriptorSlot {
            generation: DescriptorSlotGeneration::INITIAL,
            locator: PackedDescriptorRecordLocator::new(plan.kind, plan.offset)
                .expect("the prepared origin record has a checked locator"),
            age: HeapObjectAge::Fresh,
            placement: HeapObjectPlacement::Heap,
        });
        let (_, descriptor_offset) = Layout::new::<B5Header>()
            .extend(Layout::new::<CanonicalDescriptor>())
            .expect("the fixed B5 descriptor layout is representable");

        // All allocation, validation, and injected failure points have settled.
        // The owner is stopped and uniquely borrowed. Tail records and slots
        // become part of its initialized prefix only when `cold_len` changes.
        unsafe {
            write_hamt_descriptor_record(base, allocation, result_plan, result)
                .expect("the prepared append reserves the HAMT record extent");
            if let (Some(origin), Some(plan)) = (origin, origin_plan) {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentMapOriginDescriptor>()
                    .write(origin);
            }
            let slots = base
                .as_ptr()
                .add(direct.cold_slots_offset)
                .cast::<ColdDescriptorSlot>();
            slots.add(descriptor.cold_len).write(result_slot);
            if let Some(slot) = origin_slot {
                slots.add(descriptor.cold_len + 1).write(slot);
            }
            base.as_ptr()
                .add(descriptor_offset)
                .cast::<CanonicalDescriptor>()
                .write(CanonicalDescriptor {
                    cold_len: new_cold_len,
                    ..descriptor
                });
        }
    }

    fn map_update_hamt_descriptor_with_open_source<'owner>(
        &'owner self,
        source: ExecutionWord,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Option<(DescriptorReference, &'owner HamtDescriptor)> {
        let DecodedExecutionWord::External(reference) = source.decode().ok()? else {
            return None;
        };
        if reference.kind() != ExternalKind::Boxed || reference.word_offset() != 0 {
            return None;
        }
        let one_based_slot = NonZeroU32::new(reference.owner_slot())?;
        let index = usize::try_from(one_based_slot.get() - 1).ok()?;
        if open_source.is_none() {
            *open_source = Some(LiveB5Source::open_region_set_detach(self).ok()?);
        }
        let published = open_source.as_ref()?;
        let (slot, plan, record) = published.record_pointer(index).ok()?;
        if plan.kind != DescriptorRecordKind::HamtMap {
            return None;
        }
        // SAFETY: this private published owner retains the exact initialized
        // slot and the targeted record projection checks kind, offset, and
        // allocation extent before the typed borrow. The returned reference
        // cannot outlive the shared borrow of the owner.
        let descriptor = unsafe { &*record.cast::<HamtDescriptor>().as_ptr() };
        descriptor.validate_vm(published.marker()).ok()?;
        let (owner_generation, scope_epoch) = self.owner_identity().ok()?;
        Some((
            DescriptorReference {
                one_based_slot,
                owner_generation,
                scope_epoch,
                generation: slot.generation,
                kind: plan.kind,
            },
            descriptor,
        ))
    }

    fn map_update_flat_descriptor_with_open_source<'owner>(
        &'owner self,
        source: ExecutionWord,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Option<(DescriptorReference, &'owner ResidentFlatMapDescriptor)> {
        let DecodedExecutionWord::External(reference) = source.decode().ok()? else {
            return None;
        };
        if reference.kind() != ExternalKind::Boxed || reference.word_offset() != 0 {
            return None;
        }
        let one_based_slot = NonZeroU32::new(reference.owner_slot())?;
        let index = usize::try_from(one_based_slot.get() - 1).ok()?;
        if open_source.is_none() {
            *open_source = Some(LiveB5Source::open_region_set_detach(self).ok()?);
        }
        let published = open_source.as_ref()?;
        let (slot, plan, record) = published.record_pointer(index).ok()?;
        if plan.kind != DescriptorRecordKind::ResidentFlatMap {
            return None;
        }
        // SAFETY: this published owner retains the exact initialized slot;
        // the targeted projection checks its kind, offset, and extent before
        // the typed borrow. The payload check matches project_descriptor.
        let map = unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
        map.validate().ok()?;
        let (owner_generation, scope_epoch) = self.owner_identity().ok()?;
        let descriptor = DescriptorReference {
            one_based_slot,
            owner_generation,
            scope_epoch,
            generation: slot.generation,
            kind: plan.kind,
        };
        Some((descriptor, map))
    }

    fn lexical_root_scan_identity(
        &self,
        vm: &VmIdentityDomain,
    ) -> Result<RegionRootScanIdentity, TermDomainClockRejection> {
        let handle = self
            .handle
            .expect("a borrowed RegionSet owner retains one live B5 allocation");
        // SAFETY: the lexical ProcessTermScope holds the live owner for this
        // complete nonescaping read.
        let marker = unsafe { &(*handle.0.as_ptr()).marker };
        marker
            .root_scan_stamp_for_vm(vm)
            .map(|stamp| RegionRootScanIdentity { stamp })
    }

    fn validate_root_scan_identity(
        &self,
        identity: &RegionRootScanIdentity,
    ) -> Result<(), RegionRootValidationRejection> {
        let handle = self
            .handle
            .ok_or(RegionRootValidationRejection::OwnerStorageMalformed)?;
        // SAFETY: a live handle names the initialized immutable B5 header.
        let marker = unsafe { &(*handle.0.as_ptr()).marker };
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
        let handle = self
            .handle
            .expect("a borrowed RegionSet owner retains one live B5 allocation");
        // SAFETY: the exclusive owner borrow grants exclusive access to the
        // initialized marker in the live leading B5 header.
        unsafe { &mut (*handle.0.as_ptr()).marker }.advance_scope_epoch(lease)
    }

    /// Initialize a checked fresh layout after its input domains are validated.
    fn build_fresh_with_plan(
        lease: &SchedulerTermLease,
        mut input: FreshB5Input,
        plan: B5LayoutPlan,
        faults: FaultSelector,
    ) -> Result<Self, B5BuildRejection> {
        let expected_descriptor = plan.canonical_descriptor(&input);
        let marker = lease
            .mint_publication_target_marker()
            .map_err(B5BuildRejection::TermDomain)?;
        #[cfg(test)]
        {
            update_test_lifecycle(|snapshot| snapshot.allocation_attempts += 1);
            faults.check(BuildFaultPoint::BeforeAllocation)?;
        }

        // SAFETY: the complete checked layout has nonzero header size and a
        // supported alignment. A null result is handled as typed failure.
        let raw = unsafe { alloc(plan.allocation) };
        let base = NonNull::new(raw).ok_or(B5BuildRejection::AllocationFailure)?;
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.allocations += 1);
        let mut draft = B5Draft::new(base, plan);

        let layout_format = LayoutFormatWord::encode(draft.layout)?;
        // SAFETY: the allocation begins with a complete, properly aligned B5
        // header extent and has not initialized that header before this write.
        unsafe {
            draft.base().as_ptr().cast::<B5Header>().write(B5Header {
                marker,
                layout_format,
                literal_origins: Vec::new(),
            });
        }
        draft.header_initialized = true;
        #[cfg(test)]
        faults.check(BuildFaultPoint::AfterHeader)?;

        if let (Some(offset), Some(descriptor)) =
            (draft.plan.descriptor_offset, expected_descriptor)
        {
            // SAFETY: checked `Layout::extend` reserves this exact descriptor
            // extent, which is still uninitialized.
            unsafe {
                draft
                    .base()
                    .as_ptr()
                    .add(offset)
                    .cast::<CanonicalDescriptor>()
                    .write(descriptor);
            }
            draft.descriptor_initialized = true;
            #[cfg(test)]
            faults.check(BuildFaultPoint::AfterDescriptor)?;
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
            let record_plan = draft.plan.records[index];
            let input_index = input
                .descriptor_input_index(index)
                .ok_or(B5BuildRejection::MissingDescriptorInput)?;
            // Initial inputs declare target-heap generations for owning
            // fixtures. Production starts empty; foreign imports use their
            // separate fresh-slot writers, regardless of source age.
            let age = match input_index {
                FreshDescriptorInputIndex::Resident(index) => {
                    match input.resident_descriptors[index].as_ref() {
                        Some(ResidentDescriptorInput::BinaryLease(descriptor)) => {
                            HeapObjectAge::from_binary_generation(descriptor.generation)
                        }
                        _ => HeapObjectAge::Fresh,
                    }
                }
                FreshDescriptorInputIndex::Hamt(index) => HeapObjectAge::from_binary_generation(
                    input.hamt_descriptors[index]
                        .descriptor
                        .as_ref()
                        .ok_or(B5BuildRejection::MissingDescriptorInput)?
                        .generation,
                ),
            };
            match input_index {
                FreshDescriptorInputIndex::Resident(input_index) => {
                    let record = input.resident_descriptors[input_index]
                        .take()
                        .ok_or(B5BuildRejection::MissingDescriptorInput)?;
                    write_resident_descriptor_record(&mut draft, index, record)?;
                }
                FreshDescriptorInputIndex::Hamt(input_index) => {
                    let record = input.hamt_descriptors[input_index]
                        .descriptor
                        .take()
                        .ok_or(B5BuildRejection::MissingHamtDescriptor {
                            slot_index: input.hamt_descriptors[input_index].slot_index,
                        })?;
                    // the checked record plan fixes the HamtMap kind,
                    // alignment, extent, and one-time initialization.
                    write_hamt_descriptor_record(draft.base(), draft.layout, record_plan, record)
                        .expect("the private draft reserves the checked HAMT extent");
                    draft.descriptor_records_initialized += 1;
                }
            }
            #[cfg(test)]
            faults.check(BuildFaultPoint::AfterDescriptorRecord(index + 1))?;

            let locator = PackedDescriptorRecordLocator::new(record_plan.kind, record_plan.offset)?;
            let slot = ColdDescriptorSlot {
                generation: DescriptorSlotGeneration::INITIAL,
                locator,
                age,
                placement: HeapObjectPlacement::Heap,
            };
            let slots_offset = draft
                .plan
                .cold_slots_offset
                .expect("a descriptor record has a directory slot");
            // SAFETY: checked layout reserves the complete slot directory and
            // this index is initialized exactly once.
            unsafe {
                draft
                    .base()
                    .as_ptr()
                    .add(slots_offset)
                    .cast::<ColdDescriptorSlot>()
                    .add(index)
                    .write(slot);
            }
            draft.descriptor_slots_initialized += 1;
            #[cfg(test)]
            faults.check(BuildFaultPoint::AfterDescriptorSlot(index + 1))?;
        }

        #[cfg(test)]
        {
            faults.check(BuildFaultPoint::BeforePublication)?;
            if faults.matches(BuildFaultPoint::CorruptLayoutControlBeforeValidation) {
                // SAFETY: this is a prepublication injected control fault. The
                // draft retains the authoritative `Layout` for rollback.
                unsafe {
                    (*draft.base().as_ptr().cast::<B5Header>()).layout_format =
                        LayoutFormatWord(NonZeroU64::new(0b111).unwrap());
                }
            }
            if faults.matches(BuildFaultPoint::CorruptSlotControlBeforeValidation)
                && !draft.plan.records.is_empty()
            {
                let slots_offset = draft.plan.cold_slots_offset.unwrap();
                // SAFETY: this injected fault changes private slot control
                // only while the draft remains unreachable. Rollback uses the
                // safe record plan, not this corrupted directory entry.
                unsafe {
                    let slot = &mut *draft
                        .base()
                        .as_ptr()
                        .add(slots_offset)
                        .cast::<ColdDescriptorSlot>();
                    slot.locator = PackedDescriptorRecordLocator(
                        NonZeroU64::new(0xff_u64 << DESCRIPTOR_KIND_SHIFT).unwrap(),
                    );
                }
            }
        }

        draft.validate_before_publication(expected_descriptor)?;
        Ok(draft.publish())
    }

    fn prepare_term_build_candidate(
        &self,
        lease: &SchedulerTermLease,
        existing_roots: &[ExecutionWord],
        mut plan: PreparedTermBuild,
        replacement_young_binary_words: usize,
        replacement_old_binary_words: usize,
    ) -> Result<PreparedRegionSetTermBuild, RegionSetTermBuildRejection> {
        let source = LiveB5Source::open(self).map_err(map_term_build_relocation_rejection)?;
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
            young_capacity: if young_len > source.descriptor.young_capacity {
                Self::term_build_growth_capacity(source.descriptor, plan.direct_words)?
            } else {
                source.descriptor.young_capacity
            },
            old_len: source.descriptor.old_len,
            old_capacity: source.descriptor.old_capacity,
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
                TermBuildNode::Ref { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentRef);
                }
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
                TermBuildNode::Pid { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentPid);
                }
                TermBuildNode::Fun { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentFun);
                }
                TermBuildNode::BigInt { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentBigInt);
                }
                TermBuildNode::Float { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentFloat);
                }
                TermBuildNode::FlatMap { .. } => {
                    record_kinds.push(DescriptorRecordKind::ResidentFlatMap);
                }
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
                TermBuildNode::Cons { .. }
                | TermBuildNode::Tuple { .. }
                | TermBuildNode::TupleUpdate { .. }
                | TermBuildNode::BinaryView { .. } => {}
            }
        }
        if record_kinds.len() != cold_len {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        // New records consume the source's existing typed-record reserve.
        let record_reserve = source
            .remaining_record_reserve_after(&record_kinds[source.descriptor.cold_len..])
            .map_err(map_term_build_relocation_rejection)?;
        let record_reserve = B5LayoutPlan::resident_record_reserve(descriptor, record_reserve)
            .map_err(map_term_build_build_rejection)?;
        let layout = B5LayoutPlan::prepare_descriptor_with_record_reserve(
            Some(descriptor),
            &record_kinds,
            record_reserve,
        )
        .map_err(map_term_build_build_rejection)?;
        let faults = RelocationFaultSelector::default();
        let (mut draft, destination) = begin_stopped_replacement(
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
            &destination,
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
            &destination,
            DirectSpace::Old,
            descriptor.old_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_term_build_relocation_rejection)?;
        let rewritten_existing_roots = rewrite_stopped_roots(
            existing_roots,
            &source,
            draft.base(),
            &destination,
            &faults,
            &mut work,
        )
        .map_err(map_term_build_relocation_rejection)?;
        initialize_relocated_descriptors(
            &mut draft,
            &source,
            &destination,
            None,
            &faults,
            &mut work,
        )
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
            let source_descriptor = unsafe {
                &*source_record
                    .cast::<ResidentBinaryLeaseDescriptor>()
                    .as_ptr()
            };
            if !source_descriptor.admits_writer_epoch(alias.source_epoch)
                || source_descriptor.owner.accessible_bit_len() != Some(source_window.bit_len)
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
                    kind,
                } => {
                    let TermBuildNodePlacement::Cold { ordinal } = placement else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_fun(
                        &mut draft,
                        &source,
                        &destination,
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
                        *kind,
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
                        &destination,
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
                            draft.base(),
                            &destination,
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
                            draft.base(),
                            &destination,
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
                    let TermBuildNodePlacement::Direct {
                        offset,
                        kind: DirectKind::Boxed,
                    } = placement
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_tuple_update(
                        &mut draft,
                        &source,
                        &destination,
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
                TermBuildNode::BigInt { sign, limbs } => {
                    let destination_index =
                        cold_descriptor_destination(placement, source.descriptor.cold_len)?;
                    let mut copied_limbs = Vec::new();
                    copied_limbs
                        .try_reserve_exact(limbs.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    if !has_exact_capacity(&copied_limbs, limbs.len()) {
                        return Err(RegionSetTermBuildRejection::Allocation);
                    }
                    copied_limbs.extend_from_slice(limbs);
                    let record = ResidentDescriptorInput::BigInt(
                        ResidentBigIntDescriptor::new(
                            *sign,
                            finish_exact_box(copied_limbs, limbs.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                        )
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
                    let destination_index =
                        cold_descriptor_destination(placement, source.descriptor.cold_len)?;
                    let value = f64::from_bits(*bits);
                    let record = ResidentDescriptorInput::Float(
                        ResidentFloatDescriptor::new(value)
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    );
                    install_initial_term_build_descriptor(
                        &mut draft,
                        destination_index,
                        record,
                        &faults,
                    )?;
                }
                TermBuildNode::FlatMap {
                    pair_count,
                    children,
                } => {
                    let TermBuildNodePlacement::Cold { ordinal } = placement else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_flat_map(
                        &mut draft,
                        &source,
                        &destination,
                        &plan,
                        existing_roots,
                        &[],
                        *pair_count,
                        children,
                        source.descriptor.young_len,
                        source.descriptor.cold_len,
                        ordinal,
                        &faults,
                        &mut work,
                    )?;
                }
                TermBuildNode::NativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                    fields,
                } => {
                    let TermBuildNodePlacement::Cold { ordinal } = placement else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    initialize_term_build_native_record(
                        &mut draft,
                        &source,
                        &destination,
                        &plan,
                        existing_roots,
                        &[],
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
                        &destination,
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
                    ..
                } => {
                    let TermBuildNodePlacement::Direct { offset, .. } = placement else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    let index = source
                        .descriptor
                        .young_len
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let words = term_build_binary_view_words(
                        &source,
                        &plan,
                        existing_roots,
                        *value,
                        expected,
                        *kind,
                        *bit_start,
                        *bit_len,
                        &mut work,
                    )?;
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
                    ..
                } => {
                    let (kind, bit_start, bit_len) = (*kind, *bit_start, *bit_len);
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
                        let mut words = Vec::with_capacity(if active_epoch == 0 { 6 } else { 7 });
                        words.push(
                            ObjectStorageWord::header(kind, if active_epoch == 0 { 5 } else { 6 })
                                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                        );
                        words.push(ObjectStorageWord::from_raw(if active_epoch == 0 {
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
        initialize_term_build_starts(
            &mut draft,
            &source,
            &plan,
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
            let pointer =
                destination_direct_pointer(draft.base(), &destination, DirectSpace::Young, index)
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
                draft.base(),
                &destination,
                source.descriptor.young_len,
                source.descriptor.cold_len,
                RelocationWordLocation::Root(existing_roots.len()),
                &mut work,
            )?
        };
        resolve_term_build_cohort_outputs(
            &mut plan,
            existing_roots,
            &source,
            draft.base(),
            &destination,
            source.descriptor.young_len,
            source.descriptor.cold_len,
            &mut work,
        )?;
        draft
            .validate_before_publication(Some(descriptor))
            .map_err(map_term_build_build_rejection)?;
        let candidate = draft.publish();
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
        let cohort_outputs = plan.cohort_outputs.take().and_then(|outputs| outputs.words);
        Ok(PreparedRegionSetTermBuild {
            cohort_outputs,
            candidate,
            existing_roots: rewritten_existing_roots,
            exported_root,
            constructed_objects: plan.nodes.len() + usize::from(active_writable_alias.is_some()),
            constructed_words: plan.direct_words,
            allocation_words: plan.allocation_words,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement: source.retirement_plan(),
            active_writable_alias,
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
        let (base, allocation) = self.live_base_and_layout()?;
        let descriptor = read_canonical_descriptor(base, allocation)?;
        let direct = DirectLayout::reconstruct(descriptor)?;
        if direct.through_cold_slots.size() > allocation.size() {
            return Err(B5ProjectionRejection::AllocationExtentMismatch);
        }
        let (len, words_offset, starts_offset, start_bytes) = match space {
            DirectSpace::Young => (
                descriptor.young_len,
                direct.young_words_offset,
                direct.young_starts_offset,
                direct.young_start_bytes,
            ),
            DirectSpace::Old => (
                descriptor.old_len,
                direct.old_words_offset,
                direct.old_starts_offset,
                direct.old_start_bytes,
            ),
        };
        if index >= len {
            return Err(B5ProjectionRejection::IndexOutOfBounds);
        }
        let observed_shape = read_start_shape(base, starts_offset, start_bytes, index)?;
        if observed_shape != expected_shape {
            return Err(B5ProjectionRejection::NotExactStart {
                expected: expected_shape,
                observed: observed_shape,
            });
        }
        let byte_offset = words_offset
            .checked_add(
                index
                    .checked_mul(size_of::<ObjectStorageWord>())
                    .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
            )
            .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
        validate_record_extent(
            byte_offset,
            Layout::new::<ObjectStorageWord>(),
            allocation.size(),
        )
        .map_err(B5ProjectionRejection::DescriptorControl)?;
        // SAFETY: bounds, alignment, exact-start shape, and allocation extent
        // were validated, and the pointer is derived from the live base.
        let word = unsafe {
            base.as_ptr()
                .add(byte_offset)
                .cast::<ObjectStorageWord>()
                .read()
        };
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
    fn project_descriptor_at_checked_locus(
        &self,
        reference: DescriptorReference,
        slot: ColdDescriptorSlot,
        observed_kind: DescriptorRecordKind,
        record: NonNull<u8>,
    ) -> Result<ResidentDescriptorView<'_>, B5ProjectionRejection> {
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
            DescriptorRecordKind::ResidentBigInt => {
                // SAFETY: the qualified slot kind, exact checked record start,
                // alignment, and complete extent select this concrete type.
                let descriptor = unsafe { &*record.cast::<ResidentBigIntDescriptor>().as_ptr() };
                descriptor
                    .validate()
                    .map_err(DescriptorPayloadRejection::BigInt)?;
                Ok(ResidentDescriptorView::BigInt(descriptor))
            }
            DescriptorRecordKind::ResidentFloat => {
                // SAFETY: same qualified concrete-record premise.
                let descriptor = unsafe { &*record.cast::<ResidentFloatDescriptor>().as_ptr() };
                descriptor
                    .validate()
                    .map_err(DescriptorPayloadRejection::Float)?;
                Ok(ResidentDescriptorView::Float(descriptor))
            }
            DescriptorRecordKind::ResidentRef => {
                // SAFETY: same qualified concrete-record premise.
                Ok(ResidentDescriptorView::Ref(unsafe {
                    &*record.cast::<ResidentRefDescriptor>().as_ptr()
                }))
            }
            DescriptorRecordKind::ResidentMagicRef => {
                // SAFETY: same qualified concrete-record premise.
                let descriptor = unsafe { &*record.cast::<ResidentMagicRefDescriptor>().as_ptr() };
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
                Ok(ResidentDescriptorView::Port(unsafe {
                    &*record.cast::<ResidentPortDescriptor>().as_ptr()
                }))
            }
            DescriptorRecordKind::ResidentResource => {
                // SAFETY: same qualified concrete-record premise.
                Ok(ResidentDescriptorView::Resource(unsafe {
                    &*record.cast::<ResidentResourceDescriptor>().as_ptr()
                }))
            }
            DescriptorRecordKind::ResidentPid => {
                // SAFETY: same qualified concrete-record premise.
                Ok(ResidentDescriptorView::Pid(unsafe {
                    &*record.cast::<ResidentPidDescriptor>().as_ptr()
                }))
            }
            DescriptorRecordKind::ResidentFlatMap => {
                // SAFETY: the qualified slot kind, exact checked record start,
                // alignment, and complete extent select this concrete type.
                let descriptor = unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
                descriptor.validate()?;
                Ok(ResidentDescriptorView::FlatMap(descriptor))
            }
            DescriptorRecordKind::HamtMap => Err(
                B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection {
                    kind: observed_kind,
                },
            ),
            DescriptorRecordKind::ResidentMapOrigin => Err(
                B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection {
                    kind: observed_kind,
                },
            ),
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: the qualified slot kind and checked record extent
                // select one concrete ordinary lease.
                let descriptor =
                    unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
                descriptor.validate_process_ownership()?;
                Ok(ResidentDescriptorView::BinaryLease(descriptor))
            }
            DescriptorRecordKind::ResidentMatchContext => {
                // SAFETY: same qualified concrete-record premise.
                let descriptor =
                    unsafe { &*record.cast::<ResidentMatchContextDescriptor>().as_ptr() };
                descriptor
                    .validate_cursor()
                    .map_err(DescriptorPayloadRejection::MatchContext)?;
                Ok(ResidentDescriptorView::MatchContext(descriptor))
            }
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: the qualified slot kind, exact checked record start,
                // alignment, and complete extent select this concrete type.
                let descriptor =
                    unsafe { &*record.cast::<ResidentNativeRecordDescriptor>().as_ptr() };
                descriptor.validate()?;
                Ok(ResidentDescriptorView::NativeRecord(descriptor))
            }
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
        let descriptor = unsafe { &*record.cast::<ResidentFunDescriptor>().as_ptr() };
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
            kind: descriptor.kind,
        })
    }

    fn scan_binary_vheap(
        &self,
        roots: &[ExecutionWord],
    ) -> Result<B5BinaryVHeapScan, B5RelocationRejection> {
        let source = LiveB5Source::open(self)?;
        scan_reachable_binary_leases(&source, roots)
    }

    fn project_hamt_descriptor(
        &self,
        reference: DescriptorReference,
    ) -> Result<&HamtDescriptor, B5ProjectionRejection> {
        self.project_hamt_descriptor_in_source(reference, None)
    }

    fn project_hamt_descriptor_in_source(
        &self,
        reference: DescriptorReference,
        source: Option<&LiveB5Source<'_>>,
    ) -> Result<&HamtDescriptor, B5ProjectionRejection> {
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
        if observed_kind != DescriptorRecordKind::HamtMap {
            return Err(B5ProjectionRejection::RecordKindMismatch {
                expected: DescriptorRecordKind::HamtMap,
                observed: observed_kind,
            });
        }
        // SAFETY: the qualified slot kind, exact checked record start,
        // alignment, and complete extent select this detached owner.
        let descriptor = unsafe { &*record.cast::<HamtDescriptor>().as_ptr() };
        descriptor
            .validate_vm(self.publication_marker()?)
            .map_err(DescriptorPayloadRejection::HamtMap)?;
        Ok(descriptor)
    }

    // Semantic readers may reuse only a checked source of this exact immutable
    // owner. Raw pointers cannot enter the typed projection through this seam.
    fn descriptor_locus_for_projection(
        &self,
        one_based_slot: NonZeroU32,
        source: Option<&LiveB5Source<'_>>,
    ) -> Result<(ColdDescriptorSlot, DescriptorRecordKind, NonNull<u8>), B5ProjectionRejection>
    {
        let Some(source) = source else {
            return self.validated_descriptor_locus(one_based_slot);
        };
        let (base, _) = self.live_base_and_layout()?;
        if source.base != base {
            return Err(B5ProjectionRejection::AllocationExtentMismatch);
        }
        let index = usize::try_from(one_based_slot.get() - 1)
            .map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?;
        let (slot, plan, record) =
            source
                .record_pointer(index)
                .map_err(|failure| match failure {
                    B5RelocationRejection::Source(rejection) => rejection,
                    _ => B5ProjectionRejection::AllocationExtentMismatch,
                })?;
        Ok((slot, plan.kind, record))
    }

    fn validated_descriptor_locus(
        &self,
        one_based_slot: NonZeroU32,
    ) -> Result<(ColdDescriptorSlot, DescriptorRecordKind, NonNull<u8>), B5ProjectionRejection>
    {
        let (base, allocation) = self.live_base_and_layout()?;
        let descriptor = read_canonical_descriptor(base, allocation)?;
        let direct = DirectLayout::reconstruct(descriptor)?;
        if direct.through_cold_slots.size() > allocation.size() {
            return Err(B5ProjectionRejection::AllocationExtentMismatch);
        }
        let index = usize::try_from(one_based_slot.get() - 1)
            .map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?;
        if index >= descriptor.cold_len {
            return Err(B5ProjectionRejection::SlotOutOfBounds);
        }

        let mut record_layout = direct.through_cold_slots;
        for current in 0..=index {
            let slot_offset = direct
                .cold_slots_offset
                .checked_add(
                    current
                        .checked_mul(size_of::<ColdDescriptorSlot>())
                        .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
                )
                .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
            validate_record_extent(
                slot_offset,
                Layout::new::<ColdDescriptorSlot>(),
                allocation.size(),
            )?;
            // SAFETY: the validated directory extent contains an initialized,
            // copyable slot, and the pointer derives from the live base.
            let slot = unsafe {
                base.as_ptr()
                    .add(slot_offset)
                    .cast::<ColdDescriptorSlot>()
                    .read()
            };
            #[cfg(test)]
            update_test_lifecycle(|snapshot| snapshot.cold_directory_reads += 1);
            let (kind, observed_offset) = slot.locator.decode()?;
            if kind.layout().align() > allocation.align() {
                return Err(
                    DescriptorControlRejection::UnalignedRecordOffset(observed_offset).into(),
                );
            }
            let (next, expected_offset) = record_layout
                .extend(kind.layout())
                .map_err(|_| B5ProjectionRejection::AllocationExtentMismatch)?;
            if expected_offset != observed_offset {
                return Err(DescriptorControlRejection::WrongRecordOffset {
                    expected: expected_offset,
                    observed: observed_offset,
                }
                .into());
            }
            validate_record_extent(observed_offset, kind.layout(), allocation.size())?;
            if current == index {
                // SAFETY: the checked offset is in-bounds and aligned. The
                // derived pointer retains the live allocation's provenance.
                let record = unsafe { NonNull::new_unchecked(base.as_ptr().add(observed_offset)) };
                return Ok((slot, kind, record));
            }
            record_layout = next;
        }
        unreachable!("the validated nonempty slot prefix returns its target")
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
        let Some(handle) = self.handle else {
            return;
        };
        let retirement = B5RetirementPlan::prevalidate(handle)
            .expect("a published B5 retains its validated retirement geometry");
        self.handle = None;
        let _incident = B5RetirementGuard::new(handle, retirement).finish();
        #[cfg(not(test))]
        let _ = reason;
        #[cfg(test)]
        update_test_lifecycle(|snapshot| match reason {
            TerminalReason::Close => snapshot.close_terminalizations += 1,
            TerminalReason::Drop => snapshot.drop_terminalizations += 1,
            TerminalReason::Exhaustion => snapshot.exhaustion_terminalizations += 1,
        });
    }

    fn live_header(&self) -> Result<&B5Header, B5ProjectionRejection> {
        let handle = self.handle.ok_or(B5ProjectionRejection::Closed)?;
        // SAFETY: a live handle names the initialized leading header.
        Ok(unsafe { &*handle.0.as_ptr() })
    }

    fn live_base_and_layout(&self) -> Result<(NonNull<u8>, Layout), B5ProjectionRejection> {
        let header = self.live_header()?;
        let layout = header.layout_format.decode()?;
        let base = self
            .handle
            .ok_or(B5ProjectionRejection::Closed)?
            .0
            .cast::<u8>();
        Ok((base, layout))
    }

    fn owner_identity(
        &self,
    ) -> Result<(RegionOwnerGeneration, TermScopeEpoch), B5ProjectionRejection> {
        let handle = self.handle.ok_or(B5ProjectionRejection::Closed)?;
        // SAFETY: a live handle names the complete immutable leading header.
        let header = unsafe { &*handle.0.as_ptr() };
        Ok((header.marker.generation(), header.marker.epoch()))
    }

    fn publication_marker(&self) -> Result<&PublicationTargetMarker, B5ProjectionRejection> {
        let handle = self.handle.ok_or(B5ProjectionRejection::Closed)?;
        // SAFETY: a live handle names the complete immutable leading header.
        Ok(unsafe { &(*handle.0.as_ptr()).marker })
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
        let observed = source.start(space, index)?;
        if observed != expected {
            return Err(B5RelocationRejection::DirectShapeMismatch { location });
        }
        let words_offset = match space {
            DirectSpace::Young => source.direct.young_words_offset,
            DirectSpace::Old => source.direct.old_words_offset,
        };
        let byte_offset = words_offset
            .checked_add(
                index
                    .checked_mul(size_of::<ObjectStorageWord>())
                    .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
            )
            .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
        // SAFETY: the exact live object start lies inside the source direct
        // section, and this test word is derived from the live owner anchor.
        let pointer = unsafe {
            NonNull::new_unchecked(
                source
                    .base
                    .as_ptr()
                    .add(byte_offset)
                    .cast::<ObjectStorageWord>(),
            )
        };
        ExecutionWord::direct(pointer, kind)
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })
    }

    #[cfg(test)]
    fn direct_address_word_for_test(
        &self,
        space: DirectSpace,
        index: usize,
        kind: DirectKind,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let source = LiveB5Source::open(self)?;
        let (capacity, words_offset) = match space {
            DirectSpace::Young => (
                source.descriptor.young_capacity,
                source.direct.young_words_offset,
            ),
            DirectSpace::Old => (
                source.descriptor.old_capacity,
                source.direct.old_words_offset,
            ),
        };
        if index >= capacity {
            return Err(B5ProjectionRejection::IndexOutOfBounds.into());
        }
        let byte_offset = words_offset
            .checked_add(
                index
                    .checked_mul(size_of::<ObjectStorageWord>())
                    .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
            )
            .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
        // SAFETY: this test-only malformed reference still derives from a
        // checked in-allocation word address. Relocation must reject it when
        // the address is not an exact start of the encoded shape.
        let pointer = unsafe {
            NonNull::new_unchecked(
                source
                    .base
                    .as_ptr()
                    .add(byte_offset)
                    .cast::<ObjectStorageWord>(),
            )
        };
        ExecutionWord::direct(pointer, kind).map_err(|error| {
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
        let source = LiveB5Source::open(self)?;
        let observed = source.start(space, index)?;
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
        let words_offset = match space {
            DirectSpace::Young => source.direct.young_words_offset,
            DirectSpace::Old => source.direct.old_words_offset,
        };
        let byte_offset = words_offset
            .checked_add(
                index
                    .checked_mul(size_of::<ObjectStorageWord>())
                    .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
            )
            .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
        // SAFETY: exclusive owner access, checked direct geometry, and the
        // term-bearing start shape select one initialized execution slot.
        unsafe {
            source
                .base
                .as_ptr()
                .add(byte_offset)
                .cast::<ObjectStorageWord>()
                .write(ObjectStorageWord::execution(word));
        }
        Ok(())
    }

    #[cfg(test)]
    fn overwrite_descriptor_child_for_test(
        &mut self,
        one_based_slot: NonZeroU32,
        index: usize,
        word: ExecutionWord,
    ) -> Result<(), B5ProjectionRejection> {
        let (_, kind, record) = self.validated_descriptor_locus(one_based_slot)?;
        let children: &mut [ExecutionWord] = match kind {
            DescriptorRecordKind::ResidentBigInt
            | DescriptorRecordKind::ResidentFloat
            | DescriptorRecordKind::ResidentRef
            | DescriptorRecordKind::ResidentMagicRef
            | DescriptorRecordKind::ResidentPort
            | DescriptorRecordKind::ResidentResource
            | DescriptorRecordKind::ResidentPid
            | DescriptorRecordKind::HamtMap
            | DescriptorRecordKind::ResidentBinaryLease => {
                return Err(B5ProjectionRejection::IndexOutOfBounds);
            }
            DescriptorRecordKind::ResidentFlatMap => {
                // SAFETY: the validated locus selects this concrete record and
                // exclusive owner access permits mutating its child owner.
                unsafe {
                    &mut (*record.cast::<ResidentFlatMapDescriptor>().as_ptr())
                        .children
                        .slots
                }
            }
            DescriptorRecordKind::ResidentMapOrigin => {
                // SAFETY: the validated locus selects this private record and
                // exclusive owner access permits mutating its shallow child.
                unsafe { &mut (*record.cast::<ResidentMapOriginDescriptor>().as_ptr()).children }
            }
            DescriptorRecordKind::ResidentFun => {
                // SAFETY: the validated locus selects this concrete record and
                // exclusive owner access permits mutating its child owner.
                unsafe {
                    &mut (*record.cast::<ResidentFunDescriptor>().as_ptr())
                        .children
                        .slots
                }
            }
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: same validated, exclusive concrete-record premise.
                unsafe {
                    &mut (*record.cast::<ResidentNativeRecordDescriptor>().as_ptr())
                        .children
                        .slots
                }
            }
            DescriptorRecordKind::ResidentMatchContext => {
                if index != 0 {
                    return Err(B5ProjectionRejection::IndexOutOfBounds);
                }
                // SAFETY: the validated locus selects this concrete record and
                // exclusive owner access permits replacing its typed source.
                unsafe {
                    (*record.cast::<ResidentMatchContextDescriptor>().as_ptr()).source = word;
                }
                return Ok(());
            }
        };
        let child = children
            .get_mut(index)
            .ok_or(B5ProjectionRejection::IndexOutOfBounds)?;
        *child = word;
        Ok(())
    }

    #[cfg(test)]
    fn overwrite_direct_tail_for_test(
        &mut self,
        space: DirectSpace,
        index: usize,
        word: ObjectStorageWord,
    ) -> Result<(), B5RelocationRejection> {
        let source = LiveB5Source::open(self)?;
        let (len, capacity, words_offset) = match space {
            DirectSpace::Young => (
                source.descriptor.young_len,
                source.descriptor.young_capacity,
                source.direct.young_words_offset,
            ),
            DirectSpace::Old => (
                source.descriptor.old_len,
                source.descriptor.old_capacity,
                source.direct.old_words_offset,
            ),
        };
        if index < len || index >= capacity {
            return Err(B5ProjectionRejection::IndexOutOfBounds.into());
        }
        let byte_offset = words_offset
            .checked_add(
                index
                    .checked_mul(size_of::<ObjectStorageWord>())
                    .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
            )
            .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
        // SAFETY: this test-only corruption targets one initialized reserved
        // tail word under exclusive owner access. The packed start remains
        // vacant so stopped relocation must reject the noncanonical pair.
        unsafe {
            source
                .base
                .as_ptr()
                .add(byte_offset)
                .cast::<ObjectStorageWord>()
                .write(word);
        }
        Ok(())
    }

    #[cfg(test)]
    fn corrupt_flat_map_payload_for_test(
        &mut self,
        one_based_slot: NonZeroU32,
    ) -> Result<(), B5ProjectionRejection> {
        let (_, kind, record) = self.validated_descriptor_locus(one_based_slot)?;
        if kind != DescriptorRecordKind::ResidentFlatMap {
            return Err(B5ProjectionRejection::RecordKindMismatch {
                expected: DescriptorRecordKind::ResidentFlatMap,
                observed: kind,
            });
        }
        // SAFETY: exclusive owner access and the validated concrete locus
        // permit this test-only payload fault. Trusted directory control and
        // allocation geometry remain untouched.
        unsafe {
            (*record.cast::<ResidentFlatMapDescriptor>().as_ptr()).pair_count = usize::MAX;
        }
        Ok(())
    }

    #[cfg(test)]
    fn corrupt_descriptor_locator_for_test(
        &mut self,
        index: usize,
    ) -> Result<PackedDescriptorRecordLocator, B5RelocationRejection> {
        let (base, slot_offset, original_locator) = {
            let source = LiveB5Source::open(self)?;
            if index >= source.descriptor.cold_len {
                return Err(B5ProjectionRejection::SlotOutOfBounds.into());
            }
            let slot = source.slot(index)?;
            source.record_pointer(index)?;
            let slot_offset = source
                .direct
                .cold_slots_offset
                .checked_add(
                    index
                        .checked_mul(size_of::<ColdDescriptorSlot>())
                        .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
                )
                .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
            validate_record_extent(
                slot_offset,
                Layout::new::<ColdDescriptorSlot>(),
                source.allocation.size(),
            )?;
            (source.base, slot_offset, slot.locator)
        };

        // SAFETY: the exclusive owner borrow remains live, and the slot
        // address and complete extent were checked against its allocation.
        unsafe {
            let slot = base.as_ptr().add(slot_offset).cast::<ColdDescriptorSlot>();
            (*slot).locator = PackedDescriptorRecordLocator(
                NonZeroU64::new(1).expect("a malformed test locator stays nonzero"),
            );
        }
        Ok(original_locator)
    }

    #[cfg(test)]
    fn restore_descriptor_locator_for_test(
        &mut self,
        index: usize,
        locator: PackedDescriptorRecordLocator,
    ) -> Result<(), B5RelocationRejection> {
        let (base, allocation) = self.live_base_and_layout()?;
        let descriptor = read_canonical_descriptor(base, allocation)?;
        if index >= descriptor.cold_len {
            return Err(B5ProjectionRejection::SlotOutOfBounds.into());
        }
        let direct = DirectLayout::reconstruct(descriptor)?;
        let slot_offset = direct
            .cold_slots_offset
            .checked_add(
                index
                    .checked_mul(size_of::<ColdDescriptorSlot>())
                    .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
            )
            .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
        validate_record_extent(
            slot_offset,
            Layout::new::<ColdDescriptorSlot>(),
            allocation.size(),
        )?;
        // SAFETY: exclusive owner access and the checked cold-slot extent
        // select this initialized directory entry.
        unsafe {
            (*base.as_ptr().add(slot_offset).cast::<ColdDescriptorSlot>()).locator = locator;
        }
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
        | B5BuildRejection::ForeignPersistentMapStore { .. }
        | B5BuildRejection::PersistentMapStore { .. }
        | B5BuildRejection::ForeignInternalMagicRef { .. }
        | B5BuildRejection::HamtDescriptorSlotOutOfBounds { .. }
        | B5BuildRejection::HamtDescriptorSlotsNotStrictlyIncreasing { .. }
        | B5BuildRejection::MissingHamtDescriptor { .. }
        | B5BuildRejection::MissingDescriptorInput
        | B5BuildRejection::UnsupportedRecordAlignment { .. }
        | B5BuildRejection::InvalidAllocationLayout
        | B5BuildRejection::DescriptorControl(_)
        | B5BuildRejection::LayoutControl(_) => RegionSetOwnerBuildRejection::EmptyLayoutInvariant,
        #[cfg(test)]
        B5BuildRejection::Injected(_) => RegionSetOwnerBuildRejection::EmptyLayoutInvariant,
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
    imports: Option<(&[FragmentHeapCopySource], &[FragmentCopyPlan])>,
) -> Result<(B5Draft, DirectLayout), B5RelocationRejection> {
    faults.check(RelocationFaultPoint::BeforeAllocation)?;
    let layout_format = LayoutFormatWord::encode(plan.allocation)?;
    let marker = match lease {
        Some(lease) => source.marker().next_for_stopped_relocation(lease),
        #[cfg(test)]
        None => source.marker().next_for_stopped_relocation_for_test(),
        #[cfg(not(test))]
        None => unreachable!("production stopped replacement retains one scheduler lease"),
    }
    .map_err(B5BuildRejection::TermDomain)?;
    #[cfg(test)]
    update_test_lifecycle(|snapshot| snapshot.allocation_attempts += 1);
    // SAFETY: checked planning includes the nonzero leading header and fixes
    // the supported eight-byte alignment. Null is a typed failure.
    let raw = unsafe { alloc(plan.allocation) };
    let base = NonNull::new(raw).ok_or(B5BuildRejection::AllocationFailure)?;
    #[cfg(test)]
    update_test_lifecycle(|snapshot| snapshot.allocations += 1);
    let mut draft = B5Draft::new(base, plan);
    let destination = DirectLayout::reconstruct(descriptor.unwrap_or_default())?;
    let mut literal_origins =
        source.prepare_literal_origin_relocation(draft.base(), &destination, collection)?;
    if let Some((fragments, plans)) = imports {
        let lease =
            lease.expect("Fragment literal registration retains its qualified destination lease");
        LiveB5Source::append_prepared_literal_origins(
            &mut literal_origins,
            lease,
            fragments,
            plans,
            draft.base(),
            &destination,
        )
        .map_err(|rejection| match rejection {
            FragmentHeapCopyRejection::Allocation => B5BuildRejection::AllocationFailure,
            _ => B5BuildRejection::InvalidAllocationLayout,
        })?;
    }
    // SAFETY: the checked allocation begins with one aligned header and that
    // complete extent is still uninitialized.
    unsafe {
        draft.base().as_ptr().cast::<B5Header>().write(B5Header {
            marker,
            layout_format,
            literal_origins,
        });
    }
    draft.header_initialized = true;
    faults.check(RelocationFaultPoint::AfterHeader)?;

    if let Some(descriptor) = descriptor {
        let descriptor_offset = draft
            .plan
            .descriptor_offset
            .expect("an inhabited stopped replacement owns one descriptor");
        // SAFETY: the checked plan reserves this aligned descriptor and no
        // prior write touched it.
        unsafe {
            draft
                .base()
                .as_ptr()
                .add(descriptor_offset)
                .cast::<CanonicalDescriptor>()
                .write(descriptor);
        }
        draft.descriptor_initialized = true;
        faults.check(RelocationFaultPoint::AfterDescriptor)?;
    }
    Ok((draft, destination))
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
    generation: BinaryLeaseGeneration,
    age: HeapObjectAge,
}

enum ImplicitOldColdRoot {
    Word(ExecutionWord),
    BinaryLease(ValidatedBinaryLease),
    MapOrigin([ExecutionWord; 2]),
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
    Float(&'owner ResidentFloatDescriptor),
    Ref(&'owner ResidentRefDescriptor),
    MagicRef(&'owner ResidentMagicRefDescriptor),
    Port(&'owner ResidentPortDescriptor),
    Resource(&'owner ResidentResourceDescriptor),
    Pid(&'owner ResidentPidDescriptor),
    FlatMap(&'owner ResidentFlatMapDescriptor),
    BinaryLease(&'owner ResidentBinaryLeaseDescriptor),
    MatchContext(&'owner ResidentMatchContextDescriptor),
    NativeRecord(&'owner ResidentNativeRecordDescriptor),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LiveResidentSemanticObject {
    Direct { space: DirectSpace, start: usize },
    Descriptor(DescriptorReference),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LiveSemanticObject {
    Resident(LiveResidentSemanticObject),
    Store {
        descriptor: DescriptorReference,
        object: PreparedSemanticObject,
    },
}

#[derive(Clone, Copy)]
struct RootedHybridParentProjection {
    role: usize,
    word: ExecutionWord,
    reference: DescriptorReference,
}

/// Reuse the same Hybrid parent across internal turns of one semantic call.
/// The Hamt descriptor itself is reprojected from that call's reader on a hit.
struct RootedSemanticParentProjectionCache {
    entry: Option<RootedHybridParentProjection>,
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
/// The loan keeps an immutable source projection and a private parent cache.
/// It never retains semantic root slices or VM wire identity across calls.
pub struct RegionSetSemanticPairLoan<'owner> {
    owner: &'owner RegionSetOwner,
    open_source: Option<LiveB5Source<'owner>>,
    parent_projection_cache: RootedSemanticParentProjectionCache,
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
        let mut reductions = 0usize;
        loop {
            let remaining = work_budget.saturating_sub(reductions);
            if remaining == 0 {
                return Ok(PreparedMapUpdateCandidateSemanticRootBankStep {
                    progress: PreparedMapUpdateCandidateSemanticProgress::Pending {
                        work_charged: 0,
                    },
                    reductions,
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
                                reductions: reductions.saturating_add(receipt),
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
                    reductions = reductions.saturating_add(receipt);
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
                                    reductions: reductions.saturating_add(receipt),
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
                        reductions = reductions.saturating_add(receipt);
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
                                    reductions: reductions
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
                        reductions = reductions.saturating_add(receipt).saturating_add(1);
                    }
                }
                other => {
                    let receipt = semantic_progress_receipt(&other);
                    return Ok(PreparedMapUpdateCandidateSemanticRootBankStep {
                        progress: other,
                        reductions: reductions.saturating_add(receipt),
                    });
                }
            }
            if reductions >= work_budget {
                return Ok(PreparedMapUpdateCandidateSemanticRootBankStep {
                    progress: PreparedMapUpdateCandidateSemanticProgress::Pending {
                        work_charged: reductions,
                    },
                    reductions,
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
/// The source retains no execution word beyond the lexical owner borrow. It
/// projects typed resident values on demand. Detached HAMTs follow their
/// already-prepared immutable semantic forest. Hybrid HAMTs currently expose
/// only their checked map header; their composite field producer joins later
/// in the selected yielding workspace. Source construction neither discovers
/// maps nor clones Store edges.
struct LiveRegionSemanticSource<'owner> {
    owner: &'owner RegionSetOwner,
    source: LiveRegionSemanticStorage<'owner>,
    root: ExecutionWord,
    // This VM's wire identity, read the first time an identity-bearing value
    // needs it. Class, shape and element reads never do (the identity is a
    // dynamic observation, not part of the heap).
    wire_identity: std::cell::OnceCell<Result<(Atom, u32), ()>>,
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

/// A lexical, borrow-only graph join for the socket message grammar. Unlike
/// the yielding semantic workspace, it never constructs a forest or root set.
struct SocketMessageSource<'source> {
    live: LiveRegionSemanticSource<'source>,
}

struct RootedLiveRegionSemanticSource<'source> {
    source: LiveRegionSemanticSource<'source>,
    roots: PreparedMapUpdateResidentRootSet<'source>,
    root_role: usize,
    identities: &'source HashMap<LiveSemanticObject, usize>,
    hybrid_schedules: &'source [PreparedMapUpdateHybridSchedule],
    hybrid_schedule_indices: &'source HashMap<usize, usize>,
}

enum PreparedLexicalSemanticSource<'source> {
    Resident(LiveRegionSemanticSource<'source>),
    RootedResident(RootedLiveRegionSemanticSource<'source>),
    Activated(&'source ActivatedModuleLiteralTermRef<'source>),
    Candidate(
        &'source crate::execution_word::persistent_map_store::PreparedSemanticSource<'source>,
    ),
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

enum PreparedLexicalHashStep<T> {
    Pending {
        field: usize,
        next_offset: u64,
        state: (u64, u64),
    },
    Done(T),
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
    destination: &DirectLayout,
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
                    B5FamilyAdmission::DirectTuple => None,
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
                write_relocated_direct_word(draft, space, index, stored, faults)?;
                for field_index in index + 1..end {
                    if source.start(space, field_index)? != DirectStartShape::Interior {
                        return Err(B5RelocationRejection::InvalidDirectStart {
                            space,
                            index: field_index,
                            observed: source.start(space, field_index)?,
                        });
                    }
                    if binary_window.is_some() {
                        // Binary metadata and inline payload are typed raw
                        // fields. The lease edge was validated above and the
                        // stable slot bijection preserves its identity.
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
                            draft.base(),
                            destination,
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
                        draft.base(),
                        destination,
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
    destination: &DirectLayout,
    direct: &DirectCollectionPlan,
    collection: &B5CollectionPlan,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    let space = direct.source_space;
    let mut source_index = direct.source_start;
    let mut destination_index = direct.destination_offset;
    while source_index < direct.source_end {
        let end = direct_object_end(source, space, source_index)?;
        let mapped = direct.destination_by_source_start[source_index - direct.source_start];
        if mapped == COLLECTION_UNMAPPED {
            source_index = end;
            continue;
        }
        if mapped != destination_index {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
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
                        draft.base(),
                        destination,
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
                    B5FamilyAdmission::DirectTuple => None,
                    B5FamilyAdmission::DirectBinaryWindow => {
                        Some(source.validate_binary_window(space, source_index, header)?)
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
                        collected_binary_window_word(
                            source,
                            space,
                            source_index,
                            field_index,
                            window,
                            collection,
                        )?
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
                            draft.base(),
                            destination,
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
                if binary.and_then(|window| window.lease).is_some() {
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
        source_index = end;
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
        let destination_slot = collection
            .cold
            .destination_by_source_slot
            .get(lease.slot_index)
            .copied()
            .filter(|slot| *slot != COLLECTION_UNMAPPED)
            .ok_or(
                B5RelocationRejection::ReachableDescriptorMissingFromCollection {
                    source_slot: lease.slot_index,
                },
            )?;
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
        let destination_slot = collection.cold.destination_by_source_slot[lease.slot_index];
        let generation = collection
            .cold
            .destination_generations
            .get(destination_slot)
            .ok_or(
                B5RelocationRejection::ReachableDescriptorMissingFromCollection {
                    source_slot: lease.slot_index,
                },
            )?;
        return Ok(ObjectStorageWord::from_raw(generation.get()));
    }
    source.word(space, field_index)
}

fn initialize_collected_direct_tails_and_starts(
    draft: &mut B5Draft,
    _destination: &DirectLayout,
    descriptor: CanonicalDescriptor,
    collection: &B5CollectionPlan,
    faults: &RelocationFaultSelector,
) -> Result<(), B5RelocationRejection> {
    for space in [DirectSpace::Young, DirectSpace::Old] {
        let (live_len, capacity, offset, bytes) = match space {
            DirectSpace::Young => (
                descriptor.young_len,
                descriptor.young_capacity,
                draft.plan.young_starts_offset,
                draft.plan.young_start_bytes,
            ),
            DirectSpace::Old => (
                descriptor.old_len,
                descriptor.old_capacity,
                draft.plan.old_starts_offset,
                draft.plan.old_start_bytes,
            ),
        };
        for index in live_len..capacity {
            write_relocated_direct_word(
                draft,
                space,
                index,
                ObjectStorageWord::uninitialized(),
                faults,
            )?;
        }
        let Some(offset) = offset else {
            if capacity == 0 {
                continue;
            }
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        };
        for byte_index in 0..bytes {
            let packed = pack_start_byte(byte_index, |index| {
                Ok::<_, B5RelocationRejection>(
                    (index < capacity).then(|| collection.destination_start(space, index)),
                )
            })?;
            write_relocated_start_byte(draft, space, offset, byte_index, packed)?;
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
    let offset = match space {
        DirectSpace::Young => draft.plan.young_words_offset,
        DirectSpace::Old => draft.plan.old_words_offset,
    }
    .expect("an inhabited relocation has both direct sections");
    let initialized = match space {
        DirectSpace::Young => draft.young_words_initialized,
        DirectSpace::Old => draft.old_words_initialized,
    };
    if index != initialized {
        return Err(B5BuildRejection::InvalidAllocationLayout.into());
    }
    // SAFETY: the checked destination capacity reserves this exact word and
    // the prefix ledger proves one-time sequential initialization.
    unsafe {
        draft
            .base()
            .as_ptr()
            .add(offset)
            .cast::<ObjectStorageWord>()
            .add(index)
            .write(word);
    }
    match space {
        DirectSpace::Young => draft.young_words_initialized += 1,
        DirectSpace::Old => draft.old_words_initialized += 1,
    }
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
    let (offset, bytes, live_len) = match space {
        DirectSpace::Young => (
            draft.plan.young_starts_offset,
            draft.plan.young_start_bytes,
            source.descriptor.young_len,
        ),
        DirectSpace::Old => (
            draft.plan.old_starts_offset,
            draft.plan.old_start_bytes,
            source.descriptor.old_len,
        ),
    };
    let offset = offset.expect("an inhabited relocation has both start sections");
    for byte_index in 0..bytes {
        let packed = pack_start_byte(byte_index, |index| {
            let shape = if index < live_len {
                source.start_metadata(space, index)?
            } else {
                DirectStartMetadata::heap(DirectStartShape::Vacant)
            };
            Ok::<_, B5RelocationRejection>((index < capacity).then_some(shape))
        })?;
        write_relocated_start_byte(draft, space, offset, byte_index, packed)?;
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
    offset: usize,
    byte_index: usize,
    packed: u8,
) -> Result<(), B5RelocationRejection> {
    let initialized = match space {
        DirectSpace::Young => draft.young_start_bytes_initialized,
        DirectSpace::Old => draft.old_start_bytes_initialized,
    };
    if initialized != byte_index {
        return Err(B5BuildRejection::InvalidAllocationLayout.into());
    }
    // SAFETY: the checked packed-start section reserves this exact byte and
    // the initialized prefix advances sequentially once.
    unsafe { draft.base().as_ptr().add(offset + byte_index).write(packed) };
    match space {
        DirectSpace::Young => draft.young_start_bytes_initialized += 1,
        DirectSpace::Old => draft.old_start_bytes_initialized += 1,
    }
    Ok(())
}

fn rewrite_stopped_roots(
    roots: &[ExecutionWord],
    source: &LiveB5Source<'_>,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<Box<[ExecutionWord]>, B5RelocationRejection> {
    rewrite_roots(
        roots,
        source,
        destination_base,
        destination,
        None,
        faults,
        work,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "root rewriting keeps every relocation authority explicit"
)]
fn rewrite_roots(
    roots: &[ExecutionWord],
    source: &LiveB5Source<'_>,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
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
    for (index, word) in roots.iter().copied().enumerate() {
        let location = RelocationWordLocation::Root(index);
        rewritten.push(match collection {
            None => source.rewrite_execution_word(
                word,
                location,
                destination_base,
                destination,
                work,
            )?,
            Some(collection) => source.rewrite_collected_execution_word(
                word,
                location,
                destination_base,
                destination,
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
    finish_exact_box(rewritten, roots.len())
        .map_err(|_| B5RelocationRejection::RootAllocationFailure)
}

fn initialize_relocated_descriptors(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    destination: &DirectLayout,
    collection: Option<&B5CollectionPlan>,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    let mut origin_rewrite_memo = OtpHamtTopologyRewriteMemo::default();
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
        let destination_age = collection.map_or(source_slot.age, |collection| {
            collection.relocated_age(source_index, source_slot.age)
        });
        let destination_placement = collection.map_or(source_slot.placement, |collection| {
            source_slot.placement.after_collection(collection.mode)
        });
        if source_plan.kind == DescriptorRecordKind::HamtMap {
            // SAFETY: the validated source plan selects this complete detached
            // store edge for the duration of the source borrow.
            let source_descriptor = unsafe { &*source_record.cast::<HamtDescriptor>().as_ptr() };
            source_descriptor
                .validate_vm(source.marker())
                .map_err(DescriptorPayloadRejection::HamtMap)?;
            let origins = match collection {
                None => Arc::clone(&source_descriptor.origins),
                Some(collection) => Arc::new(rewrite_resident_map_origin_overlay(
                    source,
                    source_descriptor,
                    collection,
                    &mut origin_rewrite_memo,
                )?),
            };
            let record = HamtDescriptor::relocated(
                Arc::clone(&source_descriptor.store),
                source_descriptor.semantic.retain_for_relocation(),
                origins,
                collection.map_or(source_descriptor.generation, |collection| {
                    collection.relocated_binary_generation(source_index, source_slot.age)
                }),
            );
            faults.check(RelocationFaultPoint::AfterDescriptorPayloadClone(
                destination_index + 1,
            ))?;

            let destination_plan = draft.plan.records[destination_index];
            // the replacement plan reserves this exact detached record
            // and the initialized prefix excludes it so far.
            write_hamt_descriptor_record(draft.base(), draft.layout, destination_plan, record)
                .expect("the private draft reserves the checked HAMT extent");
            draft.descriptor_records_initialized += 1;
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
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentBigIntDescriptor>().as_ptr() };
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
            DescriptorRecordKind::ResidentFloat => {
                // SAFETY: same validated concrete-record premise.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentFloatDescriptor>().as_ptr() };
                source_descriptor
                    .validate()
                    .map_err(DescriptorPayloadRejection::Float)?;
                ResidentDescriptorInput::Float(*source_descriptor)
            }
            DescriptorRecordKind::ResidentRef => {
                // SAFETY: same validated concrete-record premise. Cloning the
                // exact identity retains its VM or external-incarnation lease.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentRefDescriptor>().as_ptr() };
                ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                    identity: source_descriptor.identity.clone(),
                })
            }
            DescriptorRecordKind::ResidentMagicRef => {
                // SAFETY: same validated concrete-record premise. Cloning
                // retains the exact Ref provenance and opaque payload shell,
                // including its optional save hook, without invoking it.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentMagicRefDescriptor>().as_ptr() };
                source_descriptor
                    .validate_marker(source.marker())
                    .map_err(DescriptorPayloadRejection::MagicRef)?;
                ResidentDescriptorInput::MagicRef(ContainedMagicRefDescriptor::new(
                    source_descriptor.identity.clone(),
                    source_descriptor.payload.clone(),
                ))
            }
            DescriptorRecordKind::ResidentFun => {
                // SAFETY: same validated concrete-record premise. The copied
                // record remains value-only; its ordered children are the only
                // rewritten execution edges.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentFunDescriptor>().as_ptr() };
                source_descriptor.validate_marker(source.marker())?;
                let children = rewrite_descriptor_children(
                    &source_descriptor.children.slots,
                    one_based_slot,
                    source,
                    draft.base(),
                    destination,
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
                    kind: source_descriptor.kind,
                })
            }
            DescriptorRecordKind::ResidentPort => {
                // SAFETY: same validated concrete-record premise.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentPortDescriptor>().as_ptr() };
                ResidentDescriptorInput::Port(ResidentPortDescriptor {
                    identity: source_descriptor.identity.clone(),
                })
            }
            DescriptorRecordKind::ResidentResource => {
                // SAFETY: same validated concrete-record premise. Cloning the
                // exact ResourceRef retains the same Arc allocation identity
                // and explicit-close state without invoking close.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentResourceDescriptor>().as_ptr() };
                ResidentDescriptorInput::Resource(ContainedResourceDescriptor::new(
                    source_descriptor.resource.clone(),
                ))
            }
            DescriptorRecordKind::ResidentPid => {
                // SAFETY: same validated concrete-record premise.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentPidDescriptor>().as_ptr() };
                ResidentDescriptorInput::Pid(ResidentPidDescriptor {
                    identity: source_descriptor.identity.clone(),
                })
            }
            DescriptorRecordKind::ResidentFlatMap => {
                // SAFETY: the validated source plan selects this complete
                // concrete record for the duration of the source borrow.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
                source_descriptor.validate()?;
                let children = rewrite_descriptor_children(
                    &source_descriptor.children.slots,
                    one_based_slot,
                    source,
                    draft.base(),
                    destination,
                    collection,
                    faults,
                    work,
                )?;
                ResidentDescriptorInput::FlatMap(ResidentFlatMapDescriptor {
                    children: ResidentChildren::new(children),
                    pair_count: source_descriptor.pair_count,
                    order: source_descriptor.order,
                })
            }
            DescriptorRecordKind::HamtMap => {
                unreachable!("the detached HAMT record takes the separate typed path")
            }
            DescriptorRecordKind::ResidentMapOrigin => {
                // SAFETY: the validated source plan selects this private
                // process-local origin record for the source borrow.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentMapOriginDescriptor>().as_ptr() };
                let mut children = source_descriptor.children;
                for (index, word) in children.iter_mut().enumerate() {
                    let location = RelocationWordLocation::DescriptorChild {
                        one_based_slot,
                        index,
                    };
                    *word = match collection {
                        Some(collection) => source.rewrite_collected_execution_word(
                            *word,
                            location,
                            draft.base(),
                            destination,
                            collection,
                            work,
                        )?,
                        None => source.rewrite_execution_word(
                            *word,
                            location,
                            draft.base(),
                            destination,
                            work,
                        )?,
                    };
                    work.interior_words_rewritten = work
                        .interior_words_rewritten
                        .checked_add(1)
                        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                    faults.check(RelocationFaultPoint::AfterDescriptorChildRewrite {
                        one_based_slot: one_based_slot.get() as usize,
                        completed: index + 1,
                    })?;
                }
                ResidentDescriptorInput::MapOrigin(ResidentMapOriginDescriptor::new(children))
            }
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: the validated source plan selects this complete
                // concrete lease for the source borrow.
                let source_descriptor = unsafe {
                    &*source_record
                        .cast::<ResidentBinaryLeaseDescriptor>()
                        .as_ptr()
                };
                source_descriptor.validate_process_ownership()?;
                ResidentDescriptorInput::BinaryLease(ResidentBinaryLeaseDescriptor {
                    owner: source_descriptor.owner.clone_exact(),
                    generation: collection.map_or(source_descriptor.generation, |collection| {
                        collection.relocated_binary_generation(source_index, source_slot.age)
                    }),
                    writable_epoch: source_descriptor.writable_epoch,
                    writable_active: source_descriptor.writable_active,
                    borrowed_immutable: source_descriptor.borrowed_immutable
                        && !collection.is_some_and(|plan| plan.releases_cold(source_index)),
                })
            }
            DescriptorRecordKind::ResidentMatchContext => {
                // SAFETY: the validated source plan selects this complete
                // concrete match cursor for the source borrow.
                let source_descriptor = unsafe {
                    &*source_record
                        .cast::<ResidentMatchContextDescriptor>()
                        .as_ptr()
                };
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
                    Some(collection) => source.rewrite_collected_execution_word(
                        source_descriptor.source,
                        location,
                        draft.base(),
                        destination,
                        collection,
                        work,
                    )?,
                    None => source.rewrite_execution_word(
                        source_descriptor.source,
                        location,
                        draft.base(),
                        destination,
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
                let source_descriptor = unsafe {
                    &*source_record
                        .cast::<ResidentNativeRecordDescriptor>()
                        .as_ptr()
                };
                source_descriptor.validate()?;
                let mut field_names = Vec::new();
                field_names
                    .try_reserve_exact(source_descriptor.field_names.len())
                    .map_err(|_| B5RelocationRejection::DescriptorAllocationFailure {
                        one_based_slot,
                    })?;
                if !has_exact_capacity(&field_names, source_descriptor.field_names.len()) {
                    return Err(B5RelocationRejection::DescriptorAllocationFailure {
                        one_based_slot,
                    });
                }
                field_names.extend(source_descriptor.field_names.iter().cloned());
                let children = rewrite_descriptor_children(
                    &source_descriptor.children.slots,
                    one_based_slot,
                    source,
                    draft.base(),
                    destination,
                    collection,
                    faults,
                    work,
                )?;
                ResidentDescriptorInput::NativeRecord(ResidentNativeRecordDescriptor {
                    module: source_descriptor.module.clone(),
                    name: source_descriptor.name.clone(),
                    field_names: finish_exact_box(field_names, source_descriptor.field_names.len())
                        .map_err(|_| B5RelocationRejection::DescriptorAllocationFailure {
                            one_based_slot,
                        })?,
                    children: ResidentChildren::new(children),
                    is_exported: source_descriptor.is_exported,
                })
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
    Ok(())
}

fn rewrite_resident_map_origin_overlay(
    source: &LiveB5Source<'_>,
    enclosing: &HamtDescriptor,
    collection: &B5CollectionPlan,
    memo: &mut OtpHamtTopologyRewriteMemo<ResidentMapOriginToken, ResidentMapOriginToken>,
) -> Result<ResidentMapOriginOverlay, B5RelocationRejection> {
    let map = enclosing
        .origins
        .map
        .rewrite_shared_topology(memo, &mut |key, value| {
            Ok((
                rewrite_resident_map_origin_token(
                    source,
                    enclosing,
                    key,
                    ResidentMapOriginRole::Key,
                    collection,
                )?,
                rewrite_resident_map_origin_token(
                    source,
                    enclosing,
                    value,
                    ResidentMapOriginRole::Value,
                    collection,
                )?,
            ))
        })
        .map_err(map_origin_topology_rewrite_error)?;
    Ok(ResidentMapOriginOverlay {
        map,
        lineage: enclosing.origins.lineage.as_ref().map(Arc::clone),
    })
}

fn map_origin_topology_rewrite_error(
    rejection: OtpHamtError<B5RelocationRejection>,
) -> B5RelocationRejection {
    match rejection {
        OtpHamtError::Semantic(rejection) => rejection,
        OtpHamtError::Storage(_) => B5RelocationRejection::TraversalAllocationFailure,
        OtpHamtError::SemanticContract(message) | OtpHamtError::Invariant(message) => {
            B5RelocationRejection::PersistentMap(PersistentMapRejection::InvalidHamtInvariant {
                message,
            })
        }
        OtpHamtError::DuplicateKey | OtpHamtError::MissingKey => {
            B5RelocationRejection::PersistentMap(PersistentMapRejection::InvalidHamtInvariant {
                message: "topology rewrite changed resident HAMT membership",
            })
        }
    }
}

fn rewrite_resident_map_origin_token(
    source: &LiveB5Source<'_>,
    enclosing: &HamtDescriptor,
    token: &ResidentMapOriginToken,
    role: ResidentMapOriginRole,
    collection: &B5CollectionPlan,
) -> Result<ResidentMapOriginToken, B5RelocationRejection> {
    let location = RelocationWordLocation::Root(0);
    let qualified = source.qualify_resident_map_origin(enclosing, *token, role, location)?;
    let destination_index = collection
        .cold
        .destination_by_source_slot
        .get(qualified.source_index)
        .copied()
        .filter(|index| *index != COLLECTION_UNMAPPED)
        .ok_or(
            B5RelocationRejection::ReachableDescriptorMissingFromCollection {
                source_slot: qualified.source_index,
            },
        )?;
    let destination_generation = *collection
        .cold
        .destination_generations
        .get(destination_index)
        .ok_or(
            B5RelocationRejection::ReachableDescriptorMissingFromCollection {
                source_slot: qualified.source_index,
            },
        )?;
    let one_based = u32::try_from(
        destination_index
            .checked_add(1)
            .ok_or(B5ProjectionRejection::SlotOutOfBounds)?,
    )
    .map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?;
    let word = ExecutionWord::external(ExternalKind::Boxed, one_based, qualified.offset)
        .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?;
    Ok(ResidentMapOriginToken {
        word,
        generation: destination_generation,
    })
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
    let slot = ColdDescriptorSlot {
        generation,
        age,
        placement,
        locator: PackedDescriptorRecordLocator::new(
            destination_plan.kind,
            destination_plan.offset,
        )?,
    };
    let slots_offset = draft
        .plan
        .cold_slots_offset
        .expect("an inhabited relocation has a cold directory");
    write_initialized_descriptor_slot_at(draft.base(), slots_offset, index, slot);
    draft.descriptor_slots_initialized += 1;
    faults.check(RelocationFaultPoint::AfterDescriptorSlot(index + 1))
}

/// Write a slot whose vacant extent and initialized record are already checked.
fn write_initialized_descriptor_slot_at(
    base: NonNull<u8>,
    slots_offset: usize,
    index: usize,
    slot: ColdDescriptorSlot,
) {
    // SAFETY: the checked replacement directory reserves this dense-prefix
    // slot and no earlier write touched it.
    unsafe {
        base.as_ptr()
            .add(slots_offset)
            .cast::<ColdDescriptorSlot>()
            .add(index)
            .write(slot);
    }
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

fn initialize_fragment_hamt_descriptor(
    draft: &mut B5Draft,
    index: usize,
    imported_ordinal: usize,
    record: HamtDescriptor,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    let record_plan = draft
        .plan
        .records
        .get(index)
        .copied()
        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
    if record_plan.kind != DescriptorRecordKind::HamtMap
        || index != draft.descriptor_records_initialized
    {
        return Err(FragmentHeapCopyRejection::InvalidReference);
    }
    // the complete descriptor layout fixes this slot as HamtMap, the
    // initialized prefix proves one-time construction, and `record` owns the
    // exact validated Store edge.
    write_hamt_descriptor_record(draft.base(), draft.layout, record_plan, record)
        .expect("the private draft reserves the checked HAMT extent");
    draft.descriptor_records_initialized += 1;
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
            } else if draft.descriptor_records_initialized <= zero_based_slot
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
            let one_based_slot = u32::try_from(
                zero_based_slot
                    .checked_add(1)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
            )
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
            let reference = ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
            let words = [
                ObjectStorageWord::header(*kind, 5)
                    .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED),
                ObjectStorageWord::from_raw(*bit_len),
                ObjectStorageWord::from_raw(*bit_start),
                ObjectStorageWord::execution(reference),
                ObjectStorageWord::from_raw(DescriptorSlotGeneration::INITIAL.get()),
            ];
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
            TermBuildNode::Ref { identity } => {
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
    plan: &mut PreparedTermBuild,
    roots: &[ExecutionWord],
    source: &LiveB5Source<'_>,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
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
                &[],
                value,
                source,
                destination_base,
                destination,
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
    plan: &PreparedTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    value: usize,
    source: &LiveB5Source<'_>,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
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
                .rewrite_execution_word(word, location, destination_base, destination, work)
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
                TermBuildNodePlacement::Direct { offset, kind } => {
                    let index = first_direct_index
                        .checked_add(offset)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let pointer = destination_direct_pointer(
                        destination_base,
                        destination,
                        DirectSpace::Young,
                        index,
                    )
                    .map_err(|rejection| {
                        map_term_build_relocation_rejection(B5RelocationRejection::from(rejection))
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
                    let pointer = destination_direct_pointer(
                        destination_base,
                        destination,
                        DirectSpace::Young,
                        index,
                    )
                    .map_err(|rejection| {
                        map_term_build_relocation_rejection(B5RelocationRejection::from(rejection))
                    })?;
                    ExecutionWord::direct(pointer, DirectKind::Boxed)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)
                }
            }
        }
    }
}

fn resolve_immediate_term_build_value(
    plan: &PreparedTermBuild,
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
        PreparedTermBuildValue::Node(_) => Err(RegionSetTermBuildRejection::OwnerStorageInvariant),
    }
}

fn resolve_term_build_atom(
    plan: &PreparedTermBuild,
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
    plan: &PreparedTermBuild,
    roots: &[ExecutionWord],
    value: usize,
    expected: &BinaryViewSourceExpectation,
    bit_start: u64,
    bit_len: u64,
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
                || window.active_writable_epoch.is_some()
                || lease.writable_active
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
    qualify_term_build_binary_view_source(source, plan, roots, value, expected, bit_start, bit_len)
}

fn qualify_term_build_binary_view_source(
    source: &LiveB5Source<'_>,
    plan: &PreparedTermBuild,
    roots: &[ExecutionWord],
    value: usize,
    expected: &BinaryViewSourceExpectation,
    bit_start: u64,
    bit_len: u64,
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
        || window.active_writable_epoch.is_some()
        || bit_start
            .checked_add(bit_len)
            .is_none_or(|end| end > window.bit_len)
    {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    let lease = window
        .lease
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    if lease.root_identity != expected.owner.root_identity() || lease.writable_active {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    Ok((word, window))
}

#[allow(
    clippy::too_many_arguments,
    reason = "one native-record descriptor keeps metadata, children, and relocation evidence explicit"
)]
fn initialize_term_build_native_record(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    destination: &DirectLayout,
    plan: &PreparedTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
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
    if field_names.len() != fields.len() {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let (destination_index, one_based_slot) =
        term_build_descriptor_slot(first_descriptor_index, descriptor_ordinal)?;
    let mut names = Vec::new();
    let mut children = Vec::new();
    names
        .try_reserve_exact(field_names.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    children
        .try_reserve_exact(fields.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_capacity(&names, field_names.len())
        || !has_exact_capacity(&children, fields.len())
    {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    for field_name in field_names.iter().copied() {
        names.push(resolve_term_build_atom(plan, field_name)?);
    }
    for (index, field) in fields.iter().copied().enumerate() {
        children.push(resolve_term_build_value(
            plan,
            existing_roots,
            imported_module_literals,
            field,
            source,
            draft.base(),
            destination,
            first_direct_index,
            first_descriptor_index,
            RelocationWordLocation::DescriptorChild {
                one_based_slot,
                index,
            },
            work,
        )?);
    }
    let names = finish_exact_box(names, field_names.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let children = finish_exact_box(children, fields.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let record = ResidentDescriptorInput::NativeRecord(
        ResidentNativeRecordDescriptor::new(
            resolve_term_build_atom(plan, module)?,
            resolve_term_build_atom(plan, name)?,
            is_exported,
            names,
            children,
        )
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
    plan: &PreparedTermBuild,
    roots: &[ExecutionWord],
    value: usize,
    expected: &BinaryViewSourceExpectation,
    kind: ObjectKind,
    bit_start: u64,
    bit_len: u64,
    work: &mut B5RelocationWork,
) -> Result<[ObjectStorageWord; 6], RegionSetTermBuildRejection> {
    term_build_binary_view_words_with_loan(
        source, plan, roots, value, expected, kind, bit_start, bit_len, work, None,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the exact lexical source and original writer inputs stay explicit"
)]
fn term_build_binary_view_words_with_loan(
    source: &LiveB5Source<'_>,
    plan: &PreparedTermBuild,
    roots: &[ExecutionWord],
    value: usize,
    expected: &BinaryViewSourceExpectation,
    kind: ObjectKind,
    bit_start: u64,
    bit_len: u64,
    work: &mut B5RelocationWork,
    qualified: Option<&QualifiedBinaryMatchSource<'_, '_>>,
) -> Result<[ObjectStorageWord; 6], RegionSetTermBuildRejection> {
    let (_, window) = qualify_term_build_binary_view_source_with_loan(
        source, plan, roots, value, expected, bit_start, bit_len, qualified,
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
    plan: &PreparedTermBuild,
    roots: &[ExecutionWord],
    imported: &[ExecutionWord],
    value: usize,
    expected: Option<&BinaryViewSourceExpectation>,
    source: &LiveB5Source<'_>,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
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
        destination,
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
    plan: &PreparedTermBuild,
    roots: &[ExecutionWord],
    imported: &[ExecutionWord],
    value: usize,
    expected: Option<&BinaryViewSourceExpectation>,
    source: &LiveB5Source<'_>,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
    first_direct_index: usize,
    first_descriptor_index: usize,
    location: RelocationWordLocation,
    work: &mut B5RelocationWork,
    qualified: Option<&QualifiedBinaryMatchSource<'_, '_>>,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    if let Some(expected) = expected {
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
            qualified,
        )?;
        source
            .rewrite_execution_word(word, location, destination_base, destination, work)
            .map_err(map_term_build_relocation_rejection)
    } else {
        resolve_term_build_value(
            plan,
            roots,
            imported,
            value,
            source,
            destination_base,
            destination,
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
    destination: &DirectLayout,
    plan: &PreparedTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    context_source: usize,
    expected: Option<&BinaryViewSourceExpectation>,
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
        draft.base(),
        destination,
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
    if index >= draft.descriptor_records_initialized {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let record = draft
        .plan
        .records
        .get(index)
        .copied()
        .filter(|record| record.kind == DescriptorRecordKind::ResidentNativeRecord)
        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    validate_record_extent(record.offset, record.kind.layout(), draft.layout.size())
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    // SAFETY: the exact draft ledger proves this complete concrete record was
    // initialized before appended build nodes. The immutable borrow remains
    // within the unpublished draft transaction.
    let descriptor = unsafe {
        &*draft
            .base()
            .as_ptr()
            .add(record.offset)
            .cast::<ResidentNativeRecordDescriptor>()
    };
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
    destination: &DirectLayout,
    plan: &PreparedTermBuild,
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
        draft.base(),
        destination,
        first_direct_index,
        first_descriptor_index,
        RelocationWordLocation::DescriptorChild {
            one_based_slot,
            index: 0,
        },
        work,
    )?;
    let source_record = initialized_draft_native_record(draft, source_word)?;
    if source_record.module != resolve_term_build_atom(plan, module)?
        || source_record.name != resolve_term_build_atom(plan, name)?
        || source_record.is_exported != is_exported
        || source_record.children.len() != field_count
        || source_record.field_names.len() != field_count
    {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let mut field_names = Vec::new();
    let mut children = Vec::new();
    field_names
        .try_reserve_exact(field_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    children
        .try_reserve_exact(field_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_capacity(&field_names, field_count) || !has_exact_capacity(&children, field_count)
    {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    field_names.extend(source_record.field_names.iter().cloned());
    children.extend(source_record.children.slots.iter().copied());
    for (field, value) in updates.iter().copied() {
        let child = children
            .get_mut(field)
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        *child = resolve_term_build_value(
            plan,
            existing_roots,
            imported_module_literals,
            value,
            source,
            draft.base(),
            destination,
            first_direct_index,
            first_descriptor_index,
            RelocationWordLocation::DescriptorChild {
                one_based_slot,
                index: field,
            },
            work,
        )?;
    }
    let record = ResidentDescriptorInput::NativeRecord(
        ResidentNativeRecordDescriptor::new(
            resolve_term_build_atom(plan, module)?,
            resolve_term_build_atom(plan, name)?,
            is_exported,
            finish_exact_box(field_names, field_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
            finish_exact_box(children, field_count)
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
    destination: &DirectLayout,
    plan: &PreparedTermBuild,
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
    kind: FunKind,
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
            draft.base(),
            destination,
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
        kind,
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
    destination: &DirectLayout,
    plan: &PreparedTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    pair_count: usize,
    staged_children: &[usize],
    first_direct_index: usize,
    first_descriptor_index: usize,
    descriptor_ordinal: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), RegionSetTermBuildRejection> {
    let child_count = pair_count
        .checked_mul(2)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    if staged_children.len() != child_count {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let (destination_index, one_based_slot) =
        term_build_descriptor_slot(first_descriptor_index, descriptor_ordinal)?;
    let mut children = Vec::new();
    children
        .try_reserve_exact(child_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_capacity(&children, child_count) {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    for (index, child) in staged_children.iter().copied().enumerate() {
        children.push(resolve_term_build_value(
            plan,
            existing_roots,
            imported_module_literals,
            child,
            source,
            draft.base(),
            destination,
            first_direct_index,
            first_descriptor_index,
            RelocationWordLocation::DescriptorChild {
                one_based_slot,
                index,
            },
            work,
        )?);
    }
    let children = finish_exact_box(children, child_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let record = ResidentDescriptorInput::FlatMap(
        ResidentFlatMapDescriptor::new(
            pair_count,
            FlatMapPhysicalOrder::CanonicalAtBuild,
            children,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
    );
    install_initial_term_build_descriptor(draft, destination_index, record, faults)
}

fn initialized_draft_direct_coordinate(
    draft: &B5Draft,
    destination: &DirectLayout,
    reference: DirectReference,
) -> Result<(DirectSpace, usize), RegionSetTermBuildRejection> {
    if reference.kind() != DirectKind::Boxed {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let address = usize::try_from(reference.address())
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    for (space, words_offset, initialized) in [
        (
            DirectSpace::Young,
            destination.young_words_offset,
            draft.young_words_initialized,
        ),
        (
            DirectSpace::Old,
            destination.old_words_offset,
            draft.old_words_initialized,
        ),
    ] {
        let first = draft
            .base()
            .as_ptr()
            .addr()
            .checked_add(words_offset)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let bytes = initialized
            .checked_mul(size_of::<ObjectStorageWord>())
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let end = first
            .checked_add(bytes)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if address < first || address >= end {
            continue;
        }
        let delta = address - first;
        if !delta.is_multiple_of(size_of::<ObjectStorageWord>()) {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        return Ok((space, delta / size_of::<ObjectStorageWord>()));
    }
    Err(RegionSetTermBuildRejection::OwnerStorageInvariant)
}

fn read_initialized_draft_direct_word(
    draft: &B5Draft,
    destination: &DirectLayout,
    space: DirectSpace,
    index: usize,
) -> Result<ObjectStorageWord, RegionSetTermBuildRejection> {
    let initialized = match space {
        DirectSpace::Young => draft.young_words_initialized,
        DirectSpace::Old => draft.old_words_initialized,
    };
    if index >= initialized {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    let pointer = destination_direct_pointer(draft.base(), destination, space, index)
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
    // SAFETY: the exact draft ledger proves this word belongs to the already
    // initialized prefix. The draft remains private and immovable until its
    // one publication terminal.
    Ok(unsafe { pointer.as_ptr().read() })
}

#[allow(
    clippy::too_many_arguments,
    reason = "one shallow tuple update keeps its exact source cohort, destination, and relocation evidence explicit"
)]
fn initialize_term_build_tuple_update(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    destination: &DirectLayout,
    plan: &PreparedTermBuild,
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
        draft.base(),
        destination,
        first_direct_index,
        first_descriptor_index,
        RelocationWordLocation::Direct {
            space: DirectSpace::Young,
            index: destination_index,
        },
        work,
    )?;
    let DecodedExecutionWord::Direct(reference) = tuple_word
        .decode()
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
    else {
        return Err(RegionSetTermBuildRejection::TupleUpdateSource {
            expected: fields.len(),
            observed: None,
        });
    };
    if reference.kind() != DirectKind::Boxed {
        return Err(RegionSetTermBuildRejection::TupleUpdateSource {
            expected: fields.len(),
            observed: None,
        });
    }
    let (source_space, source_index) =
        initialized_draft_direct_coordinate(draft, destination, reference)?;
    let header =
        read_initialized_draft_direct_word(draft, destination, source_space, source_index)?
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
    let source_arity = usize::try_from(header.payload_words())
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
    if source_arity != fields.len() {
        return Err(RegionSetTermBuildRejection::TupleUpdateSource {
            expected: fields.len(),
            observed: Some(source_arity),
        });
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
                draft.base(),
                destination,
                first_direct_index,
                first_descriptor_index,
                RelocationWordLocation::Direct {
                    space: DirectSpace::Young,
                    index: field_index,
                },
                work,
            )?
        } else {
            read_initialized_draft_direct_word(
                draft,
                destination,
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
    destination: &DirectLayout,
    plan: &mut PreparedTermBuild,
    existing_roots: &[ExecutionWord],
    imported_module_literals: &[ExecutionWord],
    first_direct_index: usize,
    first_descriptor_index: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    let node_count = plan.nodes.len();
    let mut binary_payloads = Vec::new();
    binary_payloads
        .try_reserve_exact(node_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_capacity(&binary_payloads, node_count) {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    for node in &mut plan.nodes {
        binary_payloads.push(match node {
            TermBuildNode::Binary { payload, .. } => Some(
                payload
                    .take()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?,
            ),
            TermBuildNode::Cons { .. }
            | TermBuildNode::Tuple { .. }
            | TermBuildNode::TupleUpdate { .. }
            | TermBuildNode::Fun { .. }
            | TermBuildNode::FlatMap { .. }
            | TermBuildNode::NativeRecord { .. }
            | TermBuildNode::NativeRecordUpdate { .. }
            | TermBuildNode::Ref { .. }
            | TermBuildNode::MagicRef { .. }
            | TermBuildNode::Port { .. }
            | TermBuildNode::Resource { .. }
            | TermBuildNode::Pid { .. }
            | TermBuildNode::BigInt { .. }
            | TermBuildNode::Float { .. }
            | TermBuildNode::MatchContext { .. }
            | TermBuildNode::BinaryView { .. } => None,
        });
    }
    let mut resource_descriptors = Vec::new();
    resource_descriptors
        .try_reserve_exact(node_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_capacity(&resource_descriptors, node_count) {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    for node in &mut plan.nodes {
        resource_descriptors.push(match node {
            TermBuildNode::Resource { descriptor } => Some(
                descriptor
                    .take()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?,
            ),
            TermBuildNode::Ref { .. }
            | TermBuildNode::MagicRef { .. }
            | TermBuildNode::Port { .. }
            | TermBuildNode::Pid { .. }
            | TermBuildNode::Fun { .. }
            | TermBuildNode::Cons { .. }
            | TermBuildNode::Tuple { .. }
            | TermBuildNode::TupleUpdate { .. }
            | TermBuildNode::FlatMap { .. }
            | TermBuildNode::NativeRecord { .. }
            | TermBuildNode::NativeRecordUpdate { .. }
            | TermBuildNode::BigInt { .. }
            | TermBuildNode::Float { .. }
            | TermBuildNode::Binary { .. }
            | TermBuildNode::MatchContext { .. }
            | TermBuildNode::BinaryView { .. } => None,
        });
    }
    let mut magic_descriptors = Vec::new();
    magic_descriptors
        .try_reserve_exact(node_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_capacity(&magic_descriptors, node_count) {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    for node in &mut plan.nodes {
        magic_descriptors.push(match node {
            TermBuildNode::MagicRef { descriptor } => Some(
                descriptor
                    .take()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?,
            ),
            TermBuildNode::Ref { .. }
            | TermBuildNode::Port { .. }
            | TermBuildNode::Resource { .. }
            | TermBuildNode::Pid { .. }
            | TermBuildNode::Fun { .. }
            | TermBuildNode::Cons { .. }
            | TermBuildNode::Tuple { .. }
            | TermBuildNode::TupleUpdate { .. }
            | TermBuildNode::FlatMap { .. }
            | TermBuildNode::NativeRecord { .. }
            | TermBuildNode::NativeRecordUpdate { .. }
            | TermBuildNode::BigInt { .. }
            | TermBuildNode::Float { .. }
            | TermBuildNode::Binary { .. }
            | TermBuildNode::MatchContext { .. }
            | TermBuildNode::BinaryView { .. } => None,
        });
    }

    for (node_index, node) in plan.nodes.iter().enumerate() {
        let placement = *plan
            .node_placements
            .get(node_index)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        match node {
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
                let descriptor = magic_descriptors
                    .get_mut(node_index)
                    .and_then(Option::take)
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
                let descriptor = resource_descriptors
                    .get_mut(node_index)
                    .and_then(Option::take)
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                install_initial_term_build_descriptor(
                    draft,
                    destination_index,
                    ResidentDescriptorInput::Resource(descriptor),
                    faults,
                )?;
            }
            TermBuildNode::Pid { identity } => {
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
                kind,
            } => {
                let TermBuildNodePlacement::Cold { ordinal } = placement else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_fun(
                    draft,
                    source,
                    destination,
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
                    *kind,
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
                        draft.base(),
                        destination,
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
                        draft.base(),
                        destination,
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
                let TermBuildNodePlacement::Direct {
                    offset,
                    kind: DirectKind::Boxed,
                } = placement
                else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_tuple_update(
                    draft,
                    source,
                    destination,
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
            TermBuildNode::BigInt { sign, limbs } => {
                let destination_index =
                    cold_descriptor_destination(placement, first_descriptor_index)?;
                let mut copied_limbs = Vec::new();
                copied_limbs
                    .try_reserve_exact(limbs.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                if !has_exact_capacity(&copied_limbs, limbs.len()) {
                    return Err(RegionSetTermBuildRejection::Allocation);
                }
                copied_limbs.extend_from_slice(limbs);
                let record = ResidentDescriptorInput::BigInt(
                    ResidentBigIntDescriptor::new(
                        *sign,
                        finish_exact_box(copied_limbs, limbs.len())
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                    )
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                );
                install_initial_term_build_descriptor(draft, destination_index, record, faults)?;
            }
            TermBuildNode::Float { bits } => {
                let destination_index =
                    cold_descriptor_destination(placement, first_descriptor_index)?;
                let record = ResidentDescriptorInput::Float(
                    ResidentFloatDescriptor::new(f64::from_bits(*bits))
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                );
                install_initial_term_build_descriptor(draft, destination_index, record, faults)?;
            }
            TermBuildNode::FlatMap {
                pair_count,
                children,
            } => {
                let TermBuildNodePlacement::Cold { ordinal } = placement else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_flat_map(
                    draft,
                    source,
                    destination,
                    plan,
                    existing_roots,
                    imported_module_literals,
                    *pair_count,
                    children,
                    first_direct_index,
                    first_descriptor_index,
                    ordinal,
                    faults,
                    work,
                )?;
            }
            TermBuildNode::NativeRecord {
                module,
                name,
                is_exported,
                field_names,
                fields,
            } => {
                let TermBuildNodePlacement::Cold { ordinal } = placement else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                initialize_term_build_native_record(
                    draft,
                    source,
                    destination,
                    plan,
                    existing_roots,
                    imported_module_literals,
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
                    destination,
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
                    destination,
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
                ..
            } => {
                let TermBuildNodePlacement::Direct { offset, .. } = placement else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                let index = first_direct_index
                    .checked_add(offset)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let words = term_build_binary_view_words(
                    source,
                    plan,
                    existing_roots,
                    *value,
                    expected,
                    *kind,
                    *bit_start,
                    *bit_len,
                    work,
                )?;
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
                ..
            } => {
                if payload.is_some() {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                }
                let TermBuildNodePlacement::Binary {
                    offset,
                    lease_ordinal,
                } = placement
                else {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                };
                let payload = binary_payloads
                    .get_mut(node_index)
                    .and_then(Option::take)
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
                    let words = [
                        ObjectStorageWord::header(*kind, 5)
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                        ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED),
                        ObjectStorageWord::from_raw(*bit_len),
                        ObjectStorageWord::from_raw(*bit_start),
                        ObjectStorageWord::execution(reference),
                        ObjectStorageWord::from_raw(DescriptorSlotGeneration::INITIAL.get()),
                    ];
                    for (word_offset, word) in words.into_iter().enumerate() {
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
                } else {
                    let TermBuildBinaryPayload::Inline(payload) = payload else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    if *bit_start != 0 {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    }
                    let data_words = payload.bytes.len().div_ceil(BEAM_WORD_BYTES);
                    let header = ObjectStorageWord::header(
                        *kind,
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
                        ObjectStorageWord::from_raw(*bit_len),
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
    if binary_payloads.iter().any(Option::is_some) {
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    }
    resolve_term_build_value(
        plan,
        existing_roots,
        imported_module_literals,
        plan.root,
        source,
        draft.base(),
        destination,
        first_direct_index,
        first_descriptor_index,
        RelocationWordLocation::Root(existing_roots.len()),
        work,
    )
}

fn initialize_term_build_starts(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &PreparedTermBuild,
    young_capacity: usize,
    young_len: usize,
    faults: &RelocationFaultSelector,
) -> Result<(), RegionSetTermBuildRejection> {
    let Some(offset) = draft.plan.young_starts_offset else {
        if young_capacity == 0 && young_len == 0 && plan.direct_words == 0 {
            return Ok(());
        }
        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
    };
    for byte_index in 0..draft.plan.young_start_bytes {
        let packed = pack_start_byte(byte_index, |index| {
            if index >= young_capacity {
                return Ok(None);
            }
            let shape = if index < source.descriptor.young_len {
                source
                    .start_metadata(DirectSpace::Young, index)
                    .map_err(map_term_build_relocation_rejection)?
            } else if index < young_len {
                plan.direct_starts
                    .get(index - source.descriptor.young_len)
                    .copied()
                    .map(|shape| DirectStartMetadata::allocated(shape, draft.new_object_placement))
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?
            } else {
                DirectStartMetadata::heap(DirectStartShape::Vacant)
            };
            Ok::<_, RegionSetTermBuildRejection>(Some(shape))
        })?;
        write_relocated_start_byte(draft, DirectSpace::Young, offset, byte_index, packed)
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
    destination: &DirectLayout,
    fragment: &FragmentHeapCopySource,
    plan: &mut FragmentCopyPlan,
    first_imported_direct_index: usize,
    descriptor_plan_base: usize,
    first_imported_descriptor_slot: usize,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    for object_index in 0..plan.objects().len() {
        let object = plan.objects()[object_index];
        if object.reused.is_some() {
            continue;
        }
        match object.placement {
            FragmentCopyPlacement::Direct { index, kind } => {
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
                    DirectKind::Boxed => {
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
                                draft.base(),
                                destination,
                            )?;
                            write_relocated_direct_word(
                                draft,
                                DirectSpace::Young,
                                index + offset + 1,
                                ObjectStorageWord::execution(word),
                                &RelocationFaultSelector::default(),
                            )
                            .map_err(map_fragment_relocation_rejection)?;
                            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                                index
                                    .checked_sub(source.descriptor.young_len)
                                    .and_then(|index| index.checked_add(offset))
                                    .and_then(|index| index.checked_add(2))
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            ))?;
                        }
                    }
                    DirectKind::Cons => {
                        for (offset, field) in fields.iter().enumerate() {
                            let word = fragment_message_field_word(
                                fragment,
                                plan,
                                object_index,
                                offset,
                                *field,
                                draft.base(),
                                destination,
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
            FragmentCopyPlacement::Cold { zero_based_slot } => {
                let imported_ordinal = zero_based_slot
                    .checked_sub(first_imported_descriptor_slot)
                    .and_then(|index| index.checked_add(1))
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let prepared = plan.take_descriptor_input(zero_based_slot, descriptor_plan_base)?;
                let prepared = match prepared {
                    PreparedFragmentDescriptor::Hamt(record) => {
                        initialize_fragment_hamt_descriptor(
                            draft,
                            zero_based_slot,
                            imported_ordinal,
                            record,
                            copy_faults,
                        )?;
                        continue;
                    }
                    PreparedFragmentDescriptor::CopiedHamt {
                        descriptor,
                        origins,
                    } => {
                        initialize_fragment_hamt_descriptor(
                            draft,
                            zero_based_slot,
                            imported_ordinal,
                            descriptor,
                            copy_faults,
                        )?;
                        for pair in 0..origins {
                            let offset = pair
                                .checked_add(1)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            let slot = zero_based_slot
                                .checked_add(offset)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            let PreparedFragmentDescriptor::CopiedMapOrigin(fields) =
                                plan.take_descriptor_input(slot, descriptor_plan_base)?
                            else {
                                return Err(FragmentHeapCopyRejection::InvalidReference);
                            };
                            let children = [
                                copied_map_field_word(fields[0], draft.base(), destination)?,
                                copied_map_field_word(fields[1], draft.base(), destination)?,
                            ];
                            initialize_fragment_descriptor(
                                draft,
                                slot,
                                imported_ordinal
                                    .checked_add(offset)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                ResidentDescriptorInput::MapOrigin(
                                    ResidentMapOriginDescriptor::new(children),
                                ),
                                copy_faults,
                            )?;
                        }
                        continue;
                    }
                    prepared => prepared,
                };
                let record = match prepared {
                    PreparedFragmentDescriptor::Resident(record) => record,
                    PreparedFragmentDescriptor::CopiedFlatMap(mut map) => {
                        let child_count = map.fields.len();
                        if child_count % 2 != 0 {
                            return Err(FragmentHeapCopyRejection::InvalidReference);
                        }
                        for (index, field) in map.fields.iter().copied().enumerate() {
                            map.destination_children.push(copied_map_field_word(
                                field,
                                draft.base(),
                                destination,
                            )?);
                            copy_faults.check(
                                FragmentHeapCopyFaultPoint::AfterImportedFlatMapChild {
                                    map: imported_ordinal,
                                    child: index
                                        .checked_add(1)
                                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                },
                            )?;
                        }
                        let children = finish_exact_box(map.destination_children, child_count)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        ResidentDescriptorInput::FlatMap(
                            ResidentFlatMapDescriptor::new(
                                child_count / 2,
                                FlatMapPhysicalOrder::CanonicalAtBuild,
                                children,
                            )
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                        )
                    }
                    PreparedFragmentDescriptor::FlatMap(mut map) => {
                        let child_count = map.source_children.len();
                        // A message copy binds each key and value occurrence.
                        let object = plan.cold_object_index(zero_based_slot);
                        for (index, field) in map.source_children.iter().copied().enumerate() {
                            map.destination_children.push(match object {
                                Some(object) => fragment_message_field_word(
                                    fragment,
                                    plan,
                                    object,
                                    index,
                                    field,
                                    draft.base(),
                                    destination,
                                )?,
                                None => fragment_term_word(
                                    fragment,
                                    plan,
                                    field,
                                    draft.base(),
                                    destination,
                                )?,
                            });
                            copy_faults.check(
                                FragmentHeapCopyFaultPoint::AfterImportedFlatMapChild {
                                    map: imported_ordinal,
                                    child: index
                                        .checked_add(1)
                                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                                },
                            )?;
                        }
                        if map.destination_children.len() != child_count
                            || map.destination_children.capacity() != child_count
                        {
                            return Err(FragmentHeapCopyRejection::Allocation);
                        }
                        copy_faults.check_allocation(
                            FragmentHeapCopyFaultPoint::BeforeFlatMapDestinationChildrenBox,
                        )?;
                        let children = finish_exact_box(map.destination_children, child_count)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        ResidentDescriptorInput::FlatMap(
                            ResidentFlatMapDescriptor::new(
                                map.pair_count,
                                FlatMapPhysicalOrder::CanonicalAtBuild,
                                children,
                            )
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                        )
                    }
                    PreparedFragmentDescriptor::NativeRecord(mut record) => {
                        let child_count = record.source_children.len();
                        for (index, field) in record.source_children.iter().copied().enumerate() {
                            record.destination_children.push(fragment_term_word(
                                fragment,
                                plan,
                                field,
                                draft.base(),
                                destination,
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
                            ResidentNativeRecordDescriptor::new(
                                record.module,
                                record.name,
                                record.is_exported,
                                record.field_names,
                                children,
                            )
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
                                draft.base(),
                                destination,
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
                            kind: fun.kind,
                        };
                        descriptor.validate().map_err(|_| {
                            FragmentHeapCopyRejection::Projection(
                                FragmentProjectionRejection::MalformedObject,
                            )
                        })?;
                        ResidentDescriptorInput::Fun(descriptor)
                    }
                    PreparedFragmentDescriptor::Hamt(_)
                    | PreparedFragmentDescriptor::CopiedHamt { .. }
                    | PreparedFragmentDescriptor::CopiedMapOrigin(_) => {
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
    Ok(())
}

fn copied_map_field_word(
    field: PreparedCopiedMapField,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    match field {
        PreparedCopiedMapField::Inline(word) => Ok(word),
        PreparedCopiedMapField::Placed { placement, reused } => {
            fragment_placed_word(reused, placement, destination_base, destination)
        }
        PreparedCopiedMapField::Source { .. } => Err(FragmentHeapCopyRejection::InvalidReference),
    }
}

fn initialize_multi_fragment_starts(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plans: &[FragmentCopyPlan],
    additional_starts: &[DirectStartShape],
    young_capacity: usize,
    young_len: usize,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    let offset = draft
        .plan
        .young_starts_offset
        .ok_or(FragmentHeapCopyRejection::Destination)?;
    let first_imported_byte = source.descriptor.young_len / STARTS_PER_BYTE;
    let imported_end_byte = young_len
        .checked_add(STARTS_PER_BYTE - 1)
        .ok_or(FragmentHeapCopyRejection::Capacity)?
        / STARTS_PER_BYTE;
    let mut imported_starts = plans
        .iter()
        .flat_map(|plan| plan.direct_starts.iter())
        .chain(additional_starts.iter());
    for byte_index in 0..draft.plan.young_start_bytes {
        let packed = pack_start_byte(byte_index, |index| {
            if index >= young_capacity {
                return Ok(None);
            }
            let shape = if index < source.descriptor.young_len {
                source
                    .start_metadata(DirectSpace::Young, index)
                    .map_err(map_fragment_relocation_rejection)?
            } else if index < young_len {
                imported_starts
                    .next()
                    .copied()
                    .map(|shape| DirectStartMetadata::allocated(shape, draft.new_object_placement))
                    .ok_or(FragmentHeapCopyRejection::Capacity)?
            } else {
                DirectStartMetadata::heap(DirectStartShape::Vacant)
            };
            Ok::<_, FragmentHeapCopyRejection>(Some(shape))
        })?;
        write_relocated_start_byte(draft, DirectSpace::Young, offset, byte_index, packed)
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
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    if let Some(child) = plan.message_child(object, field_index)? {
        return fragment_object_word(
            plan.objects()
                .get(child)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?,
            destination_base,
            destination,
        );
    }
    fragment_term_word(fragment, plan, field, destination_base, destination)
}

fn fragment_term_word(
    fragment: &FragmentHeapCopySource,
    plan: &FragmentCopyPlan,
    word: crate::FragmentStorageWord,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    match word.decode().map_err(FragmentHeapCopyRejection::Word)? {
        DecodedFragmentStorageWord::Small(value) => {
            ExecutionWord::small(value).map_err(|_| FragmentHeapCopyRejection::InvalidReference)
        }
        DecodedFragmentStorageWord::Atom(index) => {
            ExecutionWord::atom(index).map_err(|_| FragmentHeapCopyRejection::InvalidReference)
        }
        DecodedFragmentStorageWord::Nil => Ok(ExecutionWord::nil()),
        DecodedFragmentStorageWord::Header(_) => Err(FragmentHeapCopyRejection::NonTermField),
        DecodedFragmentStorageWord::Local(reference) => {
            let root = fragment
                .storage()
                .resolve_reference(reference)
                .map_err(FragmentHeapCopyRejection::Projection)?;
            fragment_root_word(plan, root, destination_base, destination)
        }
    }
}

fn fragment_root_word(
    plan: &FragmentCopyPlan,
    root: ResolvedFragmentRoot,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    fragment_placed_word(
        plan.reused_coordinate(root)?,
        plan.placement(root)?,
        destination_base,
        destination,
    )
}

fn fragment_object_word(
    object: &PlannedFragmentObject,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    fragment_placed_word(
        object.reused,
        object.placement,
        destination_base,
        destination,
    )
}

fn fragment_placed_word(
    reused: Option<LiteralResidentCoordinate>,
    placement: FragmentCopyPlacement,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    if let Some(coordinate) = reused {
        return match coordinate {
            LiteralResidentCoordinate::Direct { space, index, kind } => {
                let pointer =
                    destination_direct_pointer(destination_base, destination, space, index)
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
        FragmentCopyPlacement::Direct { index, kind } => {
            let pointer = destination_direct_pointer(
                destination_base,
                destination,
                DirectSpace::Young,
                index,
            )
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
    }
}

fn append_fragment_copy_roots(
    plan: &FragmentCopyPlan,
    draft: &B5Draft,
    destination: &DirectLayout,
    roots: &mut Vec<ExecutionWord>,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    for index in plan.exported() {
        let object = plan
            .objects()
            .get(*index)
            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
        roots.push(fragment_object_word(object, draft.base(), destination)?);
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterExportedRoot(roots.len()))?;
    }
    Ok(())
}

fn persistent_map_pair_build_root_word(
    root: &PersistentMapPairBuildRoot,
    plans: &[FragmentCopyPlan],
    draft: &B5Draft,
    destination: &DirectLayout,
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
            fragment_object_word(object, draft.base(), destination)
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
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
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
                destination,
                collection,
                work,
            )?,
            None => source.rewrite_execution_word(
                word,
                location,
                destination_base,
                destination,
                work,
            )?,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RegionSetDetachCoordinate {
    Direct {
        space: DirectSpace,
        index: usize,
    },
    Descriptor {
        slot_index: usize,
        slot_generation: DescriptorSlotGeneration,
    },
}

#[derive(Clone, Copy, Debug)]
enum RegionSetDetachManifestMode {
    ExternalRef { manifest_id: NonZeroU32 },
    ExternalPort { manifest_id: NonZeroU32 },
    ExternalPid { manifest_id: NonZeroU32 },
    Resource { manifest_id: NonZeroU32 },
    Magic { manifest_id: NonZeroU32 },
    PersistentMap { manifest_id: NonZeroU32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RegionSetDetachBinaryLeaseKey {
    slot_index: usize,
    slot_generation: DescriptorSlotGeneration,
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
    /// Current-publication root for this exact reachable object.
    ///
    /// Keeping every discovered object as a root lets the move-only detach
    /// session survive a stopped collection without retaining an address or
    /// replaying graph discovery. `coordinate` is rebuilt from this word
    /// after collection.
    word: ExecutionWord,
    coordinate: RegionSetDetachCoordinate,
    shape: FragmentObjectShape,
    source_span: usize,
    fragment_span: usize,
    offset: WordOffset,
    binary: Option<RegionSetDetachBinaryMode>,
    manifest: Option<RegionSetDetachManifestMode>,
    hybrid: bool,
    /// Immutable Store selected for one Hamt manifest. Hybrid sessions replace
    /// the borrowed base with their unpublished logical merge before sealing.
    persistent_map: Option<Arc<PersistentMapStore>>,
}

// Private traversal controls retain the admitting allocation origin through
// refresh, semantic materialization, seal, and cancellation. Payload owners
// and supplied root containers keep their existing ownership.
type DetachMap<K, V> = hashbrown::HashMap<K, V, CoordinateHashState, OriginAllocator>;
type DetachSet<K> = hashbrown::HashSet<K, CoordinateHashState, OriginAllocator>;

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
    /// A new persistent-term area copies literals rather than retaining
    /// their old module or table-value qualification.
    copy_literals: bool,
    nodes: BuildVec<RegionSetDetachNode>,
    index: DetachMap<RegionSetDetachCoordinate, usize>,
    binary_carriers: DetachMap<RegionSetDetachBinaryLeaseKey, usize>,
    manifest_lease_count: usize,
    work_peak_len: usize,
    work_capacity: usize,
    /// Hybrid descriptor node ordinals in discovery order.
    hybrid_nodes: BuildVec<usize>,
    /// Edges from one Hybrid descriptor to Hybrid descriptors reachable
    /// through its resident overlay key/value roots.
    hybrid_dependencies: BuildVec<BuildVec<usize>>,
}

/// Exact source-free allocation family requested by a suspended Hybrid detach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetFragmentDetachCapacityNeed {
    Pair,
    Binding,
    ResidentIdentity,
    HybridSchedule,
}

/// One bounded step of a process-resident Fragment detach.
#[derive(Clone)]
#[doc(hidden)]
pub enum RegionSetFragmentDetachProgress {
    Pending {
        work_charged: usize,
    },
    NeedCapacity {
        work_charged: usize,
        need: RegionSetFragmentDetachCapacityNeed,
    },
    NeedResidentSemanticRoot {
        work_charged: usize,
        need: PreparedMapUpdateResidentSemanticRootNeed,
        placeholder_prepared: bool,
    },
    NeedEntryAllocation {
        work_charged: usize,
    },
    Ready {
        work_charged: usize,
    },
}

struct RegionSetDetachHybridEntry {
    key_word: ExecutionWord,
    value_word: ExecutionWord,
    key: Option<PersistentRoot>,
    value: Option<PersistentRoot>,
}

struct RegionSetDetachHybridCurrentIn<C: PinCustody> {
    hybrid_ordinal: usize,
    node_ordinal: usize,
    position: usize,
    store: PersistentMapStore,
    workspace: PreparedMapUpdateCandidateSemanticWorkspaceIn<C>,
    semantic_roots: BuildVec<ExecutionWord>,
    pending_need: Option<(PreparedMapUpdateResidentSemanticRootNeed, Option<usize>)>,
    entry: Option<RegionSetDetachHybridEntry>,
}

type RegionSetDetachHybridCurrent = RegionSetDetachHybridCurrentIn<Seated>;

struct RegionSetDetachHybridMaterializerIn<C: PinCustody> {
    order: BuildVec<usize>,
    cursor: usize,
    current: Option<RegionSetDetachHybridCurrentIn<C>>,
    replacements: BuildVec<RegionSetDetachHybridReplacement>,
    detached_roots: DetachMap<usize, PersistentRoot>,
    active_writable_slots: BuildVec<usize>,
    replacements_applied: bool,
}

type RegionSetDetachHybridMaterializer = RegionSetDetachHybridMaterializerIn<Seated>;

/// Move-only detach transaction retained between bounded Hybrid merge steps.
///
/// Every live source execution word remains in this opaque owner until sealing
/// consumes it. Callers expose those words to stopped collection only through
/// [`Self::visit_roots_mut`]. No Fragment manifest is published by a progress
/// step.
#[doc(hidden)]
#[must_use = "a resumable session must resume, transfer, or retire"]
pub struct RegionSetFragmentDetachSessionIn<C: PinCustody> {
    identity: RegionRootScanIdentity,
    roots: Vec<ExecutionWord>,
    traversal: RegionSetDetachTraversal,
    hybrid: RegionSetDetachHybridMaterializerIn<C>,
    cancellation_maps: BuildVec<Arc<PersistentMapStore>>,
}

#[doc(hidden)]
pub type RegionSetFragmentDetachSession = RegionSetFragmentDetachSessionIn<Seated>;

/// Inert custody of the unchanged detach transaction and its original roots.
/// Moving this value grants no projection or root remapping authority.
#[doc(hidden)]
pub type RegionSetFragmentDetachSessionTransfer = RegionSetFragmentDetachSessionIn<Detached>;

/// Empty detach conversion buffers. This grants no root or heap authority.
#[doc(hidden)]
pub struct RegionSetFragmentDetachSessionStorage<D: PinCustody>(
    Option<PreparedMapUpdateCandidateSemanticWorkspaceStorage<D>>,
);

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

/// Immutable sources withdrawn from a cancelled detach transaction.
/// No execution word, heap coordinate or resumable session is retained.
#[doc(hidden)]
pub struct RegionSetFragmentDetachCancellation {
    maps: BuildVec<Arc<PersistentMapStore>>,
    current_store: Option<PersistentMapStore>,
    current_key: Option<PersistentRoot>,
    current_value: Option<PersistentRoot>,
    bindings: Option<PersistentSemanticPlanBindingSession>,
    route_plan: Option<Arc<PersistentSemanticPlan>>,
    hybrid_bindings: Vec<PersistentSemanticPlanBindingSession>,
    replacements: BuildVec<RegionSetDetachHybridReplacement>,
    detached_roots: DetachMap<usize, PersistentRoot>,
}

#[derive(Clone, Copy)]
struct RegionSetDetachDirectPlan {
    shape: FragmentObjectShape,
    source_span: usize,
    fragment_span: usize,
    binary_window: Option<ValidatedBinaryWindow>,
}

struct RegionSetDetachDescriptorPlan<'owner> {
    shape: FragmentObjectShape,
    fragment_span: usize,
    manifest: Option<RegionSetDetachManifestMode>,
    children: &'owner [ExecutionWord],
}

fn detach_descriptor_plan<'source, 'owner>(
    source: &'source LiveB5Source<'owner>,
    slot_index: usize,
    slot_generation: DescriptorSlotGeneration,
    manifest_lease_count: &mut usize,
) -> Result<RegionSetDetachDescriptorPlan<'source>, RegionSetFragmentDetachRejection> {
    let (slot, plan, record) = source
        .record_pointer(slot_index)
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    if slot.generation != slot_generation {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    let none = &[];
    match plan.kind {
        DescriptorRecordKind::ResidentBigInt => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized BigInt descriptor for the lifetime of `source`.
            let descriptor = unsafe { &*record.cast::<ResidentBigIntDescriptor>().as_ptr() };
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
                children: none,
            })
        }
        DescriptorRecordKind::ResidentFloat => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized Float descriptor for the lifetime of `source`.
            let descriptor = unsafe { &*record.cast::<ResidentFloatDescriptor>().as_ptr() };
            descriptor
                .validate()
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::Float,
                fragment_span: 2,
                manifest: None,
                children: none,
            })
        }
        DescriptorRecordKind::ResidentRef => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized ordinary Ref descriptor for the lifetime of `source`.
            let descriptor = unsafe { &*record.cast::<ResidentRefDescriptor>().as_ptr() };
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
                children: none,
            })
        }
        DescriptorRecordKind::ResidentPort => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized Port descriptor for the lifetime of `source`.
            let descriptor = unsafe { &*record.cast::<ResidentPortDescriptor>().as_ptr() };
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
                children: none,
            })
        }
        DescriptorRecordKind::ResidentPid => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized Pid descriptor for the lifetime of `source`.
            let descriptor = unsafe { &*record.cast::<ResidentPidDescriptor>().as_ptr() };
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
                children: none,
            })
        }
        DescriptorRecordKind::ResidentMagicRef => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized MagicRef descriptor for the lifetime of `source`.
            let descriptor = unsafe { &*record.cast::<ResidentMagicRefDescriptor>().as_ptr() };
            descriptor
                .validate_marker(source.marker())
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::MagicRef,
                fragment_span: 2,
                manifest: Some(RegionSetDetachManifestMode::Magic {
                    manifest_id: next_detach_manifest_id(manifest_lease_count)?,
                }),
                children: none,
            })
        }
        DescriptorRecordKind::ResidentResource => Ok(RegionSetDetachDescriptorPlan {
            shape: FragmentObjectShape::Resource,
            fragment_span: 2,
            manifest: Some(RegionSetDetachManifestMode::Resource {
                manifest_id: next_detach_manifest_id(manifest_lease_count)?,
            }),
            children: none,
        }),
        DescriptorRecordKind::ResidentFun => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized dormant Fun descriptor for the lifetime of `source`.
            let descriptor = unsafe { &*record.cast::<ResidentFunDescriptor>().as_ptr() };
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
                children: &descriptor.children.slots,
            })
        }
        DescriptorRecordKind::ResidentFlatMap => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized FlatMap descriptor for the lifetime of `source`.
            let descriptor = unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
            descriptor
                .validate()
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::FlatMap,
                fragment_span: descriptor
                    .children
                    .len()
                    .checked_add(1)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                manifest: None,
                children: &descriptor.children.slots,
            })
        }
        DescriptorRecordKind::ResidentNativeRecord => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized NativeRecord descriptor for the lifetime of `source`.
            let descriptor = unsafe { &*record.cast::<ResidentNativeRecordDescriptor>().as_ptr() };
            descriptor
                .validate()
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::NativeRecord,
                fragment_span: descriptor
                    .field_names
                    .len()
                    .checked_add(descriptor.children.len())
                    .and_then(|span| span.checked_add(4))
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                manifest: None,
                children: &descriptor.children.slots,
            })
        }
        DescriptorRecordKind::HamtMap => {
            // SAFETY: the qualified slot and exact record kind select one
            // initialized immutable HAMT descriptor.
            let descriptor = unsafe { &*record.cast::<HamtDescriptor>().as_ptr() };
            descriptor
                .validate_vm(source.marker())
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(RegionSetDetachDescriptorPlan {
                shape: FragmentObjectShape::HamtMap,
                fragment_span: 3,
                manifest: Some(RegionSetDetachManifestMode::PersistentMap {
                    manifest_id: next_detach_manifest_id(manifest_lease_count)?,
                }),
                children: none,
            })
        }
        DescriptorRecordKind::ResidentMapOrigin => {
            Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
        }
        DescriptorRecordKind::ResidentBinaryLease | DescriptorRecordKind::ResidentMatchContext => {
            Err(RegionSetFragmentDetachRejection::UnsupportedFamily(
                detach_descriptor_family(plan.kind),
            ))
        }
    }
}

fn trace_region_set_detach_cohort_with_hybrid_replacements(
    allocator: OriginAllocator,
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    faults: RegionSetFragmentDetachFaultSelector,
    hybrid_replacements: Option<(
        &RegionSetDetachTraversal,
        &[RegionSetDetachHybridReplacement],
    )>,
) -> Result<RegionSetDetachTraversal, RegionSetFragmentDetachRejection> {
    let mut work = BuildVec::<(ExecutionWord, RelocationWordLocation, Option<usize>)>::new_in(
        allocator.clone(),
    );
    reserve_detach_vec(
        &mut work,
        roots.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
    )?;
    for (root_index, root) in roots.iter().copied().enumerate().rev() {
        work.push((root, RelocationWordLocation::Root(root_index), None));
    }
    let mut work_peak_len = work.len();
    let mut nodes = BuildVec::new_in(allocator.clone());
    let mut edges = BuildVec::<BuildVec<usize>>::new_in(allocator.clone());
    let mut index = DetachMap::with_hasher_in(Default::default(), allocator.clone());
    let mut binary_carriers = DetachMap::with_hasher_in(Default::default(), allocator.clone());
    let mut manifest_lease_count = 0_usize;
    let mut next_word_offset = 0_usize;

    while let Some((word, location, parent)) = work.pop() {
        match word
            .decode()
            .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?
        {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => {}
            DecodedExecutionWord::External(reference) => {
                source
                    .validate_external(reference, location)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let slot_index = usize::try_from(reference.owner_slot() - 1)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let (slot, record_plan, record) = source
                    .record_pointer(slot_index)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let coordinate = RegionSetDetachCoordinate::Descriptor {
                    slot_index,
                    slot_generation: slot.generation,
                };
                if let Some(ordinal) = index.get(&coordinate).copied() {
                    if let Some(parent) = parent {
                        edges[parent]
                            .try_reserve(1)
                            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                        if !edges[parent].contains(&ordinal) {
                            edges[parent].push(ordinal);
                        }
                    }
                    continue;
                }
                let descriptor = detach_descriptor_plan(
                    source,
                    slot_index,
                    slot.generation,
                    &mut manifest_lease_count,
                )?;
                reserve_detach_vec(
                    &mut nodes,
                    1,
                    faults,
                    RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
                )?;
                if index.capacity() == index.len() {
                    faults.check(RegionSetFragmentDetachFaultPoint::ReachableIndexAllocation)?;
                    index
                        .try_reserve(1)
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                }
                let offset = WordOffset::new(
                    u64::try_from(next_word_offset)
                        .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                )
                .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?;
                let ordinal = nodes.len();
                let (hybrid, persistent_map) = if record_plan.kind == DescriptorRecordKind::HamtMap
                {
                    // SAFETY: the exact descriptor plan kind selects one
                    // initialized Hamt descriptor for this source borrow.
                    let descriptor = unsafe { &*record.cast::<HamtDescriptor>().as_ptr() };
                    match (&descriptor.semantic, hybrid_replacements) {
                        (HamtSemanticAuthority::Hybrid { .. }, Some((inventory, replacements))) => {
                            let original_node =
                                inventory.index.get(&coordinate).copied().ok_or(
                                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                                )?;
                            let replacement = replacements
                                .iter()
                                .find(|replacement| replacement.node_ordinal == original_node)
                                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                            (false, Some(Arc::clone(&replacement.store)))
                        }
                        (HamtSemanticAuthority::Hybrid { .. }, None) => {
                            (true, Some(Arc::clone(&descriptor.store)))
                        }
                        (HamtSemanticAuthority::Detached { .. }, Some((inventory, _))) => {
                            let original_node = inventory
                                .index
                                .get(&coordinate)
                                .and_then(|ordinal| inventory.nodes.get(*ordinal))
                                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                            (
                                false,
                                Some(Arc::clone(original_node.persistent_map.as_ref().ok_or(
                                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                                )?)),
                            )
                        }
                        (HamtSemanticAuthority::Detached { .. }, None) => {
                            let head = descriptor
                                .store
                                .clone_for_detach_head()
                                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                            (false, Some(Arc::new(head)))
                        }
                    }
                } else {
                    (false, None)
                };
                nodes.push(RegionSetDetachNode {
                    word,
                    coordinate,
                    shape: descriptor.shape,
                    source_span: 0,
                    fragment_span: descriptor.fragment_span,
                    offset,
                    binary: None,
                    manifest: descriptor.manifest,
                    hybrid,
                    persistent_map,
                });
                edges
                    .try_reserve(1)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                edges.push(BuildVec::new_in(allocator.clone()));
                if index.insert(coordinate, ordinal).is_some() {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                if let Some(parent) = parent {
                    edges[parent]
                        .try_reserve(1)
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                    edges[parent].push(ordinal);
                }
                next_word_offset = next_word_offset
                    .checked_add(descriptor.fragment_span)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;

                for (child_index, child) in descriptor.children.iter().copied().enumerate().rev() {
                    // Fully decoded immediate leaves need no traversal seat. Keep
                    // malformed and owning words on the original LIFO path.
                    if is_immediate_execution_word(child) {
                        continue;
                    }
                    reserve_detach_vec(
                        &mut work,
                        1,
                        faults,
                        RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                    )?;
                    work.push((
                        child,
                        RelocationWordLocation::DescriptorChild {
                            one_based_slot: NonZeroU32::new(reference.owner_slot())
                                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                            index: child_index,
                        },
                        Some(ordinal),
                    ));
                }
                if hybrid {
                    // SAFETY: `hybrid` was derived from this exact initialized
                    // Hamt descriptor under the same immutable source borrow.
                    let descriptor = unsafe { &*record.cast::<HamtDescriptor>().as_ptr() };
                    for entry in descriptor.origins.entries() {
                        for (token, role) in [
                            (*entry.value(), ResidentMapOriginRole::Value),
                            (*entry.key(), ResidentMapOriginRole::Key),
                        ] {
                            let qualified = source
                                .qualify_resident_map_origin(
                                    descriptor,
                                    token,
                                    role,
                                    RelocationWordLocation::Root(0),
                                )
                                .map_err(|_| {
                                    RegionSetFragmentDetachRejection::OwnerStorageInvariant
                                })?;
                            let child = qualified
                                .descriptor
                                .child(qualified.offset)
                                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                            if is_immediate_execution_word(child) {
                                continue;
                            }
                            reserve_detach_vec(
                                &mut work,
                                1,
                                faults,
                                RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                            )?;
                            work.push((child, RelocationWordLocation::Root(0), Some(ordinal)));
                        }
                    }
                }
                work_peak_len = work_peak_len.max(work.len());
            }
            DecodedExecutionWord::Direct(reference) => {
                let (space, source_index, _) = source
                    .direct_coordinate(reference, location)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let coordinate = RegionSetDetachCoordinate::Direct {
                    space,
                    index: source_index,
                };
                if let Some(ordinal) = index.get(&coordinate).copied() {
                    if let Some(parent) = parent {
                        edges[parent]
                            .try_reserve(1)
                            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                        if !edges[parent].contains(&ordinal) {
                            edges[parent].push(ordinal);
                        }
                    }
                    continue;
                }
                let direct = detach_direct_plan(source, space, source_index)?;
                reserve_detach_vec(
                    &mut nodes,
                    1,
                    faults,
                    RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
                )?;
                if index.capacity() == index.len() {
                    faults.check(RegionSetFragmentDetachFaultPoint::ReachableIndexAllocation)?;
                    index
                        .try_reserve(1)
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                }
                let offset = WordOffset::new(
                    u64::try_from(next_word_offset)
                        .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                )
                .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?;
                let ordinal = nodes.len();
                let binary = match direct.binary_window.and_then(|window| window.lease) {
                    None if direct.binary_window.is_some() => {
                        Some(RegionSetDetachBinaryMode::Inline)
                    }
                    None => None,
                    Some(lease) => {
                        let key = RegionSetDetachBinaryLeaseKey {
                            slot_index: lease.slot_index,
                            slot_generation: lease.slot_generation,
                        };
                        match binary_carriers.get(&key).copied() {
                            Some(carrier_ordinal) => Some(RegionSetDetachBinaryMode::Alias {
                                key,
                                carrier_ordinal,
                            }),
                            None => {
                                if binary_carriers.capacity() == binary_carriers.len() {
                                    faults.check(
                                        RegionSetFragmentDetachFaultPoint::BinaryCarrierIndexAllocation,
                                    )?;
                                    binary_carriers.try_reserve(1).map_err(|_| {
                                        RegionSetFragmentDetachRejection::AllocationFailure
                                    })?;
                                }
                                let manifest_id =
                                    next_detach_manifest_id(&mut manifest_lease_count)?;
                                if binary_carriers.insert(key, ordinal).is_some() {
                                    return Err(
                                        RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                                    );
                                }
                                Some(RegionSetDetachBinaryMode::Carrier { key, manifest_id })
                            }
                        }
                    }
                };
                nodes.push(RegionSetDetachNode {
                    word,
                    coordinate,
                    shape: direct.shape,
                    source_span: direct.source_span,
                    fragment_span: direct.fragment_span,
                    offset,
                    binary,
                    manifest: None,
                    hybrid: false,
                    persistent_map: None,
                });
                edges
                    .try_reserve(1)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                edges.push(BuildVec::new_in(allocator.clone()));
                index.insert(coordinate, ordinal);
                if let Some(parent) = parent {
                    edges[parent]
                        .try_reserve(1)
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                    edges[parent].push(ordinal);
                }
                next_word_offset = next_word_offset
                    .checked_add(direct.fragment_span)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;

                let child_range = match direct.shape {
                    FragmentObjectShape::Cons => {
                        Some(source_index..source_index + direct.source_span)
                    }
                    FragmentObjectShape::Tuple => {
                        Some(source_index + 1..source_index + direct.source_span)
                    }
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => None,
                    _ => unreachable!("the bounded inverse copier admits direct families only"),
                };
                if let Some(child_range) = child_range {
                    for child_index in child_range.rev() {
                        let child_location = RelocationWordLocation::Direct {
                            space,
                            index: child_index,
                        };
                        let child = source
                            .word(space, child_index)
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                            .decode_execution()
                            .map_err(|error| {
                                RegionSetFragmentDetachRejection::Word(error.into())
                            })?;
                        if is_immediate_execution_word(child) {
                            continue;
                        }
                        reserve_detach_vec(
                            &mut work,
                            1,
                            faults,
                            RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                        )?;
                        work.push((child, child_location, Some(ordinal)));
                    }
                }
                work_peak_len = work_peak_len.max(work.len());
            }
        }
    }

    let mut hybrid_nodes = BuildVec::new_in(allocator.clone());
    if nodes.iter().any(|node| node.hybrid) {
        hybrid_nodes
            .try_reserve(nodes.len())
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        for (ordinal, node) in nodes.iter().enumerate() {
            if node.hybrid {
                hybrid_nodes.push(ordinal);
            }
        }
    }
    let mut hybrid_dependencies = BuildVec::new_in(allocator.clone());
    if !hybrid_nodes.is_empty() {
        let mut hybrid_by_node = BuildVec::new_in(allocator.clone());
        hybrid_by_node
            .try_reserve_exact(nodes.len())
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        hybrid_by_node.resize(nodes.len(), None);
        for (hybrid, node) in hybrid_nodes.iter().copied().enumerate() {
            hybrid_by_node[node] = Some(hybrid);
        }
        hybrid_dependencies
            .try_reserve_exact(hybrid_nodes.len())
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        for node in hybrid_nodes.iter().copied() {
            let mut dependencies = BuildVec::new_in(allocator.clone());
            let mut pending = BuildVec::new_in(allocator.clone());
            let mut seen = DetachSet::with_hasher_in(Default::default(), allocator.clone());
            pending
                .try_reserve(edges[node].len())
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            pending.extend(edges[node].iter().copied());
            while let Some(child) = pending.pop() {
                seen.try_reserve(1)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                if !seen.insert(child) {
                    continue;
                }
                if let Some(dependency) = hybrid_by_node[child] {
                    dependencies
                        .try_reserve(1)
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                    dependencies.push(dependency);
                    continue;
                }
                pending
                    .try_reserve(edges[child].len())
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                pending.extend(edges[child].iter().copied());
            }
            hybrid_dependencies.push(dependencies);
        }
    }
    Ok(RegionSetDetachTraversal {
        copy_literals: false,
        nodes,
        index,
        binary_carriers,
        manifest_lease_count,
        work_peak_len,
        work_capacity: work.capacity(),
        hybrid_nodes,
        hybrid_dependencies,
    })
}

struct RegionSetDetachHybridReplacement {
    // This ordinal belongs to the original qualified cohort inventory. Its
    // nodes retain order while collection refreshes their words/coordinates.
    node_ordinal: usize,
    store: Arc<PersistentMapStore>,
}

fn seal_region_set_detach_traversal(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    roots: &[ExecutionWord],
    mut traversal: RegionSetDetachTraversal,
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<RegionSetFragmentDetachCommit, RegionSetFragmentDetachRejection> {
    let source = LiveB5Source::open_region_set_detach(owner)
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    let literal_bindings =
        persistent_literal_copy::prepare(&source, roots, &mut traversal, faults)?;
    let RegionSetDetachTraversal {
        copy_literals,
        nodes,
        index,
        binary_carriers,
        manifest_lease_count,
        work_peak_len,
        work_capacity,
        hybrid_nodes: _,
        hybrid_dependencies: _,
    } = traversal;
    let word_count = nodes.iter().try_fold(0_usize, |count, node| {
        count
            .checked_add(node.fragment_span)
            .ok_or(RegionSetFragmentDetachRejection::Capacity)
    })?;
    let object_count = nodes.len();
    let segment = SegmentId::new(1).expect("one is a valid Fragment segment");
    let origin_count = nodes
        .iter()
        .filter(|node| {
            !copy_literals
                && source
                    .literal_origins
                    .iter()
                    .any(|entry| entry.word == node.word)
        })
        .count();
    let allocator = nodes.allocator().clone();
    let mut literal_origins = BuildVec::new_in(allocator.clone());
    literal_origins
        .try_reserve_exact(origin_count)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let literal_origin_metadata_requested_bytes = literal_origins
        .capacity()
        .checked_mul(size_of::<DetachedModuleLiteralOrigin>())
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    let literal_origin_metadata_requested_allocations = usize::from(origin_count != 0);
    let vm = lease.vm_identity_domain();
    for node in nodes.iter().filter(|_| !copy_literals) {
        let Some(entry) = source
            .literal_origins
            .iter()
            .find(|entry| entry.word == node.word)
        else {
            continue;
        };
        if !entry.origin.belongs_to_vm(&vm) {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        let shape = if node.shape == FragmentObjectShape::Cons {
            FragmentRootShape::Cons
        } else {
            FragmentRootShape::Boxed
        };
        literal_origins.push(DetachedModuleLiteralOrigin {
            detached_root: FragmentRootLocation::from_region_set_detach(
                shape,
                segment,
                node.offset,
            ),
            origin: entry.origin.clone(),
            source_root: entry.source_root,
        });
    }
    let literal_origins = finish_exact_build_box(literal_origins, origin_count)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let mut words = BuildVec::new_in(allocator.clone());
    faults.check(RegionSetFragmentDetachFaultPoint::WordBackingAllocation)?;
    words
        .try_reserve_exact(word_count)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let mut starts = BuildVec::new_in(allocator.clone());
    faults.check(RegionSetFragmentDetachFaultPoint::ObjectLedgerAllocation)?;
    starts
        .try_reserve_exact(object_count)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    for (node_ordinal, node) in nodes.iter().enumerate() {
        debug_assert_eq!(node.offset.get(), words.len() as u64);
        starts.push(FragmentObjectStart::from_region_set_detach(
            node.offset,
            node.shape,
        ));
        match node.shape {
            FragmentObjectShape::Cons => {
                let (space, start) = node.direct_coordinate()?;
                for (field, field_index) in (start..start + node.source_span).enumerate() {
                    let stored = source
                        .word(space, field_index)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                        .decode_execution()
                        .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?;
                    words.push(encode_detached_execution_word_with_occurrence(
                        &source,
                        &nodes,
                        &index,
                        segment,
                        stored,
                        RelocationWordLocation::Direct {
                            space,
                            index: field_index,
                        },
                        literal_bindings
                            .as_ref()
                            .and_then(|bindings| bindings.child(node_ordinal, field)),
                    )?);
                }
            }
            FragmentObjectShape::Tuple => {
                let (space, start) = node.direct_coordinate()?;
                words.push(
                    FragmentStorageWord::from_region_set_header(
                        ObjectKind::Tuple,
                        u64::try_from(node.source_span - 1)
                            .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                    )
                    .map_err(RegionSetFragmentDetachRejection::Word)?,
                );
                for (field, field_index) in (start + 1..start + node.source_span).enumerate() {
                    let stored = source
                        .word(space, field_index)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                        .decode_execution()
                        .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?;
                    words.push(encode_detached_execution_word_with_occurrence(
                        &source,
                        &nodes,
                        &index,
                        segment,
                        stored,
                        RelocationWordLocation::Direct {
                            space,
                            index: field_index,
                        },
                        literal_bindings
                            .as_ref()
                            .and_then(|bindings| bindings.child(node_ordinal, field)),
                    )?);
                }
            }
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                let (space, start) = node.direct_coordinate()?;
                let kind = match node.shape {
                    FragmentObjectShape::Binary => ObjectKind::Binary,
                    FragmentObjectShape::BitBinary => ObjectKind::BitBinary,
                    _ => unreachable!("the binary arm is exhaustive"),
                };
                let header = match source
                    .word(space, start)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                    .decode_control()
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                {
                    ObjectStorageControl::Header(header) if header.kind() == kind => header,
                    _ => {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                };
                let window = source
                    .validate_binary_window(space, start, header)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                match node.binary {
                    Some(RegionSetDetachBinaryMode::Inline) if window.lease.is_none() => {
                        words.push(
                            FragmentStorageWord::from_region_set_header(
                                kind,
                                u64::try_from(node.source_span - 1)
                                    .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                            )
                            .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        for source_index in start + 1..start + node.source_span {
                            let raw = source
                                .word(space, source_index)
                                .map_err(|_| {
                                    RegionSetFragmentDetachRejection::OwnerStorageInvariant
                                })?
                                .raw();
                            words.push(FragmentStorageWord::from_region_set_scalar(raw));
                        }
                    }
                    Some(RegionSetDetachBinaryMode::Carrier { key, manifest_id }) => {
                        let bit_start = validate_detach_binary_lease_key(window, key)?;
                        words.push(
                            FragmentStorageWord::from_region_set_header(kind, 4)
                                .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        words.push(FragmentStorageWord::from_region_set_scalar(
                            BINARY_WINDOW_LEASED,
                        ));
                        words.push(FragmentStorageWord::from_region_set_scalar(window.bit_len));
                        words.push(FragmentStorageWord::from_region_set_scalar(bit_start));
                        words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                            manifest_id.get(),
                        )));
                    }
                    Some(RegionSetDetachBinaryMode::Alias {
                        key,
                        carrier_ordinal,
                    }) => {
                        let bit_start = validate_detach_binary_lease_key(window, key)?;
                        let carrier = nodes
                            .get(carrier_ordinal)
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        if !matches!(
                            carrier.binary,
                            Some(RegionSetDetachBinaryMode::Carrier {
                                key: carrier_key,
                                ..
                            }) if carrier_key == key
                        ) {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        }
                        words.push(
                            FragmentStorageWord::from_region_set_header(kind, 4)
                                .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        words.push(FragmentStorageWord::from_region_set_scalar(
                            BINARY_WINDOW_ALIAS,
                        ));
                        words.push(FragmentStorageWord::from_region_set_scalar(window.bit_len));
                        words.push(FragmentStorageWord::from_region_set_scalar(bit_start));
                        words.push(FragmentStorageWord::from_region_set_local(
                            FragmentReferenceKind::Boxed,
                            segment,
                            carrier.offset,
                        ));
                    }
                    _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                }
            }
            FragmentObjectShape::Float
            | FragmentObjectShape::BigInt
            | FragmentObjectShape::Ref
            | FragmentObjectShape::Port
            | FragmentObjectShape::Pid
            | FragmentObjectShape::Fun
            | FragmentObjectShape::FlatMap
            | FragmentObjectShape::HamtMap
            | FragmentObjectShape::NativeRecord
            | FragmentObjectShape::Resource
            | FragmentObjectShape::MagicRef => {
                let RegionSetDetachCoordinate::Descriptor {
                    slot_index,
                    slot_generation,
                } = node.coordinate
                else {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                };
                let (slot, plan, record) = source
                    .record_pointer(slot_index)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                if slot.generation != slot_generation {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                match (node.shape, plan.kind) {
                    (FragmentObjectShape::Float, DescriptorRecordKind::ResidentFloat) => {
                        // SAFETY: the exact checked descriptor kind selects
                        // one initialized finite Float descriptor.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentFloatDescriptor>().as_ptr() };
                        descriptor
                            .validate()
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        words.push(
                            FragmentStorageWord::from_region_set_header(ObjectKind::Float, 1)
                                .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        words.push(FragmentStorageWord::from_region_set_scalar(descriptor.bits));
                    }
                    (FragmentObjectShape::BigInt, DescriptorRecordKind::ResidentBigInt) => {
                        // SAFETY: the exact checked descriptor kind selects
                        // one initialized normalized BigInt descriptor.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentBigIntDescriptor>().as_ptr() };
                        descriptor
                            .validate()
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        let payload = descriptor
                            .limbs
                            .len()
                            .checked_add(1)
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                        words.push(
                            FragmentStorageWord::from_region_set_header(
                                ObjectKind::BigInt,
                                u64::try_from(payload)
                                    .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                            )
                            .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        let sign = match descriptor.sign {
                            ResidentBigIntSign::Positive => FragmentBigIntSign::Positive,
                            ResidentBigIntSign::Negative => FragmentBigIntSign::Negative,
                        };
                        words.push(FragmentStorageWord::from_region_set_scalar(sign as u64));
                        words.extend(
                            descriptor
                                .limbs
                                .iter()
                                .copied()
                                .map(FragmentStorageWord::from_region_set_scalar),
                        );
                    }
                    (FragmentObjectShape::Ref, DescriptorRecordKind::ResidentRef) => {
                        // SAFETY: the exact checked descriptor kind selects
                        // one initialized ordinary Ref descriptor.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentRefDescriptor>().as_ptr() };
                        match node.manifest {
                            Some(RegionSetDetachManifestMode::ExternalRef { manifest_id }) => {
                                words.push(
                                    FragmentStorageWord::from_region_set_header(ObjectKind::Ref, 2)
                                        .map_err(RegionSetFragmentDetachRejection::Word)?,
                                );
                                words.push(FragmentStorageWord::from_region_set_scalar(
                                    FRAGMENT_EXTERNAL_IDENTITY_MARKER,
                                ));
                                words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                                    manifest_id.get(),
                                )));
                            }
                            None => {
                                words.push(
                                    FragmentStorageWord::from_region_set_header(
                                        ObjectKind::Ref,
                                        u64::try_from(descriptor.identity.ids().len()).map_err(
                                            |_| RegionSetFragmentDetachRejection::Capacity,
                                        )?,
                                    )
                                    .map_err(RegionSetFragmentDetachRejection::Word)?,
                                );
                                words.extend(descriptor.identity.ids().iter().copied().map(|id| {
                                    FragmentStorageWord::from_region_set_scalar(u64::from(id))
                                }));
                            }
                            _ => {
                                return Err(
                                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                                );
                            }
                        }
                    }
                    (FragmentObjectShape::Port, DescriptorRecordKind::ResidentPort) => {
                        // SAFETY: the exact checked descriptor kind selects
                        // one initialized Port descriptor.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentPortDescriptor>().as_ptr() };
                        match node.manifest {
                            Some(RegionSetDetachManifestMode::ExternalPort { manifest_id }) => {
                                words.push(
                                    FragmentStorageWord::from_region_set_header(
                                        ObjectKind::Port,
                                        2,
                                    )
                                    .map_err(RegionSetFragmentDetachRejection::Word)?,
                                );
                                words.push(FragmentStorageWord::from_region_set_scalar(
                                    FRAGMENT_EXTERNAL_IDENTITY_MARKER,
                                ));
                                words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                                    manifest_id.get(),
                                )));
                            }
                            None => {
                                words.push(
                                    FragmentStorageWord::from_region_set_header(
                                        ObjectKind::Port,
                                        1,
                                    )
                                    .map_err(RegionSetFragmentDetachRejection::Word)?,
                                );
                                words.push(FragmentStorageWord::from_region_set_scalar(
                                    descriptor.identity.id(),
                                ));
                            }
                            _ => {
                                return Err(
                                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                                );
                            }
                        }
                    }
                    (FragmentObjectShape::Pid, DescriptorRecordKind::ResidentPid) => {
                        // SAFETY: the exact checked descriptor kind selects
                        // one initialized Pid descriptor.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentPidDescriptor>().as_ptr() };
                        match node.manifest {
                            Some(RegionSetDetachManifestMode::ExternalPid { manifest_id }) => {
                                words.push(
                                    FragmentStorageWord::from_region_set_header(ObjectKind::Pid, 2)
                                        .map_err(RegionSetFragmentDetachRejection::Word)?,
                                );
                                words.push(FragmentStorageWord::from_region_set_scalar(
                                    FRAGMENT_EXTERNAL_IDENTITY_MARKER,
                                ));
                                words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                                    manifest_id.get(),
                                )));
                            }
                            None => {
                                words.push(
                                    FragmentStorageWord::from_region_set_header(ObjectKind::Pid, 2)
                                        .map_err(RegionSetFragmentDetachRejection::Word)?,
                                );
                                words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                                    descriptor.identity.id(),
                                )));
                                words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                                    descriptor.identity.serial(),
                                )));
                            }
                            _ => {
                                return Err(
                                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                                );
                            }
                        }
                    }
                    (FragmentObjectShape::Fun, DescriptorRecordKind::ResidentFun) => {
                        // SAFETY: the exact checked descriptor kind selects
                        // one initialized dormant Fun descriptor.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentFunDescriptor>().as_ptr() };
                        descriptor
                            .validate_marker(source.marker())
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        let payload = descriptor
                            .children
                            .len()
                            .checked_add(FRAGMENT_FUN_METADATA_WORDS)
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                        words.push(
                            FragmentStorageWord::from_region_set_header(
                                ObjectKind::Fun,
                                u64::try_from(payload)
                                    .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                            )
                            .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        words.push(FragmentStorageWord::from_region_set_scalar(
                            match descriptor.kind {
                                FunKind::Local => 0,
                                FunKind::External => 1,
                            },
                        ));
                        for atom in [&descriptor.module, &descriptor.function] {
                            words.push(
                                FragmentStorageWord::from_region_set_immediate(
                                    ExecutionWord::atom(atom.index()).map_err(|error| {
                                        RegionSetFragmentDetachRejection::Word(error.into())
                                    })?,
                                )
                                .map_err(RegionSetFragmentDetachRejection::Word)?,
                            );
                        }
                        for scalar in [
                            u64::from(descriptor.arity),
                            u64::from(descriptor.fun_label),
                            u64::from(descriptor.index),
                            u64::from(descriptor.old_index as u32),
                            u64::from(descriptor.old_uniq),
                        ] {
                            words.push(FragmentStorageWord::from_region_set_scalar(scalar));
                        }
                        match descriptor.new_uniq {
                            Some(bytes) => {
                                words.push(FragmentStorageWord::from_region_set_scalar(1));
                                let mut low = [0_u8; 8];
                                let mut high = [0_u8; 8];
                                low.copy_from_slice(&bytes[..8]);
                                high.copy_from_slice(&bytes[8..]);
                                words.push(FragmentStorageWord::from_region_set_scalar(
                                    u64::from_le_bytes(low),
                                ));
                                words.push(FragmentStorageWord::from_region_set_scalar(
                                    u64::from_le_bytes(high),
                                ));
                            }
                            None => words.extend([
                                FragmentStorageWord::from_region_set_scalar(0),
                                FragmentStorageWord::from_region_set_scalar(0),
                                FragmentStorageWord::from_region_set_scalar(0),
                            ]),
                        }
                        match descriptor.creator.as_ref() {
                            Some(creator) => {
                                words.push(FragmentStorageWord::from_region_set_scalar(1));
                                words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                                    creator.id(),
                                )));
                                words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                                    creator.serial(),
                                )));
                            }
                            None => words.extend([
                                FragmentStorageWord::from_region_set_scalar(0),
                                FragmentStorageWord::from_region_set_scalar(0),
                                FragmentStorageWord::from_region_set_scalar(0),
                            ]),
                        }
                        let one_based_slot = NonZeroU32::new(
                            u32::try_from(slot_index)
                                .ok()
                                .and_then(|index| index.checked_add(1))
                                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                        )
                        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                        for (child_index, child) in
                            descriptor.children.slots.iter().copied().enumerate()
                        {
                            words.push(encode_detached_execution_word(
                                &source,
                                &nodes,
                                &index,
                                segment,
                                child,
                                RelocationWordLocation::DescriptorChild {
                                    one_based_slot,
                                    index: child_index,
                                },
                            )?);
                        }
                    }
                    (FragmentObjectShape::FlatMap, DescriptorRecordKind::ResidentFlatMap) => {
                        // SAFETY: the exact checked descriptor kind selects
                        // one initialized FlatMap descriptor.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
                        descriptor
                            .validate()
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        words.push(
                            FragmentStorageWord::from_region_set_header(
                                ObjectKind::FlatMap,
                                u64::try_from(descriptor.children.len())
                                    .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                            )
                            .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        let one_based_slot = NonZeroU32::new(
                            u32::try_from(slot_index)
                                .ok()
                                .and_then(|index| index.checked_add(1))
                                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                        )
                        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                        for (child_index, child) in
                            descriptor.children.slots.iter().copied().enumerate()
                        {
                            words.push(encode_detached_execution_word_with_occurrence(
                                &source,
                                &nodes,
                                &index,
                                segment,
                                child,
                                RelocationWordLocation::DescriptorChild {
                                    one_based_slot,
                                    index: child_index,
                                },
                                literal_bindings
                                    .as_ref()
                                    .and_then(|bindings| bindings.child(node_ordinal, child_index)),
                            )?);
                        }
                    }
                    (
                        FragmentObjectShape::NativeRecord,
                        DescriptorRecordKind::ResidentNativeRecord,
                    ) => {
                        // SAFETY: the exact checked descriptor kind selects
                        // one initialized NativeRecord descriptor.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentNativeRecordDescriptor>().as_ptr() };
                        descriptor
                            .validate()
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        let payload = descriptor
                            .field_names
                            .len()
                            .checked_add(descriptor.children.len())
                            .and_then(|len| len.checked_add(3))
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                        words.push(
                            FragmentStorageWord::from_region_set_header(
                                ObjectKind::NativeRecord,
                                u64::try_from(payload)
                                    .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                            )
                            .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        for atom in [&descriptor.module, &descriptor.name] {
                            words.push(
                                FragmentStorageWord::from_region_set_immediate(
                                    ExecutionWord::atom(atom.index()).map_err(|error| {
                                        RegionSetFragmentDetachRejection::Word(error.into())
                                    })?,
                                )
                                .map_err(RegionSetFragmentDetachRejection::Word)?,
                            );
                        }
                        words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                            descriptor.is_exported,
                        )));
                        for atom in &descriptor.field_names {
                            words.push(
                                FragmentStorageWord::from_region_set_immediate(
                                    ExecutionWord::atom(atom.index()).map_err(|error| {
                                        RegionSetFragmentDetachRejection::Word(error.into())
                                    })?,
                                )
                                .map_err(RegionSetFragmentDetachRejection::Word)?,
                            );
                        }
                        let one_based_slot = NonZeroU32::new(
                            u32::try_from(slot_index)
                                .ok()
                                .and_then(|index| index.checked_add(1))
                                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                        )
                        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                        for (child_index, child) in
                            descriptor.children.slots.iter().copied().enumerate()
                        {
                            words.push(encode_detached_execution_word(
                                &source,
                                &nodes,
                                &index,
                                segment,
                                child,
                                RelocationWordLocation::DescriptorChild {
                                    one_based_slot,
                                    index: child_index,
                                },
                            )?);
                        }
                    }
                    (FragmentObjectShape::HamtMap, DescriptorRecordKind::HamtMap) => {
                        let Some(RegionSetDetachManifestMode::PersistentMap { manifest_id }) =
                            node.manifest
                        else {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        };
                        words.push(
                            FragmentStorageWord::from_region_set_header(ObjectKind::HamtMap, 2)
                                .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        words.push(FragmentStorageWord::from_region_set_scalar(
                            crate::execution_word::structural_fragment::FRAGMENT_PERSISTENT_MAP_MARKER,
                        ));
                        words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                            manifest_id.get(),
                        )));
                    }
                    (FragmentObjectShape::Resource, DescriptorRecordKind::ResidentResource) => {
                        let Some(RegionSetDetachManifestMode::Resource { manifest_id }) =
                            node.manifest
                        else {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        };
                        words.push(
                            FragmentStorageWord::from_region_set_header(ObjectKind::Resource, 1)
                                .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                            manifest_id.get(),
                        )));
                    }
                    (FragmentObjectShape::MagicRef, DescriptorRecordKind::ResidentMagicRef) => {
                        let Some(RegionSetDetachManifestMode::Magic { manifest_id }) =
                            node.manifest
                        else {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        };
                        words.push(
                            FragmentStorageWord::from_region_set_header(ObjectKind::MagicRef, 1)
                                .map_err(RegionSetFragmentDetachRejection::Word)?,
                        );
                        words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                            manifest_id.get(),
                        )));
                    }
                    _ => {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                }
            }
        }
    }
    if words.len() != word_count || starts.len() != object_count {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }

    let mut manifest_entries = BuildVec::new_in(allocator.clone());
    if manifest_lease_count != 0 {
        faults.check(RegionSetFragmentDetachFaultPoint::ManifestPlanAllocation)?;
        manifest_entries
            .try_reserve_exact(manifest_lease_count)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    }
    for (node_ordinal, node) in nodes.iter().enumerate() {
        let entry = match (node.binary, node.manifest) {
            (Some(RegionSetDetachBinaryMode::Carrier { key, manifest_id }), None) => {
                if !literal_bindings
                    .as_ref()
                    .is_some_and(|bindings| bindings.is_literal(node_ordinal))
                    && binary_carriers.get(&key).copied() != Some(node_ordinal)
                {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                let (slot, plan, record) = source
                    .record_pointer(key.slot_index)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                if slot.generation != key.slot_generation
                    || plan.kind != DescriptorRecordKind::ResidentBinaryLease
                {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                // SAFETY: the exact checked descriptor kind and immutable
                // slot locator select one initialized BinaryLease record.
                let descriptor =
                    unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
                descriptor
                    .validate()
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let lease_word_offset = node
                    .offset
                    .get()
                    .checked_add(4)
                    .and_then(|offset| WordOffset::new(offset).ok())
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                (
                    manifest_id,
                    RegionSetDetachBinaryManifestEntry::new(
                        descriptor
                            .owner
                            .clone_pinned_exact()
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                        segment,
                        lease_word_offset,
                    ),
                )
            }
            (None, Some(mode)) => {
                let RegionSetDetachCoordinate::Descriptor {
                    slot_index,
                    slot_generation,
                } = node.coordinate
                else {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                };
                let (slot, plan, record) = source
                    .record_pointer(slot_index)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                if slot.generation != slot_generation {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                let lease_field = match mode {
                    RegionSetDetachManifestMode::ExternalRef { .. }
                    | RegionSetDetachManifestMode::ExternalPort { .. }
                    | RegionSetDetachManifestMode::ExternalPid { .. } => 2,
                    RegionSetDetachManifestMode::Resource { .. }
                    | RegionSetDetachManifestMode::Magic { .. } => 1,
                    RegionSetDetachManifestMode::PersistentMap { .. } => 2,
                };
                let lease_word_offset = node
                    .offset
                    .get()
                    .checked_add(lease_field)
                    .and_then(|offset| WordOffset::new(offset).ok())
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                let entry = match (mode, plan.kind) {
                    (
                        RegionSetDetachManifestMode::ExternalRef { .. },
                        DescriptorRecordKind::ResidentRef,
                    ) => {
                        // SAFETY: the exact checked kind selects one Ref.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentRefDescriptor>().as_ptr() };
                        RegionSetDetachBinaryManifestEntry::external_ref(
                            descriptor.identity.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|owner| {
                            drop(owner);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    (
                        RegionSetDetachManifestMode::ExternalPort { .. },
                        DescriptorRecordKind::ResidentPort,
                    ) => {
                        // SAFETY: the exact checked kind selects one Port.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentPortDescriptor>().as_ptr() };
                        RegionSetDetachBinaryManifestEntry::external_port(
                            descriptor.identity.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|owner| {
                            drop(owner);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    (
                        RegionSetDetachManifestMode::ExternalPid { .. },
                        DescriptorRecordKind::ResidentPid,
                    ) => {
                        // SAFETY: the exact checked kind selects one Pid.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentPidDescriptor>().as_ptr() };
                        RegionSetDetachBinaryManifestEntry::external_pid(
                            descriptor.identity.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|owner| {
                            drop(owner);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    (
                        RegionSetDetachManifestMode::Resource { .. },
                        DescriptorRecordKind::ResidentResource,
                    ) => {
                        // SAFETY: the exact checked kind selects one Resource.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentResourceDescriptor>().as_ptr() };
                        RegionSetDetachBinaryManifestEntry::resource(
                            descriptor.resource.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|owner| {
                            drop(owner);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    (
                        RegionSetDetachManifestMode::Magic { .. },
                        DescriptorRecordKind::ResidentMagicRef,
                    ) => {
                        // SAFETY: the exact checked kind selects one MagicRef.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentMagicRefDescriptor>().as_ptr() };
                        RegionSetDetachBinaryManifestEntry::magic(
                            descriptor.identity.clone(),
                            descriptor.payload.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|parts| {
                            drop(parts);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    (
                        RegionSetDetachManifestMode::PersistentMap { .. },
                        DescriptorRecordKind::HamtMap,
                    ) => RegionSetDetachBinaryManifestEntry::detached_map_head(
                        Arc::clone(
                            node.persistent_map
                                .as_ref()
                                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                        ),
                        segment,
                        lease_word_offset,
                    ),
                    _ => {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                };
                (mode.id(), entry)
            }
            (None, None)
            | (
                Some(RegionSetDetachBinaryMode::Inline | RegionSetDetachBinaryMode::Alias { .. }),
                None,
            ) => continue,
            _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
        };
        let (manifest_id, entry) = entry;
        if usize::try_from(manifest_id.get()).ok() != Some(manifest_entries.len() + 1) {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        manifest_entries.push(entry);
        faults.check(RegionSetFragmentDetachFaultPoint::AfterManifestOwnerClone(
            manifest_entries.len(),
        ))?;
    }
    if manifest_entries.len() != manifest_lease_count {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    let binary_manifest_plan_capacity = manifest_entries.capacity();
    let manifest_entries = finish_exact_build_box(manifest_entries, manifest_lease_count)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;

    // Seal the exact active source slots before Fragment publication. The
    // caller pins them only after every fallible structural/lifecycle step
    // below succeeds, so any rejection leaves writer epochs untouched.
    let mut active_writable_slot_count = 0_usize;
    for key in binary_carriers.keys() {
        let (_, plan, record) = source
            .record_pointer(key.slot_index)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        if plan.kind != DescriptorRecordKind::ResidentBinaryLease {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        let descriptor = unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
        active_writable_slot_count += usize::from(descriptor.writable_active);
    }
    let mut active_writable_slots = Vec::new();
    if active_writable_slot_count != 0 {
        faults.check(RegionSetFragmentDetachFaultPoint::ManifestPlanAllocation)?;
        active_writable_slots
            .try_reserve_exact(active_writable_slot_count)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    }
    for key in binary_carriers.keys() {
        let (_, plan, record) = source
            .record_pointer(key.slot_index)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        if plan.kind != DescriptorRecordKind::ResidentBinaryLease {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        let descriptor = unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
        if descriptor.writable_active {
            active_writable_slots.push(key.slot_index);
        }
    }
    active_writable_slots.sort_unstable();
    let active_writable_slot_capacity = active_writable_slots.capacity();
    if active_writable_slots.len() != active_writable_slot_count {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    let active_writable_slots = finish_exact_box(active_writable_slots, active_writable_slot_count)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;

    let mut fragment_roots = BuildVec::new_in(allocator.clone());
    faults.check(RegionSetFragmentDetachFaultPoint::RootBackingAllocation)?;
    fragment_roots
        .try_reserve_exact(roots.len())
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    for (root_index, root) in roots.iter().copied().enumerate() {
        let decoded = root
            .decode()
            .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?;
        let (coordinate, shape) = match decoded {
            DecodedExecutionWord::Direct(reference) => {
                let (space, source_index, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(root_index))
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let shape = match kind {
                    DirectKind::Boxed => FragmentRootShape::Boxed,
                    DirectKind::Cons => FragmentRootShape::Cons,
                };
                (
                    RegionSetDetachCoordinate::Direct {
                        space,
                        index: source_index,
                    },
                    shape,
                )
            }
            DecodedExecutionWord::External(reference) => {
                source
                    .validate_external(reference, RelocationWordLocation::Root(root_index))
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let slot_index = usize::try_from(reference.owner_slot() - 1)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let (slot, _, _) = source
                    .record_pointer(slot_index)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                (
                    RegionSetDetachCoordinate::Descriptor {
                        slot_index,
                        slot_generation: slot.generation,
                    },
                    FragmentRootShape::Boxed,
                )
            }
            DecodedExecutionWord::NonValue => {
                return Err(RegionSetFragmentDetachRejection::Word(
                    FragmentStorageWordError::InternalNonValueForbidden,
                ));
            }
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil => {
                return Err(RegionSetFragmentDetachRejection::UnsupportedFamily(
                    TermFamily::Immediate,
                ));
            }
        };
        let ordinal = match &literal_bindings {
            Some(bindings) => bindings.root(root_index),
            None => *index
                .get(&coordinate)
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
        };
        let offset = nodes
            .get(ordinal)
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
            .offset;
        fragment_roots.push(FragmentRootLocation::from_region_set_detach(
            shape, segment, offset,
        ));
    }
    let root_capacity = fragment_roots.capacity();
    let fragment_roots = finish_exact_build_box(fragment_roots, roots.len())
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let published_words = WordCount::new(
        u64::try_from(word_count).map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
    )
    .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?;
    let word_capacity = words.capacity();
    let object_ledger_capacity = starts.capacity();
    let segment_input =
        StructuralFragmentSegment::from_region_set_detach(segment, published_words, words, starts);
    let mut segments = BuildVec::new_in(allocator.clone());
    faults.check(RegionSetFragmentDetachFaultPoint::SegmentBackingAllocation)?;
    segments
        .try_reserve_exact(1)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    segments.push(segment_input);
    let planner_vec_payload_requested_bytes_peak = [
        detach_vec_payload_bytes::<(ExecutionWord, RelocationWordLocation)>(work_capacity)?
            .checked_add(detach_vec_payload_bytes::<RegionSetDetachNode>(
                nodes.capacity(),
            )?)
            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
        detach_vec_payload_bytes::<RegionSetDetachNode>(nodes.capacity())?
            .checked_add(detach_vec_payload_bytes::<FragmentStorageWord>(
                word_capacity,
            )?)
            .and_then(|bytes| {
                bytes.checked_add(
                    detach_vec_payload_bytes::<FragmentObjectStart>(object_ledger_capacity).ok()?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    detach_vec_payload_bytes::<FragmentRootLocation>(root_capacity).ok()?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    detach_vec_payload_bytes::<StructuralFragmentSegment>(segments.capacity())
                        .ok()?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    detach_vec_payload_bytes::<RegionSetDetachBinaryManifestEntry>(
                        binary_manifest_plan_capacity,
                    )
                    .ok()?,
                )
            })
            .and_then(|bytes| {
                bytes.checked_add(
                    detach_vec_payload_bytes::<usize>(active_writable_slot_capacity).ok()?,
                )
            })
            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    let planner_vec_payload_requested_bytes_peak = planner_vec_payload_requested_bytes_peak
        .checked_add(literal_origin_metadata_requested_bytes)
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    let planner_vec_payload_requested_bytes_peak = match &literal_bindings {
        Some(bindings) => bindings
            .requested_peak(planner_vec_payload_requested_bytes_peak)
            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
        None => planner_vec_payload_requested_bytes_peak,
    };
    let reachable_node_capacity = nodes.capacity();
    let reachable_index_capacity = index.capacity();
    let binary_carrier_index_capacity = binary_carriers.capacity();
    drop(nodes);
    drop(index);
    drop(binary_carriers);
    drop(literal_bindings);
    let candidate = FragmentStorageSealCandidate::from_region_set_detach(segments, fragment_roots);
    #[cfg(test)]
    let structural = {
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
            Some(fault) => candidate.seal_region_set_detach_with_fault(fault),
            None => candidate.seal(),
        }
    };
    #[cfg(not(test))]
    let structural = candidate.seal();
    let (proof, structural) = structural
        .map_err(|error| RegionSetFragmentDetachRejection::Structural(error.reason()))?
        .into_parts();
    let retained_structural_requested_bytes = proof
        .retained_requested_bytes()
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    let retained_structural_requested_allocations = proof
        .retained_requested_allocations()
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    #[cfg(test)]
    let fragment = if faults.matches(RegionSetFragmentDetachFaultPoint::LifecycleManifestAllocation)
    {
        lease.seal_region_set_detach_manifest_fault(proof, manifest_entries)
    } else if faults.matches(RegionSetFragmentDetachFaultPoint::LifecycleAfterJoin) {
        lease.seal_region_set_detach_after_join_fault(proof, manifest_entries)
    } else if faults.matches(RegionSetFragmentDetachFaultPoint::LifecycleSealPublication) {
        lease.seal_region_set_detach_publication_fault(proof, manifest_entries)
    } else {
        lease.seal_region_set_detach(proof, manifest_entries)
    };
    #[cfg(not(test))]
    let fragment = lease.seal_region_set_detach(proof, manifest_entries);
    let mut fragment = fragment.map_err(RegionSetFragmentDetachRejection::Fragment)?;
    fragment
        .install_detached_module_literal_origins(literal_origins)
        .map_err(RegionSetFragmentDetachRejection::Fragment)?;
    let (
        retained_manifest_requested_bytes,
        retained_manifest_requested_allocations,
        retained_manifest_binary_bytes,
    ) = fragment.region_set_detach_retained_manifest_accounting();
    Ok(RegionSetFragmentDetachCommit {
        fragment,
        active_writable_slots,
        report: RegionSetFragmentDetachReport {
            literal_origin_metadata_requested_bytes,
            literal_origin_metadata_requested_allocations,
            source_projection_plan_capacity: 0,
            source_projection_requested_bytes: 0,
            exported_roots: roots.len(),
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

type PreparedB5ReachabilityTrace = (
    B5Reachability,
    BuildVec<(ExecutionWord, RelocationWordLocation)>,
    DetachSet<OtpHamtAllocationIdentity>,
    usize,
);

#[allow(
    clippy::too_many_arguments,
    reason = "the checked trace retains one collection-local lease receipt table across phases"
)]
fn extend_b5_reachability(
    source: &LiveB5Source<'_>,
    reachability: &mut B5Reachability,
    pending: &mut BuildVec<(ExecutionWord, RelocationWordLocation)>,
    cursor: &mut usize,
    origin_allocations: &mut DetachSet<OtpHamtAllocationIdentity>,
    traversal_bound: usize,
    roots: impl IntoIterator<Item = (ExecutionWord, RelocationWordLocation)>,
    mut lease_totals: Option<&mut B5CollectionLeaseTotals>,
) -> Result<(), B5RelocationRejection> {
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
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => {}
            DecodedExecutionWord::Direct(reference) => {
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
                            B5FamilyAdmission::DirectBinaryWindow => {
                                let window = source.validate_binary_window(space, index, header)?;
                                if let Some(lease) = window.lease {
                                    if lease.slot_index
                                        >= reachability.binary_charge_descriptor_start
                                    {
                                        mark_reachable_binary_lease(
                                            lease,
                                            &mut reachability.descriptors,
                                            &mut reachability.binary_vheap,
                                            &mut reachability.young_binary_survivors,
                                        )?;
                                    } else {
                                        // Preserved leases still participate in reachability.
                                        reachability.descriptors[lease.slot_index] = 1;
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
                if reference.kind() != ExternalKind::Boxed {
                    return Err(B5RelocationRejection::ExternalShapeMismatch { location });
                }
                if reference.word_offset() != 0 {
                    return Err(B5RelocationRejection::ExternalOffsetNotRoot {
                        location,
                        offset: reference.word_offset(),
                    });
                }
                let index = usize::try_from(reference.owner_slot() - 1)
                    .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
                if index >= source.descriptor.cold_len {
                    return Err(B5RelocationRejection::ExternalSlotOutOfBounds { location });
                }
                let (slot, plan, record) = source.record_pointer(index)?;
                match plan.kind {
                    DescriptorRecordKind::ResidentBinaryLease => {
                        return Err(B5RelocationRejection::BinaryLeaseEscaped { location });
                    }
                    DescriptorRecordKind::ResidentMapOrigin => {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    _ => {}
                }
                if std::mem::replace(&mut reachability.descriptors[index], 1) != 0 {
                    continue;
                }
                let one_based_slot = NonZeroU32::new(reference.owner_slot())
                    .expect("an external reference has a nonzero slot");
                match plan.kind {
                    DescriptorRecordKind::ResidentBigInt => {
                        // SAFETY: checked record kind and extent select this
                        // complete initialized payload.
                        let integer =
                            unsafe { &*record.cast::<ResidentBigIntDescriptor>().as_ptr() };
                        integer
                            .validate()
                            .map_err(DescriptorPayloadRejection::BigInt)?;
                    }
                    DescriptorRecordKind::ResidentFloat => {
                        // SAFETY: same checked concrete-record premise.
                        unsafe { &*record.cast::<ResidentFloatDescriptor>().as_ptr() }
                            .validate()
                            .map_err(DescriptorPayloadRejection::Float)?;
                    }
                    DescriptorRecordKind::ResidentRef
                    | DescriptorRecordKind::ResidentPort
                    | DescriptorRecordKind::ResidentPid
                    | DescriptorRecordKind::ResidentResource => {}
                    DescriptorRecordKind::ResidentMagicRef => {
                        // SAFETY: checked record kind and extent select this
                        // complete payload-bearing reference owner.
                        unsafe { &*record.cast::<ResidentMagicRefDescriptor>().as_ptr() }
                            .validate_marker(source.marker())
                            .map_err(DescriptorPayloadRejection::MagicRef)?;
                    }
                    DescriptorRecordKind::ResidentFun => {
                        // SAFETY: checked record kind and extent select this
                        // complete value-only fun and its ordered children.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentFunDescriptor>().as_ptr() };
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
                    DescriptorRecordKind::ResidentFlatMap => {
                        // SAFETY: same checked concrete-record premise.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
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
                    DescriptorRecordKind::HamtMap => {
                        // SAFETY: checked record kind and extent select this
                        // complete detached store edge.
                        let descriptor = unsafe { &*record.cast::<HamtDescriptor>().as_ptr() };
                        descriptor
                            .validate_vm(source.marker())
                            .map_err(DescriptorPayloadRejection::HamtMap)?;
                        // The caller retains settled prefix charges. Full
                        // traces and newly imported Stores still census here.
                        if index >= reachability.binary_charge_descriptor_start {
                            let observation = match lease_totals.as_deref_mut() {
                                Some(totals) => totals.observe(&descriptor.store)?,
                                None => {
                                    descriptor
                                        .store
                                        .external_lease_census()
                                        .map_err(B5RelocationRejection::PersistentMap)?
                                        .observation
                                }
                            };
                            fold_binary_lease_charge(
                                descriptor.generation,
                                observation.retained_words,
                                observation.lease_count,
                                &mut reachability.binary_vheap,
                            )?;
                            if slot.age == HeapObjectAge::Survivor {
                                fold_binary_lease_charge(
                                    BinaryLeaseGeneration::Young,
                                    observation.retained_words,
                                    observation.lease_count,
                                    &mut reachability.young_binary_survivors,
                                )?;
                            }
                        }
                        let mut events = descriptor.origins.map.physical_events();
                        while let Some(event) = events.next() {
                            let Some(identity) = event.allocation_identity() else {
                                continue;
                            };
                            if origin_allocations.contains(&identity) {
                                if matches!(
                                    event,
                                    OtpHamtPhysicalEvent::HeadBitmapStart { .. }
                                        | OtpHamtPhysicalEvent::HeadArray16Start { .. }
                                        | OtpHamtPhysicalEvent::BitmapStart { .. }
                                        | OtpHamtPhysicalEvent::CollisionStart { .. }
                                        | OtpHamtPhysicalEvent::CollisionSequenceLeafStart { .. }
                                        | OtpHamtPhysicalEvent::CollisionSequenceBranchStart { .. }
                                ) {
                                    events.skip_current_container();
                                }
                                continue;
                            }
                            origin_allocations
                                .try_reserve(1)
                                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                            origin_allocations.insert(identity);
                            let OtpHamtPhysicalEvent::Entry(entry) = event else {
                                continue;
                            };
                            for (role, token) in
                                [entry.key(), entry.value()].into_iter().enumerate()
                            {
                                let location = RelocationWordLocation::DescriptorChild {
                                    one_based_slot,
                                    index: role,
                                };
                                let qualified = source.qualify_resident_map_origin(
                                    descriptor,
                                    *token,
                                    if role == 0 {
                                        ResidentMapOriginRole::Key
                                    } else {
                                        ResidentMapOriginRole::Value
                                    },
                                    location,
                                )?;
                                if std::mem::replace(
                                    &mut reachability.descriptors[qualified.source_index],
                                    1,
                                ) != 0
                                {
                                    continue;
                                }
                                let origin_slot = NonZeroU32::new(
                                    u32::try_from(qualified.source_index + 1)
                                        .map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?,
                                )
                                .expect("a one-based origin slot is nonzero");
                                for (child_index, child) in
                                    qualified.descriptor.children.iter().copied().enumerate()
                                {
                                    push_b5_trace_work(
                                        pending,
                                        traversal_bound,
                                        (
                                            child,
                                            RelocationWordLocation::DescriptorChild {
                                                one_based_slot: origin_slot,
                                                index: child_index,
                                            },
                                        ),
                                    )?;
                                }
                            }
                        }
                    }
                    DescriptorRecordKind::ResidentMapOrigin => {
                        unreachable!("private origin records are rejected before visitation")
                    }
                    DescriptorRecordKind::ResidentBinaryLease => {
                        unreachable!("support-only leases are rejected before visitation")
                    }
                    DescriptorRecordKind::ResidentMatchContext => {
                        // SAFETY: same checked concrete-record premise.
                        let descriptor =
                            unsafe { &*record.cast::<ResidentMatchContextDescriptor>().as_ptr() };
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
                        let descriptor =
                            unsafe { &*record.cast::<ResidentNativeRecordDescriptor>().as_ptr() };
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
                }
            }
        }
    }
    Ok(())
}

fn reachable_cold_heap_words(
    source: &LiveB5Source<'_>,
    reachability: &B5Reachability,
    literal_marks: Option<&B5Reachability>,
) -> Result<RegionSetHeapWordObservation, B5RelocationRejection> {
    let mut cold = RegionSetHeapWordObservation::default();
    for index in 0..source.descriptor.cold_len {
        let is_marked = reachability.descriptors.get(index).copied().unwrap_or(0) == 1;
        let is_literal = literal_marks
            .is_some_and(|marks| marks.descriptors.get(index).copied().unwrap_or(0) != 0)
            || source.literal_origins.iter().any(|origin| {
                matches!(
                    origin.word.decode(),
                    Ok(DecodedExecutionWord::External(reference))
                        if reference.owner_slot() as usize == index + 1
                )
            });
        if is_marked && !is_literal {
            let (slot, plan, record) = source.record_pointer(index)?;
            let count = match plan.kind {
                DescriptorRecordKind::ResidentBigInt => {
                    let integer = unsafe { &*record.cast::<ResidentBigIntDescriptor>().as_ptr() };
                    integer
                        .validate()
                        .map_err(DescriptorPayloadRejection::BigInt)?;
                    Some(
                        normalized_bigint_heap_words(integer.limbs.len())
                            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentFloat => {
                    unsafe { &*record.cast::<ResidentFloatDescriptor>().as_ptr() }
                        .validate()
                        .map_err(DescriptorPayloadRejection::Float)?;
                    Some(FLOAT_HEAP_WORDS)
                }
                DescriptorRecordKind::ResidentRef => {
                    let descriptor = unsafe { &*record.cast::<ResidentRefDescriptor>().as_ptr() };
                    Some(
                        usize::try_from(descriptor.identity.beam_heap_words())
                            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentPort => {
                    let descriptor = unsafe { &*record.cast::<ResidentPortDescriptor>().as_ptr() };
                    Some(
                        usize::try_from(descriptor.identity.beam_heap_words())
                            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentPid => {
                    let descriptor = unsafe { &*record.cast::<ResidentPidDescriptor>().as_ptr() };
                    Some(
                        usize::try_from(descriptor.identity.beam_heap_words())
                            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                }
                DescriptorRecordKind::ResidentFlatMap => {
                    let descriptor =
                        unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
                    descriptor.validate()?;
                    Some(if descriptor.pair_count == 0 {
                        3
                    } else {
                        4 + 2 * descriptor.pair_count
                    })
                }
                DescriptorRecordKind::ResidentBinaryLease => {
                    // SAFETY: the qualified slot kind and checked record extent
                    // select the original concrete lease in this source loan.
                    let descriptor =
                        unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
                    descriptor.validate_process_ownership()?;
                    (!descriptor.borrowed_immutable).then_some(3)
                }
                _ => None,
            };
            if let Some(count) = count {
                cold.include_cold(slot.age, slot.placement, count)?;
            }
        }
    }
    Ok(cold)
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
    heap_words: RegionSetHeapWordObservation,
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
            DescriptorRecordKind::ResidentBigInt => {
                // SAFETY: checked concrete-record premise.
                unsafe { &*record.cast::<ResidentBigIntDescriptor>().as_ptr() }
                    .validate()
                    .map_err(DescriptorPayloadRejection::BigInt)?;
                0
            }
            DescriptorRecordKind::ResidentFloat => {
                // SAFETY: checked concrete-record premise.
                unsafe { &*record.cast::<ResidentFloatDescriptor>().as_ptr() }
                    .validate()
                    .map_err(DescriptorPayloadRejection::Float)?;
                0
            }
            DescriptorRecordKind::ResidentRef
            | DescriptorRecordKind::ResidentPort
            | DescriptorRecordKind::ResidentResource
            | DescriptorRecordKind::ResidentPid => 0,
            DescriptorRecordKind::ResidentMagicRef => {
                // SAFETY: checked concrete-record premise.
                unsafe { &*record.cast::<ResidentMagicRefDescriptor>().as_ptr() }
                    .validate_marker(source.marker())
                    .map_err(DescriptorPayloadRejection::MagicRef)?;
                0
            }
            DescriptorRecordKind::ResidentFun => {
                // SAFETY: checked concrete-record premise.
                let descriptor = unsafe { &*record.cast::<ResidentFunDescriptor>().as_ptr() };
                descriptor.validate_marker(source.marker())?;
                descriptor.children.len()
            }
            DescriptorRecordKind::ResidentFlatMap => {
                // SAFETY: checked concrete-record premise.
                let descriptor = unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() };
                descriptor.validate()?;
                descriptor.children.len()
            }
            DescriptorRecordKind::HamtMap => {
                // SAFETY: checked record kind and extent select this complete
                // detached store edge.
                let descriptor = unsafe { &*record.cast::<HamtDescriptor>().as_ptr() };
                descriptor
                    .validate_vm(source.marker())
                    .map_err(DescriptorPayloadRejection::HamtMap)?;
                // Store payload adds no B5 worklist entries. The reachable
                // trace validates its census and folds the binary charge.
                0
            }
            DescriptorRecordKind::ResidentMapOrigin => {
                // SAFETY: checked record kind and extent select this complete
                // private origin descriptor.
                let descriptor = unsafe { &*record.cast::<ResidentMapOriginDescriptor>().as_ptr() };
                descriptor.children.len()
            }
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: checked concrete-record premise.
                unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() }
                    .validate_process_ownership()?;
                0
            }
            DescriptorRecordKind::ResidentMatchContext => {
                // SAFETY: checked concrete-record premise.
                unsafe { &*record.cast::<ResidentMatchContextDescriptor>().as_ptr() }
                    .validate_cursor()
                    .map_err(DescriptorPayloadRejection::MatchContext)?;
                1
            }
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: checked concrete-record premise.
                let descriptor =
                    unsafe { &*record.cast::<ResidentNativeRecordDescriptor>().as_ptr() };
                descriptor.validate()?;
                descriptor.children.len()
            }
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

fn mark_reachable_binary_lease(
    lease: ValidatedBinaryLease,
    descriptor_visited: &mut [u8],
    report: &mut B5BinaryVHeapScan,
    young_survivors: &mut B5BinaryVHeapScan,
) -> Result<(), B5RelocationRejection> {
    let visited = descriptor_visited
        .get_mut(lease.slot_index)
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    if std::mem::replace(visited, 1) != 0 {
        return Ok(());
    }
    if lease.borrowed_immutable {
        return Ok(());
    }
    fold_binary_lease_charge(lease.generation, lease.retained_words, 1, report)?;
    if lease.age == HeapObjectAge::Survivor {
        fold_binary_lease_charge(
            BinaryLeaseGeneration::Young,
            lease.retained_words,
            1,
            young_survivors,
        )?;
    }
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

fn initialize_direct_words(
    draft: &mut B5Draft,
    space: DirectSpace,
    words: &[ObjectStorageWord],
    capacity: usize,
    faults: &FaultSelector,
) -> Result<(), B5BuildRejection> {
    let offset = match space {
        DirectSpace::Young => draft.plan.young_words_offset,
        DirectSpace::Old => draft.plan.old_words_offset,
    };
    let Some(offset) = offset else {
        debug_assert!(words.is_empty());
        return Ok(());
    };
    for index in 0..capacity {
        let word = words
            .get(index)
            .copied()
            .unwrap_or_else(ObjectStorageWord::uninitialized);
        // SAFETY: the checked section layout reserves this aligned word and
        // the prefix ledger ensures it is initialized exactly once.
        unsafe {
            draft
                .base()
                .as_ptr()
                .add(offset)
                .cast::<ObjectStorageWord>()
                .add(index)
                .write(word);
        }
        match space {
            DirectSpace::Young => draft.young_words_initialized += 1,
            DirectSpace::Old => draft.old_words_initialized += 1,
        }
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

fn initialize_start_bytes(
    draft: &mut B5Draft,
    space: DirectSpace,
    starts: &[DirectStartShape],
    faults: &FaultSelector,
) -> Result<(), B5BuildRejection> {
    let (offset, byte_len) = match space {
        DirectSpace::Young => (draft.plan.young_starts_offset, draft.plan.young_start_bytes),
        DirectSpace::Old => (draft.plan.old_starts_offset, draft.plan.old_start_bytes),
    };
    let Some(offset) = offset else {
        debug_assert!(starts.is_empty());
        return Ok(());
    };
    for byte_index in 0..byte_len {
        let mut packed = 0_u8;
        for within_byte in 0..STARTS_PER_BYTE {
            let index = byte_index * STARTS_PER_BYTE + within_byte;
            let shape = starts
                .get(index)
                .copied()
                .unwrap_or(DirectStartShape::Vacant);
            packed |= (shape as u8) << (within_byte * START_BITS);
        }
        // SAFETY: the checked byte section reserves this exact prefix byte.
        unsafe { draft.base().as_ptr().add(offset + byte_index).write(packed) };
        match space {
            DirectSpace::Young => draft.young_start_bytes_initialized += 1,
            DirectSpace::Old => draft.old_start_bytes_initialized += 1,
        }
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

fn read_start_metadata(
    base: NonNull<u8>,
    starts_offset: usize,
    start_bytes: usize,
    index: usize,
) -> Result<DirectStartMetadata, B5ProjectionRejection> {
    let byte_index = index / STARTS_PER_BYTE;
    if byte_index >= start_bytes {
        return Err(B5ProjectionRejection::AllocationExtentMismatch);
    }
    // SAFETY: the packed-byte index is within the validated section, and the
    // pointer is derived from the live allocation base.
    let packed = unsafe { base.as_ptr().add(starts_offset + byte_index).read() };
    let shift = (index % STARTS_PER_BYTE) * START_BITS;
    DirectStartMetadata::from_bits((packed >> shift) & 0b1111)
}

fn read_start_shape(
    base: NonNull<u8>,
    starts_offset: usize,
    start_bytes: usize,
    index: usize,
) -> Result<DirectStartShape, B5ProjectionRejection> {
    read_start_metadata(base, starts_offset, start_bytes, index).map(|start| start.shape)
}

fn read_canonical_descriptor(
    base: NonNull<u8>,
    allocation: Layout,
) -> Result<CanonicalDescriptor, B5ProjectionRejection> {
    if allocation.size() == size_of::<B5Header>() {
        return Err(B5ProjectionRejection::EmptyOwner);
    }
    let (_, offset) = Layout::new::<B5Header>()
        .extend(Layout::new::<CanonicalDescriptor>())
        .map_err(|_| B5ProjectionRejection::AllocationExtentMismatch)?;
    validate_record_extent(
        offset,
        Layout::new::<CanonicalDescriptor>(),
        allocation.size(),
    )?;
    // SAFETY: the inhabited allocation has a validated descriptor extent at
    // the checked offset, derived from the live base.
    let descriptor = unsafe {
        base.as_ptr()
            .add(offset)
            .cast::<CanonicalDescriptor>()
            .read()
    };
    validate_canonical_descriptor(descriptor)?;
    Ok(descriptor)
}

fn validate_record_extent(
    offset: usize,
    record: Layout,
    allocation_size: usize,
) -> Result<(), DescriptorControlRejection> {
    if !offset.is_multiple_of(record.align()) {
        return Err(DescriptorControlRejection::UnalignedRecordOffset(offset));
    }
    let end = offset
        .checked_add(record.size())
        .ok_or(DescriptorControlRejection::RecordOffsetOverflow)?;
    if end > allocation_size {
        return Err(DescriptorControlRejection::RecordExtentOutOfBounds);
    }
    Ok(())
}

fn write_resident_descriptor_record(
    draft: &mut B5Draft,
    index: usize,
    record: ResidentDescriptorInput,
) -> Result<DescriptorRecordPlan, B5BuildRejection> {
    if index != draft.descriptor_records_initialized {
        return Err(B5BuildRejection::InvalidAllocationLayout);
    }
    let plan = *draft
        .plan
        .records
        .get(index)
        .ok_or(B5BuildRejection::MissingDescriptorInput)?;
    write_resident_descriptor_record_at(draft.base(), draft.layout, plan, record)?;
    draft.descriptor_records_initialized += 1;
    Ok(plan)
}

/// Initialize one checked vacant typed record in an unpublished extent.
/// The caller owns its exact initialized-prefix ledger and publishes it only
/// after every physical write completes.
fn write_resident_descriptor_record_at(
    base: NonNull<u8>,
    allocation: Layout,
    plan: DescriptorRecordPlan,
    record: ResidentDescriptorInput,
) -> Result<(), B5BuildRejection> {
    if plan.kind != record.kind() {
        return Err(B5BuildRejection::MissingDescriptorInput);
    }
    validate_record_extent(plan.offset, plan.kind.layout(), allocation.size())?;
    match record {
        ResidentDescriptorInput::BigInt(record) => {
            // SAFETY: caller validated the concrete kind, exact offset,
            // alignment, extent, and one-time initialization.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentBigIntDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::Float(record) => {
            // SAFETY: same checked concrete-record premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentFloatDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::Ref(record) => {
            // SAFETY: same checked concrete-record premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentRefDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::MagicRef(record) => {
            let record = record.into_inner();
            // SAFETY: same checked concrete-record premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentMagicRefDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::Fun(record) => {
            // SAFETY: same checked concrete-record premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentFunDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::Port(record) => {
            // SAFETY: same checked concrete-record premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentPortDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::Resource(record) => {
            let record = record.into_inner();
            // SAFETY: same checked concrete-record premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentResourceDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::Pid(record) => {
            // SAFETY: same checked concrete-record premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentPidDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::FlatMap(record) => {
            // SAFETY: caller validated the concrete kind, exact offset,
            // alignment, extent, and one-time initialization.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentFlatMapDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::MapOrigin(record) => {
            // SAFETY: caller validated the private origin kind, exact offset,
            // alignment, extent, and one-time initialization.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentMapOriginDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::BinaryLease(record) => {
            // SAFETY: caller validated the concrete kind, exact offset,
            // alignment, extent, and one-time initialization.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentBinaryLeaseDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::MatchContext(record) => {
            // SAFETY: same checked concrete-record premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentMatchContextDescriptor>()
                    .write(record);
            }
        }
        ResidentDescriptorInput::NativeRecord(record) => {
            // SAFETY: caller validated the concrete kind, exact offset,
            // alignment, extent, and one-time initialization.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentNativeRecordDescriptor>()
                    .write(record);
            }
        }
    }
    Ok(())
}

fn write_hamt_descriptor_record(
    base: NonNull<u8>,
    allocation: Layout,
    plan: DescriptorRecordPlan,
    record: HamtDescriptor,
) -> Result<(), B5BuildRejection> {
    if plan.kind != DescriptorRecordKind::HamtMap {
        return Err(B5BuildRejection::MissingDescriptorInput);
    }
    validate_record_extent(
        plan.offset,
        DescriptorRecordKind::HamtMap.layout(),
        allocation.size(),
    )?;
    // SAFETY: caller validated the HamtMap kind, exact offset, alignment,
    // extent, and one-time initialization.
    unsafe {
        base.as_ptr()
            .add(plan.offset)
            .cast::<HamtDescriptor>()
            .write(record);
    }
    Ok(())
}

unsafe fn drop_descriptor_record(base: NonNull<u8>, plan: DescriptorRecordPlan) {
    match plan.kind {
        DescriptorRecordKind::ResidentBigInt => {
            // SAFETY: caller's exact initialized prefix proves this concrete
            // value remains live at the checked record start.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentBigIntDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentFloat => {
            // SAFETY: same exact initialized-prefix premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentFloatDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentRef => {
            // SAFETY: same exact initialized-prefix premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentRefDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentMagicRef => {
            // SAFETY: same exact initialized-prefix premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentMagicRefDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentFun => {
            // SAFETY: same exact initialized-prefix premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentFunDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentPort => {
            // SAFETY: same exact initialized-prefix premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentPortDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentResource => {
            // SAFETY: same exact initialized-prefix premise. Dropping the
            // descriptor releases the Arc edge naturally and never calls the
            // explicit ResourceRef close operation.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentResourceDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentPid => {
            // SAFETY: same exact initialized-prefix premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentPidDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentFlatMap => {
            // SAFETY: caller's exact initialized prefix proves this concrete
            // value remains live at the checked record start.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentFlatMapDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::HamtMap => {
            // SAFETY: caller's exact initialized prefix proves this detached
            // owner edge remains live at the checked record start.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<HamtDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentMapOrigin => {
            // SAFETY: caller's exact initialized prefix proves this private
            // origin value remains live at the checked record start.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentMapOriginDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentBinaryLease => {
            // SAFETY: caller's exact initialized prefix proves this concrete
            // lease remains live at the checked record start.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentBinaryLeaseDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentMatchContext => {
            // SAFETY: same exact initialized-prefix premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentMatchContextDescriptor>()
                    .drop_in_place();
            }
        }
        DescriptorRecordKind::ResidentNativeRecord => {
            // SAFETY: caller's exact initialized prefix proves this concrete
            // value remains live at the checked record start.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentNativeRecordDescriptor>()
                    .drop_in_place();
            }
        }
    }
    #[cfg(test)]
    {
        update_test_lifecycle(|snapshot| snapshot.initialized_records_dropped += 1);
        let payload_drops = DRAFT_RECORD_DROP_PANIC.with(|selected| {
            let mut selected = selected.borrow_mut();
            match selected.as_ref() {
                Some((kind, _)) if *kind == plan.kind => selected.take().map(|(_, drops)| drops),
                _ => None,
            }
        });
        if let Some(drops) = payload_drops {
            std::panic::panic_any(DraftRecordDropPanicPayload { drops });
        }
    }
}

impl B5RetirementGuard {
    fn new(handle: B5Handle, plan: B5RetirementPlan) -> Self {
        Self {
            handle,
            plan,
            next_record: 0,
            header_pending: true,
            allocation_pending: true,
            first_incident: None,
        }
    }

    fn record_incident(
        &mut self,
        incident: B5RetirementIncident,
        payload: Box<dyn std::any::Any + Send>,
    ) {
        self.first_incident.get_or_insert(incident);
        core::mem::forget(payload);
    }

    fn drain(&mut self) {
        while self.next_record < self.plan.cold_len {
            let index = self.next_record;
            // SAFETY: `prevalidate` read every slot below `cold_len` through
            // `read_slot_raw` at `cold_slots_offset` within the allocation, and
            // `index < cold_len`. The directory is immutable, and the slot is
            // `Copy`, so this read yields the slot that validation checked.
            let slot = unsafe {
                self.plan
                    .base
                    .as_ptr()
                    .add(self.plan.cold_slots_offset)
                    .cast::<ColdDescriptorSlot>()
                    .add(index)
                    .read()
            };
            let kind = slot.locator.trusted_kind();
            let offset = slot.locator.trusted_byte_offset();
            self.next_record += 1;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: `offset` is the record's stored locator offset.
                // `B5RetirementPlan::prevalidate` (and the live-source open it
                // mirrors) decoded this same slot and checked that offset equal
                // to the one `Layout::extend` yields for `kind` after the
                // preceding records, within the allocation extent. The
                // directory is immutable while retiring, so the (kind, offset)
                // pair still names an initialized record of that kind, and
                // `next_record` advanced before this call so it drops once.
                unsafe {
                    drop_descriptor_record(self.plan.base, DescriptorRecordPlan { kind, offset });
                }
            }));
            if let Err(payload) = result {
                self.record_incident(B5RetirementIncident::Descriptor(index), payload);
            }
        }
        if self.header_pending {
            self.header_pending = false;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: every record cursor advanced before its destructor;
                // the initialized leading header remains and retires once.
                unsafe { self.handle.0.as_ptr().drop_in_place() };
            }));
            if let Err(payload) = result {
                self.record_incident(B5RetirementIncident::Header, payload);
            }
        }
        if self.allocation_pending {
            self.allocation_pending = false;
            // SAFETY: the plan retains the independently prevalidated layout,
            // and all initialized owners have reached a terminal attempt.
            unsafe { dealloc(self.plan.base.as_ptr(), self.plan.allocation) };
            #[cfg(test)]
            update_test_lifecycle(|snapshot| snapshot.deallocations += 1);
        }
    }

    fn finish(mut self) -> Option<B5RetirementIncident> {
        self.drain();
        self.first_incident
    }
}

impl Drop for B5RetirementGuard {
    fn drop(&mut self) {
        self.drain();
    }
}

#[cfg(test)]
mod tests;
