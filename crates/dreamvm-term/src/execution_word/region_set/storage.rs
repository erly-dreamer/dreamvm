//! Canonical coallocated B5 storage precursor.
//!
//! This private module owns the raw allocation and destruction mechanics that
//! ADR 0049 selects for the eventual production `RegionSetOwner`. It remains
//! unreachable from `ProcessHeap`: only module-local tests can construct it.
//! The packet closes fresh allocation, checked spare capacity, qualified
//! cold-record projection, stopped growth and relocation for tuple, cons, and
//! the exact typed big-int, float, ref, port, pid, flat-map, and native-record
//! descriptor subset, pre-swap rollback, and terminal teardown. It deliberately
//! does not claim collection, attachment, unrestricted graph admission, or
//! complete term-family coverage.

#![allow(
    dead_code,
    reason = "the B5 precursor remains private until the atomic holder cutover"
)]

use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::num::NonZeroU64;
use core::ptr::NonNull;
use std::alloc::{Layout, alloc, dealloc};
use std::num::NonZeroU32;

use crate::{AtomIndex, MigrationTermFamily, OwnerDescriptorFamilyCode, Pid, Port, Ref};

use super::super::term_domain::{
    PublicationTargetMarker, SchedulerTermLease, TermDomainClockRejection,
};
use super::super::{
    DecodedExecutionWord, DirectKind, DirectReference, ExecutionWord, ExecutionWordError,
    ExternalKind, ExternalReference, MAX_EXECUTION_EXTERNAL_OWNER_SLOT, MAX_PROCESS_HEAP_WORDS,
    ObjectKind, ObjectStorageControl, ObjectStorageWord, RegionOwnerGeneration, TermScopeEpoch,
};

const B5_FORMAT_TAG: u64 = 0b001;
const B5_FORMAT_TAG_MASK: u64 = 0b111;
const DESCRIPTOR_KIND_SHIFT: u32 = 56;
const DESCRIPTOR_WORD_OFFSET_MASK: u64 = (1_u64 << DESCRIPTOR_KIND_SHIFT) - 1;
const STARTS_PER_BYTE: usize = 4;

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

/// Temporary exact owner for one port identity.
#[repr(transparent)]
struct ResidentPortDescriptor {
    identity: Port,
}

