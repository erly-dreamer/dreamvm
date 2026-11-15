//! Safe physical custody for one RegionSet publication.
//!
//! Word buffers are initialized through their reserved capacity before their
//! addresses can enter execution words. A fitting append mutates their vacant
//! suffix without resizing them. Stopped replacement owns new buffers and
//! rewrites coordinates before publishing its core.

#![forbid(unsafe_code)]

use super::*;

/// One published payload authority. Only measured outlier payloads use boxes.
pub(super) enum ColdRecord {
    Vacant,
    BigInt(ResidentBigIntDescriptor),
    ExternalRef(ControlBox<ResidentRefDescriptor, OriginAllocator>),
    MagicRef(ControlBox<ContainedMagicRefDescriptor, OriginAllocator>),
    Port(ResidentPortDescriptor),
    Resource(ControlBox<ContainedResourceDescriptor, OriginAllocator>),
    ExternalPid(ResidentPidDescriptor),
    Fun(ControlBox<ResidentFunDescriptor, OriginAllocator>),
    LiteralArea(ResidentLiteralArea),
    BinaryLease(ImmutableBinaryLeaseDescriptor),
    WritableBinaryLease(ControlBox<ResidentBinaryLeaseDescriptor, OriginAllocator>),
    MatchContext(ResidentMatchContextDescriptor),
    NativeRecord(ResidentNativeRecordDescriptor),
}

impl ColdRecord {
    pub(super) const fn is_vacant(&self) -> bool {
        matches!(self, Self::Vacant)
    }

    pub(super) fn prepare(
        input: ResidentDescriptorInput,
        allocator: &OriginAllocator,
    ) -> Result<Self, B5BuildRejection> {
        Ok(match input {
            ResidentDescriptorInput::BigInt(record) => Self::BigInt(record),
            ResidentDescriptorInput::Ref(record) => {
                if record.identity.is_internal() {
                    return Err(B5BuildRejection::InternalRefDescriptor);
                }
                Self::ExternalRef(
                    ControlBox::try_new_in(record, allocator.clone())
                        .map_err(|_| B5BuildRejection::AllocationFailure)?,
                )
            }
            ResidentDescriptorInput::MagicRef(record) => Self::MagicRef(
                ControlBox::try_new_in(record, allocator.clone())
                    .map_err(|_| B5BuildRejection::AllocationFailure)?,
            ),
            ResidentDescriptorInput::Port(record) => Self::Port(record),
            ResidentDescriptorInput::Resource(record) => Self::Resource(
                ControlBox::try_new_in(record, allocator.clone())
                    .map_err(|_| B5BuildRejection::AllocationFailure)?,
            ),
            ResidentDescriptorInput::Pid(record) => {
                if record.identity.is_internal() {
                    return Err(B5BuildRejection::InternalPidDescriptor);
                }
                Self::ExternalPid(record)
            }
            ResidentDescriptorInput::Fun(record) => Self::Fun(
                ControlBox::try_new_in(record, allocator.clone())
                    .map_err(|_| B5BuildRejection::AllocationFailure)?,
            ),
            ResidentDescriptorInput::BinaryLease(mut record) => {
                if let Some(metadata) = record.compact_metadata() {
                    match record.owner.try_pack_metadata(metadata) {
                        Ok(owner) => {
                            return Ok(Self::BinaryLease(ImmutableBinaryLeaseDescriptor { owner }));
                        }
                        Err(owner) => record.owner = owner,
                    }
                }
                Self::WritableBinaryLease(
                    ControlBox::try_new_in(record, allocator.clone())
                        .map_err(|_| B5BuildRejection::AllocationFailure)?,
                )
            }
            ResidentDescriptorInput::MatchContext(record) => Self::MatchContext(record),
            ResidentDescriptorInput::NativeRecord(record) => Self::NativeRecord(record),
            ResidentDescriptorInput::LiteralArea(area) => Self::LiteralArea(area),
        })
    }

    pub(super) fn kind(&self) -> DescriptorRecordKind {
        match self {
            Self::Vacant => DescriptorRecordKind::Vacant,
            Self::BigInt(_) => DescriptorRecordKind::ResidentBigInt,
            Self::ExternalRef(_) => DescriptorRecordKind::ResidentRef,
            Self::MagicRef(_) => DescriptorRecordKind::ResidentMagicRef,
            Self::Port(_) => DescriptorRecordKind::ResidentPort,
            Self::Resource(_) => DescriptorRecordKind::ResidentResource,
            Self::ExternalPid(_) => DescriptorRecordKind::ResidentPid,
            Self::Fun(_) => DescriptorRecordKind::ResidentFun,
            Self::LiteralArea(_) => DescriptorRecordKind::ResidentLiteralArea,
            Self::BinaryLease(_) | Self::WritableBinaryLease(_) => {
                DescriptorRecordKind::ResidentBinaryLease
            }
            Self::MatchContext(_) => DescriptorRecordKind::ResidentMatchContext,
            Self::NativeRecord(_) => DescriptorRecordKind::ResidentNativeRecord,
        }
    }

    fn maximum_boxed_bytes() -> usize {
        size_of::<ResidentFunDescriptor>()
            .max(size_of::<ContainedMagicRefDescriptor>())
            .max(size_of::<ResidentRefDescriptor>())
            .max(size_of::<ContainedResourceDescriptor>())
            .max(size_of::<ResidentBinaryLeaseDescriptor>())
    }

