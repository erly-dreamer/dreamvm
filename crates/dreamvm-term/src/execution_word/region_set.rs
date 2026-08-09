//! Private term-only owner core for the selected RegionSet contract.
//!
//! This module is deliberately narrower than a usable heap backend. It owns
//! two stable direct-address spaces, a publication-target marker, and a lazy
//! cold attachment directory as one move-only value. It does not install a
//! Fragment, issue attached authority, project a term publicly, scan object
//! fields, or participate in collection, retirement, or slot reuse.
//!
//! The direct-start index and cold page geometry are prototype inputs rather
//! than selected policy. In particular, the implementation does not choose a
//! production block-growth rule or a fixed attachment-page size.

#![allow(
    dead_code,
    reason = "slice 4a proves the private RegionSet owner before production embedding"
)]

use core::mem::size_of;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};

use super::term_domain::{
    PublicationTargetClaim, PublicationTargetMarker, SchedulerTermLease, TermDomainClockRejection,
};
use super::{
    DirectKind, DirectReference, MAX_EXECUTION_EXTERNAL_OWNER_SLOT, ObjectStorageControl,
    ObjectStorageWord,
};

/// Move-only term-only owner core for the selected RegionSet contract.
///
/// This proof type has no public constructor or projection surface. It is not
/// embedded in `ProcessHeap`, and its private layout is not a stable contract.
#[doc(hidden)]
pub struct RegionSetOwner {
    marker: PublicationTargetMarker,
    young: DirectProcessSpace,
    old: DirectProcessSpace,
    cold: ColdAttachmentDirectory,
}

impl RegionSetOwner {
    fn from_prototypes(
        lease: &SchedulerTermLease,
        geometry: RegionSetPrototypeGeometry,
        young: DirectProcessSpacePrototype,
        old: DirectProcessSpacePrototype,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        let young = young.build(geometry.direct_start_index)?;
        let old = old.build(geometry.direct_start_index)?;
        let cold = ColdAttachmentDirectory::new(geometry.attachment_page)?;
        let marker = lease.mint_publication_target_marker()?;
        Ok(Self {
            marker,
            young,
            old,
            cold,
        })
    }

    fn empty(
        lease: &SchedulerTermLease,
        geometry: RegionSetPrototypeGeometry,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        Self::from_prototypes(
            lease,
            geometry,
            DirectProcessSpacePrototype::empty(),
            DirectProcessSpacePrototype::empty(),
        )
    }