/// Temporary exact owner for one process identity.
#[repr(transparent)]
struct ResidentPidDescriptor {
    identity: Pid,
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

/// Preparation-only carrier for separately typed resident records.
///
/// The enum is consumed while the raw allocation is private. The published
/// owner contains concrete records at their checked offsets, not this enum.
enum ResidentDescriptorInput {
    BigInt(ResidentBigIntDescriptor),
    Float(ResidentFloatDescriptor),
    Ref(ResidentRefDescriptor),
    Port(ResidentPortDescriptor),
    Pid(ResidentPidDescriptor),
    FlatMap(ResidentFlatMapDescriptor),
    NativeRecord(ResidentNativeRecordDescriptor),
}

impl ResidentDescriptorInput {
    const fn kind(&self) -> DescriptorRecordKind {
        match self {
            Self::BigInt(_) => DescriptorRecordKind::ResidentBigInt,
            Self::Float(_) => DescriptorRecordKind::ResidentFloat,
            Self::Ref(_) => DescriptorRecordKind::ResidentRef,
            Self::Port(_) => DescriptorRecordKind::ResidentPort,
            Self::Pid(_) => DescriptorRecordKind::ResidentPid,
            Self::FlatMap(_) => DescriptorRecordKind::ResidentFlatMap,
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
    ResidentPort = 0x86,
    ResidentPid = 0x88,
    ResidentFlatMap = 0x8a,
    ResidentNativeRecord = 0x8f,
}

impl DescriptorRecordKind {
    const ALL: [Self; 7] = [
        Self::ResidentBigInt,
        Self::ResidentFloat,
        Self::ResidentRef,
        Self::ResidentPort,
        Self::ResidentPid,
        Self::ResidentFlatMap,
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
            Self::ResidentPort => Layout::new::<ResidentPortDescriptor>(),
            Self::ResidentPid => Layout::new::<ResidentPidDescriptor>(),
            Self::ResidentFlatMap => Layout::new::<ResidentFlatMapDescriptor>(),
            Self::ResidentNativeRecord => Layout::new::<ResidentNativeRecordDescriptor>(),
        }
    }
}

/// Exact dependency that keeps one family outside this relocation packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeferredFamilyDependency {
    ConcreteMagicManifestCarrier,
    CallableGenerationCodeLease,
    ConcreteResourceManifestCarrier,
    PersistentMapStore,
    BinaryManifestAndVHeapLaws,
    PinnedMatchContextAndVHeapLaws,
}

/// Closed B5 placement decision for every current term family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum B5FamilyAdmission {
    Immediate,
    DirectCons,
    DirectTuple,
    ResidentDescriptor(DescriptorRecordKind),
    Deferred(DeferredFamilyDependency),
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
            B5FamilyAdmission::Deferred(DeferredFamilyDependency::ConcreteMagicManifestCarrier)
        }
        MigrationTermFamily::Fun => {
            B5FamilyAdmission::Deferred(DeferredFamilyDependency::CallableGenerationCodeLease)
        }
        MigrationTermFamily::Port => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPort)
        }
        MigrationTermFamily::Resource => {
            B5FamilyAdmission::Deferred(DeferredFamilyDependency::ConcreteResourceManifestCarrier)
        }
        MigrationTermFamily::Pid => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPid)
        }
        MigrationTermFamily::Tuple => B5FamilyAdmission::DirectTuple,
        MigrationTermFamily::FlatMap => {
            B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFlatMap)
        }
        MigrationTermFamily::HamtMap => {
            B5FamilyAdmission::Deferred(DeferredFamilyDependency::PersistentMapStore)
        }
        MigrationTermFamily::Binary | MigrationTermFamily::BitBinary => {
            B5FamilyAdmission::Deferred(DeferredFamilyDependency::BinaryManifestAndVHeapLaws)
        }
        MigrationTermFamily::MatchContext => {
            B5FamilyAdmission::Deferred(DeferredFamilyDependency::PinnedMatchContextAndVHeapLaws)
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
    assert!(DescriptorRecordKind::ResidentPort as u8 == OwnerDescriptorFamilyCode::Port as u8);
    assert!(DescriptorRecordKind::ResidentPid as u8 == OwnerDescriptorFamilyCode::Pid as u8);
    assert!(
        DescriptorRecordKind::ResidentFlatMap as u8 == OwnerDescriptorFamilyCode::FlatMap as u8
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
    assert!(size_of::<ResidentPortDescriptor>() == 24);
    assert!(size_of::<ResidentPidDescriptor>() == 24);
    assert!(size_of::<ResidentFlatMapDescriptor>() == 32);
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

struct B5Owner {
    handle: Option<B5Handle>,
}

struct B5RelocationSuccess {
    owner: B5Owner,
    roots: Box<[ExecutionWord]>,
    report: B5RelocationReport,
}

struct B5RelocationFailure {
    owner: B5Owner,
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
}

const _: () = {
    assert!(size_of::<B5Handle>() == 8);
    assert!(align_of::<B5Handle>() == 8);
    assert!(size_of::<Option<B5Handle>>() == 8);
    assert!(size_of::<B5Owner>() == 8);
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
    descriptors: Box<[Option<ResidentDescriptorInput>]>,
    descriptor_capacity: usize,
}

impl FreshB5Input {
    fn empty() -> Self {
        Self {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            descriptors: Box::new([]),
            descriptor_capacity: 0,
        }
    }

    fn is_header_only(&self) -> bool {
        self.young.capacity() == 0 && self.old.capacity() == 0 && self.descriptor_capacity == 0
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
        if input.descriptors.len() > input.descriptor_capacity {
            return Err(B5BuildRejection::ColdLengthExceedsCapacity {
                len: input.descriptors.len(),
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
            cold_len: input.descriptors.len(),
            cold_capacity: input.descriptor_capacity,
        });
        let mut kinds = Vec::new();
        kinds
            .try_reserve_exact(input.descriptors.len())
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        for input_record in &input.descriptors {
            kinds.push(
                input_record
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
            records: records.into_boxed_slice(),
        })
    }

    fn canonical_descriptor(&self, input: &FreshB5Input) -> Option<CanonicalDescriptor> {
        self.descriptor_offset.map(|_| CanonicalDescriptor {
            young_len: input.young.len(),
            young_capacity: input.young.capacity(),
            old_len: input.old.len(),
            old_capacity: input.old.capacity(),
            cold_len: input.descriptors.len(),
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
    _owner: PhantomData<&'owner B5Owner>,
}

impl<'owner> LiveB5Source<'owner> {
    fn open(owner: &'owner B5Owner) -> Result<Self, B5RelocationRejection> {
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
            records: records.into_boxed_slice(),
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
            // SAFETY: the checked section offset is within the live
            // allocation. `addr` observes the allocation-derived address
            // without discarding the provenance retained by `self.base`.
            let first = unsafe { self.base.as_ptr().add(words_offset) }.addr();
            let bytes = capacity
                .checked_mul(size_of::<ObjectStorageWord>())
                .ok_or(B5ProjectionRejection::AllocationExtentMismatch)?;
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
            DescriptorRecordKind::ResidentPort => {
                // SAFETY: same trusted concrete-record premise.
                let _ = unsafe { &*record.cast::<ResidentPortDescriptor>().as_ptr() };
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
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: the trusted slot kind and exact record plan select
                // the concrete initialized payload.
                unsafe { &*record.cast::<ResidentNativeRecordDescriptor>().as_ptr() }.validate()?;
            }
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
                // SAFETY: the replacement layout preserves both live lengths;
                // the checked direct coordinate therefore remains inside the
                // corresponding destination section. The pointer derives from
                // the replacement allocation's live provenance.
                let pointer = unsafe {
                    NonNull::new_unchecked(
                        destination_base
                            .as_ptr()
                            .add(byte_offset)
                            .cast::<ObjectStorageWord>(),
                    )
                };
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DescriptorInputRejection {
    ChildCountOverflow,
    BigInt(BigIntPayloadRejection),
    Float(FloatPayloadRejection),
    FlatMapChildCount { pair_count: usize, children: usize },
    NativeRecordChildCount { field_names: usize, children: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DescriptorPayloadRejection {
    ChildCountOverflow,
    BigInt(BigIntPayloadRejection),
    Float(FloatPayloadRejection),
    FlatMapChildCount { pair_count: usize, children: usize },
    NativeRecordChildCount { field_names: usize, children: usize },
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
    DirectFamilyRequiresDescriptor {
        space: DirectSpace,
        index: usize,
        family: MigrationTermFamily,
        descriptor: DescriptorRecordKind,
    },
    DeferredFamily {
        space: DirectSpace,
        index: usize,
        family: MigrationTermFamily,
        dependency: DeferredFamilyDependency,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelocationFaultPoint {
    BeforePlanning,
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
        }) };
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

    fn publish(mut self) -> B5Owner {
        let base = self
            .base
            .take()
            .expect("a validated draft has one live allocation");
        let handle = B5Handle(base.cast::<B5Header>());
        B5Owner {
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
        for record in self.plan.records[..self.descriptor_records_initialized]
            .iter()
            .rev()
        {
            // SAFETY: the initialized-record prefix is exact and every entry
            // names the concrete type written at its checked offset.
            unsafe { drop_descriptor_record(base, *record) };
        }
        if self.header_initialized {
            // SAFETY: the header ledger flips only after the complete header,
            // including its drop-bearing marker, has been initialized.
            unsafe { base.as_ptr().cast::<B5Header>().drop_in_place() };
        }
        // SAFETY: the draft retains the original trusted allocation layout;
        // rollback never reconstructs it from header or payload bytes.
        unsafe { dealloc(base.as_ptr(), self.layout) };
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.deallocations += 1);
    }
}

impl B5Owner {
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
            let record = input.descriptors[index]
                .take()
                .ok_or(B5BuildRejection::MissingDescriptorInput)?;
            // SAFETY: the checked record plan reserves an exact, aligned
            // extent for this concrete input and no prior record uses it.
            unsafe { write_descriptor_record(draft.base(), record_plan, record) };
            draft.descriptor_records_initialized += 1;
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
        let replacement = candidate
            .handle
            .take()
            .expect("a validated relocation draft publishes one handle");
        let previous = self
            .handle
            .replace(replacement)
            .expect("stopped relocation consumes one live owner");
        // No fallible work follows the sole handle publication. The source was
        // validated completely while it remained authoritative, so terminal
        // retirement can use its private immutable control without recovery.
        unsafe { retire_handle(previous) };
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.relocation_commits += 1);

        Ok(B5RelocationSuccess {
            owner: self,
            roots: prepared.roots,
            report: prepared.report,
        })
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

        faults.check(RelocationFaultPoint::BeforeAllocation)?;
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.allocation_attempts += 1);
        // SAFETY: checked planning always includes the nonzero leading header
        // and fixes the supported eight-byte alignment. Null is typed failure.
        let raw = unsafe { alloc(plan.allocation) };
        let base = NonNull::new(raw).ok_or(B5BuildRejection::AllocationFailure)?;
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.allocations += 1);
        let mut draft = B5Draft::new(base, plan);

        let layout_format = LayoutFormatWord::encode(draft.layout)?;
        let marker = source.marker().clone_for_stopped_relocation();
        // SAFETY: the checked allocation begins with one aligned header and
        // that complete extent is still uninitialized.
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
            .expect("positive growth always creates an inhabited allocation");
        // SAFETY: the checked plan reserves this exact aligned descriptor and
        // no earlier write touched it.
        unsafe {
            draft
                .base()
                .as_ptr()
                .add(descriptor_offset)
                .cast::<CanonicalDescriptor>()
                .write(replacement_descriptor);
        }
        draft.descriptor_initialized = true;
        faults.check(RelocationFaultPoint::AfterDescriptor)?;

        let destination = DirectLayout::reconstruct(replacement_descriptor)?;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &destination,
            DirectSpace::Young,
            replacement_descriptor.young_capacity,
            faults,
            &mut work,
        )?;
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            &destination,
            DirectSpace::Old,
            replacement_descriptor.old_capacity,
            faults,
            &mut work,
        )?;

        let rewritten_roots = rewrite_stopped_roots(
            roots,
            &source,
            draft.base(),
            &destination,
            faults,
            &mut work,
        )?;
        initialize_relocated_descriptors(&mut draft, &source, &destination, faults, &mut work)?;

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
            DescriptorRecordKind::ResidentPort => {
                // SAFETY: same qualified concrete-record premise.
                Ok(ResidentDescriptorView::Port(unsafe {
                    &*record.cast::<ResidentPortDescriptor>().as_ptr()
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
        let Some(handle) = self.handle.take() else {
            return;
        };
        // SAFETY: taking the sole private handle consumes all future access;
        // published metadata and every record remain initialized until this
        // routine drops them and deallocates exactly once.
        unsafe { retire_handle(handle) };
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
            | DescriptorRecordKind::ResidentPort
            | DescriptorRecordKind::ResidentPid => {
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
            DescriptorRecordKind::ResidentNativeRecord => {
                // SAFETY: same validated, exclusive concrete-record premise.
                unsafe {
                    &mut (*record.cast::<ResidentNativeRecordDescriptor>().as_ptr())
                        .children
                        .slots
                }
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

impl Drop for B5Owner {
    fn drop(&mut self) {
        self.retire(TerminalReason::Drop);
    }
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

enum ResidentDescriptorView<'owner> {
    BigInt(&'owner ResidentBigIntDescriptor),
    Float(&'owner ResidentFloatDescriptor),
    Ref(&'owner ResidentRefDescriptor),
    Port(&'owner ResidentPortDescriptor),
    Pid(&'owner ResidentPidDescriptor),
    FlatMap(&'owner ResidentFlatMapDescriptor),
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

fn initialize_relocated_direct_space(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    destination: &DirectLayout,
    space: DirectSpace,
    destination_capacity: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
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
                match b5_family_admission(family) {
                    B5FamilyAdmission::DirectTuple => {}
                    B5FamilyAdmission::ResidentDescriptor(descriptor) => {
                        return Err(B5RelocationRejection::DirectFamilyRequiresDescriptor {
                            space,
                            index,
                            family,
                            descriptor,
                        });
                    }
                    B5FamilyAdmission::Deferred(dependency) => {
                        return Err(B5RelocationRejection::DeferredFamily {
                            space,
                            index,
                            family,
                            dependency,
                        });
                    }
                    B5FamilyAdmission::Immediate | B5FamilyAdmission::DirectCons => {
                        unreachable!("a header kind cannot classify as an immediate or cons")
                    }
                }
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
        // SAFETY: the checked packed-start section reserves this exact byte
        // and the byte prefix is initialized sequentially once.
        unsafe { draft.base().as_ptr().add(offset + byte_index).write(packed) };
        match space {
            DirectSpace::Young => draft.young_start_bytes_initialized += 1,
            DirectSpace::Old => draft.old_start_bytes_initialized += 1,
        }
        faults.check(match space {
            DirectSpace::Young => RelocationFaultPoint::AfterYoungStartByte(byte_index + 1),
            DirectSpace::Old => RelocationFaultPoint::AfterOldStartByte(byte_index + 1),
        })?;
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
    Ok(rewritten.into_boxed_slice())
}

fn initialize_relocated_descriptors(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    destination: &DirectLayout,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    for index in 0..source.descriptor.cold_len {
        let one_based_slot = NonZeroU32::new(
            u32::try_from(index + 1).map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?,
        )
        .expect("a one-based descriptor slot is nonzero");
        faults.check(RelocationFaultPoint::BeforeDescriptorAllocation(index + 1))?;
        let (source_slot, source_plan, source_record) = source.record_pointer(index)?;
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
                limbs.extend_from_slice(&source_descriptor.limbs);
                ResidentDescriptorInput::BigInt(ResidentBigIntDescriptor {
                    limbs: limbs.into_boxed_slice(),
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
            DescriptorRecordKind::ResidentPort => {
                // SAFETY: same validated concrete-record premise.
                let source_descriptor =
                    unsafe { &*source_record.cast::<ResidentPortDescriptor>().as_ptr() };
                ResidentDescriptorInput::Port(ResidentPortDescriptor {
                    identity: source_descriptor.identity.clone(),
                })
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
                    faults,
                    work,
                )?;
                ResidentDescriptorInput::FlatMap(ResidentFlatMapDescriptor {
                    children: ResidentChildren::new(children),
                    pair_count: source_descriptor.pair_count,
                    order: source_descriptor.order,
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
                field_names.extend(source_descriptor.field_names.iter().cloned());
                let children = rewrite_descriptor_children(
                    &source_descriptor.children.slots,
                    one_based_slot,
                    source,
                    draft.base(),
                    destination,
                    faults,
                    work,
                )?;
                ResidentDescriptorInput::NativeRecord(ResidentNativeRecordDescriptor {
                    module: source_descriptor.module.clone(),
                    name: source_descriptor.name.clone(),
                    field_names: field_names.into_boxed_slice(),
                    children: ResidentChildren::new(children),
                    is_exported: source_descriptor.is_exported,
                })
            }
        };
        faults.check(RelocationFaultPoint::AfterDescriptorPayloadClone(index + 1))?;

        let destination_plan = draft.plan.records[index];
        // SAFETY: the replacement plan reserves one exact concrete record at
        // this offset and the initialized-record prefix excludes it so far.
        unsafe { write_descriptor_record(draft.base(), destination_plan, record) };
        draft.descriptor_records_initialized += 1;
        faults.check(RelocationFaultPoint::AfterDescriptorRecord(index + 1))?;

        let slot = ColdDescriptorSlot {
            generation: source_slot.generation,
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
        faults.check(RelocationFaultPoint::AfterDescriptorSlot(index + 1))?;
    }
    Ok(())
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
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<Box<[ExecutionWord]>, B5RelocationRejection> {
    let mut rewritten = Vec::new();
    rewritten
        .try_reserve_exact(children.len())
        .map_err(|_| B5RelocationRejection::DescriptorAllocationFailure { one_based_slot })?;
    for (index, word) in children.iter().copied().enumerate() {
        let location = RelocationWordLocation::DescriptorChild {
            one_based_slot,
            index,
        };
        rewritten.push(source.rewrite_execution_word(
            word,
            location,
            destination_base,
            destination,
            work,
        )?);
        work.interior_words_rewritten = work
            .interior_words_rewritten
            .checked_add(1)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        faults.check(RelocationFaultPoint::AfterDescriptorChildRewrite {
            one_based_slot: one_based_slot.get() as usize,
            completed: index + 1,
        })?;
    }
    Ok(rewritten.into_boxed_slice())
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

unsafe fn write_descriptor_record(
    base: NonNull<u8>,
    plan: DescriptorRecordPlan,
    record: ResidentDescriptorInput,
) {
    assert_eq!(
        plan.kind,
        record.kind(),
        "the safe preparation plan fixes each concrete record kind"
    );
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
        ResidentDescriptorInput::Port(record) => {
            // SAFETY: same checked concrete-record premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentPortDescriptor>()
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
        DescriptorRecordKind::ResidentPort => {
            // SAFETY: same exact initialized-prefix premise.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentPortDescriptor>()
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
    update_test_lifecycle(|snapshot| snapshot.initialized_records_dropped += 1);
}

unsafe fn retire_handle(handle: B5Handle) {
    let base = handle.0.cast::<u8>();
    // SAFETY: the sole live handle names a completely initialized header.
    let header = unsafe { &*handle.0.as_ptr() };
    let allocation = header
        .layout_format
        .decode()
        .expect("published B5 layout control is private and immutable");
    if allocation.size() != size_of::<B5Header>() {
        let descriptor = read_canonical_descriptor(base, allocation)
            .expect("published canonical descriptor is private and immutable");
        let direct = DirectLayout::reconstruct(descriptor)
            .expect("published direct geometry was validated before publication");
        let mut record_layout = direct.through_cold_slots;
        for index in 0..descriptor.cold_len {
            // SAFETY: the published directory is private immutable owner
            // control and the index is bounded by its validated descriptor.
            let slot = unsafe {
                base.as_ptr()
                    .add(direct.cold_slots_offset)
                    .cast::<ColdDescriptorSlot>()
                    .add(index)
                    .read()
            };
            let (kind, observed_offset) = slot
                .locator
                .decode()
                .expect("published slot control was validated before publication");
            let (next, expected_offset) = record_layout
                .extend(kind.layout())
                .expect("published record layout was checked before allocation");
            assert_eq!(
                observed_offset, expected_offset,
                "published descriptor record start is immutable"
            );
            // SAFETY: the immutable trusted directory kind and exact start
            // select the concrete initialized record exactly once.
            unsafe {
                drop_descriptor_record(
                    base,
                    DescriptorRecordPlan {
                        kind,
                        offset: observed_offset,
                    },
                );
            }
            record_layout = next;
        }
    }
    // SAFETY: every cold record has retired and the complete header remains
    // initialized. Dropping it releases the marker's weak authority once.
    unsafe { handle.0.as_ptr().drop_in_place() };
    // SAFETY: deallocation uses only the independently decoded trusted header
    // format, never canonical descriptor or descriptor payload geometry.
    unsafe { dealloc(base.as_ptr(), allocation) };
    #[cfg(test)]
    update_test_lifecycle(|snapshot| snapshot.deallocations += 1);
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroU64;

    use erly_symbols::Atom;
    use proptest::prelude::*;

    use super::super::super::ObjectKind;
    use super::*;
    use crate::{VmIdentityDomain, VmIdentityRuntimeOwner};

    struct Domain {
        vm: VmIdentityDomain,
        _runtime_owner: VmIdentityRuntimeOwner,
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
                _runtime_owner: runtime_owner,
                owner,
                lease,
            }
        }
    }

    impl Drop for Domain {
        fn drop(&mut self) {
            self.owner.begin_close();
        }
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

    fn port(domain: &Domain, id: u64) -> ResidentDescriptorInput {
        ResidentDescriptorInput::Port(ResidentPortDescriptor {
            identity: domain.vm.mint_port(id).unwrap(),
        })
    }

    fn pid(domain: &Domain, id: u32, serial: u32) -> ResidentDescriptorInput {
        ResidentDescriptorInput::Pid(ResidentPidDescriptor {
            identity: domain.vm.mint_pid(id, serial).unwrap(),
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

    fn inhabited_input() -> FreshB5Input {
        FreshB5Input {
            young: direct_input(2, DirectStartShape::Boxed),
            old: direct_input(2, DirectStartShape::Cons),
            descriptors: vec![Some(flat_map(2)), Some(native_record(2))].into_boxed_slice(),
            descriptor_capacity: 2,
        }
    }

    fn all_admitted_input(domain: &Domain) -> FreshB5Input {
        FreshB5Input {
            young: direct_input_with_capacity(4, 6, DirectStartShape::Boxed),
            old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
            descriptors: vec![
                Some(big_int(ResidentBigIntSign::Negative, &[0x1234, 0x5678])),
                Some(float(42.25)),
                Some(reference(domain, [7, 8, 9])),
                Some(port(domain, 13)),
                Some(pid(domain, 17, 19)),
                Some(flat_map(2)),
                Some(native_record(2)),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 9,
        }
    }

    const RELOCATION_GROWTH: B5Growth = B5Growth {
        young_capacity: 9,
        old_capacity: 7,
        cold_capacity: 5,
    };

    const ALL_ADMITTED_GROWTH: B5Growth = B5Growth {
        young_capacity: 10,
        old_capacity: 8,
        cold_capacity: 12,
    };

    fn external_word(one_based_slot: u32) -> ExecutionWord {
        ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0).unwrap()
    }

    fn relocation_fixture(domain: &Domain) -> (B5Owner, Box<[ExecutionWord]>) {
        let input = FreshB5Input {
            young: direct_input_with_capacity(4, 6, DirectStartShape::Boxed),
            old: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
            descriptors: vec![Some(flat_map(2)), Some(native_record(2))].into_boxed_slice(),
            descriptor_capacity: 3,
        };
        let mut owner = B5Owner::build(&domain.lease, input).unwrap();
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

    fn all_admitted_relocation_fixture(domain: &Domain) -> (B5Owner, Box<[ExecutionWord]>) {
        let mut owner = B5Owner::build(&domain.lease, all_admitted_input(domain)).unwrap();
        let young = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let old = owner
            .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
            .unwrap();
        let big_int = external_word(1);
        let float = external_word(2);
        let reference = external_word(3);
        let port = external_word(4);
        let pid = external_word(5);
        let flat_map = external_word(6);
        let native_record = external_word(7);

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
            .overwrite_descriptor_child_for_test(NonZeroU32::new(6).unwrap(), 0, old)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(6).unwrap(), 1, big_int)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(6).unwrap(), 2, native_record)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(6).unwrap(), 3, flat_map)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(7).unwrap(), 0, young)
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(NonZeroU32::new(7).unwrap(), 1, flat_map)
            .unwrap();

        let roots = vec![
            young,
            young,
            old,
            big_int,
            float,
            reference,
            port,
            pid,
            flat_map,
            native_record,
            big_int,
        ]
        .into_boxed_slice();
        (owner, roots)
    }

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
        Port {
            reference: DescriptorReference,
            identity: Port,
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

    fn owner_projection_state(owner: &B5Owner) -> OwnerProjectionState {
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
                ResidentDescriptorView::Port(descriptor) => DescriptorProjectionState::Port {
                    reference,
                    identity: descriptor.identity.clone(),
                },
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

    fn execution_at(owner: &B5Owner, space: DirectSpace, index: usize) -> ExecutionWord {
        LiveB5Source::open(owner)
            .unwrap()
            .word(space, index)
            .unwrap()
            .decode_execution()
            .unwrap()
    }

    fn assert_relocated_root_rejection(
        domain: &Domain,
        root: impl FnOnce(&B5Owner) -> ExecutionWord,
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

    #[test]
    fn b5_layout_is_exact_and_variable_records_avoid_max_width_slots() {
        #[repr(C)]
        struct FixedMaximumWidthSlotCost {
            generation: u64,
            kind: u64,
            maximum_payload: [u64; 11],
        }

        assert_eq!(size_of::<B5Header>(), 32);
        assert_eq!(align_of::<B5Header>(), 8);
        assert_eq!(size_of::<CanonicalDescriptor>(), 48);
        assert_eq!(size_of::<ColdDescriptorSlot>(), 16);
        assert_eq!(size_of::<ResidentFlatMapDescriptor>(), 32);
        assert_eq!(size_of::<ResidentNativeRecordDescriptor>(), 88);
        assert_eq!(size_of::<FixedMaximumWidthSlotCost>(), 104);
        assert_eq!(
            size_of::<ColdDescriptorSlot>() + size_of::<ResidentFlatMapDescriptor>(),
            48
        );
        assert_eq!(
            size_of::<ColdDescriptorSlot>() + size_of::<ResidentNativeRecordDescriptor>(),
            size_of::<FixedMaximumWidthSlotCost>()
        );
        assert_eq!(size_of::<B5Owner>(), 8);
        assert_eq!(size_of::<Option<B5Handle>>(), 8);

        let empty = B5LayoutPlan::prepare(&FreshB5Input::empty()).unwrap();
        assert_eq!(empty.allocation.size(), 32);
        assert_eq!(empty.allocation.align(), 8);
        assert!(empty.descriptor_offset.is_none());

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
                B5FamilyAdmission::Deferred(DeferredFamilyDependency::ConcreteMagicManifestCarrier,),
                B5FamilyAdmission::Deferred(DeferredFamilyDependency::CallableGenerationCodeLease,),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPort),
                B5FamilyAdmission::Deferred(
                    DeferredFamilyDependency::ConcreteResourceManifestCarrier,
                ),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentPid),
                B5FamilyAdmission::DirectTuple,
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentFlatMap),
                B5FamilyAdmission::Deferred(DeferredFamilyDependency::PersistentMapStore),
                B5FamilyAdmission::Deferred(DeferredFamilyDependency::BinaryManifestAndVHeapLaws,),
                B5FamilyAdmission::Deferred(DeferredFamilyDependency::BinaryManifestAndVHeapLaws,),
                B5FamilyAdmission::Deferred(
                    DeferredFamilyDependency::PinnedMatchContextAndVHeapLaws,
                ),
                B5FamilyAdmission::ResidentDescriptor(DescriptorRecordKind::ResidentNativeRecord,),
            ]
        );
        assert_eq!(
            DescriptorRecordKind::ALL.map(DescriptorRecordKind::code),
            [0x81, 0x82, 0x83, 0x86, 0x88, 0x8a, 0x8f]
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
    fn b5_empty_owner_is_header_only_and_terminalizes_once() {
        let domain = Domain::new();

        reset_test_lifecycle();
        let owner = B5Owner::build(&domain.lease, FreshB5Input::empty()).unwrap();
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
        drop(B5Owner::build(&domain.lease, FreshB5Input::empty()).unwrap());
        assert_eq!(test_lifecycle().drop_terminalizations, 1);
        assert_eq!(test_lifecycle().deallocations, 1);

        reset_test_lifecycle();
        let exhausted = DescriptorSlotGeneration::for_test(NonZeroU64::MAX);
        assert_eq!(
            exhausted.successor(),
            Err(DescriptorSlotGenerationExhausted)
        );
        B5Owner::build(&domain.lease, FreshB5Input::empty())
            .unwrap()
            .terminalize_exhausted();
        assert_eq!(test_lifecycle().exhaustion_terminalizations, 1);
        assert_eq!(test_lifecycle().deallocations, 1);
    }

    #[test]
    fn b5_direct_projection_never_reads_the_cold_directory() {
        let domain = Domain::new();
        reset_test_lifecycle();
        let owner = B5Owner::build(&domain.lease, inhabited_input()).unwrap();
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
        } = owner
            .grow_stopped(roots, RELOCATION_GROWTH)
            .ok()
            .expect("the admitted graph grows successfully");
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
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(native_record_reference).unwrap() {
            ResidentDescriptorView::NativeRecord(descriptor) => {
                assert_eq!(descriptor.children.slots.as_ref(), [old, flat_map]);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_) => panic!("wrong concrete descriptor"),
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
    fn b5_miri_expanded_typed_families_relocate_mixed_cycles_and_aliases() {
        let domain = Domain::new();
        let (owner, roots) = all_admitted_relocation_fixture(&domain);
        let before = owner_projection_state(&owner);
        let original_base = before.base_address;
        let original_roots_address = roots.as_ptr().addr();
        let original_external_roots = roots[3..].to_vec();
        let references = (1..=7)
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
        } = owner
            .grow_stopped(roots, ALL_ADMITTED_GROWTH)
            .ok()
            .expect("the expanded exact typed graph relocates");
        let after = owner_projection_state(&owner);
        assert_ne!(after.base_address, original_base);
        assert_ne!(roots.as_ptr().addr(), original_roots_address);
        assert_eq!(&after.descriptors[..5], &before.descriptors[..5]);
        assert_eq!(roots[0], roots[1]);
        assert_eq!(&roots[3..], original_external_roots);

        let young = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let old = owner
            .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
            .unwrap();
        let big_int = external_word(1);
        let flat_map = external_word(6);
        let native_record = external_word(7);
        assert_eq!(roots[0], young);
        assert_eq!(roots[2], old);
        assert_eq!(execution_at(&owner, DirectSpace::Young, 1), old);
        assert_eq!(execution_at(&owner, DirectSpace::Young, 2), flat_map);
        assert_eq!(execution_at(&owner, DirectSpace::Young, 3), young);
        assert_eq!(execution_at(&owner, DirectSpace::Old, 0), young);
        assert_eq!(execution_at(&owner, DirectSpace::Old, 1), native_record);

        match owner.project_descriptor(references[0]).unwrap() {
            ResidentDescriptorView::BigInt(descriptor) => {
                assert_eq!(descriptor.sign, ResidentBigIntSign::Negative);
                assert_eq!(descriptor.limbs.as_ref(), [0x1234, 0x5678]);
            }
            ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[1]).unwrap() {
            ResidentDescriptorView::Float(descriptor) => {
                assert_eq!(f64::from_bits(descriptor.bits), 42.25);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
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
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[3]).unwrap() {
            ResidentDescriptorView::Port(descriptor) => {
                assert_eq!(descriptor.identity.local_parts(&domain.vm), Some(13));
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[4]).unwrap() {
            ResidentDescriptorView::Pid(descriptor) => {
                assert_eq!(descriptor.identity.local_parts(&domain.vm), Some((17, 19)));
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::FlatMap(_)
            | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[5]).unwrap() {
            ResidentDescriptorView::FlatMap(descriptor) => assert_eq!(
                descriptor.children.slots.as_ref(),
                [old, big_int, native_record, flat_map]
            ),
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
        }
        match owner.project_descriptor(references[6]).unwrap() {
            ResidentDescriptorView::NativeRecord(descriptor) => {
                assert_eq!(descriptor.children.slots.as_ref(), [young, flat_map]);
            }
            ResidentDescriptorView::BigInt(_)
            | ResidentDescriptorView::Float(_)
            | ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_) => panic!("wrong concrete descriptor"),
        }

        assert_eq!(report.roots_rewritten, 11);
        assert_eq!(report.interior_words_rewritten, 11);
        assert_eq!(report.direct_references_rewritten, 8);
        assert_eq!(report.cold_references_validated, 14);
        assert_eq!(report.region_set_allocations_live_before_swap, 2);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, 1);
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 7);
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 1);
        owner.close();
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.deallocations, 2);
        assert_eq!(snapshot.initialized_records_dropped, 14);
        assert_eq!(snapshot.close_terminalizations, 1);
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

        let foreign_owner = B5Owner::build(&domain.lease, inhabited_input()).unwrap();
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
        let owner = B5Owner::build(&domain.lease, FreshB5Input::empty()).unwrap();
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
            descriptors: Box::new([]),
            descriptor_capacity: 0,
        };
        let unsupported_owner = B5Owner::build(&domain.lease, unsupported_input).unwrap();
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
    fn b5_direct_scanner_rejects_every_descriptor_and_deferred_family_typed() {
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
            descriptors: Box::new([]),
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
                ObjectKind::Port,
                MigrationTermFamily::Port,
                DescriptorRecordKind::ResidentPort,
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
                ObjectKind::NativeRecord,
                MigrationTermFamily::NativeRecord,
                DescriptorRecordKind::ResidentNativeRecord,
            ),
        ] {
            let owner = B5Owner::build(&domain.lease, input_for(kind)).unwrap();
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

        for (kind, family, dependency) in [
            (
                ObjectKind::MagicRef,
                MigrationTermFamily::MagicRef,
                DeferredFamilyDependency::ConcreteMagicManifestCarrier,
            ),
            (
                ObjectKind::Fun,
                MigrationTermFamily::Fun,
                DeferredFamilyDependency::CallableGenerationCodeLease,
            ),
            (
                ObjectKind::Resource,
                MigrationTermFamily::Resource,
                DeferredFamilyDependency::ConcreteResourceManifestCarrier,
            ),
            (
                ObjectKind::HamtMap,
                MigrationTermFamily::HamtMap,
                DeferredFamilyDependency::PersistentMapStore,
            ),
            (
                ObjectKind::Binary,
                MigrationTermFamily::Binary,
                DeferredFamilyDependency::BinaryManifestAndVHeapLaws,
            ),
            (
                ObjectKind::BitBinary,
                MigrationTermFamily::BitBinary,
                DeferredFamilyDependency::BinaryManifestAndVHeapLaws,
            ),
            (
                ObjectKind::MatchContext,
                MigrationTermFamily::MatchContext,
                DeferredFamilyDependency::PinnedMatchContextAndVHeapLaws,
            ),
        ] {
            let owner = B5Owner::build(&domain.lease, input_for(kind)).unwrap();
            let before = owner_projection_state(&owner);
            let failure = owner
                .grow_stopped(Box::new([]), growth)
                .err()
                .expect("a deferred family cannot publish a replacement");
            match failure.rejection {
                B5RelocationRejection::DeferredFamily {
                    space,
                    index,
                    family: observed_family,
                    dependency: observed_dependency,
                } => {
                    assert_eq!(space, DirectSpace::Young);
                    assert_eq!(index, 0);
                    assert_eq!(observed_family, family);
                    assert_eq!(observed_dependency, dependency);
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
        for one_based_slot in 1..=7 {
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
                expected_candidate_drops + 7
            );
            assert_eq!(snapshot.close_terminalizations, 1);
        }
    }

    #[test]
    fn b5_miri_expanded_build_faults_drop_only_initialized_typed_records() {
        let domain = Domain::new();
        let mut faults = Vec::new();
        for one_based_slot in 1..=7 {
            faults.push((
                BuildFaultPoint::AfterDescriptorRecord(one_based_slot),
                one_based_slot,
            ));
            faults.push((
                BuildFaultPoint::AfterDescriptorSlot(one_based_slot),
                one_based_slot,
            ));
        }
        faults.push((BuildFaultPoint::BeforePublication, 7));

        for (fault, expected_drops) in faults {
            reset_test_lifecycle();
            let rejection =
                B5Owner::build_with_fault(&domain.lease, all_admitted_input(&domain), fault)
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
        let owner = B5Owner::build(&domain.lease, inhabited_input()).unwrap();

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
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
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

        let foreign_owner = B5Owner::build(&domain.lease, inhabited_input()).unwrap();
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
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::FlatMap(_) => panic!("wrong concrete descriptor"),
        }
        owner.close();
    }

    #[test]
    fn b5_payload_corruption_is_not_control_corruption_and_still_retires() {
        let domain = Domain::new();
        reset_test_lifecycle();
        let mut owner = B5Owner::build(&domain.lease, inhabited_input()).unwrap();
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
            let rejection = B5Owner::build_with_fault(&domain.lease, inhabited_input(), fault)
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
        let layout_rejection = B5Owner::build_with_fault(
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
        let slot_rejection = B5Owner::build_with_fault(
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
        let owner = B5Owner::build(&domain.lease, inhabited_input()).unwrap();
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
        fn b5_checked_layout_and_projection_match_safe_inputs(
            young_len in 0_usize..32,
            old_len in 0_usize..32,
            flat_pairs in prop::collection::vec(0_usize..8, 0..6),
        ) {
            let domain = Domain::new();
            let descriptors = flat_pairs
                .iter()
                .copied()
                .map(|pairs| Some(flat_map(pairs)))
                .collect::<Vec<_>>()
                .into_boxed_slice();
            let input = FreshB5Input {
                young: direct_input(young_len, DirectStartShape::Boxed),
                old: direct_input(old_len, DirectStartShape::Boxed),
                descriptors,
                descriptor_capacity: flat_pairs.len(),
            };
            let expected_size = B5LayoutPlan::prepare(&input).unwrap().allocation.size();
            let owner = B5Owner::build(&domain.lease, input).unwrap();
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
                    | ResidentDescriptorView::Port(_)
                    | ResidentDescriptorView::Pid(_)
                    | ResidentDescriptorView::NativeRecord(_) => prop_assert!(false),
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
            let descriptors = flat_pairs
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
                descriptors,
                descriptor_capacity: cold_capacity,
            };
            let owner = B5Owner::build(&domain.lease, input).unwrap();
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
                    | ResidentDescriptorView::Port(_)
                    | ResidentDescriptorView::Pid(_)
                    | ResidentDescriptorView::NativeRecord(_) => prop_assert!(false),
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
            input.descriptors[0] = Some(big_int(sign, &limbs));
            input.descriptors[1] = Some(float(f64::from_bits(float_bits)));
            let owner = B5Owner::build(&domain.lease, input).unwrap();
            let young = owner
                .direct_execution_word_for_test(
                    DirectSpace::Young,
                    0,
                    DirectKind::Boxed,
                )
                .unwrap();
            let roots = std::iter::once(young)
                .chain((1..=7).map(external_word))
                .collect::<Vec<_>>()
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
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Pid(_)
                | ResidentDescriptorView::FlatMap(_)
                | ResidentDescriptorView::NativeRecord(_) => prop_assert!(false),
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
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Pid(_)
                | ResidentDescriptorView::FlatMap(_)
                | ResidentDescriptorView::NativeRecord(_) => prop_assert!(false),
            }
            success.owner.close();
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
            descriptors: Box::new([]),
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
            descriptors: Box::new([]),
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
