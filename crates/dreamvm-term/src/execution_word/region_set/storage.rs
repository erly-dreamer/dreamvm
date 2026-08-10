//! Canonical coallocated B5 storage precursor.
//!
//! This private module owns the raw allocation and destruction mechanics that
//! ADR 0049 selects for the eventual production `RegionSetOwner`. It remains
//! unreachable from `ProcessHeap`: only module-local tests can construct it.
//! The packet closes fresh allocation, qualified cold-record projection,
//! rollback, and terminal teardown. It deliberately does not claim growth,
//! relocation, attachment, or complete term-family coverage.

#![allow(
    dead_code,
    reason = "the B5 precursor remains private until the atomic holder cutover"
)]

use core::mem::{align_of, size_of};
use core::num::NonZeroU64;
use core::ptr::NonNull;
use std::alloc::{Layout, alloc, dealloc};
use std::num::NonZeroU32;

use crate::AtomIndex;

use super::super::term_domain::{
    PublicationTargetMarker, SchedulerTermLease, TermDomainClockRejection,
};
use super::super::{
    ExecutionWord, MAX_EXECUTION_EXTERNAL_OWNER_SLOT, MAX_PROCESS_HEAP_WORDS, ObjectStorageControl,
    ObjectStorageWord, RegionOwnerGeneration, TermScopeEpoch,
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
    FlatMap(ResidentFlatMapDescriptor),
    NativeRecord(ResidentNativeRecordDescriptor),
}

impl ResidentDescriptorInput {
    const fn kind(&self) -> DescriptorRecordKind {
        match self {
            Self::FlatMap(_) => DescriptorRecordKind::ResidentFlatMap,
            Self::NativeRecord(_) => DescriptorRecordKind::ResidentNativeRecord,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum DescriptorRecordKind {
    ResidentFlatMap = 1,
    ResidentNativeRecord = 2,
}

impl DescriptorRecordKind {
    const ALL: [Self; 2] = [Self::ResidentFlatMap, Self::ResidentNativeRecord];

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
            Self::ResidentFlatMap => Layout::new::<ResidentFlatMapDescriptor>(),
            Self::ResidentNativeRecord => Layout::new::<ResidentNativeRecordDescriptor>(),
        }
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
    assert!(size_of::<DescriptorSlotGeneration>() == 8);
    assert!(size_of::<PackedDescriptorRecordLocator>() == 8);
    assert!(size_of::<ColdDescriptorSlot>() == 16);
    assert!(align_of::<ColdDescriptorSlot>() == 8);
    assert!(size_of::<ResidentChildren>() == 16);
    assert!(size_of::<ResidentFlatMapDescriptor>() == 32);
    assert!(size_of::<ResidentNativeRecordDescriptor>() == 88);
};

/// Plain logical geometry retained in every inhabited B5 allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
}

impl FreshDirectInput {
    fn empty() -> Self {
        Self {
            words: Box::new([]),
            starts: Box::new([]),
        }
    }

    fn len(&self) -> usize {
        self.words.len()
    }
}

struct FreshB5Input {
    young: FreshDirectInput,
    old: FreshDirectInput,
    descriptors: Box<[Option<ResidentDescriptorInput>]>,
}

impl FreshB5Input {
    fn empty() -> Self {
        Self {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            descriptors: Box::new([]),
        }
    }