    pub(super) fn boxed_requested_bytes(&self) -> usize {
        match self {
            Self::Vacant => 0,
            Self::ExternalRef(_) => size_of::<ResidentRefDescriptor>(),
            Self::Resource(_) => size_of::<ContainedResourceDescriptor>(),
            Self::WritableBinaryLease(_) => size_of::<ResidentBinaryLeaseDescriptor>(),
            Self::MagicRef(_) => size_of::<ContainedMagicRefDescriptor>(),
            Self::Fun(_) => size_of::<ResidentFunDescriptor>(),
            _ => 0,
        }
    }

    pub(super) fn ordinary_heap_words(&self) -> Result<usize, B5RelocationRejection> {
        Ok(match self {
            Self::Vacant => 0,
            Self::BigInt(record) => normalized_bigint_heap_words(record.limbs.len())
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
            Self::ExternalRef(record) => usize::try_from(record.identity.beam_heap_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            Self::Port(record) => usize::try_from(record.identity.beam_heap_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            Self::ExternalPid(record) => usize::try_from(record.identity.beam_heap_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            Self::Fun(record) => record
                .carrier
                .heap_words(record.children.len())
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
            Self::BinaryLease(_) | Self::WritableBinaryLease(_)
                if !self.binary_lease().borrowed_immutable()
                    && self.binary_lease().purpose() == BinaryLeasePurpose::Ordinary =>
            {
                ORDINARY_BINARY_LEASE_HEAP_WORDS
            }
            Self::MagicRef(_) | Self::Resource(_) => ERTS_MAGIC_REF_WORDS,
            Self::MatchContext(_) => ERL_SUB_BITS_WORDS,
            Self::NativeRecord(record) => record
                .field_count()
                .checked_add(RECORD_INST_HEADER_WORDS)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
            Self::BinaryLease(_) | Self::WritableBinaryLease(_) | Self::LiteralArea(_) => 0,
        })
    }

    pub(super) fn big_int(&self) -> &ResidentBigIntDescriptor {
        match self {
            Self::BigInt(record) => record,
            _ => panic!("a qualified record retains its BigInt kind"),
        }
    }

    pub(super) fn reference(&self) -> &ResidentRefDescriptor {
        match self {
            Self::ExternalRef(record) => record,
            _ => panic!("a qualified record retains its Ref kind"),
        }
    }

    pub(super) fn magic_ref(&self) -> &ResidentMagicRefDescriptor {
        match self {
            Self::MagicRef(record) => record.get(),
            _ => panic!("a qualified record retains its MagicRef kind"),
        }
    }

    pub(super) fn fun(&self) -> &ResidentFunDescriptor {
        match self {
            Self::Fun(record) => record,
            _ => panic!("a qualified record retains its Fun kind"),
        }
    }

    pub(super) fn port(&self) -> &ResidentPortDescriptor {
        match self {
            Self::Port(record) => record,
            _ => panic!("a qualified record retains its Port kind"),
        }
    }

    pub(super) fn resource(&self) -> &ResidentResourceDescriptor {
        match self {
            Self::Resource(record) => record.get(),
            _ => panic!("a qualified record retains its Resource kind"),
        }
    }

    pub(super) fn pid(&self) -> &ResidentPidDescriptor {
        match self {
            Self::ExternalPid(record) => record,
            _ => panic!("a qualified record retains its Pid kind"),
        }
    }

    pub(super) fn literal_area(&self) -> &ResidentLiteralArea {
        match self {
            Self::LiteralArea(record) => record,
            _ => panic!("a qualified record retains its literal-area kind"),
        }
    }

    pub(super) fn binary_lease(&self) -> ResidentBinaryLeaseRef<'_> {
        match self {
            Self::BinaryLease(record) => ResidentBinaryLeaseRef::Immutable(record),
            Self::WritableBinaryLease(record) => ResidentBinaryLeaseRef::Writable(record),
            _ => panic!("a qualified record retains its BinaryLease kind"),
        }
    }

    pub(super) fn match_context(&self) -> &ResidentMatchContextDescriptor {
        match self {
            Self::MatchContext(record) => record,
            _ => panic!("a qualified record retains its MatchContext kind"),
        }
    }

    pub(super) fn native_record(&self) -> &ResidentNativeRecordDescriptor {
        match self {
            Self::NativeRecord(record) => record,
            _ => panic!("a qualified record retains its NativeRecord kind"),
        }
    }

    pub(super) fn fun_mut(&mut self) -> &mut ResidentFunDescriptor {
        match self {
            Self::Fun(record) => record,
            _ => panic!("a qualified record retains its Fun kind"),
        }
    }

    pub(super) fn binary_lease_mut(&mut self) -> Option<&mut ResidentBinaryLeaseDescriptor> {
        match self {
            Self::WritableBinaryLease(record) => Some(record),
            _ => None,
        }
    }

    pub(super) fn settle_binary_generation(&mut self, generation: BinaryLeaseGeneration) {
        match self {
            Self::BinaryLease(record) => record.settle_generation(generation),
            Self::WritableBinaryLease(record) => {
                record.generation = generation;
                record.policy_credited_words = record.policy_charge_words();
            }
            _ => panic!("binary settlement retains its qualified kind"),
        }
    }

    pub(super) fn match_context_mut(&mut self) -> &mut ResidentMatchContextDescriptor {
        match self {
            Self::MatchContext(record) => record,
            _ => panic!("a qualified record retains its MatchContext kind"),
        }
    }

    pub(super) fn native_record_mut(&mut self) -> &mut ResidentNativeRecordDescriptor {
        match self {
            Self::NativeRecord(record) => record,
            _ => panic!("a qualified record retains its NativeRecord kind"),
        }
    }
}

pub(super) struct ColdSlot {
    pub(super) generation: DescriptorSlotGeneration,
    pub(super) age: HeapObjectAge,
    pub(super) placement: HeapObjectPlacement,
    pub(super) record: ColdRecord,
}

impl ColdSlot {
    pub(super) const fn vacant(generation: DescriptorSlotGeneration) -> Self {
        Self {
            generation,
            age: HeapObjectAge::Old,
            placement: HeapObjectPlacement::Heap,
            record: ColdRecord::Vacant,
        }
    }
}

/// All entries, including the vacant suffix, are initialized safe values.
/// The committed live extent stays in the core's canonical geometry.
pub(super) struct DirectBuffer {
    pub(super) words: ControlVec<ObjectStorageWord, OriginAllocator>,
    pub(super) starts: ControlVec<u8, OriginAllocator>,
}

impl DirectBuffer {
    pub(super) fn prepare(
        capacity: usize,
        allocator: &OriginAllocator,
    ) -> Result<Self, B5BuildRejection> {
        let start_bytes = packed_start_bytes(capacity)?;
        let mut words = ControlVec::new_in(allocator.clone());
        words
            .try_reserve_exact(capacity)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        words.resize_with(capacity, ObjectStorageWord::uninitialized);
        let mut starts = ControlVec::new_in(allocator.clone());
        starts
            .try_reserve_exact(start_bytes)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        starts.resize(start_bytes, 0);
        Ok(Self { words, starts })
    }

    #[inline(always)]
    pub(super) fn word(&self, index: usize) -> Result<ObjectStorageWord, B5ProjectionRejection> {
        self.words
            .get(index)
            .copied()
            .ok_or(B5ProjectionRejection::IndexOutOfBounds)
    }

    #[inline(always)]
    pub(super) fn pointer(
        &self,
        index: usize,
    ) -> Result<NonNull<ObjectStorageWord>, B5ProjectionRejection> {
        self.words
            .get(index)
            .map(NonNull::from)
            .ok_or(B5ProjectionRejection::IndexOutOfBounds)
    }

    #[inline(always)]
    pub(super) fn start(&self, index: usize) -> Result<DirectStartMetadata, B5ProjectionRejection> {
        if index >= self.words.len() {
            return Err(B5ProjectionRejection::IndexOutOfBounds);
        }
        let packed = self.starts[index / STARTS_PER_BYTE];
        let shift = (index % STARTS_PER_BYTE) * START_BITS;
        DirectStartMetadata::from_bits((packed >> shift) & 0b1111)
    }

    #[inline(always)]
    pub(super) fn validate_interior_range(
        &self,
        space: DirectSpace,
        start: usize,
        end: usize,
    ) -> Result<(), B5RelocationRejection> {
        if start >= end {
            return Ok(());
        }
        if end > self.words.len() {
            return Err(B5RelocationRejection::from(
                B5ProjectionRejection::IndexOutOfBounds,
            ));
        }
        let span = end - start;
        if span <= 15 {
            let byte_idx = start / STARTS_PER_BYTE;
            if let Some(bytes) = self.starts.get(byte_idx..byte_idx + 8) {
                let raw = u64::from_le_bytes(
                    bytes
                        .try_into()
                        .expect("eight packed start bytes sliced above"),
                );
                let bit_shift = (start % STARTS_PER_BYTE) * START_BITS;
                let mask = (1_u64 << (span * START_BITS)) - 1;
                if ((raw >> bit_shift) & mask) == (0x1111_1111_1111_1111_u64 & mask) {
                    return Ok(());
                }
            }
        }
        if end - start == 1 {
            let packed = self.starts[start / STARTS_PER_BYTE];
            let shift = (start % STARTS_PER_BYTE) * START_BITS;
            if (packed >> shift) & 0b1111 == 0x01 {
                return Ok(());
            }
            let observed = self.start(start)?.shape;
            if observed != DirectStartShape::Interior {
                return Err(B5RelocationRejection::InvalidDirectStart {
                    space,
                    index: start,
                    observed,
                });
            }
            return Ok(());
        }
        if end - start == 2 {
            let byte_idx = start / STARTS_PER_BYTE;
            let ok = if start.is_multiple_of(STARTS_PER_BYTE) {
                self.starts[byte_idx] == 0x11
            } else {
                (self.starts[byte_idx] >> START_BITS) == 0x01
                    && (self.starts[byte_idx + 1] & 0b1111) == 0x01
            };
            if ok {
                return Ok(());
            }
            for interior in [start, start + 1] {
                let observed = self.start(interior)?.shape;
                if observed != DirectStartShape::Interior {
                    return Err(B5RelocationRejection::InvalidDirectStart {
                        space,
                        index: interior,
                        observed,
                    });
                }
            }
            return Ok(());
        }
        let mut cursor = start;
        if cursor % STARTS_PER_BYTE == 1 {
            if (self.starts[cursor / STARTS_PER_BYTE] >> START_BITS) & 0b1111 != 0x01 {
                let observed = self.start(cursor)?.shape;
                return Err(B5RelocationRejection::InvalidDirectStart {
                    space,
                    index: cursor,
                    observed,
                });
            }
            cursor += 1;
        }
        while cursor + 16 <= end {
            let byte_idx = cursor / STARTS_PER_BYTE;
            let chunk = u64::from_ne_bytes(
                self.starts[byte_idx..byte_idx + 8]
                    .try_into()
                    .expect("eight packed start bytes cover sixteen words"),
            );
            if chunk != 0x1111_1111_1111_1111 {
                break;
            }
            cursor += 16;
        }
        while cursor + 1 < end {
            if self.starts[cursor / STARTS_PER_BYTE] != 0x11 {
                for interior in cursor..=cursor + 1 {
                    let observed = self.start(interior)?.shape;
                    if observed != DirectStartShape::Interior {
                        return Err(B5RelocationRejection::InvalidDirectStart {
                            space,
                            index: interior,
                            observed,
                        });
                    }
                }
            }
            cursor += 2;
        }
        if cursor < end && (self.starts[cursor / STARTS_PER_BYTE] & 0b1111) != 0x01 {
            let observed = self.start(cursor)?.shape;
            return Err(B5RelocationRejection::InvalidDirectStart {
                space,
                index: cursor,
                observed,
            });
        }
        Ok(())
    }

    #[inline(always)]
    pub(super) fn set_start(
        &mut self,
        index: usize,
        metadata: DirectStartMetadata,
    ) -> Result<(), B5ProjectionRejection> {
        if index >= self.words.len() {
            return Err(B5ProjectionRejection::IndexOutOfBounds);
        }
        let packed = &mut self.starts[index / STARTS_PER_BYTE];
        let shift = (index % STARTS_PER_BYTE) * START_BITS;
        *packed = (*packed & !(0b1111 << shift)) | (metadata.bits() << shift);
        Ok(())
    }

    /// Fill packed metadata without touching either neighboring nibble.
    #[inline(always)]
    pub(super) fn fill_starts(
        &mut self,
        start: usize,
        end: usize,
        metadata: DirectStartMetadata,
    ) -> Result<(), B5ProjectionRejection> {
        if start > end || end > self.words.len() {
            return Err(B5ProjectionRejection::IndexOutOfBounds);
        }
        if start == end {
            return Ok(());
        }
        let mut first = start;
        if !first.is_multiple_of(STARTS_PER_BYTE) {
            self.set_start(first, metadata)?;
            first += 1;
        }
        let bits = metadata.bits();
        let packed = bits | (bits << START_BITS);
        let middle = &mut self.starts[first / STARTS_PER_BYTE..end / STARTS_PER_BYTE];
        // Small objects need only a few stores, without a dynamic fill call.
        match middle {
            [] => {}
            [a] => *a = packed,
            [a, b] => {
                *a = packed;
                *b = packed;
            }
            [a, b, c] => {
                *a = packed;
                *b = packed;
                *c = packed;
            }
            [a, b, c, d] => {
                *a = packed;
                *b = packed;
                *c = packed;
                *d = packed;
            }
            rest => rest.fill(packed),
        }
        if !end.is_multiple_of(STARTS_PER_BYTE) {
            self.set_start(end - 1, metadata)?;
        }
        Ok(())
    }

    /// Fill `length` contiguous two-word cons cells (`[Cons, Interior, ...]`).
    #[inline]
    pub(super) fn fill_cons_pairs(
        &mut self,
        start: usize,
        length: usize,
        placement: HeapObjectPlacement,
    ) -> Result<(), B5ProjectionRejection> {
        if length == 0 {
            return Ok(());
        }
        let total_words = length
            .checked_mul(2)
            .ok_or(B5ProjectionRejection::IndexOutOfBounds)?;
        let end = start
            .checked_add(total_words)
            .ok_or(B5ProjectionRejection::IndexOutOfBounds)?;
        if end > self.words.len() {
            return Err(B5ProjectionRejection::IndexOutOfBounds);
        }
        let cons_meta = DirectStartMetadata::allocated(DirectStartShape::Cons, placement);
        let interior_meta = DirectStartMetadata::heap(DirectStartShape::Interior);
        if start.is_multiple_of(STARTS_PER_BYTE) {
            let packed = cons_meta.bits() | (interior_meta.bits() << START_BITS);
            self.starts[start / STARTS_PER_BYTE..end / STARTS_PER_BYTE].fill(packed);
        } else {
            self.set_start(start, cons_meta)?;
            let packed = interior_meta.bits() | (cons_meta.bits() << START_BITS);
            self.starts[(start + 1) / STARTS_PER_BYTE..(end - 1) / STARTS_PER_BYTE].fill(packed);
            self.set_start(end - 1, interior_meta)?;
        }
        Ok(())
    }

    #[inline(always)]
    pub(super) fn byte_offset(&self, address: usize) -> Option<usize> {
        let delta = address.checked_sub(self.words.as_ptr().addr())?;
        (delta / size_of::<ObjectStorageWord>() < self.words.len()).then_some(delta)
    }

    fn requested_bytes(&self) -> usize {
        self.words.capacity() * size_of::<ObjectStorageWord>() + self.starts.capacity()
    }
}

pub(super) type LiteralAreaSlots = ControlVec<(usize, u32), OriginAllocator>;

/// Moving this box transfers the complete authority. No record retains an
/// edge back to this core.
pub(super) struct RegionSetCore {
    pub(super) marker: PublicationTargetMarker,
    pub(super) vm: crate::VmIdentityDomain,
    /// Changes only when existing allocation coordinates are relocated.
    /// Fitting append publications preserve source-qualified fragment spans.
    pub(super) layout_generation: u64,
    pub(super) descriptor: CanonicalDescriptor,
    pub(super) young: DirectBuffer,
    pub(super) old: DirectBuffer,
    pub(super) cold: ControlVec<ColdSlot, OriginAllocator>,
    pub(super) cold_occupied: usize,
    // Sorted source/slot coordinates, without payload custody or root authority.
    pub(super) literal_area_slots: LiteralAreaSlots,
    pub(super) young_cold_slots: ControlVec<u32, OriginAllocator>,
    /// Changes when a noncollection removal reorders surviving Young entries.
    /// Independent bounded scans retain this revision, without invalidating
    /// Fragment spans qualified by the physical layout generation.
    pub(super) young_cold_order_revision: u64,
    pub(super) free_cold_slots: ControlVec<u32, OriginAllocator>,
    // Exact requested extents of payload boxes currently held by cold records.
    // Publication and withdrawal maintain this scalar for frequent observations.
    boxed_record_bytes: usize,
    // The ordinary heap-word census, maintained at committed publication
    // boundaries and read by admission/reporting consumers in constant time.
    pub(super) heap_word_stock: RegionSetHeapWordObservation,
    pub(super) physical_binary_stock: B5BinaryVHeapScan,
    pub(super) old_direct_object_count: usize,
}

const _: () = assert!(
    size_of::<RegionSetCore>() <= 640,
    "RegionSetCore must remain <= 640 bytes for per-process density"
);

impl RegionSetCore {
    pub(super) fn prepare(
        marker: PublicationTargetMarker,
        descriptor: CanonicalDescriptor,
        allocator: OriginAllocator,
    ) -> Result<ControlBox<Self, OriginAllocator>, B5BuildRejection> {
        validate_canonical_descriptor_for_build(descriptor)?;
        let vm = marker
            .current_encode_identity_domain()
            .map_err(B5BuildRejection::TermDomain)?;
        // Every admitted record consumes a seat. Bound all possible owned box
        // extents and seats before allocation so fitting publication adds only
        // proven in-range values and cannot introduce a refusal after writes.
        descriptor
            .cold_capacity
            .checked_mul(size_of::<ColdRecord>() + ColdRecord::maximum_boxed_bytes())
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        let young = DirectBuffer::prepare(descriptor.young_capacity, &allocator)?;
        let old = DirectBuffer::prepare(descriptor.old_capacity, &allocator)?;
        let mut cold = ControlVec::new_in(allocator.clone());
        cold.try_reserve_exact(descriptor.cold_capacity)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        let mut young_cold_slots = ControlVec::new_in(allocator.clone());
        young_cold_slots
            .try_reserve_exact(descriptor.cold_capacity)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        let mut free_cold_slots = ControlVec::new_in(allocator.clone());
        free_cold_slots
            .try_reserve_exact(descriptor.cold_capacity)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.allocations += 1);
        ControlBox::try_new_in(
            Self {
                marker,
                vm,
                layout_generation: 0,
                descriptor,
                young,
                old,
                cold,
                cold_occupied: 0,
                literal_area_slots: ControlVec::new_in(allocator.clone()),
                young_cold_slots,
                young_cold_order_revision: 0,
                free_cold_slots,
                boxed_record_bytes: 0,
                heap_word_stock: RegionSetHeapWordObservation::default(),
                physical_binary_stock: B5BinaryVHeapScan::default(),
                old_direct_object_count: 0,
            },
            allocator,
        )
        .map_err(|_| B5BuildRejection::AllocationFailure)
    }

    pub(super) fn validate_geometry(&self) -> Result<(), B5ProjectionRejection> {
        validate_canonical_descriptor(self.descriptor)?;
        for (buffer, capacity) in [
            (&self.young, self.descriptor.young_capacity),
            (&self.old, self.descriptor.old_capacity),
        ] {
            if buffer.words.len() != capacity
                || buffer.starts.len() != packed_start_bytes_projection(capacity)?
            {
                return Err(B5ProjectionRejection::AllocationExtentMismatch);
            }
        }
        if self.cold.len() != self.descriptor.cold_len
            || self.cold.capacity() < self.descriptor.cold_capacity
            || self.cold_occupied > self.cold.len()
            || self.young_cold_slots.len() > self.cold_occupied
            || self.free_cold_slots.len() > self.cold.len()
        {
            return Err(B5ProjectionRejection::AllocationExtentMismatch);
        }
        Ok(())
    }

    #[inline]
    pub(super) fn direct(&self, space: DirectSpace) -> &DirectBuffer {
        match space {
            DirectSpace::Young => &self.young,
            DirectSpace::Old => &self.old,
        }
    }

    #[inline]
    pub(super) fn direct_mut(&mut self, space: DirectSpace) -> &mut DirectBuffer {
        match space {
            DirectSpace::Young => &mut self.young,
            DirectSpace::Old => &mut self.old,
        }
    }

    #[inline]
    pub(super) fn boxed_record_bytes(&self) -> usize {
        self.boxed_record_bytes
    }

    #[inline]
    pub(super) fn add_heap_word_stock(&mut self, delta: RegionSetHeapWordObservation) {
        self.heap_word_stock = self
            .heap_word_stock
            .checked_add(delta)
            .expect("prepared heap occupancy fits the admitted owner extents");
    }

    fn binary_stock(slot: &ColdSlot) -> B5BinaryVHeapScan {
        let mut stock = B5BinaryVHeapScan::default();
        if slot.record.kind() == DescriptorRecordKind::ResidentBinaryLease
            && let record = slot.record.binary_lease()
            && !record.borrowed_immutable()
        {
            fold_binary_lease_charge(record.generation(), record.retained_words(), 1, &mut stock)
                .expect("an admitted binary lease has representable size");
        }
        stock
    }

    fn add_binary_stock(&mut self, binary: B5BinaryVHeapScan) {
        self.physical_binary_stock = self
            .physical_binary_stock
            .checked_add(binary)
            .expect("admitted binary leases fit their stock");
    }

    fn remove_binary_stock(&mut self, binary: B5BinaryVHeapScan) {
        self.physical_binary_stock = self
            .physical_binary_stock
            .checked_difference(binary)
            .expect("the removed binary lease is in the stock");
    }

    pub(super) fn update_binary_backing_stock(
        &mut self,
        generation: BinaryLeaseGeneration,
        before_words: usize,
        after_words: usize,
    ) {
        let mut before = B5BinaryVHeapScan::default();
        let mut after = B5BinaryVHeapScan::default();
        fold_binary_lease_charge(generation, before_words, 1, &mut before)
            .expect("the original lease has representable size");
        fold_binary_lease_charge(generation, after_words, 1, &mut after)
            .expect("the admitted replacement lease has representable size");
        self.physical_binary_stock = self
            .physical_binary_stock
            .checked_difference(before)
            .and_then(|stock| stock.checked_add(after))
            .expect("the replacement lease retains its original stock seat");
    }

    pub(super) fn lookup_literal_area_origin(
        &self,
        origin: &ImmutableLiteralSourceOrigin,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<ExecutionWord>, FragmentHeapCopyRejection> {
        if !origin.belongs_to_vm(&self.vm) {
            return Ok(None);
        }
        let Some(area) = origin.resident_area() else {
            return Ok(None);
        };
        if !area.belongs_to_vm(&self.vm)
            || area.fragment_identity() != origin.fragment_identity()
            || !area.contains_public_root(root)
        {
            return Ok(None);
        }
        let Some(slot) = self.lookup_literal_area_slot(&area)? else {
            return Ok(None);
        };
        area.external_word_for_root(slot, root)
            .map(Some)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)
    }

    pub(super) fn lookup_borrowed_literal_origin(
        &self,
        qualification: &Arc<ModuleLiteralSourceQualification>,
        vm: &crate::VmIdentityDomain,
        fragment: crate::execution_word::UniqueFragmentIdentity,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<ExecutionWord>, FragmentHeapCopyRejection> {
        // An Area import keeps one live binding for the whole source, not an
        // origin row for each selected root. The activation, VM and Fragment
        // must still name that exact area, and only a public root may leave it.
        if let Some(area) = qualification.resident_area()
            && area.belongs_to_vm(vm)
            && area.fragment_identity() == fragment
            && area.contains_public_root(root)
            && let Some(slot) = self.lookup_literal_area_slot(&area)?
        {
            let word = area
                .external_word_for_root(slot, root)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            return Ok(Some(word));
        }
        Ok(None)
    }

    pub(super) fn lookup_literal_area_slot(
        &self,
        area: &ResidentLiteralArea,
    ) -> Result<Option<u32>, FragmentHeapCopyRejection> {
        let key = area.source_key();
        let slots = &self.literal_area_slots;
        let position = if slots.len() <= 4 {
            slots.iter().position(|&(source, _)| source == key)
        } else {
            let position = slots.partition_point(|&(source, _)| source < key);
            slots
                .get(position)
                .filter(|&&(source, _)| source == key)
                .map(|_| position)
        };
        let candidate = position.map(|position| slots[position].1);
        #[cfg(debug_assertions)]
        {
            let expected = self.cold.iter().position(|slot| {
                matches!(&slot.record, ColdRecord::LiteralArea(bound) if bound.same_source(area))
            }).map(|index| u32::try_from(index + 1).expect("cold slots fit u32"));
            debug_assert_eq!(
                candidate, expected,
                "literal index follows the current cold directory"
            );
        }
        let Some(slot) = candidate else {
            return Ok(None);
        };
        let index = slot as usize - 1;
        let record = self
            .cold
            .get(index)
            .filter(|_| index < self.descriptor.cold_len)
            .ok_or(B5ProjectionRejection::SlotOutOfBounds)
            .map_err(|error| map_fragment_relocation_rejection(error.into()))?;
        if record.record.kind() != DescriptorRecordKind::ResidentLiteralArea
            || !record.record.literal_area().same_source(area)
        {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        Ok(Some(slot))
    }

    /// Prepare spare index capacity without changing the published owner.
    /// A fitting tail moves this original-allocator buffer in before writes.
    pub(super) fn prepare_literal_area_slot_capacity(
        &self,
        additional: usize,
    ) -> Result<Option<LiteralAreaSlots>, B5BuildRejection> {
        let needed = self
            .literal_area_slots
            .len()
            .checked_add(additional)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        if needed <= self.literal_area_slots.capacity() {
            return Ok(None);
        }
        let mut slots = ControlVec::new_in(self.cold.allocator().clone());
        slots
            .try_reserve_exact(needed)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        slots.extend_from_slice(&self.literal_area_slots);
        Ok(Some(slots))
    }

    fn index_literal_area(&mut self, index: usize) {
        let ColdRecord::LiteralArea(area) = &self.cold[index].record else {
            return;
        };
        let entry = (
            area.source_key(),
            u32::try_from(index + 1).expect("cold indices fit their wire slot"),
        );
        let position = self
            .literal_area_slots
            .binary_search(&entry)
            .expect_err("one live cold seat has one index entry");
        assert!(
            self.literal_area_slots.len() < self.literal_area_slots.capacity(),
            "literal index storage is admitted before publication"
        );
        self.literal_area_slots.insert(position, entry);
    }

    fn unindex_literal_area(&mut self, index: usize) {
        if matches!(self.cold[index].record, ColdRecord::LiteralArea(_)) {
            self.literal_area_slots
                .retain(|&(_, slot)| slot as usize != index + 1);
        }
    }

    pub(super) fn append_record(&mut self, slot: ColdSlot) {
        assert!(self.cold.len() < self.descriptor.cold_capacity);
        assert!(!slot.record.is_vacant());
        let index = self.cold.len();
        let binary = Self::binary_stock(&slot);
        let boxed_record_bytes = self
            .boxed_record_bytes
            .checked_add(slot.record.boxed_requested_bytes())
            .expect("prepared cold capacity bounds every owned box extent");
        self.cold.push(slot);
        self.index_literal_area(index);
        self.cold_occupied += 1;
        if self.cold[index].age != HeapObjectAge::Old {
            self.young_cold_slots
                .push(u32::try_from(index).expect("cold indices fit their wire slot"));
        }
        self.boxed_record_bytes = boxed_record_bytes;
        self.add_binary_stock(binary);
    }

    pub(super) fn append_vacant(&mut self, generation: DescriptorSlotGeneration) {
        assert!(self.cold.len() < self.descriptor.cold_capacity);
        let index = self.cold.len();
        self.cold.push(ColdSlot::vacant(generation));
        self.free_cold_slots
            .push(u32::try_from(index).expect("cold indices fit their wire slot"));
    }

    pub(super) fn reuse_vacant_record(&mut self, index: usize, record: ColdRecord) -> bool {
        if record.is_vacant()
            || self
                .cold
                .get(index)
                .is_none_or(|slot| !slot.record.is_vacant())
            || self.free_cold_slots.last().copied() != u32::try_from(index).ok()
        {
            return false;
        }
        let boxed_record_bytes = self
            .boxed_record_bytes
            .checked_add(record.boxed_requested_bytes())
            .expect("prepared cold capacity bounds every owned box extent");
        let cold_occupied = self
            .cold_occupied
            .checked_add(1)
            .expect("occupied cold slots are bounded by capacity");
        let generation = self.cold[index].generation;
        self.free_cold_slots.pop();
        self.cold[index] = ColdSlot {
            generation,
            age: HeapObjectAge::Fresh,
            placement: HeapObjectPlacement::Heap,
            record,
        };
        self.young_cold_slots
            .push(u32::try_from(index).expect("cold indices fit their wire slot"));
        self.index_literal_area(index);
        self.cold_occupied = cold_occupied;
        self.boxed_record_bytes = boxed_record_bytes;
        let binary = Self::binary_stock(&self.cold[index]);
        self.add_binary_stock(binary);
        true
    }

    /// Undo unpublished cold admissions, preserving exact free-list order and
    /// generations. Finish all bookkeeping before propagating a drop incident.
    pub(super) fn rollback_young_cold(&mut self, initial_len: usize, initial_young_len: usize) {
        let mut incident = None;
        while self.young_cold_slots.len() > initial_young_len {
            let index = self
                .young_cold_slots
                .pop()
                .expect("an admitted young seat exists") as usize;
            let binary = Self::binary_stock(&self.cold[index]);
            self.remove_binary_stock(binary);
            self.unindex_literal_area(index);
            let slot = if index >= initial_len {
                assert_eq!(index + 1, self.cold.len());
                self.cold.pop().expect("the appended slot is last")
            } else {
                let generation = self.cold[index].generation;
                self.free_cold_slots.push(index as u32);
                std::mem::replace(&mut self.cold[index], ColdSlot::vacant(generation))
            };
            self.boxed_record_bytes -= slot.record.boxed_requested_bytes();
            self.cold_occupied -= 1;
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop_cold_record(slot.record)
            })) && incident.is_none()
            {
                incident = Some(payload);
            }
        }
        if !std::thread::panicking()
            && let Some(payload) = incident
        {
            std::panic::resume_unwind(payload);
        }
    }

