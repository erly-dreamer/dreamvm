//! Canonical coallocated B5 RegionSet storage.
//!
//! This private module owns the raw allocation and destruction mechanics that
//! ADR 0049 selects for `RegionSetOwner`. It remains unreachable from
//! `ProcessHeap`: the only cross-crate constructor lends one empty owner inside
//! a higher-ranked migration callback.
//! The packet closes fresh allocation, checked spare capacity, qualified
//! cold-record projection, stopped growth and relocation for tuple, cons, and
//! the exact typed big-int, float, ref, Fun, port, pid, flat-map, and native-record
//! resident descriptor subset, plus the detached `PersistentMapStore` HAMT
//! record, immutable binary owners over every current storage form, windows,
//! and match contexts. It also closes
//! pre-swap rollback, stopped full-reachability collection, and terminal
//! teardown for that admitted graph. An inactive private transaction also
//! copies the portable-immediate, tuple, cons, flat-map, topology-neutral raw-HAMT
//! pair, finite-float,
//! canonical-bignum, VM-local Ref/Port/Pid, dormant Fun, self-describing NativeRecord,
//! Binary/BitBinary, Resource, and MagicRef Fragment cohort into B5 and
//! rewrites its supplied roots. Flat-map and raw-HAMT pair carriers of every
//! checked size become one `ResidentFlatMapDescriptor` with canonical-at-build
//! children; stopped relocation preserves that historical tag and exact child
//! order. The production `HamtMapStorage` source-node adapter remains open.
//! This module deliberately does not claim attachment, unrestricted fresh graph
//! admission, or complete term-family coverage.

#![allow(
    dead_code,
    reason = "the B5 owner remains private until the atomic holder cutover"
)]

mod fragment_copy;

use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::num::NonZeroU64;
use core::ptr::NonNull;
use std::alloc::{Layout, alloc, dealloc};
#[cfg(test)]
use std::cell::Cell;
use std::num::NonZeroU32;
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;

#[cfg(test)]
use crate::NativeResourceBinaryLease;
use crate::binary_storage::{BinaryOwnerLease, BinaryOwnerLeaseRejection, BinaryStorage};
use crate::{
    AtomIndex, FunKind, MagicPayload, MigrationTermFamily, OwnerDescriptorFamilyCode, Pid, Port,
    Ref, ResourceRef,
};

use super::{
    RegionRootLocus, RegionRootScanIdentity, RegionRootValidationRejection,
    RegionSetOwnerBuildRejection,
};

#[cfg(test)]
use self::fragment_copy::FragmentCopyPlanningReport;
use self::fragment_copy::{
    FragmentCopyPlacement, FragmentCopyPlan, FragmentHeapCopyFaultPoint,
    FragmentHeapCopyFaultSelector, FragmentHeapCopyRejection, PreparedFragmentDescriptor,
};
use super::super::fragment_lifecycle::{
    FragmentHeapCopyAdmissionFailure, FragmentHeapCopyAdmissionRejection, FragmentHeapCopySource,
    FragmentHeapCopyTransferFailure, FragmentHeapCopyTransferRejection, FragmentHeapCopyTransit,
    SealedUniqueFragment, UniqueFragmentTransferRejection,
};
#[cfg(test)]
use super::super::fragment_lifecycle::{
    arm_fragment_heap_copy_admission_panic_for_test,
    arm_fragment_heap_copy_rejection_panic_for_test, arm_fragment_heap_copy_retire_panic_for_test,
    arm_fragment_heap_copy_transfer_panic_for_test,
};
use super::super::persistent_map_store::{
    PersistentMapCensusScratchReport, PersistentMapExternalLeaseObservation,
    PersistentMapObservation, PersistentMapRejection, PersistentMapStore,
};
#[cfg(test)]
use super::super::persistent_map_store::{
    PersistentMapFault, arm_fault as arm_persistent_map_fault, arm_semantic_reserve_fault,
    clear_semantic_reserve_fault,
};
use super::super::structural_fragment::{FragmentProjectionRejection, ResolvedFragmentRoot};
#[cfg(test)]
use super::super::term_domain::FragmentHeapCopyBindingRejection;
use super::super::term_domain::{
    FragmentHeapCopyDestination, PublicationTargetMarker, SchedulerTermLease,
    TermDomainClockRejection,
};
use super::super::{
    BINARY_WINDOW_INLINE, BINARY_WINDOW_LEASED, DecodedExecutionWord, DecodedFragmentStorageWord,
    DirectKind, DirectReference, ExecutionWord, ExecutionWordError, ExternalKind,
    ExternalReference, MAX_EXECUTION_EXTERNAL_OWNER_SLOT, MAX_PROCESS_HEAP_WORDS, ObjectKind,
    ObjectStorageControl, ObjectStorageWord, RegionOwnerGeneration, TermScopeEpoch,
};

const B5_FORMAT_TAG: u64 = 0b001;
const B5_FORMAT_TAG_MASK: u64 = 0b111;
const DESCRIPTOR_KIND_SHIFT: u32 = 56;
const DESCRIPTOR_WORD_OFFSET_MASK: u64 = (1_u64 << DESCRIPTOR_KIND_SHIFT) - 1;
const STARTS_PER_BYTE: usize = 4;
const BINARY_INLINE_BITS_LIMIT: u64 = 512;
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

/// The third nonzero, nonwrapping clock in the 5b RegionSet contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
/// retain their already-validated node-incarnation lease unchanged.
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
#[cfg(test)]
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
    generation: BinaryLeaseGeneration,
}

impl ResidentBinaryLeaseDescriptor {
    fn from_validated_owner(generation: BinaryLeaseGeneration, owner: BinaryOwnerLease) -> Self {
        Self { owner, generation }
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
        Ok(Self { owner, generation })
    }

    fn validate(&self) -> Result<(), BinaryOwnerLeaseRejection> {
        self.owner.validate()?;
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

    fn retained_words(&self) -> usize {
        self.owner.retained_byte_charge() / BEAM_WORD_BYTES
    }
}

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
    bit_position: u64,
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
            bit_position,
            bit_end,
        };
        descriptor
            .validate_cursor()
            .map_err(DescriptorInputRejection::MatchContext)?;
        Ok(descriptor)
    }

    fn validate_cursor(&self) -> Result<(), MatchContextPayloadRejection> {
        if self.bit_position > self.bit_end {
            return Err(MatchContextPayloadRejection::CursorPastEnd);
        }
        Ok(())
    }
}

/// Physical order retained by a resident flat map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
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

/// Detached immutable HAMT owner selected by `persistent-map-store-v1`.
///
/// The raw B5 record owns exactly one strong edge to the already-validated
/// store. It has no resident execution-word children and relocation clones
/// only this edge, never the store value or its HAMT nodes. Fresh descriptors
/// start Young; stopped relocation and collection preserve the owner-local
/// binary-lease generation carried by the record.
#[repr(C)]
struct HamtDescriptor {
    store: Arc<PersistentMapStore>,
    generation: BinaryLeaseGeneration,
}

impl HamtDescriptor {
    fn fresh(store: Arc<PersistentMapStore>) -> Self {
        Self {
            store,
            generation: BinaryLeaseGeneration::Young,
        }
    }

    fn relocated(store: Arc<PersistentMapStore>, generation: BinaryLeaseGeneration) -> Self {
        Self { store, generation }
    }

    #[cfg(test)]
    fn with_generation_for_test(
        store: Arc<PersistentMapStore>,
        generation: BinaryLeaseGeneration,
    ) -> Self {
        Self::relocated(store, generation)
    }

    fn validate_vm(&self, marker: &PublicationTargetMarker) -> Result<(), HamtDescriptorRejection> {
        if marker.belongs_to_vm(self.store.vm_domain()) {
            Ok(())
        } else {
            Err(HamtDescriptorRejection::ForeignVm)
        }
    }

    fn observe(&self) -> Result<HamtDescriptorObservation, PersistentMapRejection> {
        let census = self.store.external_lease_census()?;
        Ok(HamtDescriptorObservation {
            descriptor_record_bytes: size_of::<Self>(),
            binary_lease_generation: self.generation,
            store_arc_edges: 1,
            store_allocations: 1,
            known_store_payload_bytes: size_of::<PersistentMapStore>(),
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HamtDescriptorObservation {
    descriptor_record_bytes: usize,
    binary_lease_generation: BinaryLeaseGeneration,
    store_arc_edges: usize,
    store_allocations: usize,
    known_store_payload_bytes: usize,
    arc_header_bytes_unavailable: bool,
    allocator_header_bytes_unavailable: bool,
    rss_unavailable: bool,
    store: PersistentMapObservation,
    binary_leases: PersistentMapExternalLeaseObservation,
    binary_lease_census_scratch: PersistentMapCensusScratchReport,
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
            Self::BinaryLease(_) => DescriptorRecordKind::ResidentBinaryLease,
            Self::MatchContext(_) => DescriptorRecordKind::ResidentMatchContext,
            Self::NativeRecord(_) => DescriptorRecordKind::ResidentNativeRecord,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    ResidentMatchContext = 0x8e,
    ResidentNativeRecord = 0x8f,
}

impl DescriptorRecordKind {
    const ALL: [Self; 13] = [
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
        Self::ResidentMatchContext,
        Self::ResidentNativeRecord,
    ];

    const fn code(self) -> u8 {
        self as u8
    }

    fn from_code(code: u8) -> Result<Self, DescriptorControlRejection> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.code() == code)
            .ok_or(DescriptorControlRejection::UnknownRecordKind(code))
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

const fn b5_family_admission(family: MigrationTermFamily) -> B5FamilyAdmission {
    match family {
        MigrationTermFamily::Immediate => B5FamilyAdmission::Immediate,
        MigrationTermFamily::Cons => B5FamilyAdmission::DirectCons,
        MigrationTermFamily::BigInt => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentBigInt)
        }
        MigrationTermFamily::Float => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFloat)
        }
        MigrationTermFamily::Ref => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentRef)
        }
        MigrationTermFamily::MagicRef => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentMagicRef)
        }
        MigrationTermFamily::Fun => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFun)
        }
        MigrationTermFamily::Port => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPort)
        }
        MigrationTermFamily::Resource => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentResource)
        }
        MigrationTermFamily::Pid => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPid)
        }
        MigrationTermFamily::Tuple => B5FamilyAdmission::DirectTuple,
        MigrationTermFamily::FlatMap => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFlatMap)
        }
        MigrationTermFamily::HamtMap => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFlatMap)
        }
        MigrationTermFamily::Binary | MigrationTermFamily::BitBinary => {
            B5FamilyAdmission::DirectBinaryWindow
        }
        MigrationTermFamily::MatchContext => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentMatchContext)
        }
        MigrationTermFamily::NativeRecord => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentNativeRecord)
        }
    }
}

const fn object_family(kind: ObjectKind) -> MigrationTermFamily {
    match kind {
        ObjectKind::Tuple => MigrationTermFamily::Tuple,
        ObjectKind::Float => MigrationTermFamily::Float,
        ObjectKind::BigInt => MigrationTermFamily::BigInt,
        ObjectKind::Ref => MigrationTermFamily::Ref,
        ObjectKind::MagicRef => MigrationTermFamily::MagicRef,
        ObjectKind::Fun => MigrationTermFamily::Fun,
        ObjectKind::Port => MigrationTermFamily::Port,
        ObjectKind::Resource => MigrationTermFamily::Resource,
        ObjectKind::Pid => MigrationTermFamily::Pid,
        ObjectKind::FlatMap => MigrationTermFamily::FlatMap,
        ObjectKind::HamtMap => MigrationTermFamily::HamtMap,
        ObjectKind::Binary => MigrationTermFamily::Binary,
        ObjectKind::BitBinary => MigrationTermFamily::BitBinary,
        ObjectKind::MatchContext => MigrationTermFamily::MatchContext,
        ObjectKind::NativeRecord => MigrationTermFamily::NativeRecord,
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

    fn trusted_kind(self) -> DescriptorRecordKind {
        let raw = self.0.get();
        let code = (raw >> DESCRIPTOR_KIND_SHIFT) as u8;
        match code {
            0x81 => DescriptorRecordKind::ResidentBigInt,
            0x82 => DescriptorRecordKind::ResidentFloat,
            0x83 => DescriptorRecordKind::ResidentRef,
            0x84 => DescriptorRecordKind::ResidentMagicRef,
            0x85 => DescriptorRecordKind::ResidentFun,
            0x86 => DescriptorRecordKind::ResidentPort,
            0x87 => DescriptorRecordKind::ResidentResource,
            0x88 => DescriptorRecordKind::ResidentPid,
            0x8a => DescriptorRecordKind::ResidentFlatMap,
            0x8b => DescriptorRecordKind::HamtMap,
            0x8c => DescriptorRecordKind::ResidentBinaryLease,
            0x8e => DescriptorRecordKind::ResidentMatchContext,
            0x8f => DescriptorRecordKind::ResidentNativeRecord,
            _ => unreachable!("a published B5 slot retains its validated record kind"),
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct ColdDescriptorSlot {
    generation: DescriptorSlotGeneration,
    locator: PackedDescriptorRecordLocator,
}

const _: () = {
    assert!(DescriptorRecordKind::ResidentBigInt as u8 == OwnerDescriptorFamilyCode::BigInt as u8);
    assert!(DescriptorRecordKind::ResidentFloat as u8 == OwnerDescriptorFamilyCode::Float as u8);
    assert!(DescriptorRecordKind::ResidentRef as u8 == OwnerDescriptorFamilyCode::Ref as u8);
    assert!(
        DescriptorRecordKind::ResidentMagicRef as u8 == OwnerDescriptorFamilyCode::MagicRef as u8
    );
    assert!(DescriptorRecordKind::ResidentFun as u8 == OwnerDescriptorFamilyCode::Fun as u8);
    assert!(DescriptorRecordKind::ResidentPort as u8 == OwnerDescriptorFamilyCode::Port as u8);
    assert!(
        DescriptorRecordKind::ResidentResource as u8 == OwnerDescriptorFamilyCode::Resource as u8
    );
    assert!(DescriptorRecordKind::ResidentPid as u8 == OwnerDescriptorFamilyCode::Pid as u8);
    assert!(
        DescriptorRecordKind::ResidentFlatMap as u8 == OwnerDescriptorFamilyCode::FlatMap as u8
    );
    assert!(DescriptorRecordKind::HamtMap as u8 == OwnerDescriptorFamilyCode::HamtMap as u8);
    assert!(
        DescriptorRecordKind::ResidentBinaryLease as u8 == OwnerDescriptorFamilyCode::Binary as u8
    );
    assert!(
        DescriptorRecordKind::ResidentMatchContext as u8
            == OwnerDescriptorFamilyCode::MatchContext as u8
    );
    assert!(
        DescriptorRecordKind::ResidentNativeRecord as u8
            == OwnerDescriptorFamilyCode::NativeRecord as u8
    );
    assert!(size_of::<DescriptorSlotGeneration>() == 8);
    assert!(size_of::<PackedDescriptorRecordLocator>() == 8);
    assert!(size_of::<ColdDescriptorSlot>() == 16);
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
    assert!(size_of::<HamtDescriptor>() == 16);
    assert!(align_of::<HamtDescriptor>() == 8);
    assert!(size_of::<ResidentBinaryLeaseDescriptor>() == 32);
    assert!(size_of::<ResidentMatchContextDescriptor>() == 24);
    assert!(size_of::<ResidentNativeRecordDescriptor>() == 88);
};

/// Plain logical geometry retained in every inhabited B5 allocation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
struct CanonicalDescriptor {
    young_len: usize,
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

/// The exact 32-byte header selected by ADR 0049.
#[repr(C)]
struct B5Header {
    marker: PublicationTargetMarker,
    layout_format: LayoutFormatWord,
}

const _: () = {
    assert!(size_of::<PublicationTargetMarker>() == 24);
    assert!(align_of::<PublicationTargetMarker>() == 8);
    assert!(size_of::<B5Header>() == 32);
    assert!(align_of::<B5Header>() == 8);
    assert!(size_of::<CanonicalDescriptor>() == 48);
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

struct B5RelocationSuccess {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    report: B5RelocationReport,
    retirement_incident: Option<B5RetirementIncident>,
}

struct B5RelocationFailure {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    rejection: B5RelocationRejection,
}

struct FragmentHeapCopySuccess {
    owner: RegionSetOwner,
    existing_roots: Box<[ExecutionWord]>,
    exported_roots: Box<[ExecutionWord]>,
    retirement_incident: Option<B5RetirementIncident>,
}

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

struct B5CollectionSuccess {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    report: B5CollectionReport,
    retirement_incident: Option<B5RetirementIncident>,
}

struct B5CollectionFailure {
    owner: RegionSetOwner,
    roots: Box<[ExecutionWord]>,
    rejection: B5RelocationRejection,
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
}

/// Exact reachable BinRef-equivalent totals produced by the private B5
/// scanner. This is a reusable input to the later ProcessHeap holder cut; it
/// is not wired to the legacy production counters in this precursor packet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct B5BinaryVHeapScan {
    young_words: usize,
    old_words: usize,
    young_leases: usize,
    old_leases: usize,
}

struct B5Reachability {
    young_object_starts: Vec<u8>,
    old_object_starts: Vec<u8>,
    descriptors: Vec<u8>,
    binary_vheap: B5BinaryVHeapScan,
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
    retirement: B5RetirementPlan,
}

#[derive(Clone, Copy)]
struct B5RetirementPlan {
    base: NonNull<u8>,
    allocation: Layout,
    cold_len: usize,
    cold_slots_offset: usize,
    first_record_offset: usize,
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
    next_record_offset: usize,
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
                first_record_offset: allocation.size(),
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
        if record_layout.pad_to_align() != allocation {
            return Err(B5ProjectionRejection::AllocationExtentMismatch.into());
        }
        Ok(Self {
            base,
            allocation,
            cold_len: descriptor.cold_len,
            cold_slots_offset: direct.cold_slots_offset,
            first_record_offset: direct.through_cold_slots.size(),
        })
    }
}

const COLLECTION_UNMAPPED: usize = usize::MAX;

struct DirectCollectionPlan {
    destination_by_source_start: Vec<usize>,
    destination_starts: Vec<DirectStartShape>,
    live_words: usize,
    live_objects: usize,
}

struct ColdCollectionPlan {
    destination_by_source_slot: Vec<usize>,
    destination_generations: Vec<DescriptorSlotGeneration>,
    record_kinds: Vec<DescriptorRecordKind>,
}

struct B5CollectionPlan {
    young: DirectCollectionPlan,
    old: DirectCollectionPlan,
    cold: ColdCollectionPlan,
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
        if let Some(descriptor) = descriptor {
            validate_canonical_descriptor_for_build(descriptor)?;
            if descriptor.cold_len != kinds.len() {
                return Err(B5BuildRejection::MissingDescriptorInput);
            }
        } else if !kinds.is_empty() {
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
    records: Box<[DescriptorRecordPlan]>,
    _owner: PhantomData<&'owner RegionSetOwner>,
}

impl<'owner> LiveB5Source<'owner> {
    fn open(owner: &'owner RegionSetOwner) -> Result<Self, B5RelocationRejection> {
        let (base, allocation) = owner.live_base_and_layout()?;
        if allocation.size() == size_of::<B5Header>() {
            return Ok(Self {
                base,
                allocation,
                descriptor: CanonicalDescriptor::default(),
                direct: DirectLayout::reconstruct(CanonicalDescriptor::default())?,
                records: Box::new([]),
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
        if record_layout.pad_to_align() != allocation {
            return Err(B5ProjectionRejection::AllocationExtentMismatch.into());
        }

        Ok(Self {
            base,
            allocation,
            descriptor,
            direct,
            records: finish_exact_box(records, descriptor.cold_len)
                .map_err(|_| B5BuildRejection::AllocationFailure)?,
            _owner: PhantomData,
        })
    }

    fn record_kinds(&self) -> impl ExactSizeIterator<Item = DescriptorRecordKind> + '_ {
        self.records.iter().map(|record| record.kind)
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
            first_record_offset: self.direct.through_cold_slots.size(),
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
        let byte_offset = offset
            .checked_add(
                index
                    .checked_mul(size_of::<ObjectStorageWord>())
                    .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?,
            )
            .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
        validate_record_extent(
            byte_offset,
            Layout::new::<ObjectStorageWord>(),
            self.allocation.size(),
        )?;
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

    fn start(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> Result<DirectStartShape, B5RelocationRejection> {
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
        read_start_shape(self.base, offset, bytes, index).map_err(Into::into)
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

    fn record_pointer(
        &self,
        index: usize,
    ) -> Result<(ColdDescriptorSlot, DescriptorRecordPlan, NonNull<u8>), B5RelocationRejection>
    {
        let slot = self.slot(index)?;
        let plan = *self
            .records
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
        // SAFETY: `open` validated the exact concrete record extent and this
        // pointer derives from the still-live allocation base.
        let pointer = unsafe { NonNull::new_unchecked(self.base.as_ptr().add(plan.offset)) };
        Ok((slot, plan, pointer))
    }

    fn direct_coordinate(
        &self,
        reference: DirectReference,
        location: RelocationWordLocation,
    ) -> Result<(DirectSpace, usize, DirectKind), B5RelocationRejection> {
        let address = usize::try_from(reference.address())
            .map_err(|_| B5RelocationRejection::DirectOutsideOwner { location })?;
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
            let first = self
                .base
                .as_ptr()
                .addr()
                .checked_add(words_offset)
                .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
            let bytes = capacity
                .checked_mul(size_of::<ObjectStorageWord>())
                .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
            let section_end = words_offset
                .checked_add(bytes)
                .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
            if section_end > self.allocation.size() {
                return Err(B5ProjectionRejection::AllocationExtentMismatch.into());
            }
            let end = first
                .checked_add(bytes)
                .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
            if address < first || address >= end {
                continue;
            }
            let delta = address - first;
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
        let (_, plan, record) = self.record_pointer(index)?;
        match plan.kind {
            DescriptorRecordKind::ResidentBigInt => {
                // SAFETY: the trusted slot kind and exact record plan select
                // the concrete initialized payload.
                unsafe { &*record.cast::<ResidentBigIntDescriptor>().as_ptr() }
                    .validate()
                    .map_err(DescriptorPayloadRejection::BigInt)?;
            }
            DescriptorRecordKind::ResidentFloat => {
                // SAFETY: same trusted concrete-record premise.
                unsafe { &*record.cast::<ResidentFloatDescriptor>().as_ptr() }
                    .validate()
                    .map_err(DescriptorPayloadRejection::Float)?;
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
                unsafe { &*record.cast::<ResidentMagicRefDescriptor>().as_ptr() }
                    .validate_marker(self.marker())
                    .map_err(DescriptorPayloadRejection::MagicRef)?;
            }
            DescriptorRecordKind::ResidentFun => {
                // SAFETY: same trusted concrete-record premise.
                unsafe { &*record.cast::<ResidentFunDescriptor>().as_ptr() }
                    .validate_marker(self.marker())?;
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
                unsafe { &*record.cast::<ResidentFlatMapDescriptor>().as_ptr() }.validate()?;
            }
            DescriptorRecordKind::HamtMap => {
                // SAFETY: the trusted slot kind and exact record plan select
                // this complete detached store edge.
                unsafe { &*record.cast::<HamtDescriptor>().as_ptr() }
                    .validate_vm(self.marker())
                    .map_err(DescriptorPayloadRejection::HamtMap)?;
            }
            DescriptorRecordKind::ResidentBinaryLease => {
                return Err(B5RelocationRejection::BinaryLeaseEscaped { location });
            }
            DescriptorRecordKind::ResidentMatchContext => {
                // SAFETY: the trusted slot kind and exact plan select this
                // complete typed cursor record.
                unsafe { &*record.cast::<ResidentMatchContextDescriptor>().as_ptr() }
                    .validate_cursor()
                    .map_err(DescriptorPayloadRejection::MatchContext)?;
            }
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: the trusted slot kind and exact record plan select
                // the concrete initialized payload.
                unsafe { &*record.cast::<ResidentNativeRecordDescriptor>().as_ptr() }.validate()?;
            }
        }
        Ok(())
    }

    fn validate_binary_window(
        &self,
        space: DirectSpace,
        index: usize,
        header: super::super::ObjectHeader,
    ) -> Result<ValidatedBinaryWindow, B5RelocationRejection> {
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
                Ok(ValidatedBinaryWindow {
                    bit_len,
                    lease: None,
                })
            }
            BINARY_WINDOW_LEASED => {
                if payload_words != 5 {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::WrongPayloadWords,
                    )
                    .into());
                }
                let bit_start = self.word(space, index + 3)?.raw();
                if kind == ObjectKind::Binary && !bit_start.is_multiple_of(8) {
                    return Err(DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::NoncanonicalFamilyLength,
                    )
                    .into());
                }
                let location = RelocationWordLocation::Direct {
                    space,
                    index: index + 4,
                };
                let reference_word =
                    self.word(space, index + 4)?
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
                    NonZeroU64::new(self.word(space, index + 5)?.raw()).ok_or(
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
                lease
                    .validate()
                    .map_err(DescriptorPayloadRejection::BinaryLease)?;
                let lease_bits = lease.owner.accessible_bit_len().ok_or(
                    DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::BitExtentOverflow,
                    ),
                )?;
                if bit_len <= BINARY_INLINE_BITS_LIMIT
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
                Ok(ValidatedBinaryWindow {
                    bit_len,
                    lease: Some(ValidatedBinaryLease {
                        slot_index,
                        retained_words: lease.retained_words(),
                        generation: lease.generation,
                    }),
                })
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
        Ok(())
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
                let destination_index = collection
                    .direct(space)
                    .destination_by_source_start
                    .get(source_index)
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
                    space,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    BinaryLease(BinaryOwnerLeaseRejection),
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
        family: MigrationTermFamily,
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
        | B5RelocationRejection::BinaryLeaseEscaped { .. } => {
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
            contained_resource_retirement_incidents: 0,
            draft_descriptor_retirement_incidents: 0,
            draft_header_retirement_incidents: 0,
        }) };
    static DRAFT_RECORD_DROP_PANIC: std::cell::RefCell<
        Option<(DescriptorRecordKind, Arc<AtomicUsize>)>
    > = const { std::cell::RefCell::new(None) };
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

struct B5Draft {
    base: Option<NonNull<u8>>,
    layout: Layout,
    plan: B5LayoutPlan,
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
    fn begin_fragment_heap_copy(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<
        (
            FragmentHeapCopyDestination,
            super::super::term_domain::FragmentHeapCopyBinding,
        ),
        TermDomainClockRejection,
    > {
        let marker = self
            .publication_marker()
            .map_err(|_| TermDomainClockRejection::DomainMismatch)?;
        Ok((
            marker.fragment_heap_copy_destination(lease)?,
            marker.fragment_heap_copy_binding(lease)?,
        ))
    }

    fn prepare_fragment_heap_copy_transit(
        &self,
        lease: &SchedulerTermLease,
        fragment: SealedUniqueFragment,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransitFailure> {
        let (_, binding) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = fragment.reject_heap_copy_destination(rejection);
                return Err(FragmentHeapCopyTransitFailure {
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        fragment.into_heap_copy_transit(binding).map_err(
            |FragmentHeapCopyTransferFailure {
                 rejection,
                 retirement_panicked,
             }| FragmentHeapCopyTransitFailure {
                rejection: match rejection {
                    FragmentHeapCopyTransferRejection::Transfer(rejection) => {
                        FragmentHeapCopyRejection::Transfer(rejection)
                    }
                    FragmentHeapCopyTransferRejection::AccountingPanicked => {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    }
                },
                retirement_incident: retirement_panicked
                    .then_some(B5RetirementIncident::FragmentSource),
            },
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns the exact B5 owner and root cohort without boxing"
    )]
    fn install_fragment_copy(
        self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
    ) -> Result<FragmentHeapCopySuccess, FragmentHeapCopyFailure> {
        self.install_fragment_copy_inner(
            lease,
            existing_roots,
            transit,
            FragmentHeapCopyFaultSelector::default(),
        )
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "fault injection preserves the exact owner-return transaction shape"
    )]
    fn install_fragment_copy_with_fault(
        self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
        fault: FragmentHeapCopyFaultPoint,
    ) -> Result<FragmentHeapCopySuccess, FragmentHeapCopyFailure> {
        self.install_fragment_copy_inner(
            lease,
            existing_roots,
            transit,
            FragmentHeapCopyFaultSelector::selected(fault),
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns the exact B5 owner and root cohort without boxing"
    )]
    fn install_fragment_copy_inner(
        mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
        copy_faults: FragmentHeapCopyFaultSelector,
    ) -> Result<FragmentHeapCopySuccess, FragmentHeapCopyFailure> {
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.fragment_copy_attempts += 1);
        let (destination, _) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = transit.reject_destination_clock(rejection);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        let source = match transit.into_heap_copy_source(&destination) {
            Ok(source) => source,
            Err(FragmentHeapCopyAdmissionFailure {
                rejection,
                retirement_panicked,
            }) => {
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: FragmentHeapCopyRejection::Admission(rejection),
                    retirement_incident: retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };

        let prepared = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.prepare_fragment_heap_copy(
                lease,
                &destination,
                &existing_roots,
                &source,
                &copy_faults,
            )
        })) {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(rejection)) => {
                let retirement_incident = source
                    .retire_contained()
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection,
                    retirement_incident,
                });
            }
            Err(payload) => {
                core::mem::forget(payload);
                let retirement_incident = source
                    .retire_contained()
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: FragmentHeapCopyRejection::PreparationPanicked,
                    retirement_incident,
                });
            }
        };
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch) {
            drop(prepared);
            let retirement_incident = source
                .retire_contained()
                .then_some(B5RetirementIncident::FragmentSource);
            return Err(FragmentHeapCopyFailure {
                owner: self,
                existing_roots,
                rejection,
                retirement_incident,
            });
        }
        let marker = self
            .publication_marker()
            .expect("a stopped copy retains one live B5 allocation");
        match marker.validate_fragment_heap_copy_destination(&destination, lease) {
            Ok(()) => {}
            Err(rejection) => {
                drop(prepared);
                let retirement_incident = source
                    .retire_contained()
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::Binding(rejection),
                    ),
                    retirement_incident,
                });
            }
        }
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap) {
            drop(prepared);
            let retirement_incident = source
                .retire_contained()
                .then_some(B5RetirementIncident::FragmentSource);
            return Err(FragmentHeapCopyFailure {
                owner: self,
                existing_roots,
                rejection,
                retirement_incident,
            });
        }
        #[cfg(test)]
        if copy_faults.panics_on_source_retirement() {
            arm_fragment_heap_copy_retire_panic_for_test();
        }

        let mut candidate = prepared.candidate;
        let retirement_incident = self.commit_stopped_replacement(
            &mut candidate,
            prepared.retirement,
            "a validated Fragment copy publishes one handle",
        );
        #[cfg(test)]
        update_test_lifecycle(|snapshot| {
            snapshot.fragment_copy_commits += 1;
        });
        let source_incident = source
            .retire_contained()
            .then_some(B5RetirementIncident::FragmentSource);
        let retirement_incident = retirement_incident.or(source_incident);
        Ok(FragmentHeapCopySuccess {
            owner: self,
            existing_roots: prepared.existing_roots,
            exported_roots: prepared.exported_roots,
            retirement_incident,
        })
    }

    pub(super) fn build_empty(
        lease: &SchedulerTermLease,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        Self::build(lease, FreshB5Input::empty()).map_err(map_empty_build_rejection)
    }

    /// Capture the exact non-authoritative identity for one lexical root scan.
    ///
    /// This reads the marker in the live B5 header and does not advance the
    /// term-scope epoch.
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

    /// Shallow-validate one execution root against this exact B5 owner.
    ///
    /// Validation binds the scan identity to the live marker, then checks the
    /// exact direct object start or qualified cold descriptor root. It traces
    /// no child and grants no collection-completion or reuse authority.
    ///
    /// # Errors
    ///
    /// Returns the first identity, structural-word, direct-locus, cold-locus,
    /// or private-storage rejection.
    #[doc(hidden)]
    pub fn shallow_validate_root_word(
        &self,
        identity: &RegionRootScanIdentity,
        word: ExecutionWord,
    ) -> Result<RegionRootLocus, RegionRootValidationRejection> {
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

        let decoded = word.decode().map_err(RegionRootValidationRejection::Word)?;
        match decoded {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => Ok(RegionRootLocus::Immediate),
            DecodedExecutionWord::Direct(reference) => {
                let source = LiveB5Source::open(self).map_err(map_root_storage_rejection)?;
                source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(map_root_storage_rejection)?;
                Ok(RegionRootLocus::Direct)
            }
            DecodedExecutionWord::External(reference) => {
                let source = LiveB5Source::open(self).map_err(map_root_storage_rejection)?;
                source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(map_root_storage_rejection)?;
                Ok(RegionRootLocus::External)
            }
        }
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

    fn build(lease: &SchedulerTermLease, input: FreshB5Input) -> Result<Self, B5BuildRejection> {
        Self::build_inner(lease, input, FaultSelector::default())
    }

    #[cfg(test)]
    fn build_with_fault(
        lease: &SchedulerTermLease,
        input: FreshB5Input,
        fault: BuildFaultPoint,
    ) -> Result<Self, B5BuildRejection> {
        Self::build_inner(lease, input, FaultSelector::selected(fault))
    }

    fn build_inner(
        lease: &SchedulerTermLease,
        mut input: FreshB5Input,
        faults: FaultSelector,
    ) -> Result<Self, B5BuildRejection> {
        input.validate_external_domains(lease)?;
        let plan = B5LayoutPlan::prepare(&input)?;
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
                    // SAFETY: the checked record plan fixes the HamtMap kind,
                    // alignment, extent, and one-time initialization.
                    unsafe { write_hamt_descriptor_record(draft.base(), record_plan, record) };
                    draft.descriptor_records_initialized += 1;
                }
            }
            #[cfg(test)]
            faults.check(BuildFaultPoint::AfterDescriptorRecord(index + 1))?;

            let locator = PackedDescriptorRecordLocator::new(record_plan.kind, record_plan.offset)?;
            let slot = ColdDescriptorSlot {
                generation: DescriptorSlotGeneration::INITIAL,
                locator,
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

    fn grow_stopped(
        self,
        roots: Box<[ExecutionWord]>,
        growth: B5Growth,
    ) -> Result<B5RelocationSuccess, B5RelocationFailure> {
        self.grow_stopped_inner(roots, growth, RelocationFaultSelector::default())
    }

    fn collect_stopped(
        self,
        roots: Box<[ExecutionWord]>,
    ) -> Result<B5CollectionSuccess, B5CollectionFailure> {
        self.collect_stopped_inner(roots, RelocationFaultSelector::default())
    }

    #[cfg(test)]
    fn collect_stopped_with_fault(
        self,
        roots: Box<[ExecutionWord]>,
        fault: RelocationFaultPoint,
    ) -> Result<B5CollectionSuccess, B5CollectionFailure> {
        self.collect_stopped_inner(roots, RelocationFaultSelector::selected(fault))
    }

    fn collect_stopped_inner(
        mut self,
        roots: Box<[ExecutionWord]>,
        faults: RelocationFaultSelector,
    ) -> Result<B5CollectionSuccess, B5CollectionFailure> {
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.relocation_attempts += 1);
        let prepared = match self.prepare_stopped_collection(&roots, &faults) {
            Ok(prepared) => prepared,
            Err(rejection) => {
                return Err(B5CollectionFailure {
                    owner: self,
                    roots,
                    rejection,
                });
            }
        };

        let mut candidate = prepared.candidate;
        let retirement_incident = self.commit_stopped_replacement(
            &mut candidate,
            prepared.retirement,
            "a validated collection candidate publishes one handle",
        );
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.relocation_commits += 1);

        Ok(B5CollectionSuccess {
            owner: self,
            roots: prepared.roots,
            report: prepared.report,
            retirement_incident,
        })
    }

    #[cfg(test)]
    fn grow_stopped_with_fault(
        self,
        roots: Box<[ExecutionWord]>,
        growth: B5Growth,
        fault: RelocationFaultPoint,
    ) -> Result<B5RelocationSuccess, B5RelocationFailure> {
        self.grow_stopped_inner(roots, growth, RelocationFaultSelector::selected(fault))
    }

    fn grow_stopped_inner(
        mut self,
        roots: Box<[ExecutionWord]>,
        growth: B5Growth,
        faults: RelocationFaultSelector,
    ) -> Result<B5RelocationSuccess, B5RelocationFailure> {
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.relocation_attempts += 1);
        let prepared = match self.prepare_stopped_relocation(&roots, growth, &faults) {
            Ok(prepared) => prepared,
            Err(rejection) => {
                return Err(B5RelocationFailure {
                    owner: self,
                    roots,
                    rejection,
                });
            }
        };

        let mut candidate = prepared.draft.publish();
        let retirement_incident = self.commit_stopped_replacement(
            &mut candidate,
            prepared.retirement,
            "a validated relocation draft publishes one handle",
        );
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.relocation_commits += 1);

        Ok(B5RelocationSuccess {
            owner: self,
            roots: prepared.roots,
            report: prepared.report,
            retirement_incident,
        })
    }

    fn commit_stopped_replacement(
        &mut self,
        candidate: &mut Self,
        retirement: B5RetirementPlan,
        message: &str,
    ) -> Option<B5RetirementIncident> {
        let replacement = candidate.handle.expect(message);
        let previous = self
            .handle
            .expect("a stopped replacement consumes one live owner");
        assert_eq!(
            previous.0.cast::<u8>(),
            retirement.base,
            "the prepared retirement plan names the replaced allocation"
        );
        candidate.handle = None;
        self.handle = Some(replacement);
        B5RetirementGuard::new(previous, retirement).finish()
    }

    fn prepare_stopped_relocation(
        &self,
        roots: &[ExecutionWord],
        growth: B5Growth,
        faults: &RelocationFaultSelector,
    ) -> Result<PreparedB5Relocation, B5RelocationRejection> {
        faults.check(RelocationFaultPoint::BeforePlanning)?;
        let source = LiveB5Source::open(self)?;
        validate_growth_capacity(
            RelocationSection::Young,
            source.descriptor.young_capacity,
            growth.young_capacity,
        )?;
        validate_growth_capacity(
            RelocationSection::Old,
            source.descriptor.old_capacity,
            growth.old_capacity,
        )?;
        validate_growth_capacity(
            RelocationSection::Cold,
            source.descriptor.cold_capacity,
            growth.cold_capacity,
        )?;
        if source.descriptor.young_capacity == growth.young_capacity
            && source.descriptor.old_capacity == growth.old_capacity
            && source.descriptor.cold_capacity == growth.cold_capacity
        {
            return Err(B5RelocationRejection::NoCapacityGrowth);
        }

        let replacement_descriptor = CanonicalDescriptor {
            young_len: source.descriptor.young_len,
            young_capacity: growth.young_capacity,
            old_len: source.descriptor.old_len,
            old_capacity: growth.old_capacity,
            cold_len: source.descriptor.cold_len,
            cold_capacity: growth.cold_capacity,
        };
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(source.records.len())
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        record_kinds.extend(source.record_kinds());
        let plan = B5LayoutPlan::prepare_descriptor(Some(replacement_descriptor), &record_kinds)?;

        let (mut draft, destination) =
            begin_stopped_replacement(&source, replacement_descriptor, plan, faults)?;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &destination,
            DirectSpace::Young,
            replacement_descriptor.young_capacity,
            faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )?;
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &destination,
            DirectSpace::Old,
            replacement_descriptor.old_capacity,
            faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )?;

        let rewritten_roots = rewrite_stopped_roots(
            roots,
            &source,
            draft.base(),
            &destination,
            faults,
            &mut work,
        )?;
        initialize_relocated_descriptors(
            &mut draft,
            &source,
            &destination,
            None,
            faults,
            &mut work,
        )?;

        draft.validate_before_publication(Some(replacement_descriptor))?;
        faults.check(RelocationFaultPoint::BeforeSwap)?;
        let report = B5RelocationReport {
            previous: source.descriptor,
            replacement: replacement_descriptor,
            roots_rewritten: work.roots_rewritten,
            interior_words_rewritten: work.interior_words_rewritten,
            direct_references_rewritten: work.direct_references_rewritten,
            cold_references_validated: work.cold_references_validated,
            region_set_allocations_live_before_swap: 2,
        };
        Ok(PreparedB5Relocation {
            draft,
            roots: rewritten_roots,
            report,
            retirement: source.retirement_plan(),
        })
    }

    fn prepare_fragment_heap_copy(
        &self,
        lease: &SchedulerTermLease,
        destination_stamp: &FragmentHeapCopyDestination,
        existing_roots: &[ExecutionWord],
        fragment: &FragmentHeapCopySource,
        copy_faults: &FragmentHeapCopyFaultSelector,
    ) -> Result<PreparedFragmentHeapCopy, FragmentHeapCopyRejection> {
        copy_faults.check(FragmentHeapCopyFaultPoint::BeforePlanning)?;
        let source = LiveB5Source::open(self).map_err(map_fragment_relocation_rejection)?;
        for word in existing_roots.iter().copied() {
            let decoded = word
                .decode()
                .map_err(|_| FragmentHeapCopyRejection::Destination)?;
            match decoded {
                DecodedExecutionWord::Direct(reference) => {
                    source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| FragmentHeapCopyRejection::Destination)?;
                }
                DecodedExecutionWord::External(reference) => source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| FragmentHeapCopyRejection::Destination)?,
                DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::Nil
                | DecodedExecutionWord::NonValue => {}
            }
        }

        let plan = FragmentCopyPlan::prepare(
            fragment,
            source.descriptor.young_len,
            source.descriptor.cold_len,
            copy_faults,
        )?;
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
        for index in source.descriptor.young_len..source.descriptor.young_capacity {
            if source
                .start(DirectSpace::Young, index)
                .map_err(map_fragment_relocation_rejection)?
                != DirectStartShape::Vacant
                || !matches!(
                    source
                        .word(DirectSpace::Young, index)
                        .map_err(map_fragment_relocation_rejection)?
                        .decode_control(),
                    Ok(ObjectStorageControl::Uninitialized)
                )
            {
                return Err(FragmentHeapCopyRejection::Destination);
            }
        }
        let young_len = source
            .descriptor
            .young_len
            .checked_add(plan.direct_words)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let cold_len = source
            .descriptor
            .cold_len
            .checked_add(plan.descriptor_inputs.len())
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        if cold_len > MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize {
            return Err(FragmentHeapCopyRejection::Capacity);
        }
        let descriptor = CanonicalDescriptor {
            young_len,
            young_capacity: source.descriptor.young_capacity.max(young_len),
            old_len: source.descriptor.old_len,
            old_capacity: source.descriptor.old_capacity,
            cold_len,
            cold_capacity: source.descriptor.cold_capacity.max(cold_len),
        };
        validate_canonical_descriptor_for_build(descriptor)
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(cold_len)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        record_kinds.extend(source.record_kinds());
        record_kinds.extend(plan.descriptor_inputs.iter().map(|input| {
            input
                .as_ref()
                .expect("planned descriptor is present")
                .kind()
        }));
        let layout = B5LayoutPlan::prepare_descriptor(Some(descriptor), &record_kinds)
            .map_err(map_fragment_build_rejection)?;
        let faults = copy_faults.relocation();
        let (mut draft, direct) = begin_stopped_replacement(&source, descriptor, layout, &faults)
            .map_err(map_fragment_relocation_rejection)?;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &direct,
            DirectSpace::Young,
            descriptor.young_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::AppendAtLiveEnd,
        )
        .map_err(map_fragment_relocation_rejection)?;
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &direct,
            DirectSpace::Old,
            descriptor.old_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_fragment_relocation_rejection)?;
        let existing_roots = rewrite_stopped_roots(
            existing_roots,
            &source,
            draft.base(),
            &direct,
            &faults,
            &mut work,
        )
        .map_err(map_fragment_relocation_rejection)?;
        initialize_relocated_descriptors(&mut draft, &source, &direct, None, &faults, &mut work)
            .map_err(map_fragment_relocation_rejection)?;
        let mut plan = plan;
        initialize_fragment_copy(
            &mut draft,
            &source,
            &direct,
            fragment,
            &mut plan,
            descriptor.young_capacity,
            descriptor.young_len,
            copy_faults,
        )?;

        let exported_roots = fragment_copy_roots(&plan, &draft, &direct, copy_faults)?;
        draft
            .validate_before_publication(Some(descriptor))
            .map_err(|_| FragmentHeapCopyRejection::Destination)?;
        let candidate = draft.publish();
        let candidate_source =
            LiveB5Source::open(&candidate).map_err(map_fragment_relocation_rejection)?;
        candidate
            .publication_marker()
            .map_err(|_| FragmentHeapCopyRejection::Destination)?
            .validate_fragment_heap_copy_destination(destination_stamp, lease)
            .map_err(|rejection| {
                FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                    rejection,
                ))
            })?;
        let total_roots = existing_roots
            .len()
            .checked_add(exported_roots.len())
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let mut all_roots = Vec::new();
        all_roots
            .try_reserve_exact(total_roots)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        all_roots.extend(existing_roots.iter().copied());
        all_roots.extend(exported_roots.iter().copied());
        let reachability = trace_b5_reachability(&candidate_source, &all_roots)
            .map_err(|_| FragmentHeapCopyRejection::Destination)?;
        for object in plan.objects() {
            match object.placement {
                FragmentCopyPlacement::Direct { index, .. }
                    if reachability.object_marks(DirectSpace::Young)[index] == 0 =>
                {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                FragmentCopyPlacement::Cold { zero_based_slot }
                    if reachability.descriptors[zero_based_slot] == 0 =>
                {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                _ => {}
            }
            if let Some(slot) = object.binary_lease_slot
                && reachability.descriptors.get(slot).copied() != Some(1)
            {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
        }
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
        Ok(PreparedFragmentHeapCopy {
            candidate,
            existing_roots,
            exported_roots,
            retirement: source.retirement_plan(),
        })
    }

    fn prepare_stopped_collection(
        &self,
        roots: &[ExecutionWord],
        faults: &RelocationFaultSelector,
    ) -> Result<PreparedB5Collection, B5RelocationRejection> {
        faults.check(RelocationFaultPoint::BeforePlanning)?;
        let source = LiveB5Source::open(self)?;
        if source.allocation.size() == size_of::<B5Header>() {
            return Err(B5ProjectionRejection::EmptyOwner.into());
        }
        let reachability = trace_b5_reachability(&source, roots)?;
        faults.check(RelocationFaultPoint::AfterReachability)?;
        let collection = B5CollectionPlan::prepare(&source, &reachability)?;

        let replacement_descriptor = CanonicalDescriptor {
            young_len: collection.young.live_words,
            young_capacity: source.descriptor.young_capacity,
            old_len: collection.old.live_words,
            old_capacity: source.descriptor.old_capacity,
            cold_len: collection.cold.record_kinds.len(),
            cold_capacity: source.descriptor.cold_capacity,
        };
        let plan = B5LayoutPlan::prepare_descriptor(
            Some(replacement_descriptor),
            &collection.cold.record_kinds,
        )?;

        let (mut draft, destination) =
            begin_stopped_replacement(&source, replacement_descriptor, plan, faults)?;
        let mut work = B5RelocationWork::default();
        initialize_collected_direct_space(
            &mut draft,
            &source,
            &destination,
            DirectSpace::Young,
            &collection,
            faults,
            &mut work,
        )?;
        initialize_collected_direct_space(
            &mut draft,
            &source,
            &destination,
            DirectSpace::Old,
            &collection,
            faults,
            &mut work,
        )?;
        let rewritten_roots = rewrite_collected_roots(
            roots,
            &source,
            draft.base(),
            &destination,
            &collection,
            faults,
            &mut work,
        )?;
        initialize_relocated_descriptors(
            &mut draft,
            &source,
            &destination,
            Some(&collection),
            faults,
            &mut work,
        )?;

        draft.validate_before_publication(Some(replacement_descriptor))?;
        faults.check(RelocationFaultPoint::BeforeCandidateValidation)?;
        let candidate = draft.publish();
        let candidate_source = LiveB5Source::open(&candidate)?;
        let candidate_reachability = trace_b5_reachability(&candidate_source, &rewritten_roots)?;
        if !candidate_reachability.is_complete(&candidate_source)? {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        faults.check(RelocationFaultPoint::AfterCandidateValidation)?;
        faults.check(RelocationFaultPoint::BeforeSwap)?;

        Ok(PreparedB5Collection {
            candidate,
            roots: rewritten_roots,
            report: B5CollectionReport {
                previous: source.descriptor,
                replacement: replacement_descriptor,
                reachable_young_objects: collection.young.live_objects,
                reachable_young_words: collection.young.live_words,
                reachable_old_objects: collection.old.live_objects,
                reachable_old_words: collection.old.live_words,
                reachable_descriptors: collection.cold.record_kinds.len(),
                roots_rewritten: work.roots_rewritten,
                interior_words_rewritten: work.interior_words_rewritten,
                direct_references_rewritten: work.direct_references_rewritten,
                cold_references_rewritten: work.cold_references_validated,
                region_set_allocations_live_before_swap: 2,
            },
            retirement: source.retirement_plan(),
        })
    }

    fn requested_bytes(&self) -> Result<usize, B5ProjectionRejection> {
        let (_, layout) = self.live_base_and_layout()?;
        Ok(layout.size())
    }

    fn is_empty(&self) -> Result<bool, B5ProjectionRejection> {
        Ok(self.requested_bytes()? == size_of::<B5Header>())
    }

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
        let (slot, kind, _) = self.validated_descriptor_locus(one_based_slot)?;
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
            self.validated_descriptor_locus(reference.one_based_slot)?;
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
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: the qualified slot kind and checked record extent
                // select one concrete ordinary lease.
                let descriptor =
                    unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() };
                descriptor
                    .validate()
                    .map_err(DescriptorPayloadRejection::BinaryLease)?;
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

    #[cfg(test)]
    fn project_fun_descriptor(
        &self,
        reference: DescriptorReference,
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
            self.validated_descriptor_locus(reference.one_based_slot)?;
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
            self.validated_descriptor_locus(reference.one_based_slot)?;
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

    fn close(mut self) {
        self.retire(TerminalReason::Close);
    }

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

    fn live_base_and_layout(&self) -> Result<(NonNull<u8>, Layout), B5ProjectionRejection> {
        let handle = self.handle.ok_or(B5ProjectionRejection::Closed)?;
        let base = handle.0.cast::<u8>();
        // SAFETY: a live handle names the initialized leading header.
        let header = unsafe { &*handle.0.as_ptr() };
        let layout = header.layout_format.decode()?;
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
        let children = match kind {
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
    source: &LiveB5Source<'_>,
    descriptor: CanonicalDescriptor,
    plan: B5LayoutPlan,
    faults: &RelocationFaultSelector,
) -> Result<(B5Draft, DirectLayout), B5RelocationRejection> {
    faults.check(RelocationFaultPoint::BeforeAllocation)?;
    #[cfg(test)]
    update_test_lifecycle(|snapshot| snapshot.allocation_attempts += 1);
    // SAFETY: checked planning includes the nonzero leading header and fixes
    // the supported eight-byte alignment. Null is a typed failure.
    let raw = unsafe { alloc(plan.allocation) };
    let base = NonNull::new(raw).ok_or(B5BuildRejection::AllocationFailure)?;
    #[cfg(test)]
    update_test_lifecycle(|snapshot| snapshot.allocations += 1);
    let mut draft = B5Draft::new(base, plan);

    let layout_format = LayoutFormatWord::encode(draft.layout)?;
    let marker = source.marker().clone_for_stopped_relocation();
    // SAFETY: the checked allocation begins with one aligned header and that
    // complete extent is still uninitialized.
    unsafe {
        draft.base().as_ptr().cast::<B5Header>().write(B5Header {
            marker,
            layout_format,
        });
    }
    draft.header_initialized = true;
    faults.check(RelocationFaultPoint::AfterHeader)?;

    let descriptor_offset = draft
        .plan
        .descriptor_offset
        .expect("an inhabited stopped replacement owns one descriptor");
    // SAFETY: the checked plan reserves this aligned descriptor and no prior
    // write touched it.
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
    let destination = DirectLayout::reconstruct(descriptor)?;
    Ok((draft, destination))
}

#[derive(Clone, Copy)]
enum TerminalReason {
    Close,
    Drop,
    Exhaustion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DescriptorReference {
    one_based_slot: NonZeroU32,
    owner_generation: RegionOwnerGeneration,
    scope_epoch: TermScopeEpoch,
    generation: DescriptorSlotGeneration,
    kind: DescriptorRecordKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ValidatedBinaryLease {
    slot_index: usize,
    retained_words: usize,
    generation: BinaryLeaseGeneration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ValidatedBinaryWindow {
    bit_len: u64,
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
    space: DirectSpace,
    collection: &B5CollectionPlan,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    let direct = collection.direct(space);
    let mut source_index = 0_usize;
    let mut destination_index = 0_usize;
    while source_index < direct_live_len(source, space) {
        let end = direct_object_end(source, space, source_index)?;
        let mapped = direct.destination_by_source_start[source_index];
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
                        space,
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
                write_relocated_direct_word(draft, space, destination_index, stored, faults)?;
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
                        space,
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
    if destination_index != direct.live_words {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    for index in destination_index..direct_capacity(source, space) {
        write_relocated_direct_word(
            draft,
            space,
            index,
            ObjectStorageWord::uninitialized(),
            faults,
        )?;
    }
    initialize_collected_start_bytes(draft, source, space, direct, faults)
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
    if field_index == object_index + 4 {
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
    if field_index == object_index + 5 {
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

fn initialize_collected_start_bytes(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    direct: &DirectCollectionPlan,
    faults: &RelocationFaultSelector,
) -> Result<(), B5RelocationRejection> {
    let (offset, bytes) = match space {
        DirectSpace::Young => (draft.plan.young_starts_offset, draft.plan.young_start_bytes),
        DirectSpace::Old => (draft.plan.old_starts_offset, draft.plan.old_start_bytes),
    };
    let Some(offset) = offset else {
        if direct_capacity(source, space) == 0 {
            return Ok(());
        }
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    };
    for byte_index in 0..bytes {
        let mut packed = 0_u8;
        for within_byte in 0..STARTS_PER_BYTE {
            let index = byte_index * STARTS_PER_BYTE + within_byte;
            if index >= direct_capacity(source, space) {
                continue;
            }
            let shape = direct
                .destination_starts
                .get(index)
                .copied()
                .unwrap_or(DirectStartShape::Vacant);
            packed |= (shape as u8) << (within_byte * 2);
        }
        write_relocated_start_byte(draft, space, offset, byte_index, packed)?;
        faults.check(match space {
            DirectSpace::Young => RelocationFaultPoint::AfterYoungStartByte(byte_index + 1),
            DirectSpace::Old => RelocationFaultPoint::AfterOldStartByte(byte_index + 1),
        })?;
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
        let mut packed = 0_u8;
        for within_byte in 0..STARTS_PER_BYTE {
            let index = byte_index * STARTS_PER_BYTE + within_byte;
            let shape = if index < live_len {
                source.start(space, index)?
            } else {
                DirectStartShape::Vacant
            };
            if index < capacity {
                packed |= (shape as u8) << (within_byte * 2);
            }
        }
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
        rewritten.push(source.rewrite_execution_word(
            word,
            location,
            destination_base,
            destination,
            work,
        )?);
        work.roots_rewritten = work
            .roots_rewritten
            .checked_add(1)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        faults.check(RelocationFaultPoint::AfterRootRewrite(index + 1))?;
    }
    finish_exact_box(rewritten, roots.len())
        .map_err(|_| B5RelocationRejection::RootAllocationFailure)
}

#[allow(
    clippy::too_many_arguments,
    reason = "collection root rewriting keeps every authority explicit"
)]
fn rewrite_collected_roots(
    roots: &[ExecutionWord],
    source: &LiveB5Source<'_>,
    destination_base: NonNull<u8>,
    destination: &DirectLayout,
    collection: &B5CollectionPlan,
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
        rewritten.push(source.rewrite_collected_execution_word(
            word,
            location,
            destination_base,
            destination,
            collection,
            work,
        )?);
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
        if source_plan.kind == DescriptorRecordKind::HamtMap {
            // SAFETY: the validated source plan selects this complete detached
            // store edge for the duration of the source borrow.
            let source_descriptor = unsafe { &*source_record.cast::<HamtDescriptor>().as_ptr() };
            source_descriptor
                .validate_vm(source.marker())
                .map_err(DescriptorPayloadRejection::HamtMap)?;
            let record = HamtDescriptor::relocated(
                Arc::clone(&source_descriptor.store),
                source_descriptor.generation,
            );
            faults.check(RelocationFaultPoint::AfterDescriptorPayloadClone(
                destination_index + 1,
            ))?;

            let destination_plan = draft.plan.records[destination_index];
            // SAFETY: the replacement plan reserves this exact detached record
            // and the initialized prefix excludes it so far.
            unsafe { write_hamt_descriptor_record(draft.base(), destination_plan, record) };
            draft.descriptor_records_initialized += 1;
            faults.check(RelocationFaultPoint::AfterDescriptorRecord(
                destination_index + 1,
            ))?;
            initialize_relocated_descriptor_slot(
                draft,
                destination_index,
                destination_generation,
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
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: the validated source plan selects this complete
                // concrete lease for the source borrow.
                let source_descriptor = unsafe {
                    &*source_record
                        .cast::<ResidentBinaryLeaseDescriptor>()
                        .as_ptr()
                };
                source_descriptor
                    .validate()
                    .map_err(DescriptorPayloadRejection::BinaryLease)?;
                ResidentDescriptorInput::BinaryLease(ResidentBinaryLeaseDescriptor {
                    owner: source_descriptor.owner.clone_exact(),
                    generation: source_descriptor.generation,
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
                    bit_position: source_descriptor.bit_position,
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
            destination_plan,
            faults,
        )?;
    }
    Ok(())
}

fn initialize_relocated_descriptor_slot(
    draft: &mut B5Draft,
    index: usize,
    generation: DescriptorSlotGeneration,
    destination_plan: DescriptorRecordPlan,
    faults: &RelocationFaultSelector,
) -> Result<(), B5RelocationRejection> {
    let slot = ColdDescriptorSlot {
        generation,
        locator: PackedDescriptorRecordLocator::new(
            destination_plan.kind,
            destination_plan.offset,
        )?,
    };
    let slots_offset = draft
        .plan
        .cold_slots_offset
        .expect("an inhabited relocation has a cold directory");
    // SAFETY: the checked replacement directory reserves this dense-prefix
    // slot and no earlier write touched it.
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
    faults.check(RelocationFaultPoint::AfterDescriptorSlot(index + 1))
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
    initialize_relocated_descriptor_slot(
        draft,
        index,
        DescriptorSlotGeneration::INITIAL,
        record_plan,
        &RelocationFaultSelector::default(),
    )
    .map_err(map_fragment_relocation_rejection)?;
    copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedSlot(
        imported_ordinal,
    ))
}

fn initialize_fragment_binary(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    direct_index: usize,
    binary: &fragment_copy::PreparedFragmentBinary,
    lease_slot: Option<usize>,
    plan: &mut FragmentCopyPlan,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    fn write_word(
        draft: &mut B5Draft,
        source: &LiveB5Source<'_>,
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
                .checked_sub(source.descriptor.young_len)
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
            if lease_slot.is_some() {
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
                write_word(draft, source, direct_index, offset, word, copy_faults)?;
            }
            for (data_index, raw) in data.iter().copied().enumerate() {
                write_word(
                    draft,
                    source,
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
                .checked_sub(source.descriptor.cold_len)
                .and_then(|index| index.checked_add(1))
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let record =
                plan.take_binary_descriptor(zero_based_slot, source.descriptor.cold_len)?;
            initialize_fragment_descriptor(
                draft,
                zero_based_slot,
                imported_ordinal,
                record,
                copy_faults,
            )?;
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
                write_word(draft, source, direct_index, offset, word, copy_faults)?;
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

#[allow(
    clippy::too_many_arguments,
    reason = "the private Fragment initializer keeps exact source, destination, extent, and fault authorities explicit"
)]
fn initialize_fragment_copy(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    destination: &DirectLayout,
    fragment: &FragmentHeapCopySource,
    plan: &mut FragmentCopyPlan,
    young_capacity: usize,
    young_len: usize,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    let first_descriptor_slot = source.descriptor.cold_len;
    for object_index in 0..plan.objects().len() {
        let object = plan.objects()[object_index];
        match object.placement {
            FragmentCopyPlacement::Direct { index, kind } => {
                if let Some(binary) = plan.take_binary_input(object_index)? {
                    if kind != DirectKind::Boxed {
                        return Err(FragmentHeapCopyRejection::InvalidBinary);
                    }
                    initialize_fragment_binary(
                        draft,
                        source,
                        index,
                        &binary,
                        object.binary_lease_slot,
                        plan,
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
                            let word = fragment_term_word(
                                fragment,
                                plan,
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
                            let word = fragment_term_word(
                                fragment,
                                plan,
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
                    .checked_sub(first_descriptor_slot)
                    .and_then(|index| index.checked_add(1))
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let prepared =
                    plan.take_descriptor_input(zero_based_slot, first_descriptor_slot)?;
                let record = match prepared {
                    PreparedFragmentDescriptor::Resident(record) => record,
                    PreparedFragmentDescriptor::FlatMap(mut map) => {
                        let child_count = map.source_children.len();
                        for (index, field) in map.source_children.iter().copied().enumerate() {
                            map.destination_children.push(fragment_term_word(
                                fragment,
                                plan,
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
    for index in draft.young_words_initialized..young_capacity {
        write_relocated_direct_word(
            draft,
            DirectSpace::Young,
            index,
            ObjectStorageWord::uninitialized(),
            &RelocationFaultSelector::default(),
        )
        .map_err(map_fragment_relocation_rejection)?;
    }
    initialize_fragment_starts(draft, source, plan, young_capacity, young_len, copy_faults)
}

fn initialize_fragment_starts(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &FragmentCopyPlan,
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
    for byte_index in 0..draft.plan.young_start_bytes {
        let mut packed = 0_u8;
        for within_byte in 0..STARTS_PER_BYTE {
            let index = byte_index * STARTS_PER_BYTE + within_byte;
            if index >= young_capacity {
                continue;
            }
            let shape = if index < source.descriptor.young_len {
                source
                    .start(DirectSpace::Young, index)
                    .map_err(map_fragment_relocation_rejection)?
            } else {
                if index < young_len {
                    plan.direct_starts
                        .get(index - source.descriptor.young_len)
                        .copied()
                        .ok_or(FragmentHeapCopyRejection::Capacity)?
                } else {
                    DirectStartShape::Vacant
                }
            };
            packed |= (shape as u8) << (within_byte * 2);
        }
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

fn fragment_term_word(
    fragment: &FragmentHeapCopySource,
    plan: &FragmentCopyPlan,
    word: super::super::super::FragmentStorageWord,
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
    match plan.placement(root)? {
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

fn fragment_copy_roots(
    plan: &FragmentCopyPlan,
    draft: &B5Draft,
    destination: &DirectLayout,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<Box<[ExecutionWord]>, FragmentHeapCopyRejection> {
    let mut roots = Vec::new();
    roots
        .try_reserve_exact(plan.exported().len())
        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
    if !has_exact_capacity(&roots, plan.exported().len()) {
        return Err(FragmentHeapCopyRejection::Allocation);
    }
    for index in plan.exported() {
        let object = plan
            .objects()
            .get(*index)
            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
        roots.push(fragment_root_word(
            plan,
            object.root,
            draft.base(),
            destination,
        )?);
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterExportedRoot(roots.len()))?;
    }
    finish_exact_box(roots, plan.exported().len())
        .map_err(|_| FragmentHeapCopyRejection::Allocation)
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

fn trace_b5_reachability(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
) -> Result<B5Reachability, B5RelocationRejection> {
    let traversal_bound = b5_trace_traversal_bound(source, roots.len())?;
    let mut pending = Vec::new();
    pending
        .try_reserve_exact(traversal_bound)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    for (index, word) in roots.iter().copied().enumerate() {
        push_b5_trace_work(
            &mut pending,
            traversal_bound,
            (word, RelocationWordLocation::Root(index)),
        )?;
    }

    let mut reachability = B5Reachability {
        young_object_starts: zeroed_trace_marks(source.descriptor.young_len)?,
        old_object_starts: zeroed_trace_marks(source.descriptor.old_len)?,
        descriptors: zeroed_trace_marks(source.descriptor.cold_len)?,
        binary_vheap: B5BinaryVHeapScan::default(),
    };
    let mut cursor = 0_usize;

    while cursor < pending.len() {
        let (word, location) = pending[cursor];
        cursor += 1;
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
                            push_b5_trace_work(
                                &mut pending,
                                traversal_bound,
                                (child, field_location),
                            )?;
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
                                        &mut pending,
                                        traversal_bound,
                                        (child, field_location),
                                    )?;
                                }
                            }
                            B5FamilyAdmission::DirectBinaryWindow => {
                                let window = source.validate_binary_window(space, index, header)?;
                                if let Some(lease) = window.lease {
                                    mark_reachable_binary_lease(
                                        lease,
                                        &mut reachability.descriptors,
                                        &mut reachability.binary_vheap,
                                    )?;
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
                let (_, plan, record) = source.record_pointer(index)?;
                if plan.kind == DescriptorRecordKind::ResidentBinaryLease {
                    return Err(B5RelocationRejection::BinaryLeaseEscaped { location });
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
                        unsafe { &*record.cast::<ResidentBigIntDescriptor>().as_ptr() }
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
                    | DescriptorRecordKind::ResidentResource
                    | DescriptorRecordKind::ResidentPid => {}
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
                                &mut pending,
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
                                &mut pending,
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
                        let observation = descriptor
                            .store
                            .external_lease_census()
                            .map_err(B5RelocationRejection::PersistentMap)?
                            .observation;
                        fold_binary_lease_charge(
                            descriptor.generation,
                            observation.retained_words,
                            observation.lease_count,
                            &mut reachability.binary_vheap,
                        )?;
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
                            &mut pending,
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
                                &mut pending,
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
    Ok(reachability)
}

fn scan_reachable_binary_leases(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
) -> Result<B5BinaryVHeapScan, B5RelocationRejection> {
    Ok(trace_b5_reachability(source, roots)?.binary_vheap)
}

impl B5Reachability {
    fn is_complete(&self, source: &LiveB5Source<'_>) -> Result<bool, B5RelocationRejection> {
        for space in [DirectSpace::Young, DirectSpace::Old] {
            let live_len = direct_live_len(source, space);
            let marks = self.object_marks(space);
            let mut index = 0_usize;
            while index < live_len {
                if marks.get(index).copied() != Some(1) {
                    return Ok(false);
                }
                index = direct_object_end(source, space, index)?;
            }
        }
        Ok(self.descriptors.iter().all(|mark| *mark == 1))
    }
}

impl B5CollectionPlan {
    fn prepare(
        source: &LiveB5Source<'_>,
        reachability: &B5Reachability,
    ) -> Result<Self, B5RelocationRejection> {
        let young = DirectCollectionPlan::prepare(
            source,
            DirectSpace::Young,
            reachability.object_marks(DirectSpace::Young),
        )?;
        let old = DirectCollectionPlan::prepare(
            source,
            DirectSpace::Old,
            reachability.object_marks(DirectSpace::Old),
        )?;

        let mut destination_by_source_slot = Vec::new();
        destination_by_source_slot
            .try_reserve_exact(source.descriptor.cold_len)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        destination_by_source_slot.resize(source.descriptor.cold_len, COLLECTION_UNMAPPED);
        let survivor_count = reachability
            .descriptors
            .iter()
            .filter(|mark| **mark != 0)
            .count();
        let mut destination_generations = Vec::new();
        destination_generations
            .try_reserve_exact(survivor_count)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(survivor_count)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;

        for (source_index, destination_entry) in destination_by_source_slot.iter_mut().enumerate() {
            if reachability.descriptors[source_index] == 0 {
                continue;
            }
            let destination_index = record_kinds.len();
            *destination_entry = destination_index;
            let source_generation = source.slot(source_index)?.generation;
            let destination_generation = source.slot(destination_index)?.generation;
            let generation = collected_descriptor_generation(
                source_index,
                destination_index,
                source_generation,
                destination_generation,
            )?;
            destination_generations.push(generation);
            record_kinds.push(source.records[source_index].kind);
        }

        Ok(Self {
            young,
            old,
            cold: ColdCollectionPlan {
                destination_by_source_slot,
                destination_generations,
                record_kinds,
            },
        })
    }

    fn direct(&self, space: DirectSpace) -> &DirectCollectionPlan {
        match space {
            DirectSpace::Young => &self.young,
            DirectSpace::Old => &self.old,
        }
    }
}

fn collected_descriptor_generation(
    source_slot: usize,
    destination_slot: usize,
    source_generation: DescriptorSlotGeneration,
    destination_generation: DescriptorSlotGeneration,
) -> Result<DescriptorSlotGeneration, B5RelocationRejection> {
    if source_slot == destination_slot {
        return Ok(source_generation);
    }
    destination_generation.successor().map_err(|_| {
        B5RelocationRejection::DescriptorSlotGenerationExhausted {
            source_slot,
            destination_slot,
        }
    })
}

impl DirectCollectionPlan {
    fn prepare(
        source: &LiveB5Source<'_>,
        space: DirectSpace,
        marks: &[u8],
    ) -> Result<Self, B5RelocationRejection> {
        let live_len = direct_live_len(source, space);
        if marks.len() != live_len {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let mut destination_by_source_start = Vec::new();
        destination_by_source_start
            .try_reserve_exact(live_len)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        destination_by_source_start.resize(live_len, COLLECTION_UNMAPPED);
        let mut destination_starts = Vec::new();
        destination_starts
            .try_reserve_exact(live_len)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;

        let mut source_index = 0_usize;
        let mut live_objects = 0_usize;
        while source_index < live_len {
            let shape = source.start(space, source_index)?;
            let end = direct_object_end(source, space, source_index)?;
            let span = end
                .checked_sub(source_index)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            if marks[source_index] != 0 {
                let destination_index = destination_starts.len();
                destination_by_source_start[source_index] = destination_index;
                destination_starts.push(shape);
                destination_starts.extend(std::iter::repeat_n(
                    DirectStartShape::Interior,
                    span.saturating_sub(1),
                ));
                live_objects = live_objects
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            }
            source_index = end;
        }
        validate_direct_tail(source, space)?;
        let live_words = destination_starts.len();
        Ok(Self {
            destination_by_source_start,
            destination_starts,
            live_words,
            live_objects,
        })
    }
}

fn direct_live_len(source: &LiveB5Source<'_>, space: DirectSpace) -> usize {
    match space {
        DirectSpace::Young => source.descriptor.young_len,
        DirectSpace::Old => source.descriptor.old_len,
    }
}

fn direct_capacity(source: &LiveB5Source<'_>, space: DirectSpace) -> usize {
    match space {
        DirectSpace::Young => source.descriptor.young_capacity,
        DirectSpace::Old => source.descriptor.old_capacity,
    }
}

fn direct_object_end(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
) -> Result<usize, B5RelocationRejection> {
    let live_len = direct_live_len(source, space);
    match source.start(space, index)? {
        DirectStartShape::Cons => {
            let end = index
                .checked_add(2)
                .filter(|end| *end <= live_len)
                .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
            if source.start(space, index + 1)? != DirectStartShape::Interior {
                return Err(B5RelocationRejection::InvalidDirectStart {
                    space,
                    index: index + 1,
                    observed: source.start(space, index + 1)?,
                });
            }
            Ok(end)
        }
        DirectStartShape::Boxed => {
            let header = match source.word(space, index)?.decode_control() {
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
            let end = usize::try_from(
                header
                    .checked_end_word(index as u64, live_len as u64)
                    .map_err(|_| B5RelocationRejection::DirectObjectOutsideLiveExtent {
                        space,
                        index,
                    })?,
            )
            .map_err(|_| B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
            for interior in index + 1..end {
                let observed = source.start(space, interior)?;
                if observed != DirectStartShape::Interior {
                    return Err(B5RelocationRejection::InvalidDirectStart {
                        space,
                        index: interior,
                        observed,
                    });
                }
            }
            Ok(end)
        }
        observed @ (DirectStartShape::Vacant | DirectStartShape::Interior) => {
            Err(B5RelocationRejection::InvalidDirectStart {
                space,
                index,
                observed,
            })
        }
    }
}

fn validate_direct_tail(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
) -> Result<(), B5RelocationRejection> {
    for index in direct_live_len(source, space)..direct_capacity(source, space) {
        let observed = source.start(space, index)?;
        if observed != DirectStartShape::Vacant {
            return Err(B5RelocationRejection::InvalidDirectStart {
                space,
                index,
                observed,
            });
        }
        if !matches!(
            source.word(space, index)?.decode_control(),
            Ok(ObjectStorageControl::Uninitialized)
        ) {
            return Err(B5RelocationRejection::NoncanonicalDirectTail { space, index });
        }
    }
    Ok(())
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
                descriptor
                    .store
                    .external_lease_census()
                    .map_err(B5RelocationRejection::PersistentMap)?;
                // This bound pass validates the same immutable neutral census
                // but contributes no charge. The reachable trace folds it once.
                0
            }
            DescriptorRecordKind::ResidentBinaryLease => {
                // SAFETY: checked concrete-record premise.
                unsafe { &*record.cast::<ResidentBinaryLeaseDescriptor>().as_ptr() }
                    .validate()
                    .map_err(DescriptorPayloadRejection::BinaryLease)?;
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

fn zeroed_trace_marks(len: usize) -> Result<Vec<u8>, B5RelocationRejection> {
    let mut marks = Vec::new();
    marks
        .try_reserve_exact(len)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    marks.resize(len, 0);
    Ok(marks)
}

fn push_b5_trace_work(
    pending: &mut Vec<(ExecutionWord, RelocationWordLocation)>,
    bound: usize,
    work: (ExecutionWord, RelocationWordLocation),
) -> Result<(), B5RelocationRejection> {
    if pending.len() >= bound {
        return Err(B5RelocationRejection::TraversalBoundExceeded);
    }
    pending.push(work);
    Ok(())
}

fn mark_reachable_binary_lease(
    lease: ValidatedBinaryLease,
    descriptor_visited: &mut [u8],
    report: &mut B5BinaryVHeapScan,
) -> Result<(), B5RelocationRejection> {
    let visited = descriptor_visited
        .get_mut(lease.slot_index)
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    if std::mem::replace(visited, 1) != 0 {
        return Ok(());
    }
    fold_binary_lease_charge(lease.generation, lease.retained_words, 1, report)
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
            packed |= (shape as u8) << (within_byte * 2);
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

fn read_start_shape(
    base: NonNull<u8>,
    starts_offset: usize,
    start_bytes: usize,
    index: usize,
) -> Result<DirectStartShape, B5ProjectionRejection> {
    let byte_index = index / STARTS_PER_BYTE;
    if byte_index >= start_bytes {
        return Err(B5ProjectionRejection::AllocationExtentMismatch);
    }
    // SAFETY: the packed-byte index is within the validated section, and the
    // pointer is derived from the live allocation base.
    let packed = unsafe { base.as_ptr().add(starts_offset + byte_index).read() };
    let shift = (index % STARTS_PER_BYTE) * 2;
    DirectStartShape::from_bits((packed >> shift) & 0b11)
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
    if plan.kind != record.kind() {
        return Err(B5BuildRejection::MissingDescriptorInput);
    }
    validate_record_extent(plan.offset, plan.kind.layout(), draft.layout.size())?;
    let base = draft.base();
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
    draft.descriptor_records_initialized += 1;
    Ok(plan)
}

unsafe fn write_hamt_descriptor_record(
    base: NonNull<u8>,
    plan: DescriptorRecordPlan,
    record: HamtDescriptor,
) {
    assert_eq!(
        plan.kind,
        DescriptorRecordKind::HamtMap,
        "the safe preparation plan fixes the detached HAMT record kind"
    );
    // SAFETY: caller validated the HamtMap kind, exact offset, alignment,
    // extent, and one-time initialization.
    unsafe {
        base.as_ptr()
            .add(plan.offset)
            .cast::<HamtDescriptor>()
            .write(record);
    }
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
            next_record_offset: plan.first_record_offset,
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
            // SAFETY: the retirement plan was derived from a validated live
            // source before ownership moved. Its immutable directory contains
            // this copyable slot at the exact bounded index.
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
            let layout = kind.layout();
            let alignment_mask = layout.align() - 1;
            let offset = (self.next_record_offset + alignment_mask) & !alignment_mask;
            self.next_record += 1;
            self.next_record_offset = offset + layout.size();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: the prevalidated sequential layout and immutable
                // slot kind identify this initialized record exactly once.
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
mod tests {
    use core::marker::PhantomData;
    use core::mem::{align_of, align_of_val, size_of, size_of_val};
    use core::num::NonZeroU64;
    use std::sync::Weak;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use erly_symbols::{Atom, NodeName};
    use proptest::prelude::*;

    use super::super::super::persistent_map::{PersistentRoot, PortableImmediate};
    use super::super::super::{
        FragmentObjectShape, FragmentReferenceKind, FragmentRootShape, FragmentVmDomain,
        FragmentVmOwner, ObjectKind, SegmentId, TermPublicationPhase, WordCount, WordOffset,
        execution_word_proof,
    };
    use super::*;
    #[cfg(not(miri))]
    use crate::Term;
    use crate::atom_registry;
    use crate::external_manifest::{ExternalManifestDomain, ExternalManifestVmOwner};
    use crate::{
        ExternalNodeLease, FragmentStorageWord, NodeIdentityReservation, Pid, Port,
        VmIdentityDomain, VmIdentityRuntimeOwner,
    };

    trait AmbiguousIfSend<Marker> {
        fn proof() {}
    }

    impl<T: ?Sized> AmbiguousIfSend<()> for PhantomData<T> {}
    impl<T: ?Sized + Send> AmbiguousIfSend<u8> for PhantomData<T> {}

    trait AmbiguousIfSync<Marker> {
        fn proof() {}
    }

    impl<T: ?Sized> AmbiguousIfSync<()> for PhantomData<T> {}
    impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for PhantomData<T> {}

    struct TestNativeAllocation {
        bytes: Box<[u8]>,
        reference: Ref,
        drops: Arc<AtomicUsize>,
    }

    struct PanickingRetirementPayload {
        drops: Arc<AtomicUsize>,
    }

    struct TestResourcePayload {
        closed: AtomicBool,
        close_calls: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        panic_payload_drops: Option<Arc<AtomicUsize>>,
    }

    struct TestMagicProgram {
        saves: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        panic_payload_drops: Option<Arc<AtomicUsize>>,
    }

    impl Drop for TestMagicProgram {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            if let Some(payload_drops) = &self.panic_payload_drops {
                std::panic::panic_any(PanickingRetirementPayload {
                    drops: Arc::clone(payload_drops),
                });
            }
        }
    }

    fn track_magic_save(
        opaque: &Arc<dyn std::any::Any + Send + Sync>,
        _reference: &Ref,
    ) -> Result<(), crate::MagicReferenceSaveError> {
        opaque
            .downcast_ref::<TestMagicProgram>()
            .expect("the test save hook retains its exact program")
            .saves
            .fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    impl crate::ErasedResource for TestResourcePayload {
        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }

        fn force_close(&self) {
            self.close_calls.fetch_add(1, Ordering::SeqCst);
            self.closed.store(true, Ordering::SeqCst);
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl Drop for TestResourcePayload {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            if let Some(payload_drops) = &self.panic_payload_drops {
                std::panic::panic_any(PanickingRetirementPayload {
                    drops: Arc::clone(payload_drops),
                });
            }
        }
    }

    impl Drop for PanickingRetirementPayload {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            panic!("a contained retirement panic payload must be forgotten");
        }
    }

    struct PanickingNativeAllocation {
        bytes: Box<[u8]>,
        reference: Ref,
        drops: Arc<AtomicUsize>,
        payload_drops: Arc<AtomicUsize>,
    }

    impl crate::NativeResourceAllocationManifest for PanickingNativeAllocation {
        fn reference(&self) -> &Ref {
            &self.reference
        }

        fn value_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl Drop for PanickingNativeAllocation {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            std::panic::panic_any(PanickingRetirementPayload {
                drops: Arc::clone(&self.payload_drops),
            });
        }
    }

    impl crate::NativeResourceAllocationManifest for TestNativeAllocation {
        fn reference(&self) -> &Ref {
            &self.reference
        }

        fn value_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl Drop for TestNativeAllocation {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn native_binary_allocation(
        bytes: Vec<u8>,
        drops: Arc<AtomicUsize>,
    ) -> crate::NativeResourceAllocationLease {
        crate::NativeResourceAllocationLease::from_manifest(Arc::new(TestNativeAllocation {
            bytes: bytes.into_boxed_slice(),
            reference: Ref::external(
                erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[73, 0, 0])
                    .expect("test reference"),
            ),
            drops,
        }))
    }

    fn native_binary_lease_from_allocation(
        allocation: crate::NativeResourceAllocationLease,
    ) -> NativeResourceBinaryLease {
        NativeResourceBinaryLease::from_selector(allocation, |manifest| {
            &manifest
                .as_any()
                .downcast_ref::<TestNativeAllocation>()
                .expect("test native allocation")
                .bytes
        })
    }

    fn native_binary_lease(bytes: Vec<u8>, drops: Arc<AtomicUsize>) -> NativeResourceBinaryLease {
        native_binary_lease_from_allocation(native_binary_allocation(bytes, drops))
    }

    fn panicking_native_binary_lease(
        drops: Arc<AtomicUsize>,
        payload_drops: Arc<AtomicUsize>,
    ) -> NativeResourceBinaryLease {
        let allocation = crate::NativeResourceAllocationLease::from_manifest(Arc::new(
            PanickingNativeAllocation {
                bytes: vec![0x51; 1_024].into_boxed_slice(),
                reference: Ref::external(
                    erly_symbols::Ref::new(Atom::known("nonode@nohost"), 0, &[74, 0, 0])
                        .expect("test reference"),
                ),
                drops,
                payload_drops,
            },
        ));
        NativeResourceBinaryLease::from_selector(allocation, |manifest| {
            &manifest
                .as_any()
                .downcast_ref::<PanickingNativeAllocation>()
                .expect("panicking test allocation")
                .bytes
        })
    }

    struct Domain {
        vm: VmIdentityDomain,
        runtime_owner: Option<VmIdentityRuntimeOwner>,
        owner: super::super::super::term_domain::TermDomainOwner,
        lease: SchedulerTermLease,
    }

    impl Domain {
        fn new() -> Self {
            let vm = VmIdentityDomain::new();
            let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
            let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
            Self {
                vm,
                runtime_owner: Some(runtime_owner),
                owner,
                lease,
            }
        }

        fn terminalize_vm(&mut self) {
            drop(self.runtime_owner.take());
        }
    }

    impl Drop for Domain {
        fn drop(&mut self) {
            self.owner.begin_close();
        }
    }

    struct HamtFragmentDomain {
        _manifest_owner: ExternalManifestVmOwner,
        manifest_domain: ExternalManifestDomain,
        _fragment_owner: FragmentVmOwner,
        fragment_domain: FragmentVmDomain,
    }

    impl HamtFragmentDomain {
        fn new(vm: &VmIdentityDomain) -> Self {
            let (manifest_owner, manifest_domain) =
                ExternalManifestVmOwner::new(vm.clone()).unwrap();
            let (fragment_owner, fragment_domain) =
                FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
            Self {
                _manifest_owner: manifest_owner,
                manifest_domain,
                _fragment_owner: fragment_owner,
                fragment_domain,
            }
        }

        fn tuple_root(&self, values: &[i64]) -> (PersistentRoot, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let mut words = vec![
                proof
                    .fragment_header(ObjectKind::Tuple, u64::try_from(values.len()).unwrap())
                    .unwrap(),
            ];
            words.extend(
                values
                    .iter()
                    .map(|value| proof.fragment_small(*value).unwrap()),
            );
            let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
            let structural = proof.structural_fragment_segment(
                segment,
                extent,
                words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let manifest = self.fragment_domain.empty_local_manifest().unwrap();
            let shared = self
                .fragment_domain
                .begin_local(storage, manifest)
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let group = shared.publish_roots().unwrap();
            drop(shared);
            let root = PersistentRoot::from_fragment_group(group, 0).unwrap();
            (root, weak)
        }

        fn leased_binary_root(
            &self,
            storage: BinaryStorage,
            kind: ObjectKind,
            bit_len: u64,
            bit_start: u64,
        ) -> PersistentRoot {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let shape = match kind {
                ObjectKind::Binary => FragmentObjectShape::Binary,
                ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
                _ => panic!("leased binary fixture needs a binary family"),
            };
            let source = self
                .fragment_domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("fixture binary owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire(&source, segment, WordOffset::new(4).unwrap())
                .unwrap();
            drop(source);
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(5).unwrap(),
                vec![
                    proof.fragment_header(kind, 4).unwrap(),
                    proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
                    proof.fragment_bigint_limb(bit_len),
                    proof.fragment_bigint_limb(bit_start),
                    proof.fragment_bigint_limb(u64::from(id.get().get())),
                ],
                vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let shared = self
                .fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let group = shared.publish_roots().unwrap();
            drop(shared);
            PersistentRoot::from_fragment_group(group, 0).unwrap()
        }

        fn sealed_tuple(&self, values: &[i64]) -> (SealedUniqueFragment, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let mut words = vec![
                proof
                    .fragment_header(ObjectKind::Tuple, u64::try_from(values.len()).unwrap())
                    .unwrap(),
            ];
            words.extend(
                values
                    .iter()
                    .map(|value| proof.fragment_small(*value).unwrap()),
            );
            let extent = WordCount::new(u64::try_from(words.len()).unwrap()).unwrap();
            let structural = proof.structural_fragment_segment(
                segment,
                extent,
                words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let manifest = self.fragment_domain.empty_local_manifest().unwrap();
            let sealed = self
                .fragment_domain
                .begin_local(storage, manifest)
                .unwrap()
                .seal()
                .unwrap();
            (sealed, weak)
        }

        fn sealed_flat_map(&self, pairs: &[(i64, i64)]) -> (SealedUniqueFragment, Weak<()>) {
            self.sealed_structural_map(FragmentObjectShape::FlatMap, pairs, 1)
        }

        fn sealed_hamt_map(&self, pairs: &[(i64, i64)]) -> (SealedUniqueFragment, Weak<()>) {
            self.sealed_structural_map(FragmentObjectShape::HamtMap, pairs, 1)
        }

        fn sealed_hamt_map_with_duplicate_roots(
            &self,
            pairs: &[(i64, i64)],
        ) -> (SealedUniqueFragment, Weak<()>) {
            self.sealed_structural_map(FragmentObjectShape::HamtMap, pairs, 2)
        }

        fn sealed_structural_map(
            &self,
            shape: FragmentObjectShape,
            pairs: &[(i64, i64)],
            root_count: usize,
        ) -> (SealedUniqueFragment, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let field_count = pairs.len().checked_mul(2).unwrap();
            let kind = match shape {
                FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
                FragmentObjectShape::HamtMap => ObjectKind::HamtMap,
                _ => panic!("structural map fixture requires a map shape"),
            };
            let mut words = vec![
                proof
                    .fragment_header(kind, u64::try_from(field_count).unwrap())
                    .unwrap(),
            ];
            for (key, value) in pairs {
                words.push(proof.fragment_small(*key).unwrap());
                words.push(proof.fragment_small(*value).unwrap());
            }
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
                words,
                vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let mut candidate =
                proof.fragment_storage_seal_candidate(vec![structural], vec![root; root_count]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let manifest = self.fragment_domain.empty_local_manifest().unwrap();
            let sealed = self
                .fragment_domain
                .begin_local(storage, manifest)
                .unwrap()
                .seal()
                .unwrap();
            (sealed, weak)
        }

        fn sealed_fun_with_aliased_tuple(&self) -> (SealedUniqueFragment, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let module = atom_registry::intern_atom(&Atom::known("b5_fragment_fun_module"));
            let function = atom_registry::intern_atom(&Atom::known("b5_fragment_fun_function"));
            let external_module =
                atom_registry::intern_atom(&Atom::known("b5_fragment_external_fun_module"));
            let external_function =
                atom_registry::intern_atom(&Atom::known("b5_fragment_external_fun_function"));
            let tuple = proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(17).unwrap(),
            );
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(35).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::Fun, 16).unwrap(),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_atom(module.index()).unwrap(),
                    proof.fragment_atom(function.index()).unwrap(),
                    proof.fragment_bigint_limb(2),
                    proof.fragment_bigint_limb(17),
                    proof.fragment_bigint_limb(3),
                    proof.fragment_bigint_limb(u64::from((-8_i32) as u32)),
                    proof.fragment_bigint_limb(91),
                    proof.fragment_bigint_limb(1),
                    proof.fragment_bigint_limb(0x0706_0504_0302_0100),
                    proof.fragment_bigint_limb(0x0f0e_0d0c_0b0a_0908),
                    proof.fragment_bigint_limb(1),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    tuple,
                    tuple,
                    proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
                    proof.fragment_small(41).unwrap(),
                    proof.fragment_small(43).unwrap(),
                    proof.fragment_header(ObjectKind::Fun, 14).unwrap(),
                    proof.fragment_bigint_limb(1),
                    proof.fragment_atom(external_module.index()).unwrap(),
                    proof.fragment_atom(external_function.index()).unwrap(),
                    proof.fragment_bigint_limb(300),
                    proof.fragment_bigint_limb(u64::from(u32::MAX)),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Fun,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(17).unwrap(),
                        FragmentObjectShape::Tuple,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(20).unwrap(),
                        FragmentObjectShape::Fun,
                    ),
                ],
            );
            let roots = [0, 20]
                .into_iter()
                .map(|offset| {
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        segment,
                        WordOffset::new(offset).unwrap(),
                    )
                })
                .collect();
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let sealed = self
                .fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap();
            (sealed, weak)
        }

        fn sealed_nested_fun_chain(&self, depth: usize) -> (SealedUniqueFragment, Weak<()>) {
            assert!(depth > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let module = atom_registry::intern_atom(&Atom::known("b5_deep_fun_module"));
            let function = atom_registry::intern_atom(&Atom::known("b5_deep_fun_function"));
            let words_per_fun = 16;
            let mut words = Vec::with_capacity(depth * words_per_fun);
            let mut starts = Vec::with_capacity(depth);
            for index in 0..depth {
                let offset = index * words_per_fun;
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                    FragmentObjectShape::Fun,
                ));
                words.extend([
                    proof.fragment_header(ObjectKind::Fun, 15).unwrap(),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_atom(module.index()).unwrap(),
                    proof.fragment_atom(function.index()).unwrap(),
                    proof.fragment_bigint_limb(1),
                    proof.fragment_bigint_limb(17),
                    proof.fragment_bigint_limb(3),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(91),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(0),
                ]);
                words.push(if index + 1 == depth {
                    proof.fragment_small(91).unwrap()
                } else {
                    proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(u64::try_from(offset + words_per_fun).unwrap()).unwrap(),
                    )
                });
            }
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
                words,
                starts,
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let sealed = self
                .fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap();
            (sealed, weak)
        }

        fn sealed_nested_flat_maps(&self) -> (SealedUniqueFragment, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let inner = proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(3).unwrap(),
            );
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(6).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::FlatMap, 2).unwrap(),
                    inner,
                    proof.fragment_small(30).unwrap(),
                    proof.fragment_header(ObjectKind::FlatMap, 2).unwrap(),
                    proof.fragment_small(1).unwrap(),
                    proof.fragment_small(10).unwrap(),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::FlatMap,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(3).unwrap(),
                        FragmentObjectShape::FlatMap,
                    ),
                ],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let sealed = self
                .fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap();
            (sealed, weak)
        }

        fn sealed_nested_structural_map_chain(
            &self,
            shape: FragmentObjectShape,
            depth: usize,
        ) -> (SealedUniqueFragment, Weak<()>) {
            assert!(depth > 0);
            let kind = match shape {
                FragmentObjectShape::FlatMap => ObjectKind::FlatMap,
                FragmentObjectShape::HamtMap => ObjectKind::HamtMap,
                _ => panic!("nested structural-map fixture requires a map shape"),
            };
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let mut words = Vec::with_capacity(depth * 3);
            let mut starts = Vec::with_capacity(depth);
            for index in 0..depth {
                let offset = index * 3;
                starts.push(proof.fragment_object_start(
                    WordOffset::new(u64::try_from(offset).unwrap()).unwrap(),
                    shape,
                ));
                words.push(proof.fragment_header(kind, 2).unwrap());
                words.push(proof.fragment_small(0).unwrap());
                if index + 1 == depth {
                    words.push(proof.fragment_small(91).unwrap());
                } else {
                    words.push(proof.fragment_local(
                        FragmentReferenceKind::Boxed,
                        segment,
                        WordOffset::new(u64::try_from(offset + 3).unwrap()).unwrap(),
                    ));
                }
            }
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
                words,
                starts,
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let sealed = self
                .fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap();
            (sealed, weak)
        }

        fn sealed_inline_binary(
            &self,
            kind: ObjectKind,
            bit_len: u64,
            data: &[u64],
        ) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let shape = match kind {
                ObjectKind::Binary => FragmentObjectShape::Binary,
                ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
                _ => panic!("an inline binary fixture needs a binary family"),
            };
            let mut words = vec![
                proof
                    .fragment_header(kind, u64::try_from(2 + data.len()).unwrap())
                    .unwrap(),
                proof.fragment_bigint_limb(BINARY_WINDOW_INLINE),
                proof.fragment_bigint_limb(bit_len),
            ];
            words.extend(
                data.iter()
                    .copied()
                    .map(|word| proof.fragment_bigint_limb(word)),
            );
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(words.len() as u64).unwrap(),
                words,
                vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_resource(
            &self,
            resource: ResourceRef,
            root_aliases: usize,
        ) -> SealedUniqueFragment {
            assert!(root_aliases > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_resource_source(resource)
                .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire_resource(&source, segment, WordOffset::new(1).unwrap())
                .unwrap();
            drop(source);
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(2).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                    proof.fragment_resource_lease_id(id.get()).unwrap(),
                ],
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Resource,
                )],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate =
                proof.fragment_storage_seal_candidate(vec![structural], vec![root; root_aliases]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_two_resources(&self, resource: ResourceRef) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_resource_source(resource)
                .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let first_id = manifest
                .acquire_resource(&source, segment, WordOffset::new(1).unwrap())
                .unwrap();
            let second_id = manifest
                .acquire_resource(&source, segment, WordOffset::new(3).unwrap())
                .unwrap();
            drop(source);
            let words = [first_id, second_id]
                .into_iter()
                .flat_map(|id| {
                    [
                        proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                        proof.fragment_resource_lease_id(id.get()).unwrap(),
                    ]
                })
                .collect();
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(4).unwrap(),
                words,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Resource,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::Resource,
                    ),
                ],
            );
            let roots = [0, 2]
                .map(|offset| {
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        segment,
                        WordOffset::new(offset).unwrap(),
                    )
                })
                .into();
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_magic(
            &self,
            identity: Ref,
            payload: MagicPayload,
            root_aliases: usize,
        ) -> SealedUniqueFragment {
            assert!(root_aliases > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_magic_source(identity, payload)
                .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire_magic(&source, segment, WordOffset::new(1).unwrap())
                .unwrap();
            drop(source);
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(2).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                    proof.fragment_magic_lease_id(id.get()).unwrap(),
                ],
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::MagicRef,
                )],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate =
                proof.fragment_storage_seal_candidate(vec![structural], vec![root; root_aliases]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_flat_map_with_magic(
            &self,
            identity: Ref,
            payload: MagicPayload,
            magic_is_key: bool,
        ) -> (SealedUniqueFragment, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_magic_source(identity, payload)
                .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire_magic(&source, segment, WordOffset::new(4).unwrap())
                .unwrap();
            drop(source);
            let magic = proof.fragment_local(
                FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(3).unwrap(),
            );
            let small = proof.fragment_small(1).unwrap();
            let (key, value) = if magic_is_key {
                (magic, small)
            } else {
                (small, magic)
            };
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(5).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::FlatMap, 2).unwrap(),
                    key,
                    value,
                    proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                    proof.fragment_magic_lease_id(id.get()).unwrap(),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::FlatMap,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(3).unwrap(),
                        FragmentObjectShape::MagicRef,
                    ),
                ],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let drop_probe = Arc::new(());
            let weak = Arc::downgrade(&drop_probe);
            candidate.install_drop_probe(drop_probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let sealed = self
                .fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap();
            (sealed, weak)
        }

        fn sealed_two_magic(&self, identity: Ref, payload: MagicPayload) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_magic_source(identity, payload)
                .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let first_id = manifest
                .acquire_magic(&source, segment, WordOffset::new(1).unwrap())
                .unwrap();
            let second_id = manifest
                .acquire_magic(&source, segment, WordOffset::new(3).unwrap())
                .unwrap();
            drop(source);
            let words = [first_id, second_id]
                .into_iter()
                .flat_map(|id| {
                    [
                        proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                        proof.fragment_magic_lease_id(id.get()).unwrap(),
                    ]
                })
                .collect();
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(4).unwrap(),
                words,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::MagicRef,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::MagicRef,
                    ),
                ],
            );
            let roots = [0, 2]
                .map(|offset| {
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        segment,
                        WordOffset::new(offset).unwrap(),
                    )
                })
                .into();
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_resource_magic(
            &self,
            resource: ResourceRef,
            identity: Ref,
            payload: MagicPayload,
            magic_entry_first: bool,
        ) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let resource_source = self
                .fragment_domain
                .begin_resource_source(resource)
                .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
            let magic_source = self
                .fragment_domain
                .begin_magic_source(identity, payload)
                .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let (resource_id, magic_id) = if magic_entry_first {
                let magic_id = manifest
                    .acquire_magic(&magic_source, segment, WordOffset::new(1).unwrap())
                    .unwrap();
                let resource_id = manifest
                    .acquire_resource(&resource_source, segment, WordOffset::new(3).unwrap())
                    .unwrap();
                (resource_id, magic_id)
            } else {
                let resource_id = manifest
                    .acquire_resource(&resource_source, segment, WordOffset::new(1).unwrap())
                    .unwrap();
                let magic_id = manifest
                    .acquire_magic(&magic_source, segment, WordOffset::new(3).unwrap())
                    .unwrap();
                (resource_id, magic_id)
            };
            drop(resource_source);
            drop(magic_source);
            let resource_words = [
                proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                proof.fragment_resource_lease_id(resource_id.get()).unwrap(),
            ];
            let magic_words = [
                proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                proof.fragment_magic_lease_id(magic_id.get()).unwrap(),
            ];
            let (words, shapes) = if magic_entry_first {
                (
                    [magic_words, resource_words].concat(),
                    [FragmentObjectShape::MagicRef, FragmentObjectShape::Resource],
                )
            } else {
                (
                    [resource_words, magic_words].concat(),
                    [FragmentObjectShape::Resource, FragmentObjectShape::MagicRef],
                )
            };
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(4).unwrap(),
                words,
                vec![
                    proof.fragment_object_start(WordOffset::new(0).unwrap(), shapes[0]),
                    proof.fragment_object_start(WordOffset::new(2).unwrap(), shapes[1]),
                ],
            );
            let roots = [0, 2]
                .map(|offset| {
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        segment,
                        WordOffset::new(offset).unwrap(),
                    )
                })
                .into();
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_many_magic(
            &self,
            identity: Ref,
            payload: MagicPayload,
            count: usize,
        ) -> SealedUniqueFragment {
            assert!(count > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_magic_source(identity, payload)
                .unwrap_or_else(|_| panic!("fixture MagicRef owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let tuple_words = 1 + count;
            let mut words = Vec::new();
            words.push(
                proof
                    .fragment_header(ObjectKind::Tuple, count as u64)
                    .unwrap(),
            );
            for index in 0..count {
                let object_offset = tuple_words + index * 2;
                words.push(proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(object_offset as u64).unwrap(),
                ));
            }
            let mut starts =
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )];
            for index in 0..count {
                let object_offset = tuple_words + index * 2;
                let id = manifest
                    .acquire_magic(
                        &source,
                        segment,
                        WordOffset::new((object_offset + 1) as u64).unwrap(),
                    )
                    .unwrap();
                starts.push(proof.fragment_object_start(
                    WordOffset::new(object_offset as u64).unwrap(),
                    FragmentObjectShape::MagicRef,
                ));
                words.extend([
                    proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                    proof.fragment_magic_lease_id(id.get()).unwrap(),
                ]);
            }
            drop(source);
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(words.len() as u64).unwrap(),
                words,
                starts,
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_many_resources(
            &self,
            resource: ResourceRef,
            count: usize,
        ) -> SealedUniqueFragment {
            assert!(count > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_resource_source(resource)
                .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let tuple_words = 1 + count;
            let mut words = Vec::new();
            words.push(
                proof
                    .fragment_header(ObjectKind::Tuple, count as u64)
                    .unwrap(),
            );
            for index in 0..count {
                let object_offset = tuple_words + index * 2;
                words.push(proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(object_offset as u64).unwrap(),
                ));
            }
            let mut starts =
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )];
            for index in 0..count {
                let object_offset = tuple_words + index * 2;
                let id = manifest
                    .acquire_resource(
                        &source,
                        segment,
                        WordOffset::new((object_offset + 1) as u64).unwrap(),
                    )
                    .unwrap();
                starts.push(proof.fragment_object_start(
                    WordOffset::new(object_offset as u64).unwrap(),
                    FragmentObjectShape::Resource,
                ));
                words.extend([
                    proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                    proof.fragment_resource_lease_id(id.get()).unwrap(),
                ]);
            }
            drop(source);
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(words.len() as u64).unwrap(),
                words,
                starts,
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_mixed_binary_resource(
            &self,
            storage: BinaryStorage,
            resource: ResourceRef,
            resource_entry_first: bool,
        ) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let binary_source = self
                .fragment_domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("fixture binary owner must capture"));
            let resource_source = self
                .fragment_domain
                .begin_resource_source(resource)
                .unwrap_or_else(|_| panic!("fixture Resource owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let (binary_id, resource_id) = if resource_entry_first {
                let resource_id = manifest
                    .acquire_resource(&resource_source, segment, WordOffset::new(6).unwrap())
                    .unwrap();
                let binary_id = manifest
                    .acquire(&binary_source, segment, WordOffset::new(4).unwrap())
                    .unwrap();
                (binary_id, resource_id)
            } else {
                let binary_id = manifest
                    .acquire(&binary_source, segment, WordOffset::new(4).unwrap())
                    .unwrap();
                let resource_id = manifest
                    .acquire_resource(&resource_source, segment, WordOffset::new(6).unwrap())
                    .unwrap();
                (binary_id, resource_id)
            };
            drop(binary_source);
            drop(resource_source);
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(7).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                    proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
                    proof.fragment_bigint_limb(520),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(u64::from(binary_id.get().get())),
                    proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                    proof.fragment_resource_lease_id(resource_id.get()).unwrap(),
                ],
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Binary,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(5).unwrap(),
                        FragmentObjectShape::Resource,
                    ),
                ],
            );
            let roots = [0, 5]
                .map(|offset| {
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        segment,
                        WordOffset::new(offset).unwrap(),
                    )
                })
                .into();
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_leased_binary(
            &self,
            storage: BinaryStorage,
            kind: ObjectKind,
            bit_len: u64,
            bit_start: u64,
            root_aliases: usize,
        ) -> SealedUniqueFragment {
            assert!(root_aliases > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let shape = match kind {
                ObjectKind::Binary => FragmentObjectShape::Binary,
                ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
                _ => panic!("a leased binary fixture needs a binary family"),
            };
            let source = self
                .fragment_domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("fixture owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let id = manifest
                .acquire(&source, segment, WordOffset::new(4).unwrap())
                .unwrap();
            drop(source);
            let words = vec![
                proof.fragment_header(kind, 4).unwrap(),
                proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
                proof.fragment_bigint_limb(bit_len),
                proof.fragment_bigint_limb(bit_start),
                proof.fragment_bigint_limb(u64::from(id.get().get())),
            ];
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(5).unwrap(),
                words,
                vec![proof.fragment_object_start(WordOffset::new(0).unwrap(), shape)],
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate =
                proof.fragment_storage_seal_candidate(vec![structural], vec![root; root_aliases]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_two_leased_binaries(&self, storage: BinaryStorage) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("fixture owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let first_id = manifest
                .acquire(&source, segment, WordOffset::new(4).unwrap())
                .unwrap();
            let second_id = manifest
                .acquire(&source, segment, WordOffset::new(9).unwrap())
                .unwrap();
            drop(source);
            let mut words = Vec::new();
            for id in [first_id, second_id] {
                words.extend([
                    proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                    proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
                    proof.fragment_bigint_limb(520),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(u64::from(id.get().get())),
                ]);
            }
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(10).unwrap(),
                words,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Binary,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(5).unwrap(),
                        FragmentObjectShape::Binary,
                    ),
                ],
            );
            let roots = [0, 5]
                .map(|offset| {
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        segment,
                        WordOffset::new(offset).unwrap(),
                    )
                })
                .into();
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_many_leased_binaries(
            &self,
            storage: BinaryStorage,
            count: usize,
        ) -> SealedUniqueFragment {
            assert!(count > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let source = self
                .fragment_domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("fixture owner must capture"));
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let tuple_words = 1 + count;
            let mut words = Vec::new();
            words.push(
                proof
                    .fragment_header(ObjectKind::Tuple, count as u64)
                    .unwrap(),
            );
            for index in 0..count {
                let object_offset = tuple_words + index * 5;
                words.push(proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(object_offset as u64).unwrap(),
                ));
            }
            let mut starts = Vec::new();
            starts.push(
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            );
            for index in 0..count {
                let object_offset = tuple_words + index * 5;
                let id = manifest
                    .acquire(
                        &source,
                        segment,
                        WordOffset::new((object_offset + 4) as u64).unwrap(),
                    )
                    .unwrap();
                starts.push(proof.fragment_object_start(
                    WordOffset::new(object_offset as u64).unwrap(),
                    FragmentObjectShape::Binary,
                ));
                words.extend([
                    proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                    proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
                    proof.fragment_bigint_limb(520),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_bigint_limb(u64::from(id.get().get())),
                ]);
            }
            drop(source);
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(words.len() as u64).unwrap(),
                words,
                starts,
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_alias_numeric_graph(&self) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let words = vec![
                proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(4).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Cons,
                    segment,
                    WordOffset::new(4).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(6).unwrap(),
                ),
                proof.fragment_small(7).unwrap(),
                proof.fragment_nil(),
                proof.fragment_header(ObjectKind::Float, 1).unwrap(),
                proof.fragment_float_payload(-0.0).unwrap(),
                proof.fragment_header(ObjectKind::BigInt, 3).unwrap(),
                proof.fragment_bigint_sign(super::super::super::FragmentBigIntSign::Negative),
                proof.fragment_bigint_limb(9),
                proof.fragment_bigint_limb(1),
            ];
            let extent = WordCount::new(words.len() as u64).unwrap();
            let starts = vec![
                proof
                    .fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
                proof.fragment_object_start(WordOffset::new(4).unwrap(), FragmentObjectShape::Cons),
                proof
                    .fragment_object_start(WordOffset::new(6).unwrap(), FragmentObjectShape::Float),
                proof.fragment_object_start(
                    WordOffset::new(8).unwrap(),
                    FragmentObjectShape::BigInt,
                ),
            ];
            let structural = proof.structural_fragment_segment(segment, extent, words, starts);
            let roots = [
                (FragmentRootShape::Boxed, 0),
                (FragmentRootShape::Boxed, 0),
                (FragmentRootShape::Cons, 4),
                (FragmentRootShape::Boxed, 6),
                (FragmentRootShape::Boxed, 8),
            ]
            .into_iter()
            .map(|(shape, offset)| {
                proof.fragment_root_location(shape, segment, WordOffset::new(offset).unwrap())
            })
            .collect();
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_local_identity_graph(&self) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let first = SegmentId::new(1).unwrap();
            let second = SegmentId::new(2).unwrap();
            let first_words = vec![
                proof.fragment_header(ObjectKind::Tuple, 5).unwrap(),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    first,
                    WordOffset::new(6).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    first,
                    WordOffset::new(6).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    second,
                    WordOffset::new(0).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    second,
                    WordOffset::new(2).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Cons,
                    first,
                    WordOffset::new(12).unwrap(),
                ),
                proof.fragment_header(ObjectKind::Ref, 5).unwrap(),
                proof.fragment_bigint_limb((1 << 18) - 1),
                proof.fragment_bigint_limb((1 << 16) | (1 << 17)),
                proof.fragment_bigint_limb(u64::from(u32::MAX)),
                proof.fragment_bigint_limb(0x43),
                proof.fragment_bigint_limb(0),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    first,
                    WordOffset::new(6).unwrap(),
                ),
                proof.fragment_nil(),
            ];
            let first_structural = proof.structural_fragment_segment(
                first,
                WordCount::new(first_words.len() as u64).unwrap(),
                first_words,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Tuple,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(6).unwrap(),
                        FragmentObjectShape::Ref,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(12).unwrap(),
                        FragmentObjectShape::Cons,
                    ),
                ],
            );
            let second_words = vec![
                proof.fragment_header(ObjectKind::Port, 1).unwrap(),
                proof.fragment_bigint_limb((1 << 60) - 1),
                proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
                proof.fragment_bigint_limb((1 << 28) - 1),
                proof.fragment_bigint_limb(u64::from(u32::MAX)),
            ];
            let second_structural = proof.structural_fragment_segment(
                second,
                WordCount::new(second_words.len() as u64).unwrap(),
                second_words,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Port,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(2).unwrap(),
                        FragmentObjectShape::Pid,
                    ),
                ],
            );
            let roots = [
                (FragmentRootShape::Boxed, first, 0),
                (FragmentRootShape::Boxed, first, 0),
                (FragmentRootShape::Boxed, first, 6),
                (FragmentRootShape::Boxed, second, 0),
                (FragmentRootShape::Boxed, second, 2),
                (FragmentRootShape::Cons, first, 12),
            ]
            .into_iter()
            .map(|(shape, segment, offset)| {
                proof.fragment_root_location(shape, segment, WordOffset::new(offset).unwrap())
            })
            .collect();
            let candidate = proof
                .fragment_storage_seal_candidate(vec![first_structural, second_structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_external_identity_graph(
            &self,
        ) -> (
            SealedUniqueFragment,
            Weak<()>,
            ExternalNodeLease,
            NodeName,
            u32,
        ) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let node = NodeName::parse("fragment-b5-external@identity.test").unwrap();
            let creation = 53;
            let lease = ExternalNodeLease::acquire(node.clone(), creation);
            let reference = Ref::external_with_lease(
                erly_symbols::Ref::new(Atom::known(node.as_str()), creation, &[59, 61, 67])
                    .unwrap(),
                lease.clone(),
            );
            let port = Port::external_with_lease(
                erly_symbols::Port::new(Atom::known(node.as_str()), 71, creation),
                lease.clone(),
            );
            let pid = Pid::external_with_lease(
                erly_symbols::Pid::new(Atom::known(node.as_str()), 73, 79, creation),
                lease.clone(),
            );
            let ref_source = self
                .fragment_domain
                .begin_external_ref_source(reference)
                .unwrap();
            let port_source = self
                .fragment_domain
                .begin_external_port_source(port)
                .unwrap();
            let pid_source = self.fragment_domain.begin_external_pid_source(pid).unwrap();
            let mut manifest = self.fragment_domain.begin_manifest().unwrap();
            let ref_id = manifest
                .acquire_external_identity(&ref_source, segment, WordOffset::new(7).unwrap())
                .unwrap();
            let port_id = manifest
                .acquire_external_identity(&port_source, segment, WordOffset::new(10).unwrap())
                .unwrap();
            let pid_id = manifest
                .acquire_external_identity(&pid_source, segment, WordOffset::new(13).unwrap())
                .unwrap();
            drop((ref_source, port_source, pid_source));
            let marker =
                super::super::super::structural_fragment::FRAGMENT_EXTERNAL_IDENTITY_MARKER;
            let words = vec![
                proof.fragment_header(ObjectKind::Tuple, 4).unwrap(),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(5).unwrap(),
                ),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(5).unwrap(),
                ),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(8).unwrap(),
                ),
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(11).unwrap(),
                ),
                proof.fragment_header(ObjectKind::Ref, 2).unwrap(),
                proof.fragment_bigint_limb(marker),
                proof.fragment_bigint_limb(u64::from(ref_id.get().get())),
                proof.fragment_header(ObjectKind::Port, 2).unwrap(),
                proof.fragment_bigint_limb(marker),
                proof.fragment_bigint_limb(u64::from(port_id.get().get())),
                proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
                proof.fragment_bigint_limb(marker),
                proof.fragment_bigint_limb(u64::from(pid_id.get().get())),
            ];
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(words.len() as u64).unwrap(),
                words,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Tuple,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(5).unwrap(),
                        FragmentObjectShape::Ref,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(8).unwrap(),
                        FragmentObjectShape::Port,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(11).unwrap(),
                        FragmentObjectShape::Pid,
                    ),
                ],
            );
            let roots = [
                (FragmentRootShape::Boxed, 0),
                (FragmentRootShape::Boxed, 0),
                (FragmentRootShape::Boxed, 5),
                (FragmentRootShape::Boxed, 8),
                (FragmentRootShape::Boxed, 11),
            ]
            .into_iter()
            .map(|(shape, offset)| {
                proof.fragment_root_location(shape, segment, WordOffset::new(offset).unwrap())
            })
            .collect();
            let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let probe = Arc::new(());
            let weak = Arc::downgrade(&probe);
            candidate.install_drop_probe(probe);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            let fragment = self
                .fragment_domain
                .begin_local(storage, manifest.seal())
                .unwrap()
                .seal()
                .unwrap();
            (fragment, weak, lease, node, creation)
        }

        fn sealed_reference_shape_graph(&self) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let words = vec![
                proof.fragment_header(ObjectKind::Tuple, 7).unwrap(),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(8).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(10).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(16).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(22).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(28).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(32).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(36).unwrap(),
                ),
                proof.fragment_header(ObjectKind::Ref, 1).unwrap(),
                proof.fragment_bigint_limb(11),
                proof.fragment_header(ObjectKind::Ref, 5).unwrap(),
                proof.fragment_bigint_limb(11),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(0),
                proof.fragment_header(ObjectKind::Ref, 5).unwrap(),
                proof.fragment_bigint_limb(1),
                proof.fragment_bigint_limb(1 << 16),
                proof.fragment_bigint_limb(3),
                proof.fragment_bigint_limb(0x43),
                proof.fragment_bigint_limb(0),
                proof.fragment_header(ObjectKind::Ref, 5).unwrap(),
                proof.fragment_bigint_limb(1),
                proof.fragment_bigint_limb((1 << 16) | (1 << 17)),
                proof.fragment_bigint_limb(3),
                proof.fragment_bigint_limb(0x43),
                proof.fragment_bigint_limb(0),
                proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
                proof.fragment_bigint_limb(7),
                proof.fragment_bigint_limb(1 << 16),
                proof.fragment_bigint_limb(3),
                proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
                proof.fragment_bigint_limb(7),
                proof.fragment_bigint_limb(1 << 17),
                proof.fragment_bigint_limb(3),
                proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
                proof.fragment_bigint_limb(7),
                proof.fragment_bigint_limb((1 << 16) | (1 << 17)),
                proof.fragment_bigint_limb(3),
            ];
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(words.len() as u64).unwrap(),
                words,
                [
                    (0, FragmentObjectShape::Tuple),
                    (8, FragmentObjectShape::Ref),
                    (10, FragmentObjectShape::Ref),
                    (16, FragmentObjectShape::Ref),
                    (22, FragmentObjectShape::Ref),
                    (28, FragmentObjectShape::Ref),
                    (32, FragmentObjectShape::Ref),
                    (36, FragmentObjectShape::Ref),
                ]
                .map(|(offset, shape)| {
                    proof.fragment_object_start(WordOffset::new(offset).unwrap(), shape)
                })
                .into(),
            );
            let roots = [0, 8, 10, 16, 22, 28, 32, 36]
                .map(|offset| {
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        segment,
                        WordOffset::new(offset).unwrap(),
                    )
                })
                .into();
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_identity_roots(&self) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let words = vec![
                proof.fragment_header(ObjectKind::Ref, 1).unwrap(),
                proof.fragment_bigint_limb(17),
                proof.fragment_header(ObjectKind::Port, 1).unwrap(),
                proof.fragment_bigint_limb(29),
                proof.fragment_header(ObjectKind::Pid, 2).unwrap(),
                proof.fragment_bigint_limb(31),
                proof.fragment_bigint_limb(37),
            ];
            let starts = [
                (0, FragmentObjectShape::Ref),
                (2, FragmentObjectShape::Port),
                (4, FragmentObjectShape::Pid),
            ]
            .map(|(offset, shape)| {
                proof.fragment_object_start(WordOffset::new(offset).unwrap(), shape)
            })
            .into();
            let roots = [0, 2, 4]
                .map(|offset| {
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        segment,
                        WordOffset::new(offset).unwrap(),
                    )
                })
                .into();
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(words.len() as u64).unwrap(),
                words,
                starts,
            );
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_native_record_graph(&self) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let first = SegmentId::new(1).unwrap();
            let second = SegmentId::new(2).unwrap();
            let module = crate::atom_registry::intern("fragment_record_module").index();
            let name = crate::atom_registry::intern("fragment_record_name").index();
            let field_low = crate::atom_registry::intern("fragment_record_field_low").index();
            let field_high = crate::atom_registry::intern("fragment_record_field_high").index();
            let value_atom = crate::atom_registry::intern("fragment_record_value_atom").index();
            assert!(field_low < field_high);
            let first_words = vec![
                proof.fragment_header(ObjectKind::NativeRecord, 9).unwrap(),
                proof.fragment_atom(module).unwrap(),
                proof.fragment_atom(name).unwrap(),
                proof.fragment_bigint_limb(1),
                proof.fragment_atom(field_high).unwrap(),
                proof.fragment_atom(field_low).unwrap(),
                proof.fragment_atom(field_high).unwrap(),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    second,
                    WordOffset::new(0).unwrap(),
                ),
                proof.fragment_small(42).unwrap(),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    second,
                    WordOffset::new(0).unwrap(),
                ),
                proof.fragment_header(ObjectKind::NativeRecord, 3).unwrap(),
                proof.fragment_atom(module).unwrap(),
                proof.fragment_atom(name).unwrap(),
                proof.fragment_bigint_limb(0),
            ];
            let first_structural = proof.structural_fragment_segment(
                first,
                WordCount::new(first_words.len() as u64).unwrap(),
                first_words,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::NativeRecord,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(10).unwrap(),
                        FragmentObjectShape::NativeRecord,
                    ),
                ],
            );
            let second_words = vec![
                proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
                proof.fragment_atom(value_atom).unwrap(),
                proof.fragment_nil(),
            ];
            let second_structural = proof.structural_fragment_segment(
                second,
                WordCount::new(second_words.len() as u64).unwrap(),
                second_words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Tuple,
                )],
            );
            let roots = [(first, 0), (first, 0), (first, 10), (second, 0)]
                .into_iter()
                .map(|(segment, offset)| {
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        segment,
                        WordOffset::new(offset).unwrap(),
                    )
                })
                .collect();
            let candidate = proof
                .fragment_storage_seal_candidate(vec![first_structural, second_structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_native_record_chain(&self, depth: usize) -> SealedUniqueFragment {
            assert!(depth > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let module = crate::atom_registry::intern("fragment_chain_module").index();
            let name = crate::atom_registry::intern("fragment_chain_name").index();
            let field = crate::atom_registry::intern("fragment_chain_field").index();
            let mut words = Vec::with_capacity(depth * 6);
            let mut starts = Vec::with_capacity(depth);
            for index in 0..depth {
                let offset = index * 6;
                starts.push(proof.fragment_object_start(
                    WordOffset::new(offset as u64).unwrap(),
                    FragmentObjectShape::NativeRecord,
                ));
                words.extend([
                    proof.fragment_header(ObjectKind::NativeRecord, 5).unwrap(),
                    proof.fragment_atom(module).unwrap(),
                    proof.fragment_atom(name).unwrap(),
                    proof.fragment_bigint_limb(0),
                    proof.fragment_atom(field).unwrap(),
                    if index + 1 == depth {
                        proof.fragment_nil()
                    } else {
                        proof.fragment_local(
                            super::super::super::FragmentReferenceKind::Boxed,
                            segment,
                            WordOffset::new((offset + 6) as u64).unwrap(),
                        )
                    },
                ]);
            }
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(words.len() as u64).unwrap(),
                words,
                starts,
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_two_segment_alias_graph(&self) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let first = SegmentId::new(1).unwrap();
            let second = SegmentId::new(2).unwrap();
            let first_words = vec![
                proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Cons,
                    first,
                    WordOffset::new(4).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Cons,
                    first,
                    WordOffset::new(4).unwrap(),
                ),
                proof.fragment_local(
                    super::super::super::FragmentReferenceKind::Boxed,
                    second,
                    WordOffset::new(0).unwrap(),
                ),
                proof.fragment_small(19).unwrap(),
                proof.fragment_nil(),
            ];
            let first_structural = proof.structural_fragment_segment(
                first,
                WordCount::new(first_words.len() as u64).unwrap(),
                first_words,
                vec![
                    proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Tuple,
                    ),
                    proof.fragment_object_start(
                        WordOffset::new(4).unwrap(),
                        FragmentObjectShape::Cons,
                    ),
                ],
            );
            let second_words = vec![
                proof.fragment_header(ObjectKind::BigInt, 3).unwrap(),
                proof.fragment_bigint_sign(super::super::super::FragmentBigIntSign::Positive),
                proof.fragment_bigint_limb(17),
                proof.fragment_bigint_limb(3),
            ];
            let second_structural = proof.structural_fragment_segment(
                second,
                WordCount::new(second_words.len() as u64).unwrap(),
                second_words,
                vec![proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::BigInt,
                )],
            );
            let roots = [
                (FragmentRootShape::Boxed, first, 0),
                (FragmentRootShape::Boxed, first, 0),
                (FragmentRootShape::Cons, first, 4),
            ]
            .into_iter()
            .map(|(shape, segment, offset)| {
                proof.fragment_root_location(shape, segment, WordOffset::new(offset).unwrap())
            })
            .collect();
            let candidate = proof
                .fragment_storage_seal_candidate(vec![first_structural, second_structural], roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_deep_cons_chain(&self, depth: usize) -> SealedUniqueFragment {
            assert!(depth > 0);
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let mut words = Vec::with_capacity(depth * 2);
            let mut starts = Vec::with_capacity(depth);
            for index in 0..depth {
                starts.push(proof.fragment_object_start(
                    WordOffset::new((index * 2) as u64).unwrap(),
                    FragmentObjectShape::Cons,
                ));
                words.push(proof.fragment_small(index as i64).unwrap());
                if index + 1 == depth {
                    words.push(proof.fragment_nil());
                } else {
                    words.push(proof.fragment_local(
                        super::super::super::FragmentReferenceKind::Cons,
                        segment,
                        WordOffset::new(((index + 1) * 2) as u64).unwrap(),
                    ));
                }
            }
            let structural = proof.structural_fragment_segment(
                segment,
                WordCount::new(words.len() as u64).unwrap(),
                words,
                starts,
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Cons,
                segment,
                WordOffset::new(0).unwrap(),
            );
            let candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }

        fn sealed_roots_beyond_compact_segment_envelope(&self) -> SealedUniqueFragment {
            let proof = execution_word_proof();
            let mut segments = Vec::with_capacity(513);
            let mut roots = Vec::with_capacity(514);
            for raw_segment in 1..=513 {
                let segment = SegmentId::new(raw_segment).unwrap();
                let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
                segments.push(proof.structural_fragment_segment(
                    segment,
                    WordCount::new(1).unwrap(),
                    words,
                    vec![proof.fragment_object_start(
                        WordOffset::new(0).unwrap(),
                        FragmentObjectShape::Tuple,
                    )],
                ));
                roots.push(proof.fragment_root_location(
                    FragmentRootShape::Boxed,
                    segment,
                    WordOffset::new(0).unwrap(),
                ));
            }
            roots.insert(1, roots[0]);
            let candidate = proof.fragment_storage_seal_candidate(segments, roots);
            let (storage, _) = candidate.seal().unwrap().into_parts();
            self.fragment_domain
                .begin_local(
                    storage,
                    self.fragment_domain.empty_local_manifest().unwrap(),
                )
                .unwrap()
                .seal()
                .unwrap()
        }
    }

    #[test]
    fn fragment_heap_copy_installs_inline_binary_families_without_a_cold_owner() {
        for (kind, bit_len, data) in [
            (ObjectKind::Binary, 0, vec![]),
            (ObjectKind::Binary, 8, vec![0xa5_u64 << 56]),
            (ObjectKind::Binary, 512, vec![0x0123_4567_89ab_cdef; 8]),
            (ObjectKind::BitBinary, 1, vec![1_u64 << 63]),
            (ObjectKind::BitBinary, 511, {
                let mut data = vec![u64::MAX; 8];
                data[7] &= u64::MAX << 1;
                data
            }),
        ] {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let fragment = fragments.sealed_inline_binary(kind, bit_len, &data);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = owner
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .unwrap_or_else(|_| panic!("inline Fragment binary copy must succeed"));
            assert_eq!(success.exported_roots.len(), 1);
            let root = success.exported_roots[0];
            assert!(matches!(
                root.decode().unwrap(),
                DecodedExecutionWord::Direct(DirectReference {
                    kind: DirectKind::Boxed,
                    ..
                })
            ));
            let projection = owner_projection_state(&success.owner);
            assert_eq!(
                projection.requested_bytes,
                match data.len() {
                    0 => 112,
                    1 => 120,
                    8 => 176,
                    _ => unreachable!("the inline boundary cohort is closed"),
                }
            );
            assert_eq!(projection.descriptor.young_len, 3 + data.len());
            assert_eq!(projection.descriptor.cold_len, 0);
            assert_eq!(projection.direct_words[0].2, DirectStartShape::Boxed);
            assert_eq!(
                projection.direct_words[0].3,
                ObjectStorageWord::header(kind, (2 + data.len()) as u64).unwrap()
            );
            assert_eq!(
                projection.direct_words[1].3,
                ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE)
            );
            assert_eq!(
                projection.direct_words[2].3,
                ObjectStorageWord::from_raw(bit_len)
            );
            for (index, raw) in data.iter().copied().enumerate() {
                assert_eq!(
                    projection.direct_words[index + 3].3,
                    ObjectStorageWord::from_raw(raw)
                );
            }
            assert_eq!(
                success.owner.scan_binary_vheap(&[root]).unwrap(),
                B5BinaryVHeapScan::default()
            );
            success.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_installs_one_fresh_lease_for_aliased_binary_locus() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let bytes: Arc<[u8]> = Arc::from(vec![0xa5; 65]);
        let fragment = fragments.sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            ObjectKind::Binary,
            520,
            0,
            2,
        );
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("leased Fragment binary copy must succeed"));
        assert_eq!(success.exported_roots.len(), 2);
        assert_eq!(success.exported_roots[0], success.exported_roots[1]);
        let projection = owner_projection_state(&success.owner);
        assert_eq!(projection.requested_bytes, 184);
        assert_eq!(projection.descriptor.young_len, 6);
        assert_eq!(projection.descriptor.cold_len, 1);
        assert_eq!(projection.direct_words[0].2, DirectStartShape::Boxed);
        assert_eq!(
            projection.direct_words[0].3,
            ObjectStorageWord::header(ObjectKind::Binary, 5).unwrap()
        );
        assert_eq!(
            projection.direct_words[1].3,
            ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED)
        );
        assert_eq!(
            projection.direct_words[2].3,
            ObjectStorageWord::from_raw(520)
        );
        assert_eq!(projection.direct_words[3].3, ObjectStorageWord::from_raw(0));
        assert_eq!(
            projection.direct_words[4].3,
            ObjectStorageWord::execution(external_word(1))
        );
        assert_eq!(
            projection.direct_words[5].3,
            ObjectStorageWord::from_raw(DescriptorSlotGeneration::INITIAL.get())
        );
        let DescriptorProjectionState::BinaryLease {
            reference,
            retained_bytes,
            generation,
            ..
        } = projection.descriptors[0]
        else {
            panic!("imported support slot must own a binary lease")
        };
        assert_eq!(reference.one_based_slot, NonZeroU32::MIN);
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        assert_eq!(retained_bytes, 65);
        assert_eq!(generation, BinaryLeaseGeneration::Young);
        assert_eq!(
            success
                .owner
                .scan_binary_vheap(&[success.exported_roots[0]])
                .unwrap(),
            B5BinaryVHeapScan {
                young_words: 8,
                young_leases: 1,
                ..Default::default()
            }
        );
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            1
        );
        drop(bytes);
        success.owner.close();
    }

    #[test]
    fn fragment_heap_copy_resource_aliases_share_one_fresh_cold_slot() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let identity = alias.as_ptr().addr();
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_resource(resource_ref, 2);
        assert_eq!(alias.strong_count(), 2);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("aliased Fragment Resource copy must succeed"));
        assert_eq!(success.exported_roots.as_ref(), [external_word(1); 2]);
        assert_eq!(alias.strong_count(), 2);
        let projection = owner_projection_state(&success.owner);
        assert_eq!(projection.requested_bytes, 128);
        assert_eq!(projection.descriptor.young_len, 0);
        assert_eq!(projection.descriptor.cold_len, 1);
        assert!(projection.direct_words.is_empty());
        let DescriptorProjectionState::Resource {
            reference,
            identity: observed_identity,
            closed,
        } = projection.descriptors[0]
        else {
            panic!("the imported locus must own a Resource descriptor")
        };
        assert_eq!(reference.one_based_slot, NonZeroU32::MIN);
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        assert_eq!(reference.kind, DescriptorRecordKind::ResidentResource);
        assert_eq!(observed_identity, identity);
        assert!(!closed);
        match success.owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                assert!(descriptor.resource.ptr_eq(&alias));
                assert_eq!(descriptor.resource.type_name(), alias.type_name());
            }
            _ => panic!("the fresh slot must project the Resource owner"),
        }
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.resource,
            manifest_before.acquired.resource + 1
        );
        assert_eq!(
            manifest_after.released.resource,
            manifest_before.released.resource + 1
        );
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        success.owner.close();
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fragment_heap_copy_distinct_resource_loci_keep_distinct_slots_and_state() {
        for initially_closed in [false, true] {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let (resource_ref, close_calls, drops) = resource_fixture(None);
            let alias = resource_ref.clone();
            if initially_closed {
                alias.close();
            }
            let identity = alias.as_ptr().addr();
            let fragment = fragments.sealed_two_resources(resource_ref);
            assert_eq!(alias.strong_count(), 3);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = owner
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .unwrap_or_else(|_| panic!("distinct Fragment Resource loci must copy"));
            assert_eq!(
                success.exported_roots.as_ref(),
                [external_word(1), external_word(2)]
            );
            assert_eq!(alias.strong_count(), 3);
            let projection = owner_projection_state(&success.owner);
            assert_eq!(projection.requested_bytes, 176);
            assert_eq!(projection.descriptor.young_len, 0);
            assert_eq!(projection.descriptor.cold_len, 2);
            assert!(projection.direct_words.is_empty());
            for (index, descriptor) in projection.descriptors.iter().enumerate() {
                let DescriptorProjectionState::Resource {
                    reference,
                    identity: observed_identity,
                    closed,
                } = descriptor
                else {
                    panic!("each distinct locus must own a Resource descriptor")
                };
                assert_eq!(reference.one_based_slot.get() as usize, index + 1);
                assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
                assert_eq!(reference.kind, DescriptorRecordKind::ResidentResource);
                assert_eq!(*observed_identity, identity);
                assert_eq!(*closed, initially_closed);
            }
            assert_eq!(
                close_calls.load(Ordering::SeqCst),
                usize::from(initially_closed)
            );
            success.owner.close();
            assert_eq!(alias.strong_count(), 1);
            assert_eq!(
                close_calls.load(Ordering::SeqCst),
                usize::from(initially_closed)
            );
            drop(alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fragment_heap_copy_mixed_binary_resource_order_is_manifest_independent() {
        for resource_entry_first in [false, true] {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let bytes: Arc<[u8]> = Arc::from(vec![0x5c; 65]);
            let (resource_ref, close_calls, drops) = resource_fixture(None);
            let alias = resource_ref.clone();
            let identity = alias.as_ptr().addr();
            let fragment = fragments.sealed_mixed_binary_resource(
                BinaryStorage::ordinary(Arc::clone(&bytes)),
                resource_ref,
                resource_entry_first,
            );
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = owner
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .unwrap_or_else(|_| panic!("mixed Fragment owners must copy"));
            assert_eq!(success.exported_roots.len(), 2);
            assert!(matches!(
                success.exported_roots[0].decode().unwrap(),
                DecodedExecutionWord::Direct(DirectReference {
                    kind: DirectKind::Boxed,
                    ..
                })
            ));
            assert_eq!(success.exported_roots[1], external_word(2));
            let projection = owner_projection_state(&success.owner);
            assert_eq!(projection.requested_bytes, 232);
            assert_eq!(projection.descriptor.young_len, 6);
            assert_eq!(projection.descriptor.cold_len, 2);
            assert!(matches!(
                projection.descriptors[0],
                DescriptorProjectionState::BinaryLease { .. }
            ));
            let DescriptorProjectionState::Resource {
                reference,
                identity: observed_identity,
                closed,
            } = projection.descriptors[1]
            else {
                panic!("the Resource root must select the second cold slot")
            };
            assert_eq!(reference.one_based_slot.get(), 2);
            assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
            assert_eq!(observed_identity, identity);
            assert!(!closed);
            assert_eq!(Arc::strong_count(&bytes), 2);
            assert_eq!(alias.strong_count(), 2);
            success.owner.close();
            assert_eq!(Arc::strong_count(&bytes), 1);
            assert_eq!(alias.strong_count(), 1);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            drop(alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fragment_heap_copy_resource_import_has_exact_inhabited_layout_delta() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for (resource_count, expected_bytes, expected_cold_len) in [(1, 288, 2), (2, 320, 3)] {
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                    old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 4,
                },
            )
            .unwrap();
            let before = owner_projection_state(&owner);
            assert_eq!(before.requested_bytes, 256);
            let existing_roots = vec![
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                    .unwrap(),
                external_word(1),
            ]
            .into_boxed_slice();
            let (resource_ref, close_calls, drops) = resource_fixture(None);
            let alias = resource_ref.clone();
            let fragment = if resource_count == 1 {
                fragments.sealed_resource(resource_ref, 1)
            } else {
                fragments.sealed_two_resources(resource_ref)
            };
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = owner
                .install_fragment_copy(&domain.lease, existing_roots, transit)
                .unwrap_or_else(|_| panic!("the inhabited Resource import must install"));
            let after = owner_projection_state(&success.owner);
            assert_eq!(after.requested_bytes, expected_bytes);
            assert_eq!(
                after.requested_bytes - before.requested_bytes,
                resource_count * size_of::<ResidentResourceDescriptor>()
            );
            assert_eq!(after.descriptor.young_len, 3);
            assert_eq!(after.descriptor.young_capacity, 7);
            assert_eq!(after.descriptor.cold_len, expected_cold_len);
            assert_eq!(after.descriptor.cold_capacity, 4);
            assert_eq!(success.existing_roots.len(), 2);
            assert_eq!(success.exported_roots.len(), resource_count);
            assert_eq!(alias.strong_count(), resource_count + 1);
            success.owner.close();
            assert_eq!(alias.strong_count(), 1);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            drop(alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fragment_heap_copy_magic_aliases_and_distinct_loci_have_exact_cold_geometry() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);

        let identity = Ref::external(
            erly_symbols::Ref::new(
                Atom::known("fragment-magic@copy.test"),
                7,
                &[113, (1 << 16) | (1 << 17), 0, 0x43, 0],
            )
            .unwrap(),
        );
        let expected = identity.clone();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let fragment = fragments.sealed_magic(identity, payload, 2);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("aliased MagicRef roots must install once per locus"));
        let projection = owner_projection_state(&success.owner);
        assert_eq!(projection.requested_bytes, 160);
        assert_eq!(projection.descriptor.young_len, 0);
        assert_eq!(projection.descriptor.cold_len, 1);
        assert_eq!(
            success.exported_roots.as_ref(),
            [external_word(1), external_word(1)]
        );
        let reference = success
            .owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        match success.owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(descriptor.identity, expected);
                assert!(!descriptor.identity.is_internal());
                assert!(descriptor.payload.same_shell(&payload_alias));
            }
            _ => panic!("the MagicRef root must select the 0x84 descriptor"),
        }
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        success.owner.close();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        let identity = domain.vm.mint_ref_words(&[127, 0, 5, 0]).unwrap();
        let expected = identity.clone();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let fragment = fragments.sealed_two_magic(identity, payload);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("distinct equal-shell MagicRef loci must stay distinct"));
        let projection = owner_projection_state(&success.owner);
        assert_eq!(projection.requested_bytes, 240);
        assert_eq!(projection.descriptor.young_len, 0);
        assert_eq!(projection.descriptor.cold_len, 2);
        assert_eq!(
            success.exported_roots.as_ref(),
            [external_word(1), external_word(2)]
        );
        for one_based in 1..=2 {
            let reference = success
                .owner
                .descriptor_reference(NonZeroU32::new(one_based).unwrap())
                .unwrap();
            assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
            assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
            match success.owner.project_descriptor(reference).unwrap() {
                ResidentDescriptorView::MagicRef(descriptor) => {
                    assert_eq!(descriptor.identity, expected);
                    assert!(descriptor.identity.is_internal());
                    assert!(descriptor.payload.same_shell(&payload_alias));
                }
                _ => panic!("each MagicRef locus must retain one exact shell"),
            }
        }
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        success.owner.close();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let before = owner_projection_state(&owner);
        assert_eq!(before.requested_bytes, 256);
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let fragment =
            fragments.sealed_magic(domain.vm.mint_ref_words(&[129]).unwrap(), payload, 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("one inhabited MagicRef import must install"));
        let after = owner_projection_state(&success.owner);
        assert_eq!(after.requested_bytes, 320);
        assert_eq!(
            after.requested_bytes - before.requested_bytes,
            size_of::<ResidentMagicRefDescriptor>(),
            "the pre-reserved cold slot leaves only the 64-byte record delta"
        );
        assert_eq!(after.descriptor.cold_len, 2);
        assert_eq!(after.descriptor.cold_capacity, 4);
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        success.owner.close();
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fragment_heap_copy_resource_magic_order_preserves_exact_descriptor_density() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for magic_entry_first in [false, true] {
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let (resource, close_calls, resource_drops) = resource_fixture(None);
            let resource_alias = resource.clone();
            let identity = domain
                .vm
                .mint_magic_ref(crate::magic_ref_counter_words(131))
                .unwrap();
            let expected = identity.clone();
            let (payload, saves, magic_drops) = tracked_magic_payload(None);
            let payload_alias = payload.clone();
            let fragment =
                fragments.sealed_resource_magic(resource, identity, payload, magic_entry_first);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = owner
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .unwrap_or_else(|_| panic!("Resource and MagicRef must install in locus order"));
            let projection = owner_projection_state(&success.owner);
            assert_eq!(projection.requested_bytes, 208);
            assert_eq!(projection.descriptor.young_len, 0);
            assert_eq!(projection.descriptor.cold_len, 2);
            assert_eq!(
                success.exported_roots.as_ref(),
                [external_word(1), external_word(2)]
            );
            let resource_index = usize::from(magic_entry_first);
            let magic_index = usize::from(!magic_entry_first);
            let DescriptorProjectionState::Resource {
                reference: resource_reference,
                identity: resource_identity,
                closed,
            } = projection.descriptors[resource_index]
            else {
                panic!("the Resource structural locus must remain a Resource descriptor")
            };
            assert_eq!(
                resource_reference.kind,
                DescriptorRecordKind::ResidentResource
            );
            assert_eq!(
                resource_reference.generation,
                DescriptorSlotGeneration::INITIAL
            );
            assert_eq!(resource_identity, resource_alias.as_ptr().addr());
            assert!(!closed);
            let magic_reference = success
                .owner
                .descriptor_reference(NonZeroU32::new((magic_index + 1) as u32).unwrap())
                .unwrap();
            assert_eq!(magic_reference.kind, DescriptorRecordKind::ResidentMagicRef);
            assert_eq!(
                magic_reference.generation,
                DescriptorSlotGeneration::INITIAL
            );
            match success.owner.project_descriptor(magic_reference).unwrap() {
                ResidentDescriptorView::MagicRef(descriptor) => {
                    assert_eq!(descriptor.identity, expected);
                    assert!(descriptor.payload.same_shell(&payload_alias));
                }
                _ => panic!("the MagicRef structural locus must remain a MagicRef descriptor"),
            }
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            success.owner.close();
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
            assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
            drop(resource_alias);
            drop(payload_alias);
            assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
            assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fragment_heap_copy_magic_faults_preserve_inhabited_owner_roots_and_shell() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for fault in [
            FragmentHeapCopyFaultPoint::BeforePlanning,
            FragmentHeapCopyFaultPoint::AfterMagicPrepared,
            FragmentHeapCopyFaultPoint::AfterPlanning,
            FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
            FragmentHeapCopyFaultPoint::AfterImportedSlot(1),
            FragmentHeapCopyFaultPoint::AfterExportedRoot(1),
            FragmentHeapCopyFaultPoint::AfterCandidateValidation,
            FragmentHeapCopyFaultPoint::BeforeFinalMatch,
            FragmentHeapCopyFaultPoint::BeforeSwap,
        ] {
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                    old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 4,
                },
            )
            .unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                    .unwrap(),
                external_word(1),
            ]
            .into_boxed_slice();
            let roots_content = roots.clone();
            let roots_ptr = roots.as_ptr();
            let identity = domain.vm.mint_ref_words(&[137, 0, 0x43]).unwrap();
            let (payload, saves, drops) = tracked_magic_payload(None);
            let payload_alias = payload.clone();
            let manifest_before = fragments.manifest_domain.conservation();
            let fragment = fragments.sealed_magic(identity, payload, 1);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let physical_before = test_lifecycle();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
                .err()
                .expect("each MagicRef copy boundary must reject before replacement");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(failure.existing_roots, roots_content);
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            let manifest_after = fragments.manifest_domain.conservation();
            assert_eq!(
                manifest_after.acquired.magic,
                manifest_before.acquired.magic + 1
            );
            assert_eq!(
                manifest_after.released.magic,
                manifest_before.released.magic + 1
            );
            let physical_after = test_lifecycle();
            assert_eq!(
                physical_after.fragment_copy_commits,
                physical_before.fragment_copy_commits
            );
            let candidate = usize::from(!matches!(
                fault,
                FragmentHeapCopyFaultPoint::BeforePlanning
                    | FragmentHeapCopyFaultPoint::AfterMagicPrepared
                    | FragmentHeapCopyFaultPoint::AfterPlanning
            ));
            assert_eq!(
                physical_after.allocations - physical_before.allocations,
                candidate
            );
            assert_eq!(
                physical_after.deallocations - physical_before.deallocations,
                candidate
            );
            failure.owner.close();
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            drop(payload_alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fragment_heap_copy_magic_existing_relocation_and_two_slot_faults_are_atomic() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for point in [
            RelocationFaultPoint::BeforeAllocation,
            RelocationFaultPoint::AfterHeader,
            RelocationFaultPoint::AfterDescriptor,
            RelocationFaultPoint::AfterDescriptorPayloadClone(1),
            RelocationFaultPoint::AfterDescriptorRecord(1),
            RelocationFaultPoint::AfterDescriptorSlot(1),
        ] {
            let fault = FragmentHeapCopyFaultPoint::Existing(point);
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                    old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 4,
                },
            )
            .unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![external_word(1)].into_boxed_slice();
            let identity = domain.vm.mint_ref_words(&[149]).unwrap();
            let (payload, saves, drops) = tracked_magic_payload(None);
            let payload_alias = payload.clone();
            let fragment = fragments.sealed_magic(identity, payload, 1);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
                .err()
                .unwrap_or_else(|| panic!("existing-owner relocation fault {point:?} must reject"));
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            failure.owner.close();
            drop(payload_alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }

        for fault in (1..=2).flat_map(|ordinal| {
            [
                FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal),
                FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal),
            ]
        }) {
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let identity = domain.vm.mint_ref_words(&[151]).unwrap();
            let (payload, saves, drops) = tracked_magic_payload(None);
            let payload_alias = payload.clone();
            let fragment = fragments.sealed_two_magic(identity, payload);
            let physical_before = test_lifecycle();
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
                .err()
                .expect("each MagicRef record and slot boundary must reject atomically");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            let physical_after = test_lifecycle();
            let ordinal = match fault {
                FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal)
                | FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal) => ordinal,
                _ => unreachable!("the two-MagicRef fault cohort is closed"),
            };
            assert_eq!(
                physical_after.initialized_records_dropped
                    - physical_before.initialized_records_dropped,
                ordinal
            );
            failure.owner.close();
            drop(payload_alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fragment_heap_copy_magic_moves_across_receiver_growth_and_collection_without_save() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let identity = Ref::external(
            erly_symbols::Ref::new(
                Atom::known("fragment-magic@movement.test"),
                11,
                &[157, 1 << 17, 0, 0x43, 0],
            )
            .unwrap(),
        );
        let expected = identity.clone();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let fragment = fragments.sealed_magic(identity, payload, 2);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let transit = std::thread::scope(|scope| scope.spawn(move || transit).join().unwrap());
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("a moved MagicRef source must install"));
        let grown = success
            .owner
            .grow_stopped(
                success.exported_roots,
                B5Growth {
                    young_capacity: 2,
                    old_capacity: 1,
                    cold_capacity: 3,
                },
            )
            .ok()
            .expect("the imported MagicRef must survive stopped growth");
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("the imported MagicRef must survive stopped collection");
        assert_eq!(
            collected.roots.as_ref(),
            [external_word(1), external_word(1)]
        );
        let reference = collected
            .owner
            .descriptor_reference(NonZeroU32::MIN)
            .unwrap();
        assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        match collected.owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(descriptor.identity, expected);
                assert!(!descriptor.identity.is_internal());
                assert!(descriptor.payload.same_shell(&payload_alias));
            }
            _ => panic!("movement must preserve the exact MagicRef shell"),
        }
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        collected.owner.close();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fragment_heap_copy_hostile_magic_prepared_record_and_final_drop_are_contained() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for fault in [
            FragmentHeapCopyFaultPoint::AfterMagicPrepared,
            FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
        ] {
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let panic_payload_drops = Arc::new(AtomicUsize::new(0));
            let (payload, saves, drops) =
                tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
            let manifest_before = fragments.manifest_domain.conservation();
            let fragment =
                fragments.sealed_magic(domain.vm.mint_ref_words(&[163]).unwrap(), payload, 1);
            let physical_before = test_lifecycle();
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
                .err()
                .expect("a hostile MagicRef cannot replace the selected copy rejection");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(failure.retirement_incident, None);
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
            let manifest_after = fragments.manifest_domain.conservation();
            assert_eq!(
                manifest_after.acquired.magic,
                manifest_before.acquired.magic + 1
            );
            assert_eq!(
                manifest_after.released.magic,
                manifest_before.released.magic + 1
            );
            let physical_after = test_lifecycle();
            let candidate = usize::from(fault != FragmentHeapCopyFaultPoint::AfterMagicPrepared);
            assert_eq!(
                physical_after.allocations - physical_before.allocations,
                candidate
            );
            assert_eq!(
                physical_after.deallocations - physical_before.deallocations,
                candidate
            );
            failure.owner.close();
        }

        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, saves, drops) = tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
        let fragment =
            fragments.sealed_magic(domain.vm.mint_ref_words(&[167]).unwrap(), payload, 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("the hostile MagicRef owner must install"));
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let before = test_lifecycle();
        success.owner.close();
        let after = test_lifecycle();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(after.deallocations, before.deallocations + 1);
        assert_eq!(
            after.close_terminalizations,
            before.close_terminalizations + 1
        );
    }

    #[test]
    fn fragment_heap_copy_hostile_magic_second_record_panic_and_later_retirement_continue() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (resource, close_calls, resource_drops) = resource_fixture(None);
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, saves, magic_drops) =
            tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
        let fragment = fragments.sealed_resource_magic(
            resource,
            domain.vm.mint_ref_words(&[173]).unwrap(),
            payload,
            false,
        );
        let physical_before = test_lifecycle();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let failure = owner
            .install_fragment_copy_with_fault(
                &domain.lease,
                Box::new([]),
                transit,
                FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(2),
            )
            .err()
            .expect("the MagicRef second-record preparation panic must be contained");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::PreparationPanicked
        );
        assert_eq!(failure.retirement_incident, None);
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
        let physical_after = test_lifecycle();
        assert_eq!(physical_after.allocations, physical_before.allocations + 1);
        assert_eq!(
            physical_after.deallocations,
            physical_before.deallocations + 1
        );
        assert_eq!(
            physical_after.initialized_records_dropped,
            physical_before.initialized_records_dropped + 2
        );
        failure.owner.close();

        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (resource, close_calls, resource_drops) = resource_fixture(None);
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, saves, magic_drops) =
            tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
        let fragment = fragments.sealed_resource_magic(
            resource,
            domain.vm.mint_ref_words(&[179]).unwrap(),
            payload,
            true,
        );
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("the hostile MagicRef plus later Resource must install"));
        let projection = owner_projection_state(&success.owner);
        assert!(matches!(
            projection.descriptors[0],
            DescriptorProjectionState::MagicRef { .. }
        ));
        assert!(matches!(
            projection.descriptors[1],
            DescriptorProjectionState::Resource { .. }
        ));
        let before = test_lifecycle();
        success.owner.close();
        let after = test_lifecycle();
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
        assert_eq!(after.deallocations, before.deallocations + 1);
        assert_eq!(
            after.initialized_records_dropped,
            before.initialized_records_dropped + 2,
            "the hostile MagicRef and later Resource records both retire"
        );
        assert_eq!(
            after.close_terminalizations,
            before.close_terminalizations + 1
        );
    }

    #[test]
    fn fragment_heap_copy_one_root_plans_many_magic_loci_iteratively() {
        const COUNT: usize = 257;

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let identity = domain.vm.mint_ref_words(&[139]).unwrap();
        let expected = identity.clone();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let fragment = fragments.sealed_many_magic(identity, payload, COUNT);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("one root with many MagicRef descendants must install"));
        assert_eq!(success.exported_roots.len(), 1);
        let projection = owner_projection_state(&success.owner);
        assert_eq!(projection.descriptor.cold_len, COUNT);
        assert_eq!(projection.descriptor.young_len, 1 + COUNT);
        for one_based in 1..=COUNT {
            let reference = success
                .owner
                .descriptor_reference(NonZeroU32::new(one_based as u32).unwrap())
                .unwrap();
            assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
            assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
            match success.owner.project_descriptor(reference).unwrap() {
                ResidentDescriptorView::MagicRef(descriptor) => {
                    assert_eq!(descriptor.identity, expected);
                    assert!(descriptor.payload.same_shell(&payload_alias));
                }
                _ => panic!("each discovered MagicRef locus must own one cold descriptor"),
            }
        }
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        success.owner.close();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fragment_heap_copy_resource_faults_preserve_inhabited_owner_and_source() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for fault in [
            FragmentHeapCopyFaultPoint::BeforePlanning,
            FragmentHeapCopyFaultPoint::AfterPlanning,
            FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
            FragmentHeapCopyFaultPoint::AfterImportedSlot(1),
            FragmentHeapCopyFaultPoint::AfterExportedRoot(1),
            FragmentHeapCopyFaultPoint::AfterCandidateValidation,
            FragmentHeapCopyFaultPoint::BeforeFinalMatch,
            FragmentHeapCopyFaultPoint::BeforeSwap,
        ] {
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                    old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 4,
                },
            )
            .unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                    .unwrap(),
                external_word(1),
            ]
            .into_boxed_slice();
            let roots_content = roots.clone();
            let roots_ptr = roots.as_ptr();
            let (resource_ref, close_calls, drops) = resource_fixture(None);
            let alias = resource_ref.clone();
            let manifest_before = fragments.manifest_domain.conservation();
            let fragment = fragments.sealed_resource(resource_ref, 1);
            assert_eq!(alias.strong_count(), 2);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
            let physical_before = test_lifecycle();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
                .err()
                .expect("an imported Resource fault must reject before publication");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(failure.existing_roots, roots_content);
            assert_eq!(alias.strong_count(), 1);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                retirements + 1
            );
            let manifest_after = fragments.manifest_domain.conservation();
            assert_eq!(
                manifest_after.acquired.resource,
                manifest_before.acquired.resource + 1
            );
            assert_eq!(
                manifest_after.released.resource,
                manifest_before.released.resource + 1
            );
            let physical_after = test_lifecycle();
            assert_eq!(
                physical_after.fragment_copy_commits,
                physical_before.fragment_copy_commits
            );
            let candidate = usize::from(!matches!(
                fault,
                FragmentHeapCopyFaultPoint::BeforePlanning
                    | FragmentHeapCopyFaultPoint::AfterPlanning
            ));
            assert_eq!(
                physical_after.allocations - physical_before.allocations,
                candidate
            );
            assert_eq!(
                physical_after.deallocations - physical_before.deallocations,
                candidate
            );
            assert_eq!(
                physical_after.initialized_records_dropped
                    - physical_before.initialized_records_dropped,
                candidate * 2
            );
            failure.owner.close();
            drop(alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fragment_heap_copy_existing_relocation_faults_keep_resource_source_live() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for point in [
            RelocationFaultPoint::BeforeAllocation,
            RelocationFaultPoint::AfterHeader,
            RelocationFaultPoint::AfterDescriptor,
            RelocationFaultPoint::AfterYoungWord(1),
            RelocationFaultPoint::AfterDescriptorPayloadClone(1),
            RelocationFaultPoint::AfterDescriptorRecord(1),
            RelocationFaultPoint::AfterDescriptorSlot(1),
        ] {
            let fault = FragmentHeapCopyFaultPoint::Existing(point);
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                    old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 4,
                },
            )
            .unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                    .unwrap(),
                external_word(1),
            ]
            .into_boxed_slice();
            let roots_content = roots.clone();
            let roots_ptr = roots.as_ptr();
            let (resource_ref, close_calls, drops) = resource_fixture(None);
            let alias = resource_ref.clone();
            let manifest_before = fragments.manifest_domain.conservation();
            let fragment = fragments.sealed_resource(resource_ref, 1);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let physical_before = test_lifecycle();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
                .err()
                .unwrap_or_else(|| panic!("existing-owner relocation fault {point:?} must reject"));
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(failure.existing_roots, roots_content);
            assert_eq!(alias.strong_count(), 1);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            let manifest_after = fragments.manifest_domain.conservation();
            assert_eq!(
                manifest_after.acquired.resource,
                manifest_before.acquired.resource + 1
            );
            assert_eq!(
                manifest_after.released.resource,
                manifest_before.released.resource + 1
            );
            let physical_after = test_lifecycle();
            assert_eq!(
                physical_after.fragment_copy_commits,
                physical_before.fragment_copy_commits
            );
            let candidate = usize::from(!matches!(point, RelocationFaultPoint::BeforeAllocation));
            assert_eq!(
                physical_after.allocations - physical_before.allocations,
                candidate
            );
            assert_eq!(
                physical_after.deallocations - physical_before.deallocations,
                candidate
            );
            failure.owner.close();
            drop(alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fragment_heap_copy_resource_prepared_and_record_faults_contain_hostile_source() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for fault in [
            FragmentHeapCopyFaultPoint::AfterResourcePrepared,
            FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
        ] {
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let payload_drops = Arc::new(AtomicUsize::new(0));
            let (resource_ref, close_calls, drops) =
                resource_fixture(Some(Arc::clone(&payload_drops)));
            let manifest_before = fragments.manifest_domain.conservation();
            let fragment = fragments.sealed_resource(resource_ref, 1);
            let physical_before = test_lifecycle();
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
                .err()
                .expect("a hostile Resource cannot replace the selected copy rejection");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(failure.retirement_incident, None);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            let manifest_after = fragments.manifest_domain.conservation();
            assert_eq!(
                manifest_after.acquired.resource,
                manifest_before.acquired.resource + 1
            );
            assert_eq!(
                manifest_after.released.resource,
                manifest_before.released.resource + 1
            );
            let physical_after = test_lifecycle();
            let candidate = usize::from(fault != FragmentHeapCopyFaultPoint::AfterResourcePrepared);
            assert_eq!(
                physical_after.allocations - physical_before.allocations,
                candidate
            );
            assert_eq!(
                physical_after.deallocations - physical_before.deallocations,
                candidate
            );
            assert_eq!(
                physical_after.draft_descriptor_retirement_incidents
                    - physical_before.draft_descriptor_retirement_incidents,
                0
            );
            assert_eq!(
                physical_after.contained_resource_retirement_incidents
                    - physical_before.contained_resource_retirement_incidents,
                0
            );
            failure.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_two_resource_record_slot_faults_retire_both_clones() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for fault in (1..=2).flat_map(|ordinal| {
            [
                FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal),
                FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal),
            ]
        }) {
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let (resource_ref, close_calls, drops) = resource_fixture(None);
            let alias = resource_ref.clone();
            let manifest_before = fragments.manifest_domain.conservation();
            let fragment = fragments.sealed_two_resources(resource_ref);
            let physical_before = test_lifecycle();
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
                .err()
                .expect("each Resource record and slot boundary must reject atomically");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(alias.strong_count(), 1);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            let manifest_after = fragments.manifest_domain.conservation();
            assert_eq!(
                manifest_after.acquired.resource,
                manifest_before.acquired.resource + 2
            );
            assert_eq!(
                manifest_after.released.resource,
                manifest_before.released.resource + 2
            );
            let physical_after = test_lifecycle();
            assert_eq!(physical_after.allocations - physical_before.allocations, 1);
            assert_eq!(
                physical_after.deallocations - physical_before.deallocations,
                1
            );
            let ordinal = match fault {
                FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal)
                | FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal) => ordinal,
                _ => unreachable!("the two-Resource fault cohort is closed"),
            };
            assert_eq!(
                physical_after.initialized_records_dropped
                    - physical_before.initialized_records_dropped,
                ordinal
            );
            failure.owner.close();
            drop(alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn fragment_heap_copy_one_root_plans_many_resource_loci_iteratively() {
        const COUNT: usize = 257;

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let identity = alias.as_ptr().addr();
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_many_resources(resource_ref, COUNT);
        assert_eq!(alias.strong_count(), COUNT + 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("one root with many Resource descendants must install"));
        assert_eq!(success.exported_roots.len(), 1);
        let projection = owner_projection_state(&success.owner);
        assert_eq!(projection.descriptor.cold_len, COUNT);
        assert_eq!(projection.descriptor.young_len, 1 + COUNT);
        for (index, descriptor) in projection.descriptors.iter().enumerate() {
            let DescriptorProjectionState::Resource {
                reference,
                identity: observed_identity,
                closed,
            } = descriptor
            else {
                panic!("each discovered Resource locus must own one cold descriptor")
            };
            assert_eq!(reference.one_based_slot.get() as usize, index + 1);
            assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
            assert_eq!(*observed_identity, identity);
            assert!(!closed);
        }
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.resource,
            manifest_before.acquired.resource + COUNT as u64
        );
        assert_eq!(
            manifest_after.released.resource,
            manifest_before.released.resource + COUNT as u64
        );
        assert_eq!(alias.strong_count(), COUNT + 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        success.owner.close();
        assert_eq!(alias.strong_count(), 1);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fragment_heap_copy_closed_resource_survives_grow_and_collect() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        alias.close();
        let identity = alias.as_ptr().addr();
        let fragment = fragments.sealed_resource(resource_ref, 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("the closed Resource must install"));
        assert_eq!(alias.strong_count(), 2);
        let grown = success
            .owner
            .grow_stopped(
                success.exported_roots,
                B5Growth {
                    young_capacity: 2,
                    old_capacity: 1,
                    cold_capacity: 3,
                },
            )
            .ok()
            .expect("the imported Resource must survive stopped growth");
        assert_eq!(alias.strong_count(), 2);
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("the imported Resource must survive stopped collection");
        assert_eq!(alias.strong_count(), 2);
        let projection = owner_projection_state(&collected.owner);
        assert_eq!(projection.descriptor.cold_len, 1);
        let DescriptorProjectionState::Resource {
            reference,
            identity: observed_identity,
            closed,
        } = projection.descriptors[0]
        else {
            panic!("the collected slot must remain a Resource descriptor")
        };
        assert_eq!(reference.one_based_slot, NonZeroU32::MIN);
        assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
        assert_eq!(observed_identity, identity);
        assert!(closed);
        match collected.owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                assert!(descriptor.resource.ptr_eq(&alias));
                assert_eq!(descriptor.resource.type_name(), alias.type_name());
            }
            _ => panic!("the relocated slot must retain the exact Resource owner"),
        }
        assert_eq!(close_calls.load(Ordering::SeqCst), 1);
        collected.owner.close();
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 1);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fragment_heap_copy_resource_receiver_loss_contains_final_source_drop() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let payload_drops = Arc::new(AtomicUsize::new(0));
        let (resource_ref, close_calls, drops) = resource_fixture(Some(Arc::clone(&payload_drops)));
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_resource(resource_ref, 1);
        let before = test_lifecycle();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        std::thread::scope(|scope| {
            scope
                .spawn(move || drop(transit))
                .join()
                .expect("receiver loss must contain final Resource retirement");
        });
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.resource,
            manifest_before.acquired.resource + 1
        );
        assert_eq!(
            manifest_after.released.resource,
            manifest_before.released.resource + 1
        );
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        let after = test_lifecycle();
        assert_eq!(after.allocations, before.allocations);
        assert_eq!(after.deallocations, before.deallocations);
        owner.close();
    }

    #[test]
    fn fragment_heap_copy_resource_receiver_loss_preserves_external_alias() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_resource(resource_ref, 1);
        assert_eq!(alias.strong_count(), 2);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || drop(transit)).join().unwrap();
        });
        assert_eq!(alias.strong_count(), 1);
        assert!(!alias.is_closed());
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.resource,
            manifest_before.acquired.resource + 1
        );
        assert_eq!(
            manifest_after.released.resource,
            manifest_before.released.resource + 1
        );
        owner.close();
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fragment_heap_copy_final_b5_close_contains_hostile_resource_owner() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let payload_drops = Arc::new(AtomicUsize::new(0));
        let (resource_ref, close_calls, drops) = resource_fixture(Some(Arc::clone(&payload_drops)));
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_resource(resource_ref, 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("the hostile Resource owner must install"));
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.resource,
            manifest_before.acquired.resource + 1
        );
        assert_eq!(
            manifest_after.released.resource,
            manifest_before.released.resource + 1
        );
        let before = test_lifecycle();
        success.owner.close();
        let after = test_lifecycle();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(after.allocations, before.allocations);
        assert_eq!(after.deallocations, before.deallocations + 1);
        assert_eq!(
            after.close_terminalizations,
            before.close_terminalizations + 1
        );
        assert_eq!(
            after.initialized_records_dropped, before.initialized_records_dropped,
            "the hostile Resource record is attempted but cannot report completed Drop"
        );
    }

    #[test]
    fn fragment_heap_copy_leased_bitbinary_and_distinct_loci_keep_exact_slots() {
        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let fragment = fragments.sealed_leased_binary(
                BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])),
                ObjectKind::BitBinary,
                513,
                7,
                1,
            );
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = owner
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .unwrap_or_else(|_| panic!("unaligned leased BitBinary copy must succeed"));
            let projection = owner_projection_state(&success.owner);
            assert_eq!(projection.requested_bytes, 184);
            assert_eq!(
                projection.direct_words[0].3,
                ObjectStorageWord::header(ObjectKind::BitBinary, 5).unwrap()
            );
            assert_eq!(
                projection.direct_words[2].3,
                ObjectStorageWord::from_raw(513)
            );
            assert_eq!(projection.direct_words[3].3, ObjectStorageWord::from_raw(7));
            assert_eq!(projection.descriptor.cold_len, 1);
            success.owner.close();
        }

        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let fragment = fragments
                .sealed_two_leased_binaries(BinaryStorage::ordinary(Arc::from(vec![0x6b; 65])));
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = owner
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .unwrap_or_else(|_| panic!("distinct leased loci must copy"));
            let projection = owner_projection_state(&success.owner);
            assert_eq!(projection.requested_bytes, 280);
            assert_eq!(projection.descriptor.young_len, 12);
            assert_eq!(projection.descriptor.cold_len, 2);
            assert_ne!(success.exported_roots[0], success.exported_roots[1]);
            assert_eq!(
                projection.direct_words[4].3,
                ObjectStorageWord::execution(external_word(1))
            );
            assert_eq!(
                projection.direct_words[10].3,
                ObjectStorageWord::execution(external_word(2))
            );
            assert_eq!(
                success
                    .owner
                    .scan_binary_vheap(&success.exported_roots)
                    .unwrap(),
                B5BinaryVHeapScan {
                    young_words: 16,
                    young_leases: 2,
                    ..Default::default()
                }
            );
            let first_root = match projection.descriptors[0] {
                DescriptorProjectionState::BinaryLease { root_identity, .. } => root_identity,
                _ => panic!("first locus must own a binary lease"),
            };
            let second_root = match projection.descriptors[1] {
                DescriptorProjectionState::BinaryLease { root_identity, .. } => root_identity,
                _ => panic!("second locus must own a binary lease"),
            };
            assert_eq!(first_root, second_root);
            success.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_binary_allocation_fault_is_pre_candidate_and_atomic() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            external_word(1),
        ]
        .into_boxed_slice();
        let roots_content = roots.clone();
        let roots_ptr = roots.as_ptr();
        let mut data = [u64::MAX; 8];
        data[7] <<= 1;
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_inline_binary(ObjectKind::BitBinary, 511, &data),
            )
            .unwrap();
        let physical_before = test_lifecycle();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let failure = match owner.install_fragment_copy_with_fault(
            &domain.lease,
            roots,
            transit,
            FragmentHeapCopyFaultPoint::BeforeBinaryInlineDataBox,
        ) {
            Ok(_) => panic!("the named inline-data exact-box seam must reject"),
            Err(failure) => failure,
        };
        assert_eq!(failure.rejection, FragmentHeapCopyRejection::Allocation);
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots, roots_content);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        let physical_after = test_lifecycle();
        assert_eq!(physical_after.allocations, physical_before.allocations);
        assert_eq!(physical_after.deallocations, physical_before.deallocations);
        assert_eq!(
            physical_after.initialized_records_dropped,
            physical_before.initialized_records_dropped
        );
        failure.owner.close();
    }

    #[test]
    fn fragment_heap_copy_binary_import_has_exact_inhabited_layout_delta() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let before = owner_projection_state(&owner);
        assert_eq!(before.requested_bytes, 256);
        let existing_roots = vec![
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            external_word(1),
        ]
        .into_boxed_slice();
        let fragment = fragments.sealed_leased_binary(
            BinaryStorage::ordinary(Arc::from(vec![0x72; 65])),
            ObjectKind::Binary,
            520,
            0,
            1,
        );
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, existing_roots, transit)
            .unwrap_or_else(|_| panic!("the inhabited binary import must install"));
        let after = owner_projection_state(&success.owner);
        assert_eq!(after.requested_bytes, 304);
        assert_eq!(after.requested_bytes - before.requested_bytes, 48);
        assert_eq!(after.descriptor.young_len, 9);
        assert_eq!(after.descriptor.young_capacity, 9);
        assert_eq!(after.descriptor.cold_len, 2);
        assert_eq!(after.descriptor.cold_capacity, 4);
        assert_eq!(success.existing_roots.len(), 2);
        assert_eq!(success.exported_roots.len(), 1);
        assert_ne!(success.existing_roots[0], success.exported_roots[0]);
        success.owner.close();
    }

    #[test]
    fn fragment_heap_copy_binary_faults_preserve_inhabited_owner_and_source_root() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let faults = [
            FragmentHeapCopyFaultPoint::BeforePlanning,
            FragmentHeapCopyFaultPoint::AfterPlanning,
        ]
        .into_iter()
        .chain((1..=6).map(FragmentHeapCopyFaultPoint::AfterImportedWord))
        .chain([
            FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
            FragmentHeapCopyFaultPoint::AfterImportedSlot(1),
        ])
        .chain((1..=3).map(FragmentHeapCopyFaultPoint::AfterImportedStartByte))
        .chain([
            FragmentHeapCopyFaultPoint::AfterExportedRoot(1),
            FragmentHeapCopyFaultPoint::AfterCandidateValidation,
            FragmentHeapCopyFaultPoint::BeforeFinalMatch,
            FragmentHeapCopyFaultPoint::BeforeSwap,
        ]);
        for fault in faults {
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                    old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 4,
                },
            )
            .unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                    .unwrap(),
                external_word(1),
            ]
            .into_boxed_slice();
            let roots_content = roots.clone();
            let roots_ptr = roots.as_ptr();
            let bytes: Arc<[u8]> = Arc::from(vec![0x6d; 65]);
            let manifest_before = fragments.manifest_domain.conservation();
            let fragment = fragments.sealed_leased_binary(
                BinaryStorage::ordinary(Arc::clone(&bytes)),
                ObjectKind::Binary,
                520,
                0,
                1,
            );
            assert_eq!(Arc::strong_count(&bytes), 2);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
            let physical_before = test_lifecycle();
            let failure = match owner.install_fragment_copy_with_fault(
                &domain.lease,
                roots,
                transit,
                fault,
            ) {
                Ok(_) => panic!("an imported binary fault must reject before publication"),
                Err(failure) => failure,
            };
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(failure.existing_roots, roots_content);
            assert_eq!(Arc::strong_count(&bytes), 1);
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                retirements + 1
            );
            let manifest_after = fragments.manifest_domain.conservation();
            assert_eq!(
                manifest_after.acquired.binary,
                manifest_before.acquired.binary + 1
            );
            assert_eq!(
                manifest_after.released.binary,
                manifest_before.released.binary + 1
            );
            assert!(manifest_after.conserves());
            let physical_after = test_lifecycle();
            assert_eq!(
                physical_after.fragment_copy_commits,
                physical_before.fragment_copy_commits
            );
            let expected_candidate_allocations = match fault {
                FragmentHeapCopyFaultPoint::BeforePlanning
                | FragmentHeapCopyFaultPoint::AfterPlanning => 0,
                _ => 1,
            };
            assert_eq!(
                physical_after.allocations - physical_before.allocations,
                expected_candidate_allocations
            );
            assert_eq!(
                physical_after.deallocations - physical_before.deallocations,
                expected_candidate_allocations
            );
            let expected_record_drops = expected_candidate_allocations * 2;
            assert_eq!(
                physical_after.initialized_records_dropped
                    - physical_before.initialized_records_dropped,
                expected_record_drops
            );
            failure.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_native_source_retires_before_final_b5_owner() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let native = native_binary_lease(vec![0x71; 65], Arc::clone(&drops));
        let storage = BinaryStorage::native_resource(native.clone());
        let root_identity = storage.refc_info().id;
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_leased_binary(storage, ObjectKind::Binary, 520, 0, 1);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("a native Fragment binary must install"));
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.binary,
            manifest_before.acquired.binary + 1
        );
        assert_eq!(
            manifest_after.released.binary,
            manifest_before.released.binary + 1
        );
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let projection = owner_projection_state(&success.owner);
        let DescriptorProjectionState::BinaryLease {
            root_identity: observed_root,
            retained_bytes,
            generation,
            ..
        } = projection.descriptors[0]
        else {
            panic!("the imported native owner must live in the support slot")
        };
        assert_eq!(observed_root, root_identity);
        assert_eq!(retained_bytes, 65);
        assert_eq!(generation, BinaryLeaseGeneration::Young);
        drop(native);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        success.owner.close();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fragment_heap_copy_final_b5_close_contains_hostile_native_owner() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let payload_drops = Arc::new(AtomicUsize::new(0));
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_leased_binary(
            BinaryStorage::native_resource(panicking_native_binary_lease(
                Arc::clone(&drops),
                Arc::clone(&payload_drops),
            )),
            ObjectKind::Binary,
            8_192,
            0,
            1,
        );
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("the hostile native owner must install"));
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.binary,
            manifest_before.acquired.binary + 1
        );
        assert_eq!(
            manifest_after.released.binary,
            manifest_before.released.binary + 1
        );
        let before = test_lifecycle();
        success.owner.close();
        let after = test_lifecycle();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(after.allocations, before.allocations);
        assert_eq!(after.deallocations, before.deallocations + 1);
        assert_eq!(
            after.close_terminalizations,
            before.close_terminalizations + 1
        );
        assert_eq!(
            after.initialized_records_dropped, before.initialized_records_dropped,
            "the hostile record is attempted but cannot report completed Drop"
        );
    }

    #[test]
    fn fragment_heap_copy_writable_and_repacked_charges_survive_grow_and_collect() {
        let domain = Domain::new();
        for (storage, bit_len, expected_charge) in [
            (BinaryStorage::writable(256), 0_u64, 256_usize),
            (writable_binary_storage(256, 512), 512, 64),
            (
                writable_binary_storage(256, 512).repacked(vec![0x4c; 65]),
                520,
                64,
            ),
        ] {
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let root_identity = storage.refc_info().id;
            let fragment =
                fragments.sealed_leased_binary(storage, ObjectKind::Binary, bit_len, 0, 1);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = owner
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .unwrap_or_else(|_| panic!("the frozen owner form must install"));
            let grown = success
                .owner
                .grow_stopped(
                    success.exported_roots,
                    B5Growth {
                        young_capacity: 12,
                        old_capacity: 0,
                        cold_capacity: 3,
                    },
                )
                .ok()
                .expect("the imported lease must survive stopped growth");
            let collected = grown
                .owner
                .collect_stopped(grown.roots)
                .ok()
                .expect("the imported lease must survive stopped collection");
            let projection = owner_projection_state(&collected.owner);
            assert_eq!(projection.descriptor.young_len, 6);
            assert_eq!(projection.descriptor.cold_len, 1);
            let DescriptorProjectionState::BinaryLease {
                root_identity: observed_root,
                retained_bytes,
                generation,
                ..
            } = projection.descriptors[0]
            else {
                panic!("the imported owner must remain a binary lease")
            };
            assert_eq!(observed_root, root_identity);
            assert_eq!(retained_bytes, expected_charge);
            assert_eq!(generation, BinaryLeaseGeneration::Young);
            assert_eq!(
                collected.owner.scan_binary_vheap(&collected.roots).unwrap(),
                B5BinaryVHeapScan {
                    young_words: expected_charge / BEAM_WORD_BYTES,
                    young_leases: 1,
                    ..Default::default()
                }
            );
            collected.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_one_root_plans_many_distinct_binary_loci_iteratively() {
        const COUNT: usize = 257;

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let bytes: Arc<[u8]> = Arc::from(vec![0x39; 65]);
        let storage = BinaryStorage::ordinary(Arc::clone(&bytes));
        let expected_root = storage.refc_info().id;
        let manifest_before = fragments.manifest_domain.conservation();
        let fragment = fragments.sealed_many_leased_binaries(storage, COUNT);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|_| panic!("one root with many binary descendants must install"));
        assert_eq!(success.exported_roots.len(), 1);
        let projection = owner_projection_state(&success.owner);
        assert_eq!(projection.descriptor.cold_len, COUNT);
        assert_eq!(projection.descriptor.young_len, 1 + COUNT + COUNT * 6);
        assert_eq!(
            projection
                .descriptors
                .iter()
                .filter(|descriptor| matches!(
                    descriptor,
                    DescriptorProjectionState::BinaryLease { .. }
                ))
                .count(),
            COUNT
        );
        for (index, descriptor) in projection.descriptors.iter().enumerate() {
            let DescriptorProjectionState::BinaryLease {
                reference,
                root_identity,
                retained_bytes,
                generation,
                ..
            } = descriptor
            else {
                panic!("each discovered locus must own one support descriptor")
            };
            assert_eq!(reference.one_based_slot.get() as usize, index + 1);
            assert_eq!(*root_identity, expected_root);
            assert_eq!(*retained_bytes, 65);
            assert_eq!(*generation, BinaryLeaseGeneration::Young);
        }
        assert_eq!(
            success
                .owner
                .scan_binary_vheap(&success.exported_roots)
                .unwrap(),
            B5BinaryVHeapScan {
                young_words: COUNT * (65 / BEAM_WORD_BYTES),
                young_leases: COUNT,
                ..Default::default()
            }
        );
        let manifest_after = fragments.manifest_domain.conservation();
        assert_eq!(
            manifest_after.acquired.binary,
            manifest_before.acquired.binary + COUNT as u64
        );
        assert_eq!(
            manifest_after.released.binary,
            manifest_before.released.binary + COUNT as u64
        );
        assert_eq!(Arc::strong_count(&bytes), COUNT + 1);
        drop(bytes);
        success.owner.close();
    }

    #[test]
    fn fragment_heap_copy_success_and_cancellation_retire_exactly_once() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let identity = owner.owner_identity().unwrap();
        let before = fragments.fragment_domain.lifecycle_snapshot();
        let (fragment, probe) = fragments.sealed_tuple(&[11, 22]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        assert!(probe.upgrade().is_some());
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("closed Fragment copy must install"),
        };
        assert_eq!(success.owner.owner_identity().unwrap(), identity);
        assert!(success.existing_roots.is_empty());
        assert_eq!(success.exported_roots.len(), 1);
        let candidate = LiveB5Source::open(&success.owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = success.exported_roots[0].decode().unwrap()
        else {
            panic!("tuple root must be direct");
        };
        let (space, index, kind) = candidate
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(
            (space, index, kind),
            (DirectSpace::Young, 0, DirectKind::Boxed)
        );
        assert_eq!(
            candidate
                .word(space, 1)
                .unwrap()
                .decode_execution()
                .unwrap(),
            ExecutionWord::small(11).unwrap()
        );
        assert_eq!(
            candidate
                .word(space, 2)
                .unwrap()
                .decode_execution()
                .unwrap(),
            ExecutionWord::small(22).unwrap()
        );
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            before.retirements + 1
        );
        assert!(probe.upgrade().is_none());

        let (fragment, cancel_probe) = fragments.sealed_tuple(&[33]);
        let transit = success
            .owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        drop(transit);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        assert!(cancel_probe.upgrade().is_none());
        drop(success.owner);
    }

    #[test]
    fn fragment_heap_copy_binding_rejections_and_receiver_loss_retire_once() {
        let _ = <PhantomData<FragmentHeapCopyDestination> as AmbiguousIfSend<_>>::proof;
        let _ = <PhantomData<FragmentHeapCopyDestination> as AmbiguousIfSync<_>>::proof;
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);

        let source_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let destination_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let destination_before = owner_projection_state(&destination_owner);
        let roots = vec![ExecutionWord::small(31).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[1]);
        let transit = source_owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let private_before = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        let failure = destination_owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("a sibling owner generation cannot consume the binding");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                FragmentHeapCopyBindingRejection::OwnerGenerationMismatch,
            ),)
        );
        assert_eq!(owner_projection_state(&failure.owner), destination_before);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot()
                .owner_generation_rejections,
            private_before.owner_generation_rejections + 1
        );
        assert!(probe.upgrade().is_none());
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        source_owner.close();
        failure.owner.close();

        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (fragment, probe) = fragments.sealed_tuple(&[2]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
        let before = owner_projection_state(&owner);
        let roots = vec![ExecutionWord::small(32).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let private_before = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        let failure = owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("an advanced scope epoch cannot consume the old binding");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                FragmentHeapCopyBindingRejection::ScopeEpochMismatch,
            ),)
        );
        assert_eq!(owner_projection_state(&failure.owner), before);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot()
                .scope_epoch_rejections,
            private_before.scope_epoch_rejections + 1
        );
        assert!(probe.upgrade().is_none());
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        failure.owner.close();

        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let foreign = Domain::new();
        let before = owner_projection_state(&owner);
        let roots = vec![ExecutionWord::small(33).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[3]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let private_before = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        let failure = owner
            .install_fragment_copy(&foreign.lease, roots, transit)
            .err()
            .expect("a foreign term-domain lease cannot consume the binding");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::TermDomain(TermDomainClockRejection::DomainMismatch)
        );
        assert_eq!(owner_projection_state(&failure.owner), before);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot()
                .domain_rejections,
            private_before.domain_rejections + 1
        );
        assert!(probe.upgrade().is_none());
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        failure.owner.close();

        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (fragment, probe) = fragments.sealed_tuple(&[4]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        std::thread::scope(|scope| {
            scope
                .spawn(move || {
                    arm_fragment_heap_copy_retire_panic_for_test();
                    drop(transit);
                })
                .join()
                .expect("receiver-loss retirement panic must be contained");
        });
        assert!(probe.upgrade().is_none());
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        owner.close();

        let foreign_fragments = HamtFragmentDomain::new(&foreign.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let fragment = foreign_fragments.sealed_identity_roots();
        let retirements = foreign_fragments
            .fragment_domain
            .lifecycle_snapshot()
            .retirements;
        let vm_rejections = foreign_fragments
            .fragment_domain
            .lifecycle_snapshot()
            .transfer_vm_rejections;
        let rejection = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .err()
            .expect("a foreign Fragment VM must reject before transit");
        assert_eq!(
            rejection.rejection,
            FragmentHeapCopyRejection::Transfer(
                UniqueFragmentTransferRejection::DestinationVmMismatch,
            )
        );
        assert_eq!(rejection.retirement_incident, None);
        assert_eq!(
            foreign_fragments
                .fragment_domain
                .lifecycle_snapshot()
                .retirements,
            retirements + 1
        );
        assert_eq!(
            foreign_fragments
                .fragment_domain
                .lifecycle_snapshot()
                .transfer_vm_rejections,
            vm_rejections + 1
        );
        owner.close();
    }

    #[test]
    fn fragment_heap_copy_closing_destination_preserves_owner_and_retires_source() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let before = owner_projection_state(&owner);
        let roots = vec![ExecutionWord::small(34).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[6]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        domain.owner.begin_close();
        let failure = owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("a closing term domain cannot install a Fragment");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::TermDomain(TermDomainClockRejection::Closing)
        );
        assert_eq!(owner_projection_state(&failure.owner), before);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert!(probe.upgrade().is_none());
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        failure.owner.close();
    }

    #[test]
    fn fragment_heap_copy_vm_terminal_preserves_owner_and_retires_source() {
        let mut domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let before = owner_projection_state(&owner);
        let roots = vec![ExecutionWord::small(35).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[7]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let private_before = fragments
            .fragment_domain
            .fragment_heap_copy_lifecycle_snapshot();
        domain.terminalize_vm();
        let failure = owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("a VM-terminal destination cannot install a Fragment");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::TermDomain(TermDomainClockRejection::VmIdentityTerminal,)
        );
        assert_eq!(owner_projection_state(&failure.owner), before);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert!(probe.upgrade().is_none());
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        assert_eq!(
            fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot()
                .destination_terminal_rejections,
            private_before.destination_terminal_rejections + 1
        );
        failure.owner.close();
    }

    #[test]
    fn fragment_heap_copy_contains_source_retirement_panics_at_every_terminal() {
        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&owner);
            let (fragment, probe) = fragments.sealed_tuple(&[71]);
            let before = fragments.fragment_domain.lifecycle_snapshot();
            let private_before = fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot();
            domain.owner.begin_close();
            arm_fragment_heap_copy_retire_panic_for_test();
            let failure = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .err()
                .expect("a closing destination rejects before transit");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::TermDomain(TermDomainClockRejection::Closing)
            );
            assert_eq!(
                failure.retirement_incident,
                Some(B5RetirementIncident::FragmentSource)
            );
            assert_eq!(owner_projection_state(&owner), projection);
            let after = fragments.fragment_domain.lifecycle_snapshot();
            let private_after = fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot();
            assert_eq!(after.admission_attempts, before.admission_attempts + 1);
            assert_eq!(after.admitted_candidates, before.admitted_candidates);
            assert_eq!(after.retirements, before.retirements + 1);
            assert_eq!(
                private_after.admission_attempts,
                private_before.admission_attempts + 1
            );
            assert_eq!(
                private_after.destination_terminal_rejections,
                private_before.destination_terminal_rejections + 1
            );
            assert!(probe.upgrade().is_none());
            owner.close();
        }

        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&owner);
            let (fragment, probe) = fragments.sealed_tuple(&[70]);
            let before = fragments.fragment_domain.lifecycle_snapshot();
            arm_fragment_heap_copy_transfer_panic_for_test();
            arm_fragment_heap_copy_retire_panic_for_test();
            let failure = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .err()
                .expect("a transfer accounting unwind becomes a typed terminal");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Admission(
                    FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                )
            );
            assert_eq!(
                failure.retirement_incident,
                Some(B5RetirementIncident::FragmentSource)
            );
            assert_eq!(owner_projection_state(&owner), projection);
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                before.retirements + 1
            );
            assert!(probe.upgrade().is_none());
            owner.close();
        }

        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let source_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let destination_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&destination_owner);
            let roots = vec![ExecutionWord::small(72).unwrap()].into_boxed_slice();
            let roots_ptr = roots.as_ptr();
            let (fragment, probe) = fragments.sealed_tuple(&[72]);
            let transit = source_owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = fragments.fragment_domain.lifecycle_snapshot();
            let private_before = fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot();
            arm_fragment_heap_copy_retire_panic_for_test();
            let failure = destination_owner
                .install_fragment_copy(&domain.lease, roots, transit)
                .err()
                .expect("a sibling owner binding rejects admission");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                    FragmentHeapCopyBindingRejection::OwnerGenerationMismatch,
                ),)
            );
            assert_eq!(
                failure.retirement_incident,
                Some(B5RetirementIncident::FragmentSource)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(
                failure.existing_roots.as_ref(),
                &[ExecutionWord::small(72).unwrap()]
            );
            let after = fragments.fragment_domain.lifecycle_snapshot();
            let private_after = fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot();
            assert_eq!(after.admission_attempts, before.admission_attempts + 1);
            assert_eq!(after.admitted_candidates, before.admitted_candidates);
            assert_eq!(after.retirements, before.retirements + 1);
            assert_eq!(
                private_after.owner_generation_rejections,
                private_before.owner_generation_rejections + 1
            );
            assert!(probe.upgrade().is_none());
            source_owner.close();
            failure.owner.close();
        }

        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let source_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let destination_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&destination_owner);
            let roots = vec![ExecutionWord::small(77).unwrap()].into_boxed_slice();
            let roots_ptr = roots.as_ptr();
            let (fragment, probe) = fragments.sealed_tuple(&[77]);
            let transit = source_owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = fragments.fragment_domain.lifecycle_snapshot();
            arm_fragment_heap_copy_rejection_panic_for_test();
            arm_fragment_heap_copy_retire_panic_for_test();
            let failure = destination_owner
                .install_fragment_copy(&domain.lease, roots, transit)
                .err()
                .expect("rejection accounting unwind becomes an accounting terminal");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Admission(
                    FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                )
            );
            assert_eq!(
                failure.retirement_incident,
                Some(B5RetirementIncident::FragmentSource)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                before.retirements + 1
            );
            assert!(probe.upgrade().is_none());
            source_owner.close();
            failure.owner.close();
        }

        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![ExecutionWord::small(76).unwrap()].into_boxed_slice();
            let roots_ptr = roots.as_ptr();
            let (fragment, probe) = fragments.sealed_tuple(&[76]);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = fragments.fragment_domain.lifecycle_snapshot();
            domain.owner.begin_close();
            arm_fragment_heap_copy_admission_panic_for_test();
            arm_fragment_heap_copy_retire_panic_for_test();
            let failure = owner
                .install_fragment_copy(&domain.lease, roots, transit)
                .err()
                .expect("destination-clock accounting unwind remains failure-atomic");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Admission(
                    FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                )
            );
            assert_eq!(
                failure.retirement_incident,
                Some(B5RetirementIncident::FragmentSource)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(
                failure.existing_roots.as_ref(),
                &[ExecutionWord::small(76).unwrap()]
            );
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                before.retirements + 1
            );
            assert!(probe.upgrade().is_none());
            failure.owner.close();
        }

        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![ExecutionWord::small(75).unwrap()].into_boxed_slice();
            let roots_ptr = roots.as_ptr();
            let (fragment, probe) = fragments.sealed_tuple(&[75]);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = fragments.fragment_domain.lifecycle_snapshot();
            let private_before = fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot();
            arm_fragment_heap_copy_admission_panic_for_test();
            arm_fragment_heap_copy_retire_panic_for_test();
            let failure = owner
                .install_fragment_copy(&domain.lease, roots, transit)
                .err()
                .expect("an admission unwind becomes a typed consuming rejection");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Admission(
                    FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                )
            );
            assert_eq!(
                failure.retirement_incident,
                Some(B5RetirementIncident::FragmentSource)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(
                failure.existing_roots.as_ref(),
                &[ExecutionWord::small(75).unwrap()]
            );
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                before.retirements + 1
            );
            assert_eq!(
                fragments
                    .fragment_domain
                    .fragment_heap_copy_lifecycle_snapshot()
                    .accounting_panics,
                private_before.accounting_panics + 1
            );
            assert!(probe.upgrade().is_none());
            failure.owner.close();
        }

        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&owner);
            let mut unrelated = 0_u64;
            let invalid =
                ExecutionWord::direct(NonNull::from(&mut unrelated), DirectKind::Boxed).unwrap();
            let roots = vec![invalid].into_boxed_slice();
            let roots_ptr = roots.as_ptr();
            let (fragment, probe) = fragments.sealed_tuple(&[73]);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = fragments.fragment_domain.lifecycle_snapshot();
            arm_fragment_heap_copy_retire_panic_for_test();
            let failure = owner
                .install_fragment_copy(&domain.lease, roots, transit)
                .err()
                .expect("an invalid destination root rejects preparation");
            assert_eq!(failure.rejection, FragmentHeapCopyRejection::Destination);
            assert_eq!(
                failure.retirement_incident,
                Some(B5RetirementIncident::FragmentSource)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(failure.existing_roots.as_ref(), &[invalid]);
            let after = fragments.fragment_domain.lifecycle_snapshot();
            assert_eq!(after.admission_attempts, before.admission_attempts + 1);
            assert_eq!(after.admitted_candidates, before.admitted_candidates + 1);
            assert_eq!(after.retirements, before.retirements + 1);
            assert!(probe.upgrade().is_none());
            failure.owner.close();
        }

        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let (fragment, probe) = fragments.sealed_tuple(&[74]);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = fragments.fragment_domain.lifecycle_snapshot();
            let private_before = fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot();
            let success = match owner.install_fragment_copy_with_fault(
                &domain.lease,
                Box::new([]),
                transit,
                FragmentHeapCopyFaultPoint::PanicOnSourceRetirement,
            ) {
                Ok(success) => success,
                Err(_) => panic!("post-commit source retirement panic remains committed"),
            };
            assert_eq!(
                success.retirement_incident,
                Some(B5RetirementIncident::FragmentSource)
            );
            let source = LiveB5Source::open(&success.owner).unwrap();
            let DecodedExecutionWord::Direct(reference) =
                success.exported_roots[0].decode().unwrap()
            else {
                panic!("committed tuple root remains direct")
            };
            assert_eq!(
                source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .unwrap(),
                (DirectSpace::Young, 0, DirectKind::Boxed)
            );
            let after = fragments.fragment_domain.lifecycle_snapshot();
            let private_after = fragments
                .fragment_domain
                .fragment_heap_copy_lifecycle_snapshot();
            assert_eq!(after.admission_attempts, before.admission_attempts + 1);
            assert_eq!(after.admitted_candidates, before.admitted_candidates + 1);
            assert_eq!(after.retirements, before.retirements + 1);
            assert_eq!(
                private_after.admitted_sources,
                private_before.admitted_sources + 1
            );
            assert!(probe.upgrade().is_none());
            success.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_rejection_preserves_destination_and_retires_source() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let original_identity = owner.owner_identity().unwrap();
        let original_bytes = owner.requested_bytes().unwrap();
        let original_projection = owner_projection_state(&owner);
        let foreign = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let foreign_word = foreign
            .direct_address_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap_err();
        assert!(matches!(foreign_word, B5RelocationRejection::Source(_)));
        let mut unrelated = 0_u64;
        let invalid =
            ExecutionWord::direct(NonNull::from(&mut unrelated), DirectKind::Boxed).unwrap();
        let (fragment, probe) = fragments.sealed_tuple(&[44]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let roots = vec![invalid].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let failure = match owner.install_fragment_copy(&domain.lease, roots, transit) {
            Ok(_) => panic!("foreign destination root must reject"),
            Err(failure) => failure,
        };
        assert_eq!(failure.owner.owner_identity().unwrap(), original_identity);
        assert_eq!(failure.owner.requested_bytes().unwrap(), original_bytes);
        assert_eq!(owner_projection_state(&failure.owner), original_projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots.as_ref(), &[invalid]);
        assert_eq!(failure.rejection, FragmentHeapCopyRejection::Destination);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        assert!(probe.upgrade().is_none());
        drop(foreign);
        drop(failure.owner);
    }

    #[test]
    fn fragment_heap_copy_faults_preserve_destination_and_retire_source() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let mut faults = vec![
            FragmentHeapCopyFaultPoint::BeforePlanning,
            FragmentHeapCopyFaultPoint::AfterPlanning,
            FragmentHeapCopyFaultPoint::AfterCandidateValidation,
            FragmentHeapCopyFaultPoint::BeforeFinalMatch,
            FragmentHeapCopyFaultPoint::BeforeSwap,
        ];
        faults.extend((1..=6).map(FragmentHeapCopyFaultPoint::AfterImportedWord));
        faults.extend((1..=2).flat_map(|index| {
            [
                FragmentHeapCopyFaultPoint::AfterImportedRecord(index),
                FragmentHeapCopyFaultPoint::AfterImportedSlot(index),
            ]
        }));
        faults.extend((1..=2).map(FragmentHeapCopyFaultPoint::AfterImportedStartByte));
        faults.extend((1..=5).map(FragmentHeapCopyFaultPoint::AfterExportedRoot));
        for fault in faults {
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let identity = owner.owner_identity().unwrap();
            let bytes = owner.requested_bytes().unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![ExecutionWord::small(91).unwrap()].into_boxed_slice();
            let roots_ptr = roots.as_ptr();
            let fragment = fragments.sealed_alias_numeric_graph();
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
            let physical_before = test_lifecycle();
            let failure = match owner.install_fragment_copy_with_fault(
                &domain.lease,
                roots,
                transit,
                fault,
            ) {
                Ok(_) => panic!("fault {fault:?} must reject before publication"),
                Err(failure) => failure,
            };
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(failure.owner.owner_identity().unwrap(), identity);
            assert_eq!(failure.owner.requested_bytes().unwrap(), bytes);
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(
                failure.existing_roots.as_ref(),
                &[ExecutionWord::small(91).unwrap()]
            );
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                retirements + 1
            );
            let physical_after = test_lifecycle();
            assert_eq!(
                physical_after.fragment_copy_commits,
                physical_before.fragment_copy_commits
            );
            assert_eq!(
                physical_after.allocations - physical_before.allocations,
                physical_after.deallocations - physical_before.deallocations
            );
            let expected_drops = match fault {
                FragmentHeapCopyFaultPoint::AfterImportedRecord(1)
                | FragmentHeapCopyFaultPoint::AfterImportedSlot(1) => 1,
                FragmentHeapCopyFaultPoint::AfterImportedRecord(2)
                | FragmentHeapCopyFaultPoint::AfterImportedSlot(2)
                | FragmentHeapCopyFaultPoint::AfterImportedStartByte(_)
                | FragmentHeapCopyFaultPoint::AfterExportedRoot(_)
                | FragmentHeapCopyFaultPoint::AfterCandidateValidation
                | FragmentHeapCopyFaultPoint::BeforeFinalMatch
                | FragmentHeapCopyFaultPoint::BeforeSwap => 2,
                _ => 0,
            };
            assert_eq!(
                physical_after.initialized_records_dropped
                    - physical_before.initialized_records_dropped,
                expected_drops
            );
            drop(failure.owner);
        }
    }

    #[test]
    fn fragment_heap_copy_identity_faults_are_import_relative_on_inhabited_owner() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let faults = (1..=8)
            .map(FragmentHeapCopyFaultPoint::AfterImportedWord)
            .chain((1..=3).flat_map(|ordinal| {
                [
                    FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal),
                    FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal),
                ]
            }))
            .chain((1..=3).map(FragmentHeapCopyFaultPoint::AfterImportedStartByte));
        for fault in faults {
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                    old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 5,
                },
            )
            .unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                    .unwrap(),
                ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap(),
            ]
            .into_boxed_slice();
            let roots_ptr = roots.as_ptr();
            let transit = owner
                .prepare_fragment_heap_copy_transit(
                    &domain.lease,
                    fragments.sealed_local_identity_graph(),
                )
                .unwrap();
            let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
            let physical_before = test_lifecycle();
            let failure = match owner.install_fragment_copy_with_fault(
                &domain.lease,
                roots,
                transit,
                fault,
            ) {
                Ok(_) => panic!("relative inhabited fault {fault:?} must reject"),
                Err(failure) => failure,
            };
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                retirements + 1
            );
            let physical_after = test_lifecycle();
            assert_eq!(
                physical_after.fragment_copy_commits,
                physical_before.fragment_copy_commits
            );
            assert_eq!(
                physical_after.allocations - physical_before.allocations,
                physical_after.deallocations - physical_before.deallocations
            );
            let expected_record_drops = match fault {
                FragmentHeapCopyFaultPoint::AfterImportedWord(1..=6) => 1,
                FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal)
                | FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal) => 1 + ordinal,
                FragmentHeapCopyFaultPoint::AfterImportedWord(7..=8)
                | FragmentHeapCopyFaultPoint::AfterImportedStartByte(_) => 4,
                _ => unreachable!("the inhabited identity fault cohort is closed"),
            };
            assert_eq!(
                physical_after.initialized_records_dropped
                    - physical_before.initialized_records_dropped,
                expected_record_drops
            );
            failure.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_native_record_faults_preserve_inhabited_owner() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let faults = (1..=3)
            .map(
                |child| FragmentHeapCopyFaultPoint::AfterImportedNativeRecordChild {
                    record: 1,
                    child,
                },
            )
            .chain((1..=2).flat_map(|ordinal| {
                [
                    FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal),
                    FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal),
                ]
            }))
            .chain((1..=4).map(FragmentHeapCopyFaultPoint::AfterExportedRoot))
            .chain([
                FragmentHeapCopyFaultPoint::AfterCandidateValidation,
                FragmentHeapCopyFaultPoint::BeforeFinalMatch,
                FragmentHeapCopyFaultPoint::BeforeSwap,
            ]);
        for fault in faults {
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                    old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 4,
                },
            )
            .unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                    .unwrap(),
                ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap(),
            ]
            .into_boxed_slice();
            let roots_content = roots.clone();
            let roots_ptr = roots.as_ptr();
            let transit = owner
                .prepare_fragment_heap_copy_transit(
                    &domain.lease,
                    fragments.sealed_native_record_graph(),
                )
                .unwrap();
            let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
            let before = test_lifecycle();
            let failure = match owner.install_fragment_copy_with_fault(
                &domain.lease,
                roots,
                transit,
                fault,
            ) {
                Ok(_) => panic!("NativeRecord fault {fault:?} must reject before publication"),
                Err(failure) => failure,
            };
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(failure.existing_roots, roots_content);
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                retirements + 1
            );
            let after = test_lifecycle();
            assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
            assert_eq!(
                after.allocations - before.allocations,
                after.deallocations - before.deallocations
            );
            let expected_record_drops = match fault {
                FragmentHeapCopyFaultPoint::AfterImportedNativeRecordChild { .. } => 1,
                FragmentHeapCopyFaultPoint::AfterImportedRecord(ordinal)
                | FragmentHeapCopyFaultPoint::AfterImportedSlot(ordinal) => 1 + ordinal,
                FragmentHeapCopyFaultPoint::AfterExportedRoot(_)
                | FragmentHeapCopyFaultPoint::AfterCandidateValidation
                | FragmentHeapCopyFaultPoint::BeforeFinalMatch
                | FragmentHeapCopyFaultPoint::BeforeSwap => 3,
                _ => unreachable!("the NativeRecord fault cohort is closed"),
            };
            assert_eq!(
                after.initialized_records_dropped - before.initialized_records_dropped,
                expected_record_drops
            );
            failure.owner.close();
        }
    }

    #[test]
    fn native_record_exact_boxes_are_named_failure_atomic_sites() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for fault in [
            FragmentHeapCopyFaultPoint::BeforeNativeRecordFieldNamesBox,
            FragmentHeapCopyFaultPoint::BeforeNativeRecordSourceChildrenBox,
            FragmentHeapCopyFaultPoint::BeforeNativeRecordDestinationChildrenBox,
        ] {
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 7, DirectStartShape::Boxed),
                    old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 4,
                },
            )
            .unwrap();
            let projection = owner_projection_state(&owner);
            let roots = vec![
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                    .unwrap(),
                ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap(),
            ]
            .into_boxed_slice();
            let roots_content = roots.clone();
            let roots_ptr = roots.as_ptr();
            let transit = owner
                .prepare_fragment_heap_copy_transit(
                    &domain.lease,
                    fragments.sealed_native_record_graph(),
                )
                .unwrap();
            let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
            let before = test_lifecycle();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, roots, transit, fault)
                .err()
                .expect("each exact-box site rejects before publication");
            assert_eq!(failure.rejection, FragmentHeapCopyRejection::Allocation);
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(failure.existing_roots, roots_content);
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                retirements + 1
            );
            let after = test_lifecycle();
            assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
            assert_eq!(
                after.allocations - before.allocations,
                after.deallocations - before.deallocations
            );
            let expected_record_drops =
                if fault == FragmentHeapCopyFaultPoint::BeforeNativeRecordDestinationChildrenBox {
                    1
                } else {
                    0
                };
            assert_eq!(
                after.initialized_records_dropped - before.initialized_records_dropped,
                expected_record_drops
            );
            failure.owner.close();
        }

        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_native_record_graph(),
            )
            .unwrap();
        let success = match owner.install_fragment_copy_with_fault(
            &domain.lease,
            Box::new([]),
            transit,
            FragmentHeapCopyFaultPoint::AfterImportedNativeRecordChild {
                record: 2,
                child: 1,
            },
        ) {
            Ok(success) => success,
            Err(_) => panic!("an empty record has no child rewrite seam"),
        };
        assert_eq!(success.exported_roots.len(), 4);
        success.owner.close();
    }

    #[test]
    fn fragment_heap_copy_cold_only_import_has_no_start_byte_fault_seam() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 5, DirectStartShape::Boxed),
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 3,
            },
        )
        .unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_identity_roots())
            .unwrap();
        let success = match owner.install_fragment_copy_with_fault(
            &domain.lease,
            Box::new([]),
            transit,
            FragmentHeapCopyFaultPoint::AfterImportedStartByte(1),
        ) {
            Ok(success) => success,
            Err(_) => panic!("a cold-only import has no imported start-byte seam"),
        };
        assert_eq!(success.exported_roots.len(), 3);
        assert_eq!(
            LiveB5Source::open(&success.owner)
                .unwrap()
                .descriptor
                .young_len,
            3
        );
        success.owner.close();
    }

    #[test]
    fn fragment_heap_copy_faults_cover_existing_b5_replacement() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        for point in [
            RelocationFaultPoint::BeforeAllocation,
            RelocationFaultPoint::AfterHeader,
            RelocationFaultPoint::AfterDescriptor,
            RelocationFaultPoint::AfterYoungWord(1),
            RelocationFaultPoint::AfterOldWord(1),
            RelocationFaultPoint::AfterOldStartByte(1),
            RelocationFaultPoint::BeforeRootAllocation,
            RelocationFaultPoint::AfterRootRewrite(1),
            RelocationFaultPoint::BeforeDescriptorAllocation(1),
            RelocationFaultPoint::AfterDescriptorPayloadClone(1),
            RelocationFaultPoint::AfterDescriptorRecord(1),
            RelocationFaultPoint::AfterDescriptorSlot(1),
        ] {
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(3, 5, DirectStartShape::Boxed),
                    old: direct_input(2, DirectStartShape::Cons),
                    resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 2,
                },
            )
            .unwrap();
            let identity = owner.owner_identity().unwrap();
            let bytes = owner.requested_bytes().unwrap();
            let projection = owner_projection_state(&owner);
            let root = owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap();
            let roots = vec![root].into_boxed_slice();
            let roots_ptr = roots.as_ptr();
            let (fragment, probe) = fragments.sealed_tuple(&[66]);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
            let physical_before = test_lifecycle();
            let fault = FragmentHeapCopyFaultPoint::Existing(point);
            let failure = match owner.install_fragment_copy_with_fault(
                &domain.lease,
                roots,
                transit,
                fault,
            ) {
                Ok(_) => panic!("replacement fault {point:?} must reject"),
                Err(failure) => failure,
            };
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::Injected(fault)
            );
            assert_eq!(failure.owner.owner_identity().unwrap(), identity);
            assert_eq!(failure.owner.requested_bytes().unwrap(), bytes);
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
            assert_eq!(failure.existing_roots.as_ref(), &[root]);
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                retirements + 1
            );
            assert!(probe.upgrade().is_none());
            let physical_after = test_lifecycle();
            assert_eq!(
                physical_after.fragment_copy_commits,
                physical_before.fragment_copy_commits
            );
            assert_eq!(
                physical_after.allocations - physical_before.allocations,
                physical_after.deallocations - physical_before.deallocations
            );
            drop(failure.owner);
        }
    }

    #[test]
    fn fragment_heap_copy_normalizes_large_structural_maps_to_one_canonical_descriptor() {
        for source_shape in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap] {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let pairs = (0..40_i64)
                .rev()
                .map(|key| (key, key * 10))
                .collect::<Vec<_>>();
            let (fragment, probe) = match source_shape {
                FragmentObjectShape::FlatMap => fragments.sealed_flat_map(&pairs),
                FragmentObjectShape::HamtMap => {
                    fragments.sealed_hamt_map_with_duplicate_roots(&pairs)
                }
                _ => unreachable!("the structural map cohort is exhaustive"),
            };
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
                Ok(success) => success,
                Err(_) => panic!("valid structural Fragment map must install"),
            };
            assert!(probe.upgrade().is_none());
            let expected_root_count = if source_shape == FragmentObjectShape::HamtMap {
                2
            } else {
                1
            };
            assert_eq!(success.exported_roots.len(), expected_root_count);
            let expected = (0..40_i64)
                .flat_map(|key| [key, key * 10])
                .map(|value| ExecutionWord::small(value).unwrap())
                .collect::<Vec<_>>();
            let source = LiveB5Source::open(&success.owner).unwrap();
            let growth = B5Growth {
                young_capacity: source.descriptor.young_capacity + 1,
                old_capacity: source.descriptor.old_capacity + 1,
                cold_capacity: source.descriptor.cold_capacity + 1,
            };
            let grown = match success.owner.grow_stopped(success.exported_roots, growth) {
                Ok(grown) => grown,
                Err(_) => panic!("copied structural Fragment map must relocate"),
            };
            let collected = match grown.owner.collect_stopped(grown.roots) {
                Ok(collected) => collected,
                Err(_) => panic!("copied structural Fragment map must collect"),
            };
            if source_shape == FragmentObjectShape::HamtMap {
                assert_eq!(collected.roots[0], collected.roots[1]);
            }
            let DecodedExecutionWord::External(reference) = collected.roots[0].decode().unwrap()
            else {
                panic!("canonical map must remain a descriptor reference");
            };
            let descriptor_reference = collected
                .owner
                .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                .unwrap();
            let ResidentDescriptorView::FlatMap(descriptor) = collected
                .owner
                .project_descriptor(descriptor_reference)
                .unwrap()
            else {
                panic!("structural map must normalize to the canonical resident map");
            };
            assert_eq!(descriptor.pair_count, 40);
            assert_eq!(descriptor.order, FlatMapPhysicalOrder::CanonicalAtBuild);
            assert_eq!(descriptor.children.slots.as_ref(), expected);
            collected.owner.close();
        }
    }
    #[test]
    fn fragment_heap_copy_rebuilds_and_retires_ten_thousand_nested_structural_maps() {
        for (shape, depth) in [
            (FragmentObjectShape::FlatMap, 1),
            (FragmentObjectShape::HamtMap, 1),
            (FragmentObjectShape::FlatMap, 10_000),
            (FragmentObjectShape::HamtMap, 10_000),
        ] {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let (fragment, probe) = fragments.sealed_nested_structural_map_chain(shape, depth);
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
                Ok(success) => success,
                Err(_) => panic!("nested structural Fragment map chain must copy"),
            };
            assert!(probe.upgrade().is_none());
            assert_eq!(success.exported_roots.len(), 1);
            let DecodedExecutionWord::External(reference) =
                success.exported_roots[0].decode().unwrap()
            else {
                panic!("nested structural Fragment map root must export a descriptor");
            };
            let reference = success
                .owner
                .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                .unwrap();
            let ResidentDescriptorView::FlatMap(map) =
                success.owner.project_descriptor(reference).unwrap()
            else {
                panic!("nested structural Fragment map root must normalize to a flat map");
            };
            assert_eq!(map.pair_count, 1);
            assert_eq!(map.order, FlatMapPhysicalOrder::CanonicalAtBuild);
            success.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_rejects_duplicate_structural_map_keys_before_publication() {
        for shape in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap] {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&owner);
            let (fragment, probe) = match shape {
                FragmentObjectShape::FlatMap => fragments.sealed_flat_map(&[(1, 10), (1, 20)]),
                FragmentObjectShape::HamtMap => fragments.sealed_hamt_map(&[(1, 10), (1, 20)]),
                _ => unreachable!("the structural map cohort is exhaustive"),
            };
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = test_lifecycle();
            let failure = owner
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .err()
                .expect("duplicate structural Fragment map keys must reject");
            assert_eq!(
                failure.rejection,
                FragmentHeapCopyRejection::MapSemantics(PersistentMapRejection::DuplicateKey)
            );
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert!(failure.existing_roots.is_empty());
            assert!(probe.upgrade().is_none());
            let after = test_lifecycle();
            assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
            assert_eq!(
                after.allocations - before.allocations,
                after.deallocations - before.deallocations
            );
            failure.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_flat_map_planning_report_is_phase_exact() {
        fn report_for(
            owner: &RegionSetOwner,
            domain: &Domain,
            fragment: SealedUniqueFragment,
        ) -> FragmentCopyPlanningReport {
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let (destination, _) = owner.begin_fragment_heap_copy(&domain.lease).unwrap();
            let source = match transit.into_heap_copy_source(&destination) {
                Ok(source) => source,
                Err(_) => panic!("matching Fragment copy destination must admit"),
            };
            let live = LiveB5Source::open(owner).unwrap();
            let plan = FragmentCopyPlan::prepare(
                &source,
                live.descriptor.young_len,
                live.descriptor.cold_len,
                &FragmentHeapCopyFaultSelector::default(),
            )
            .unwrap();
            let report = plan.planning_report;
            drop(plan);
            assert!(!source.retire_contained());
            report
        }

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (ordinary, ordinary_probe) = fragments.sealed_tuple(&[1, 2]);
        let ordinary = report_for(&owner, &domain, ordinary);
        assert_eq!(ordinary.map_schedule.map_count(), 0);
        assert_eq!(ordinary.map_schedule.pair_count(), 0);
        assert_eq!(ordinary.map_schedule.retained_known_payload_bytes(), 0);
        assert_eq!(ordinary.map_schedule.retained_known_allocations(), 0);
        assert_eq!(ordinary.flat_map_source_child_capacity, 0);
        assert_eq!(ordinary.flat_map_destination_child_capacity, 0);
        assert_eq!(ordinary.flat_map_source_child_payload_bytes, 0);
        assert_eq!(ordinary.flat_map_destination_child_payload_bytes, 0);
        assert_eq!(ordinary.flat_map_child_allocations, 0);
        assert_eq!(
            ordinary.schedule_build_phase_known_payload_bytes,
            ordinary
                .root_payload_bytes
                .checked_add(
                    ordinary
                        .map_schedule
                        .simultaneous_peak_known_payload_bytes(),
                )
                .unwrap()
        );
        assert_eq!(
            ordinary.post_schedule_peak_known_payload_bytes,
            ordinary
                .map_schedule
                .retained_known_payload_bytes()
                .checked_add(ordinary.post_schedule_generic_peak_known_payload_bytes)
                .unwrap()
        );
        assert_eq!(
            ordinary.post_schedule_known_allocation_peak,
            ordinary.map_schedule.retained_known_allocations()
                + ordinary.post_schedule_generic_allocation_peak
        );
        assert_eq!(
            ordinary.simultaneous_peak_known_payload_bytes,
            ordinary
                .schedule_build_phase_known_payload_bytes
                .max(ordinary.post_schedule_peak_known_payload_bytes)
        );
        assert!(ordinary.map_schedule.unavailable_axes_are_explicit());
        assert_eq!(ordinary.hash_table_bucket_bytes, None);
        assert_eq!(ordinary.allocator_header_bytes, None);
        assert_eq!(ordinary.rss_bytes, None);
        assert!(ordinary_probe.upgrade().is_none());

        for (pairs, expected_pairs) in [(Vec::new(), 0_usize), (vec![(1, 10)], 1)] {
            let (fragment, probe) = fragments.sealed_flat_map(&pairs);
            let report = report_for(&owner, &domain, fragment);
            assert_eq!(report.map_schedule.map_count(), 1);
            assert_eq!(report.map_schedule.pair_count(), expected_pairs);
            assert_eq!(report.flat_map_source_child_capacity, expected_pairs * 2);
            assert_eq!(
                report.flat_map_destination_child_capacity,
                expected_pairs * 2
            );
            assert_eq!(
                report.simultaneous_peak_known_payload_bytes,
                report
                    .schedule_build_phase_known_payload_bytes
                    .max(report.post_schedule_peak_known_payload_bytes)
            );
            assert!(probe.upgrade().is_none());
        }

        let (nested, nested_probe) = fragments.sealed_nested_flat_maps();
        let nested = report_for(&owner, &domain, nested);
        assert_eq!(nested.map_schedule.map_count(), 2);
        assert_eq!(nested.map_schedule.pair_count(), 2);
        assert_eq!(nested.flat_map_source_child_capacity, 4);
        assert_eq!(nested.flat_map_destination_child_capacity, 4);
        assert_eq!(nested.flat_map_child_allocations, 4);
        assert_eq!(
            nested.simultaneous_peak_known_payload_bytes,
            nested
                .schedule_build_phase_known_payload_bytes
                .max(nested.post_schedule_peak_known_payload_bytes)
        );
        assert!(nested_probe.upgrade().is_none());

        let pairs = (0..40_i64)
            .rev()
            .map(|key| (key, key * 10))
            .collect::<Vec<_>>();
        let (map, map_probe) = fragments.sealed_flat_map(&pairs);
        let map = report_for(&owner, &domain, map);
        assert_eq!(map.map_schedule.map_count(), 1);
        assert_eq!(map.map_schedule.pair_count(), 40);
        assert!(map.map_schedule.builder_map_capacity() > 1);
        assert_eq!(map.flat_map_source_child_capacity, 80);
        assert_eq!(map.flat_map_destination_child_capacity, 80);
        assert_eq!(
            map.flat_map_source_child_payload_bytes,
            u64::try_from(80 * size_of::<FragmentStorageWord>()).unwrap()
        );
        assert_eq!(
            map.flat_map_destination_child_payload_bytes,
            u64::try_from(80 * size_of::<ExecutionWord>()).unwrap()
        );
        assert_eq!(map.flat_map_child_allocations, 2);
        assert_eq!(
            map.schedule_build_phase_known_payload_bytes,
            map.root_payload_bytes
                .checked_add(map.map_schedule.simultaneous_peak_known_payload_bytes())
                .unwrap()
        );
        assert_eq!(
            map.post_schedule_peak_known_payload_bytes,
            map.map_schedule
                .retained_known_payload_bytes()
                .checked_add(map.post_schedule_generic_peak_known_payload_bytes)
                .unwrap()
        );
        assert_eq!(
            map.post_schedule_known_allocation_peak,
            map.map_schedule.retained_known_allocations()
                + map.post_schedule_generic_allocation_peak
        );
        assert_eq!(
            map.simultaneous_peak_known_payload_bytes,
            map.schedule_build_phase_known_payload_bytes
                .max(map.post_schedule_peak_known_payload_bytes)
        );
        assert!(map.schedule_build_control_inline_bytes > 0);
        assert!(map.post_schedule_control_inline_bytes > 0);
        assert!(map.map_schedule.unavailable_axes_are_explicit());
        assert_eq!(map.hash_table_bucket_bytes, None);
        assert_eq!(map.allocator_header_bytes, None);
        assert_eq!(map.rss_bytes, None);
        assert!(map_probe.upgrade().is_none());
        owner.close();
    }

    #[test]
    fn fragment_heap_copy_structural_map_semantic_reserve_faults_are_failure_atomic() {
        for shape in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap] {
            let baseline_domain = Domain::new();
            let baseline_fragments = HamtFragmentDomain::new(&baseline_domain.vm);
            let baseline_owner = RegionSetOwner::build_empty(&baseline_domain.lease).unwrap();
            let (baseline_fragment, baseline_probe) = match shape {
                FragmentObjectShape::FlatMap => {
                    baseline_fragments.sealed_flat_map(&[(3, 30), (1, 10), (2, 20)])
                }
                FragmentObjectShape::HamtMap => {
                    baseline_fragments.sealed_hamt_map(&[(3, 30), (1, 10), (2, 20)])
                }
                _ => unreachable!("the structural map cohort is exhaustive"),
            };
            let baseline_transit = baseline_owner
                .prepare_fragment_heap_copy_transit(&baseline_domain.lease, baseline_fragment)
                .unwrap();
            arm_semantic_reserve_fault(usize::MAX);
            let baseline = match baseline_owner.install_fragment_copy(
                &baseline_domain.lease,
                Box::new([]),
                baseline_transit,
            ) {
                Ok(success) => success,
                Err(_) => panic!("unarmed Fragment map copy must succeed"),
            };
            let (armed, reserve_attempts) = clear_semantic_reserve_fault();
            assert!(armed);
            assert!(reserve_attempts > 0);
            assert!(baseline_probe.upgrade().is_none());
            baseline.owner.close();

            for ordinal in 0..reserve_attempts {
                let domain = Domain::new();
                let fragments = HamtFragmentDomain::new(&domain.vm);
                let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
                let projection = owner_projection_state(&owner);
                let (fragment, probe) = match shape {
                    FragmentObjectShape::FlatMap => {
                        fragments.sealed_flat_map(&[(3, 30), (1, 10), (2, 20)])
                    }
                    FragmentObjectShape::HamtMap => {
                        fragments.sealed_hamt_map(&[(3, 30), (1, 10), (2, 20)])
                    }
                    _ => unreachable!("the structural map cohort is exhaustive"),
                };
                let transit = owner
                    .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                    .unwrap();
                let before = test_lifecycle();
                arm_semantic_reserve_fault(ordinal);
                let failure = owner
                    .install_fragment_copy(&domain.lease, Box::new([]), transit)
                    .err()
                    .expect("every observed Fragment map reserve ordinal must reject");
                assert!(matches!(
                    failure.rejection,
                    FragmentHeapCopyRejection::MapSemantics(PersistentMapRejection::Storage { .. })
                ));
                assert_eq!(owner_projection_state(&failure.owner), projection);
                assert!(failure.existing_roots.is_empty());
                assert!(probe.upgrade().is_none());
                assert!(!clear_semantic_reserve_fault().0);
                let after = test_lifecycle();
                assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
                assert_eq!(
                    after.allocations - before.allocations,
                    after.deallocations - before.deallocations
                );
                failure.owner.close();
            }
        }
    }

    #[test]
    fn fragment_heap_copy_flat_map_magic_values_copy_but_magic_keys_reject() {
        let value_domain = Domain::new();
        let value_fragments = HamtFragmentDomain::new(&value_domain.vm);
        let value_identity = Ref::external(
            erly_symbols::Ref::new(
                Atom::known("fragment-map-magic-value@copy.test"),
                7,
                &[181, 0, 0, 0, 0],
            )
            .unwrap(),
        );
        let expected_value_identity = value_identity.clone();
        let (value_payload, value_saves, value_drops) = tracked_magic_payload(None);
        let value_payload_alias = value_payload.clone();
        let value_owner = RegionSetOwner::build_empty(&value_domain.lease).unwrap();
        let (value_fragment, value_probe) =
            value_fragments.sealed_flat_map_with_magic(value_identity, value_payload, false);
        let value_transit = value_owner
            .prepare_fragment_heap_copy_transit(&value_domain.lease, value_fragment)
            .unwrap();
        let value_success = match value_owner.install_fragment_copy(
            &value_domain.lease,
            Box::new([]),
            value_transit,
        ) {
            Ok(success) => success,
            Err(_) => panic!("external MagicRef map value must copy"),
        };
        assert!(value_probe.upgrade().is_none());
        let DecodedExecutionWord::External(map_reference) =
            value_success.exported_roots[0].decode().unwrap()
        else {
            panic!("copied Fragment map must export one descriptor");
        };
        let map_reference = value_success
            .owner
            .descriptor_reference(NonZeroU32::new(map_reference.owner_slot()).unwrap())
            .unwrap();
        let ResidentDescriptorView::FlatMap(map) = value_success
            .owner
            .project_descriptor(map_reference)
            .unwrap()
        else {
            panic!("copied Fragment map must remain a flat map");
        };
        assert_eq!(map.pair_count, 1);
        assert_eq!(map.order, FlatMapPhysicalOrder::CanonicalAtBuild);
        assert_eq!(map.children.slots[0], ExecutionWord::small(1).unwrap());
        let DecodedExecutionWord::External(magic_reference) =
            map.children.slots[1].decode().unwrap()
        else {
            panic!("external MagicRef map value must remain a descriptor");
        };
        let magic_reference = value_success
            .owner
            .descriptor_reference(NonZeroU32::new(magic_reference.owner_slot()).unwrap())
            .unwrap();
        let ResidentDescriptorView::MagicRef(magic) = value_success
            .owner
            .project_descriptor(magic_reference)
            .unwrap()
        else {
            panic!("map value must select the MagicRef descriptor");
        };
        assert_eq!(magic.identity, expected_value_identity);
        assert!(magic.payload.same_shell(&value_payload_alias));
        assert_eq!(value_saves.load(Ordering::SeqCst), 0);
        value_success.owner.close();
        assert_eq!(value_drops.load(Ordering::SeqCst), 0);
        drop(value_payload_alias);
        assert_eq!(value_drops.load(Ordering::SeqCst), 1);

        let key_domain = Domain::new();
        let key_fragments = HamtFragmentDomain::new(&key_domain.vm);
        let key_identity = Ref::external(
            erly_symbols::Ref::new(
                Atom::known("fragment-map-magic-key@copy.test"),
                7,
                &[191, 0, 0, 0, 0],
            )
            .unwrap(),
        );
        let (key_payload, key_saves, key_drops) = tracked_magic_payload(None);
        let key_payload_alias = key_payload.clone();
        let key_owner = RegionSetOwner::build_empty(&key_domain.lease).unwrap();
        let key_projection = owner_projection_state(&key_owner);
        let (key_fragment, key_probe) =
            key_fragments.sealed_flat_map_with_magic(key_identity, key_payload, true);
        let key_transit = key_owner
            .prepare_fragment_heap_copy_transit(&key_domain.lease, key_fragment)
            .unwrap();
        let before = test_lifecycle();
        let key_failure = key_owner
            .install_fragment_copy(&key_domain.lease, Box::new([]), key_transit)
            .err()
            .expect("external MagicRef map key must reject before publication");
        assert_eq!(
            key_failure.rejection,
            FragmentHeapCopyRejection::MapSemantics(
                PersistentMapRejection::ExternalIdentityProvenance,
            )
        );
        assert_eq!(owner_projection_state(&key_failure.owner), key_projection);
        assert!(key_failure.existing_roots.is_empty());
        assert!(key_probe.upgrade().is_none());
        assert_eq!(key_saves.load(Ordering::SeqCst), 0);
        let after = test_lifecycle();
        assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
        assert_eq!(
            after.allocations - before.allocations,
            after.deallocations - before.deallocations
        );
        key_failure.owner.close();
        assert_eq!(key_drops.load(Ordering::SeqCst), 0);
        drop(key_payload_alias);
        assert_eq!(key_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fragment_heap_copy_structural_map_faults_are_failure_atomic() {
        for (shape, fault) in [FragmentObjectShape::FlatMap, FragmentObjectShape::HamtMap]
            .into_iter()
            .flat_map(|shape| {
                [
                    FragmentHeapCopyFaultPoint::BeforeFlatMapSourceChildrenBox,
                    FragmentHeapCopyFaultPoint::AfterImportedFlatMapChild { map: 1, child: 1 },
                    FragmentHeapCopyFaultPoint::BeforeFlatMapDestinationChildrenBox,
                ]
                .into_iter()
                .map(move |fault| (shape, fault))
            })
        {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&owner);
            let (fragment, probe) = match shape {
                FragmentObjectShape::FlatMap => fragments.sealed_flat_map(&[(2, 20), (1, 10)]),
                FragmentObjectShape::HamtMap => fragments.sealed_hamt_map(&[(2, 20), (1, 10)]),
                _ => unreachable!("the structural map cohort is exhaustive"),
            };
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = test_lifecycle();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
                .err()
                .expect("every structural map planning or child-import fault must reject");
            let expected = match fault {
                FragmentHeapCopyFaultPoint::BeforeFlatMapSourceChildrenBox
                | FragmentHeapCopyFaultPoint::BeforeFlatMapDestinationChildrenBox => {
                    FragmentHeapCopyRejection::Allocation
                }
                FragmentHeapCopyFaultPoint::AfterImportedFlatMapChild { .. } => {
                    FragmentHeapCopyRejection::Injected(fault)
                }
                _ => unreachable!("the structural map fault cohort is closed"),
            };
            assert_eq!(failure.rejection, expected);
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert!(failure.existing_roots.is_empty());
            assert!(probe.upgrade().is_none());
            let after = test_lifecycle();
            assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
            assert_eq!(
                after.allocations - before.allocations,
                after.deallocations - before.deallocations
            );
            failure.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_fun_preserves_metadata_aliases_growth_collection_and_retirement() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let before = test_lifecycle();
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (fragment, probe) = fragments.sealed_fun_with_aliased_tuple();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .unwrap_or_else(|failure| panic!("Fun copy rejected: {:?}", failure.rejection));
        assert!(probe.upgrade().is_none());
        assert_eq!(success.exported_roots.len(), 2);

        let assert_funs = |owner: &RegionSetOwner, roots: &[ExecutionWord]| {
            let DecodedExecutionWord::External(reference) = roots[0].decode().unwrap() else {
                panic!("a resident Fun exports one descriptor root");
            };
            let reference = owner
                .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                .unwrap();
            let fun = owner.project_fun_descriptor(reference).unwrap();
            assert_eq!(fun.kind, FunKind::Local);
            assert_eq!(fun.module.atom().as_str(), "b5_fragment_fun_module");
            assert_eq!(fun.function.atom().as_str(), "b5_fragment_fun_function");
            assert_eq!(fun.arity, 2);
            assert_eq!(fun.fun_label, 17);
            assert_eq!(fun.index, 3);
            assert_eq!(fun.old_index, -8);
            assert_eq!(fun.old_uniq, 91);
            assert_eq!(
                fun.new_uniq,
                Some(&core::array::from_fn::<_, 16, _>(|index| index as u8))
            );
            let creator = fun.creator.expect("local creator survives materialization");
            assert_eq!((creator.id(), creator.serial()), (0, 0));
            assert_eq!(fun.environment.len(), 2);
            assert_eq!(fun.environment[0], fun.environment[1]);
            assert!(matches!(
                fun.environment[0].decode().unwrap(),
                DecodedExecutionWord::Direct(_)
            ));

            let DecodedExecutionWord::External(reference) = roots[1].decode().unwrap() else {
                panic!("an external resident Fun exports one descriptor root");
            };
            let reference = owner
                .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                .unwrap();
            let fun = owner.project_fun_descriptor(reference).unwrap();
            assert_eq!(fun.kind, FunKind::External);
            assert_eq!(
                fun.module.atom().as_str(),
                "b5_fragment_external_fun_module"
            );
            assert_eq!(
                fun.function.atom().as_str(),
                "b5_fragment_external_fun_function"
            );
            assert_eq!(fun.arity, 300);
            assert_eq!(fun.fun_label, u32::MAX);
            assert_eq!(fun.index, 0);
            assert_eq!(fun.old_index, 0);
            assert_eq!(fun.old_uniq, 0);
            assert_eq!(fun.new_uniq, None);
            assert_eq!(fun.creator, None);
            assert!(fun.environment.is_empty());
        };

        assert_funs(&success.owner, &success.exported_roots);
        let grown = success
            .owner
            .grow_stopped(success.exported_roots, RELOCATION_GROWTH)
            .unwrap_or_else(|failure| panic!("Fun growth rejected: {:?}", failure.rejection));
        assert_funs(&grown.owner, &grown.roots);
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .unwrap_or_else(|failure| panic!("Fun collection rejected: {:?}", failure.rejection));
        assert_funs(&collected.owner, &collected.roots);
        assert_eq!(collected.report.reachable_descriptors, 2);
        assert_eq!(collected.report.reachable_young_objects, 1);
        let after_copy = test_lifecycle();
        assert_eq!(
            after_copy.fragment_copy_commits,
            before.fragment_copy_commits + 1
        );
        collected.owner.close();
        let after_close = test_lifecycle();
        assert_eq!(
            after_close.allocations - before.allocations,
            after_close.deallocations - before.deallocations
        );
    }

    #[test]
    fn fragment_heap_copy_fun_allocation_and_child_faults_are_failure_atomic() {
        for fault in [
            FragmentHeapCopyFaultPoint::BeforeFunSourceChildrenBox,
            FragmentHeapCopyFaultPoint::AfterImportedFunChild { fun: 1, child: 1 },
            FragmentHeapCopyFaultPoint::BeforeFunDestinationChildrenBox,
        ] {
            let domain = Domain::new();
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let projection = owner_projection_state(&owner);
            let (fragment, probe) = fragments.sealed_fun_with_aliased_tuple();
            let transit = owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let before = test_lifecycle();
            let failure = owner
                .install_fragment_copy_with_fault(&domain.lease, Box::new([]), transit, fault)
                .err()
                .expect("every Fun planning or child-import fault must reject");
            let expected = match fault {
                FragmentHeapCopyFaultPoint::BeforeFunSourceChildrenBox
                | FragmentHeapCopyFaultPoint::BeforeFunDestinationChildrenBox => {
                    FragmentHeapCopyRejection::Allocation
                }
                FragmentHeapCopyFaultPoint::AfterImportedFunChild { .. } => {
                    FragmentHeapCopyRejection::Injected(fault)
                }
                _ => unreachable!("the Fun fault cohort is closed"),
            };
            assert_eq!(failure.rejection, expected);
            assert_eq!(owner_projection_state(&failure.owner), projection);
            assert!(failure.existing_roots.is_empty());
            assert!(probe.upgrade().is_none());
            let after = test_lifecycle();
            assert_eq!(after.fragment_copy_commits, before.fragment_copy_commits);
            assert_eq!(
                after.allocations - before.allocations,
                after.deallocations - before.deallocations
            );
            failure.owner.close();
        }
    }

    #[test]
    fn fragment_heap_copy_fun_chain_is_iterative_on_small_stack() {
        std::thread::Builder::new()
            .name("fragment-copy-fun-chain".into())
            // Both depth 1 and depth 10,000 overflow a 128 KiB debug
            // worker. This 256 KiB envelope isolates that fixed frame floor
            // while the paired depths prove traversal stays iterative.
            .stack_size(256 * 1024)
            .spawn(|| {
                for depth in [1, 10_000] {
                    let domain = Domain::new();
                    let fragments = HamtFragmentDomain::new(&domain.vm);
                    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
                    let (fragment, probe) = fragments.sealed_nested_fun_chain(depth);
                    let transit = owner
                        .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                        .unwrap();
                    let success = owner
                        .install_fragment_copy(&domain.lease, Box::new([]), transit)
                        .unwrap_or_else(|failure| {
                            panic!("deep Fun copy rejected: {:?}", failure.rejection)
                        });
                    assert!(probe.upgrade().is_none());
                    let collected = success
                        .owner
                        .collect_stopped(success.exported_roots)
                        .unwrap_or_else(|failure| {
                            panic!("deep Fun collection rejected: {:?}", failure.rejection)
                        });
                    assert_eq!(collected.report.reachable_descriptors, depth);
                    assert_eq!(collected.report.reachable_young_objects, 0);
                    collected.owner.close();
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn fragment_heap_copy_preserves_aliases_and_numeric_payloads() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let fragment = fragments.sealed_alias_numeric_graph();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("closed alias graph must install"),
        };
        assert_eq!(success.exported_roots.len(), 5);
        assert_eq!(success.exported_roots[0], success.exported_roots[1]);
        let source = LiveB5Source::open(&success.owner).unwrap();
        let DecodedExecutionWord::Direct(tuple) = success.exported_roots[0].decode().unwrap()
        else {
            panic!("tuple must be direct");
        };
        let (space, index, _) = source
            .direct_coordinate(tuple, RelocationWordLocation::Root(0))
            .unwrap();
        let first = source
            .word(space, index + 1)
            .unwrap()
            .decode_execution()
            .unwrap();
        let second = source
            .word(space, index + 2)
            .unwrap()
            .decode_execution()
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(first, success.exported_roots[2]);
        match success.exported_roots[3].decode().unwrap() {
            DecodedExecutionWord::External(reference) => match success
                .owner
                .project_descriptor(
                    success
                        .owner
                        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                        .unwrap(),
                )
                .unwrap()
            {
                ResidentDescriptorView::Float(value) => {
                    assert_eq!(value.bits, 0x8000_0000_0000_0000);
                }
                _ => panic!("float must retain its typed descriptor"),
            },
            _ => panic!("float must be cold"),
        }
        match success.exported_roots[4].decode().unwrap() {
            DecodedExecutionWord::External(reference) => match success
                .owner
                .project_descriptor(
                    success
                        .owner
                        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                        .unwrap(),
                )
                .unwrap()
            {
                ResidentDescriptorView::BigInt(value) => {
                    assert_eq!(value.sign, ResidentBigIntSign::Negative);
                    assert_eq!(value.limbs.as_ref(), &[9, 1]);
                }
                _ => panic!("bignum must retain its typed descriptor"),
            },
            _ => panic!("bignum must be cold"),
        }
        drop(success.owner);
    }

    #[test]
    fn fragment_heap_copy_preserves_vm_local_identity_semantics_and_aliases() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        fn digest(value: &impl Hash) -> u64 {
            let mut hasher = DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        }

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let before = fragments.fragment_domain.lifecycle_snapshot();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_local_identity_graph(),
            )
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("the closed VM-local identity graph must install"),
        };
        assert_eq!(success.exported_roots.len(), 6);
        assert_eq!(success.exported_roots[0], success.exported_roots[1]);
        assert_ne!(success.exported_roots[0], success.exported_roots[3]);

        let source = LiveB5Source::open(&success.owner).unwrap();
        assert_eq!(source.descriptor.cold_len, 3);
        let DecodedExecutionWord::Direct(tuple) = success.exported_roots[0].decode().unwrap()
        else {
            panic!("the first-segment tuple must remain direct");
        };
        let (space, tuple_index, _) = source
            .direct_coordinate(tuple, RelocationWordLocation::Root(0))
            .unwrap();
        let tuple_fields = (1..=5)
            .map(|offset| {
                source
                    .word(space, tuple_index + offset)
                    .unwrap()
                    .decode_execution()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(tuple_fields[0], tuple_fields[1]);
        assert_eq!(tuple_fields[0], success.exported_roots[2]);
        assert_eq!(tuple_fields[2], success.exported_roots[3]);
        assert_eq!(tuple_fields[3], success.exported_roots[4]);
        assert_eq!(tuple_fields[4], success.exported_roots[5]);

        for (index, expected_kind) in [
            DescriptorRecordKind::ResidentRef,
            DescriptorRecordKind::ResidentPort,
            DescriptorRecordKind::ResidentPid,
        ]
        .into_iter()
        .enumerate()
        {
            let slot = NonZeroU32::new(u32::try_from(index + 1).unwrap()).unwrap();
            let reference = success.owner.descriptor_reference(slot).unwrap();
            assert_eq!(reference.generation, DescriptorSlotGeneration::INITIAL);
            assert_eq!(reference.kind, expected_kind);
            let DecodedExecutionWord::External(exported) =
                success.exported_roots[index + 2].decode().unwrap()
            else {
                panic!("each VM-local identity must be a cold descriptor");
            };
            assert_eq!(exported.owner_slot(), slot.get());
            assert_eq!(exported.word_offset(), 0);
        }

        let reference = match success
            .owner
            .project_descriptor(
                success
                    .owner
                    .descriptor_reference(NonZeroU32::new(1).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::Ref(value) => value.identity.clone(),
            _ => panic!("slot one must retain the reference"),
        };
        let port = match success
            .owner
            .project_descriptor(
                success
                    .owner
                    .descriptor_reference(NonZeroU32::new(2).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::Port(value) => value.identity.clone(),
            _ => panic!("slot two must retain the port"),
        };
        let pid = match success
            .owner
            .project_descriptor(
                success
                    .owner
                    .descriptor_reference(NonZeroU32::new(3).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::Pid(value) => value.identity.clone(),
            _ => panic!("slot three must retain the pid"),
        };
        let expected_reference = Ref::from_internal(
            domain.vm.clone(),
            &[(1 << 18) - 1, (1 << 16) | (1 << 17), u32::MAX, 0x43, 0],
        );
        let expected_port = domain.vm.mint_port((1 << 60) - 1).unwrap();
        let expected_pid = domain.vm.mint_pid((1 << 28) - 1, u32::MAX).unwrap();
        assert_eq!(reference, expected_reference);
        assert_eq!(
            reference.cmp(&expected_reference),
            core::cmp::Ordering::Equal
        );
        assert_eq!(digest(&reference), digest(&expected_reference));
        assert_eq!(reference.to_string(), expected_reference.to_string());
        #[cfg(not(miri))]
        assert_eq!(
            Term::reference(reference.clone()),
            Term::reference(expected_reference)
        );
        assert_eq!(port, expected_port);
        assert_eq!(port.cmp(&expected_port), core::cmp::Ordering::Equal);
        assert_eq!(digest(&port), digest(&expected_port));
        assert_eq!(port.to_string(), expected_port.to_string());
        #[cfg(not(miri))]
        assert_eq!(Term::port(port.clone()), Term::port(expected_port));
        assert_eq!(pid, expected_pid);
        assert_eq!(pid.cmp(&expected_pid), core::cmp::Ordering::Equal);
        assert_eq!(digest(&pid), digest(&expected_pid));
        assert_eq!(pid.to_string(), expected_pid.to_string());
        #[cfg(not(miri))]
        assert_eq!(Term::pid(pid.clone()), Term::pid(expected_pid));

        let old_reference_display = reference.to_string();
        let old_port_display = port.to_string();
        let old_pid_display = pid.to_string();
        let token = domain.vm.begin_distribution_incarnation().unwrap();
        let node = NodeName::parse("fragment-copy@identity.test").unwrap();
        let mut reservation = NodeIdentityReservation::select(node.clone(), 37);
        let activated = reservation.wire_identity();
        domain
            .vm
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        for (node_atom, creation) in [
            (reference.node_atom(), reference.creation()),
            (port.node_atom(), port.creation()),
            (pid.node_atom(), pid.creation()),
        ] {
            assert_eq!(node_atom, activated.atom().clone());
            assert_eq!(creation, activated.creation());
        }
        assert_ne!(reference.to_string(), old_reference_display);
        assert_ne!(port.to_string(), old_port_display);
        assert_ne!(pid.to_string(), old_pid_display);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            before.retirements + 1
        );
        success.owner.close();
    }

    #[test]
    fn fragment_heap_copy_external_identities_alias_relocate_collect_and_release_one_incarnation() {
        fn descriptor<'owner>(
            owner: &'owner RegionSetOwner,
            root: ExecutionWord,
        ) -> ResidentDescriptorView<'owner> {
            let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
                panic!("an ordinary External identity must remain cold");
            };
            owner
                .project_descriptor(
                    owner
                        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                        .unwrap(),
                )
                .unwrap()
        }

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (fragment, fragment_probe, lease, node, creation) =
            fragments.sealed_external_identity_graph();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = owner
            .install_fragment_copy(&domain.lease, Box::new([]), transit)
            .ok()
            .expect("the exact ordinary External identity graph installs");
        assert!(fragment_probe.upgrade().is_none());
        assert_eq!(success.exported_roots.len(), 5);
        assert_eq!(success.exported_roots[0], success.exported_roots[1]);

        match descriptor(&success.owner, success.exported_roots[2]) {
            ResidentDescriptorView::Ref(value) => {
                assert_eq!(value.identity.node_atom().as_str(), node.as_str());
                assert_eq!(value.identity.creation(), creation);
                assert_eq!(value.identity.ids(), [59, 61, 67]);
            }
            _ => panic!("the reference must retain its exact descriptor"),
        }
        match descriptor(&success.owner, success.exported_roots[3]) {
            ResidentDescriptorView::Port(value) => {
                assert_eq!(value.identity.node_atom().as_str(), node.as_str());
                assert_eq!(value.identity.creation(), creation);
                assert_eq!(value.identity.id(), 71);
            }
            _ => panic!("the port must retain its exact descriptor"),
        }
        match descriptor(&success.owner, success.exported_roots[4]) {
            ResidentDescriptorView::Pid(value) => {
                assert_eq!(value.identity.node_atom().as_str(), node.as_str());
                assert_eq!(value.identity.creation(), creation);
                assert_eq!((value.identity.id(), value.identity.serial()), (73, 79));
            }
            _ => panic!("the pid must retain its exact descriptor"),
        }

        let source = LiveB5Source::open(&success.owner).unwrap();
        assert_eq!(source.descriptor.cold_len, 3);
        let DecodedExecutionWord::Direct(tuple) = success.exported_roots[0].decode().unwrap()
        else {
            panic!("the aliasing parent tuple must remain direct");
        };
        let (space, tuple_index, _) = source
            .direct_coordinate(tuple, RelocationWordLocation::Root(0))
            .unwrap();
        assert_eq!(
            source
                .word(space, tuple_index + 1)
                .unwrap()
                .decode_execution()
                .unwrap(),
            success.exported_roots[2]
        );
        assert_eq!(
            source
                .word(space, tuple_index + 2)
                .unwrap()
                .decode_execution()
                .unwrap(),
            success.exported_roots[2]
        );
        let growth = B5Growth {
            young_capacity: source.descriptor.young_capacity + 2,
            old_capacity: source.descriptor.old_capacity + 2,
            cold_capacity: source.descriptor.cold_capacity + 2,
        };
        drop(source);
        let grown = success
            .owner
            .grow_stopped(success.exported_roots, growth)
            .ok()
            .expect("ordinary External identity descriptors relocate");
        assert_eq!(grown.roots[0], grown.roots[1]);
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("ordinary External identity descriptors collect");
        assert_eq!(collected.roots[0], collected.roots[1]);
        assert_eq!(
            LiveB5Source::open(&collected.owner)
                .unwrap()
                .descriptor
                .cold_len,
            3
        );

        drop(lease);
        assert!(NodeIdentityReservation::exact(node.clone(), creation).is_err());
        collected.owner.close();
        assert!(NodeIdentityReservation::exact(node, creation).is_ok());

        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let destination_before = owner_projection_state(&owner);
        let (fragment, fragment_probe, lease, node, creation) =
            fragments.sealed_external_identity_graph();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let failure = owner
            .install_fragment_copy_with_fault(
                &domain.lease,
                Box::new([]),
                transit,
                FragmentHeapCopyFaultPoint::BeforeSwap,
            )
            .err()
            .expect("the late injected fault rejects before publication");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Injected(FragmentHeapCopyFaultPoint::BeforeSwap)
        );
        assert_eq!(owner_projection_state(&failure.owner), destination_before);
        assert!(fragment_probe.upgrade().is_none());
        drop(lease);
        assert!(NodeIdentityReservation::exact(node.clone(), creation).is_ok());
        failure.owner.close();
    }

    #[test]
    fn fragment_heap_copy_preserves_native_record_metadata_values_and_aliases() {
        fn descriptor(
            owner: &RegionSetOwner,
            root: ExecutionWord,
        ) -> &ResidentNativeRecordDescriptor {
            let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
                panic!("a copied NativeRecord must remain cold");
            };
            match owner
                .project_descriptor(
                    owner
                        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                        .unwrap(),
                )
                .unwrap()
            {
                ResidentDescriptorView::NativeRecord(record) => record,
                _ => panic!("the copied NativeRecord must retain its descriptor kind"),
            }
        }

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_native_record_graph(),
            )
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("the closed NativeRecord graph must install"),
        };
        assert_eq!(success.exported_roots.len(), 4);
        assert_eq!(success.exported_roots[0], success.exported_roots[1]);
        let field_low = crate::atom_registry::intern("fragment_record_field_low").index();
        let field_high = crate::atom_registry::intern("fragment_record_field_high").index();
        let record = descriptor(&success.owner, success.exported_roots[0]);
        assert_eq!(record.module.atom().as_str(), "fragment_record_module");
        assert_eq!(record.name.atom().as_str(), "fragment_record_name");
        assert!(record.is_exported);
        assert_eq!(
            record
                .field_names
                .iter()
                .map(AtomIndex::index)
                .collect::<Vec<_>>(),
            [field_high, field_low, field_high]
        );
        assert_eq!(record.children.slots.len(), 3);
        assert_eq!(record.children.slots[0], success.exported_roots[3]);
        assert_eq!(record.children.slots[1], ExecutionWord::small(42).unwrap());
        assert_eq!(record.children.slots[2], success.exported_roots[3]);
        let empty = descriptor(&success.owner, success.exported_roots[2]);
        assert!(!empty.is_exported);
        assert!(empty.field_names.is_empty());
        assert!(empty.children.slots.is_empty());

        let source = LiveB5Source::open(&success.owner).unwrap();
        assert_eq!(source.descriptor.cold_len, 2);
        let growth = B5Growth {
            young_capacity: source.descriptor.young_capacity + 2,
            old_capacity: source.descriptor.old_capacity + 2,
            cold_capacity: source.descriptor.cold_capacity + 2,
        };
        let grown = match success.owner.grow_stopped(success.exported_roots, growth) {
            Ok(grown) => grown,
            Err(_) => panic!("the copied NativeRecord graph must relocate"),
        };
        let collected = match grown.owner.collect_stopped(grown.roots) {
            Ok(collected) => collected,
            Err(_) => panic!("the copied NativeRecord graph must collect"),
        };
        let record = descriptor(&collected.owner, collected.roots[0]);
        assert_eq!(record.children.slots[0], collected.roots[3]);
        assert_eq!(record.children.slots[2], collected.roots[3]);
        assert_eq!(
            record
                .field_names
                .iter()
                .map(AtomIndex::index)
                .collect::<Vec<_>>(),
            [field_high, field_low, field_high]
        );
        collected.owner.close();
    }

    #[test]
    fn fragment_heap_copy_plans_deep_native_record_chains_iteratively() {
        const DEPTH: usize = 1_024;

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_native_record_chain(DEPTH),
            )
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("the deep NativeRecord chain must install iteratively"),
        };
        assert_eq!(success.exported_roots.len(), 1);
        assert_eq!(
            LiveB5Source::open(&success.owner)
                .unwrap()
                .descriptor
                .cold_len,
            DEPTH
        );
        let collected = match success.owner.collect_stopped(success.exported_roots) {
            Ok(collected) => collected,
            Err(_) => panic!("the deep NativeRecord chain must collect iteratively"),
        };
        let source = LiveB5Source::open(&collected.owner).unwrap();
        assert_eq!(source.descriptor.cold_len, DEPTH);
        let mut word = collected.roots[0];
        for index in 0..DEPTH {
            let DecodedExecutionWord::External(reference) = word.decode().unwrap() else {
                panic!("NativeRecord chain entry {index} must remain cold");
            };
            let descriptor = match collected
                .owner
                .project_descriptor(
                    collected
                        .owner
                        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                        .unwrap(),
                )
                .unwrap()
            {
                ResidentDescriptorView::NativeRecord(descriptor) => descriptor,
                _ => panic!("NativeRecord chain entry {index} changed kind"),
            };
            assert_eq!(descriptor.children.slots.len(), 1);
            word = descriptor.children.slots[0];
        }
        assert_eq!(word, ExecutionWord::nil());
        collected.owner.close();
    }

    #[test]
    fn native_record_copy_binding_rejection_and_receiver_loss_retire_source() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let source_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let destination_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let destination_before = owner_projection_state(&destination_owner);
        let roots = vec![ExecutionWord::small(71).unwrap()].into_boxed_slice();
        let roots_content = roots.clone();
        let roots_ptr = roots.as_ptr();
        let transit = source_owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_native_record_graph(),
            )
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let failure = destination_owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("a sibling owner generation cannot admit the record source");
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                FragmentHeapCopyBindingRejection::OwnerGenerationMismatch,
            ))
        );
        assert_eq!(owner_projection_state(&failure.owner), destination_before);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(failure.existing_roots, roots_content);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        source_owner.close();
        failure.owner.close();

        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let owner_before = owner_projection_state(&owner);
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_native_record_graph(),
            )
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        std::thread::scope(|scope| {
            scope
                .spawn(move || drop(transit))
                .join()
                .expect("receiver loss contains NativeRecord source retirement");
        });
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        assert_eq!(owner_projection_state(&owner), owner_before);
        owner.close();
    }

    #[test]
    fn fragment_heap_copy_preserves_exact_reference_shells_through_relocation() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        fn digest(value: &Ref) -> u64 {
            let mut hasher = DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        }

        fn projected_ref(owner: &RegionSetOwner, root: ExecutionWord) -> Ref {
            let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
                panic!("a copied reference must remain cold");
            };
            match owner
                .project_descriptor(
                    owner
                        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                        .unwrap(),
                )
                .unwrap()
            {
                ResidentDescriptorView::Ref(value) => value.identity.clone(),
                _ => panic!("the copied reference must retain its descriptor kind"),
            }
        }

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_reference_shape_graph(),
            )
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("the closed reference-shape graph must install"),
        };
        let short = projected_ref(&success.owner, success.exported_roots[1]);
        let wide = projected_ref(&success.owner, success.exported_roots[2]);
        let pid = projected_ref(&success.owner, success.exported_roots[3]);
        let pid_magic = projected_ref(&success.owner, success.exported_roots[4]);
        let pid_fallback = projected_ref(&success.owner, success.exported_roots[5]);
        let magic_fallback = projected_ref(&success.owner, success.exported_roots[6]);
        let both_fallback = projected_ref(&success.owner, success.exported_roots[7]);
        assert_eq!(short.local_parts(&domain.vm), Some(&[11][..]));
        assert_eq!(wide.local_parts(&domain.vm), Some(&[11, 0, 0, 0, 0][..]));
        assert_eq!(short, wide);
        assert_eq!(digest(&short), digest(&wide));
        assert_eq!(
            pid.local_parts(&domain.vm),
            Some(&[1, 1 << 16, 3, 0x43, 0][..])
        );
        assert_eq!(
            pid_magic.local_parts(&domain.vm),
            Some(&[1, (1 << 16) | (1 << 17), 3, 0x43, 0][..])
        );
        assert_eq!(
            pid_fallback.local_parts(&domain.vm),
            Some(&[7, 1 << 16, 3][..])
        );
        assert_eq!(
            magic_fallback.local_parts(&domain.vm),
            Some(&[7, 1 << 17, 3][..])
        );
        assert_eq!(
            both_fallback.local_parts(&domain.vm),
            Some(&[7, (1 << 16) | (1 << 17), 3][..])
        );

        let source = LiveB5Source::open(&success.owner).unwrap();
        let growth = B5Growth {
            young_capacity: source.descriptor.young_capacity + 4,
            old_capacity: source.descriptor.old_capacity + 2,
            cold_capacity: source.descriptor.cold_capacity + 2,
        };
        let grown = match success.owner.grow_stopped(success.exported_roots, growth) {
            Ok(grown) => grown,
            Err(_) => panic!("the copied references must remain relocatable"),
        };
        let collected = match grown.owner.collect_stopped(grown.roots) {
            Ok(collected) => collected,
            Err(_) => panic!("the copied references must remain collectible"),
        };
        let short = projected_ref(&collected.owner, collected.roots[1]);
        let wide = projected_ref(&collected.owner, collected.roots[2]);
        let pid = projected_ref(&collected.owner, collected.roots[3]);
        let pid_magic = projected_ref(&collected.owner, collected.roots[4]);
        let pid_fallback = projected_ref(&collected.owner, collected.roots[5]);
        let magic_fallback = projected_ref(&collected.owner, collected.roots[6]);
        let both_fallback = projected_ref(&collected.owner, collected.roots[7]);
        assert_eq!(short.local_parts(&domain.vm), Some(&[11][..]));
        assert_eq!(wide.local_parts(&domain.vm), Some(&[11, 0, 0, 0, 0][..]));
        assert_eq!(short, wide);
        assert_eq!(digest(&short), digest(&wide));
        assert_eq!(
            pid.local_parts(&domain.vm),
            Some(&[1, 1 << 16, 3, 0x43, 0][..])
        );
        assert_eq!(
            pid_magic.local_parts(&domain.vm),
            Some(&[1, (1 << 16) | (1 << 17), 3, 0x43, 0][..])
        );
        assert_eq!(
            pid_fallback.local_parts(&domain.vm),
            Some(&[7, 1 << 16, 3][..])
        );
        assert_eq!(
            magic_fallback.local_parts(&domain.vm),
            Some(&[7, 1 << 17, 3][..])
        );
        assert_eq!(
            both_fallback.local_parts(&domain.vm),
            Some(&[7, (1 << 16) | (1 << 17), 3][..])
        );
        collected.owner.close();
    }

    #[test]
    fn fragment_heap_copy_uses_full_segment_and_offset_loci() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_two_segment_alias_graph(),
            )
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("the two-segment graph must install"),
        };
        assert_eq!(success.exported_roots.len(), 3);
        assert_eq!(success.exported_roots[0], success.exported_roots[1]);
        let source = LiveB5Source::open(&success.owner).unwrap();
        let DecodedExecutionWord::Direct(tuple) = success.exported_roots[0].decode().unwrap()
        else {
            panic!("the first-segment tuple must remain direct");
        };
        let (space, tuple_index, _) = source
            .direct_coordinate(tuple, RelocationWordLocation::Root(0))
            .unwrap();
        let first_alias = source
            .word(space, tuple_index + 1)
            .unwrap()
            .decode_execution()
            .unwrap();
        let second_alias = source
            .word(space, tuple_index + 2)
            .unwrap()
            .decode_execution()
            .unwrap();
        let nested_bigint = source
            .word(space, tuple_index + 3)
            .unwrap()
            .decode_execution()
            .unwrap();
        assert_eq!(first_alias, second_alias);
        assert_eq!(first_alias, success.exported_roots[2]);
        assert_ne!(nested_bigint, success.exported_roots[0]);
        let DecodedExecutionWord::External(reference) = nested_bigint.decode().unwrap() else {
            panic!("the same-offset second-segment bignum must remain cold");
        };
        match success
            .owner
            .project_descriptor(
                success
                    .owner
                    .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::BigInt(value) => {
                assert_eq!(value.sign, ResidentBigIntSign::Positive);
                assert_eq!(value.limbs.as_ref(), &[17, 3]);
            }
            _ => panic!("the nested second-segment value must be a bignum"),
        }
        drop(success.owner);
    }

    #[test]
    fn fragment_heap_copy_plans_deep_chains_without_native_recursion() {
        const DEPTH: usize = 1_024;

        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_deep_cons_chain(DEPTH),
            )
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("the deep cons graph must install"),
        };
        let source = LiveB5Source::open(&success.owner).unwrap();
        let mut current = success.exported_roots[0];
        for expected in 0..DEPTH {
            let DecodedExecutionWord::Direct(reference) = current.decode().unwrap() else {
                panic!("each chain locus before the tail must be a cons");
            };
            let (space, index, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap();
            assert_eq!(kind, DirectKind::Cons);
            assert_eq!(
                source
                    .word(space, index)
                    .unwrap()
                    .decode_execution()
                    .unwrap(),
                ExecutionWord::small(expected as i64).unwrap()
            );
            current = source
                .word(space, index + 1)
                .unwrap()
                .decode_execution()
                .unwrap();
        }
        assert_eq!(current, ExecutionWord::nil());
        success.owner.close();
    }

    #[test]
    fn fragment_heap_copy_uses_roots_beyond_compact_segment_envelope() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_roots_beyond_compact_segment_envelope(),
            )
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("roots outside the compact 5c envelope must install in 5b"),
        };
        assert_eq!(success.exported_roots.len(), 514);
        assert_eq!(success.exported_roots[0], success.exported_roots[1]);
        assert_ne!(success.exported_roots[0], success.exported_roots[513]);
        let source = LiveB5Source::open(&success.owner).unwrap();
        for (root_index, root) in success.exported_roots.iter().copied().enumerate() {
            let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() else {
                panic!("every compact-envelope fixture root must remain direct");
            };
            source
                .direct_coordinate(reference, RelocationWordLocation::Root(root_index))
                .unwrap();
        }
        success.owner.close();
    }

    #[test]
    fn fragment_heap_copy_result_grows_collects_and_closes() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_alias_numeric_graph(),
            )
            .unwrap();
        let success = match owner.install_fragment_copy(&domain.lease, Box::new([]), transit) {
            Ok(success) => success,
            Err(_) => panic!("the closed Fragment graph must install"),
        };
        let source = LiveB5Source::open(&success.owner).unwrap();
        let growth = B5Growth {
            young_capacity: source.descriptor.young_capacity + 4,
            old_capacity: source.descriptor.old_capacity + 2,
            cold_capacity: source.descriptor.cold_capacity + 2,
        };
        let grown = match success.owner.grow_stopped(success.exported_roots, growth) {
            Ok(grown) => grown,
            Err(_) => panic!("the copied graph must remain relocatable"),
        };
        let collected = match grown.owner.collect_stopped(grown.roots) {
            Ok(collected) => collected,
            Err(_) => panic!("the copied graph must remain collectible"),
        };
        let source = LiveB5Source::open(&collected.owner).unwrap();
        for (root_index, root) in collected.roots.iter().copied().enumerate() {
            match root.decode().unwrap() {
                DecodedExecutionWord::Direct(reference) => {
                    source
                        .direct_coordinate(reference, RelocationWordLocation::Root(root_index))
                        .unwrap();
                }
                DecodedExecutionWord::External(reference) => {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(root_index))
                        .unwrap();
                }
                DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::Nil => {}
                DecodedExecutionWord::NonValue => panic!("a copied root cannot be nonvalue"),
            }
        }
        collected.owner.close();
    }

    #[test]
    fn fragment_heap_copy_preserves_inhabited_destination_and_root_cohort() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(3, 5, DirectStartShape::Boxed),
                old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
                resident_descriptors: vec![Some(float(1.25))].into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let source = LiveB5Source::open(&owner).unwrap();
        let before = source.descriptor;
        let young = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let old = owner
            .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
            .unwrap();
        let cold = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
        let (fragment, _) = fragments.sealed_tuple(&[77]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let success = match owner.install_fragment_copy(
            &domain.lease,
            vec![young, old, cold].into_boxed_slice(),
            transit,
        ) {
            Ok(success) => success,
            Err(_) => panic!("inhabited destination copy must install"),
        };
        let after = LiveB5Source::open(&success.owner).unwrap();
        assert_eq!(success.existing_roots.len(), 3);
        assert_ne!(success.existing_roots[0], young);
        assert_ne!(success.existing_roots[1], old);
        assert_eq!(success.existing_roots[2], cold);
        assert!(after.descriptor.young_capacity >= before.young_capacity);
        assert_eq!(after.descriptor.old_capacity, before.old_capacity);
        assert!(after.descriptor.cold_capacity >= before.cold_capacity);
        assert_eq!(after.descriptor.young_len, before.young_len + 2);
        for (root_index, root) in success.existing_roots.iter().copied().enumerate() {
            let location = RelocationWordLocation::Root(root_index);
            match root.decode().unwrap() {
                DecodedExecutionWord::Direct(reference) => {
                    after.direct_coordinate(reference, location).unwrap();
                }
                DecodedExecutionWord::External(reference) => {
                    after.validate_external(reference, location).unwrap();
                }
                _ => panic!("inhabited fixture roots are storage-backed"),
            }
        }
        let ObjectStorageControl::Header(young_header) = after
            .word(DirectSpace::Young, 0)
            .unwrap()
            .decode_control()
            .unwrap()
        else {
            panic!("rewritten young root must retain its tuple header");
        };
        assert_eq!(young_header.kind(), ObjectKind::Tuple);
        assert_eq!(young_header.payload_words(), 2);
        assert_eq!(
            after
                .word(DirectSpace::Young, 1)
                .unwrap()
                .decode_execution()
                .unwrap(),
            nil_word()
        );
        assert_eq!(
            after
                .word(DirectSpace::Young, 2)
                .unwrap()
                .decode_execution()
                .unwrap(),
            nil_word()
        );
        assert_eq!(
            after
                .word(DirectSpace::Old, 0)
                .unwrap()
                .decode_execution()
                .unwrap(),
            nil_word()
        );
        assert_eq!(
            after
                .word(DirectSpace::Old, 1)
                .unwrap()
                .decode_execution()
                .unwrap(),
            nil_word()
        );
        let DecodedExecutionWord::Direct(imported) = success.exported_roots[0].decode().unwrap()
        else {
            panic!("imported tuple must be direct");
        };
        let (_, imported_index, _) = after
            .direct_coordinate(imported, RelocationWordLocation::Root(3))
            .unwrap();
        assert_eq!(imported_index, before.young_len);
        match success
            .owner
            .project_descriptor(
                success
                    .owner
                    .descriptor_reference(NonZeroU32::new(1).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::Float(value) => assert_eq!(value.bits, 1.25_f64.to_bits()),
            _ => panic!("existing cold root must preserve its descriptor"),
        }
        let mut roots = success.existing_roots.to_vec();
        roots.extend(success.exported_roots.iter().copied());
        trace_b5_reachability(&after, &roots).unwrap();
        drop(success.owner);
    }

    #[test]
    fn fragment_heap_copy_catches_unwind_after_drop_bearing_record() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let identity = owner.owner_identity().unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![ExecutionWord::small(12).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let fragment = fragments.sealed_alias_numeric_graph();
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let physical_before = test_lifecycle();
        let failure = match owner.install_fragment_copy_with_fault(
            &domain.lease,
            roots,
            transit,
            FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(2),
        ) {
            Ok(_) => panic!("injected preparation panic must be contained"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::PreparationPanicked
        );
        assert_eq!(failure.owner.owner_identity().unwrap(), identity);
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            failure.existing_roots.as_ref(),
            &[ExecutionWord::small(12).unwrap()]
        );
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        let physical_after = test_lifecycle();
        assert_eq!(
            physical_after.fragment_copy_commits,
            physical_before.fragment_copy_commits
        );
        assert_eq!(
            physical_after.allocations - physical_before.allocations,
            physical_after.deallocations - physical_before.deallocations
        );
        assert_eq!(
            physical_after.initialized_records_dropped
                - physical_before.initialized_records_dropped,
            2
        );
        drop(failure.owner);
    }

    #[test]
    fn draft_rollback_contains_real_descriptor_and_nested_fragment_panics() {
        let domain = Domain::new();
        let manifest_drops = Arc::new(AtomicUsize::new(0));
        let manifest_payload_drops = Arc::new(AtomicUsize::new(0));
        let lease = panicking_native_binary_lease(
            Arc::clone(&manifest_drops),
            Arc::clone(&manifest_payload_drops),
        );
        reset_test_lifecycle();
        let rejection = RegionSetOwner::build_with_fault(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    lease,
                ))]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 1,
            },
            BuildFaultPoint::AfterDescriptorRecord(1),
        )
        .err()
        .expect("the sole-edge descriptor is dropped by draft rollback");
        assert!(matches!(
            rejection,
            B5BuildRejection::Injected(BuildFaultPoint::AfterDescriptorRecord(1))
        ));
        let snapshot = test_lifecycle();
        assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
        assert_eq!(manifest_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(snapshot.initialized_records_dropped, 0);
        assert_eq!(snapshot.draft_descriptor_retirement_incidents, 1);
        assert_eq!(snapshot.draft_header_retirement_incidents, 0);
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);

        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(big_int(ResidentBigIntSign::Positive, &[7, 1]))]
                    .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 3,
            },
        )
        .unwrap();
        let projection = owner_projection_state(&owner);
        let roots =
            vec![ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let transit = owner
            .prepare_fragment_heap_copy_transit(
                &domain.lease,
                fragments.sealed_native_record_graph(),
            )
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let nested_payload_drops = Arc::new(AtomicUsize::new(0));
        arm_draft_record_drop_panic(
            DescriptorRecordKind::ResidentNativeRecord,
            Arc::clone(&nested_payload_drops),
        );
        let before = test_lifecycle();
        let failure = match owner.install_fragment_copy_with_fault(
            &domain.lease,
            roots,
            transit,
            FragmentHeapCopyFaultPoint::PanicAfterImportedRecord(2),
        ) {
            Ok(_) => panic!("the independent preparation panic must be contained"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.rejection,
            FragmentHeapCopyRejection::PreparationPanicked
        );
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(nested_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        let after = test_lifecycle();
        assert_eq!(
            after.draft_descriptor_retirement_incidents,
            before.draft_descriptor_retirement_incidents + 1
        );
        assert_eq!(after.draft_header_retirement_incidents, 0);
        assert_eq!(after.deallocations, before.deallocations + 1);
        assert_eq!(
            after.initialized_records_dropped,
            before.initialized_records_dropped + 3
        );
        DRAFT_RECORD_DROP_PANIC.with(|selected| assert!(selected.borrow().is_none()));
        failure.owner.close();
    }

    #[test]
    fn b5_retirement_contains_panicking_descriptor_and_panic_payload_drop() {
        let domain = Domain::new();
        let manifest_drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let lease = panicking_native_binary_lease(
            Arc::clone(&manifest_drops),
            Arc::clone(&panic_payload_drops),
        );
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(native_resource_binary_descriptor(
                        BinaryLeaseGeneration::Young,
                        lease,
                    )),
                    Some(big_int(ResidentBigIntSign::Positive, &[5, 1])),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let weak_with_old_header = domain.lease.domain_weak_count();
        reset_test_lifecycle();
        let success = owner
            .collect_stopped(Box::new([]))
            .ok()
            .expect("a retirement panic cannot retract the committed collection");
        assert_eq!(
            success.retirement_incident,
            Some(B5RetirementIncident::Descriptor(0))
        );
        assert!(success.roots.is_empty());
        assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 1);
        assert_eq!(snapshot.relocation_commits, 1);
        assert!(success.owner.owner_identity().is_ok());
        assert_eq!(
            domain.lease.domain_weak_count(),
            weak_with_old_header,
            "the old header edge retires while the replacement retains one edge",
        );
        success.owner.close();
        assert_eq!(
            domain.lease.domain_weak_count(),
            weak_with_old_header - 1,
            "terminal retirement releases the replacement header edge",
        );
        assert_eq!(test_lifecycle().deallocations, 2);
        assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);

        let manifest_drops = Arc::new(AtomicUsize::new(0));
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let lease = panicking_native_binary_lease(
            Arc::clone(&manifest_drops),
            Arc::clone(&panic_payload_drops),
        );
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(native_resource_binary_descriptor(
                        BinaryLeaseGeneration::Young,
                        lease,
                    )),
                    Some(big_int(ResidentBigIntSign::Negative, &[7, 2])),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let weak_with_terminal_header = domain.lease.domain_weak_count();
        let before = test_lifecycle();
        owner.close();
        let after = test_lifecycle();
        assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(
            domain.lease.domain_weak_count(),
            weak_with_terminal_header - 1,
            "descriptor panic cannot skip terminal header retirement",
        );
        assert_eq!(after.deallocations, before.deallocations + 1);
        assert_eq!(
            after.initialized_records_dropped,
            before.initialized_records_dropped + 1
        );
        assert_eq!(
            after.close_terminalizations,
            before.close_terminalizations + 1
        );
    }

    fn atom(name: &str) -> AtomIndex {
        AtomIndex::pack(
            Atom::from_utf8(name.as_bytes()).expect("valid test atom"),
            0,
            0,
        )
    }

    fn big_int(sign: ResidentBigIntSign, limbs: &[u64]) -> ResidentDescriptorInput {
        ResidentDescriptorInput::BigInt(
            ResidentBigIntDescriptor::new(sign, limbs.to_vec().into_boxed_slice()).unwrap(),
        )
    }

    fn float(value: f64) -> ResidentDescriptorInput {
        ResidentDescriptorInput::Float(ResidentFloatDescriptor::new(value).unwrap())
    }

    fn reference(domain: &Domain, ids: [u32; 3]) -> ResidentDescriptorInput {
        ResidentDescriptorInput::Ref(ResidentRefDescriptor {
            identity: domain.vm.mint_ref(ids).unwrap(),
        })
    }

    fn magic_reference(domain: &Domain, ids: [u32; 3]) -> ResidentDescriptorInput {
        magic_reference_input(
            domain.vm.mint_ref(ids).unwrap(),
            MagicPayload::new(Arc::new(0x84_u64)),
        )
    }

    fn magic_reference_input(identity: Ref, payload: MagicPayload) -> ResidentDescriptorInput {
        ResidentDescriptorInput::MagicRef(ContainedMagicRefDescriptor::new(identity, payload))
    }

    fn magic_only_input(
        identity: Ref,
        payload: MagicPayload,
        descriptor_capacity: usize,
    ) -> FreshB5Input {
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(magic_reference_input(identity, payload))]
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity,
        }
    }

    fn tracked_magic_payload(
        panic_payload_drops: Option<Arc<AtomicUsize>>,
    ) -> (MagicPayload, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let saves = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let payload = MagicPayload::with_save_hook(
            Arc::new(TestMagicProgram {
                saves: Arc::clone(&saves),
                drops: Arc::clone(&drops),
                panic_payload_drops,
            }),
            track_magic_save,
        );
        (payload, saves, drops)
    }

    fn port(domain: &Domain, id: u64) -> ResidentDescriptorInput {
        ResidentDescriptorInput::Port(ResidentPortDescriptor {
            identity: domain.vm.mint_port(id).unwrap(),
        })
    }

    fn resource(resource: ResourceRef) -> ResidentDescriptorInput {
        ResidentDescriptorInput::Resource(ContainedResourceDescriptor::new(resource))
    }

    fn resource_fixture(
        panic_payload_drops: Option<Arc<AtomicUsize>>,
    ) -> (ResourceRef, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let close_calls = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let payload: Arc<dyn crate::ErasedResource> = Arc::new(TestResourcePayload {
            closed: AtomicBool::new(false),
            close_calls: Arc::clone(&close_calls),
            drops: Arc::clone(&drops),
            panic_payload_drops,
        });
        (
            ResourceRef::from_erased(payload, "dreamvm_term::tests::B5Resource"),
            close_calls,
            drops,
        )
    }

    fn ordinary_resource() -> ResidentDescriptorInput {
        let (resource_ref, _, _) = resource_fixture(None);
        resource(resource_ref)
    }

    fn resource_only_input(resource_ref: ResourceRef, descriptor_capacity: usize) -> FreshB5Input {
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(resource(resource_ref))].into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity,
        }
    }

    fn pid(domain: &Domain, id: u32, serial: u32) -> ResidentDescriptorInput {
        ResidentDescriptorInput::Pid(ResidentPidDescriptor {
            identity: domain.vm.mint_pid(id, serial).unwrap(),
        })
    }

    fn fun(domain: &Domain, children: Box<[ExecutionWord]>) -> ResidentDescriptorInput {
        ResidentDescriptorInput::Fun(ResidentFunDescriptor {
            module: atom("fun_module"),
            function: atom("fun_function"),
            creator: Some(domain.vm.mint_pid(0, 0).unwrap()),
            children: ResidentChildren::new(children),
            new_uniq: Some(core::array::from_fn(|index| index as u8)),
            arity: 2,
            fun_label: 17,
            index: 3,
            old_index: -8,
            old_uniq: 91,
            kind: FunKind::Local,
        })
    }

    fn nil_word() -> ExecutionWord {
        ExecutionWord::nil()
    }

    fn direct_input(len: usize, first: DirectStartShape) -> FreshDirectInput {
        direct_input_with_capacity(len, len, first)
    }

    fn direct_input_with_capacity(
        len: usize,
        capacity: usize,
        first: DirectStartShape,
    ) -> FreshDirectInput {
        assert!(len <= capacity);
        if len == 0 {
            return FreshDirectInput {
                words: Box::new([]),
                starts: Box::new([]),
                capacity,
            };
        }
        let mut words = vec![ObjectStorageWord::execution(nil_word()); len];
        let mut starts = vec![DirectStartShape::Interior; len];
        match first {
            DirectStartShape::Boxed => {
                words[0] = ObjectStorageWord::header(ObjectKind::Tuple, (len - 1) as u64).unwrap();
                starts[0] = DirectStartShape::Boxed;
            }
            DirectStartShape::Cons => {
                assert!(len.is_multiple_of(2));
                for index in (0..len).step_by(2) {
                    starts[index] = DirectStartShape::Cons;
                }
            }
            DirectStartShape::Vacant | DirectStartShape::Interior => {
                panic!("a fresh direct input begins at an object start")
            }
        }
        FreshDirectInput {
            words: words.into_boxed_slice(),
            starts: starts.into_boxed_slice(),
            capacity,
        }
    }

    fn append_direct_object(
        input: &mut FreshDirectInput,
        words: impl IntoIterator<Item = ObjectStorageWord>,
    ) -> usize {
        let mut existing_words = input.words.to_vec();
        let mut existing_starts = input.starts.to_vec();
        let start = existing_words.len();
        for (offset, word) in words.into_iter().enumerate() {
            existing_words.push(word);
            existing_starts.push(if offset == 0 {
                DirectStartShape::Boxed
            } else {
                DirectStartShape::Interior
            });
        }
        input.words = existing_words.into_boxed_slice();
        input.starts = existing_starts.into_boxed_slice();
        input.capacity = input.capacity.max(input.words.len());
        start
    }

    fn inline_binary_words(kind: ObjectKind, bit_len: u64, data: &[u64]) -> Vec<ObjectStorageWord> {
        assert!(matches!(kind, ObjectKind::Binary | ObjectKind::BitBinary));
        assert_eq!(data.len(), bit_len.div_ceil(64) as usize);
        let mut words = Vec::with_capacity(3 + data.len());
        words.push(
            ObjectStorageWord::header(kind, (2 + data.len()) as u64).expect("small binary header"),
        );
        words.push(ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE));
        words.push(ObjectStorageWord::from_raw(bit_len));
        words.extend(data.iter().copied().map(ObjectStorageWord::from_raw));
        words
    }

    fn leased_binary_words(
        kind: ObjectKind,
        bit_start: u64,
        bit_len: u64,
        one_based_lease_slot: u32,
        slot_generation: DescriptorSlotGeneration,
    ) -> Vec<ObjectStorageWord> {
        vec![
            ObjectStorageWord::header(kind, 5).expect("leased binary header"),
            ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED),
            ObjectStorageWord::from_raw(bit_len),
            ObjectStorageWord::from_raw(bit_start),
            ObjectStorageWord::execution(external_word(one_based_lease_slot)),
            ObjectStorageWord::from_raw(slot_generation.get()),
        ]
    }

    fn binary_lease(
        generation: BinaryLeaseGeneration,
        bytes: Arc<[u8]>,
    ) -> ResidentDescriptorInput {
        binary_storage_lease(generation, BinaryStorage::ordinary(bytes))
    }

    fn binary_storage_lease(
        generation: BinaryLeaseGeneration,
        storage: BinaryStorage,
    ) -> ResidentDescriptorInput {
        ResidentDescriptorInput::BinaryLease(
            ResidentBinaryLeaseDescriptor::try_from_storage(generation, storage)
                .ok()
                .expect("the fixture storage is one admitted lease owner"),
        )
    }

    fn writable_binary_storage(capacity: usize, bit_len: u64) -> BinaryStorage {
        let bytes = vec![0xa5; bit_len.div_ceil(8) as usize];
        BinaryStorage::writable(capacity)
            .continue_writable(0, &bytes, bit_len, bit_len)
            .expect("a fresh writable allocation has exact spare capacity")
    }

    fn native_resource_binary_descriptor(
        generation: BinaryLeaseGeneration,
        lease: NativeResourceBinaryLease,
    ) -> ResidentDescriptorInput {
        binary_storage_lease(generation, BinaryStorage::native_resource(lease))
    }

    fn flat_map(pair_count: usize) -> ResidentDescriptorInput {
        let children = vec![nil_word(); pair_count * 2].into_boxed_slice();
        ResidentDescriptorInput::FlatMap(
            ResidentFlatMapDescriptor::new(
                pair_count,
                FlatMapPhysicalOrder::CanonicalAtBuild,
                children,
            )
            .unwrap(),
        )
    }

    fn native_record(field_count: usize) -> ResidentDescriptorInput {
        let field_names = (0..field_count)
            .map(|index| atom(&format!("field_{index}")))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let children = vec![nil_word(); field_count].into_boxed_slice();
        ResidentDescriptorInput::NativeRecord(
            ResidentNativeRecordDescriptor::new(
                atom("module"),
                atom("record"),
                true,
                field_names,
                children,
            )
            .unwrap(),
        )
    }

    fn persistent_small(value: i64) -> PersistentRoot {
        PersistentRoot::inline(PortableImmediate::small(value).unwrap())
    }

    fn persistent_store(domain: &Domain) -> Arc<PersistentMapStore> {
        Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                vec![(persistent_small(1), persistent_small(10))],
            )
            .unwrap(),
        )
    }

    fn fragment_persistent_store(
        domain: &Domain,
        fragments: &HamtFragmentDomain,
    ) -> (Arc<PersistentMapStore>, Weak<()>) {
        let (key, backing_probe) = fragments.tuple_root(&[1, 2, 3]);
        let store = PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(key, persistent_small(10))],
        )
        .unwrap();
        (Arc::new(store), backing_probe)
    }

    fn hamt_descriptor_for_store(
        store: &Arc<PersistentMapStore>,
        slot_index: usize,
    ) -> FreshHamtDescriptorInput {
        FreshHamtDescriptorInput {
            slot_index,
            descriptor: Some(HamtDescriptor::fresh(Arc::clone(store))),
        }
    }

    fn hamt_descriptor_for_store_generation(
        store: &Arc<PersistentMapStore>,
        slot_index: usize,
        generation: BinaryLeaseGeneration,
    ) -> FreshHamtDescriptorInput {
        FreshHamtDescriptorInput {
            slot_index,
            descriptor: Some(HamtDescriptor::with_generation_for_test(
                Arc::clone(store),
                generation,
            )),
        }
    }

    fn hamt_descriptor(domain: &Domain, slot_index: usize) -> FreshHamtDescriptorInput {
        hamt_descriptor_for_store(&persistent_store(domain), slot_index)
    }

    fn hamt_only_input(
        store: &Arc<PersistentMapStore>,
        descriptor_count: usize,
        descriptor_capacity: usize,
    ) -> FreshB5Input {
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: (0..descriptor_count)
                .map(|slot_index| hamt_descriptor_for_store(store, slot_index))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            descriptor_capacity,
        }
    }

    fn inhabited_input() -> FreshB5Input {
        FreshB5Input {
            young: direct_input(2, DirectStartShape::Boxed),
            old: direct_input(2, DirectStartShape::Cons),
            resident_descriptors: vec![Some(flat_map(2)), Some(native_record(2))]
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        }
    }

    fn all_admitted_input(domain: &Domain) -> FreshB5Input {
        let mut young = direct_input_with_capacity(4, 6, DirectStartShape::Boxed);
        append_direct_object(&mut young, inline_binary_words(ObjectKind::Binary, 0, &[]));
        young.capacity = 9;
        FreshB5Input {
            young,
            old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
            resident_descriptors: vec![
                Some(big_int(ResidentBigIntSign::Negative, &[0x1234, 0x5678])),
                Some(float(42.25)),
                Some(reference(domain, [7, 8, 9])),
                Some(magic_reference(domain, [10, 11, 12])),
                Some(fun(domain, vec![nil_word(), nil_word()].into_boxed_slice())),
                Some(port(domain, 13)),
                Some(ordinary_resource()),
                Some(pid(domain, 17, 19)),
                Some(flat_map(2)),
                Some(binary_lease(
                    BinaryLeaseGeneration::Young,
                    Arc::from(vec![0x5a; 1024]),
                )),
                Some(ResidentDescriptorInput::MatchContext(
                    ResidentMatchContextDescriptor::new(nil_word(), 0, 0).unwrap(),
                )),
                Some(native_record(2)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hamt_descriptor(domain, 9)].into_boxed_slice(),
            descriptor_capacity: 13,
        }
    }

    const RELOCATION_GROWTH: B5Growth = B5Growth {
        young_capacity: 9,
        old_capacity: 7,
        cold_capacity: 5,
    };

    const ALL_ADMITTED_GROWTH: B5Growth = B5Growth {
        young_capacity: 13,
        old_capacity: 8,
        cold_capacity: 14,
    };

    fn external_word(one_based_slot: u32) -> ExecutionWord {
        ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0).unwrap()
    }

    fn relocation_fixture(domain: &Domain) -> (RegionSetOwner, Box<[ExecutionWord]>) {
        let input = FreshB5Input {
            young: direct_input_with_capacity(4, 6, DirectStartShape::Boxed),
            old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
            resident_descriptors: vec![Some(flat_map(2)), Some(native_record(2))]
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 3,
        };
        let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        let young = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let old = owner
            .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
            .unwrap();
        let flat_map = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
        let native_record = ExecutionWord::external(ExternalKind::Boxed, 2, 0).unwrap();

        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 1, old)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 2, flat_map)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 3, old)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(
                DirectSpace::Old,
                0,
                ExecutionWord::small(17).unwrap(),
            )
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 0, young)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 1, old)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 2, old)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 3, native_record)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, old)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 1, flat_map)
            .unwrap();

        let roots = vec![
            young,
            old,
            old,
            flat_map,
            native_record,
            ExecutionWord::small(-91).unwrap(),
        ]
        .into_boxed_slice();
        (owner, roots)
    }

    struct CollectionFixture {
        owner: RegionSetOwner,
        roots: Box<[ExecutionWord]>,
        unreachable_store: Arc<PersistentMapStore>,
    }

    fn collection_fixture(domain: &Domain) -> CollectionFixture {
        let unreachable_store = persistent_store(domain);
        let input = FreshB5Input {
            young: direct_input_with_capacity(6, 8, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(big_int(ResidentBigIntSign::Positive, &[u64::MAX])),
                Some(flat_map(2)),
                Some(native_record(2)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: vec![hamt_descriptor_for_store(&unreachable_store, 2)]
                .into_boxed_slice(),
            descriptor_capacity: 6,
        };
        let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        let first = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
            .unwrap();
        let last = owner
            .direct_execution_word_for_test(DirectSpace::Young, 4, DirectKind::Cons)
            .unwrap();
        let flat_map = external_word(2);
        let native_record = external_word(4);

        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 0, last)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 1, flat_map)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(
                DirectSpace::Young,
                2,
                ExecutionWord::small(200).unwrap(),
            )
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(
                DirectSpace::Young,
                3,
                ExecutionWord::small(201).unwrap(),
            )
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 4, first)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 5, native_record)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, first)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 1, last)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 2, native_record)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 3, flat_map)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 0, flat_map)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 1, last)
            .unwrap();

        CollectionFixture {
            owner,
            roots: vec![
                last,
                native_record,
                last,
                ExecutionWord::small(-17).unwrap(),
            ]
            .into_boxed_slice(),
            unreachable_store,
        }
    }

    fn all_admitted_relocation_fixture(domain: &Domain) -> (RegionSetOwner, Box<[ExecutionWord]>) {
        let mut owner = RegionSetOwner::build(&domain.lease, all_admitted_input(domain)).unwrap();
        let young = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let old = owner
            .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
            .unwrap();
        let big_int = external_word(1);
        let float = external_word(2);
        let reference = external_word(3);
        let magic_reference = external_word(4);
        let fun = external_word(5);
        let port = external_word(6);
        let resource = external_word(7);
        let pid = external_word(8);
        let flat_map = external_word(9);
        let binary = owner
            .direct_execution_word_for_test(DirectSpace::Young, 4, DirectKind::Boxed)
            .unwrap();
        let match_context = external_word(12);
        let native_record = external_word(13);

        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 1, old)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 2, flat_map)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 3, young)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Old, 0, young)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Old, 1, native_record)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(5).unwrap(), 0, young)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(5).unwrap(), 1, old)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(9).unwrap(), 0, old)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(9).unwrap(), 1, big_int)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(9).unwrap(), 2, native_record)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(9).unwrap(), 3, flat_map)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(12).unwrap(), 0, binary)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(13).unwrap(), 0, young)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(13).unwrap(), 1, flat_map)
            .unwrap();

        let roots = vec![
            young,
            young,
            old,
            big_int,
            float,
            reference,
            magic_reference,
            fun,
            port,
            resource,
            pid,
            flat_map,
            binary,
            match_context,
            native_record,
            big_int,
        ]
        .into_boxed_slice();
        (owner, roots)
    }

    struct BinaryGraphFixture {
        owner: RegionSetOwner,
        roots: Box<[ExecutionWord]>,
        payload: Arc<[u8]>,
        young_binary_index: usize,
        young_bit_binary_index: usize,
        young_inline_index: usize,
        old_binary_index: usize,
    }

    fn binary_graph_fixture(domain: &Domain) -> BinaryGraphFixture {
        let payload: Arc<[u8]> = Arc::from(vec![0x5a; 1024]);
        let mut young = direct_input_with_capacity(5, 5, DirectStartShape::Boxed);
        let young_binary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                1024,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let young_bit_binary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::BitBinary,
                3,
                701,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let young_inline_index = append_direct_object(
            &mut young,
            inline_binary_words(ObjectKind::BitBinary, 9, &[0xff80_0000_0000_0000]),
        );
        young.capacity += 2;

        let mut old = FreshDirectInput::empty();
        let old_binary_index = append_direct_object(
            &mut old,
            leased_binary_words(
                ObjectKind::Binary,
                8,
                2048,
                2,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        old.capacity += 2;

        let input = FreshB5Input {
            young,
            old,
            resident_descriptors: vec![
                Some(binary_lease(
                    BinaryLeaseGeneration::Young,
                    Arc::clone(&payload),
                )),
                Some(binary_lease(
                    BinaryLeaseGeneration::Old,
                    Arc::clone(&payload),
                )),
                Some(ResidentDescriptorInput::MatchContext(
                    ResidentMatchContextDescriptor::new(nil_word(), 17, 701).unwrap(),
                )),
                Some(flat_map(2)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 6,
        };
        let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        let tuple = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let young_binary = owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                young_binary_index,
                DirectKind::Boxed,
            )
            .unwrap();
        let young_bit_binary = owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                young_bit_binary_index,
                DirectKind::Boxed,
            )
            .unwrap();
        let young_inline = owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                young_inline_index,
                DirectKind::Boxed,
            )
            .unwrap();
        let old_binary = owner
            .direct_execution_word_for_test(DirectSpace::Old, old_binary_index, DirectKind::Boxed)
            .unwrap();
        let match_context = external_word(3);
        let flat_map = external_word(4);

        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 1, young_binary)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 2, young_bit_binary)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 3, match_context)
            .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 4, flat_map)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(3).unwrap(), 0, young_bit_binary)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 0, tuple)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 1, young_binary)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 2, old_binary)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(4).unwrap(), 3, flat_map)
            .unwrap();

        BinaryGraphFixture {
            owner,
            roots: vec![tuple, tuple, match_context, old_binary, young_inline].into_boxed_slice(),
            payload,
            young_binary_index,
            young_bit_binary_index,
            young_inline_index,
            old_binary_index,
        }
    }

    struct NativeBinaryGraphFixture {
        owner: RegionSetOwner,
        roots: Box<[ExecutionWord]>,
        lease: NativeResourceBinaryLease,
        allocation_drops: Arc<AtomicUsize>,
    }

    fn native_binary_graph_fixture(domain: &Domain) -> NativeBinaryGraphFixture {
        let allocation_drops = Arc::new(AtomicUsize::new(0));
        let lease = native_binary_lease(vec![0x6b; 1_024], Arc::clone(&allocation_drops));
        let mut young = FreshDirectInput::empty();
        let binary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                4_096,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let bit_binary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::BitBinary,
                3,
                701,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        young.capacity += 3;
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(native_resource_binary_descriptor(
                        BinaryLeaseGeneration::Young,
                        lease.clone(),
                    )),
                    Some(ResidentDescriptorInput::MatchContext(
                        ResidentMatchContextDescriptor::new(nil_word(), 17, 701).unwrap(),
                    )),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 3,
            },
        )
        .unwrap();
        let binary = owner
            .direct_execution_word_for_test(DirectSpace::Young, binary_index, DirectKind::Boxed)
            .unwrap();
        let bit_binary = owner
            .direct_execution_word_for_test(DirectSpace::Young, bit_binary_index, DirectKind::Boxed)
            .unwrap();
        let match_context = external_word(2);
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, bit_binary)
            .unwrap();

        NativeBinaryGraphFixture {
            owner,
            roots: vec![binary, binary, bit_binary, match_context].into_boxed_slice(),
            lease,
            allocation_drops,
        }
    }

    #[allow(
        clippy::large_enum_variant,
        reason = "the test snapshot keeps every exact descriptor observation inline"
    )]
    #[derive(Debug, PartialEq, Eq)]
    enum DescriptorProjectionState {
        BigInt {
            reference: DescriptorReference,
            sign: ResidentBigIntSign,
            limbs: Box<[u64]>,
        },
        Float {
            reference: DescriptorReference,
            bits: u64,
        },
        Ref {
            reference: DescriptorReference,
            identity: Ref,
        },
        MagicRef {
            reference: DescriptorReference,
            identity: Ref,
            payload_address: usize,
        },
        Fun {
            reference: DescriptorReference,
            module: AtomIndex,
            function: AtomIndex,
            creator: Option<Pid>,
            environment: Box<[ExecutionWord]>,
            new_uniq: Option<[u8; 16]>,
            arity: u32,
            fun_label: u32,
            index: u32,
            old_index: i32,
            old_uniq: u32,
            kind: FunKind,
        },
        Port {
            reference: DescriptorReference,
            identity: Port,
        },
        Resource {
            reference: DescriptorReference,
            identity: usize,
            closed: bool,
        },
        Pid {
            reference: DescriptorReference,
            identity: Pid,
        },
        FlatMap {
            reference: DescriptorReference,
            pair_count: usize,
            order: FlatMapPhysicalOrder,
            children: Box<[ExecutionWord]>,
        },
        HamtMap {
            reference: DescriptorReference,
            store_address: usize,
            observation: HamtDescriptorObservation,
        },
        BinaryLease {
            reference: DescriptorReference,
            payload_address: usize,
            root_identity: usize,
            retained_bytes: usize,
            generation: BinaryLeaseGeneration,
        },
        MatchContext {
            reference: DescriptorReference,
            source: ExecutionWord,
            bit_position: u64,
            bit_end: u64,
        },
        NativeRecord {
            reference: DescriptorReference,
            module: AtomIndex,
            name: AtomIndex,
            field_names: Box<[AtomIndex]>,
            children: Box<[ExecutionWord]>,
            is_exported: bool,
        },
    }

    #[derive(Debug, PartialEq, Eq)]
    struct OwnerProjectionState {
        base_address: usize,
        requested_bytes: usize,
        identity: (RegionOwnerGeneration, TermScopeEpoch),
        descriptor: CanonicalDescriptor,
        direct_words: Box<[(DirectSpace, usize, DirectStartShape, ObjectStorageWord)]>,
        descriptors: Box<[DescriptorProjectionState]>,
    }

    fn owner_projection_state(owner: &RegionSetOwner) -> OwnerProjectionState {
        let source = LiveB5Source::open(owner).unwrap();
        let mut direct_words = Vec::new();
        for (space, capacity) in [
            (DirectSpace::Young, source.descriptor.young_capacity),
            (DirectSpace::Old, source.descriptor.old_capacity),
        ] {
            direct_words.reserve(capacity);
            for index in 0..capacity {
                direct_words.push((
                    space,
                    index,
                    source.start(space, index).unwrap(),
                    source.word(space, index).unwrap(),
                ));
            }
        }
        let mut descriptors = Vec::new();
        for index in 0..source.descriptor.cold_len {
            let one_based_slot = NonZeroU32::new((index + 1) as u32).unwrap();
            let reference = owner.descriptor_reference(one_based_slot).unwrap();
            if reference.kind == DescriptorRecordKind::HamtMap {
                let descriptor = owner.project_hamt_descriptor(reference).unwrap();
                descriptors.push(DescriptorProjectionState::HamtMap {
                    reference,
                    store_address: Arc::as_ptr(&descriptor.store).addr(),
                    observation: descriptor.observe().unwrap(),
                });
                continue;
            }
            if reference.kind == DescriptorRecordKind::ResidentFun {
                let descriptor = owner.project_fun_descriptor(reference).unwrap();
                descriptors.push(DescriptorProjectionState::Fun {
                    reference,
                    module: descriptor.module.clone(),
                    function: descriptor.function.clone(),
                    creator: descriptor.creator.cloned(),
                    environment: descriptor.environment.to_vec().into_boxed_slice(),
                    new_uniq: descriptor.new_uniq.copied(),
                    arity: descriptor.arity,
                    fun_label: descriptor.fun_label,
                    index: descriptor.index,
                    old_index: descriptor.old_index,
                    old_uniq: descriptor.old_uniq,
                    kind: descriptor.kind,
                });
                continue;
            }
            descriptors.push(match owner.project_descriptor(reference).unwrap() {
                ResidentDescriptorView::BigInt(descriptor) => DescriptorProjectionState::BigInt {
                    reference,
                    sign: descriptor.sign,
                    limbs: descriptor.limbs.clone(),
                },
                ResidentDescriptorView::Float(descriptor) => DescriptorProjectionState::Float {
                    reference,
                    bits: descriptor.bits,
                },
                ResidentDescriptorView::Ref(descriptor) => DescriptorProjectionState::Ref {
                    reference,
                    identity: descriptor.identity.clone(),
                },
                ResidentDescriptorView::MagicRef(descriptor) => {
                    DescriptorProjectionState::MagicRef {
                        reference,
                        identity: descriptor.identity.clone(),
                        payload_address: descriptor
                            .payload
                            .downcast_ref::<u64>()
                            .map(|payload| std::ptr::from_ref(payload).addr())
                            .unwrap_or(0),
                    }
                }
                ResidentDescriptorView::Port(descriptor) => DescriptorProjectionState::Port {
                    reference,
                    identity: descriptor.identity.clone(),
                },
                ResidentDescriptorView::Resource(descriptor) => {
                    DescriptorProjectionState::Resource {
                        reference,
                        identity: descriptor.resource.as_ptr().addr(),
                        closed: descriptor.resource.is_closed(),
                    }
                }
                ResidentDescriptorView::Pid(descriptor) => DescriptorProjectionState::Pid {
                    reference,
                    identity: descriptor.identity.clone(),
                },
                ResidentDescriptorView::FlatMap(descriptor) => DescriptorProjectionState::FlatMap {
                    reference,
                    pair_count: descriptor.pair_count,
                    order: descriptor.order,
                    children: descriptor.children.slots.clone(),
                },
                ResidentDescriptorView::BinaryLease(descriptor) => {
                    DescriptorProjectionState::BinaryLease {
                        reference,
                        payload_address: descriptor.owner.accessible_bytes().as_ptr().addr(),
                        root_identity: descriptor.owner.root_identity(),
                        retained_bytes: descriptor.owner.retained_byte_charge(),
                        generation: descriptor.generation,
                    }
                }
                ResidentDescriptorView::MatchContext(descriptor) => {
                    DescriptorProjectionState::MatchContext {
                        reference,
                        source: descriptor.source,
                        bit_position: descriptor.bit_position,
                        bit_end: descriptor.bit_end,
                    }
                }
                ResidentDescriptorView::NativeRecord(descriptor) => {
                    DescriptorProjectionState::NativeRecord {
                        reference,
                        module: descriptor.module.clone(),
                        name: descriptor.name.clone(),
                        field_names: descriptor.field_names.clone(),
                        children: descriptor.children.slots.clone(),
                        is_exported: descriptor.is_exported,
                    }
                }
            });
        }
        OwnerProjectionState {
            base_address: source.base.as_ptr().addr(),
            requested_bytes: source.allocation.size(),
            identity: owner.owner_identity().unwrap(),
            descriptor: source.descriptor,
            direct_words: direct_words.into_boxed_slice(),
            descriptors: descriptors.into_boxed_slice(),
        }
    }

    fn execution_at(owner: &RegionSetOwner, space: DirectSpace, index: usize) -> ExecutionWord {
        LiveB5Source::open(owner)
            .unwrap()
            .word(space, index)
            .unwrap()
            .decode_execution()
            .unwrap()
    }

    fn assert_relocated_root_rejection(
        domain: &Domain,
        root: impl FnOnce(&RegionSetOwner) -> ExecutionWord,
        expected: impl FnOnce(&B5RelocationRejection) -> bool,
    ) {
        let (owner, _) = relocation_fixture(domain);
        let root = root(&owner);
        let roots = vec![root].into_boxed_slice();
        let before = owner_projection_state(&owner);
        let failure = owner
            .grow_stopped(roots, RELOCATION_GROWTH)
            .err()
            .expect("invalid root cannot publish a replacement");
        assert!(expected(&failure.rejection));
        assert_eq!(failure.roots.as_ref(), [root]);
        assert_eq!(owner_projection_state(&failure.owner), before);
        failure.owner.close();
    }

    #[cfg(miri)]
    #[test]
    fn b5_miri_fragment_copy_alias_numeric_identity_record_rollback_and_retirement() {
        fragment_heap_copy_preserves_aliases_and_numeric_payloads();
        fragment_heap_copy_preserves_vm_local_identity_semantics_and_aliases();
        fragment_heap_copy_external_identities_alias_relocate_collect_and_release_one_incarnation();
        fragment_heap_copy_preserves_exact_reference_shells_through_relocation();
        fragment_heap_copy_identity_faults_are_import_relative_on_inhabited_owner();
        fragment_heap_copy_preserves_native_record_metadata_values_and_aliases();
        fragment_heap_copy_native_record_faults_preserve_inhabited_owner();
        fragment_heap_copy_fun_preserves_metadata_aliases_growth_collection_and_retirement();
        fragment_heap_copy_fun_allocation_and_child_faults_are_failure_atomic();
        fragment_heap_copy_normalizes_large_structural_maps_to_one_canonical_descriptor();
        fragment_heap_copy_rejects_duplicate_structural_map_keys_before_publication();
        fragment_heap_copy_structural_map_faults_are_failure_atomic();
        native_record_copy_binding_rejection_and_receiver_loss_retire_source();
        fragment_heap_copy_uses_full_segment_and_offset_loci();
        fragment_heap_copy_rejection_preserves_destination_and_retires_source();
        fragment_heap_copy_faults_preserve_destination_and_retire_source();
        fragment_heap_copy_success_and_cancellation_retire_exactly_once();
    }

    #[cfg(miri)]
    #[test]
    fn b5_miri_fragment_binary_copy_alias_fault_relocation_and_retirement() {
        fragment_heap_copy_installs_inline_binary_families_without_a_cold_owner();
        fragment_heap_copy_installs_one_fresh_lease_for_aliased_binary_locus();
        fragment_heap_copy_leased_bitbinary_and_distinct_loci_keep_exact_slots();
        fragment_heap_copy_binary_allocation_fault_is_pre_candidate_and_atomic();
        fragment_heap_copy_binary_import_has_exact_inhabited_layout_delta();
        fragment_heap_copy_binary_faults_preserve_inhabited_owner_and_source_root();
        fragment_heap_copy_native_source_retires_before_final_b5_owner();
        fragment_heap_copy_writable_and_repacked_charges_survive_grow_and_collect();
    }

    #[cfg(miri)]
    #[test]
    fn b5_miri_fragment_resource_copy_alias_fault_relocation_and_retirement() {
        fragment_heap_copy_resource_aliases_share_one_fresh_cold_slot();
        fragment_heap_copy_distinct_resource_loci_keep_distinct_slots_and_state();
        fragment_heap_copy_mixed_binary_resource_order_is_manifest_independent();
        fragment_heap_copy_resource_import_has_exact_inhabited_layout_delta();
        fragment_heap_copy_resource_faults_preserve_inhabited_owner_and_source();
        fragment_heap_copy_existing_relocation_faults_keep_resource_source_live();
        fragment_heap_copy_two_resource_record_slot_faults_retire_both_clones();
        fragment_heap_copy_closed_resource_survives_grow_and_collect();
        fragment_heap_copy_resource_receiver_loss_preserves_external_alias();
    }

    #[cfg(miri)]
    #[test]
    fn b5_miri_fragment_magic_copy_alias_fault_relocation_and_retirement() {
        fragment_heap_copy_magic_aliases_and_distinct_loci_have_exact_cold_geometry();
        fragment_heap_copy_resource_magic_order_preserves_exact_descriptor_density();
        fragment_heap_copy_magic_faults_preserve_inhabited_owner_roots_and_shell();
        fragment_heap_copy_magic_existing_relocation_and_two_slot_faults_are_atomic();
        fragment_heap_copy_magic_moves_across_receiver_growth_and_collection_without_save();
    }

    #[test]
    fn fragment_heap_copy_exact_box_overcapacity_is_failure_atomic() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let projection = owner_projection_state(&owner);
        let roots = vec![ExecutionWord::small(88).unwrap()].into_boxed_slice();
        let roots_ptr = roots.as_ptr();
        let (fragment, probe) = fragments.sealed_tuple(&[88]);
        let transit = owner
            .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
            .unwrap();
        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        arm_exact_box_overcapacity_fault();
        let failure = owner
            .install_fragment_copy(&domain.lease, roots, transit)
            .err()
            .expect("simulated overcapacity must reject before publication");
        assert_eq!(failure.rejection, FragmentHeapCopyRejection::Allocation);
        assert_eq!(failure.retirement_incident, None);
        assert_eq!(owner_projection_state(&failure.owner), projection);
        assert_eq!(failure.existing_roots.as_ptr(), roots_ptr);
        assert_eq!(
            failure.existing_roots.as_ref(),
            &[ExecutionWord::small(88).unwrap()]
        );
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
        assert!(probe.upgrade().is_none());
        failure.owner.close();
    }

    #[test]
    fn b5_layout_is_exact_and_variable_records_avoid_max_width_slots() {
        #[repr(C)]
        struct FixedMaximumWidthSlotCost {
            generation: u64,
            kind: u64,
            maximum_payload: [u64; 17],
        }

        assert_eq!(size_of::<B5Header>(), 32);
        assert_eq!(align_of::<B5Header>(), 8);
        assert_eq!(size_of::<CanonicalDescriptor>(), 48);
        assert_eq!(size_of::<ColdDescriptorSlot>(), 16);
        assert_eq!(size_of::<ResidentFlatMapDescriptor>(), 32);
        assert_eq!(size_of::<ResidentFunDescriptor>(), 136);
        assert_eq!(size_of::<BinaryStorage>(), 16);
        assert_eq!(size_of::<BinaryOwnerLease>(), 24);
        assert_eq!(size_of::<ResidentBinaryLeaseDescriptor>(), 32);
        assert_eq!(size_of::<ResidentBinaryLeaseDescriptor>() - 24, 8);
        assert_eq!(size_of::<ResidentMatchContextDescriptor>(), 24);
        assert_eq!(size_of::<ResidentNativeRecordDescriptor>(), 88);
        assert_eq!(size_of::<FixedMaximumWidthSlotCost>(), 152);
        assert_eq!(
            size_of::<ColdDescriptorSlot>() + size_of::<ResidentFlatMapDescriptor>(),
            48
        );
        assert_eq!(
            size_of::<ColdDescriptorSlot>() + size_of::<ResidentFunDescriptor>(),
            size_of::<FixedMaximumWidthSlotCost>()
        );
        assert!(
            size_of::<ColdDescriptorSlot>() + size_of::<ResidentNativeRecordDescriptor>()
                < size_of::<FixedMaximumWidthSlotCost>()
        );
        assert_eq!(size_of::<RegionSetOwner>(), 8);
        assert_eq!(size_of::<Option<B5Handle>>(), 8);

        let empty = B5LayoutPlan::prepare(&FreshB5Input::empty()).unwrap();
        assert_eq!(empty.allocation.size(), 32);
        assert_eq!(empty.allocation.align(), 8);
        assert!(empty.descriptor_offset.is_none());

        let domain = Domain::new();
        let fun_plan = B5LayoutPlan::prepare(&FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(fun(&domain, Box::new([])))].into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        })
        .unwrap();
        assert_eq!(fun_plan.records.len(), 1);
        assert_eq!(fun_plan.records[0].kind, DescriptorRecordKind::ResidentFun);
        assert_eq!(fun_plan.allocation.size(), 232);
        assert_eq!(
            fun_plan.allocation.size() - empty.allocation.size(),
            size_of::<CanonicalDescriptor>()
                + size_of::<ColdDescriptorSlot>()
                + size_of::<ResidentFunDescriptor>()
        );

        let input = inhabited_input();
        let plan = B5LayoutPlan::prepare(&input).unwrap();
        assert_eq!(plan.records.len(), 2);
        assert_eq!(plan.records[0].kind, DescriptorRecordKind::ResidentFlatMap);
        assert_eq!(
            plan.records[1].kind,
            DescriptorRecordKind::ResidentNativeRecord
        );
        assert_eq!(plan.records[0].offset % 8, 0);
        assert_eq!(plan.records[1].offset % 8, 0);
        assert!(plan.records[0].offset < plan.records[1].offset);
        assert!(
            plan.records[1].offset + size_of::<ResidentNativeRecordDescriptor>()
                <= plan.allocation.size()
        );

        let binary_input = |count| FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: (0..count)
                .map(|_| {
                    Some(binary_lease(
                        BinaryLeaseGeneration::Young,
                        Arc::from(vec![0x5a; 65]),
                    ))
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: count,
        };
        let one_binary = B5LayoutPlan::prepare(&binary_input(1)).unwrap();
        let two_binaries = B5LayoutPlan::prepare(&binary_input(2)).unwrap();
        assert_eq!(one_binary.allocation.size(), 128);
        assert_eq!(two_binaries.allocation.size(), 176);
        assert_eq!(
            two_binaries.allocation.size() - one_binary.allocation.size(),
            size_of::<ColdDescriptorSlot>() + size_of::<ResidentBinaryLeaseDescriptor>()
        );
        assert_eq!(
            leased_binary_words(
                ObjectKind::Binary,
                0,
                520,
                1,
                DescriptorSlotGeneration::INITIAL,
            )
            .len(),
            6,
        );
        assert_eq!(
            leased_binary_words(
                ObjectKind::BitBinary,
                3,
                513,
                1,
                DescriptorSlotGeneration::INITIAL,
            )
            .len(),
            6,
        );
    }

    #[test]
    fn resident_fun_rejects_wide_local_state_and_noncanonical_creator() {
        let domain = Domain::new();
        let foreign = Domain::new();
        let descriptor = |arity, child_count, creator: Option<Pid>| ResidentFunDescriptor {
            module: atom("resident_fun_boundary_module"),
            function: atom("resident_fun_boundary_function"),
            creator,
            children: ResidentChildren::new(vec![nil_word(); child_count].into_boxed_slice()),
            new_uniq: None,
            arity,
            fun_label: 1,
            index: 1,
            old_index: -1,
            old_uniq: 1,
            kind: FunKind::Local,
        };
        let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        assert!(
            descriptor(255, 255, Some(domain.vm.mint_pid(0, 0).unwrap()))
                .validate_marker(owner.publication_marker().unwrap())
                .is_ok()
        );
        for invalid in [
            descriptor(256, 0, None),
            descriptor(1, 256, None),
            descriptor(1, 0, Some(domain.vm.mint_pid(1, 0).unwrap())),
        ] {
            assert_eq!(
                invalid.validate(),
                Err(DescriptorPayloadRejection::InvalidFun)
            );
        }
        let foreign_creator = descriptor(1, 0, Some(foreign.vm.mint_pid(0, 0).unwrap()));
        assert_eq!(
            foreign_creator.validate_marker(owner.publication_marker().unwrap()),
            Err(DescriptorPayloadRejection::InvalidFun)
        );
        owner.close();
    }

    #[test]
    fn b5_family_admission_and_owner_descriptor_layout_are_exhaustive() {
        assert_eq!(
            MigrationTermFamily::ALL.map(b5_family_admission),
            [
                B5FamilyAdmission::Immediate,
                B5FamilyAdmission::DirectCons,
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentBigInt,),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFloat),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentRef),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentMagicRef,),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFun),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPort),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentResource),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPid),
                B5FamilyAdmission::DirectTuple,
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFlatMap),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFlatMap),
                B5FamilyAdmission::DirectBinaryWindow,
                B5FamilyAdmission::DirectBinaryWindow,
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentMatchContext,),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentNativeRecord,),
            ]
        );
        assert_eq!(
            DescriptorRecordKind::ALL.map(DescriptorRecordKind::code),
            [
                0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x8a, 0x8b, 0x8c, 0x8e, 0x8f,
            ]
        );

        let domain = Domain::new();
        let input = all_admitted_input(&domain);
        let plan = B5LayoutPlan::prepare(&input).unwrap();
        assert_eq!(
            plan.records
                .iter()
                .map(|record| record.kind)
                .collect::<Vec<_>>(),
            DescriptorRecordKind::ALL
        );
        for record in &plan.records {
            assert_eq!(record.offset % record.kind.layout().align(), 0);
            assert!(record.offset + record.kind.layout().size() <= plan.allocation.size());
        }
    }

    #[test]
    fn b5_magic_ref_owner_preserves_every_constructible_shell_and_exact_layout() {
        let domain = Domain::new();
        let token = domain.vm.begin_distribution_incarnation().unwrap();
        let node = NodeName::parse("b5-magic@identity.test").unwrap();
        let mut reservation = NodeIdentityReservation::select(node, 51);
        domain
            .vm
            .activate_distribution(&token, &mut reservation)
            .unwrap();

        let local_shells = vec![
            domain.vm.mint_ref_words(&[1]).unwrap(),
            domain.vm.mint_ref_words(&[2, 3]).unwrap(),
            domain.vm.mint_ref_words(&[4, 5, 6]).unwrap(),
            domain.vm.mint_ref_words(&[7, 8, 9, 10]).unwrap(),
            domain.vm.mint_ref_words(&[11, 12, 13, 14, 15]).unwrap(),
            domain
                .vm
                .mint_magic_ref(crate::magic_ref_counter_words(16))
                .unwrap(),
            domain.vm.mint_pid_ref([17, 1 << 16, 0, 0x43, 0]).unwrap(),
            Ref::from_internal(domain.vm.clone(), &[18, 1 << 16, 19]),
            Ref::from_internal(domain.vm.clone(), &[20, (1 << 16) | (1 << 17), 21]),
            Ref::from_internal(domain.vm.clone(), &[22, (1 << 16) | (1 << 17), 23, 24, 25]),
        ];
        let current_external = Ref::external(local_shells[2].to_erly());
        assert!(!current_external.is_internal());
        assert_eq!(current_external.node_atom(), local_shells[2].node_atom());
        assert_eq!(current_external.creation(), local_shells[2].creation());
        let mut external_shells = Vec::new();
        for (class, marker) in [0, 1 << 16, 1 << 17, (1 << 16) | (1 << 17)]
            .into_iter()
            .enumerate()
        {
            for len in 1..=erly_symbols::REF_MAX_IDS {
                let ids = [31 + class as u32, marker, 32, 0, 33];
                external_shells.push(Ref::external(
                    erly_symbols::Ref::new(
                        Atom::known("external-magic@identity.test"),
                        9,
                        &ids[..len],
                    )
                    .unwrap(),
                ));
            }
        }
        external_shells.push(current_external);

        let empty = B5LayoutPlan::prepare(&FreshB5Input::empty()).unwrap();
        let reserved = B5LayoutPlan::prepare(&FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        })
        .unwrap();
        let one = B5LayoutPlan::prepare(&magic_only_input(
            local_shells[0].clone(),
            MagicPayload::new(Arc::new(1_u64)),
            1,
        ))
        .unwrap();
        let two = B5LayoutPlan::prepare(&FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(magic_reference_input(
                    local_shells[0].clone(),
                    MagicPayload::new(Arc::new(2_u64)),
                )),
                Some(magic_reference_input(
                    local_shells[1].clone(),
                    MagicPayload::new(Arc::new(3_u64)),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        })
        .unwrap();
        let mixed = B5LayoutPlan::prepare(&FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ordinary_resource()),
                Some(magic_reference_input(
                    local_shells[0].clone(),
                    MagicPayload::new(Arc::new(4_u64)),
                )),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        })
        .unwrap();
        assert_eq!(size_of::<Ref>(), 40);
        assert_eq!(size_of::<MagicPayload>(), 24);
        assert_eq!(size_of::<ResidentMagicRefDescriptor>(), 64);
        assert_eq!(size_of::<ContainedMagicRefDescriptor>(), 64);
        assert_eq!(size_of::<ColdDescriptorSlot>(), 16);
        assert_eq!(empty.allocation.size(), 32);
        assert_eq!(reserved.allocation.size(), 96);
        assert_eq!(one.allocation.size(), 160);
        assert_eq!(two.allocation.size(), 240);
        assert_eq!(one.records[0].offset, 96);
        assert_eq!(two.records[0].offset, 112);
        assert_eq!(two.records[1].offset, 176);
        assert_eq!(mixed.allocation.size(), 208);
        assert_eq!(mixed.records[0].offset, 112);
        assert_eq!(mixed.records[1].offset, 144);

        let built_two = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(magic_reference_input(
                        local_shells[0].clone(),
                        MagicPayload::new(Arc::new(5_u64)),
                    )),
                    Some(magic_reference_input(
                        local_shells[1].clone(),
                        MagicPayload::new(Arc::new(6_u64)),
                    )),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        assert_eq!(built_two.requested_bytes().unwrap(), 240);
        built_two.close();

        for identity in local_shells.into_iter().chain(external_shells) {
            let expected = identity.clone();
            let expected_internal = identity.is_internal();
            let (payload, saves, drops) = tracked_magic_payload(None);
            let payload_alias = payload.clone();
            let owner =
                RegionSetOwner::build(&domain.lease, magic_only_input(identity, payload, 1))
                    .unwrap();
            let reference = owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap();
            assert_eq!(reference.kind, DescriptorRecordKind::ResidentMagicRef);
            match owner.project_descriptor(reference).unwrap() {
                ResidentDescriptorView::MagicRef(descriptor) => {
                    assert_eq!(descriptor.identity, expected);
                    assert_eq!(descriptor.identity.is_internal(), expected_internal);
                    assert_eq!(descriptor.identity.ids(), expected.ids());
                    assert!(descriptor.payload.same_shell(&payload_alias));
                }
                _ => panic!("the qualified MagicRef slot must project its exact shell"),
            }
            let stale = DescriptorReference {
                generation: reference.generation.successor().unwrap(),
                ..reference
            };
            assert!(matches!(
                owner.project_descriptor(stale),
                Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
            ));
            let wrong_kind = DescriptorReference {
                kind: DescriptorRecordKind::ResidentRef,
                ..reference
            };
            assert!(matches!(
                owner.project_descriptor(wrong_kind),
                Err(B5ProjectionRejection::RecordKindMismatch { .. })
            ));
            assert_eq!(owner.requested_bytes().unwrap(), 160);
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            owner.close();
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            drop(payload_alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn b5_magic_ref_foreign_internal_preflight_uses_dense_physical_slot() {
        let domain = Domain::new();
        let foreign = Domain::new();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let input = FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(magic_reference_input(
                foreign.vm.mint_ref_words(&[71]).unwrap(),
                payload,
            ))]
            .into_boxed_slice(),
            hamt_descriptors: vec![hamt_descriptor(&domain, 0)].into_boxed_slice(),
            descriptor_capacity: 2,
        };
        reset_test_lifecycle();
        let rejection = RegionSetOwner::build(&domain.lease, input)
            .err()
            .expect("a foreign Internal MagicRef rejects before the B5 clock");
        assert!(matches!(
            rejection,
            B5BuildRejection::ForeignInternalMagicRef { one_based_slot: 2 }
        ));
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(test_lifecycle().allocation_attempts, 0);
        assert_eq!(test_lifecycle().allocations, 0);

        for (hamt_slot, magic_slot) in [(0, 2), (1, 1)] {
            let foreign_store = persistent_store(&foreign);
            let (payload, saves, drops) = tracked_magic_payload(None);
            let input = FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(magic_reference_input(
                    foreign.vm.mint_ref_words(&[72]).unwrap(),
                    payload,
                ))]
                .into_boxed_slice(),
                hamt_descriptors: vec![hamt_descriptor_for_store(&foreign_store, hamt_slot)]
                    .into_boxed_slice(),
                descriptor_capacity: 2,
            };
            reset_test_lifecycle();
            let rejection = RegionSetOwner::build(&domain.lease, input)
                .err()
                .expect("physical descriptor order selects the first foreign identity");
            if hamt_slot == 0 {
                assert!(matches!(
                    rejection,
                    B5BuildRejection::ForeignPersistentMapStore { one_based_slot: 1 }
                ));
            } else {
                assert!(matches!(
                    rejection,
                    B5BuildRejection::ForeignInternalMagicRef { one_based_slot }
                        if one_based_slot == magic_slot
                ));
            }
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(test_lifecycle().allocation_attempts, 0);
        }
    }

    #[test]
    fn b5_magic_ref_prepublication_failures_contain_hostile_payloads() {
        let domain = Domain::new();
        let foreign = Domain::new();
        for (fault, foreign_identity, capacity) in [
            (None, false, 0),
            (None, true, 1),
            (Some(BuildFaultPoint::BeforeAllocation), false, 1),
            (Some(BuildFaultPoint::AfterHeader), false, 1),
            (Some(BuildFaultPoint::AfterDescriptor), false, 1),
            (Some(BuildFaultPoint::AfterDescriptorRecord(1)), false, 1),
            (Some(BuildFaultPoint::AfterDescriptorSlot(1)), false, 1),
            (Some(BuildFaultPoint::BeforePublication), false, 1),
            (
                Some(BuildFaultPoint::CorruptLayoutControlBeforeValidation),
                false,
                1,
            ),
            (
                Some(BuildFaultPoint::CorruptSlotControlBeforeValidation),
                false,
                1,
            ),
        ] {
            let panic_payload_drops = Arc::new(AtomicUsize::new(0));
            let (payload, saves, drops) =
                tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
            let identity = if foreign_identity {
                foreign.vm.mint_ref_words(&[81]).unwrap()
            } else {
                domain.vm.mint_ref_words(&[82]).unwrap()
            };
            reset_test_lifecycle();
            let result = match fault {
                Some(fault) => RegionSetOwner::build_with_fault(
                    &domain.lease,
                    magic_only_input(identity, payload, capacity),
                    fault,
                ),
                None => RegionSetOwner::build(
                    &domain.lease,
                    magic_only_input(identity, payload, capacity),
                ),
            };
            let rejection = result
                .err()
                .expect("the selected MagicRef build boundary rejects");
            match fault {
                Some(BuildFaultPoint::CorruptLayoutControlBeforeValidation) => assert!(matches!(
                    rejection,
                    B5BuildRejection::LayoutControl(LayoutControlRejection::UnknownFormatTag(7))
                )),
                Some(BuildFaultPoint::CorruptSlotControlBeforeValidation) => assert!(matches!(
                    rejection,
                    B5BuildRejection::DescriptorControl(
                        DescriptorControlRejection::UnknownRecordKind(0xff)
                    )
                )),
                Some(fault) => {
                    assert!(
                        matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault)
                    );
                }
                None if foreign_identity => assert!(matches!(
                    rejection,
                    B5BuildRejection::ForeignInternalMagicRef { one_based_slot: 1 }
                )),
                None => assert!(matches!(
                    rejection,
                    B5BuildRejection::ColdLengthExceedsCapacity {
                        len: 1,
                        capacity: 0
                    }
                )),
            }
            let lifecycle = test_lifecycle();
            let allocated = fault.is_some_and(|fault| fault != BuildFaultPoint::BeforeAllocation);
            let published_record = fault.is_some_and(|fault| {
                matches!(
                    fault,
                    BuildFaultPoint::AfterDescriptorRecord(1)
                        | BuildFaultPoint::AfterDescriptorSlot(1)
                        | BuildFaultPoint::BeforePublication
                        | BuildFaultPoint::CorruptLayoutControlBeforeValidation
                        | BuildFaultPoint::CorruptSlotControlBeforeValidation
                )
            });
            assert_eq!(lifecycle.allocations, usize::from(allocated));
            assert_eq!(lifecycle.deallocations, usize::from(allocated));
            assert_eq!(lifecycle.draft_descriptor_retirement_incidents, 0);
            assert_eq!(
                lifecycle.initialized_records_dropped,
                usize::from(published_record)
            );
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        }

        let closing = Domain::new();
        closing.owner.begin_close();
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, saves, drops) = tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
        reset_test_lifecycle();
        let rejection = RegionSetOwner::build(
            &closing.lease,
            magic_only_input(closing.vm.mint_ref_words(&[83]).unwrap(), payload, 1),
        )
        .err()
        .expect("a closing term domain rejects before allocation");
        assert!(matches!(
            rejection,
            B5BuildRejection::TermDomain(TermDomainClockRejection::Closing)
        ));
        assert_eq!(test_lifecycle().allocation_attempts, 0);
        assert_eq!(test_lifecycle().draft_descriptor_retirement_incidents, 0);
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn b5_magic_ref_relocation_faults_preserve_source_shell_without_save() {
        let domain = Domain::new();
        for fault in [
            RelocationFaultPoint::AfterDescriptorPayloadClone(1),
            RelocationFaultPoint::AfterDescriptorRecord(1),
            RelocationFaultPoint::AfterDescriptorSlot(1),
            RelocationFaultPoint::BeforeSwap,
        ] {
            let identity = domain
                .vm
                .mint_magic_ref(crate::magic_ref_counter_words(91))
                .unwrap();
            let expected = identity.clone();
            let (payload, saves, drops) = tracked_magic_payload(None);
            let payload_alias = payload.clone();
            let owner =
                RegionSetOwner::build(&domain.lease, magic_only_input(identity, payload, 1))
                    .unwrap();
            let source = owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap();
            reset_test_lifecycle();
            let failure = owner
                .grow_stopped_with_fault(
                    vec![external_word(1)].into_boxed_slice(),
                    B5Growth {
                        young_capacity: 1,
                        old_capacity: 1,
                        cold_capacity: 2,
                    },
                    fault,
                )
                .err()
                .expect("the selected MagicRef relocation boundary rejects");
            assert!(matches!(
                failure.rejection,
                B5RelocationRejection::Injected(actual) if actual == fault
            ));
            assert_eq!(failure.roots.as_ref(), [external_word(1)]);
            match failure.owner.project_descriptor(source).unwrap() {
                ResidentDescriptorView::MagicRef(descriptor) => {
                    assert_eq!(descriptor.identity, expected);
                    assert!(descriptor.payload.same_shell(&payload_alias));
                }
                _ => panic!("relocation failure preserves the source MagicRef"),
            }
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert_eq!(test_lifecycle().relocation_commits, 0);
            failure.owner.close();
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            drop(payload_alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn b5_miri_magic_ref_grow_and_collect_preserve_exact_shell_without_save() {
        let domain = Domain::new();
        let identity = Ref::external(
            erly_symbols::Ref::new(
                Atom::known("miri-magic@identity.test"),
                7,
                &[93, (1 << 16) | (1 << 17), 0, 0x43, 0],
            )
            .unwrap(),
        );
        let expected = identity.clone();
        let (payload, saves, drops) = tracked_magic_payload(None);
        let payload_alias = payload.clone();
        let owner =
            RegionSetOwner::build(&domain.lease, magic_only_input(identity, payload, 1)).unwrap();
        let source = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let grown = owner
            .grow_stopped(
                vec![external_word(1), external_word(1)].into_boxed_slice(),
                B5Growth {
                    young_capacity: 1,
                    old_capacity: 1,
                    cold_capacity: 2,
                },
            )
            .ok()
            .expect("a MagicRef owner grows without changing its shell");
        assert_eq!(grown.retirement_incident, None);
        match grown.owner.project_descriptor(source).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(descriptor.identity, expected);
                assert!(!descriptor.identity.is_internal());
                assert!(descriptor.payload.same_shell(&payload_alias));
            }
            _ => panic!("growth preserves the exact MagicRef descriptor"),
        }
        assert_eq!(saves.load(Ordering::SeqCst), 0);

        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("aliased MagicRef roots collect to one fresh descriptor");
        assert_eq!(collected.retirement_incident, None);
        assert_eq!(collected.report.reachable_descriptors, 1);
        assert_eq!(
            collected.roots.as_ref(),
            [external_word(1), external_word(1)]
        );
        let fresh = collected
            .owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        assert_eq!(
            fresh.generation,
            DescriptorSlotGeneration::INITIAL,
            "a surviving descriptor at the same dense slot retains its generation"
        );
        match collected.owner.project_descriptor(fresh).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(descriptor.identity, expected);
                assert!(!descriptor.identity.is_internal());
                assert!(descriptor.payload.same_shell(&payload_alias));
            }
            _ => panic!("collection preserves the exact MagicRef descriptor"),
        }
        assert_eq!(fresh, source);
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        collected.owner.close();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(payload_alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn b5_magic_ref_hostile_unreachable_and_terminal_retirement_are_contained() {
        let domain = Domain::new();
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (payload, saves, drops) = tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(magic_reference_input(
                        domain.vm.mint_ref_words(&[95]).unwrap(),
                        payload,
                    )),
                    Some(big_int(ResidentBigIntSign::Positive, &[17])),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 3,
            },
        )
        .unwrap();
        reset_test_lifecycle();
        let success = owner
            .collect_stopped(vec![external_word(2)].into_boxed_slice())
            .ok()
            .expect("a hostile unreachable MagicRef cannot prevent collection");
        assert_eq!(success.retirement_incident, None);
        assert_eq!(success.roots.as_ref(), [external_word(1)]);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(test_lifecycle().deallocations, 1);
        assert_eq!(test_lifecycle().initialized_records_dropped, 2);
        assert!(success.owner.owner_identity().is_ok());
        success.owner.close();

        for terminal in [
            TerminalReason::Close,
            TerminalReason::Drop,
            TerminalReason::Exhaustion,
        ] {
            let panic_payload_drops = Arc::new(AtomicUsize::new(0));
            let (payload, saves, drops) =
                tracked_magic_payload(Some(Arc::clone(&panic_payload_drops)));
            let owner = RegionSetOwner::build(
                &domain.lease,
                magic_only_input(domain.vm.mint_ref_words(&[96]).unwrap(), payload, 1),
            )
            .unwrap();
            reset_test_lifecycle();
            match terminal {
                TerminalReason::Close => owner.close(),
                TerminalReason::Drop => drop(owner),
                TerminalReason::Exhaustion => owner.terminalize_exhausted(),
            }
            let lifecycle = test_lifecycle();
            assert_eq!(lifecycle.deallocations, 1);
            assert_eq!(lifecycle.initialized_records_dropped, 1);
            assert_eq!(
                (
                    lifecycle.close_terminalizations,
                    lifecycle.drop_terminalizations,
                    lifecycle.exhaustion_terminalizations,
                ),
                match terminal {
                    TerminalReason::Close => (1, 0, 0),
                    TerminalReason::Drop => (0, 1, 0),
                    TerminalReason::Exhaustion => (0, 0, 1),
                }
            );
            assert_eq!(saves.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        }

        let (payload, saves, drops) = tracked_magic_payload(None);
        let owner = RegionSetOwner::build(
            &domain.lease,
            magic_only_input(domain.vm.mint_ref_words(&[97]).unwrap(), payload, 1),
        )
        .unwrap();
        std::thread::spawn(move || owner.close()).join().unwrap();
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn b5_resource_owner_has_exact_layout_identity_and_explicit_close_separation() {
        let domain = Domain::new();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let reserved_slot_only = FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 1,
        };
        let reserved_plan = B5LayoutPlan::prepare(&reserved_slot_only).unwrap();
        let resource_input = resource_only_input(resource_ref, 1);
        let resource_plan = B5LayoutPlan::prepare(&resource_input).unwrap();
        let (second_resource, _, second_drops) = resource_fixture(None);
        let two_resources = FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(resource(alias.clone())),
                Some(resource(second_resource)),
            ]
            .into_boxed_slice(),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 2,
        };
        let two_plan = B5LayoutPlan::prepare(&two_resources).unwrap();
        assert_eq!(size_of::<ResidentResourceDescriptor>(), 32);
        assert_eq!(size_of::<ColdDescriptorSlot>(), 16);
        assert_eq!(reserved_plan.allocation.size(), 96);
        assert_eq!(resource_plan.allocation.size(), 128);
        assert_eq!(two_plan.allocation.size(), 176);
        assert_eq!(two_plan.records[0].offset, 112);
        assert_eq!(two_plan.records[1].offset, 144);
        assert_eq!(
            two_plan.allocation.size() - resource_plan.allocation.size(),
            48
        );
        assert_eq!(
            resource_plan.allocation.size() - reserved_plan.allocation.size(),
            size_of::<ResidentResourceDescriptor>()
        );

        let owner = RegionSetOwner::build(&domain.lease, resource_input).unwrap();
        assert_eq!(owner.requested_bytes().unwrap(), 128);
        assert_eq!(alias.strong_count(), 3);
        let reference = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        assert_eq!(reference.kind, DescriptorRecordKind::ResidentResource);
        match owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                assert!(descriptor.resource.ptr_eq(&alias));
                assert!(!descriptor.resource.is_closed());
            }
            _ => panic!("the qualified resource slot must project its exact owner"),
        }
        let stale = DescriptorReference {
            generation: reference.generation.successor().unwrap(),
            ..reference
        };
        assert!(matches!(
            owner.project_descriptor(stale),
            Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
        ));
        let wrong_kind = DescriptorReference {
            kind: DescriptorRecordKind::ResidentPort,
            ..reference
        };
        assert!(matches!(
            owner.project_descriptor(wrong_kind),
            Err(B5ProjectionRejection::RecordKindMismatch { .. })
        ));

        owner.close();
        assert_eq!(alias.strong_count(), 2);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(two_resources);
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(second_drops.load(Ordering::SeqCst), 1);
        alias.close();
        assert_eq!(close_calls.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn b5_resource_preallocation_failures_contain_sole_hostile_owner() {
        let domain = Domain::new();
        for rejection in [
            B5BuildRejection::ColdLengthExceedsCapacity {
                len: 1,
                capacity: 0,
            },
            B5BuildRejection::Injected(BuildFaultPoint::BeforeAllocation),
        ] {
            let panic_payload_drops = Arc::new(AtomicUsize::new(0));
            let (resource_ref, close_calls, drops) =
                resource_fixture(Some(Arc::clone(&panic_payload_drops)));
            reset_test_lifecycle();
            let result = match rejection {
                B5BuildRejection::Injected(BuildFaultPoint::BeforeAllocation) => {
                    RegionSetOwner::build_with_fault(
                        &domain.lease,
                        resource_only_input(resource_ref, 1),
                        BuildFaultPoint::BeforeAllocation,
                    )
                }
                B5BuildRejection::ColdLengthExceedsCapacity { .. } => {
                    RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 0))
                }
                _ => unreachable!("the fixture has two exact preallocation terminals"),
            };
            let observed = result.err().expect("the selected terminal rejects");
            assert_eq!(format!("{observed:?}"), format!("{rejection:?}"));
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            let lifecycle = test_lifecycle();
            assert_eq!(lifecycle.allocations, 0);
            assert_eq!(lifecycle.deallocations, 0);
            assert_eq!(lifecycle.contained_resource_retirement_incidents, 1);
        }

        let closing_domain = Domain::new();
        closing_domain.owner.begin_close();
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (resource_ref, close_calls, drops) =
            resource_fixture(Some(Arc::clone(&panic_payload_drops)));
        reset_test_lifecycle();
        let rejection =
            RegionSetOwner::build(&closing_domain.lease, resource_only_input(resource_ref, 1))
                .err()
                .expect("a closing domain rejects after planning and before allocation");
        assert!(matches!(
            rejection,
            B5BuildRejection::TermDomain(TermDomainClockRejection::Closing)
        ));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        let lifecycle = test_lifecycle();
        assert_eq!(lifecycle.allocation_attempts, 0);
        assert_eq!(lifecycle.allocations, 0);
        assert_eq!(lifecycle.deallocations, 0);
        assert_eq!(lifecycle.contained_resource_retirement_incidents, 1);
    }

    #[test]
    fn b5_resource_build_faults_preserve_exact_alias_and_retire_the_draft() {
        let domain = Domain::new();
        for fault in [
            BuildFaultPoint::AfterDescriptorRecord(1),
            BuildFaultPoint::AfterDescriptorSlot(1),
            BuildFaultPoint::BeforePublication,
            BuildFaultPoint::CorruptLayoutControlBeforeValidation,
            BuildFaultPoint::CorruptSlotControlBeforeValidation,
        ] {
            let (resource_ref, close_calls, drops) = resource_fixture(None);
            let alias = resource_ref.clone();
            reset_test_lifecycle();
            let rejection = RegionSetOwner::build_with_fault(
                &domain.lease,
                resource_only_input(resource_ref, 1),
                fault,
            )
            .err()
            .expect("the postallocation fault cannot publish a resource owner");
            match fault {
                BuildFaultPoint::AfterDescriptorRecord(1)
                | BuildFaultPoint::AfterDescriptorSlot(1)
                | BuildFaultPoint::BeforePublication => {
                    assert!(
                        matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault)
                    );
                }
                BuildFaultPoint::CorruptLayoutControlBeforeValidation => assert!(matches!(
                    rejection,
                    B5BuildRejection::LayoutControl(LayoutControlRejection::UnknownFormatTag(7))
                )),
                BuildFaultPoint::CorruptSlotControlBeforeValidation => assert!(matches!(
                    rejection,
                    B5BuildRejection::DescriptorControl(
                        DescriptorControlRejection::UnknownRecordKind(0xff)
                    )
                )),
                _ => unreachable!("the fixture selects exact postallocation faults"),
            }
            assert_eq!(alias.type_name(), "dreamvm_term::tests::B5Resource");
            assert!(!alias.is_closed());
            assert_eq!(alias.strong_count(), 1);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            let lifecycle = test_lifecycle();
            assert_eq!(lifecycle.allocations, 1);
            assert_eq!(lifecycle.deallocations, 1);
            assert_eq!(lifecycle.initialized_records_dropped, 1);
            assert_eq!(lifecycle.contained_resource_retirement_incidents, 0);
            drop(alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }

        for fault in [
            BuildFaultPoint::AfterDescriptorRecord(1),
            BuildFaultPoint::AfterDescriptorSlot(1),
            BuildFaultPoint::BeforePublication,
        ] {
            let panic_payload_drops = Arc::new(AtomicUsize::new(0));
            let (resource_ref, close_calls, drops) =
                resource_fixture(Some(Arc::clone(&panic_payload_drops)));
            reset_test_lifecycle();
            let rejection = RegionSetOwner::build_with_fault(
                &domain.lease,
                resource_only_input(resource_ref, 1),
                fault,
            )
            .err()
            .expect("a hostile sole resource cannot replace the typed build cause");
            assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            let lifecycle = test_lifecycle();
            assert_eq!(lifecycle.allocations, 1);
            assert_eq!(lifecycle.deallocations, 1);
            assert_eq!(lifecycle.initialized_records_dropped, 0);
            assert_eq!(lifecycle.draft_descriptor_retirement_incidents, 1);
        }
        for fault in [
            BuildFaultPoint::AfterHeader,
            BuildFaultPoint::AfterDescriptor,
        ] {
            let panic_payload_drops = Arc::new(AtomicUsize::new(0));
            let (resource_ref, close_calls, drops) =
                resource_fixture(Some(Arc::clone(&panic_payload_drops)));
            reset_test_lifecycle();
            let rejection = RegionSetOwner::build_with_fault(
                &domain.lease,
                resource_only_input(resource_ref, 1),
                fault,
            )
            .err()
            .expect("a hostile pre-record owner cannot replace the typed build cause");
            assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            let lifecycle = test_lifecycle();
            assert_eq!(lifecycle.allocations, 1);
            assert_eq!(lifecycle.deallocations, 1);
            assert_eq!(lifecycle.initialized_records_dropped, 0);
            assert_eq!(lifecycle.contained_resource_retirement_incidents, 1);
            assert_eq!(lifecycle.draft_descriptor_retirement_incidents, 0);
        }
    }

    #[test]
    fn b5_resource_relocation_faults_preserve_source_identity_and_state() {
        let domain = Domain::new();
        for fault in [
            RelocationFaultPoint::AfterDescriptorPayloadClone(1),
            RelocationFaultPoint::AfterDescriptorRecord(1),
            RelocationFaultPoint::AfterDescriptorSlot(1),
            RelocationFaultPoint::BeforeSwap,
        ] {
            let (resource_ref, close_calls, drops) = resource_fixture(None);
            let alias = resource_ref.clone();
            let owner =
                RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 1)).unwrap();
            let source = owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap();
            let roots = vec![external_word(1)].into_boxed_slice();
            reset_test_lifecycle();
            let failure = owner
                .grow_stopped_with_fault(
                    roots,
                    B5Growth {
                        young_capacity: 1,
                        old_capacity: 1,
                        cold_capacity: 2,
                    },
                    fault,
                )
                .err()
                .expect("the selected resource relocation boundary rejects");
            assert!(matches!(
                failure.rejection,
                B5RelocationRejection::Injected(actual) if actual == fault
            ));
            assert_eq!(failure.roots.as_ref(), [external_word(1)]);
            match failure.owner.project_descriptor(source).unwrap() {
                ResidentDescriptorView::Resource(descriptor) => {
                    assert!(descriptor.resource.ptr_eq(&alias));
                    assert_eq!(descriptor.resource.type_name(), alias.type_name());
                    assert!(!descriptor.resource.is_closed());
                }
                _ => panic!("a relocation failure preserves the source resource"),
            }
            assert_eq!(alias.strong_count(), 2);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert_eq!(test_lifecycle().relocation_commits, 0);
            failure.owner.close();
            assert_eq!(alias.strong_count(), 1);
            drop(alias);
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn b5_miri_resource_grow_collect_and_receiver_loss_preserve_exact_arc() {
        let domain = Domain::new();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let alias = resource_ref.clone();
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(big_int(ResidentBigIntSign::Positive, &[5])),
                    Some(resource(resource_ref)),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let source = owner
            .descriptor_reference(NonZeroU32::new(2).unwrap())
            .unwrap();
        let roots = vec![external_word(2), external_word(2)].into_boxed_slice();
        let grown = owner
            .grow_stopped(
                roots,
                B5Growth {
                    young_capacity: 1,
                    old_capacity: 1,
                    cold_capacity: 3,
                },
            )
            .ok()
            .expect("the leaf resource owner grows without changing identity");
        assert_eq!(grown.retirement_incident, None);
        assert_eq!(grown.roots.as_ref(), [external_word(2), external_word(2)]);
        match grown.owner.project_descriptor(source).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                assert!(descriptor.resource.ptr_eq(&alias));
            }
            _ => panic!("growth preserves the exact resource descriptor"),
        }
        assert_eq!(alias.strong_count(), 2);

        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("the aliased resource root collects into one fresh slot");
        assert_eq!(collected.retirement_incident, None);
        assert_eq!(collected.report.reachable_descriptors, 1);
        assert_eq!(
            collected.roots.as_ref(),
            [external_word(1), external_word(1)]
        );
        let fresh = collected
            .owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        assert_eq!(
            fresh.generation,
            DescriptorSlotGeneration::INITIAL.successor().unwrap()
        );
        match collected.owner.project_descriptor(fresh).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                assert!(descriptor.resource.ptr_eq(&alias));
            }
            _ => panic!("collection preserves the exact resource descriptor"),
        }
        assert!(matches!(
            collected.owner.project_descriptor(source),
            Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
                | Err(B5ProjectionRejection::SlotOutOfBounds)
        ));
        drop(collected.owner);
        assert_eq!(alias.strong_count(), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn b5_resource_closed_state_survives_growth_and_collection_without_reclose() {
        let domain = Domain::new();
        let (resource_ref, close_calls, drops) = resource_fixture(None);
        resource_ref.close();
        assert!(resource_ref.is_closed());
        assert_eq!(close_calls.load(Ordering::SeqCst), 1);
        let alias = resource_ref.clone();
        let owner =
            RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 1)).unwrap();
        let initial = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        match owner.project_descriptor(initial).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                assert!(descriptor.resource.ptr_eq(&alias));
                assert_eq!(descriptor.resource.type_name(), alias.type_name());
                assert!(descriptor.resource.is_closed());
            }
            _ => panic!("the built resource retains closed state"),
        }
        let grown = owner
            .grow_stopped(
                vec![external_word(1)].into_boxed_slice(),
                B5Growth {
                    young_capacity: 1,
                    old_capacity: 1,
                    cold_capacity: 2,
                },
            )
            .ok()
            .expect("a closed opaque resource remains relocatable");
        match grown.owner.project_descriptor(initial).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                assert!(descriptor.resource.ptr_eq(&alias));
                assert_eq!(descriptor.resource.type_name(), alias.type_name());
                assert!(descriptor.resource.is_closed());
            }
            _ => panic!("the grown resource retains closed state"),
        }
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("a closed opaque resource remains collectible");
        let reference = collected
            .owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        match collected.owner.project_descriptor(reference).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                assert!(descriptor.resource.ptr_eq(&alias));
                assert_eq!(descriptor.resource.type_name(), alias.type_name());
                assert!(descriptor.resource.is_closed());
            }
            _ => panic!("closed state remains on the exact ResourceRef allocation"),
        }
        assert_eq!(close_calls.load(Ordering::SeqCst), 1);
        collected.owner.close();
        assert_eq!(close_calls.load(Ordering::SeqCst), 1);
        assert_eq!(alias.strong_count(), 1);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn b5_resource_terminals_and_cross_thread_close_release_once_without_close() {
        let domain = Domain::new();
        for terminal in [
            TerminalReason::Close,
            TerminalReason::Drop,
            TerminalReason::Exhaustion,
        ] {
            let (resource_ref, close_calls, drops) = resource_fixture(None);
            reset_test_lifecycle();
            let owner =
                RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 1)).unwrap();
            match terminal {
                TerminalReason::Close => owner.close(),
                TerminalReason::Drop => drop(owner),
                TerminalReason::Exhaustion => owner.terminalize_exhausted(),
            }
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(close_calls.load(Ordering::SeqCst), 0);
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.deallocations, 1);
            assert_eq!(snapshot.initialized_records_dropped, 1);
            assert_eq!(
                (
                    snapshot.close_terminalizations,
                    snapshot.drop_terminalizations,
                    snapshot.exhaustion_terminalizations,
                ),
                match terminal {
                    TerminalReason::Close => (1, 0, 0),
                    TerminalReason::Drop => (0, 1, 0),
                    TerminalReason::Exhaustion => (0, 0, 1),
                }
            );
        }

        let (resource_ref, close_calls, drops) = resource_fixture(None);
        let owner =
            RegionSetOwner::build(&domain.lease, resource_only_input(resource_ref, 1)).unwrap();
        std::thread::spawn(move || owner.close()).join().unwrap();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn b5_resource_unreachable_retirement_contains_hostile_final_drop() {
        let domain = Domain::new();
        let panic_payload_drops = Arc::new(AtomicUsize::new(0));
        let (resource_ref, close_calls, drops) =
            resource_fixture(Some(Arc::clone(&panic_payload_drops)));
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(resource(resource_ref)),
                    Some(big_int(ResidentBigIntSign::Positive, &[17])),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 3,
            },
        )
        .unwrap();
        reset_test_lifecycle();
        let success = owner
            .collect_stopped(vec![external_word(2)].into_boxed_slice())
            .ok()
            .expect("a hostile unreachable resource cannot prevent collection");
        assert_eq!(
            success.retirement_incident,
            Some(B5RetirementIncident::Descriptor(0))
        );
        assert_eq!(success.roots.as_ref(), [external_word(1)]);
        assert_eq!(success.report.reachable_descriptors, 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(test_lifecycle().deallocations, 1);
        success.owner.close();
        assert_eq!(test_lifecycle().deallocations, 2);
    }

    #[test]
    fn b5_hamt_input_validation_precedes_clocks_allocation_and_publication() {
        let domain = Domain::new();
        let store = persistent_store(&domain);
        let original_clock = domain.lease.lifecycle_snapshot();

        let mut out_of_bounds = hamt_only_input(&store, 1, 1);
        out_of_bounds.hamt_descriptors[0].slot_index = 1;
        reset_test_lifecycle();
        assert!(matches!(
            RegionSetOwner::build(&domain.lease, out_of_bounds)
                .err()
                .unwrap(),
            B5BuildRejection::HamtDescriptorSlotOutOfBounds {
                slot_index: 1,
                descriptor_len: 1,
            }
        ));
        assert_eq!(Arc::strong_count(&store), 1);
        assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
        assert_eq!(test_lifecycle().allocation_attempts, 0);

        let fragments = HamtFragmentDomain::new(&domain.vm);
        let binary = fragments.leased_binary_root(
            BinaryStorage::ordinary(Arc::from(vec![0x3c; 65])),
            ObjectKind::Binary,
            520,
            0,
        );
        let binary_store = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                vec![(binary, persistent_small(1))],
            )
            .unwrap(),
        );
        reset_test_lifecycle();
        arm_persistent_map_fault(PersistentMapFault::BeforeExternalLeaseObservation);
        assert!(matches!(
            RegionSetOwner::build(&domain.lease, hamt_only_input(&binary_store, 1, 1))
                .err()
                .unwrap(),
            B5BuildRejection::PersistentMapStore {
                one_based_slot: 1,
                error: PersistentMapRejection::FaultInjected(
                    PersistentMapFault::BeforeExternalLeaseObservation
                ),
            }
        ));
        assert_eq!(Arc::strong_count(&binary_store), 1);
        assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
        assert_eq!(test_lifecycle().allocation_attempts, 0);

        let mut duplicate = hamt_only_input(&store, 2, 2);
        duplicate.hamt_descriptors[1].slot_index = 0;
        reset_test_lifecycle();
        assert!(matches!(
            RegionSetOwner::build(&domain.lease, duplicate)
                .err()
                .unwrap(),
            B5BuildRejection::HamtDescriptorSlotsNotStrictlyIncreasing {
                previous_slot_index: 0,
                slot_index: 0,
            }
        ));
        assert_eq!(Arc::strong_count(&store), 1);
        assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
        assert_eq!(test_lifecycle().allocation_attempts, 0);

        let mut missing = hamt_only_input(&store, 1, 1);
        missing.hamt_descriptors[0].descriptor = None;
        reset_test_lifecycle();
        assert!(matches!(
            RegionSetOwner::build(&domain.lease, missing).err().unwrap(),
            B5BuildRejection::MissingHamtDescriptor { slot_index: 0 }
        ));
        assert_eq!(Arc::strong_count(&store), 1);
        assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
        assert_eq!(test_lifecycle().allocation_attempts, 0);

        let foreign_domain = Domain::new();
        let foreign_store = persistent_store(&foreign_domain);
        reset_test_lifecycle();
        assert!(matches!(
            RegionSetOwner::build(&domain.lease, hamt_only_input(&foreign_store, 1, 1))
                .err()
                .unwrap(),
            B5BuildRejection::ForeignPersistentMapStore { one_based_slot: 1 }
        ));
        assert_eq!(Arc::strong_count(&foreign_store), 1);
        assert_eq!(domain.lease.lifecycle_snapshot(), original_clock);
        assert_eq!(test_lifecycle().allocation_attempts, 0);
    }

    #[test]
    fn b5_hamt_descriptor_layout_projection_accounting_and_zero_lease_scan_are_exact() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<HamtDescriptor>();
        assert_eq!(size_of::<HamtDescriptor>(), 16);
        assert_eq!(align_of::<HamtDescriptor>(), 8);

        let domain = Domain::new();
        let store = persistent_store(&domain);
        let expected_store_observation = store.observe().unwrap();
        let expected_census_scratch = store.external_lease_census().unwrap().scratch;
        let input = hamt_only_input(&store, 2, 4);
        let plan = B5LayoutPlan::prepare(&input).unwrap();
        assert_eq!(plan.records.len(), 2);
        assert!(
            plan.records
                .iter()
                .all(|record| record.kind == DescriptorRecordKind::HamtMap)
        );
        assert_eq!(plan.records[1].offset - plan.records[0].offset, 16);

        let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        assert_eq!(owner.requested_bytes().unwrap(), plan.allocation.size());
        assert_eq!(Arc::strong_count(&store), 3);
        let first = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let second = owner
            .descriptor_reference(NonZeroU32::new(2).unwrap())
            .unwrap();
        assert_eq!(first.kind, DescriptorRecordKind::HamtMap);
        assert_eq!(second.kind, DescriptorRecordKind::HamtMap);
        assert!(matches!(
            owner.project_descriptor(first),
            Err(
                B5ProjectionRejection::DetachedDescriptorRequiresTypedProjection {
                    kind: DescriptorRecordKind::HamtMap,
                }
            )
        ));

        for reference in [first, second] {
            let descriptor = owner.project_hamt_descriptor(reference).unwrap();
            assert!(Arc::ptr_eq(&descriptor.store, &store));
            assert_eq!(
                descriptor.observe().unwrap(),
                HamtDescriptorObservation {
                    descriptor_record_bytes: 16,
                    binary_lease_generation: BinaryLeaseGeneration::Young,
                    store_arc_edges: 1,
                    store_allocations: 1,
                    known_store_payload_bytes: size_of::<PersistentMapStore>(),
                    arc_header_bytes_unavailable: true,
                    allocator_header_bytes_unavailable: true,
                    rss_unavailable: true,
                    store: expected_store_observation,
                    binary_leases: PersistentMapExternalLeaseObservation::default(),
                    binary_lease_census_scratch: expected_census_scratch,
                }
            );
        }
        assert_eq!(
            owner
                .scan_binary_vheap(&[external_word(1), external_word(2), external_word(1)])
                .unwrap(),
            B5BinaryVHeapScan::default()
        );

        let stale = DescriptorReference {
            generation: first.generation.successor().unwrap(),
            ..first
        };
        assert!(matches!(
            owner.project_hamt_descriptor(stale),
            Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
        ));
        let wrong_kind = DescriptorReference {
            kind: DescriptorRecordKind::ResidentFlatMap,
            ..first
        };
        assert!(matches!(
            owner.project_hamt_descriptor(wrong_kind),
            Err(B5ProjectionRejection::RecordKindMismatch { .. })
        ));

        let foreign_owner =
            RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
        assert!(matches!(
            foreign_owner.project_hamt_descriptor(first),
            Err(B5ProjectionRejection::OwnerGenerationMismatch { .. })
        ));
        let foreign_reference = foreign_owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let wrong_scope = DescriptorReference {
            scope_epoch: foreign_reference.scope_epoch,
            ..first
        };
        assert!(matches!(
            owner.project_hamt_descriptor(wrong_scope),
            Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
        ));
        foreign_owner.close();
        assert_eq!(Arc::strong_count(&store), 3);
        owner.close();
        assert_eq!(Arc::strong_count(&store), 1);
    }

    #[test]
    fn b5_hamt_descriptor_nonzero_store_lease_observation_scans_by_generation() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let binary = fragments.leased_binary_root(
            BinaryStorage::ordinary(Arc::from(vec![0xa5; 65])),
            ObjectKind::Binary,
            520,
            0,
        );
        let store = Arc::new(
            PersistentMapStore::from_hamt_pairs_last_wins(
                domain.vm.clone(),
                vec![(binary, persistent_small(1))],
            )
            .unwrap(),
        );
        let input = FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: vec![
                hamt_descriptor_for_store_generation(&store, 0, BinaryLeaseGeneration::Young),
                hamt_descriptor_for_store_generation(&store, 1, BinaryLeaseGeneration::Old),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        };
        let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        let roots = vec![external_word(1), external_word(2), external_word(1)].into_boxed_slice();
        let scan = owner
            .scan_binary_vheap(&roots)
            .expect("HAMT Store leases must fold into the owner-local generation");
        assert_eq!(scan.young_words, 65 / BEAM_WORD_BYTES);
        assert_eq!(scan.young_leases, 1);
        assert_eq!(scan.old_words, 65 / BEAM_WORD_BYTES);
        assert_eq!(scan.old_leases, 1);
        assert_eq!(
            owner
                .scan_binary_vheap(&[external_word(1), external_word(1)])
                .unwrap(),
            B5BinaryVHeapScan {
                young_words: 65 / BEAM_WORD_BYTES,
                young_leases: 1,
                old_words: 0,
                old_leases: 0,
            }
        );

        let grown = match owner.grow_stopped(
            roots,
            B5Growth {
                young_capacity: 0,
                old_capacity: 0,
                cold_capacity: 4,
            },
        ) {
            Ok(grown) => grown,
            Err(failure) => panic!(
                "mixed-generation HAMT descriptors relocate: {:?}",
                failure.rejection
            ),
        };
        assert_eq!(grown.owner.scan_binary_vheap(&grown.roots).unwrap(), scan);
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("mixed-generation HAMT descriptors collect");
        assert_eq!(
            collected.owner.scan_binary_vheap(&collected.roots).unwrap(),
            scan
        );
        assert_eq!(
            collected
                .owner
                .project_hamt_descriptor(
                    collected
                        .owner
                        .descriptor_reference(NonZeroU32::new(2).unwrap())
                        .unwrap(),
                )
                .unwrap()
                .generation,
            BinaryLeaseGeneration::Old
        );
        collected.owner.close();
    }

    #[test]
    fn b5_hamt_descriptor_retires_once_for_close_drop_and_exhaustion() {
        let domain = Domain::new();
        let store = persistent_store(&domain);

        for terminal in [
            TerminalReason::Close,
            TerminalReason::Drop,
            TerminalReason::Exhaustion,
        ] {
            reset_test_lifecycle();
            let owner =
                RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
            match terminal {
                TerminalReason::Close => owner.close(),
                TerminalReason::Drop => drop(owner),
                TerminalReason::Exhaustion => owner.terminalize_exhausted(),
            }
            assert_eq!(Arc::strong_count(&store), 1);
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocations, 1);
            assert_eq!(snapshot.deallocations, 1);
            assert_eq!(snapshot.initialized_records_dropped, 1);
            assert_eq!(
                (
                    snapshot.close_terminalizations,
                    snapshot.drop_terminalizations,
                    snapshot.exhaustion_terminalizations,
                ),
                match terminal {
                    TerminalReason::Close => (1, 0, 0),
                    TerminalReason::Drop => (0, 1, 0),
                    TerminalReason::Exhaustion => (0, 0, 1),
                }
            );
        }
    }

    #[test]
    fn b5_miri_hamt_alias_fault_commit_and_fragment_teardown_are_exact() {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);

        for (fault, expected_drops) in [
            (BuildFaultPoint::AfterDescriptorRecord(1), 1),
            (BuildFaultPoint::AfterDescriptorSlot(1), 1),
            (BuildFaultPoint::AfterDescriptorRecord(2), 2),
            (BuildFaultPoint::AfterDescriptorSlot(2), 2),
            (BuildFaultPoint::BeforePublication, 2),
        ] {
            let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
            let (store, backing_probe) = fragment_persistent_store(&domain, &fragments);
            reset_test_lifecycle();
            let rejection = RegionSetOwner::build_with_fault(
                &domain.lease,
                hamt_only_input(&store, 2, 2),
                fault,
            )
            .err()
            .expect("every selected detached build boundary is prepublication");
            assert!(matches!(
                rejection,
                B5BuildRejection::Injected(observed) if observed == fault
            ));
            assert_eq!(Arc::strong_count(&store), 1);
            assert!(backing_probe.upgrade().is_some());
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocation_attempts, 1);
            assert_eq!(snapshot.allocations, 1);
            assert_eq!(snapshot.deallocations, 1);
            assert_eq!(snapshot.initialized_records_dropped, expected_drops);
            assert_eq!(snapshot.close_terminalizations, 0);
            assert_eq!(snapshot.drop_terminalizations, 0);
            assert_eq!(snapshot.exhaustion_terminalizations, 0);
            drop(store);
            assert!(backing_probe.upgrade().is_none());
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                retirements + 1
            );
        }

        for (fault, expected_candidate_drops) in [
            (RelocationFaultPoint::BeforeDescriptorAllocation(1), 0),
            (RelocationFaultPoint::AfterDescriptorPayloadClone(1), 0),
            (RelocationFaultPoint::AfterDescriptorRecord(1), 1),
            (RelocationFaultPoint::AfterDescriptorSlot(1), 1),
            (RelocationFaultPoint::BeforeDescriptorAllocation(2), 1),
            (RelocationFaultPoint::AfterDescriptorPayloadClone(2), 1),
            (RelocationFaultPoint::AfterDescriptorRecord(2), 2),
            (RelocationFaultPoint::AfterDescriptorSlot(2), 2),
            (RelocationFaultPoint::BeforeSwap, 2),
        ] {
            let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
            let (store, backing_probe) = fragment_persistent_store(&domain, &fragments);
            let owner =
                RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 2, 2)).unwrap();
            let roots =
                vec![external_word(1), external_word(2), external_word(1)].into_boxed_slice();
            let original_roots = roots.clone();
            let original_roots_address = roots.as_ptr().addr();
            let source = owner_projection_state(&owner);
            assert_eq!(Arc::strong_count(&store), 3);
            reset_test_lifecycle();

            let B5RelocationFailure {
                owner,
                roots,
                rejection,
            } = owner
                .grow_stopped_with_fault(
                    roots,
                    B5Growth {
                        young_capacity: 0,
                        old_capacity: 0,
                        cold_capacity: 4,
                    },
                    fault,
                )
                .err()
                .expect("every selected detached relocation boundary is pre-swap");
            assert!(matches!(
                rejection,
                B5RelocationRejection::Injected(observed) if observed == fault
            ));
            assert_eq!(roots, original_roots);
            assert_eq!(roots.as_ptr().addr(), original_roots_address);
            assert_eq!(owner_projection_state(&owner), source);
            assert_eq!(Arc::strong_count(&store), 3);
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocations, 1);
            assert_eq!(snapshot.deallocations, 1);
            assert_eq!(
                snapshot.initialized_records_dropped,
                expected_candidate_drops
            );
            assert_eq!(snapshot.relocation_attempts, 1);
            assert_eq!(snapshot.relocation_commits, 0);

            owner.close();
            assert_eq!(Arc::strong_count(&store), 1);
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.deallocations, 2);
            assert_eq!(
                snapshot.initialized_records_dropped,
                expected_candidate_drops + 2
            );
            assert_eq!(snapshot.close_terminalizations, 1);
            drop(store);
            assert!(backing_probe.upgrade().is_none());
            assert_eq!(
                fragments.fragment_domain.lifecycle_snapshot().retirements,
                retirements + 1
            );
        }

        let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
        let (store, backing_probe) = fragment_persistent_store(&domain, &fragments);
        let owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 2, 2)).unwrap();
        let first = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let second = owner
            .descriptor_reference(NonZeroU32::new(2).unwrap())
            .unwrap();
        let roots = vec![external_word(1), external_word(2), external_word(1)].into_boxed_slice();
        let source_roots_address = roots.as_ptr().addr();
        assert_eq!(Arc::strong_count(&store), 3);
        reset_test_lifecycle();
        let success = owner
            .grow_stopped(
                roots,
                B5Growth {
                    young_capacity: 0,
                    old_capacity: 0,
                    cold_capacity: 4,
                },
            )
            .ok()
            .expect("the detached alias graph commits with one owner swap");
        assert_ne!(success.roots.as_ptr().addr(), source_roots_address);
        assert_eq!(
            success.roots.as_ref(),
            [external_word(1), external_word(2), external_word(1)]
        );
        for reference in [first, second] {
            assert!(Arc::ptr_eq(
                &success
                    .owner
                    .project_hamt_descriptor(reference)
                    .unwrap()
                    .store,
                &store
            ));
        }
        assert_eq!(
            success.owner.scan_binary_vheap(&success.roots).unwrap(),
            B5BinaryVHeapScan::default()
        );
        assert_eq!(Arc::strong_count(&store), 3);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 2);
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 1);
        drop(store);
        assert!(backing_probe.upgrade().is_some());
        success.owner.close();
        assert!(backing_probe.upgrade().is_none());
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.deallocations, 2);
        assert_eq!(snapshot.initialized_records_dropped, 4);
        assert_eq!(snapshot.close_terminalizations, 1);
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            retirements + 1
        );
    }

    #[test]
    fn b5_empty_owner_is_header_only_and_terminalizes_once() {
        let domain = Domain::new();

        assert_eq!(size_of::<RegionSetOwner>(), 8);
        assert_eq!(align_of::<RegionSetOwner>(), 8);
        reset_test_lifecycle();
        let owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        assert!(owner.is_empty().unwrap());
        assert_eq!(owner.requested_bytes().unwrap(), 32);
        owner.close();
        assert_eq!(
            test_lifecycle(),
            TestLifecycleSnapshot {
                allocation_attempts: 1,
                allocations: 1,
                deallocations: 1,
                close_terminalizations: 1,
                ..TestLifecycleSnapshot::default()
            }
        );

        reset_test_lifecycle();
        drop(RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap());
        assert_eq!(test_lifecycle().drop_terminalizations, 1);
        assert_eq!(test_lifecycle().deallocations, 1);

        reset_test_lifecycle();
        let exhausted = DescriptorSlotGeneration::for_test(NonZeroU64::MAX);
        assert_eq!(
            exhausted.successor(),
            Err(DescriptorSlotGenerationExhausted)
        );
        RegionSetOwner::build(&domain.lease, FreshB5Input::empty())
            .unwrap()
            .terminalize_exhausted();
        assert_eq!(test_lifecycle().exhaustion_terminalizations, 1);
        assert_eq!(test_lifecycle().deallocations, 1);
    }

    #[test]
    fn b5_owner_moves_across_threads_with_all_admitted_storage() {
        fn assert_send<T: Send>() {}

        assert_send::<RegionSetOwner>();
        let _ = <PhantomData<RegionSetOwner> as AmbiguousIfSync<_>>::proof;
        let _ = <PhantomData<B5Handle> as AmbiguousIfSend<_>>::proof;
        let _ = <PhantomData<B5Draft> as AmbiguousIfSend<_>>::proof;
        let domain = Domain::new();
        let (owner, roots) = all_admitted_relocation_fixture(&domain);
        let mut roots = roots.into_vec();
        roots.push(external_word(10));
        let roots = roots.into_boxed_slice();
        let source = owner_projection_state(&owner);
        let worker_lease = domain.owner.acquire_scheduler_lease().unwrap();

        let (owner, roots, worker_lease, worker_snapshot) = std::thread::spawn(move || {
            reset_test_lifecycle();
            let identity = owner.root_scan_identity(&worker_lease).unwrap();
            for word in roots.iter().copied() {
                owner.shallow_validate_root_word(&identity, word).unwrap();
            }
            let B5RelocationSuccess {
                owner,
                roots,
                report,
                retirement_incident,
            } = owner
                .grow_stopped(roots, ALL_ADMITTED_GROWTH)
                .ok()
                .expect("a moved stopped owner retains its exact graph authority");
            assert_eq!(retirement_incident, None);
            assert_eq!(report.previous, source.descriptor);
            let relocated = owner_projection_state(&owner);
            assert_ne!(relocated.base_address, source.base_address);
            assert_eq!(relocated.identity, source.identity);
            let identity = owner.root_scan_identity(&worker_lease).unwrap();
            for word in roots.iter().copied() {
                owner.shallow_validate_root_word(&identity, word).unwrap();
            }

            let B5CollectionSuccess {
                owner,
                roots,
                report,
                retirement_incident,
            } = owner
                .collect_stopped(roots)
                .ok()
                .expect("the moved owner collects its complete admitted graph");
            assert_eq!(retirement_incident, None);
            assert_eq!(
                report.reachable_descriptors,
                DescriptorRecordKind::ALL.len() - 1
            );
            let collected = owner_projection_state(&owner);
            assert_ne!(collected.base_address, relocated.base_address);
            assert_eq!(collected.identity, source.identity);
            let identity = owner.root_scan_identity(&worker_lease).unwrap();
            for word in roots.iter().copied() {
                owner.shallow_validate_root_word(&identity, word).unwrap();
            }
            (owner, roots, worker_lease, test_lifecycle())
        })
        .join()
        .expect("the stopped owner moves without a thread-affine access scope");

        assert_eq!(worker_snapshot.allocations, 2);
        assert_eq!(worker_snapshot.deallocations, 2);
        assert_eq!(worker_snapshot.relocation_commits, 2);
        let destination = owner_projection_state(&owner);
        assert_eq!(destination.identity, source.identity);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        for word in roots.iter().copied() {
            owner.shallow_validate_root_word(&identity, word).unwrap();
        }
        drop(worker_lease);
        owner.close();
    }

    #[test]
    fn b5_owner_cross_thread_close_retires_hamt_once() {
        let domain = Domain::new();
        let store = persistent_store(&domain);
        let owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 1, 1)).unwrap();
        assert_eq!(Arc::strong_count(&store), 2);

        let (store, snapshot) = std::thread::spawn(move || {
            reset_test_lifecycle();
            owner.close();
            assert_eq!(Arc::strong_count(&store), 1);
            (store, test_lifecycle())
        })
        .join()
        .expect("cross-thread explicit close is terminal");

        assert_eq!(Arc::strong_count(&store), 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 1);
        assert_eq!(snapshot.close_terminalizations, 1);
    }

    #[test]
    fn b5_owner_cross_thread_close_retires_binary_leases_once() {
        let domain = Domain::new();
        let BinaryGraphFixture {
            owner,
            roots: _,
            payload,
            ..
        } = binary_graph_fixture(&domain);
        assert_eq!(Arc::strong_count(&payload), 3);

        let snapshot = std::thread::spawn(move || {
            reset_test_lifecycle();
            owner.close();
            test_lifecycle()
        })
        .join()
        .expect("cross-thread binary-owner close is terminal");

        assert_eq!(Arc::strong_count(&payload), 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 4);
        assert_eq!(snapshot.close_terminalizations, 1);
    }

    #[test]
    fn b5_owner_empty_drops_on_destination_thread_once() {
        let domain = Domain::new();
        let owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();

        let snapshot = std::thread::spawn(move || {
            reset_test_lifecycle();
            drop(owner);
            test_lifecycle()
        })
        .join()
        .expect("cross-thread empty-owner drop is terminal");

        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 0);
        assert_eq!(snapshot.drop_terminalizations, 1);
    }

    #[test]
    fn b5_owner_retires_before_cross_thread_final_term_lease() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        let owner = RegionSetOwner::build(&lease, inhabited_input()).unwrap();
        term_owner.begin_close();
        assert_eq!(
            term_owner.lifecycle_snapshot().phase,
            TermPublicationPhase::Closing
        );

        let (storage, closing) = std::thread::spawn(move || {
            reset_test_lifecycle();
            owner.close();
            let storage = test_lifecycle();
            assert_eq!(storage.deallocations, 1);
            assert_eq!(storage.initialized_records_dropped, 2);
            assert_eq!(storage.close_terminalizations, 1);

            let closing = lease.lifecycle_snapshot();
            assert_eq!(closing.phase, TermPublicationPhase::Closing);
            assert_eq!(closing.active_leases, 1);
            assert_eq!(closing.terminalizations, 0);
            drop(lease);
            (storage, closing)
        })
        .join()
        .expect("the destination retires storage before its final term lease");

        assert_eq!(storage.deallocations, 1);
        assert_eq!(closing.active_leases, 1);
        let terminal = term_owner.lifecycle_snapshot();
        assert_eq!(terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(terminal.active_leases, 0);
        assert_eq!(terminal.leases_acquired, terminal.leases_released);
        assert_eq!(terminal.close_transitions, 1);
        assert_eq!(terminal.terminalizations, 1);
    }

    #[test]
    fn b5_owner_cross_thread_unwind_retires_native_resource_once() {
        let domain = Domain::new();
        let NativeBinaryGraphFixture {
            owner,
            roots,
            lease,
            allocation_drops,
        } = native_binary_graph_fixture(&domain);
        assert_eq!(lease.strong_count(), 2);
        drop(lease);
        assert_eq!(allocation_drops.load(Ordering::SeqCst), 0);
        let worker_allocation_drops = Arc::clone(&allocation_drops);

        let snapshot = std::thread::spawn(move || {
            reset_test_lifecycle();
            let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _owner = owner;
                let _roots = roots;
                panic!("injected destination-thread unwind");
            }));
            assert!(unwind.is_err());
            assert_eq!(worker_allocation_drops.load(Ordering::SeqCst), 1);
            test_lifecycle()
        })
        .join()
        .expect("the destination thread contains the injected unwind");

        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 2);
        assert_eq!(snapshot.drop_terminalizations, 1);
        assert_eq!(allocation_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn b5_miri_root_admission_binds_the_actual_marker_and_exact_loci() {
        let domain = Domain::new();
        let proof = execution_word_proof();
        let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        let (generation, epoch) = owner.owner_identity().unwrap();
        assert_eq!(identity.owner_generation(), generation);
        assert_eq!(identity.scope_epoch(), epoch);
        assert_eq!(
            owner.shallow_validate_root_word(&identity, proof.nil()),
            Ok(RegionRootLocus::Immediate)
        );

        let direct = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, direct),
            Ok(RegionRootLocus::Direct)
        );
        let interior = owner
            .direct_address_word_for_test(DirectSpace::Young, 1, DirectKind::Boxed)
            .unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, interior),
            Err(RegionRootValidationRejection::DirectNotObjectStart)
        );
        let wrong_direct_shape = owner
            .direct_address_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
            .unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, wrong_direct_shape),
            Err(RegionRootValidationRejection::DirectShapeMismatch)
        );

        assert_eq!(
            owner.shallow_validate_root_word(&identity, external_word(1)),
            Ok(RegionRootLocus::External)
        );
        let external_interior = ExecutionWord::external(ExternalKind::Boxed, 1, 1).unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, external_interior),
            Err(RegionRootValidationRejection::ExternalCoordinateOutsideBacking)
        );
        let wrong_external_shape = ExecutionWord::external(ExternalKind::Cons, 1, 0).unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, wrong_external_shape),
            Err(RegionRootValidationRejection::ExternalShapeMismatch)
        );
        assert_eq!(
            owner.shallow_validate_root_word(&identity, external_word(3)),
            Err(RegionRootValidationRejection::ExternalSlotMissing)
        );

        let same_domain_owner =
            RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        assert_eq!(
            same_domain_owner.shallow_validate_root_word(&identity, proof.nil()),
            Err(RegionRootValidationRejection::OwnerGenerationMismatch {
                owner: same_domain_owner.owner_identity().unwrap().0,
                admitted: identity.owner_generation(),
            })
        );
        let foreign_domain = Domain::new();
        let foreign_owner =
            RegionSetOwner::build(&foreign_domain.lease, FreshB5Input::empty()).unwrap();
        assert_eq!(
            foreign_owner.shallow_validate_root_word(&identity, proof.nil()),
            Err(RegionRootValidationRejection::DomainMismatch)
        );

        owner
            .corrupt_flat_map_payload_for_test(NonZeroU32::new(1).unwrap())
            .unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, external_word(1)),
            Err(RegionRootValidationRejection::ExternalMalformedObject)
        );
        owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, proof.nil()),
            Err(RegionRootValidationRejection::ScopeEpochMismatch {
                owner: owner.owner_identity().unwrap().1,
                admitted: identity.scope_epoch(),
            })
        );
    }

    #[test]
    fn b5_empty_owner_build_preserves_failure_classes_before_the_callback() {
        let live_domain = Domain::new();
        reset_test_lifecycle();
        execution_word_proof()
            .with_empty_region_set_owner(&live_domain.lease, |owner| {
                assert_eq!(size_of_val(owner), 8);
                assert_eq!(align_of_val(owner), 8);
                assert_eq!(owner.requested_bytes().unwrap(), 32);
            })
            .unwrap();
        assert_eq!(
            test_lifecycle(),
            TestLifecycleSnapshot {
                allocation_attempts: 1,
                allocations: 1,
                deallocations: 1,
                drop_terminalizations: 1,
                ..TestLifecycleSnapshot::default()
            }
        );

        assert_eq!(
            map_empty_build_rejection(B5BuildRejection::AllocationFailure),
            RegionSetOwnerBuildRejection::AllocationFailure
        );
        assert_eq!(
            map_empty_build_rejection(B5BuildRejection::TermDomain(
                TermDomainClockRejection::RegionOwnerGenerationExhausted,
            )),
            RegionSetOwnerBuildRejection::TermDomain(
                TermDomainClockRejection::RegionOwnerGenerationExhausted,
            )
        );

        let domain = Domain::new();
        domain.owner.begin_close();
        reset_test_lifecycle();
        let mut callback_entered = false;
        let rejection = execution_word_proof()
            .with_empty_region_set_owner(&domain.lease, |_| callback_entered = true)
            .unwrap_err();
        assert_eq!(
            rejection,
            RegionSetOwnerBuildRejection::TermDomain(TermDomainClockRejection::Closing)
        );
        assert!(!callback_entered);
        assert_eq!(test_lifecycle().allocation_attempts, 0);
        assert_eq!(test_lifecycle().allocations, 0);
    }

    #[test]
    fn b5_direct_projection_never_reads_the_cold_directory() {
        let domain = Domain::new();
        reset_test_lifecycle();
        let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        assert!(!owner.is_empty().unwrap());

        let young = owner
            .project_direct(DirectSpace::Young, 0, DirectStartShape::Boxed)
            .unwrap();
        let old = owner
            .project_direct(DirectSpace::Old, 0, DirectStartShape::Cons)
            .unwrap();
        assert_eq!(
            young,
            ObjectStorageWord::header(ObjectKind::Tuple, 1).unwrap()
        );
        assert_eq!(old, ObjectStorageWord::execution(nil_word()));
        assert_eq!(test_lifecycle().direct_projections, 2);
        assert_eq!(test_lifecycle().cold_directory_reads, 0);

        assert_eq!(
            owner
                .project_direct(DirectSpace::Young, 0, DirectStartShape::Cons)
                .unwrap_err(),
            B5ProjectionRejection::NotExactStart {
                expected: DirectStartShape::Cons,
                observed: DirectStartShape::Boxed,
            }
        );
        owner.close();
    }

    #[test]
    fn b5_miri_stopped_growth_rewrites_aliases_and_shared_dag_from_new_provenance() {
        let domain = Domain::new();
        let (owner, roots) = relocation_fixture(&domain);
        let before = owner_projection_state(&owner);
        let source_roots_address = roots.as_ptr().addr();
        let flat_map_reference = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let native_record_reference = owner
            .descriptor_reference(NonZeroU32::new(2).unwrap())
            .unwrap();
        reset_test_lifecycle();

        let B5RelocationSuccess {
            owner,
            roots,
            report,
            retirement_incident,
        } = owner
            .grow_stopped(roots, RELOCATION_GROWTH)
            .ok()
            .expect("the admitted graph grows successfully");
        assert_eq!(retirement_incident, None);
        let after = owner_projection_state(&owner);
        assert_ne!(after.base_address, before.base_address);
        assert_ne!(roots.as_ptr().addr(), source_roots_address);
        assert!(after.requested_bytes > before.requested_bytes);
        assert_eq!(after.identity, before.identity);
        assert_eq!(
            report,
            B5RelocationReport {
                previous: before.descriptor,
                replacement: CanonicalDescriptor {
                    young_len: 4,
                    young_capacity: RELOCATION_GROWTH.young_capacity,
                    old_len: 2,
                    old_capacity: RELOCATION_GROWTH.old_capacity,
                    cold_len: 2,
                    cold_capacity: RELOCATION_GROWTH.cold_capacity,
                },
                roots_rewritten: 6,
                interior_words_rewritten: 11,
                direct_references_rewritten: 9,
                cold_references_validated: 5,
                region_set_allocations_live_before_swap: 2,
            }
        );
        assert_eq!(after.descriptor, report.replacement);

        let young = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let old = owner
            .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
            .unwrap();
        let flat_map = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
        let native_record = ExecutionWord::external(ExternalKind::Boxed, 2, 0).unwrap();
        assert_eq!(
            roots.as_ref(),
            [
                young,
                old,
                old,
                flat_map,
                native_record,
                ExecutionWord::small(-91).unwrap(),
            ]
        );
        assert_eq!(execution_at(&owner, DirectSpace::Young, 1), old);
        assert_eq!(execution_at(&owner, DirectSpace::Young, 2), flat_map);
        assert_eq!(execution_at(&owner, DirectSpace::Young, 3), old);
        assert_eq!(
            execution_at(&owner, DirectSpace::Old, 0),
            ExecutionWord::small(17).unwrap()
        );
        assert_eq!(execution_at(&owner, DirectSpace::Old, 1), nil_word());

        match owner.project_descriptor(flat_map_reference).unwrap() {
            ResidentDescriptorView::FlatMap(descriptor) => assert_eq!(
                descriptor.children.slots.as_ref(),
                [young, old, old, native_record]
            ),
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(native_record_reference).unwrap() {
            ResidentDescriptorView::NativeRecord(descriptor) => {
                assert_eq!(descriptor.children.slots.as_ref(), [old, flat_map]);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }

        let relocated = LiveB5Source::open(&owner).unwrap();
        for index in relocated.descriptor.young_len..relocated.descriptor.young_capacity {
            assert_eq!(
                relocated.start(DirectSpace::Young, index).unwrap(),
                DirectStartShape::Vacant
            );
            assert!(matches!(
                relocated
                    .word(DirectSpace::Young, index)
                    .unwrap()
                    .decode_control(),
                Ok(ObjectStorageControl::Uninitialized)
            ));
        }
        for index in relocated.descriptor.old_len..relocated.descriptor.old_capacity {
            assert_eq!(
                relocated.start(DirectSpace::Old, index).unwrap(),
                DirectStartShape::Vacant
            );
            assert!(matches!(
                relocated
                    .word(DirectSpace::Old, index)
                    .unwrap()
                    .decode_control(),
                Ok(ObjectStorageControl::Uninitialized)
            ));
        }
        drop(relocated);

        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, 1);
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 2);
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 1);
        owner.close();
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.deallocations, 2);
        assert_eq!(snapshot.initialized_records_dropped, 4);
        assert_eq!(snapshot.close_terminalizations, 1);
    }

    #[test]
    fn b5_miri_stopped_collection_compacts_cycles_and_retires_unreachable_owners() {
        let domain = Domain::new();
        let CollectionFixture {
            owner,
            roots,
            unreachable_store,
        } = collection_fixture(&domain);
        let before = owner_projection_state(&owner);
        let original_roots_address = roots.as_ptr().addr();
        let stale_flat_map = owner
            .descriptor_reference(NonZeroU32::new(2).unwrap())
            .unwrap();
        assert_eq!(Arc::strong_count(&unreachable_store), 2);
        reset_test_lifecycle();

        let B5CollectionSuccess {
            owner,
            roots,
            report,
            retirement_incident,
        } = owner
            .collect_stopped(roots)
            .ok()
            .expect("the complete reachable graph collects");
        assert_eq!(retirement_incident, None);
        let after = owner_projection_state(&owner);
        assert_ne!(after.base_address, before.base_address);
        assert_ne!(roots.as_ptr().addr(), original_roots_address);
        assert_eq!(after.identity, before.identity);
        assert_eq!(Arc::strong_count(&unreachable_store), 1);
        assert_eq!(roots[0], roots[2]);
        assert_eq!(roots[1], external_word(2));
        assert_eq!(roots[3], ExecutionWord::small(-17).unwrap());
        assert_eq!(after.descriptor.young_len, 4);
        assert_eq!(after.descriptor.young_capacity, 8);
        assert_eq!(after.descriptor.old_len, 0);
        assert_eq!(after.descriptor.cold_len, 2);
        assert_eq!(after.descriptor.cold_capacity, 6);
        assert_eq!(after.direct_words[0].2, DirectStartShape::Cons);
        assert_eq!(after.direct_words[1].2, DirectStartShape::Interior);
        assert_eq!(after.direct_words[2].2, DirectStartShape::Cons);
        assert_eq!(after.direct_words[3].2, DirectStartShape::Interior);
        assert!(
            after.direct_words[4..8]
                .iter()
                .all(|(_, _, shape, _)| *shape == DirectStartShape::Vacant)
        );

        let flat_map = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let native_record = owner
            .descriptor_reference(NonZeroU32::new(2).unwrap())
            .unwrap();
        assert_eq!(
            flat_map.generation,
            DescriptorSlotGeneration::INITIAL.successor().unwrap()
        );
        assert_eq!(
            native_record.generation,
            DescriptorSlotGeneration::INITIAL.successor().unwrap()
        );
        assert_eq!(flat_map.kind, DescriptorRecordKind::ResidentFlatMap);
        assert_eq!(
            native_record.kind,
            DescriptorRecordKind::ResidentNativeRecord
        );
        assert!(matches!(
            owner.project_descriptor(stale_flat_map),
            Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
                | Err(B5ProjectionRejection::RecordKindMismatch { .. })
        ));
        assert!(
            trace_b5_reachability(&LiveB5Source::open(&owner).unwrap(), &roots)
                .unwrap()
                .is_complete(&LiveB5Source::open(&owner).unwrap())
                .unwrap()
        );
        assert_eq!(
            report,
            B5CollectionReport {
                previous: before.descriptor,
                replacement: after.descriptor,
                reachable_young_objects: 2,
                reachable_young_words: 4,
                reachable_old_objects: 0,
                reachable_old_words: 0,
                reachable_descriptors: 2,
                roots_rewritten: 4,
                interior_words_rewritten: 10,
                direct_references_rewritten: 7,
                cold_references_rewritten: 6,
                region_set_allocations_live_before_swap: 2,
            }
        );
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 4);
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 1);
        owner.close();
        assert_eq!(test_lifecycle().initialized_records_dropped, 6);
    }

    #[test]
    fn b5_collection_faults_preserve_byte_exact_source_and_original_roots() {
        let mut faults = vec![
            RelocationFaultPoint::BeforePlanning,
            RelocationFaultPoint::AfterReachability,
            RelocationFaultPoint::BeforeAllocation,
            RelocationFaultPoint::AfterHeader,
            RelocationFaultPoint::AfterDescriptor,
        ];
        faults.extend((1..=8).map(RelocationFaultPoint::AfterYoungWord));
        faults.extend((1..=2).map(RelocationFaultPoint::AfterYoungStartByte));
        faults.push(RelocationFaultPoint::BeforeRootAllocation);
        faults.extend((1..=4).map(RelocationFaultPoint::AfterRootRewrite));
        faults.push(RelocationFaultPoint::BeforeDescriptorAllocation(1));
        faults.extend((1..=4).map(
            |completed| RelocationFaultPoint::AfterDescriptorChildRewrite {
                one_based_slot: 2,
                completed,
            },
        ));
        faults.push(RelocationFaultPoint::AfterDescriptorPayloadClone(1));
        faults.push(RelocationFaultPoint::AfterDescriptorRecord(1));
        faults.push(RelocationFaultPoint::AfterDescriptorSlot(1));
        faults.push(RelocationFaultPoint::BeforeDescriptorAllocation(2));
        faults.extend((1..=2).map(
            |completed| RelocationFaultPoint::AfterDescriptorChildRewrite {
                one_based_slot: 4,
                completed,
            },
        ));
        faults.push(RelocationFaultPoint::AfterDescriptorPayloadClone(2));
        faults.push(RelocationFaultPoint::AfterDescriptorRecord(2));
        faults.push(RelocationFaultPoint::AfterDescriptorSlot(2));
        faults.push(RelocationFaultPoint::BeforeCandidateValidation);
        faults.push(RelocationFaultPoint::AfterCandidateValidation);
        faults.push(RelocationFaultPoint::BeforeSwap);

        for fault in faults {
            let domain = Domain::new();
            let CollectionFixture {
                owner,
                roots,
                unreachable_store,
            } = collection_fixture(&domain);
            let before = owner_projection_state(&owner);
            let before_roots = roots.clone();
            assert_eq!(Arc::strong_count(&unreachable_store), 2);
            reset_test_lifecycle();

            let failure = owner
                .collect_stopped_with_fault(roots, fault)
                .err()
                .expect("every selected collection boundary rejects");
            assert!(matches!(
                failure.rejection,
                B5RelocationRejection::Injected(observed) if observed == fault
            ));
            assert_eq!(owner_projection_state(&failure.owner), before);
            assert_eq!(failure.roots, before_roots);
            assert_eq!(Arc::strong_count(&unreachable_store), 2);
            assert_eq!(test_lifecycle().relocation_attempts, 1);
            assert_eq!(test_lifecycle().relocation_commits, 0);
            assert_eq!(
                test_lifecycle().allocations,
                test_lifecycle().deallocations,
                "candidate allocation must retire at {fault:?}"
            );
            failure.owner.close();
            assert_eq!(Arc::strong_count(&unreachable_store), 1);
        }
    }

    #[test]
    fn b5_collection_rejects_empty_owner_without_replacement() {
        let domain = Domain::new();
        let owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let roots = vec![nil_word(), ExecutionWord::small(41).unwrap()].into_boxed_slice();
        let original_roots = roots.clone();
        reset_test_lifecycle();

        let failure = owner
            .collect_stopped(roots)
            .err()
            .expect("a header-only owner has no collection work");
        assert!(matches!(
            failure.rejection,
            B5RelocationRejection::Source(B5ProjectionRejection::EmptyOwner)
        ));
        assert_eq!(failure.roots, original_roots);
        assert!(failure.owner.is_empty().unwrap());
        assert_eq!(test_lifecycle().allocation_attempts, 0);
        assert_eq!(test_lifecycle().allocations, 0);
        assert_eq!(test_lifecycle().deallocations, 0);
        assert_eq!(test_lifecycle().relocation_attempts, 1);
        assert_eq!(test_lifecycle().relocation_commits, 0);
        failure.owner.close();
    }

    #[test]
    fn b5_collection_preflights_generation_exhaustion_without_cloning() {
        let maximum = DescriptorSlotGeneration::for_test(NonZeroU64::MAX);
        assert_eq!(
            collected_descriptor_generation(2, 2, maximum, DescriptorSlotGeneration::INITIAL)
                .unwrap(),
            maximum
        );
        assert!(matches!(
            collected_descriptor_generation(2, 0, DescriptorSlotGeneration::INITIAL, maximum),
            Err(B5RelocationRejection::DescriptorSlotGenerationExhausted {
                source_slot: 2,
                destination_slot: 0,
            })
        ));
    }

    #[test]
    fn b5_collection_hamt_clone_rolls_back_and_dead_alias_retires() {
        let domain = Domain::new();
        let store = persistent_store(&domain);

        let owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 2, 4)).unwrap();
        let roots = vec![external_word(2), external_word(2)].into_boxed_slice();
        let original_roots = roots.clone();
        assert_eq!(Arc::strong_count(&store), 3);
        reset_test_lifecycle();
        let failure = owner
            .collect_stopped_with_fault(roots, RelocationFaultPoint::AfterDescriptorPayloadClone(1))
            .err()
            .expect("the cloned survivor rolls back before publication");
        assert_eq!(failure.roots, original_roots);
        assert_eq!(Arc::strong_count(&store), 3);
        assert_eq!(test_lifecycle().relocation_commits, 0);
        assert_eq!(test_lifecycle().allocations, test_lifecycle().deallocations);
        failure.owner.close();
        assert_eq!(Arc::strong_count(&store), 1);

        let owner = RegionSetOwner::build(&domain.lease, hamt_only_input(&store, 2, 4)).unwrap();
        let roots = vec![external_word(2), external_word(2)].into_boxed_slice();
        let stale = owner
            .descriptor_reference(NonZeroU32::new(2).unwrap())
            .unwrap();
        assert_eq!(Arc::strong_count(&store), 3);
        reset_test_lifecycle();
        let success = owner
            .collect_stopped(roots)
            .ok()
            .expect("the sole reachable alias moves to the dense prefix");
        assert_eq!(Arc::strong_count(&store), 2);
        assert_eq!(success.roots.as_ref(), [external_word(1), external_word(1)]);
        assert_eq!(success.report.reachable_descriptors, 1);
        assert_eq!(success.report.replacement.cold_len, 1);
        let survivor = success
            .owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        assert_eq!(
            survivor.generation,
            DescriptorSlotGeneration::INITIAL.successor().unwrap()
        );
        assert!(Arc::ptr_eq(
            &success
                .owner
                .project_hamt_descriptor(survivor)
                .unwrap()
                .store,
            &store
        ));
        assert!(matches!(
            success.owner.project_hamt_descriptor(stale),
            Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
                | Err(B5ProjectionRejection::SlotOutOfBounds)
        ));
        assert_eq!(test_lifecycle().initialized_records_dropped, 2);
        assert_eq!(test_lifecycle().relocation_commits, 1);
        success.owner.close();
        assert_eq!(Arc::strong_count(&store), 1);
        assert_eq!(test_lifecycle().initialized_records_dropped, 3);
    }

    #[test]
    fn b5_collection_walks_every_direct_and_rooted_descriptor_family() {
        let domain = Domain::new();
        let (owner, roots) = all_admitted_relocation_fixture(&domain);
        let source = LiveB5Source::open(&owner).unwrap();
        let expected_kinds = source.record_kinds().collect::<Vec<_>>();
        assert_eq!(expected_kinds.as_slice(), DescriptorRecordKind::ALL);
        drop(source);
        let mut roots = roots.into_vec();
        roots.push(external_word(10));

        let success = owner
            .collect_stopped(roots.into_boxed_slice())
            .ok()
            .expect("the complete admitted family graph collects");
        assert_eq!(success.report.reachable_young_objects, 2);
        assert_eq!(success.report.reachable_young_words, 7);
        assert_eq!(success.report.reachable_old_objects, 1);
        assert_eq!(success.report.reachable_old_words, 2);
        let expected_survivors = expected_kinds
            .iter()
            .copied()
            .filter(|kind| *kind != DescriptorRecordKind::ResidentBinaryLease)
            .collect::<Vec<_>>();
        assert_eq!(
            success.report.reachable_descriptors,
            expected_survivors.len()
        );
        let candidate = LiveB5Source::open(&success.owner).unwrap();
        assert_eq!(
            candidate.record_kinds().collect::<Vec<_>>(),
            expected_survivors
        );
        let reachability = trace_b5_reachability(&candidate, &success.roots).unwrap();
        assert!(reachability.is_complete(&candidate).unwrap());
        assert_eq!(reachability.binary_vheap, B5BinaryVHeapScan::default());
        drop(candidate);
        success.owner.close();
    }

    #[test]
    fn b5_collection_retains_support_lease_reached_only_by_binary_windows() {
        let domain = Domain::new();
        let BinaryGraphFixture {
            owner,
            roots,
            payload,
            ..
        } = binary_graph_fixture(&domain);
        assert_eq!(Arc::strong_count(&payload), 3);

        let success = owner
            .collect_stopped(roots)
            .ok()
            .expect("binary windows retain their support-only leases");
        assert_eq!(success.report.reachable_young_objects, 4);
        assert_eq!(success.report.reachable_young_words, 21);
        assert_eq!(success.report.reachable_old_objects, 1);
        assert_eq!(success.report.reachable_old_words, 6);
        assert_eq!(success.report.reachable_descriptors, 4);
        assert_eq!(Arc::strong_count(&payload), 3);
        let candidate = LiveB5Source::open(&success.owner).unwrap();
        let reachability = trace_b5_reachability(&candidate, &success.roots).unwrap();
        assert!(reachability.is_complete(&candidate).unwrap());
        assert_eq!(
            reachability.binary_vheap,
            B5BinaryVHeapScan {
                young_words: 128,
                old_words: 128,
                young_leases: 1,
                old_leases: 1,
            }
        );
        drop(candidate);
        success.owner.close();
        assert_eq!(Arc::strong_count(&payload), 1);
    }

    #[test]
    fn b5_miri_expanded_typed_families_relocate_mixed_cycles_and_aliases() {
        let domain = Domain::new();
        let (owner, roots) = all_admitted_relocation_fixture(&domain);
        let before = owner_projection_state(&owner);
        let original_base = before.base_address;
        let original_roots_address = roots.as_ptr().addr();
        let original_external_roots =
            [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15].map(|index| (index, roots[index]));
        let references = (1..=13)
            .map(|slot| {
                owner
                    .descriptor_reference(NonZeroU32::new(slot).unwrap())
                    .unwrap()
            })
            .collect::<Vec<_>>();
        reset_test_lifecycle();

        let B5RelocationSuccess {
            owner,
            roots,
            report,
            retirement_incident,
        } = owner
            .grow_stopped(roots, ALL_ADMITTED_GROWTH)
            .ok()
            .expect("the expanded exact typed graph relocates");
        assert_eq!(retirement_incident, None);
        let after = owner_projection_state(&owner);
        assert_ne!(after.base_address, original_base);
        assert_ne!(roots.as_ptr().addr(), original_roots_address);
        assert_eq!(&after.descriptors[..4], &before.descriptors[..4]);
        assert_eq!(&after.descriptors[5..8], &before.descriptors[5..8]);
        assert_eq!(after.descriptors[9], before.descriptors[9]);
        assert_eq!(after.descriptors[10], before.descriptors[10]);
        assert_eq!(roots[0], roots[1]);
        for (index, original) in original_external_roots {
            assert_eq!(roots[index], original);
        }

        let young = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let old = owner
            .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
            .unwrap();
        let big_int = external_word(1);
        let flat_map = external_word(9);
        let binary = owner
            .direct_execution_word_for_test(DirectSpace::Young, 4, DirectKind::Boxed)
            .unwrap();
        let match_context = external_word(12);
        let native_record = external_word(13);
        assert_eq!(roots[0], young);
        assert_eq!(roots[2], old);
        assert_eq!(execution_at(&owner, DirectSpace::Young, 1), old);
        assert_eq!(execution_at(&owner, DirectSpace::Young, 2), flat_map);
        assert_eq!(execution_at(&owner, DirectSpace::Young, 3), young);
        assert_eq!(execution_at(&owner, DirectSpace::Old, 0), young);
        assert_eq!(execution_at(&owner, DirectSpace::Old, 1), native_record);
        assert_eq!(roots[12], binary);
        assert_eq!(roots[13], match_context);

        match owner.project_descriptor(references[0]).unwrap() {
            ResidentDescriptorView::BigInt(descriptor) => {
                assert_eq!(descriptor.sign, ResidentBigIntSign::Negative);
                assert_eq!(descriptor.limbs.as_ref(), [0x1234, 0x5678]);
            }
            ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[1]).unwrap() {
            ResidentDescriptorView::Float(descriptor) => {
                assert_eq!(f64::from_bits(descriptor.bits), 42.25);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[2]).unwrap() {
            ResidentDescriptorView::Ref(descriptor) => {
                assert_eq!(
                    descriptor.identity.local_parts(&domain.vm),
                    Some(&[7, 8, 9][..])
                );
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[3]).unwrap() {
            ResidentDescriptorView::MagicRef(descriptor) => {
                assert_eq!(
                    descriptor.identity.local_parts(&domain.vm),
                    Some(&[10, 11, 12][..])
                );
                assert_eq!(descriptor.payload.downcast_ref::<u64>(), Some(&0x84));
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        let fun = owner.project_fun_descriptor(references[4]).unwrap();
        assert_eq!(fun.environment, [young, old]);
        assert_eq!(fun.kind, FunKind::Local);

        match owner.project_descriptor(references[5]).unwrap() {
            ResidentDescriptorView::Port(descriptor) => {
                assert_eq!(descriptor.identity.local_parts(&domain.vm), Some(13));
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[6]).unwrap() {
            ResidentDescriptorView::Resource(descriptor) => {
                let DescriptorProjectionState::Resource { identity, .. } = before.descriptors[6]
                else {
                    panic!("wrong source descriptor")
                };
                assert_eq!(descriptor.resource.as_ptr().addr(), identity);
                assert!(!descriptor.resource.is_closed());
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[7]).unwrap() {
            ResidentDescriptorView::Pid(descriptor) => {
                assert_eq!(descriptor.identity.local_parts(&domain.vm), Some((17, 19)));
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[8]).unwrap() {
            ResidentDescriptorView::FlatMap(descriptor) => assert_eq!(
                descriptor.children.slots.as_ref(),
                [old, big_int, native_record, flat_map]
            ),
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        let hamt_before = match &before.descriptors[9] {
            DescriptorProjectionState::HamtMap {
                store_address,
                observation,
                ..
            } => (*store_address, *observation),
            _ => panic!("wrong detached descriptor"),
        };
        let hamt = owner.project_hamt_descriptor(references[9]).unwrap();
        assert_eq!(Arc::as_ptr(&hamt.store).addr(), hamt_before.0);
        assert_eq!(hamt.observe().unwrap(), hamt_before.1);

        match owner.project_descriptor(references[10]).unwrap() {
            ResidentDescriptorView::BinaryLease(descriptor) => {
                assert_eq!(descriptor.owner.accessible_bytes().len(), 1024);
                assert_eq!(descriptor.owner.retained_byte_charge(), 1024);
                assert_eq!(descriptor.generation, BinaryLeaseGeneration::Young);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[11]).unwrap() {
            ResidentDescriptorView::MatchContext(descriptor) => {
                assert_eq!(descriptor.source, binary);
                assert_eq!(descriptor.bit_position, 0);
                assert_eq!(descriptor.bit_end, 0);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[12]).unwrap() {
            ResidentDescriptorView::NativeRecord(descriptor) => {
                assert_eq!(descriptor.children.slots.as_ref(), [young, flat_map]);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }

        assert_eq!(report.roots_rewritten, 16);
        assert_eq!(report.interior_words_rewritten, 16);
        assert_eq!(report.direct_references_rewritten, 12);
        assert_eq!(report.cold_references_validated, 18);
        assert_eq!(report.region_set_allocations_live_before_swap, 2);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, 1);
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 13);
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 1);
        owner.close();
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.deallocations, 2);
        assert_eq!(snapshot.initialized_records_dropped, 26);
        assert_eq!(snapshot.close_terminalizations, 1);
    }

    #[test]
    fn b5_miri_binary_lease_scan_distinguishes_aliases_from_shared_payload() {
        let domain = Domain::new();
        let fixture = binary_graph_fixture(&domain);
        assert_eq!(Arc::strong_count(&fixture.payload), 3);

        let report = fixture.owner.scan_binary_vheap(&fixture.roots).unwrap();
        assert_eq!(
            report,
            B5BinaryVHeapScan {
                young_words: 128,
                old_words: 128,
                young_leases: 1,
                old_leases: 1,
            }
        );

        let young_binary = fixture
            .owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                fixture.young_binary_index,
                DirectKind::Boxed,
            )
            .unwrap();
        let young_bit_binary = fixture
            .owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                fixture.young_bit_binary_index,
                DirectKind::Boxed,
            )
            .unwrap();
        assert_eq!(
            fixture
                .owner
                .scan_binary_vheap(&[young_binary, young_bit_binary])
                .unwrap(),
            B5BinaryVHeapScan {
                young_words: 128,
                old_words: 0,
                young_leases: 1,
                old_leases: 0,
            },
            "two windows over one qualified lease charge once",
        );

        let inline = fixture
            .owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                fixture.young_inline_index,
                DirectKind::Boxed,
            )
            .unwrap();
        assert_eq!(
            fixture.owner.scan_binary_vheap(&[inline]).unwrap(),
            B5BinaryVHeapScan::default(),
            "an inline value through 512 bits has no binary lease charge",
        );

        let escaped = fixture
            .owner
            .scan_binary_vheap(&[external_word(1)])
            .expect_err("a support-only BinaryLease is not a BEAM term root");
        assert!(matches!(
            escaped,
            B5RelocationRejection::BinaryLeaseEscaped {
                location: RelocationWordLocation::Root(0)
            }
        ));

        let native_drops = Arc::new(AtomicUsize::new(0));
        let native = native_binary_lease(vec![0x5a; 1_024], Arc::clone(&native_drops));
        let native_descriptor = ResidentBinaryLeaseDescriptor::try_from_storage(
            BinaryLeaseGeneration::Young,
            BinaryStorage::native_resource(native.clone()),
        )
        .ok()
        .expect("an exact native-resource binary lease is admitted");
        assert_eq!(native_descriptor.retained_words(), 128);
        drop(native_descriptor);
        drop(native);
        assert_eq!(native_drops.load(Ordering::SeqCst), 1);
        fixture.owner.close();
        assert_eq!(Arc::strong_count(&fixture.payload), 1);
    }

    #[test]
    fn b5_binary_owner_lease_covers_every_storage_form_and_small_retention_law() {
        let domain = Domain::new();
        let ordinary: Arc<[u8]> = Arc::from(vec![0x11; 65]);
        let native_drops = Arc::new(AtomicUsize::new(0));
        let native = native_binary_lease(vec![0x22; 3], Arc::clone(&native_drops));

        let writable = writable_binary_storage(256, 512);
        let writable_alias = writable.clone();
        let writable_root = writable.refc_info().id;
        assert_eq!(writable.retained_byte_size(), 64);
        let sole_writable = writable_binary_storage(256, 512);
        let sole_writable_root = sole_writable.refc_info().id;
        assert_eq!(sole_writable.retained_byte_size(), 256);

        let repacked_root: Arc<[u8]> = Arc::from(vec![0x33; 1_024]);
        let repacked_root_id = repacked_root.as_ptr() as usize;
        let repacked = BinaryStorage::ordinary(Arc::clone(&repacked_root)).repacked(vec![0x44; 65]);

        let mut young = FreshDirectInput::empty();
        let ordinary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                520,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let native_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                24,
                2,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let writable_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                512,
                3,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let sole_writable_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                512,
                4,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let repacked_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                520,
                5,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let source_capacity = young.capacity;
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(binary_lease(
                        BinaryLeaseGeneration::Young,
                        Arc::clone(&ordinary),
                    )),
                    Some(native_resource_binary_descriptor(
                        BinaryLeaseGeneration::Young,
                        native.clone(),
                    )),
                    Some(binary_storage_lease(BinaryLeaseGeneration::Young, writable)),
                    Some(binary_storage_lease(
                        BinaryLeaseGeneration::Young,
                        sole_writable,
                    )),
                    Some(binary_storage_lease(BinaryLeaseGeneration::Young, repacked)),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 5,
            },
        )
        .expect("all real binary storage forms admit one exact owner lease");
        let roots = [
            ordinary_index,
            native_index,
            writable_index,
            sole_writable_index,
            repacked_index,
        ]
        .map(|index| {
            owner
                .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
                .unwrap()
        });

        drop(writable_alias);
        assert_eq!(
            owner.scan_binary_vheap(&roots).unwrap(),
            B5BinaryVHeapScan {
                young_words: 152,
                old_words: 0,
                young_leases: 5,
                old_leases: 0,
            },
            "each qualified lease keeps its mint-time retained-byte charge",
        );

        for (slot, expected_bits) in [(1, 520), (2, 24), (3, 512), (4, 512), (5, 520)] {
            let reference = owner
                .descriptor_reference(NonZeroU32::new(slot).unwrap())
                .unwrap();
            let ResidentDescriptorView::BinaryLease(descriptor) =
                owner.project_descriptor(reference).unwrap()
            else {
                panic!("every binary storage form must retain the lease descriptor family");
            };
            assert_eq!(descriptor.owner.accessible_bit_len(), Some(expected_bits));
            assert_eq!(descriptor.generation, BinaryLeaseGeneration::Young);
            match slot {
                1 => assert!(Arc::ptr_eq(
                    descriptor.owner.storage().ordinary_arc().unwrap(),
                    &ordinary,
                )),
                2 => assert!(
                    descriptor
                        .owner
                        .storage()
                        .native_resource_lease()
                        .unwrap()
                        .same_binary_lease(&native)
                ),
                3 => {
                    assert_eq!(descriptor.owner.storage().refc_info().id, writable_root);
                    assert_eq!(descriptor.owner.accessible_bytes(), &[0xa5; 64]);
                    assert_eq!(descriptor.owner.retained_byte_charge(), 64);
                }
                4 => {
                    assert_eq!(
                        descriptor.owner.storage().refc_info().id,
                        sole_writable_root
                    );
                    assert_eq!(descriptor.owner.accessible_bytes(), &[0xa5; 64]);
                    assert_eq!(descriptor.owner.retained_byte_charge(), 64);
                }
                5 => {
                    assert_eq!(descriptor.owner.storage().refc_info().id, repacked_root_id);
                    assert_eq!(descriptor.owner.accessible_bytes(), &[0x44; 65]);
                    assert_eq!(descriptor.owner.retained_byte_charge(), 1_024);
                }
                _ => unreachable!(),
            }
        }

        drop(repacked_root);
        let grown = owner
            .grow_stopped(
                roots.to_vec().into_boxed_slice(),
                B5Growth {
                    young_capacity: source_capacity + 3,
                    old_capacity: 2,
                    cold_capacity: 7,
                },
            )
            .ok()
            .expect("every immutable binary owner relocates together");
        let expected = B5BinaryVHeapScan {
            young_words: 152,
            old_words: 0,
            young_leases: 5,
            old_leases: 0,
        };
        assert_eq!(
            grown.owner.scan_binary_vheap(&grown.roots).unwrap(),
            expected
        );
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("every reachable immutable owner survives collection");
        assert_eq!(
            collected.owner.scan_binary_vheap(&collected.roots).unwrap(),
            expected
        );
        for (slot, expected_root, expected_charge) in [
            (3, writable_root, 64),
            (4, sole_writable_root, 64),
            (5, repacked_root_id, 1_024),
        ] {
            let reference = collected
                .owner
                .descriptor_reference(NonZeroU32::new(slot).unwrap())
                .unwrap();
            let ResidentDescriptorView::BinaryLease(descriptor) =
                collected.owner.project_descriptor(reference).unwrap()
            else {
                panic!("relocation must preserve every frozen owner lease");
            };
            assert_eq!(descriptor.owner.storage().refc_info().id, expected_root);
            assert_eq!(descriptor.owner.retained_byte_charge(), expected_charge);
        }
        collected.owner.close();
        assert_eq!(native_drops.load(Ordering::SeqCst), 0);
        drop(native);
        assert_eq!(native_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn b5_binary_owner_faults_retire_candidate_edges_and_preserve_sources() {
        let domain = Domain::new();
        for fault in [
            BuildFaultPoint::AfterDescriptorRecord(1),
            BuildFaultPoint::AfterDescriptorSlot(1),
            BuildFaultPoint::BeforePublication,
        ] {
            let writable = writable_binary_storage(256, 520);
            let root_id = writable.refc_info().id;
            let alias = writable.clone();
            reset_test_lifecycle();
            let rejection = RegionSetOwner::build_with_fault(
                &domain.lease,
                FreshB5Input {
                    young: FreshDirectInput::empty(),
                    old: FreshDirectInput::empty(),
                    resident_descriptors: vec![Some(binary_storage_lease(
                        BinaryLeaseGeneration::Young,
                        writable,
                    ))]
                    .into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 1,
                },
                fault,
            )
            .err()
            .expect("each build fault retires the transferred candidate owner");
            assert!(matches!(rejection, B5BuildRejection::Injected(observed) if observed == fault));
            assert_eq!(alias.refc_info().id, root_id);
            assert_eq!(&alias.as_slice()[..65], &[0xa5; 65]);
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocations, 1);
            assert_eq!(snapshot.deallocations, 1);
            assert_eq!(snapshot.initialized_records_dropped, 1);
            drop(alias);
        }

        let writable = writable_binary_storage(256, 520);
        let root_id = writable.refc_info().id;
        let alias = writable.clone();
        let repacked = writable.repacked(vec![0x61; 65]);
        let mut young = FreshDirectInput::empty();
        let index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                520,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(binary_storage_lease(
                    BinaryLeaseGeneration::Young,
                    repacked,
                ))]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let root = owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap();
        let roots = vec![root].into_boxed_slice();
        let roots_address = roots.as_ptr().addr();
        let before = owner_projection_state(&owner);
        reset_test_lifecycle();
        let B5RelocationFailure {
            owner,
            roots,
            rejection,
        } = owner
            .grow_stopped_with_fault(
                roots,
                B5Growth {
                    young_capacity: 8,
                    old_capacity: 0,
                    cold_capacity: 2,
                },
                RelocationFaultPoint::AfterDescriptorRecord(1),
            )
            .err()
            .expect("a cloned Repacked owner fault remains pre-swap");
        assert!(matches!(
            rejection,
            B5RelocationRejection::Injected(RelocationFaultPoint::AfterDescriptorRecord(1))
        ));
        assert_eq!(roots.as_ptr().addr(), roots_address);
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(alias.refc_info().id, root_id);
        assert_eq!(&alias.as_slice()[..65], &[0xa5; 65]);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 1);
        assert_eq!(snapshot.relocation_commits, 0);
        owner.close();
        drop(alias);
        drop(writable);
    }

    #[test]
    fn b5_repacked_roots_and_unreachable_writable_retire_exactly() {
        let domain = Domain::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let native = native_binary_lease(vec![0x52; 1_024], Arc::clone(&drops));
        let repacked_native =
            BinaryStorage::native_resource(native.clone()).repacked(vec![0x53; 65]);

        let writable = writable_binary_storage(256, 512);
        let writable_root = writable.refc_info().id;
        let nested_repacked = writable.repacked(vec![0x54; 65]).repacked(vec![0x55; 66]);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(binary_storage_lease(
                        BinaryLeaseGeneration::Young,
                        repacked_native,
                    )),
                    Some(binary_storage_lease(
                        BinaryLeaseGeneration::Young,
                        nested_repacked,
                    )),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();

        for (slot, expected_bytes, expected_charge) in
            [(1, &[0x53; 65][..], 1_024), (2, &[0x55; 66][..], 64)]
        {
            let reference = owner
                .descriptor_reference(NonZeroU32::new(slot).unwrap())
                .unwrap();
            let ResidentDescriptorView::BinaryLease(descriptor) =
                owner.project_descriptor(reference).unwrap()
            else {
                panic!("each Repacked root must retain its binary descriptor");
            };
            assert_eq!(descriptor.owner.accessible_bytes(), expected_bytes);
            assert_eq!(descriptor.owner.retained_byte_charge(), expected_charge);
            if slot == 1 {
                assert!(
                    descriptor
                        .owner
                        .storage()
                        .native_resource_lease()
                        .unwrap()
                        .same_binary_lease(&native)
                );
            } else {
                assert_eq!(descriptor.owner.root_identity(), writable_root);
            }
        }
        owner.close();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(native);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        drop(writable);

        let writable = writable_binary_storage(256, 520);
        let alias = writable.clone();
        assert_eq!(alias.refc_info().refcount, 2);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(binary_storage_lease(
                    BinaryLeaseGeneration::Young,
                    writable,
                ))]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 1,
            },
        )
        .unwrap();
        reset_test_lifecycle();
        let collected = owner
            .collect_stopped(Box::new([]))
            .ok()
            .expect("an unreachable binary owner retires during collection");
        assert_eq!(collected.report.reachable_descriptors, 0);
        assert_eq!(alias.refc_info().refcount, 1);
        assert_eq!(alias.as_slice()[..65], [0xa5; 65]);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, 1);
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 1);
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 1);
        collected.owner.close();
        drop(alias);
    }

    #[test]
    fn b5_native_binary_selectors_over_one_allocation_charge_separate_leases() {
        let domain = Domain::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let allocation = native_binary_allocation(vec![0x5a; 1_024], Arc::clone(&drops));
        let first = native_binary_lease_from_allocation(allocation.clone());
        let second = native_binary_lease_from_allocation(allocation);
        assert!(!first.same_binary_lease(&second));
        assert!(first.allocation().same_allocation(&second.allocation()));
        assert_eq!(first.allocation_strong_count(), 2);
        assert_eq!(second.allocation_strong_count(), 2);

        let mut young = FreshDirectInput::empty();
        let first_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                520,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let second_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::BitBinary,
                3,
                513,
                2,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let source_capacity = young.capacity;
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(native_resource_binary_descriptor(
                        BinaryLeaseGeneration::Young,
                        first.clone(),
                    )),
                    Some(native_resource_binary_descriptor(
                        BinaryLeaseGeneration::Young,
                        second.clone(),
                    )),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let roots = [first_index, second_index]
            .map(|index| {
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
                    .unwrap()
            })
            .into_iter()
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let expected = B5BinaryVHeapScan {
            young_words: 256,
            old_words: 0,
            young_leases: 2,
            old_leases: 0,
        };
        assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), expected);

        let success = owner
            .grow_stopped(
                roots,
                B5Growth {
                    young_capacity: source_capacity + 3,
                    old_capacity: 2,
                    cold_capacity: 3,
                },
            )
            .ok()
            .expect("two exact native leases relocate together");
        assert_eq!(
            success.owner.scan_binary_vheap(&success.roots).unwrap(),
            expected
        );
        for (slot, source) in [(1, &first), (2, &second)] {
            let reference = success
                .owner
                .descriptor_reference(NonZeroU32::new(slot).unwrap())
                .unwrap();
            let ResidentDescriptorView::BinaryLease(descriptor) =
                success.owner.project_descriptor(reference).unwrap()
            else {
                panic!("native lease slot must retain its exact descriptor family");
            };
            let relocated = descriptor
                .owner
                .storage()
                .native_resource_lease()
                .expect("native lease slot must retain its exact source family");
            assert!(relocated.same_binary_lease(source));
            assert!(relocated.allocation().same_allocation(&source.allocation()));
        }
        success.owner.close();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(first);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(second);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn b5_binary_lease_scan_rejects_inexact_generation_totals() {
        for generation in [BinaryLeaseGeneration::Young, BinaryLeaseGeneration::Old] {
            let mut visited = [0];
            let mut report = match generation {
                BinaryLeaseGeneration::Young => B5BinaryVHeapScan {
                    young_words: 1,
                    ..B5BinaryVHeapScan::default()
                },
                BinaryLeaseGeneration::Old => B5BinaryVHeapScan {
                    old_words: 1,
                    ..B5BinaryVHeapScan::default()
                },
            };
            let before = report;
            assert!(matches!(
                mark_reachable_binary_lease(
                    ValidatedBinaryLease {
                        slot_index: 0,
                        retained_words: usize::MAX,
                        generation,
                    },
                    &mut visited,
                    &mut report,
                ),
                Err(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                    generation: observed,
                }) if observed == generation,
            ));
            assert_eq!(report, before, "overflow must not publish a partial total");
        }
    }

    #[test]
    fn b5_miri_binary_match_context_only_root_retains_exact_lease() {
        let domain = Domain::new();
        let fixture = binary_graph_fixture(&domain);
        let report = fixture
            .owner
            .scan_binary_vheap(&[external_word(3)])
            .unwrap();
        assert_eq!(
            report,
            B5BinaryVHeapScan {
                young_words: 128,
                old_words: 0,
                young_leases: 1,
                old_leases: 0,
            },
            "the typed cursor source edge keeps its sole lease visible",
        );
        fixture.owner.close();
    }

    #[test]
    fn b5_binary_scanners_reject_stale_windows_and_invalid_cursors() {
        let domain = Domain::new();
        let scan_window = |bit_start, bit_len, generation| {
            let mut young = FreshDirectInput::empty();
            let binary_index = append_direct_object(
                &mut young,
                leased_binary_words(ObjectKind::Binary, bit_start, bit_len, 1, generation),
            );
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young,
                    old: FreshDirectInput::empty(),
                    resident_descriptors: vec![Some(binary_lease(
                        BinaryLeaseGeneration::Young,
                        Arc::from(vec![0x5a; 65]),
                    ))]
                    .into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 1,
                },
            )
            .unwrap();
            let root = owner
                .direct_execution_word_for_test(DirectSpace::Young, binary_index, DirectKind::Boxed)
                .unwrap();
            let rejection = owner
                .scan_binary_vheap(&[root])
                .expect_err("the malformed window must be rejected");
            owner.close();
            rejection
        };

        assert!(matches!(
            scan_window(
                0,
                520,
                DescriptorSlotGeneration::INITIAL.successor().unwrap(),
            ),
            B5RelocationRejection::Source(B5ProjectionRejection::DescriptorPayload(
                DescriptorPayloadRejection::BinaryWindow(
                    BinaryWindowPayloadRejection::LeaseSlotGeneration
                )
            ))
        ));
        assert!(matches!(
            scan_window(8, 520, DescriptorSlotGeneration::INITIAL),
            B5RelocationRejection::Source(B5ProjectionRejection::DescriptorPayload(
                DescriptorPayloadRejection::BinaryWindow(
                    BinaryWindowPayloadRejection::WindowOutsideLease
                )
            ))
        ));
        assert!(matches!(
            scan_window(0, 512, DescriptorSlotGeneration::INITIAL),
            B5RelocationRejection::Source(B5ProjectionRejection::DescriptorPayload(
                DescriptorPayloadRejection::BinaryWindow(
                    BinaryWindowPayloadRejection::SmallLeaseMustBeForcedWhole
                )
            ))
        ));

        let mut young = FreshDirectInput::empty();
        let binary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                520,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(binary_lease(
                        BinaryLeaseGeneration::Young,
                        Arc::from(vec![0x5a; 65]),
                    )),
                    Some(ResidentDescriptorInput::MatchContext(
                        ResidentMatchContextDescriptor::new(nil_word(), 0, 521).unwrap(),
                    )),
                ]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let binary = owner
            .direct_execution_word_for_test(DirectSpace::Young, binary_index, DirectKind::Boxed)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, binary)
            .unwrap();
        assert!(matches!(
            owner.scan_binary_vheap(&[external_word(2)]),
            Err(B5RelocationRejection::Source(
                B5ProjectionRejection::DescriptorPayload(DescriptorPayloadRejection::MatchContext(
                    MatchContextPayloadRejection::EndOutsideSource
                ))
            ))
        ));
        owner.close();
    }

    #[test]
    fn b5_binary_threshold_keeps_inline_values_and_exact_forced_owners_distinct() {
        let domain = Domain::new();
        let ordinary: Arc<[u8]> = Arc::from(vec![0x5a; 64]);
        let ordinary_id = ordinary.as_ptr() as usize;
        let failure = ResidentBinaryLeaseDescriptor::try_from_storage(
            BinaryLeaseGeneration::Young,
            BinaryStorage::ordinary(ordinary),
        )
        .err()
        .expect("a right-sized small ordinary owner must stay inline");
        assert_eq!(
            failure.rejection,
            BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner
        );
        assert_eq!(failure.storage.refc_info().id, ordinary_id);

        for bit_len in [0_u64, 1, 511, 512, 513] {
            let kind = if bit_len.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            };

            if bit_len <= BINARY_INLINE_BITS_LIMIT {
                let inline_words = vec![0; bit_len.div_ceil(64) as usize];
                let mut inline = FreshDirectInput::empty();
                let inline_index = append_direct_object(
                    &mut inline,
                    inline_binary_words(kind, bit_len, &inline_words),
                );
                let inline_owner = RegionSetOwner::build(
                    &domain.lease,
                    FreshB5Input {
                        young: inline,
                        old: FreshDirectInput::empty(),
                        resident_descriptors: Box::new([]),
                        hamt_descriptors: Box::new([]),
                        descriptor_capacity: 0,
                    },
                )
                .expect("an ordinary value through the threshold stays inline");
                let inline_root = inline_owner
                    .direct_execution_word_for_test(
                        DirectSpace::Young,
                        inline_index,
                        DirectKind::Boxed,
                    )
                    .unwrap();
                assert_eq!(
                    inline_owner.scan_binary_vheap(&[inline_root]).unwrap(),
                    B5BinaryVHeapScan::default(),
                );
                inline_owner.close();
            }

            let capacity = bit_len.div_ceil(8) as usize;
            let writable = writable_binary_storage(capacity, bit_len);
            let retained_words = writable.retained_byte_size() / BEAM_WORD_BYTES;
            let mut leased = FreshDirectInput::empty();
            let leased_index = append_direct_object(
                &mut leased,
                leased_binary_words(kind, 0, bit_len, 1, DescriptorSlotGeneration::INITIAL),
            );
            let leased_owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: leased,
                    old: FreshDirectInput::empty(),
                    resident_descriptors: vec![Some(binary_storage_lease(
                        BinaryLeaseGeneration::Young,
                        writable,
                    ))]
                    .into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 1,
                },
            )
            .expect("a forced retained owner may keep its exact small whole value");
            let leased_root = leased_owner
                .direct_execution_word_for_test(DirectSpace::Young, leased_index, DirectKind::Boxed)
                .unwrap();
            assert_eq!(
                leased_owner.scan_binary_vheap(&[leased_root]).unwrap(),
                B5BinaryVHeapScan {
                    young_words: retained_words,
                    old_words: 0,
                    young_leases: 1,
                    old_leases: 0,
                },
            );
            let reference = leased_owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap();
            let ResidentDescriptorView::BinaryLease(descriptor) =
                leased_owner.project_descriptor(reference).unwrap()
            else {
                panic!("the forced whole value must keep its binary owner");
            };
            assert_eq!(descriptor.owner.accessible_bit_len(), Some(bit_len));
            assert_eq!(
                descriptor.owner.accessible_bytes().len(),
                bit_len.div_ceil(8) as usize
            );
            leased_owner.close();
        }

        for (storage, expected_charge) in [
            (BinaryStorage::writable(256), 256),
            (writable_binary_storage(256, 0), 0),
        ] {
            let mut young = FreshDirectInput::empty();
            let index = append_direct_object(
                &mut young,
                leased_binary_words(
                    ObjectKind::Binary,
                    0,
                    0,
                    1,
                    DescriptorSlotGeneration::INITIAL,
                ),
            );
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young,
                    old: FreshDirectInput::empty(),
                    resident_descriptors: vec![Some(binary_storage_lease(
                        BinaryLeaseGeneration::Young,
                        storage,
                    ))]
                    .into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 1,
                },
            )
            .expect("each exact empty writable state admits its whole value");
            let root = owner
                .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
                .unwrap();
            assert_eq!(
                owner.scan_binary_vheap(&[root]).unwrap(),
                B5BinaryVHeapScan {
                    young_words: expected_charge / BEAM_WORD_BYTES,
                    old_words: 0,
                    young_leases: 1,
                    old_leases: 0,
                }
            );
            let grown = owner
                .grow_stopped(
                    vec![root].into_boxed_slice(),
                    B5Growth {
                        young_capacity: 8,
                        old_capacity: 0,
                        cold_capacity: 2,
                    },
                )
                .ok()
                .expect("each empty writable state grows with its captured charge");
            let collected = grown
                .owner
                .collect_stopped(grown.roots)
                .ok()
                .expect("each empty writable state survives collection");
            let reference = collected
                .owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap();
            let ResidentDescriptorView::BinaryLease(descriptor) =
                collected.owner.project_descriptor(reference).unwrap()
            else {
                panic!("the empty owner must retain its descriptor family");
            };
            assert!(descriptor.owner.accessible_bytes().is_empty());
            assert_eq!(descriptor.owner.accessible_bit_len(), Some(0));
            assert_eq!(descriptor.owner.retained_byte_charge(), expected_charge);
            collected.owner.close();
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let native = native_binary_lease(vec![0x5a; 65], Arc::clone(&drops));
        let mut young = FreshDirectInput::empty();
        let derived_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                8,
                512,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    native.clone(),
                ))]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 1,
            },
        )
        .unwrap();
        let derived = owner
            .direct_execution_word_for_test(DirectSpace::Young, derived_index, DirectKind::Boxed)
            .unwrap();
        assert!(matches!(
            owner.scan_binary_vheap(&[derived]),
            Err(B5RelocationRejection::Source(
                B5ProjectionRejection::DescriptorPayload(DescriptorPayloadRejection::BinaryWindow(
                    BinaryWindowPayloadRejection::SmallLeaseMustBeForcedWhole
                ))
            ))
        ));
        owner.close();

        for (bit_start, bit_len) in [(1_u64, 23_u64), (0, 16)] {
            let native = native_binary_lease(vec![0x5a; 3], Arc::clone(&drops));
            let mut young = FreshDirectInput::empty();
            let index = append_direct_object(
                &mut young,
                leased_binary_words(
                    if bit_len.is_multiple_of(8) {
                        ObjectKind::Binary
                    } else {
                        ObjectKind::BitBinary
                    },
                    bit_start,
                    bit_len,
                    1,
                    DescriptorSlotGeneration::INITIAL,
                ),
            );
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young,
                    old: FreshDirectInput::empty(),
                    resident_descriptors: vec![Some(native_resource_binary_descriptor(
                        BinaryLeaseGeneration::Young,
                        native,
                    ))]
                    .into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 1,
                },
            )
            .unwrap();
            let root = owner
                .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
                .unwrap();
            let rejection = owner
                .scan_binary_vheap(&[root])
                .expect_err("a small derived native window must stay inline");
            assert!(matches!(
                rejection,
                B5RelocationRejection::Source(B5ProjectionRejection::DescriptorPayload(
                    DescriptorPayloadRejection::BinaryWindow(
                        BinaryWindowPayloadRejection::SmallLeaseMustBeForcedWhole
                    )
                ))
            ));
            owner.close();
        }
        drop(native);
        assert_eq!(drops.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn b5_miri_binary_relocation_and_fault_rollback_preserve_lease_authority() {
        let domain = Domain::new();
        let fixture = binary_graph_fixture(&domain);
        let before = owner_projection_state(&fixture.owner);
        let original_roots = fixture.roots.clone();
        let original_roots_address = fixture.roots.as_ptr().addr();
        assert_eq!(Arc::strong_count(&fixture.payload), 3);
        reset_test_lifecycle();

        let B5RelocationFailure {
            owner,
            roots,
            rejection,
        } = fixture
            .owner
            .grow_stopped_with_fault(
                fixture.roots,
                B5Growth {
                    young_capacity: 27,
                    old_capacity: 12,
                    cold_capacity: 9,
                },
                RelocationFaultPoint::AfterDescriptorPayloadClone(1),
            )
            .err()
            .expect("a cloned candidate lease remains pre-swap fallible");
        assert!(matches!(
            rejection,
            B5RelocationRejection::Injected(RelocationFaultPoint::AfterDescriptorPayloadClone(1))
        ));
        assert_eq!(roots, original_roots);
        assert_eq!(roots.as_ptr().addr(), original_roots_address);
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(Arc::strong_count(&fixture.payload), 3);
        let fault_snapshot = test_lifecycle();
        assert_eq!(fault_snapshot.allocations, 1);
        assert_eq!(fault_snapshot.deallocations, 1);
        assert_eq!(fault_snapshot.initialized_records_dropped, 0);
        assert_eq!(fault_snapshot.relocation_commits, 0);

        let source_lease = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        reset_test_lifecycle();
        let success = owner
            .grow_stopped(
                roots,
                B5Growth {
                    young_capacity: 27,
                    old_capacity: 12,
                    cold_capacity: 9,
                },
            )
            .unwrap_or_else(|_| panic!("the validated binary graph commits atomically"));
        assert_eq!(Arc::strong_count(&fixture.payload), 3);
        assert_ne!(success.roots.as_ptr().addr(), original_roots_address);
        assert_eq!(
            success
                .owner
                .scan_binary_vheap(&success.roots)
                .unwrap()
                .young_words,
            128
        );
        assert_eq!(
            success
                .owner
                .scan_binary_vheap(&success.roots)
                .unwrap()
                .old_words,
            128
        );
        match success.owner.project_descriptor(source_lease).unwrap() {
            ResidentDescriptorView::BinaryLease(descriptor) => {
                let bytes = descriptor
                    .owner
                    .storage()
                    .ordinary_arc()
                    .expect("ordinary fixture must retain ordinary binary storage");
                assert!(Arc::ptr_eq(bytes, &fixture.payload));
                assert_eq!(descriptor.generation, BinaryLeaseGeneration::Young);
            }
            _ => panic!("qualified source lease must keep its typed slot identity"),
        }
        let success_snapshot = test_lifecycle();
        assert_eq!(success_snapshot.allocations, 1);
        assert_eq!(success_snapshot.deallocations, 1);
        assert_eq!(success_snapshot.initialized_records_dropped, 4);
        assert_eq!(success_snapshot.relocation_commits, 1);
        success.owner.close();
        assert_eq!(Arc::strong_count(&fixture.payload), 1);
    }

    #[test]
    fn b5_miri_native_resource_binary_rollback_commit_and_drop_are_exact() {
        let domain = Domain::new();
        for fault in [
            RelocationFaultPoint::AfterDescriptorPayloadClone(1),
            RelocationFaultPoint::AfterDescriptorRecord(1),
            RelocationFaultPoint::BeforeSwap,
        ] {
            let fixture = native_binary_graph_fixture(&domain);
            let before = owner_projection_state(&fixture.owner);
            let original_roots = fixture.roots.clone();
            let original_roots_address = fixture.roots.as_ptr().addr();
            let source_strong_count = fixture.lease.strong_count();
            assert_eq!(source_strong_count, 2);
            reset_test_lifecycle();

            let B5RelocationFailure {
                owner,
                roots,
                rejection,
            } = fixture
                .owner
                .grow_stopped_with_fault(
                    fixture.roots,
                    B5Growth {
                        young_capacity: 18,
                        old_capacity: 2,
                        cold_capacity: 5,
                    },
                    fault,
                )
                .err()
                .expect("every native lease fault remains pre-swap");
            assert!(matches!(
                rejection,
                B5RelocationRejection::Injected(observed) if observed == fault
            ));
            assert_eq!(roots, original_roots);
            assert_eq!(roots.as_ptr().addr(), original_roots_address);
            assert_eq!(owner_projection_state(&owner), before);
            assert_eq!(fixture.lease.strong_count(), source_strong_count);
            assert_eq!(fixture.allocation_drops.load(Ordering::SeqCst), 0);
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocations, 1);
            assert_eq!(snapshot.deallocations, 1);
            assert_eq!(snapshot.relocation_commits, 0);

            owner.close();
            assert_eq!(fixture.lease.strong_count(), 1);
            drop(fixture.lease);
            assert_eq!(fixture.allocation_drops.load(Ordering::SeqCst), 1);
        }

        let fixture = native_binary_graph_fixture(&domain);
        let original_roots_address = fixture.roots.as_ptr().addr();
        let source_reference = fixture
            .owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        reset_test_lifecycle();
        let success = fixture
            .owner
            .grow_stopped(
                fixture.roots,
                B5Growth {
                    young_capacity: 18,
                    old_capacity: 2,
                    cold_capacity: 5,
                },
            )
            .ok()
            .expect("the exact native binary graph commits atomically");
        assert_ne!(success.roots.as_ptr().addr(), original_roots_address);
        assert_eq!(
            success.owner.scan_binary_vheap(&success.roots).unwrap(),
            B5BinaryVHeapScan {
                young_words: 128,
                old_words: 0,
                young_leases: 1,
                old_leases: 0,
            }
        );
        match success.owner.project_descriptor(source_reference).unwrap() {
            ResidentDescriptorView::BinaryLease(descriptor) => {
                let relocated = descriptor
                    .owner
                    .storage()
                    .native_resource_lease()
                    .expect("native fixture must retain native-resource storage");
                assert!(relocated.same_binary_lease(&fixture.lease));
                assert!(
                    relocated
                        .allocation()
                        .same_allocation(&fixture.lease.allocation())
                );
                assert_eq!(descriptor.generation, BinaryLeaseGeneration::Young);
            }
            _ => panic!("qualified native lease must keep its typed slot identity"),
        }
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 2);
        assert_eq!(snapshot.relocation_commits, 1);
        assert_eq!(fixture.allocation_drops.load(Ordering::SeqCst), 0);
        success.owner.close();
        assert_eq!(fixture.lease.strong_count(), 1);
        drop(fixture.lease);
        assert_eq!(fixture.allocation_drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn b5_growth_preserves_three_clocks_and_rejects_stale_descriptor_references() {
        let domain = Domain::new();
        let (owner, roots) = relocation_fixture(&domain);
        let reference = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let success = owner
            .grow_stopped(roots, RELOCATION_GROWTH)
            .ok()
            .expect("the admitted graph grows successfully");
        let owner = success.owner;
        assert!(matches!(
            owner.project_descriptor(reference).unwrap(),
            ResidentDescriptorView::FlatMap(_)
        ));

        let foreign_owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let foreign_reference = foreign_owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let stale_owner = DescriptorReference {
            owner_generation: foreign_reference.owner_generation,
            ..reference
        };
        assert!(matches!(
            owner.project_descriptor(stale_owner),
            Err(B5ProjectionRejection::OwnerGenerationMismatch { .. })
        ));

        let stale_scope = DescriptorReference {
            scope_epoch: foreign_reference.scope_epoch,
            ..reference
        };
        assert!(matches!(
            owner.project_descriptor(stale_scope),
            Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
        ));

        let stale_slot = DescriptorReference {
            generation: reference.generation.successor().unwrap(),
            ..reference
        };
        assert!(matches!(
            owner.project_descriptor(stale_slot),
            Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
        ));
        foreign_owner.close();
        owner.close();
    }

    #[test]
    fn b5_empty_first_growth_preserves_zero_live_lengths_and_canonical_spare_capacity() {
        let domain = Domain::new();
        let owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
        let identity = owner.owner_identity().unwrap();
        let roots = vec![nil_word(), ExecutionWord::small(8).unwrap()].into_boxed_slice();
        let first_growth = B5Growth {
            young_capacity: 3,
            old_capacity: 2,
            cold_capacity: 1,
        };
        let first = owner
            .grow_stopped(roots, first_growth)
            .ok()
            .expect("header-only storage grows successfully");
        assert_eq!(first.owner.owner_identity().unwrap(), identity);
        assert_eq!(
            first.roots.as_ref(),
            [nil_word(), ExecutionWord::small(8).unwrap()]
        );
        assert_eq!(first.report.previous, CanonicalDescriptor::default());
        assert_eq!(
            first.report.replacement,
            CanonicalDescriptor {
                young_len: 0,
                young_capacity: 3,
                old_len: 0,
                old_capacity: 2,
                cold_len: 0,
                cold_capacity: 1,
            }
        );

        let second_growth = B5Growth {
            young_capacity: 6,
            old_capacity: 5,
            cold_capacity: 4,
        };
        let second = first
            .owner
            .grow_stopped(first.roots, second_growth)
            .ok()
            .expect("empty live prefixes grow again successfully");
        let source = LiveB5Source::open(&second.owner).unwrap();
        assert_eq!(source.descriptor.young_len, 0);
        assert_eq!(source.descriptor.old_len, 0);
        assert_eq!(source.descriptor.cold_len, 0);
        assert_eq!(source.descriptor.young_capacity, 6);
        assert_eq!(source.descriptor.old_capacity, 5);
        assert_eq!(source.descriptor.cold_capacity, 4);
        for index in 0..source.descriptor.young_capacity {
            assert_eq!(
                source.start(DirectSpace::Young, index).unwrap(),
                DirectStartShape::Vacant
            );
            assert!(matches!(
                source
                    .word(DirectSpace::Young, index)
                    .unwrap()
                    .decode_control(),
                Ok(ObjectStorageControl::Uninitialized)
            ));
        }
        for index in 0..source.descriptor.old_capacity {
            assert_eq!(
                source.start(DirectSpace::Old, index).unwrap(),
                DirectStartShape::Vacant
            );
            assert!(matches!(
                source
                    .word(DirectSpace::Old, index)
                    .unwrap()
                    .decode_control(),
                Ok(ObjectStorageControl::Uninitialized)
            ));
        }
        drop(source);
        second.owner.close();
    }

    #[test]
    fn b5_growth_rejects_shrink_noop_and_capacity_overflow_without_mutating_source() {
        let domain = Domain::new();
        let cases = [
            (
                B5Growth {
                    young_capacity: 5,
                    old_capacity: 7,
                    cold_capacity: 5,
                },
                "young shrink",
            ),
            (
                B5Growth {
                    young_capacity: 9,
                    old_capacity: 3,
                    cold_capacity: 5,
                },
                "old shrink",
            ),
            (
                B5Growth {
                    young_capacity: 9,
                    old_capacity: 7,
                    cold_capacity: 2,
                },
                "cold shrink",
            ),
            (
                B5Growth {
                    young_capacity: 6,
                    old_capacity: 4,
                    cold_capacity: 3,
                },
                "noop",
            ),
            (
                B5Growth {
                    young_capacity: usize::MAX,
                    old_capacity: 4,
                    cold_capacity: 3,
                },
                "overflow",
            ),
        ];
        for (growth, expected) in cases {
            let (owner, roots) = relocation_fixture(&domain);
            let before = owner_projection_state(&owner);
            let original_roots_address = roots.as_ptr().addr();
            let original_roots = roots.clone();
            reset_test_lifecycle();
            let failure = owner
                .grow_stopped(roots, growth)
                .err()
                .expect("invalid growth cannot publish");
            match (expected, &failure.rejection) {
                (
                    "young shrink",
                    B5RelocationRejection::CapacityShrink {
                        section: RelocationSection::Young,
                        current: 6,
                        requested: 5,
                    },
                )
                | (
                    "old shrink",
                    B5RelocationRejection::CapacityShrink {
                        section: RelocationSection::Old,
                        current: 4,
                        requested: 3,
                    },
                )
                | (
                    "cold shrink",
                    B5RelocationRejection::CapacityShrink {
                        section: RelocationSection::Cold,
                        current: 3,
                        requested: 2,
                    },
                )
                | ("noop", B5RelocationRejection::NoCapacityGrowth)
                | (
                    "overflow",
                    B5RelocationRejection::Build(B5BuildRejection::InvalidAllocationLayout),
                ) => {}
                _ => panic!("unexpected {expected} growth rejection"),
            }
            assert_eq!(failure.roots, original_roots);
            assert_eq!(failure.roots.as_ptr().addr(), original_roots_address);
            assert_eq!(owner_projection_state(&failure.owner), before);
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocation_attempts, 0);
            assert_eq!(snapshot.allocations, 0);
            assert_eq!(snapshot.deallocations, 0);
            assert_eq!(snapshot.relocation_attempts, 1);
            assert_eq!(snapshot.relocation_commits, 0);
            failure.owner.close();
        }
    }

    #[test]
    fn b5_growth_rejects_unqualified_roots_children_tails_and_unscanned_families() {
        let domain = Domain::new();
        let mut foreign_word = 0_u64;
        assert_relocated_root_rejection(
            &domain,
            |_| ExecutionWord::direct(NonNull::from(&mut foreign_word), DirectKind::Boxed).unwrap(),
            |rejection| {
                matches!(
                    rejection,
                    B5RelocationRejection::DirectOutsideOwner {
                        location: RelocationWordLocation::Root(0)
                    }
                )
            },
        );
        assert_relocated_root_rejection(
            &domain,
            |owner| {
                owner
                    .direct_address_word_for_test(DirectSpace::Young, 1, DirectKind::Boxed)
                    .unwrap()
            },
            |rejection| {
                matches!(
                    rejection,
                    B5RelocationRejection::DirectNotExactStart {
                        location: RelocationWordLocation::Root(0)
                    }
                )
            },
        );
        assert_relocated_root_rejection(
            &domain,
            |owner| {
                owner
                    .direct_address_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
                    .unwrap()
            },
            |rejection| {
                matches!(
                    rejection,
                    B5RelocationRejection::DirectShapeMismatch {
                        location: RelocationWordLocation::Root(0)
                    }
                )
            },
        );
        assert_relocated_root_rejection(
            &domain,
            |_| ExecutionWord::external(ExternalKind::Boxed, 3, 0).unwrap(),
            |rejection| {
                matches!(
                    rejection,
                    B5RelocationRejection::ExternalSlotOutOfBounds {
                        location: RelocationWordLocation::Root(0)
                    }
                )
            },
        );
        assert_relocated_root_rejection(
            &domain,
            |_| ExecutionWord::external(ExternalKind::Boxed, 1, 1).unwrap(),
            |rejection| {
                matches!(
                    rejection,
                    B5RelocationRejection::ExternalOffsetNotRoot {
                        location: RelocationWordLocation::Root(0),
                        offset: 1
                    }
                )
            },
        );
        assert_relocated_root_rejection(
            &domain,
            |_| ExecutionWord::external(ExternalKind::Cons, 1, 0).unwrap(),
            |rejection| {
                matches!(
                    rejection,
                    B5RelocationRejection::ExternalShapeMismatch {
                        location: RelocationWordLocation::Root(0)
                    }
                )
            },
        );

        let (mut child_owner, child_roots) = relocation_fixture(&domain);
        child_owner
            .overwrite_descriptor_child_for_test(
                NonZeroU32::new(1).unwrap(),
                0,
                ExecutionWord::external(ExternalKind::Boxed, 1, 1).unwrap(),
            )
            .unwrap();
        let child_before = owner_projection_state(&child_owner);
        let child_failure = child_owner
            .grow_stopped(child_roots, RELOCATION_GROWTH)
            .err()
            .expect("an unqualified descriptor child cannot publish");
        assert!(matches!(
            child_failure.rejection,
            B5RelocationRejection::ExternalOffsetNotRoot {
                location: RelocationWordLocation::DescriptorChild {
                    one_based_slot,
                    index: 0
                },
                offset: 1,
            } if one_based_slot == NonZeroU32::new(1).unwrap()
        ));
        assert_eq!(owner_projection_state(&child_failure.owner), child_before);
        child_failure.owner.close();

        let (mut tail_owner, tail_roots) = relocation_fixture(&domain);
        tail_owner
            .overwrite_direct_tail_for_test(
                DirectSpace::Young,
                4,
                ObjectStorageWord::execution(nil_word()),
            )
            .unwrap();
        let tail_before = owner_projection_state(&tail_owner);
        let tail_failure = tail_owner
            .grow_stopped(tail_roots, RELOCATION_GROWTH)
            .err()
            .expect("a noncanonical reserved tail cannot publish");
        assert!(matches!(
            tail_failure.rejection,
            B5RelocationRejection::NoncanonicalDirectTail {
                space: DirectSpace::Young,
                index: 4,
            }
        ));
        assert_eq!(owner_projection_state(&tail_failure.owner), tail_before);
        tail_failure.owner.close();

        let unsupported_input = FreshB5Input {
            young: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(ObjectKind::Float, 1).unwrap(),
                    ObjectStorageWord::execution(nil_word()),
                ]
                .into_boxed_slice(),
                starts: vec![DirectStartShape::Boxed, DirectStartShape::Interior]
                    .into_boxed_slice(),
                capacity: 3,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        };
        let unsupported_owner = RegionSetOwner::build(&domain.lease, unsupported_input).unwrap();
        let unsupported_before = owner_projection_state(&unsupported_owner);
        let unsupported_failure = unsupported_owner
            .grow_stopped(
                Box::new([]),
                B5Growth {
                    young_capacity: 4,
                    old_capacity: 0,
                    cold_capacity: 0,
                },
            )
            .err()
            .expect("a family without an exact scanner cannot relocate");
        assert!(matches!(
            unsupported_failure.rejection,
            B5RelocationRejection::DirectFamilyRequiresDescriptor {
                space: DirectSpace::Young,
                index: 0,
                family: MigrationTermFamily::Float,
                descriptor: DescriptorRecordKind::ResidentFloat,
            }
        ));
        assert_eq!(
            owner_projection_state(&unsupported_failure.owner),
            unsupported_before
        );
        unsupported_failure.owner.close();
    }

    #[test]
    fn b5_direct_scanner_rejects_every_descriptor_family_typed() {
        let domain = Domain::new();
        let input_for = |kind| FreshB5Input {
            young: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(kind, 1).unwrap(),
                    ObjectStorageWord::execution(nil_word()),
                ]
                .into_boxed_slice(),
                starts: vec![DirectStartShape::Boxed, DirectStartShape::Interior]
                    .into_boxed_slice(),
                capacity: 2,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        };
        let growth = B5Growth {
            young_capacity: 3,
            old_capacity: 0,
            cold_capacity: 0,
        };

        for (kind, family, descriptor) in [
            (
                ObjectKind::BigInt,
                MigrationTermFamily::BigInt,
                DescriptorRecordKind::ResidentBigInt,
            ),
            (
                ObjectKind::Float,
                MigrationTermFamily::Float,
                DescriptorRecordKind::ResidentFloat,
            ),
            (
                ObjectKind::Ref,
                MigrationTermFamily::Ref,
                DescriptorRecordKind::ResidentRef,
            ),
            (
                ObjectKind::MagicRef,
                MigrationTermFamily::MagicRef,
                DescriptorRecordKind::ResidentMagicRef,
            ),
            (
                ObjectKind::Fun,
                MigrationTermFamily::Fun,
                DescriptorRecordKind::ResidentFun,
            ),
            (
                ObjectKind::Port,
                MigrationTermFamily::Port,
                DescriptorRecordKind::ResidentPort,
            ),
            (
                ObjectKind::Resource,
                MigrationTermFamily::Resource,
                DescriptorRecordKind::ResidentResource,
            ),
            (
                ObjectKind::Pid,
                MigrationTermFamily::Pid,
                DescriptorRecordKind::ResidentPid,
            ),
            (
                ObjectKind::FlatMap,
                MigrationTermFamily::FlatMap,
                DescriptorRecordKind::ResidentFlatMap,
            ),
            (
                ObjectKind::HamtMap,
                MigrationTermFamily::HamtMap,
                DescriptorRecordKind::ResidentFlatMap,
            ),
            (
                ObjectKind::MatchContext,
                MigrationTermFamily::MatchContext,
                DescriptorRecordKind::ResidentMatchContext,
            ),
            (
                ObjectKind::NativeRecord,
                MigrationTermFamily::NativeRecord,
                DescriptorRecordKind::ResidentNativeRecord,
            ),
        ] {
            let owner = RegionSetOwner::build(&domain.lease, input_for(kind)).unwrap();
            let before = owner_projection_state(&owner);
            let failure = owner
                .grow_stopped(Box::new([]), growth)
                .err()
                .expect("a descriptor family cannot remain in direct storage");
            match failure.rejection {
                B5RelocationRejection::DirectFamilyRequiresDescriptor {
                    space,
                    index,
                    family: observed_family,
                    descriptor: observed_descriptor,
                } => {
                    assert_eq!(space, DirectSpace::Young);
                    assert_eq!(index, 0);
                    assert_eq!(observed_family, family);
                    assert_eq!(observed_descriptor, descriptor);
                }
                rejection => panic!("unexpected typed rejection: {rejection:?}"),
            }
            assert_eq!(owner_projection_state(&failure.owner), before);
            failure.owner.close();
        }
    }

    #[test]
    fn b5_miri_growth_fault_matrix_preserves_original_authority_and_roots() {
        let domain = Domain::new();
        let mut faults = vec![
            RelocationFaultPoint::BeforePlanning,
            RelocationFaultPoint::BeforeAllocation,
            RelocationFaultPoint::AfterHeader,
            RelocationFaultPoint::AfterDescriptor,
        ];
        faults.extend((1..=9).map(RelocationFaultPoint::AfterYoungWord));
        faults.extend((1..=3).map(RelocationFaultPoint::AfterYoungStartByte));
        faults.extend((1..=7).map(RelocationFaultPoint::AfterOldWord));
        faults.extend((1..=2).map(RelocationFaultPoint::AfterOldStartByte));
        faults.push(RelocationFaultPoint::BeforeRootAllocation);
        faults.extend((1..=6).map(RelocationFaultPoint::AfterRootRewrite));
        faults.push(RelocationFaultPoint::BeforeDescriptorAllocation(1));
        faults.extend((1..=4).map(
            |completed| RelocationFaultPoint::AfterDescriptorChildRewrite {
                one_based_slot: 1,
                completed,
            },
        ));
        faults.push(RelocationFaultPoint::AfterDescriptorPayloadClone(1));
        faults.push(RelocationFaultPoint::AfterDescriptorRecord(1));
        faults.push(RelocationFaultPoint::AfterDescriptorSlot(1));
        faults.push(RelocationFaultPoint::BeforeDescriptorAllocation(2));
        faults.extend((1..=2).map(
            |completed| RelocationFaultPoint::AfterDescriptorChildRewrite {
                one_based_slot: 2,
                completed,
            },
        ));
        faults.push(RelocationFaultPoint::AfterDescriptorPayloadClone(2));
        faults.push(RelocationFaultPoint::AfterDescriptorRecord(2));
        faults.push(RelocationFaultPoint::AfterDescriptorSlot(2));
        faults.push(RelocationFaultPoint::BeforeSwap);

        for fault in faults {
            let (owner, roots) = relocation_fixture(&domain);
            let before = owner_projection_state(&owner);
            let original_roots_address = roots.as_ptr().addr();
            let original_roots = roots.clone();
            reset_test_lifecycle();
            let B5RelocationFailure {
                owner,
                roots,
                rejection,
            } = owner
                .grow_stopped_with_fault(roots, RELOCATION_GROWTH, fault)
                .err()
                .expect("every injected boundary remains before publication");
            assert!(matches!(
                rejection,
                B5RelocationRejection::Injected(actual) if actual == fault
            ));
            assert_eq!(roots, original_roots);
            assert_eq!(roots.as_ptr().addr(), original_roots_address);
            assert_eq!(owner_projection_state(&owner), before);

            let no_candidate = matches!(
                fault,
                RelocationFaultPoint::BeforePlanning | RelocationFaultPoint::BeforeAllocation
            );
            let expected_record_drops = match fault {
                RelocationFaultPoint::AfterDescriptorRecord(1)
                | RelocationFaultPoint::AfterDescriptorSlot(1)
                | RelocationFaultPoint::BeforeDescriptorAllocation(2)
                | RelocationFaultPoint::AfterDescriptorPayloadClone(2)
                | RelocationFaultPoint::AfterDescriptorChildRewrite {
                    one_based_slot: 2, ..
                } => 1,
                RelocationFaultPoint::AfterDescriptorRecord(2)
                | RelocationFaultPoint::AfterDescriptorSlot(2)
                | RelocationFaultPoint::BeforeSwap => 2,
                _ => 0,
            };
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocation_attempts, usize::from(!no_candidate));
            assert_eq!(snapshot.allocations, usize::from(!no_candidate));
            assert_eq!(snapshot.deallocations, usize::from(!no_candidate));
            assert_eq!(snapshot.initialized_records_dropped, expected_record_drops);
            assert_eq!(snapshot.relocation_attempts, 1);
            assert_eq!(snapshot.relocation_commits, 0);

            owner.close();
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.deallocations, usize::from(!no_candidate) + 1);
            assert_eq!(
                snapshot.initialized_records_dropped,
                expected_record_drops + 2
            );
            assert_eq!(snapshot.close_terminalizations, 1);
        }
    }

    #[test]
    fn b5_miri_expanded_record_faults_preserve_source_and_exact_drop_prefixes() {
        let domain = Domain::new();
        let mut faults = Vec::new();
        for one_based_slot in 1..=13 {
            faults.push((
                RelocationFaultPoint::BeforeDescriptorAllocation(one_based_slot),
                one_based_slot - 1,
            ));
            faults.push((
                RelocationFaultPoint::AfterDescriptorPayloadClone(one_based_slot),
                one_based_slot - 1,
            ));
            faults.push((
                RelocationFaultPoint::AfterDescriptorRecord(one_based_slot),
                one_based_slot,
            ));
            faults.push((
                RelocationFaultPoint::AfterDescriptorSlot(one_based_slot),
                one_based_slot,
            ));
        }

        for (fault, expected_candidate_drops) in faults {
            let (owner, roots) = all_admitted_relocation_fixture(&domain);
            let before = owner_projection_state(&owner);
            let original_roots = roots.clone();
            let original_roots_address = roots.as_ptr().addr();
            reset_test_lifecycle();

            let B5RelocationFailure {
                owner,
                roots,
                rejection,
            } = owner
                .grow_stopped_with_fault(roots, ALL_ADMITTED_GROWTH, fault)
                .err()
                .expect("every selected record boundary precedes publication");
            assert!(matches!(
                rejection,
                B5RelocationRejection::Injected(actual) if actual == fault
            ));
            assert_eq!(roots, original_roots);
            assert_eq!(roots.as_ptr().addr(), original_roots_address);
            assert_eq!(owner_projection_state(&owner), before);
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocation_attempts, 1);
            assert_eq!(snapshot.allocations, 1);
            assert_eq!(snapshot.deallocations, 1);
            assert_eq!(
                snapshot.initialized_records_dropped,
                expected_candidate_drops
            );
            assert_eq!(snapshot.relocation_attempts, 1);
            assert_eq!(snapshot.relocation_commits, 0);

            owner.close();
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.deallocations, 2);
            assert_eq!(
                snapshot.initialized_records_dropped,
                expected_candidate_drops + 13
            );
            assert_eq!(snapshot.close_terminalizations, 1);
        }
    }

    #[test]
    fn b5_miri_expanded_build_faults_drop_only_initialized_typed_records() {
        let domain = Domain::new();
        let mut faults = Vec::new();
        for one_based_slot in 1..=13 {
            faults.push((
                BuildFaultPoint::AfterDescriptorRecord(one_based_slot),
                one_based_slot,
            ));
            faults.push((
                BuildFaultPoint::AfterDescriptorSlot(one_based_slot),
                one_based_slot,
            ));
        }
        faults.push((BuildFaultPoint::BeforePublication, 13));

        for (fault, expected_drops) in faults {
            reset_test_lifecycle();
            let rejection =
                RegionSetOwner::build_with_fault(&domain.lease, all_admitted_input(&domain), fault)
                    .err()
                    .expect("every selected build boundary precedes publication");
            assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocation_attempts, 1);
            assert_eq!(snapshot.allocations, 1);
            assert_eq!(snapshot.deallocations, 1);
            assert_eq!(snapshot.initialized_records_dropped, expected_drops);
            assert_eq!(snapshot.close_terminalizations, 0);
            assert_eq!(snapshot.drop_terminalizations, 0);
            assert_eq!(snapshot.exhaustion_terminalizations, 0);
        }
    }

    #[test]
    fn b5_descriptor_projection_qualifies_generation_kind_and_exact_start() {
        let domain = Domain::new();
        let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();

        let first = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        match owner.project_descriptor(first).unwrap() {
            ResidentDescriptorView::FlatMap(descriptor) => {
                assert_eq!(descriptor.pair_count, 2);
                assert_eq!(descriptor.children.len(), 4);
                assert_eq!(descriptor.order, FlatMapPhysicalOrder::CanonicalAtBuild);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::NativeRecord(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }

        let stale = DescriptorReference {
            generation: first.generation.successor().unwrap(),
            ..first
        };
        assert!(matches!(
            owner.project_descriptor(stale),
            Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
        ));
        let wrong_kind = DescriptorReference {
            kind: DescriptorRecordKind::ResidentNativeRecord,
            ..first
        };
        assert!(matches!(
            owner.project_descriptor(wrong_kind),
            Err(B5ProjectionRejection::RecordKindMismatch { .. })
        ));

        let foreign_owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        assert!(matches!(
            foreign_owner.project_descriptor(first),
            Err(B5ProjectionRejection::OwnerGenerationMismatch { .. })
        ));
        let foreign_reference = foreign_owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let wrong_scope = DescriptorReference {
            scope_epoch: foreign_reference.scope_epoch,
            ..first
        };
        assert!(matches!(
            owner.project_descriptor(wrong_scope),
            Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
        ));
        foreign_owner.close();

        let second = owner
            .descriptor_reference(NonZeroU32::new(2).unwrap())
            .unwrap();
        match owner.project_descriptor(second).unwrap() {
            ResidentDescriptorView::NativeRecord(descriptor) => {
                assert_eq!(descriptor.module, atom("module"));
                assert_eq!(descriptor.name, atom("record"));
                assert!(descriptor.is_exported);
                assert_eq!(descriptor.field_names.len(), 2);
                assert_eq!(descriptor.children.len(), 2);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::BinaryLease(_)
            | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
        }
        owner.close();
    }

    #[test]
    fn b5_payload_corruption_is_not_control_corruption_and_still_retires() {
        let domain = Domain::new();
        reset_test_lifecycle();
        let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let reference = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        owner
            .corrupt_flat_map_payload_for_test(NonZeroU32::new(1).unwrap())
            .unwrap();
        assert!(matches!(
            owner.project_descriptor(reference),
            Err(B5ProjectionRejection::DescriptorPayload(
                DescriptorPayloadRejection::ChildCountOverflow
            ))
        ));
        owner.close();
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.initialized_records_dropped, 2);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.close_terminalizations, 1);
    }

    #[test]
    fn b5_miri_fault_matrix_drops_only_the_initialized_cold_prefix() {
        let domain = Domain::new();
        let faults = [
            BuildFaultPoint::BeforeAllocation,
            BuildFaultPoint::AfterHeader,
            BuildFaultPoint::AfterDescriptor,
            BuildFaultPoint::AfterYoungWord(1),
            BuildFaultPoint::AfterYoungWord(2),
            BuildFaultPoint::AfterYoungStartByte(1),
            BuildFaultPoint::AfterOldWord(1),
            BuildFaultPoint::AfterOldWord(2),
            BuildFaultPoint::AfterOldStartByte(1),
            BuildFaultPoint::AfterDescriptorRecord(1),
            BuildFaultPoint::AfterDescriptorSlot(1),
            BuildFaultPoint::AfterDescriptorRecord(2),
            BuildFaultPoint::AfterDescriptorSlot(2),
            BuildFaultPoint::BeforePublication,
        ];

        for fault in faults {
            reset_test_lifecycle();
            let rejection =
                RegionSetOwner::build_with_fault(&domain.lease, inhabited_input(), fault)
                    .err()
                    .expect("every selected boundary must fail before publication");
            assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
            let snapshot = test_lifecycle();
            assert_eq!(snapshot.allocation_attempts, 1);
            if fault == BuildFaultPoint::BeforeAllocation {
                assert_eq!(snapshot.allocations, 0);
                assert_eq!(snapshot.deallocations, 0);
            } else {
                assert_eq!(snapshot.allocations, 1);
                assert_eq!(snapshot.deallocations, 1);
            }
            let expected_drops = match fault {
                BuildFaultPoint::AfterDescriptorRecord(1)
                | BuildFaultPoint::AfterDescriptorSlot(1) => 1,
                BuildFaultPoint::AfterDescriptorRecord(2)
                | BuildFaultPoint::AfterDescriptorSlot(2)
                | BuildFaultPoint::BeforePublication => 2,
                _ => 0,
            };
            assert_eq!(snapshot.initialized_records_dropped, expected_drops);
            assert_eq!(snapshot.close_terminalizations, 0);
            assert_eq!(snapshot.drop_terminalizations, 0);
            assert_eq!(snapshot.exhaustion_terminalizations, 0);
        }
    }

    #[test]
    fn b5_invalid_control_faults_roll_back_from_the_safe_plan() {
        let domain = Domain::new();

        reset_test_lifecycle();
        let layout_rejection = RegionSetOwner::build_with_fault(
            &domain.lease,
            inhabited_input(),
            BuildFaultPoint::CorruptLayoutControlBeforeValidation,
        )
        .err()
        .expect("invalid layout control cannot publish");
        assert!(matches!(
            layout_rejection,
            B5BuildRejection::LayoutControl(LayoutControlRejection::UnknownFormatTag(7))
        ));
        assert_eq!(test_lifecycle().initialized_records_dropped, 2);
        assert_eq!(test_lifecycle().deallocations, 1);

        reset_test_lifecycle();
        let slot_rejection = RegionSetOwner::build_with_fault(
            &domain.lease,
            inhabited_input(),
            BuildFaultPoint::CorruptSlotControlBeforeValidation,
        )
        .err()
        .expect("invalid trusted directory control cannot publish");
        assert!(matches!(
            slot_rejection,
            B5BuildRejection::DescriptorControl(DescriptorControlRejection::UnknownRecordKind(
                0xff
            ))
        ));
        assert_eq!(test_lifecycle().initialized_records_dropped, 2);
        assert_eq!(test_lifecycle().deallocations, 1);
    }

    #[test]
    fn b5_miri_live_base_projection_and_drop_use_strict_provenance() {
        let domain = Domain::new();
        reset_test_lifecycle();
        let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let requested = owner.requested_bytes().unwrap();
        assert!(requested > size_of::<B5Header>());
        owner
            .project_direct(DirectSpace::Young, 0, DirectStartShape::Boxed)
            .unwrap();
        let first = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let second = owner
            .descriptor_reference(NonZeroU32::new(2).unwrap())
            .unwrap();
        assert!(matches!(
            owner.project_descriptor(first).unwrap(),
            ResidentDescriptorView::FlatMap(_)
        ));
        assert!(matches!(
            owner.project_descriptor(second).unwrap(),
            ResidentDescriptorView::NativeRecord(_)
        ));
        drop(owner);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 2);
        assert_eq!(snapshot.drop_terminalizations, 1);
    }

    proptest! {
        #[test]
        fn b5_collection_matches_reference_reachability_for_cons_graphs(
            object_count in 1_usize..24,
            raw_edges in prop::collection::vec(prop::option::of(0_usize..64), 1..24),
            raw_roots in prop::collection::vec(0_usize..64, 0..16),
            spare_words in 0_usize..16,
        ) {
            let domain = Domain::new();
            let live_words = object_count * 2;
            let capacity = live_words + spare_words;
            let mut owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: direct_input_with_capacity(
                        live_words,
                        capacity,
                        DirectStartShape::Cons,
                    ),
                    old: FreshDirectInput::empty(),
                    resident_descriptors: Box::new([]),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 0,
                },
            )
            .unwrap();
            let source_references = (0..object_count)
                .map(|index| {
                    owner
                        .direct_execution_word_for_test(
                            DirectSpace::Young,
                            index * 2,
                            DirectKind::Cons,
                        )
                        .unwrap()
                })
                .collect::<Vec<_>>();
            let edges = (0..object_count)
                .map(|index| {
                    raw_edges
                        .get(index)
                        .copied()
                        .flatten()
                        .map(|target| target % object_count)
                })
                .collect::<Vec<_>>();
            for (index, edge) in edges.iter().copied().enumerate() {
                owner
                    .overwrite_direct_execution_for_test(
                        DirectSpace::Young,
                        index * 2,
                        edge.map_or_else(nil_word, |target| source_references[target]),
                    )
                    .unwrap();
                owner
                    .overwrite_direct_execution_for_test(
                        DirectSpace::Young,
                        index * 2 + 1,
                        ExecutionWord::small(i64::try_from(index).unwrap()).unwrap(),
                    )
                    .unwrap();
            }
            let root_indices = raw_roots
                .iter()
                .map(|root| root % object_count)
                .collect::<Vec<_>>();
            let roots = root_indices
                .iter()
                .map(|index| source_references[*index])
                .collect::<Vec<_>>()
                .into_boxed_slice();

            let mut reachable = vec![false; object_count];
            let mut pending = root_indices.clone();
            while let Some(index) = pending.pop() {
                if std::mem::replace(&mut reachable[index], true) {
                    continue;
                }
                if let Some(target) = edges[index] {
                    pending.push(target);
                }
            }
            let mut destination_by_source = vec![COLLECTION_UNMAPPED; object_count];
            let mut reachable_count = 0_usize;
            for (source_index, is_reachable) in reachable.iter().copied().enumerate() {
                if is_reachable {
                    destination_by_source[source_index] = reachable_count;
                    reachable_count += 1;
                }
            }

            let success = owner
                .collect_stopped(roots)
                .ok()
                .expect("every canonical cons graph collects");
            prop_assert_eq!(success.report.reachable_young_objects, reachable_count);
            prop_assert_eq!(success.report.reachable_young_words, reachable_count * 2);
            prop_assert_eq!(success.report.reachable_old_objects, 0);
            prop_assert_eq!(success.report.reachable_descriptors, 0);
            prop_assert_eq!(success.report.replacement.young_len, reachable_count * 2);
            prop_assert_eq!(success.report.replacement.young_capacity, capacity);
            prop_assert_eq!(success.report.replacement.old_len, 0);
            prop_assert_eq!(success.report.replacement.cold_len, 0);

            for (root_offset, source_index) in root_indices.iter().copied().enumerate() {
                let expected = success
                    .owner
                    .direct_execution_word_for_test(
                        DirectSpace::Young,
                        destination_by_source[source_index] * 2,
                        DirectKind::Cons,
                    )
                    .unwrap();
                prop_assert_eq!(success.roots[root_offset], expected);
            }
            for source_index in 0..object_count {
                if !reachable[source_index] {
                    continue;
                }
                let destination = destination_by_source[source_index] * 2;
                let expected_edge = edges[source_index].map_or_else(nil_word, |target| {
                    success
                        .owner
                        .direct_execution_word_for_test(
                            DirectSpace::Young,
                            destination_by_source[target] * 2,
                            DirectKind::Cons,
                        )
                        .unwrap()
                });
                prop_assert_eq!(
                    execution_at(&success.owner, DirectSpace::Young, destination),
                    expected_edge
                );
                prop_assert_eq!(
                    execution_at(&success.owner, DirectSpace::Young, destination + 1),
                    ExecutionWord::small(i64::try_from(source_index).unwrap()).unwrap()
                );
            }
            let candidate = LiveB5Source::open(&success.owner).unwrap();
            let reachability = trace_b5_reachability(&candidate, &success.roots).unwrap();
            prop_assert!(reachability.is_complete(&candidate).unwrap());
            prop_assert_eq!(reachability.binary_vheap, B5BinaryVHeapScan::default());
            drop(candidate);
            success.owner.close();
        }

        #[test]
        fn b5_hamt_alias_patterns_preserve_exact_store_identity_across_growth(
            alias_pattern in prop::collection::vec(0_u8..3, 1..16),
        ) {
            let domain = Domain::new();
            let stores = [
                persistent_store(&domain),
                persistent_store(&domain),
                persistent_store(&domain),
            ];
            let expected_addresses = alias_pattern
                .iter()
                .map(|selection| Arc::as_ptr(&stores[usize::from(*selection)]).addr())
                .collect::<Vec<_>>();
            let input = FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                hamt_descriptors: alias_pattern
                    .iter()
                    .enumerate()
                    .map(|(slot_index, selection)| {
                        hamt_descriptor_for_store(
                            &stores[usize::from(*selection)],
                            slot_index,
                        )
                    })
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
                descriptor_capacity: alias_pattern.len(),
            };
            let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
            let references = (1..=alias_pattern.len())
                .map(|one_based_slot| {
                    owner
                        .descriptor_reference(
                            NonZeroU32::new(u32::try_from(one_based_slot).unwrap()).unwrap(),
                        )
                        .unwrap()
                })
                .collect::<Vec<_>>();
            let roots = references
                .iter()
                .map(|reference| external_word(reference.one_based_slot.get()))
                .collect::<Vec<_>>()
                .into_boxed_slice();
            let original_roots = roots.clone();
            let success = owner
                .grow_stopped(
                    roots,
                    B5Growth {
                        young_capacity: 0,
                        old_capacity: 0,
                        cold_capacity: alias_pattern.len() + 3,
                    },
                )
                .ok()
                .expect("every checked detached alias pattern relocates");
            prop_assert_eq!(success.roots.as_ref(), original_roots.as_ref());
            for (index, reference) in references.into_iter().enumerate() {
                let descriptor = success.owner.project_hamt_descriptor(reference).unwrap();
                prop_assert_eq!(
                    Arc::as_ptr(&descriptor.store).addr(),
                    expected_addresses[index]
                );
            }
            success.owner.close();
            for store in stores {
                prop_assert_eq!(Arc::strong_count(&store), 1);
            }
        }

        #[test]
        fn b5_checked_layout_and_projection_match_safe_inputs(
            young_len in 0_usize..32,
            old_len in 0_usize..32,
            flat_pairs in prop::collection::vec(0_usize..8, 0..6),
        ) {
            let domain = Domain::new();
            let resident_descriptors = flat_pairs
                .iter()
                .copied()
                .map(|pairs| Some(flat_map(pairs)))
                .collect::<Vec<_>>()
                .into_boxed_slice();
            let input = FreshB5Input {
                young: direct_input(young_len, DirectStartShape::Boxed),
                old: direct_input(old_len, DirectStartShape::Boxed),
                resident_descriptors,
                hamt_descriptors: Box::new([]),
                descriptor_capacity: flat_pairs.len(),
            };
            let expected_size = B5LayoutPlan::prepare(&input).unwrap().allocation.size();
            let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
            prop_assert_eq!(owner.requested_bytes().unwrap(), expected_size);
            prop_assert_eq!(owner.is_empty().unwrap(), young_len == 0 && old_len == 0 && flat_pairs.is_empty());
            if young_len > 0 {
                prop_assert!(owner
                    .project_direct(DirectSpace::Young, 0, DirectStartShape::Boxed)
                    .is_ok());
            }
            if old_len > 0 {
                prop_assert!(owner
                    .project_direct(DirectSpace::Old, 0, DirectStartShape::Boxed)
                    .is_ok());
            }
            for (index, pairs) in flat_pairs.iter().copied().enumerate() {
                let reference = owner
                    .descriptor_reference(NonZeroU32::new((index + 1) as u32).unwrap())
                    .unwrap();
                match owner.project_descriptor(reference).unwrap() {
                    ResidentDescriptorView::FlatMap(descriptor) => {
                        prop_assert_eq!(descriptor.pair_count, pairs);
                        prop_assert_eq!(descriptor.children.len(), pairs * 2);
                    }
                    ResidentDescriptorView::BigInt(_)
                    | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
                    | ResidentDescriptorView::Port(_)
                    | ResidentDescriptorView::Resource(_)
                    | ResidentDescriptorView::Pid(_)
                    | ResidentDescriptorView::NativeRecord(_)
                    | ResidentDescriptorView::BinaryLease(_)
                    | ResidentDescriptorView::MatchContext(_) => prop_assert!(false),
                }
            }
            owner.close();
        }

        #[test]
        fn b5_checked_growth_preserves_random_live_geometry_and_spare_tails(
            young_len in 0_usize..16,
            young_spare in 0_usize..8,
            young_growth in 1_usize..8,
            old_len in 0_usize..16,
            old_spare in 0_usize..8,
            old_growth in 1_usize..8,
            flat_pairs in prop::collection::vec(0_usize..6, 0..5),
            cold_spare in 0_usize..5,
            cold_growth in 1_usize..5,
        ) {
            let domain = Domain::new();
            let young_capacity = young_len + young_spare;
            let old_capacity = old_len + old_spare;
            let cold_capacity = flat_pairs.len() + cold_spare;
            let resident_descriptors = flat_pairs
                .iter()
                .copied()
                .map(|pairs| Some(flat_map(pairs)))
                .collect::<Vec<_>>()
                .into_boxed_slice();
            let input = FreshB5Input {
                young: direct_input_with_capacity(
                    young_len,
                    young_capacity,
                    DirectStartShape::Boxed,
                ),
                old: direct_input_with_capacity(
                    old_len,
                    old_capacity,
                    DirectStartShape::Boxed,
                ),
                resident_descriptors,
                hamt_descriptors: Box::new([]),
                descriptor_capacity: cold_capacity,
            };
            let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
            let identity = owner.owner_identity().unwrap();
            let roots = vec![
                nil_word(),
                ExecutionWord::small(young_len as i64).unwrap(),
                ExecutionWord::small(-(old_len as i64)).unwrap(),
            ]
            .into_boxed_slice();
            let growth = B5Growth {
                young_capacity: young_capacity + young_growth,
                old_capacity: old_capacity + old_growth,
                cold_capacity: cold_capacity + cold_growth,
            };
            let success = owner
                .grow_stopped(roots.clone(), growth)
                .ok()
                .expect("checked random geometry grows successfully");
            prop_assert_eq!(success.roots.as_ref(), roots.as_ref());
            prop_assert_eq!(success.owner.owner_identity().unwrap(), identity);
            prop_assert_eq!(
                success.report.replacement,
                CanonicalDescriptor {
                    young_len,
                    young_capacity: growth.young_capacity,
                    old_len,
                    old_capacity: growth.old_capacity,
                    cold_len: flat_pairs.len(),
                    cold_capacity: growth.cold_capacity,
                }
            );
            let source = LiveB5Source::open(&success.owner).unwrap();
            for index in young_len..growth.young_capacity {
                prop_assert_eq!(
                    source.start(DirectSpace::Young, index).unwrap(),
                    DirectStartShape::Vacant
                );
                prop_assert!(matches!(
                    source.word(DirectSpace::Young, index).unwrap().decode_control(),
                    Ok(ObjectStorageControl::Uninitialized)
                ));
            }
            for index in old_len..growth.old_capacity {
                prop_assert_eq!(
                    source.start(DirectSpace::Old, index).unwrap(),
                    DirectStartShape::Vacant
                );
                prop_assert!(matches!(
                    source.word(DirectSpace::Old, index).unwrap().decode_control(),
                    Ok(ObjectStorageControl::Uninitialized)
                ));
            }
            drop(source);
            for (index, pairs) in flat_pairs.iter().copied().enumerate() {
                let reference = success
                    .owner
                    .descriptor_reference(NonZeroU32::new((index + 1) as u32).unwrap())
                    .unwrap();
                match success.owner.project_descriptor(reference).unwrap() {
                    ResidentDescriptorView::FlatMap(descriptor) => {
                        prop_assert_eq!(descriptor.pair_count, pairs);
                        prop_assert_eq!(descriptor.children.len(), pairs * 2);
                    }
                    ResidentDescriptorView::BigInt(_)
                    | ResidentDescriptorView::Float(_)
                    | ResidentDescriptorView::Ref(_)
                    | ResidentDescriptorView::MagicRef(_)
                    | ResidentDescriptorView::Port(_)
                    | ResidentDescriptorView::Resource(_)
                    | ResidentDescriptorView::Pid(_)
                    | ResidentDescriptorView::NativeRecord(_)
                    | ResidentDescriptorView::BinaryLease(_)
                    | ResidentDescriptorView::MatchContext(_) => prop_assert!(false),
                }
            }
            success.owner.close();
        }

        #[test]
        fn b5_expanded_leaf_payloads_round_trip_checked_relocation(
            mut limbs in prop::collection::vec(any::<u64>(), 1..8),
            positive in any::<bool>(),
            float_bits in any::<u64>().prop_filter(
                "finite floating-point bits",
                |bits| f64::from_bits(*bits).is_finite(),
            ),
        ) {
            let domain = Domain::new();
            *limbs.last_mut().unwrap() |= 1;
            let sign = if positive {
                ResidentBigIntSign::Positive
            } else {
                ResidentBigIntSign::Negative
            };
            let mut input = all_admitted_input(&domain);
            input.resident_descriptors[0] = Some(big_int(sign, &limbs));
            input.resident_descriptors[1] = Some(float(f64::from_bits(float_bits)));
            let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
            let young = owner
                .direct_execution_word_for_test(
                    DirectSpace::Young,
                    0,
                    DirectKind::Boxed,
                )
                .unwrap();
            let binary = owner
                .direct_execution_word_for_test(
                    DirectSpace::Young,
                    4,
                    DirectKind::Boxed,
                )
                .unwrap();
            owner
                .overwrite_descriptor_child_for_test(
                    NonZeroU32::new(11).unwrap(),
                    0,
                    binary,
                )
                .unwrap();
            let roots = vec![
                young,
                external_word(1),
                external_word(2),
                external_word(3),
                external_word(4),
                external_word(5),
                external_word(6),
                external_word(7),
                external_word(8),
                external_word(9),
                binary,
                external_word(11),
                external_word(12),
            ]
            .into_boxed_slice();
            let success = owner
                .grow_stopped(roots, ALL_ADMITTED_GROWTH)
                .ok()
                .expect("normalized typed leaves relocate");

            let big_int_reference = success
                .owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap();
            match success.owner.project_descriptor(big_int_reference).unwrap() {
                ResidentDescriptorView::BigInt(descriptor) => {
                    prop_assert_eq!(descriptor.sign, sign);
                    prop_assert_eq!(descriptor.limbs.as_ref(), limbs.as_slice());
                }
                ResidentDescriptorView::Float(_)
                | ResidentDescriptorView::Ref(_)
                | ResidentDescriptorView::MagicRef(_)
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Resource(_)
                | ResidentDescriptorView::Pid(_)
                | ResidentDescriptorView::FlatMap(_)
                | ResidentDescriptorView::NativeRecord(_)
                | ResidentDescriptorView::BinaryLease(_)
                | ResidentDescriptorView::MatchContext(_) => prop_assert!(false),
            }
            let float_reference = success
                .owner
                .descriptor_reference(NonZeroU32::new(2).unwrap())
                .unwrap();
            match success.owner.project_descriptor(float_reference).unwrap() {
                ResidentDescriptorView::Float(descriptor) => {
                    prop_assert_eq!(descriptor.bits, float_bits);
                }
                ResidentDescriptorView::BigInt(_)
                | ResidentDescriptorView::Ref(_)
                | ResidentDescriptorView::MagicRef(_)
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Resource(_)
                | ResidentDescriptorView::Pid(_)
                | ResidentDescriptorView::FlatMap(_)
                | ResidentDescriptorView::NativeRecord(_)
                | ResidentDescriptorView::BinaryLease(_)
                | ResidentDescriptorView::MatchContext(_) => prop_assert!(false),
            }
            success.owner.close();
        }

        #[test]
        fn b5_binary_windows_preserve_one_qualified_lease_across_relocation(
            payload_len in 194_usize..2048,
            start_byte in 0_u64..64,
            window_bytes in 65_u64..129,
            bit_start in 1_u64..8,
        ) {
            let domain = Domain::new();
            let payload: Arc<[u8]> = Arc::from(vec![0x5a; payload_len]);
            let mut young = FreshDirectInput::empty();
            let binary_index = append_direct_object(
                &mut young,
                leased_binary_words(
                    ObjectKind::Binary,
                    start_byte * 8,
                    window_bytes * 8,
                    1,
                    DescriptorSlotGeneration::INITIAL,
                ),
            );
            let bit_binary_index = append_direct_object(
                &mut young,
                leased_binary_words(
                    ObjectKind::BitBinary,
                    bit_start,
                    513,
                    1,
                    DescriptorSlotGeneration::INITIAL,
                ),
            );
            let inline_index = append_direct_object(
                &mut young,
                inline_binary_words(
                    ObjectKind::BitBinary,
                    7,
                    &[0xfe00_0000_0000_0000],
                ),
            );
            let source_young_capacity = young.capacity;
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young,
                    old: FreshDirectInput::empty(),
                    resident_descriptors: vec![Some(binary_lease(
                        BinaryLeaseGeneration::Young,
                        Arc::clone(&payload),
                    ))]
                    .into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 2,
                },
            )
            .unwrap();
            let roots = [binary_index, bit_binary_index, inline_index]
                .map(|index| {
                    owner
                        .direct_execution_word_for_test(
                            DirectSpace::Young,
                            index,
                            DirectKind::Boxed,
                        )
                        .unwrap()
                })
                .into_iter()
                .collect::<Vec<_>>()
                .into_boxed_slice();
            let expected = B5BinaryVHeapScan {
                young_words: payload_len / BEAM_WORD_BYTES,
                old_words: 0,
                young_leases: 1,
                old_leases: 0,
            };
            prop_assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), expected);

            let source_lease = owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap();
            let success = owner
                .grow_stopped(
                    roots,
                    B5Growth {
                        young_capacity: source_young_capacity + 3,
                        old_capacity: 2,
                        cold_capacity: 3,
                    },
                )
                .ok()
                .expect("every admitted ordinary binary graph relocates");
            prop_assert_eq!(success.owner.scan_binary_vheap(&success.roots).unwrap(), expected);
            match success.owner.project_descriptor(source_lease).unwrap() {
                ResidentDescriptorView::BinaryLease(descriptor) => {
                    let Some(bytes) = descriptor.owner.storage().ordinary_arc() else {
                        prop_assert!(
                            false,
                            "ordinary fixture must retain ordinary binary storage"
                        );
                        unreachable!()
                    };
                    prop_assert!(Arc::ptr_eq(bytes, &payload));
                    prop_assert_eq!(descriptor.generation, BinaryLeaseGeneration::Young);
                }
                ResidentDescriptorView::BigInt(_)
                | ResidentDescriptorView::Float(_)
                | ResidentDescriptorView::Ref(_)
                | ResidentDescriptorView::MagicRef(_)
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Resource(_)
                | ResidentDescriptorView::Pid(_)
                | ResidentDescriptorView::FlatMap(_)
                | ResidentDescriptorView::MatchContext(_)
                | ResidentDescriptorView::NativeRecord(_) => prop_assert!(false),
            }
            success.owner.close();
            prop_assert_eq!(Arc::strong_count(&payload), 1);
        }

        #[test]
        fn b5_native_binary_windows_preserve_lease_and_allocation_identity(
            payload_len in 194_usize..2048,
            start_byte in 0_u64..64,
            window_bytes in 65_u64..129,
            bit_start in 1_u64..8,
        ) {
            let domain = Domain::new();
            let drops = Arc::new(AtomicUsize::new(0));
            let lease = native_binary_lease(vec![0x6b; payload_len], Arc::clone(&drops));
            let mut young = FreshDirectInput::empty();
            let binary_index = append_direct_object(
                &mut young,
                leased_binary_words(
                    ObjectKind::Binary,
                    start_byte * 8,
                    window_bytes * 8,
                    1,
                    DescriptorSlotGeneration::INITIAL,
                ),
            );
            let bit_binary_index = append_direct_object(
                &mut young,
                leased_binary_words(
                    ObjectKind::BitBinary,
                    bit_start,
                    513,
                    1,
                    DescriptorSlotGeneration::INITIAL,
                ),
            );
            let source_young_capacity = young.capacity;
            let owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young,
                    old: FreshDirectInput::empty(),
                    resident_descriptors: vec![Some(native_resource_binary_descriptor(
                        BinaryLeaseGeneration::Young,
                        lease.clone(),
                    ))]
                    .into_boxed_slice(),
                    hamt_descriptors: Box::new([]),
                    descriptor_capacity: 2,
                },
            )
            .unwrap();
            let roots = [binary_index, bit_binary_index]
                .map(|index| {
                    owner
                        .direct_execution_word_for_test(
                            DirectSpace::Young,
                            index,
                            DirectKind::Boxed,
                        )
                        .unwrap()
                })
                .into_iter()
                .collect::<Vec<_>>()
                .into_boxed_slice();
            let expected = B5BinaryVHeapScan {
                young_words: payload_len / BEAM_WORD_BYTES,
                old_words: 0,
                young_leases: 1,
                old_leases: 0,
            };
            prop_assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), expected);
            let source_reference = owner
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap();
            let success = owner
                .grow_stopped(
                    roots,
                    B5Growth {
                        young_capacity: source_young_capacity + 3,
                        old_capacity: 2,
                        cold_capacity: 3,
                    },
                )
                .ok()
                .expect("every admitted native binary graph relocates");
            prop_assert_eq!(success.owner.scan_binary_vheap(&success.roots).unwrap(), expected);
            match success.owner.project_descriptor(source_reference).unwrap() {
                ResidentDescriptorView::BinaryLease(descriptor) => {
                    let Some(relocated) =
                        descriptor.owner.storage().native_resource_lease()
                    else {
                        prop_assert!(false, "native fixture must retain native storage");
                        unreachable!()
                    };
                    prop_assert!(relocated.same_binary_lease(&lease));
                    prop_assert!(relocated.allocation().same_allocation(&lease.allocation()));
                    prop_assert_eq!(descriptor.generation, BinaryLeaseGeneration::Young);
                }
                ResidentDescriptorView::BigInt(_)
                | ResidentDescriptorView::Float(_)
                | ResidentDescriptorView::Ref(_)
                | ResidentDescriptorView::MagicRef(_)
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Resource(_)
                | ResidentDescriptorView::Pid(_)
                | ResidentDescriptorView::FlatMap(_)
                | ResidentDescriptorView::MatchContext(_)
                | ResidentDescriptorView::NativeRecord(_) => prop_assert!(false),
            }
            success.owner.close();
            prop_assert_eq!(lease.strong_count(), 1);
            drop(lease);
            prop_assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn descriptor_inputs_reject_inexact_child_ownership() {
        assert!(matches!(
            ResidentBigIntDescriptor::new(ResidentBigIntSign::Positive, Box::new([])),
            Err(DescriptorInputRejection::BigInt(
                BigIntPayloadRejection::EmptyMagnitude
            ))
        ));
        assert!(matches!(
            ResidentBigIntDescriptor::new(
                ResidentBigIntSign::Negative,
                vec![7, 0].into_boxed_slice(),
            ),
            Err(DescriptorInputRejection::BigInt(
                BigIntPayloadRejection::LeadingZeroLimb
            ))
        ));
        assert!(matches!(
            ResidentFloatDescriptor::new(f64::INFINITY),
            Err(DescriptorInputRejection::Float(
                FloatPayloadRejection::NonFinite
            ))
        ));
        assert!(matches!(
            ResidentFlatMapDescriptor::new(
                2,
                FlatMapPhysicalOrder::RetainedLifecycleOrder,
                vec![nil_word(); 3].into_boxed_slice(),
            ),
            Err(DescriptorInputRejection::FlatMapChildCount { .. })
        ));
        assert!(matches!(
            ResidentNativeRecordDescriptor::new(
                atom("m"),
                atom("r"),
                false,
                vec![atom("field")].into_boxed_slice(),
                Box::new([]),
            ),
            Err(DescriptorInputRejection::NativeRecordChildCount { .. })
        ));
        let generation = DescriptorSlotGeneration::INITIAL.successor().unwrap();
        assert_eq!(generation.get(), 2);

        let invalid_boxed = FreshB5Input {
            young: FreshDirectInput {
                words: vec![ObjectStorageWord::execution(nil_word())].into_boxed_slice(),
                starts: vec![DirectStartShape::Boxed].into_boxed_slice(),
                capacity: 1,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        };
        assert!(matches!(
            B5LayoutPlan::prepare(&invalid_boxed),
            Err(B5BuildRejection::InvalidDirectStart {
                space: DirectSpace::Young,
                index: 0,
            })
        ));

        let truncated_cons = FreshB5Input {
            young: FreshDirectInput {
                words: vec![ObjectStorageWord::execution(nil_word())].into_boxed_slice(),
                starts: vec![DirectStartShape::Cons].into_boxed_slice(),
                capacity: 1,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            hamt_descriptors: Box::new([]),
            descriptor_capacity: 0,
        };
        assert!(matches!(
            B5LayoutPlan::prepare(&truncated_cons),
            Err(B5BuildRejection::InvalidDirectStart {
                space: DirectSpace::Young,
                index: 0,
            })
        ));
    }
}