    fn claim(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PublicationTargetClaim, TermDomainClockRejection> {
        self.marker.claim(lease)
    }

    fn validate_direct(
        &self,
        reference: DirectReference,
    ) -> Result<DirectObjectLocus, DirectProjectionRejection> {
        match self
            .young
            .validate_direct(ProcessSpaceKind::Young, reference)
        {
            DirectSpaceValidation::Valid(locus) => return Ok(locus),
            DirectSpaceValidation::Rejected(rejection) => return Err(rejection),
            DirectSpaceValidation::Outside => {}
        }
        match self.old.validate_direct(ProcessSpaceKind::Old, reference) {
            DirectSpaceValidation::Valid(locus) => Ok(locus),
            DirectSpaceValidation::Rejected(rejection) => Err(rejection),
            DirectSpaceValidation::Outside => Err(DirectProjectionRejection::OutsideDirectSpaces),
        }
    }

    fn allocation_report(
        &self,
    ) -> Result<RegionSetOwnerAllocationReport, RegionSetAccountingOverflow> {
        let young = self.young.allocation_report()?;
        let old = self.old.allocation_report()?;
        let cold = self.cold.allocation_report()?;
        let direct_requested_bytes = checked_sum([
            young.word_storage_requested_bytes,
            young.start_index_requested_bytes,
            old.word_storage_requested_bytes,
            old.start_index_requested_bytes,
        ])?;
        let cold_requested_bytes = checked_sum([
            cold.directory_requested_bytes,
            cold.page_storage_requested_bytes,
        ])?;
        let requested_bytes = direct_requested_bytes
            .checked_add(cold_requested_bytes)
            .ok_or(RegionSetAccountingOverflow)?;
        let requested_allocations = checked_sum([
            young.requested_allocations,
            old.requested_allocations,
            cold.requested_allocations,
        ])?;
        Ok(RegionSetOwnerAllocationReport {
            owner_inline_bytes: size_of::<Self>(),
            young,
            old,
            cold,
            direct_requested_bytes,
            cold_requested_bytes,
            requested_bytes,
            requested_allocations,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionSetOwnerBuildRejection {
    DirectSpace(DirectProcessSpaceRejection),
    AttachmentGeometry(AttachmentGeometryRejection),
    TermDomain(TermDomainClockRejection),
}

impl From<DirectProcessSpaceRejection> for RegionSetOwnerBuildRejection {
    fn from(rejection: DirectProcessSpaceRejection) -> Self {
        Self::DirectSpace(rejection)
    }
}

impl From<AttachmentGeometryRejection> for RegionSetOwnerBuildRejection {
    fn from(rejection: AttachmentGeometryRejection) -> Self {
        Self::AttachmentGeometry(rejection)
    }
}

impl From<TermDomainClockRejection> for RegionSetOwnerBuildRejection {
    fn from(rejection: TermDomainClockRejection) -> Self {
        Self::TermDomain(rejection)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionSetPrototypeGeometry {
    attachment_page: AttachmentPageGeometry,
    direct_start_index: DirectStartIndexPrototype,
}

impl RegionSetPrototypeGeometry {
    fn new(
        attachment_slots_per_page: NonZeroUsize,
        direct_start_index: DirectStartIndexPrototype,
    ) -> Result<Self, AttachmentGeometryRejection> {
        Ok(Self {
            attachment_page: AttachmentPageGeometry::new(attachment_slots_per_page)?,
            direct_start_index,
        })
    }
}

/// Replaceable O(1) index prototype, not a selected production layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectStartIndexPrototype {
    DenseBytePerWord,
}

#[derive(Debug)]
struct DirectProcessSpacePrototype {
    words: Vec<ObjectStorageWord>,
    starts: Vec<DirectStartShape>,
}

impl DirectProcessSpacePrototype {
    fn empty() -> Self {
        Self {
            words: Vec::new(),
            starts: Vec::new(),
        }
    }

    fn new(words: Vec<ObjectStorageWord>, starts: Vec<DirectStartShape>) -> Self {
        Self { words, starts }
    }

    fn build(
        self,
        prototype: DirectStartIndexPrototype,
    ) -> Result<DirectProcessSpace, DirectProcessSpaceRejection> {
        if self.words.len() != self.starts.len() {
            return Err(DirectProcessSpaceRejection::IndexLengthMismatch {
                word_count: self.words.len(),
                index_count: self.starts.len(),
            });
        }
        validate_direct_starts(&self.words, &self.starts)?;
        Ok(DirectProcessSpace {
            words: self.words.into_boxed_slice(),
            starts: DirectStartIndex::from_prototype(prototype, self.starts),
        })
    }
}

#[derive(Debug)]
struct DirectProcessSpace {
    words: Box<[ObjectStorageWord]>,
    starts: DirectStartIndex,
}

impl DirectProcessSpace {
    fn validate_direct(
        &self,
        space: ProcessSpaceKind,
        reference: DirectReference,
    ) -> DirectSpaceValidation {
        let Some(word_index) = self.word_index(reference.address()) else {
            return DirectSpaceValidation::Outside;
        };
        let Some(shape) = self.starts.shape(word_index) else {
            return DirectSpaceValidation::Rejected(DirectProjectionRejection::NotObjectStart {
                space,
                word_index,
            });
        };
        if shape.kind() != reference.kind() {
            return DirectSpaceValidation::Rejected(DirectProjectionRejection::ShapeMismatch {
                space,
                word_index,
                indexed: shape.kind(),
                encoded: reference.kind(),
            });
        }
        DirectSpaceValidation::Valid(DirectObjectLocus {
            space,
            word_index,
            kind: shape.kind(),
        })
    }

    fn word_index(&self, address: u64) -> Option<usize> {
        if self.words.is_empty() {
            return None;
        }
        let base = u64::try_from(self.words.as_ptr().addr()).ok()?;
        let bytes = u64::try_from(self.words.len())
            .ok()?
            .checked_mul(u64::try_from(size_of::<ObjectStorageWord>()).ok()?)?;
        let end = base.checked_add(bytes)?;
        if !(base..end).contains(&address) {
            return None;
        }
        let byte_offset = address.checked_sub(base)?;
        let word_bytes = u64::try_from(size_of::<ObjectStorageWord>()).ok()?;
        if byte_offset % word_bytes != 0 {
            return None;
        }
        usize::try_from(byte_offset / word_bytes).ok()
    }

    fn allocation_report(
        &self,
    ) -> Result<DirectSpaceAllocationReport, RegionSetAccountingOverflow> {
        let word_storage_requested_bytes =
            requested_slice_bytes::<ObjectStorageWord>(self.words.len())?;
        let start_index_requested_bytes = self.starts.requested_bytes()?;
        let requested_allocations = usize::from(!self.words.is_empty())
            .checked_add(self.starts.requested_allocations())
            .ok_or(RegionSetAccountingOverflow)?;
        Ok(DirectSpaceAllocationReport {
            word_count: self.words.len(),
            indexed_word_count: self.starts.len(),
            word_storage_requested_bytes,
            start_index_requested_bytes,
            requested_allocations,
        })
    }
}

#[derive(Debug)]
enum DirectStartIndex {
    PrototypeDenseByte(Box<[DirectStartShape]>),
}

impl DirectStartIndex {
    fn from_prototype(prototype: DirectStartIndexPrototype, starts: Vec<DirectStartShape>) -> Self {
        match prototype {
            DirectStartIndexPrototype::DenseBytePerWord => {
                Self::PrototypeDenseByte(starts.into_boxed_slice())
            }
        }
    }

    fn shape(&self, word_index: usize) -> Option<DirectObjectShape> {
        match self {
            Self::PrototypeDenseByte(starts) => starts.get(word_index).copied()?.object_shape(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::PrototypeDenseByte(starts) => starts.len(),
        }
    }

    fn requested_bytes(&self) -> Result<usize, RegionSetAccountingOverflow> {
        match self {
            Self::PrototypeDenseByte(starts) => {
                requested_slice_bytes::<DirectStartShape>(starts.len())
            }
        }
    }

    fn requested_allocations(&self) -> usize {
        usize::from(self.len() != 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum DirectStartShape {
    None,
    Boxed,
    Cons,
}

impl DirectStartShape {
    const fn object_shape(self) -> Option<DirectObjectShape> {
        match self {
            Self::None => None,
            Self::Boxed => Some(DirectObjectShape::Boxed),
            Self::Cons => Some(DirectObjectShape::Cons),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectObjectShape {
    Boxed,
    Cons,
}

impl DirectObjectShape {
    const fn kind(self) -> DirectKind {
        match self {
            Self::Boxed => DirectKind::Boxed,
            Self::Cons => DirectKind::Cons,
        }
    }
}

fn validate_direct_starts(
    words: &[ObjectStorageWord],
    starts: &[DirectStartShape],
) -> Result<(), DirectProcessSpaceRejection> {
    let owner_words =
        u64::try_from(words.len()).map_err(|_| DirectProcessSpaceRejection::ArithmeticOverflow)?;
    let mut occupied_until = 0_usize;
    for (word_index, shape) in starts.iter().copied().enumerate() {
        let Some(shape) = shape.object_shape() else {
            continue;
        };
        if word_index < occupied_until {
            return Err(DirectProcessSpaceRejection::OverlappingObjectStart {
                word_index,
                occupied_until,
            });
        }
        let end = match shape {
            DirectObjectShape::Boxed => {
                let Ok(ObjectStorageControl::Header(header)) = words[word_index].decode_control()
                else {
                    return Err(DirectProcessSpaceRejection::BoxedStartWithoutHeader {
                        word_index,
                    });
                };
                usize::try_from(
                    header
                        .checked_end_word(
                            u64::try_from(word_index)
                                .map_err(|_| DirectProcessSpaceRejection::ArithmeticOverflow)?,
                            owner_words,
                        )
                        .map_err(|_| DirectProcessSpaceRejection::ObjectOutsideSpace {
                            word_index,
                        })?,
                )
                .map_err(|_| DirectProcessSpaceRejection::ArithmeticOverflow)?
            }
            DirectObjectShape::Cons => word_index
                .checked_add(2)
                .filter(|end| *end <= words.len())
                .ok_or(DirectProcessSpaceRejection::ObjectOutsideSpace { word_index })?,
        };
        occupied_until = end;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectProcessSpaceRejection {
    IndexLengthMismatch {
        word_count: usize,
        index_count: usize,
    },
    OverlappingObjectStart {
        word_index: usize,
        occupied_until: usize,
    },
    BoxedStartWithoutHeader {
        word_index: usize,
    },
    ObjectOutsideSpace {
        word_index: usize,
    },
    ArithmeticOverflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessSpaceKind {
    Young,
    Old,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectObjectLocus {
    space: ProcessSpaceKind,
    word_index: usize,
    kind: DirectKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectProjectionRejection {
    OutsideDirectSpaces,
    NotObjectStart {
        space: ProcessSpaceKind,
        word_index: usize,
    },
    ShapeMismatch {
        space: ProcessSpaceKind,
        word_index: usize,
        indexed: DirectKind,
        encoded: DirectKind,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectSpaceValidation {
    Outside,
    Valid(DirectObjectLocus),
    Rejected(DirectProjectionRejection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AttachmentPageGeometry {
    slots_per_page: NonZeroUsize,
}

impl AttachmentPageGeometry {
    fn new(slots_per_page: NonZeroUsize) -> Result<Self, AttachmentGeometryRejection> {
        if slots_per_page.get()
            > usize::try_from(MAX_EXECUTION_EXTERNAL_OWNER_SLOT)
                .map_err(|_| AttachmentGeometryRejection::SlotCountOutOfRange)?
        {
            return Err(AttachmentGeometryRejection::SlotCountOutOfRange);
        }
        requested_slice_bytes::<AttachmentSlotState>(slots_per_page.get())
            .map_err(|_| AttachmentGeometryRejection::RequestedBytesOverflow)?;
        Ok(Self { slots_per_page })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentGeometryRejection {
    SlotCountOutOfRange,
    RequestedBytesOverflow,
}

#[derive(Debug)]
struct ColdAttachmentDirectory {
    geometry: AttachmentPageGeometry,
    next_slot: AttachmentSlotCursor,
    pages: Vec<Box<[AttachmentSlotState]>>,
}

impl ColdAttachmentDirectory {
    fn new(geometry: AttachmentPageGeometry) -> Result<Self, AttachmentGeometryRejection> {
        requested_slice_bytes::<AttachmentSlotState>(geometry.slots_per_page.get())
            .map_err(|_| AttachmentGeometryRejection::RequestedBytesOverflow)?;
        Ok(Self {
            geometry,
            next_slot: AttachmentSlotCursor::new(),
            pages: Vec::new(),
        })
    }

    fn reserve_vacant_slot(&mut self) -> Result<AttachmentSlot, AttachmentDirectoryRejection> {
        let slot = self
            .next_slot
            .peek()
            .ok_or(AttachmentDirectoryRejection::SlotExhausted)?;
        let zero_based = usize::try_from(slot.get().get() - 1)
            .map_err(|_| AttachmentDirectoryRejection::CapacityOverflow)?;
        let page_index = zero_based / self.geometry.slots_per_page.get();
        while self.pages.len() <= page_index {
            self.allocate_vacant_page()?;
        }
        self.next_slot
            .issue()
            .ok_or(AttachmentDirectoryRejection::SlotExhausted)
    }

    fn allocate_vacant_page(&mut self) -> Result<(), AttachmentDirectoryRejection> {
        let slot_count = self.geometry.slots_per_page.get();
        let mut page = Vec::new();
        page.try_reserve_exact(slot_count)
            .map_err(|_| AttachmentDirectoryRejection::AllocationFailed)?;
        for _ in 0..slot_count {
            page.push(AttachmentSlotState::Vacant(VacantAttachmentSlot::new()));
        }
        self.pages
            .try_reserve_exact(1)
            .map_err(|_| AttachmentDirectoryRejection::AllocationFailed)?;
        self.pages.push(page.into_boxed_slice());
        Ok(())
    }

    fn allocation_report(
        &self,
    ) -> Result<ColdDirectoryAllocationReport, RegionSetAccountingOverflow> {
        let directory_requested_bytes =
            requested_slice_bytes::<Box<[AttachmentSlotState]>>(self.pages.capacity())?;
        let page_storage_requested_bytes = self.pages.iter().try_fold(0_usize, |total, page| {
            total
                .checked_add(requested_slice_bytes::<AttachmentSlotState>(page.len())?)
                .ok_or(RegionSetAccountingOverflow)
        })?;
        let slot_capacity = self.pages.iter().try_fold(0_usize, |total, page| {
            total
                .checked_add(page.len())
                .ok_or(RegionSetAccountingOverflow)
        })?;
        let requested_allocations = usize::from(self.pages.capacity() != 0)
            .checked_add(self.pages.len())
            .ok_or(RegionSetAccountingOverflow)?;
        Ok(ColdDirectoryAllocationReport {
            page_count: self.pages.len(),
            slot_capacity,
            directory_requested_bytes,
            page_storage_requested_bytes,
            requested_allocations,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentDirectoryRejection {
    SlotExhausted,
    CapacityOverflow,
    AllocationFailed,
}

#[derive(Debug)]
enum AttachmentSlotState {
    Vacant(VacantAttachmentSlot),
    Occupied(OccupiedAttachmentSlot),
}

#[derive(Debug)]
struct VacantAttachmentSlot {
    next_generation: AttachmentGenerationCursor,
}

impl VacantAttachmentSlot {
    fn new() -> Self {
        Self {
            next_generation: AttachmentGenerationCursor::new(),
        }
    }
}

/// Structurally impossible in 4a. A later atomic attachment slice supplies
/// the closed payload family together with the authority that can create it.
#[derive(Debug)]
struct OccupiedAttachmentSlot {
    generation: AttachmentGeneration,
    payload: RegionAttachment,
}

#[derive(Debug)]
enum RegionAttachment {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AttachmentSlot(NonZeroU32);

impl AttachmentSlot {
    const fn get(self) -> NonZeroU32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentSlotCursor {
    Next(NonZeroU32),
    Exhausted,
}

impl AttachmentSlotCursor {
    fn new() -> Self {
        Self::Next(NonZeroU32::MIN)
    }

    #[cfg(test)]
    fn starting_at(next: NonZeroU32) -> Self {
        assert!(next.get() <= MAX_EXECUTION_EXTERNAL_OWNER_SLOT);
        Self::Next(next)
    }

    const fn peek(self) -> Option<AttachmentSlot> {
        match self {
            Self::Next(next) => Some(AttachmentSlot(next)),
            Self::Exhausted => None,
        }
    }

    fn issue(&mut self) -> Option<AttachmentSlot> {
        let current = self.peek()?;
        *self = if current.get().get() == MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
            Self::Exhausted
        } else {
            Self::Next(
                NonZeroU32::new(current.get().get().checked_add(1)?)
                    .expect("a checked increment of a nonzero slot stays nonzero"),
            )
        };
        Some(current)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AttachmentGeneration(NonZeroU64);

impl AttachmentGeneration {
    const fn get(self) -> NonZeroU64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentGenerationCursor {
    Next(NonZeroU64),
    Exhausted,
}

impl AttachmentGenerationCursor {
    fn new() -> Self {
        Self::Next(NonZeroU64::MIN)
    }

    #[cfg(test)]
    fn starting_at(next: NonZeroU64) -> Self {
        Self::Next(next)
    }

    fn issue(&mut self) -> Option<AttachmentGeneration> {
        let Self::Next(current) = *self else {
            return None;
        };
        *self = match current.get().checked_add(1).and_then(NonZeroU64::new) {
            Some(next) => Self::Next(next),
            None => Self::Exhausted,
        };
        Some(AttachmentGeneration(current))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectSpaceAllocationReport {
    word_count: usize,
    indexed_word_count: usize,
    word_storage_requested_bytes: usize,
    start_index_requested_bytes: usize,
    requested_allocations: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ColdDirectoryAllocationReport {
    page_count: usize,
    slot_capacity: usize,
    directory_requested_bytes: usize,
    page_storage_requested_bytes: usize,
    requested_allocations: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionSetOwnerAllocationReport {
    owner_inline_bytes: usize,
    young: DirectSpaceAllocationReport,
    old: DirectSpaceAllocationReport,
    cold: ColdDirectoryAllocationReport,
    direct_requested_bytes: usize,
    cold_requested_bytes: usize,
    requested_bytes: usize,
    requested_allocations: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionSetAccountingOverflow;

fn requested_slice_bytes<T>(len: usize) -> Result<usize, RegionSetAccountingOverflow> {
    len.checked_mul(size_of::<T>())
        .ok_or(RegionSetAccountingOverflow)
}

fn checked_sum<const N: usize>(values: [usize; N]) -> Result<usize, RegionSetAccountingOverflow> {
    values.into_iter().try_fold(0_usize, |total, value| {
        total.checked_add(value).ok_or(RegionSetAccountingOverflow)
    })
}

#[cfg(test)]
mod tests {
    use core::ptr::NonNull;

    use super::*;
    use crate::{
        DecodedExecutionWord, ExecutionWordProof, ObjectKind, TermDomainOwner, VmIdentityDomain,
        VmIdentityRuntimeOwner, execution_word_proof,
    };

    fn domain() -> (VmIdentityRuntimeOwner, TermDomainOwner, SchedulerTermLease) {
        let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        (runtime_owner, owner, lease)
    }

    fn geometry(slots_per_page: usize) -> RegionSetPrototypeGeometry {
        RegionSetPrototypeGeometry::new(
            NonZeroUsize::new(slots_per_page).unwrap(),
            DirectStartIndexPrototype::DenseBytePerWord,
        )
        .unwrap()
    }

    fn direct_reference(
        proof: &ExecutionWordProof,
        space: &DirectProcessSpace,
        word_index: usize,
        kind: DirectKind,
    ) -> DirectReference {
        let pointer = NonNull::from(&space.words[word_index]);
        let word = proof.direct(pointer, kind).unwrap();
        let DecodedExecutionWord::Direct(reference) = proof.classify(word).unwrap() else {
            unreachable!("the proof minted a direct word")
        };
        reference
    }

    fn populated_owner(lease: &SchedulerTermLease) -> RegionSetOwner {
        let proof = execution_word_proof();
        let young = DirectProcessSpacePrototype::new(
            vec![
                proof.object_header(ObjectKind::Tuple, 1).unwrap(),
                proof.execution_storage(proof.nil()),
                proof.free(),
            ],
            vec![
                DirectStartShape::Boxed,
                DirectStartShape::None,
                DirectStartShape::None,
            ],
        );
        let old = DirectProcessSpacePrototype::new(
            vec![
                proof.execution_storage(proof.nil()),
                proof.execution_storage(proof.nil()),
            ],
            vec![DirectStartShape::Cons, DirectStartShape::None],
        );
        RegionSetOwner::from_prototypes(lease, geometry(3), young, old).unwrap()
    }

    #[test]
    fn empty_owner_requests_no_backing_allocation() {
        fn assert_send<T: Send>() {}

        assert_send::<RegionSetOwner>();
        assert!(core::mem::needs_drop::<RegionSetOwner>());
        let (_runtime_owner, _domain_owner, lease) = domain();
        let owner = RegionSetOwner::empty(&lease, geometry(3)).unwrap();
        let report = owner.allocation_report().unwrap();

        assert_eq!(report.owner_inline_bytes, size_of::<RegionSetOwner>());
        assert_eq!(report.young.word_count, 0);
        assert_eq!(report.old.word_count, 0);
        assert_eq!(report.cold.page_count, 0);
        assert_eq!(report.cold.slot_capacity, 0);
        assert_eq!(report.direct_requested_bytes, 0);
        assert_eq!(report.cold_requested_bytes, 0);
        assert_eq!(report.requested_bytes, 0);
        assert_eq!(report.requested_allocations, 0);
        assert_eq!(owner.cold.pages.capacity(), 0);
    }

    #[test]
    fn caller_supplied_page_geometry_remains_a_replaceable_prototype() {
        let (_runtime_owner, _domain_owner, lease) = domain();
        let mut narrow = RegionSetOwner::empty(&lease, geometry(3)).unwrap();
        let mut wide = RegionSetOwner::empty(&lease, geometry(7)).unwrap();

        assert_eq!(narrow.cold.reserve_vacant_slot().unwrap().get().get(), 1);
        assert_eq!(narrow.cold.reserve_vacant_slot().unwrap().get().get(), 2);
        assert_eq!(narrow.cold.reserve_vacant_slot().unwrap().get().get(), 3);
        assert_eq!(narrow.cold.reserve_vacant_slot().unwrap().get().get(), 4);
        assert_eq!(wide.cold.reserve_vacant_slot().unwrap().get().get(), 1);
        let narrow_report = narrow.allocation_report().unwrap();
        let wide_report = wide.allocation_report().unwrap();

        assert_eq!(narrow_report.cold.page_count, 2);
        assert_eq!(narrow_report.cold.slot_capacity, 6);
        assert_eq!(
            narrow_report.cold.page_storage_requested_bytes,
            6 * size_of::<AttachmentSlotState>()
        );
        assert_eq!(wide_report.cold.page_count, 1);
        assert_eq!(wide_report.cold.slot_capacity, 7);
        assert_eq!(
            wide_report.cold.page_storage_requested_bytes,
            7 * size_of::<AttachmentSlotState>()
        );
        assert!(
            narrow_report.cold.page_storage_requested_bytes
                < wide_report.cold.page_storage_requested_bytes
        );
        assert!(narrow.cold.pages.iter().flatten().all(|slot| matches!(
            slot,
            AttachmentSlotState::Vacant(VacantAttachmentSlot { .. })
        )));
    }

    #[test]
    fn direct_spaces_validate_bounds_exact_starts_and_shapes_in_constant_time() {
        let (_runtime_owner, _domain_owner, lease) = domain();
        let owner = populated_owner(&lease);
        let proof = execution_word_proof();
        let before = owner.allocation_report().unwrap();

        assert_eq!(before.young.word_count, 3);
        assert_eq!(before.young.indexed_word_count, 3);
        assert_eq!(before.old.word_count, 2);
        assert_eq!(before.old.indexed_word_count, 2);
        assert_eq!(
            before.direct_requested_bytes,
            5 * size_of::<ObjectStorageWord>() + 5 * size_of::<DirectStartShape>()
        );
        assert_eq!(before.requested_allocations, 4);
        assert_eq!(before.cold_requested_bytes, 0);

        let young_boxed = direct_reference(&proof, &owner.young, 0, DirectKind::Boxed);
        assert_eq!(
            owner.validate_direct(young_boxed),
            Ok(DirectObjectLocus {
                space: ProcessSpaceKind::Young,
                word_index: 0,
                kind: DirectKind::Boxed,
            })
        );
        let old_cons = direct_reference(&proof, &owner.old, 0, DirectKind::Cons);
        assert_eq!(
            owner.validate_direct(old_cons),
            Ok(DirectObjectLocus {
                space: ProcessSpaceKind::Old,
                word_index: 0,
                kind: DirectKind::Cons,
            })
        );

        let interior = direct_reference(&proof, &owner.young, 1, DirectKind::Boxed);
        assert_eq!(
            owner.validate_direct(interior),
            Err(DirectProjectionRejection::NotObjectStart {
                space: ProcessSpaceKind::Young,
                word_index: 1,
            })
        );
        let wrong_shape = direct_reference(&proof, &owner.young, 0, DirectKind::Cons);
        assert_eq!(
            owner.validate_direct(wrong_shape),
            Err(DirectProjectionRejection::ShapeMismatch {
                space: ProcessSpaceKind::Young,
                word_index: 0,
                indexed: DirectKind::Boxed,
                encoded: DirectKind::Cons,
            })
        );
        let outside_word = 0_u64;
        let outside = proof
            .direct(NonNull::from(&outside_word), DirectKind::Boxed)
            .unwrap();
        let DecodedExecutionWord::Direct(outside) = proof.classify(outside).unwrap() else {
            unreachable!("the proof minted a direct word")
        };
        assert_eq!(
            owner.validate_direct(outside),
            Err(DirectProjectionRejection::OutsideDirectSpaces)
        );

        assert_eq!(owner.allocation_report().unwrap(), before);
        assert_eq!(owner.cold.pages.len(), 0);
    }

    #[test]
    fn direct_space_builder_rejects_invalid_start_metadata() {
        let proof = execution_word_proof();
        let length_mismatch = DirectProcessSpacePrototype::new(vec![proof.free()], vec![])
            .build(DirectStartIndexPrototype::DenseBytePerWord);
        assert_eq!(
            length_mismatch.err(),
            Some(DirectProcessSpaceRejection::IndexLengthMismatch {
                word_count: 1,
                index_count: 0,
            })
        );

        let missing_header = DirectProcessSpacePrototype::new(
            vec![proof.execution_storage(proof.nil())],
            vec![DirectStartShape::Boxed],
        )
        .build(DirectStartIndexPrototype::DenseBytePerWord);
        assert_eq!(
            missing_header.err(),
            Some(DirectProcessSpaceRejection::BoxedStartWithoutHeader { word_index: 0 })
        );

        let short_cons = DirectProcessSpacePrototype::new(
            vec![proof.execution_storage(proof.nil())],
            vec![DirectStartShape::Cons],
        )
        .build(DirectStartIndexPrototype::DenseBytePerWord);
        assert_eq!(
            short_cons.err(),
            Some(DirectProcessSpaceRejection::ObjectOutsideSpace { word_index: 0 })
        );

        let overlap = DirectProcessSpacePrototype::new(
            vec![
                proof.object_header(ObjectKind::Tuple, 1).unwrap(),
                proof.object_header(ObjectKind::Tuple, 0).unwrap(),
            ],
            vec![DirectStartShape::Boxed, DirectStartShape::Boxed],
        )
        .build(DirectStartIndexPrototype::DenseBytePerWord);
        assert_eq!(
            overlap.err(),
            Some(DirectProcessSpaceRejection::OverlappingObjectStart {
                word_index: 1,
                occupied_until: 2,
            })
        );
    }

    #[test]
    fn attachment_slot_and_generation_cursors_exhaust_without_wrapping() {
        let last_slot = NonZeroU32::new(MAX_EXECUTION_EXTERNAL_OWNER_SLOT).unwrap();
        let mut slots = AttachmentSlotCursor::starting_at(last_slot);
        assert_eq!(slots.issue().unwrap().get(), last_slot);
        assert_eq!(slots.issue(), None);
        assert_eq!(slots, AttachmentSlotCursor::Exhausted);

        let last_generation = NonZeroU64::new(u64::MAX).unwrap();
        let mut generations = AttachmentGenerationCursor::starting_at(last_generation);
        assert_eq!(generations.issue().unwrap().get(), last_generation);
        assert_eq!(generations.issue(), None);
        assert_eq!(generations, AttachmentGenerationCursor::Exhausted);
    }

    #[test]
    fn owner_moves_and_drops_as_one_storage_lifetime() {
        fn move_once(owner: RegionSetOwner) -> RegionSetOwner {
            owner
        }

        let (_runtime_owner, _domain_owner, lease) = domain();
        let owner = populated_owner(&lease);
        let first_generation = owner.claim(&lease).unwrap().generation();
        let report = owner.allocation_report().unwrap();
        let owner = move_once(owner);
        assert_eq!(owner.allocation_report().unwrap(), report);
        drop(owner);

        let replacement = RegionSetOwner::empty(&lease, geometry(5)).unwrap();
        assert_ne!(
            replacement.claim(&lease).unwrap().generation(),
            first_generation
        );
    }

    #[test]
    fn term_domains_and_direct_spaces_do_not_cross_authority() {
        let (_runtime_a, _owner_a, lease_a) = domain();
        let (_runtime_b, _owner_b, lease_b) = domain();
        let region_a = populated_owner(&lease_a);
        let region_b = populated_owner(&lease_b);
        let proof = execution_word_proof();

        assert_eq!(
            region_a.claim(&lease_b).err(),
            Some(TermDomainClockRejection::DomainMismatch)
        );
        let reference_a = direct_reference(&proof, &region_a.young, 0, DirectKind::Boxed);
        assert_eq!(
            region_b.validate_direct(reference_a),
            Err(DirectProjectionRejection::OutsideDirectSpaces)
        );
    }
}