    pub(super) fn cold_is_vacant(&self, index: usize) -> bool {
        self.cold
            .get(index)
            .is_some_and(|slot| slot.record.is_vacant())
    }

    /// Update slot metadata without searching the Young index.
    ///
    /// Callers must preserve the slot's Young/Old classification or rebuild
    /// the index once after their complete metadata batch.
    pub(super) fn set_slot_metadata_without_reindex(
        &mut self,
        index: usize,
        generation: DescriptorSlotGeneration,
        age: HeapObjectAge,
        placement: HeapObjectPlacement,
    ) {
        let slot = &mut self.cold[index];
        assert!(!slot.record.is_vacant());
        slot.generation = generation;
        slot.age = age;
        slot.placement = placement;
    }

    /// Withdraw one dead Minor record; the caller rebuilds its indices once.
    pub(super) fn vacate_slot_for_minor_batch(
        &mut self,
        index: usize,
        generation: DescriptorSlotGeneration,
    ) -> ColdRecord {
        let boxed_record_bytes = {
            let slot = self
                .cold
                .get(index)
                .expect("a prepared dead slot retains its directory ordinal");
            assert!(!slot.record.is_vacant());
            slot.record.boxed_requested_bytes()
        };
        let binary = Self::binary_stock(&self.cold[index]);
        self.remove_binary_stock(binary);
        self.unindex_literal_area(index);
        let record = std::mem::replace(&mut self.cold[index].record, ColdRecord::Vacant);
        self.cold[index].generation = generation;
        self.cold[index].age = HeapObjectAge::Old;
        self.cold[index].placement = HeapObjectPlacement::Heap;
        self.cold_occupied = self
            .cold_occupied
            .checked_sub(1)
            .expect("the withdrawn cold slot is occupied");
        self.boxed_record_bytes = self
            .boxed_record_bytes
            .checked_sub(boxed_record_bytes)
            .expect("the withdrawn descriptor contributes its exact box extent");
        record
    }