    fn is_empty(&self) -> bool {
        self.young.len() == 0 && self.old.len() == 0 && self.descriptors.is_empty()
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
        if input.descriptors.len() > MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize {
            return Err(B5BuildRejection::ColdSlotLimitExceeded(
                input.descriptors.len(),
            ));
        }

        let header = Layout::new::<B5Header>();
        if input.is_empty() {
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
        }

        let (layout, descriptor_offset) = extend(header, Layout::new::<CanonicalDescriptor>())?;
        let (layout, young_words_offset) = extend(
            layout,
            array_layout::<ObjectStorageWord>(input.young.len())?,
        )?;
        let young_start_bytes = packed_start_bytes(input.young.len())?;
        let (layout, young_starts_offset) = extend(layout, array_layout::<u8>(young_start_bytes)?)?;
        let (layout, old_words_offset) =
            extend(layout, array_layout::<ObjectStorageWord>(input.old.len())?)?;
        let old_start_bytes = packed_start_bytes(input.old.len())?;
        let (layout, old_starts_offset) = extend(layout, array_layout::<u8>(old_start_bytes)?)?;
        let (mut layout, cold_slots_offset) = extend(
            layout,
            array_layout::<ColdDescriptorSlot>(input.descriptors.len())?,
        )?;

        let mut records = Vec::new();
        records
            .try_reserve_exact(input.descriptors.len())
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        for input_record in &input.descriptors {
            let record = input_record
                .as_ref()
                .ok_or(B5BuildRejection::MissingDescriptorInput)?;
            let kind = record.kind();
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
            young_capacity: input.young.len(),
            old_len: input.old.len(),
            old_capacity: input.old.len(),
            cold_len: input.descriptors.len(),
            cold_capacity: input.descriptors.len(),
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
    if u64::try_from(input.words.len()).map_or(true, |len| len > MAX_PROCESS_HEAP_WORDS) {
        return Err(B5BuildRejection::DirectWordLimitExceeded {
            space,
            words: input.words.len(),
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
    if descriptor.young_len != descriptor.young_capacity {
        return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
    }
    if descriptor.old_len != descriptor.old_capacity {
        return Err(B5ProjectionRejection::InvalidCanonicalDescriptor);
    }
    if descriptor.cold_len != descriptor.cold_capacity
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
    FlatMapChildCount { pair_count: usize, children: usize },
    NativeRecordChildCount { field_names: usize, children: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DescriptorPayloadRejection {
    ChildCountOverflow,
    FlatMapChildCount { pair_count: usize, children: usize },
    NativeRecordChildCount { field_names: usize, children: usize },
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
    InvalidDirectStart {
        space: DirectSpace,
        index: usize,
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

        initialize_direct_words(&mut draft, DirectSpace::Young, &input.young.words, &faults)?;
        initialize_start_bytes(&mut draft, DirectSpace::Young, &input.young.starts, &faults)?;
        initialize_direct_words(&mut draft, DirectSpace::Old, &input.old.words, &faults)?;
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

#[derive(Clone, Copy)]
struct DescriptorReference {
    one_based_slot: NonZeroU32,
    owner_generation: RegionOwnerGeneration,
    scope_epoch: TermScopeEpoch,
    generation: DescriptorSlotGeneration,
    kind: DescriptorRecordKind,
}

enum ResidentDescriptorView<'owner> {
    FlatMap(&'owner ResidentFlatMapDescriptor),
    NativeRecord(&'owner ResidentNativeRecordDescriptor),
}

fn initialize_direct_words(
    draft: &mut B5Draft,
    space: DirectSpace,
    words: &[ObjectStorageWord],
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
    for (index, word) in words.iter().copied().enumerate() {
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
    match (plan.kind, record) {
        (DescriptorRecordKind::ResidentFlatMap, ResidentDescriptorInput::FlatMap(record)) => {
            // SAFETY: caller validated the concrete kind, exact offset,
            // alignment, extent, and one-time initialization.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentFlatMapDescriptor>()
                    .write(record);
            }
        }
        (
            DescriptorRecordKind::ResidentNativeRecord,
            ResidentDescriptorInput::NativeRecord(record),
        ) => {
            // SAFETY: caller validated the concrete kind, exact offset,
            // alignment, extent, and one-time initialization.
            unsafe {
                base.as_ptr()
                    .add(plan.offset)
                    .cast::<ResidentNativeRecordDescriptor>()
                    .write(record);
            }
        }
        _ => unreachable!("the safe preparation plan fixes each concrete record kind"),
    }
}

unsafe fn drop_descriptor_record(base: NonNull<u8>, plan: DescriptorRecordPlan) {
    match plan.kind {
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
        _runtime_owner: VmIdentityRuntimeOwner,
        owner: super::super::super::term_domain::TermDomainOwner,
        lease: SchedulerTermLease,
    }

    impl Domain {
        fn new() -> Self {
            let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
            let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
            Self {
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

    fn nil_word() -> ExecutionWord {
        ExecutionWord::nil()
    }

    fn direct_input(len: usize, first: DirectStartShape) -> FreshDirectInput {
        if len == 0 {
            return FreshDirectInput::empty();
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
        }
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
            ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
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
            ResidentDescriptorView::FlatMap(_) => panic!("wrong concrete descriptor"),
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
                    ResidentDescriptorView::NativeRecord(_) => prop_assert!(false),
                }
            }
            owner.close();
        }
    }

    #[test]
    fn descriptor_inputs_reject_inexact_child_ownership() {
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
            },
            old: FreshDirectInput::empty(),
            descriptors: Box::new([]),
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
            },
            old: FreshDirectInput::empty(),
            descriptors: Box::new([]),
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