    pub(super) fn rebuild_young_cold_slots(&mut self) {
        let mut write = 0;
        for read in 0..self.young_cold_slots.len() {
            let index = self.young_cold_slots[read] as usize;
            let slot = &self.cold[index];
            if !slot.record.is_vacant() && slot.age != HeapObjectAge::Old {
                self.young_cold_slots[write] =
                    u32::try_from(index).expect("cold indices fit their wire slot");
                write += 1;
            }
        }
        self.young_cold_slots.truncate(write);
    }

    /// Requested extents of the actual owning containers, excluding external
    /// payload backing. Vector capacity denotes real allocated elements here.
    pub(super) fn requested_bytes(&self) -> usize {
        size_of::<Self>()
            + self.young.requested_bytes()
            + self.old.requested_bytes()
            + self.cold.capacity() * size_of::<ColdSlot>()
            + self.young_cold_slots.capacity() * size_of::<u32>()
            + self.free_cold_slots.capacity() * size_of::<u32>()
            + self.literal_area_slots.capacity() * size_of::<(usize, u32)>()
            + self.boxed_record_bytes
    }
}

impl RegionSetCore {
    pub(super) fn retire_records(&mut self) -> Option<B5RetirementIncident> {
        self.literal_area_slots.clear();
        let mut first_incident = None;
        // Drain withdraws the initialized prefix before invoking payloads.
        // Each next advances custody before a potentially hostile drop; an
        // incident cannot cause a retry or prevent later slots retiring.
        // Published resource drops report through this outer containment,
        // rather than the preparation-only resource wrapper.
        for (index, slot) in self.cold.drain(..).enumerate() {
            if slot.record.is_vacant() {
                continue;
            }
            self.boxed_record_bytes = self
                .boxed_record_bytes
                .checked_sub(slot.record.boxed_requested_bytes())
                .expect("each withdrawn box contributes its exact owned extent");
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop_cold_record(slot.record);
            }));
            if let Err(payload) = result {
                first_incident.get_or_insert(B5RetirementIncident::Descriptor(index));
                core::mem::forget(payload);
            }
        }
        debug_assert_eq!(self.boxed_record_bytes, 0);
        self.cold_occupied = 0;
        self.young_cold_slots.clear();
        self.free_cold_slots.clear();
        first_incident
    }
}

impl Drop for RegionSetCore {
    fn drop(&mut self) {
        let _incident = self.retire_records();
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.deallocations += 1);
    }
}

impl RegionSetOwner {
    pub(super) fn reserve_cold_capacity(
        &mut self,
        cold_len: usize,
    ) -> Result<(), RegionSetTermBuildRejection> {
        let core = self
            .core
            .as_deref_mut()
            .expect("a live RegionSet owner retains one core");
        let cold_capacity = Self::term_build_cold_capacity(core.descriptor, cold_len)?;
        if cold_capacity <= core.descriptor.cold_capacity {
            return Ok(());
        }
        let descriptor = CanonicalDescriptor {
            cold_capacity,
            ..core.descriptor
        };
        validate_canonical_descriptor_for_build(descriptor)
            .map_err(map_term_build_build_rejection)?;

        let cold_additional = cold_capacity.saturating_sub(core.cold.len());
        core.cold
            .try_reserve_exact(cold_additional)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let young_additional = cold_capacity.saturating_sub(core.young_cold_slots.len());
        core.young_cold_slots
            .try_reserve_exact(young_additional)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let free_additional = cold_capacity.saturating_sub(core.free_cold_slots.len());
        core.free_cold_slots
            .try_reserve_exact(free_additional)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        core.descriptor.cold_capacity = cold_capacity;
        Ok(())
    }
}

const _: () = {
    assert!(size_of::<BinaryOwnerLease>() == 32);
    assert!(size_of::<CompactBinaryOwnerLease>() == 32);
    assert!(size_of::<ImmutableBinaryLeaseDescriptor>() == 32);
    assert!(size_of::<ColdRecord>() <= 32);
    assert!(size_of::<ColdSlot>() <= 48);
};

#[cfg(test)]
mod packed_start_tests {
    use super::*;

    #[test]
    fn packed_range_fill_preserves_boundary_nibbles_and_padding() {
        let allocator = capture_allocator();
        let metadata = [
            DirectStartMetadata::heap(DirectStartShape::Vacant),
            DirectStartMetadata::heap(DirectStartShape::Interior),
            DirectStartMetadata::allocated(DirectStartShape::Cons, HeapObjectPlacement::Fragment),
            DirectStartMetadata::private_map_allocation(
                DirectStartShape::Boxed,
                HeapObjectPlacement::Fragment,
            ),
        ];
        for capacity in 0..34 {
            let mut actual = DirectBuffer::prepare(capacity, &allocator).unwrap();
            let mut expected = DirectBuffer::prepare(capacity, &allocator).unwrap();
            let mut original = vec![0x23; actual.starts.len()];
            if !capacity.is_multiple_of(STARTS_PER_BYTE) {
                *original.last_mut().unwrap() &= 0x0f;
            }
            for start in 0..=capacity {
                for end in start..=capacity {
                    for metadata in metadata {
                        actual.starts.copy_from_slice(&original);
                        expected.starts.copy_from_slice(&original);
                        for index in start..end {
                            expected.set_start(index, metadata).unwrap();
                        }
                        actual.fill_starts(start, end, metadata).unwrap();
                        assert_eq!(
                            actual.starts, expected.starts,
                            "capacity={capacity}, range={start}..{end}"
                        );
                    }
                }
            }
            let before = actual.starts.to_vec();
            assert!(actual.fill_starts(0, capacity + 1, metadata[0]).is_err());
            assert_eq!(actual.starts.as_slice(), before);
        }
    }
}
