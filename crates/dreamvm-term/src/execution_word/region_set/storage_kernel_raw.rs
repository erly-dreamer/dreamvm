//! Audited raw allocation substrate for ADR 0046's RegionSet tournament.
//!
//! This module implements only B4, the separate unified-backing falsification
//! control. The live candidate is one thin handle to the actual 32-byte core.
//! Every backing access starts at that core. No pointer, reference into
//! backing, or integer address leaves this module.

use core::mem::{align_of, size_of};
use core::ptr::{self, NonNull};
use std::alloc::{Layout, alloc, dealloc};

use super::super::super::term_domain::{PublicationTargetMarker, SchedulerTermLease};
use super::super::{AttachmentGenerationCursor, AttachmentSlotState, VacantAttachmentSlot};
use super::{MAX_EXECUTION_EXTERNAL_OWNER_SLOT, MAX_PROCESS_HEAP_WORDS};
use super::{
    RegionSetAllocationLayout, RegionSetB4EvidenceInput, RegionSetLayoutSection,
    RegionSetObservedStartShape, RegionSetStorageCandidate, RegionSetStorageEvidenceAllocation,
    RegionSetStorageEvidenceAllocationFailure, RegionSetStorageEvidenceAllocatorSnapshot,
    RegionSetStorageEvidenceAuthority, RegionSetStorageEvidenceFailure,
    RegionSetStorageEvidenceFaultPoint, RegionSetStorageEvidenceInputKind,
    RegionSetStorageEvidenceRejection, RegionSetStorageGeometry, RegionSetStorageGrowthReport,
    RegionSetStorageLayoutPlan, RegionSetStorageSection, plan_storage_layout,
};
use crate::execution_word::ObjectStorageWord;

const B4_CANDIDATE_DISCRIMINANT: u8 = 4;
const DESCRIPTOR_SIGNATURE: u32 = 0x4452_5334;
const DESCRIPTOR_CHECKSUM_MASK: u32 = 0x00ff_ffff;
const DIRECT_PAIR_BITS: u32 = 100;
const COLD_PAIR_BITS: u32 = 56;

#[repr(C)]
struct B4OwnerCore {
    marker: PublicationTargetMarker,
    backing: Option<NonNull<u8>>,
}

/// Canonical B4 header stored at the start of every inhabited backing.
///
/// The checksum covers the four canonical packed-geometry words and the
/// requested allocation bytes. Alignment is reconstructed from the safe
/// planner rather than trusted from backing. No address or padding is signed.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct B4Descriptor {
    format: u64,
    packed_geometry: [u64; 4],
    allocation_bytes: u64,
}

impl B4Descriptor {
    fn new(plan: RegionSetStorageLayoutPlan) -> Result<Self, RegionSetStorageEvidenceRejection> {
        if plan.candidate != RegionSetStorageCandidate::UnifiedBoxedCore
            || plan.storage_shares_owner_allocation
        {
            return Err(RegionSetStorageEvidenceRejection::DescriptorEncoding);
        }
        let allocation = plan
            .storage_allocation
            .ok_or(RegionSetStorageEvidenceRejection::DescriptorEncoding)?;
        if allocation.alignment != align_of::<B4Descriptor>() {
            return Err(RegionSetStorageEvidenceRejection::DescriptorEncoding);
        }
        let packed = pack_geometry(plan.geometry)?;
        let allocation_bytes = u64::try_from(allocation.bytes)
            .map_err(|_| RegionSetStorageEvidenceRejection::DescriptorEncoding)?;
        let checksum = descriptor_checksum(packed, allocation_bytes);
        Ok(Self {
            format: (u64::from(DESCRIPTOR_SIGNATURE) << 32)
                | (u64::from(checksum) << 8)
                | u64::from(B4_CANDIDATE_DISCRIMINANT),
            packed_geometry: packed,
            allocation_bytes,
        })
    }

    fn decode(self) -> Result<DecodedDescriptor, RegionSetStorageEvidenceRejection> {
        let signature = u32::try_from(self.format >> 32)
            .map_err(|_| RegionSetStorageEvidenceRejection::DescriptorSignatureMismatch)?;
        if signature != DESCRIPTOR_SIGNATURE {
            return Err(RegionSetStorageEvidenceRejection::DescriptorSignatureMismatch);
        }
        let candidate = self.format as u8;
        if candidate != B4_CANDIDATE_DISCRIMINANT {
            return Err(
                RegionSetStorageEvidenceRejection::DescriptorCandidateMismatch { found: candidate },
            );
        }
        let expected_checksum =
            u32::try_from((self.format >> 8) & u64::from(DESCRIPTOR_CHECKSUM_MASK))
                .expect("a 24-bit checksum fits u32");
        if descriptor_checksum(self.packed_geometry, self.allocation_bytes) != expected_checksum {
            return Err(RegionSetStorageEvidenceRejection::DescriptorChecksumMismatch);
        }

        let geometry = unpack_geometry(self.packed_geometry)?;
        let plan = plan_storage_layout(RegionSetStorageCandidate::UnifiedBoxedCore, geometry)
            .map_err(RegionSetStorageEvidenceRejection::DescriptorGeometry)?;
        let reconstructed = plan
            .storage_allocation
            .ok_or(RegionSetStorageEvidenceRejection::DescriptorSignatureMismatch)?;
        let stored = RegionSetAllocationLayout {
            bytes: usize::try_from(self.allocation_bytes)
                .map_err(|_| RegionSetStorageEvidenceRejection::DescriptorEncoding)?,
            alignment: align_of::<B4Descriptor>(),
        };
        if stored != reconstructed {
            return Err(
                RegionSetStorageEvidenceRejection::DeallocationLayoutMismatch {
                    allocated: stored,
                    reconstructed,
                },
            );
        }
        let layout = layout_from_signature(stored)?;
        Ok(DecodedDescriptor {
            geometry,
            plan,
            layout,
        })
    }

    #[cfg(test)]
    fn with_checksum(mut self) -> Self {
        let checksum = descriptor_checksum(self.packed_geometry, self.allocation_bytes);
        self.format &= !(u64::from(DESCRIPTOR_CHECKSUM_MASK) << 8);
        self.format |= u64::from(checksum) << 8;
        self
    }
}

#[derive(Clone, Copy)]
struct DecodedDescriptor {
    geometry: RegionSetStorageGeometry,
    plan: RegionSetStorageLayoutPlan,
    layout: Layout,
}

const _: () = {
    assert!(size_of::<Option<NonNull<u8>>>() == 8);
    assert!(align_of::<Option<NonNull<u8>>>() == 8);
    assert!(size_of::<B4OwnerCore>() == 32);
    assert!(align_of::<B4OwnerCore>() == 8);
    assert!(size_of::<B4Descriptor>() == 48);
    assert!(align_of::<B4Descriptor>() == 8);
    assert!(2 * DIRECT_PAIR_BITS + COLD_PAIR_BITS == 256);
};

#[derive(Clone, Copy)]
struct AllocationLedger {
    snapshot: RegionSetStorageEvidenceAllocatorSnapshot,
    owner_core_live: bool,
    transient_backing_bytes: usize,
    detached_backing_bytes: usize,
}

impl Default for AllocationLedger {
    fn default() -> Self {
        Self {
            snapshot: RegionSetStorageEvidenceAllocatorSnapshot {
                work_accounting_exact: true,
                ..RegionSetStorageEvidenceAllocatorSnapshot::default()
            },
            owner_core_live: false,
            transient_backing_bytes: 0,
            detached_backing_bytes: 0,
        }
    }
}

impl AllocationLedger {
    fn snapshot(self) -> RegionSetStorageEvidenceAllocatorSnapshot {
        self.snapshot
    }

    fn record_attempt(&mut self) -> Result<(), RegionSetStorageEvidenceRejection> {
        self.snapshot.allocation_attempts = self
            .snapshot
            .allocation_attempts
            .checked_add(1)
            .ok_or(RegionSetStorageEvidenceRejection::AccountingOverflow)?;
        Ok(())
    }

    fn record_refusal(&mut self) -> Result<(), RegionSetStorageEvidenceRejection> {
        self.snapshot.allocation_refusals = self
            .snapshot
            .allocation_refusals
            .checked_add(1)
            .ok_or(RegionSetStorageEvidenceRejection::AccountingOverflow)?;
        Ok(())
    }

    fn record_allocation(
        &mut self,
        layout: Layout,
    ) -> Result<(), RegionSetStorageEvidenceRejection> {
        self.snapshot.allocation_calls = self
            .snapshot
            .allocation_calls
            .checked_add(1)
            .ok_or(RegionSetStorageEvidenceRejection::AccountingOverflow)?;
        self.snapshot.requested_bytes_allocated = self
            .snapshot
            .requested_bytes_allocated
            .checked_add(layout.size())
            .ok_or(RegionSetStorageEvidenceRejection::AccountingOverflow)?;
        self.snapshot.live_allocations = self
            .snapshot
            .live_allocations
            .checked_add(1)
            .ok_or(RegionSetStorageEvidenceRejection::AccountingOverflow)?;
        self.snapshot.live_requested_bytes = self
            .snapshot
            .live_requested_bytes
            .checked_add(layout.size())
            .ok_or(RegionSetStorageEvidenceRejection::AccountingOverflow)?;
        self.snapshot.peak_live_allocations = self
            .snapshot
            .peak_live_allocations
            .max(self.snapshot.live_allocations);
        self.snapshot.peak_live_requested_bytes = self
            .snapshot
            .peak_live_requested_bytes
            .max(self.snapshot.live_requested_bytes);
        Ok(())
    }

    fn record_deallocation(&mut self, layout: Layout) {
        self.snapshot.deallocation_calls = self
            .snapshot
            .deallocation_calls
            .checked_add(1)
            .expect("deallocations cannot exceed successful allocations");
        self.snapshot.requested_bytes_deallocated = self
            .snapshot
            .requested_bytes_deallocated
            .checked_add(layout.size())
            .expect("deallocated bytes cannot exceed allocated bytes");
        self.snapshot.live_allocations = self
            .snapshot
            .live_allocations
            .checked_sub(1)
            .expect("a retired allocation was recorded live");
        self.snapshot.live_requested_bytes = self
            .snapshot
            .live_requested_bytes
            .checked_sub(layout.size())
            .expect("retired requested bytes were recorded live");
    }

    fn record_quarantine(&mut self, requested_bytes: usize) {
        bump(
            &mut self.snapshot.quarantined_allocations,
            1,
            &mut self.snapshot.work_accounting_exact,
        );
        bump(
            &mut self.snapshot.quarantined_requested_bytes,
            requested_bytes,
            &mut self.snapshot.work_accounting_exact,
        );
        self.update_candidate_peak();
    }

    fn record_owner_core_allocation(&mut self) {
        self.snapshot.candidate_owner_core_bytes = size_of::<B4OwnerCore>();
        self.owner_core_live = true;
        self.update_candidate_peak();
    }

    fn record_owner_core_retirement(&mut self) {
        self.owner_core_live = false;
    }

    fn record_transient_backing_allocation(&mut self, bytes: usize) {
        self.transient_backing_bytes = self
            .transient_backing_bytes
            .checked_add(bytes)
            .expect("candidate backing bytes fit the allocator ledger");
        self.update_candidate_peak();
    }

    fn record_transient_backing_retirement(&mut self, bytes: usize) {
        self.transient_backing_bytes = self
            .transient_backing_bytes
            .checked_sub(bytes)
            .expect("a prepared backing was recorded transient");
    }

    fn record_initial_backing_publication(&mut self, bytes: usize) {
        self.record_transient_backing_retirement(bytes);
        if self.snapshot.candidate_initial_backing_bytes == 0 {
            self.snapshot.candidate_initial_backing_bytes = bytes;
        }
        self.snapshot.candidate_current_backing_bytes = bytes;
        self.update_candidate_peak();
    }

    fn record_replacement_publication(&mut self, bytes: usize) {
        self.record_transient_backing_retirement(bytes);
        let old = core::mem::replace(&mut self.snapshot.candidate_current_backing_bytes, bytes);
        self.detached_backing_bytes = self
            .detached_backing_bytes
            .checked_add(old)
            .expect("candidate detached bytes fit the allocator ledger");
        if self.snapshot.candidate_initial_backing_bytes == 0 {
            self.snapshot.candidate_initial_backing_bytes = bytes;
        }
        self.update_candidate_peak();
    }

    fn detach_current_backing(&mut self) -> usize {
        let bytes = core::mem::take(&mut self.snapshot.candidate_current_backing_bytes);
        self.detached_backing_bytes = self
            .detached_backing_bytes
            .checked_add(bytes)
            .expect("candidate detached bytes fit the allocator ledger");
        bytes
    }

    fn record_detached_backing_retirement(&mut self, bytes: usize) {
        self.detached_backing_bytes = self
            .detached_backing_bytes
            .checked_sub(bytes)
            .expect("a retired backing was recorded detached");
    }

    fn update_candidate_peak(&mut self) {
        let owner = usize::from(self.owner_core_live) * size_of::<B4OwnerCore>();
        let total = owner
            .checked_add(self.snapshot.candidate_current_backing_bytes)
            .and_then(|value| value.checked_add(self.transient_backing_bytes))
            .and_then(|value| value.checked_add(self.detached_backing_bytes));
        match total {
            Some(total) => {
                self.snapshot.candidate_peak_live_requested_bytes =
                    self.snapshot.candidate_peak_live_requested_bytes.max(total);
            }
            None => {
                self.snapshot.candidate_peak_live_requested_bytes = usize::MAX;
                self.snapshot.work_accounting_exact = false;
            }
        }
    }

    fn record_work(&mut self, work: WorkCounter, amount: usize) {
        let exact = &mut self.snapshot.work_accounting_exact;
        let target = match work {
            WorkCounter::DestinationWordInitialization => {
                &mut self.snapshot.destination_word_initializations
            }
            WorkCounter::FreshWordValueInitialization => {
                &mut self.snapshot.fresh_word_value_initializations
            }
            WorkCounter::LiveWordCopy => &mut self.snapshot.live_word_copies,
            WorkCounter::DestinationStartByteInitialization => {
                &mut self.snapshot.destination_start_byte_initializations
            }
            WorkCounter::FreshStartShapeInitialization => {
                &mut self.snapshot.fresh_start_shape_initializations
            }
            WorkCounter::LiveStartShapeCopy => &mut self.snapshot.live_start_shape_copies,
            WorkCounter::DestinationColdSlotInitialization => {
                &mut self.snapshot.destination_cold_slot_initializations
            }
            WorkCounter::FreshColdSlotInitialization => {
                &mut self.snapshot.fresh_cold_slot_initializations
            }
            WorkCounter::LiveColdSlotCopy => &mut self.snapshot.live_cold_slot_copies,
            WorkCounter::Observation => &mut self.snapshot.observation_calls,
            WorkCounter::CoreBackingLoad => &mut self.snapshot.core_backing_loads,
            WorkCounter::DescriptorRead => &mut self.snapshot.descriptor_reads,
            WorkCounter::PayloadRead => &mut self.snapshot.payload_reads,
            WorkCounter::PointerResolution => &mut self.snapshot.pointer_resolutions,
            WorkCounter::Growth => &mut self.snapshot.growth_operations,
            WorkCounter::CorePointerSwap => &mut self.snapshot.core_pointer_swaps,
            WorkCounter::MarkerMint => &mut self.snapshot.marker_mints,
            WorkCounter::MarkerClaim => &mut self.snapshot.marker_claims,
            WorkCounter::MarkerWeakDrop => &mut self.snapshot.marker_weak_drops,
            WorkCounter::DeallocationLayoutReconstruction => {
                &mut self.snapshot.deallocation_layout_reconstructions
            }
        };
        bump(target, amount, exact);
    }
}

#[derive(Clone, Copy)]
enum WorkCounter {
    DestinationWordInitialization,
    FreshWordValueInitialization,
    LiveWordCopy,
    DestinationStartByteInitialization,
    FreshStartShapeInitialization,
    LiveStartShapeCopy,
    DestinationColdSlotInitialization,
    FreshColdSlotInitialization,
    LiveColdSlotCopy,
    Observation,
    CoreBackingLoad,
    DescriptorRead,
    PayloadRead,
    PointerResolution,
    Growth,
    CorePointerSwap,
    MarkerMint,
    MarkerClaim,
    MarkerWeakDrop,
    DeallocationLayoutReconstruction,
}

fn bump(target: &mut usize, amount: usize, exact: &mut bool) {
    match target.checked_add(amount) {
        Some(next) => *target = next,
        None => {
            *target = usize::MAX;
            *exact = false;
        }
    }
}

struct PreparedCore {
    base: NonNull<B4OwnerCore>,
    armed: bool,
}

impl PreparedCore {
    fn allocate(
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        ledger: &mut AllocationLedger,
    ) -> Result<Self, RegionSetStorageEvidenceRejection> {
        let base = allocate_nonnull(
            Layout::new::<B4OwnerCore>(),
            RegionSetStorageEvidenceAllocation::OwnerCore,
            fault,
            ledger,
        )?
        .cast();
        ledger.record_owner_core_allocation();
        Ok(Self { base, armed: true })
    }

    fn publish(mut self, marker: PublicationTargetMarker, backing: Option<NonNull<u8>>) -> B4Owner {
        // SAFETY: `base` is a live aligned core allocation. Neither field has
        // been initialized. Publication writes both fields exactly once and is
        // infallible.
        unsafe {
            ptr::addr_of_mut!((*self.base.as_ptr()).marker).write(marker);
            ptr::addr_of_mut!((*self.base.as_ptr()).backing).write(backing);
        }
        self.armed = false;
        B4Owner {
            core: Some(self.base),
        }
    }

    fn retire(mut self, ledger: &mut AllocationLedger) {
        ledger.record_owner_core_retirement();
        ledger.record_deallocation(Layout::new::<B4OwnerCore>());
        // SAFETY: no core field was initialized before publication, and this
        // allocation came from the same static layout.
        unsafe { dealloc(self.base.cast().as_ptr(), Layout::new::<B4OwnerCore>()) };
        self.armed = false;
    }
}

impl Drop for PreparedCore {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // SAFETY: a still-armed prepared core has no initialized fields and
        // came from this exact static layout.
        unsafe { dealloc(self.base.cast().as_ptr(), Layout::new::<B4OwnerCore>()) };
    }
}

struct PreparedBacking {
    base: NonNull<u8>,
    layout: Layout,
    plan: RegionSetStorageLayoutPlan,
    initialized_cold_slots: usize,
    armed: bool,
}

impl PreparedBacking {
    fn allocate(
        plan: RegionSetStorageLayoutPlan,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        ledger: &mut AllocationLedger,
    ) -> Result<Self, RegionSetStorageEvidenceRejection> {
        let signature = plan
            .storage_allocation
            .expect("an inhabited B4 plan has backing storage");
        let layout = layout_from_signature(signature)?;
        let base = allocate_nonnull(
            layout,
            RegionSetStorageEvidenceAllocation::UnifiedBacking,
            fault,
            ledger,
        )?;
        ledger.record_transient_backing_allocation(layout.size());
        Ok(Self {
            base,
            layout,
            plan,
            initialized_cold_slots: 0,
            armed: true,
        })
    }

    fn initialize_from_input(
        &mut self,
        input: RegionSetB4EvidenceInput<'_>,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        ledger: &mut AllocationLedger,
    ) -> Result<(), RegionSetStorageEvidenceRejection> {
        self.write_descriptor()?;
        inject_exact(
            fault,
            RegionSetStorageEvidenceFaultPoint::DescriptorInitialization,
        )?;

        self.initialize_words_from_input(
            self.plan
                .young_words
                .expect("inhabited plan has young words"),
            input.geometry.young_capacity,
            input.young_words,
            fault,
            DirectInitialization::YoungWords,
            ledger,
        )?;
        self.initialize_starts_from_input(
            self.plan
                .young_starts
                .expect("inhabited plan has young starts"),
            input.geometry.young_capacity,
            input.young_starts,
            fault,
            DirectInitialization::YoungStarts,
            ledger,
        )?;
        self.initialize_words_from_input(
            self.plan.old_words.expect("inhabited plan has old words"),
            input.geometry.old_capacity,
            input.old_words,
            fault,
            DirectInitialization::OldWords,
            ledger,
        )?;
        self.initialize_starts_from_input(
            self.plan.old_starts.expect("inhabited plan has old starts"),
            input.geometry.old_capacity,
            input.old_starts,
            fault,
            DirectInitialization::OldStarts,
            ledger,
        )?;
        self.initialize_cold_from_input(input.geometry.cold_capacity, fault, ledger)?;
        self.seal(ledger)
    }

    fn write_descriptor(&mut self) -> Result<(), RegionSetStorageEvidenceRejection> {
        let descriptor = self
            .plan
            .descriptor
            .expect("inhabited B4 plan has a descriptor");
        debug_assert_eq!(descriptor.bytes, size_of::<B4Descriptor>());
        let value = B4Descriptor::new(self.plan)?;
        // SAFETY: the checked descriptor section is aligned, in bounds, and
        // uninitialized. `value` is fully initialized canonical bytes.
        unsafe {
            self.section_pointer::<B4Descriptor>(descriptor)
                .as_ptr()
                .write(value);
        }
        Ok(())
    }

    fn initialize_words_from_input(
        &mut self,
        section: RegionSetLayoutSection,
        capacity: usize,
        live: &[ObjectStorageWord],
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        stage: DirectInitialization,
        ledger: &mut AllocationLedger,
    ) -> Result<(), RegionSetStorageEvidenceRejection> {
        inject_progress(fault, stage.fault(0))?;
        let base = self.section_pointer::<ObjectStorageWord>(section);
        for index in 0..capacity {
            let word = live
                .get(index)
                .copied()
                .unwrap_or_else(ObjectStorageWord::uninitialized);
            // SAFETY: each checked destination slot is written exactly once.
            unsafe { base.as_ptr().add(index).write(word) };
            ledger.record_work(WorkCounter::DestinationWordInitialization, 1);
            ledger.record_work(WorkCounter::FreshWordValueInitialization, 1);
            inject_progress(fault, stage.fault(index + 1))?;
        }
        Ok(())
    }

    fn initialize_starts_from_input(
        &mut self,
        section: RegionSetLayoutSection,
        capacity: usize,
        live: &[RegionSetObservedStartShape],
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        stage: DirectInitialization,
        ledger: &mut AllocationLedger,
    ) -> Result<(), RegionSetStorageEvidenceRejection> {
        inject_progress(fault, stage.fault(0))?;
        let base = self.section_pointer::<u8>(section);
        for byte_index in 0..section.bytes {
            let first_word = byte_index * 4;
            let initialized_shapes = capacity.saturating_sub(first_word).min(4);
            let byte = packed_byte(capacity, byte_index, |word_index| {
                live.get(word_index).copied()
            });
            // SAFETY: each checked destination byte is written exactly once.
            unsafe { base.as_ptr().add(byte_index).write(byte) };
            ledger.record_work(WorkCounter::DestinationStartByteInitialization, 1);
            ledger.record_work(
                WorkCounter::FreshStartShapeInitialization,
                initialized_shapes,
            );
            inject_progress(fault, stage.fault(byte_index + 1))?;
        }
        Ok(())
    }

    fn initialize_cold_from_input(
        &mut self,
        capacity: usize,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        ledger: &mut AllocationLedger,
    ) -> Result<(), RegionSetStorageEvidenceRejection> {
        inject_progress(
            fault,
            RegionSetStorageEvidenceFaultPoint::ColdSlotInitialization { completed: 0 },
        )?;
        let section = self.plan.cold_slots.expect("inhabited plan has cold slots");
        let base = self.section_pointer::<AttachmentSlotState>(section);
        for index in 0..capacity {
            let vacant = AttachmentSlotState::Vacant(VacantAttachmentSlot {
                next_generation: AttachmentGenerationCursor::new(),
            });
            // SAFETY: each checked destination slot is written exactly once and
            // immediately included in partial-initialization cleanup.
            unsafe { base.as_ptr().add(index).write(vacant) };
            self.initialized_cold_slots = index + 1;
            ledger.record_work(WorkCounter::DestinationColdSlotInitialization, 1);
            ledger.record_work(WorkCounter::FreshColdSlotInitialization, 1);
            inject_progress(
                fault,
                RegionSetStorageEvidenceFaultPoint::ColdSlotInitialization {
                    completed: index + 1,
                },
            )?;
        }
        Ok(())
    }

    fn initialize_from_current(
        &mut self,
        session: &mut B4Session,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
    ) -> Result<(), RegionSetStorageEvidenceRejection> {
        self.write_descriptor()?;
        inject_exact(
            fault,
            RegionSetStorageEvidenceFaultPoint::DescriptorInitialization,
        )?;
        let geometry = self.plan.geometry;
        self.initialize_words_from_current(
            session,
            self.plan
                .young_words
                .expect("inhabited plan has young words"),
            RegionSetStorageSection::Young,
            geometry.young_len,
            geometry.young_capacity,
            fault,
            DirectInitialization::YoungWords,
        )?;
        self.initialize_starts_from_current(
            session,
            self.plan
                .young_starts
                .expect("inhabited plan has young starts"),
            RegionSetStorageSection::Young,
            geometry.young_len,
            geometry.young_capacity,
            fault,
            DirectInitialization::YoungStarts,
        )?;
        self.initialize_words_from_current(
            session,
            self.plan.old_words.expect("inhabited plan has old words"),
            RegionSetStorageSection::Old,
            geometry.old_len,
            geometry.old_capacity,
            fault,
            DirectInitialization::OldWords,
        )?;
        self.initialize_starts_from_current(
            session,
            self.plan.old_starts.expect("inhabited plan has old starts"),
            RegionSetStorageSection::Old,
            geometry.old_len,
            geometry.old_capacity,
            fault,
            DirectInitialization::OldStarts,
        )?;
        self.initialize_cold_from_current(session, geometry.cold_capacity, fault)?;
        self.seal(&mut session.ledger)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the audited growth copy names exact source, destination, and fault geometry"
    )]
    fn initialize_words_from_current(
        &mut self,
        session: &mut B4Session,
        section: RegionSetLayoutSection,
        logical: RegionSetStorageSection,
        live_len: usize,
        capacity: usize,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        stage: DirectInitialization,
    ) -> Result<(), RegionSetStorageEvidenceRejection> {
        inject_progress(fault, stage.fault(0))?;
        let base = self.section_pointer::<ObjectStorageWord>(section);
        for index in 0..capacity {
            let word = if index < live_len {
                let word = session
                    .word_for_growth(logical, index)?
                    .expect("checked live length resolves through the current core backing");
                session.ledger.record_work(WorkCounter::LiveWordCopy, 1);
                word
            } else {
                session
                    .ledger
                    .record_work(WorkCounter::FreshWordValueInitialization, 1);
                ObjectStorageWord::uninitialized()
            };
            // SAFETY: each checked destination slot is written exactly once.
            unsafe { base.as_ptr().add(index).write(word) };
            session
                .ledger
                .record_work(WorkCounter::DestinationWordInitialization, 1);
            inject_progress(fault, stage.fault(index + 1))?;
        }
        Ok(())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the audited growth copy names exact source, destination, and fault geometry"
    )]
    fn initialize_starts_from_current(
        &mut self,
        session: &mut B4Session,
        section: RegionSetLayoutSection,
        logical: RegionSetStorageSection,
        live_len: usize,
        capacity: usize,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        stage: DirectInitialization,
    ) -> Result<(), RegionSetStorageEvidenceRejection> {
        inject_progress(fault, stage.fault(0))?;
        let base = self.section_pointer::<u8>(section);
        for byte_index in 0..section.bytes {
            let mut copied = 0;
            let first_word = byte_index * 4;
            let initialized_shapes = capacity.saturating_sub(first_word).min(4);
            let byte = packed_byte_result(capacity, byte_index, |word_index| {
                if word_index < live_len {
                    copied += 1;
                    session.start_for_growth(logical, word_index)
                } else {
                    Ok(None)
                }
            })?;
            // SAFETY: each checked destination byte is written exactly once.
            unsafe { base.as_ptr().add(byte_index).write(byte) };
            session
                .ledger
                .record_work(WorkCounter::DestinationStartByteInitialization, 1);
            session
                .ledger
                .record_work(WorkCounter::LiveStartShapeCopy, copied);
            session.ledger.record_work(
                WorkCounter::FreshStartShapeInitialization,
                initialized_shapes - copied,
            );
            inject_progress(fault, stage.fault(byte_index + 1))?;
        }
        Ok(())
    }

    fn initialize_cold_from_current(
        &mut self,
        session: &mut B4Session,
        capacity: usize,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
    ) -> Result<(), RegionSetStorageEvidenceRejection> {
        inject_progress(
            fault,
            RegionSetStorageEvidenceFaultPoint::ColdSlotInitialization { completed: 0 },
        )?;
        let previous_capacity = session.current_geometry_internal()?.cold_capacity;
        let section = self.plan.cold_slots.expect("inhabited plan has cold slots");
        let base = self.section_pointer::<AttachmentSlotState>(section);
        for index in 0..capacity {
            let cursor = if index < previous_capacity {
                let cursor = session.vacant_cursor_for_growth(index)?;
                session.ledger.record_work(WorkCounter::LiveColdSlotCopy, 1);
                cursor
            } else {
                session
                    .ledger
                    .record_work(WorkCounter::FreshColdSlotInitialization, 1);
                AttachmentGenerationCursor::new()
            };
            let vacant = AttachmentSlotState::Vacant(VacantAttachmentSlot {
                next_generation: cursor,
            });
            // SAFETY: each checked destination slot is written exactly once and
            // immediately included in partial-initialization cleanup.
            unsafe { base.as_ptr().add(index).write(vacant) };
            self.initialized_cold_slots = index + 1;
            session
                .ledger
                .record_work(WorkCounter::DestinationColdSlotInitialization, 1);
            inject_progress(
                fault,
                RegionSetStorageEvidenceFaultPoint::ColdSlotInitialization {
                    completed: index + 1,
                },
            )?;
        }
        Ok(())
    }

    fn seal(&self, ledger: &mut AllocationLedger) -> Result<(), RegionSetStorageEvidenceRejection> {
        let decoded = resolve_backing(self.base, Some(ledger))?;
        if decoded.layout != self.layout || decoded.plan != self.plan {
            return Err(
                RegionSetStorageEvidenceRejection::DeallocationLayoutMismatch {
                    allocated: self.layout.into(),
                    reconstructed: decoded.layout.into(),
                },
            );
        }
        Ok(())
    }

    fn publish(mut self) -> NonNull<u8> {
        self.armed = false;
        self.base
    }

    fn retire(mut self, ledger: &mut AllocationLedger) {
        self.drop_initialized_cold();
        ledger.record_transient_backing_retirement(self.layout.size());
        ledger.record_deallocation(self.layout);
        // SAFETY: this transient candidate retains the exact successful layout.
        unsafe { dealloc(self.base.as_ptr(), self.layout) };
        self.armed = false;
    }

    fn drop_initialized_cold(&mut self) {
        let Some(section) = self.plan.cold_slots else {
            return;
        };
        // SAFETY: the count advances immediately after each initialized slot.
        unsafe {
            let base = self.section_pointer::<AttachmentSlotState>(section);
            for index in 0..self.initialized_cold_slots {
                ptr::drop_in_place(base.as_ptr().add(index));
            }
        }
        self.initialized_cold_slots = 0;
    }

    fn section_pointer<T>(&self, section: RegionSetLayoutSection) -> NonNull<T> {
        debug_assert!(section.offset <= self.layout.size());
        debug_assert!(section.bytes <= self.layout.size() - section.offset);
        // SAFETY: the safe planner produced an in-bounds aligned section. The
        // pointer is derived only from the allocator-returned provenance.
        unsafe { NonNull::new_unchecked(self.base.as_ptr().add(section.offset).cast::<T>()) }
    }
}

impl Drop for PreparedBacking {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.drop_initialized_cold();
        // SAFETY: an armed transient candidate retains its exact successful
        // allocation layout and has never transferred ownership to a core.
        unsafe { dealloc(self.base.as_ptr(), self.layout) };
    }
}

#[derive(Clone, Copy)]
enum DirectInitialization {
    YoungWords,
    YoungStarts,
    OldWords,
    OldStarts,
}

impl DirectInitialization {
    fn fault(self, completed: usize) -> RegionSetStorageEvidenceFaultPoint {
        match self {
            Self::YoungWords => {
                RegionSetStorageEvidenceFaultPoint::YoungWordInitialization { completed }
            }
            Self::YoungStarts => {
                RegionSetStorageEvidenceFaultPoint::YoungStartInitialization { completed }
            }
            Self::OldWords => {
                RegionSetStorageEvidenceFaultPoint::OldWordInitialization { completed }
            }
            Self::OldStarts => {
                RegionSetStorageEvidenceFaultPoint::OldStartInitialization { completed }
            }
        }
    }
}

/// The complete live B4 ownership handle. Its only state is one niche-encoded
/// pointer to the actual 32-byte core.
struct B4Owner {
    core: Option<NonNull<B4OwnerCore>>,
}

const _: () = {
    assert!(size_of::<B4Owner>() == size_of::<usize>());
    assert!(align_of::<B4Owner>() == align_of::<usize>());
};

impl B4Owner {
    fn backing(&self, ledger: &mut AllocationLedger) -> Option<NonNull<u8>> {
        ledger.record_work(WorkCounter::CoreBackingLoad, 1);
        let core = self.core.expect("a live B4 owner retains its core");
        // SAFETY: a published core initializes the backing field. The copied
        // pointer is used only while the core-owned backing remains live.
        unsafe { ptr::addr_of!((*core.as_ptr()).backing).read() }
    }

    fn set_backing(&mut self, backing: Option<NonNull<u8>>) {
        let core = self.core.expect("a live B4 owner retains its core");
        // SAFETY: publication initialized the field, and exclusive owner access
        // serializes the one normal successful evidence commit.
        unsafe { ptr::addr_of_mut!((*core.as_ptr()).backing).write(backing) };
    }

    fn authority(
        &self,
        lease: &SchedulerTermLease,
        ledger: &mut AllocationLedger,
    ) -> Result<RegionSetStorageEvidenceAuthority, super::TermDomainClockRejection> {
        ledger.record_work(WorkCounter::MarkerClaim, 1);
        let core = self.core.expect("a live B4 owner retains its core");
        // SAFETY: publication initialized the marker, which remains live until
        // teardown. The claim is copied and cannot retain the marker borrow.
        let claim = unsafe { (&*ptr::addr_of!((*core.as_ptr()).marker)).claim(lease)? };
        Ok(RegionSetStorageEvidenceAuthority {
            owner_generation: claim.generation(),
            scope_epoch: claim.epoch(),
        })
    }

    fn retire(mut self, ledger: &mut AllocationLedger) {
        let rejection = self.teardown(Some(ledger));
        if let Some(rejection) = rejection
            && !std::thread::panicking()
        {
            panic!("B4 teardown quarantined corrupt backing: {rejection:?}");
        }
    }

    fn teardown(
        &mut self,
        mut ledger: Option<&mut AllocationLedger>,
    ) -> Option<RegionSetStorageEvidenceRejection> {
        let core = self.core.take()?;
        if let Some(ledger) = ledger.as_deref_mut() {
            ledger.record_work(WorkCounter::CoreBackingLoad, 1);
        }
        // SAFETY: the published core fields are initialized. Clearing backing
        // happens before every final retirement or quarantine, so the core can
        // never retain a pointer after that terminal.
        let backing = unsafe { ptr::addr_of!((*core.as_ptr()).backing).read() };
        unsafe { ptr::addr_of_mut!((*core.as_ptr()).backing).write(None) };

        let decoded = backing.map(|backing| resolve_backing(backing, ledger.as_deref_mut()));
        if backing.is_some()
            && let Some(ledger) = ledger.as_deref_mut()
        {
            ledger.detach_current_backing();
        }
        let rejection = match (backing, decoded) {
            (Some(backing), Some(Ok(decoded))) => {
                retire_decoded_backing(backing, decoded, ledger.as_deref_mut());
                None
            }
            (Some(_), Some(Err(rejection))) => {
                if let Some(ledger) = ledger.as_deref_mut() {
                    let bytes = ledger.detached_backing_bytes;
                    ledger.record_quarantine(bytes);
                }
                Some(rejection)
            }
            (None, None) => None,
            _ => unreachable!("backing and descriptor observation have the same shape"),
        };

        // SAFETY: the marker is initialized and dropped once. The backing field
        // is `None`, then the core returns with its exact static layout.
        unsafe {
            ptr::drop_in_place(ptr::addr_of_mut!((*core.as_ptr()).marker));
            dealloc(core.cast().as_ptr(), Layout::new::<B4OwnerCore>());
        }
        if let Some(ledger) = ledger {
            ledger.record_work(WorkCounter::MarkerWeakDrop, 1);
            ledger.record_owner_core_retirement();
            ledger.record_deallocation(Layout::new::<B4OwnerCore>());
        }
        rejection
    }

    #[cfg(test)]
    fn backing_without_accounting(&self) -> Option<NonNull<u8>> {
        let core = self.core.expect("a live B4 owner retains its core");
        // SAFETY: test-only copied observation of the initialized core field.
        unsafe { ptr::addr_of!((*core.as_ptr()).backing).read() }
    }
}

impl Drop for B4Owner {
    fn drop(&mut self) {
        let rejection = self.teardown(None);
        if let Some(rejection) = rejection
            && !std::thread::panicking()
        {
            panic!("B4 drop quarantined corrupt backing: {rejection:?}");
        }
    }
}

pub(super) struct B4Session {
    owner: B4Owner,
    ledger: AllocationLedger,
}

impl B4Session {
    #[allow(
        clippy::result_large_err,
        reason = "the evidence failure carries its complete allocation and work ledger without allocating"
    )]
    pub(super) fn build(
        lease: &SchedulerTermLease,
        input: RegionSetB4EvidenceInput<'_>,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
    ) -> Result<Self, RegionSetStorageEvidenceFailure> {
        let mut ledger = AllocationLedger::default();
        if fault == Some(RegionSetStorageEvidenceFaultPoint::Plan) {
            return Err(failure(
                RegionSetStorageEvidenceRejection::InjectedFault {
                    fault: RegionSetStorageEvidenceFaultPoint::Plan,
                },
                ledger,
                None,
                None,
            ));
        }
        let plan = match plan_storage_layout(
            RegionSetStorageCandidate::UnifiedBoxedCore,
            input.geometry,
        ) {
            Ok(plan) => plan,
            Err(rejection) => return Err(failure(rejection.into(), ledger, None, None)),
        };
        if let Err(rejection) = validate_input(input) {
            return Err(failure(rejection, ledger, None, None));
        }
        if let Err(rejection) = validate_build_fault(fault, plan) {
            return Err(failure(rejection, ledger, None, None));
        }

        let core = match PreparedCore::allocate(fault, &mut ledger) {
            Ok(core) => core,
            Err(rejection) => return Err(failure(rejection, ledger, None, None)),
        };
        let mut core = Some(core);
        let mut backing = None;
        if plan.storage_allocation.is_some() {
            let mut candidate = match PreparedBacking::allocate(plan, fault, &mut ledger) {
                Ok(candidate) => candidate,
                Err(rejection) => return Err(failure(rejection, ledger, None, core)),
            };
            if let Err(rejection) = candidate.initialize_from_input(input, fault, &mut ledger) {
                backing = Some(candidate);
                return Err(failure(rejection, ledger, backing, core));
            }
            backing = Some(candidate);
        }
        if fault == Some(RegionSetStorageEvidenceFaultPoint::BeforePublication) {
            return Err(failure(
                RegionSetStorageEvidenceRejection::InjectedFault {
                    fault: RegionSetStorageEvidenceFaultPoint::BeforePublication,
                },
                ledger,
                backing,
                core,
            ));
        }

        let marker = match lease.mint_publication_target_marker() {
            Ok(marker) => marker,
            Err(rejection) => return Err(failure(rejection.into(), ledger, backing, core)),
        };
        ledger.record_work(WorkCounter::MarkerMint, 1);
        let published_backing = backing.map(|backing| {
            let bytes = backing.layout.size();
            (backing.publish(), bytes)
        });
        let backing_pointer = published_backing.map(|(backing, _)| backing);
        let owner = core
            .take()
            .expect("the prepared core is live before publication")
            .publish(marker, backing_pointer);
        if let Some((_, bytes)) = published_backing {
            ledger.record_initial_backing_publication(bytes);
        }
        Ok(Self { owner, ledger })
    }

    pub(super) fn allocator_snapshot(&self) -> RegionSetStorageEvidenceAllocatorSnapshot {
        self.ledger.snapshot()
    }

    pub(super) fn geometry(
        &mut self,
    ) -> Result<RegionSetStorageGeometry, RegionSetStorageEvidenceRejection> {
        self.ledger.record_work(WorkCounter::Observation, 1);
        self.current_geometry_internal()
    }

    fn current_geometry_internal(
        &mut self,
    ) -> Result<RegionSetStorageGeometry, RegionSetStorageEvidenceRejection> {
        Ok(self
            .resolve_current()?
            .map_or_else(RegionSetStorageGeometry::default, |resolved| {
                resolved.geometry
            }))
    }

    pub(super) fn authority(
        &mut self,
        lease: &SchedulerTermLease,
    ) -> Result<RegionSetStorageEvidenceAuthority, super::TermDomainClockRejection> {
        self.ledger.record_work(WorkCounter::Observation, 1);
        self.owner.authority(lease, &mut self.ledger)
    }

    pub(super) fn young_word(
        &mut self,
        index: usize,
    ) -> Result<Option<ObjectStorageWord>, RegionSetStorageEvidenceRejection> {
        self.ledger.record_work(WorkCounter::Observation, 1);
        self.word(RegionSetStorageSection::Young, index)
    }

    pub(super) fn young_start(
        &mut self,
        index: usize,
    ) -> Result<Option<RegionSetObservedStartShape>, RegionSetStorageEvidenceRejection> {
        self.ledger.record_work(WorkCounter::Observation, 1);
        self.start(RegionSetStorageSection::Young, index)
    }

    pub(super) fn old_word(
        &mut self,
        index: usize,
    ) -> Result<Option<ObjectStorageWord>, RegionSetStorageEvidenceRejection> {
        self.ledger.record_work(WorkCounter::Observation, 1);
        self.word(RegionSetStorageSection::Old, index)
    }

    pub(super) fn old_start(
        &mut self,
        index: usize,
    ) -> Result<Option<RegionSetObservedStartShape>, RegionSetStorageEvidenceRejection> {
        self.ledger.record_work(WorkCounter::Observation, 1);
        self.start(RegionSetStorageSection::Old, index)
    }

    pub(super) fn cold_slot_is_vacant(
        &mut self,
        index: usize,
    ) -> Result<Option<bool>, RegionSetStorageEvidenceRejection> {
        self.ledger.record_work(WorkCounter::Observation, 1);
        let Some(resolved) = self.resolve_current()? else {
            return Ok(None);
        };
        if index >= resolved.geometry.cold_len {
            return Ok(None);
        }
        let section = resolved
            .plan
            .cold_slots
            .expect("inhabited plan has cold slots");
        let base = section_pointer::<AttachmentSlotState>(resolved.base, resolved.layout, section);
        self.ledger.record_work(WorkCounter::PointerResolution, 1);
        self.ledger.record_work(WorkCounter::PayloadRead, 1);
        // SAFETY: all cold-capacity slots are initialized before publication.
        let vacant = matches!(
            unsafe { &*base.as_ptr().add(index) },
            AttachmentSlotState::Vacant(_)
        );
        Ok(Some(vacant))
    }

    pub(super) fn young_projection_is_stable(
        &mut self,
        index: usize,
    ) -> Result<bool, RegionSetStorageEvidenceRejection> {
        self.ledger.record_work(WorkCounter::Observation, 1);
        let first = self.word_pointer(RegionSetStorageSection::Young, index)?;
        let second = self.word_pointer(RegionSetStorageSection::Young, index)?;
        Ok(matches!((first, second), (Some(first), Some(second)) if first == second))
    }

    fn word_for_growth(
        &mut self,
        section: RegionSetStorageSection,
        index: usize,
    ) -> Result<Option<ObjectStorageWord>, RegionSetStorageEvidenceRejection> {
        self.word(section, index)
    }

    fn start_for_growth(
        &mut self,
        section: RegionSetStorageSection,
        index: usize,
    ) -> Result<Option<RegionSetObservedStartShape>, RegionSetStorageEvidenceRejection> {
        self.start(section, index)
    }

    fn vacant_cursor_for_growth(
        &mut self,
        index: usize,
    ) -> Result<AttachmentGenerationCursor, RegionSetStorageEvidenceRejection> {
        let resolved = self
            .resolve_current()?
            .expect("a positive previous cold capacity has backing");
        let section = resolved
            .plan
            .cold_slots
            .expect("inhabited plan has cold slots");
        debug_assert!(index < resolved.geometry.cold_capacity);
        let base = section_pointer::<AttachmentSlotState>(resolved.base, resolved.layout, section);
        self.ledger.record_work(WorkCounter::PointerResolution, 1);
        self.ledger.record_work(WorkCounter::PayloadRead, 1);
        // SAFETY: every cold-capacity slot is initialized and still live.
        match unsafe { &*base.as_ptr().add(index) } {
            AttachmentSlotState::Vacant(vacant) => Ok(vacant.next_generation),
            AttachmentSlotState::Occupied(_) => {
                Err(RegionSetStorageEvidenceRejection::ColdSlotNotVacant { index })
            }
        }
    }

    fn word(
        &mut self,
        section: RegionSetStorageSection,
        index: usize,
    ) -> Result<Option<ObjectStorageWord>, RegionSetStorageEvidenceRejection> {
        let Some(resolved) = self.resolve_current()? else {
            return Ok(None);
        };
        let (len, layout) = match section {
            RegionSetStorageSection::Young => {
                (resolved.geometry.young_len, resolved.plan.young_words)
            }
            RegionSetStorageSection::Old => (resolved.geometry.old_len, resolved.plan.old_words),
            RegionSetStorageSection::Cold => return Ok(None),
        };
        if index >= len {
            return Ok(None);
        }
        let base = section_pointer::<ObjectStorageWord>(
            resolved.base,
            resolved.layout,
            layout.expect("inhabited plan has direct words"),
        );
        self.ledger.record_work(WorkCounter::PointerResolution, 1);
        self.ledger.record_work(WorkCounter::PayloadRead, 1);
        // SAFETY: index is below the checked live length and every capacity
        // slot was initialized before publication. The copied word is inert.
        Ok(Some(unsafe { base.as_ptr().add(index).read() }))
    }

    fn start(
        &mut self,
        section: RegionSetStorageSection,
        index: usize,
    ) -> Result<Option<RegionSetObservedStartShape>, RegionSetStorageEvidenceRejection> {
        let Some(resolved) = self.resolve_current()? else {
            return Ok(None);
        };
        let (len, layout) = match section {
            RegionSetStorageSection::Young => {
                (resolved.geometry.young_len, resolved.plan.young_starts)
            }
            RegionSetStorageSection::Old => (resolved.geometry.old_len, resolved.plan.old_starts),
            RegionSetStorageSection::Cold => return Ok(None),
        };
        if index >= len {
            return Ok(None);
        }
        let base = section_pointer::<u8>(
            resolved.base,
            resolved.layout,
            layout.expect("inhabited plan has packed starts"),
        );
        self.ledger.record_work(WorkCounter::PointerResolution, 1);
        self.ledger.record_work(WorkCounter::PayloadRead, 1);
        // SAFETY: the checked live index selects an initialized packed byte.
        let byte = unsafe { base.as_ptr().add(index / 4).read() };
        Ok(RegionSetObservedStartShape::from_bits(
            (byte >> ((index % 4) * 2)) & 0b11,
        ))
    }

    fn word_pointer(
        &mut self,
        section: RegionSetStorageSection,
        index: usize,
    ) -> Result<Option<NonNull<ObjectStorageWord>>, RegionSetStorageEvidenceRejection> {
        let Some(resolved) = self.resolve_current()? else {
            return Ok(None);
        };
        let (len, layout) = match section {
            RegionSetStorageSection::Young => {
                (resolved.geometry.young_len, resolved.plan.young_words)
            }
            RegionSetStorageSection::Old => (resolved.geometry.old_len, resolved.plan.old_words),
            RegionSetStorageSection::Cold => return Ok(None),
        };
        if index >= len {
            return Ok(None);
        }
        let base = section_pointer::<ObjectStorageWord>(
            resolved.base,
            resolved.layout,
            layout.expect("inhabited plan has direct words"),
        );
        self.ledger.record_work(WorkCounter::PointerResolution, 1);
        // SAFETY: index is inside the checked direct-word section. The pointer
        // stays private, is compared immediately, and never survives this call.
        Ok(Some(unsafe {
            NonNull::new_unchecked(base.as_ptr().add(index))
        }))
    }

    fn resolve_current(
        &mut self,
    ) -> Result<Option<ResolvedBacking>, RegionSetStorageEvidenceRejection> {
        let Some(base) = self.owner.backing(&mut self.ledger) else {
            return Ok(None);
        };
        resolve_backing(base, Some(&mut self.ledger)).map(Some)
    }

    pub(super) fn grow_stopped(
        &mut self,
        geometry: RegionSetStorageGeometry,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
    ) -> Result<RegionSetStorageGrowthReport, RegionSetStorageEvidenceRejection> {
        self.grow_stopped_with_commit(geometry, fault, CommitMode::Exact)
    }

    fn grow_stopped_with_commit(
        &mut self,
        geometry: RegionSetStorageGeometry,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        commit: CommitMode,
    ) -> Result<RegionSetStorageGrowthReport, RegionSetStorageEvidenceRejection> {
        if fault == Some(RegionSetStorageEvidenceFaultPoint::Plan) {
            return Err(RegionSetStorageEvidenceRejection::InjectedFault {
                fault: RegionSetStorageEvidenceFaultPoint::Plan,
            });
        }
        let current_resolved = self.resolve_current()?;
        let current = current_resolved.map_or_else(RegionSetStorageGeometry::default, |resolved| {
            resolved.geometry
        });
        let current_inhabited = current_resolved.is_some();
        validate_growth_geometry(current, geometry)?;
        let replacement =
            plan_storage_layout(RegionSetStorageCandidate::UnifiedBoxedCore, geometry)?;
        validate_growth_fault(fault, replacement)?;
        self.ledger.record_work(WorkCounter::Growth, 1);

        let mut candidate = PreparedBacking::allocate(replacement, fault, &mut self.ledger)?;
        if let Err(rejection) = candidate.initialize_from_current(self, fault) {
            candidate.retire(&mut self.ledger);
            return Err(rejection);
        }
        if fault == Some(RegionSetStorageEvidenceFaultPoint::BeforeSwap) {
            candidate.retire(&mut self.ledger);
            return Err(RegionSetStorageEvidenceRejection::InjectedFault {
                fault: RegionSetStorageEvidenceFaultPoint::BeforeSwap,
            });
        }
        self.commit_candidate(current, current_inhabited, replacement, candidate, commit)
    }

    fn commit_candidate(
        &mut self,
        previous: RegionSetStorageGeometry,
        previous_inhabited: bool,
        replacement: RegionSetStorageLayoutPlan,
        candidate: PreparedBacking,
        commit: CommitMode,
    ) -> Result<RegionSetStorageGrowthReport, RegionSetStorageEvidenceRejection> {
        let old = self.owner.backing(&mut self.ledger);
        let new = candidate.base;
        if old.is_some() != previous_inhabited {
            candidate.retire(&mut self.ledger);
            return Err(
                RegionSetStorageEvidenceRejection::CoreBackingCommitMismatch {
                    expected_inhabited: previous_inhabited,
                    observed_inhabited: old.is_some(),
                    prepared_observed: false,
                },
            );
        }
        let old_decoded = match old {
            Some(old) => match resolve_backing(old, Some(&mut self.ledger)) {
                Ok(decoded) => Some(decoded),
                Err(rejection) => {
                    candidate.retire(&mut self.ledger);
                    return Err(rejection);
                }
            },
            None => None,
        };
        match commit {
            CommitMode::Exact => {
                let bytes = candidate.layout.size();
                let published = candidate.publish();
                debug_assert_eq!(published, new);
                self.owner.set_backing(Some(published));
                self.ledger.record_work(WorkCounter::CorePointerSwap, 1);
                self.ledger.record_replacement_publication(bytes);

                let observed = self.owner.backing(&mut self.ledger);
                assert_eq!(
                    observed,
                    Some(new),
                    "an exclusive core backing write must be immediately observable"
                );
                let backing_relocated = old.is_some_and(|old| old != new);
                if let Some((old, decoded)) = old.zip(old_decoded) {
                    retire_decoded_backing(old, decoded, Some(&mut self.ledger));
                }
                Ok(RegionSetStorageGrowthReport {
                    previous,
                    replacement: replacement.geometry,
                    backing_relocated,
                    allocator: self.ledger.snapshot(),
                })
            }
            #[cfg(test)]
            CommitMode::Missed => {
                let observed = self.owner.backing(&mut self.ledger);
                candidate.retire(&mut self.ledger);
                Err(
                    RegionSetStorageEvidenceRejection::CoreBackingCommitMismatch {
                        expected_inhabited: true,
                        observed_inhabited: observed.is_some(),
                        prepared_observed: observed == Some(new),
                    },
                )
            }
            #[cfg(test)]
            CommitMode::WrongNull => {
                self.owner.set_backing(None);
                let observed = self.owner.backing(&mut self.ledger);
                self.owner.set_backing(old);
                candidate.retire(&mut self.ledger);
                Err(
                    RegionSetStorageEvidenceRejection::CoreBackingCommitMismatch {
                        expected_inhabited: true,
                        observed_inhabited: observed.is_some(),
                        prepared_observed: observed == Some(new),
                    },
                )
            }
        }
    }

    pub(super) fn retire(mut self) -> RegionSetStorageEvidenceAllocatorSnapshot {
        let owner = core::mem::replace(&mut self.owner, B4Owner { core: None });
        owner.retire(&mut self.ledger);
        self.ledger.snapshot()
    }

    #[cfg(test)]
    fn grow_with_commit_for_test(
        &mut self,
        geometry: RegionSetStorageGeometry,
        commit: CommitMode,
    ) -> Result<RegionSetStorageGrowthReport, RegionSetStorageEvidenceRejection> {
        self.grow_stopped_with_commit(geometry, None, commit)
    }

    #[cfg(test)]
    fn mutate_descriptor_for_test(&mut self, mutate: impl FnOnce(&mut B4Descriptor)) {
        let base = self
            .owner
            .backing_without_accounting()
            .expect("test owner is inhabited");
        // SAFETY: test-only exclusive session access and the descriptor is the
        // first fully initialized object in backing.
        unsafe { mutate(&mut *base.cast::<B4Descriptor>().as_ptr()) };
    }

    #[cfg(test)]
    fn retire_capturing_corruption_for_test(
        mut self,
    ) -> (
        Option<RegionSetStorageEvidenceRejection>,
        RegionSetStorageEvidenceAllocatorSnapshot,
    ) {
        let rejection = self.owner.teardown(Some(&mut self.ledger));
        (rejection, self.ledger.snapshot())
    }
}

impl Drop for B4Session {
    fn drop(&mut self) {
        // `B4Owner` owns teardown. Field drop is intentionally sufficient for
        // observer unwind; the cold ledger has no semantic role.
    }
}

#[derive(Clone, Copy)]
enum CommitMode {
    Exact,
    #[cfg(test)]
    Missed,
    #[cfg(test)]
    WrongNull,
}

#[derive(Clone, Copy)]
struct ResolvedBacking {
    base: NonNull<u8>,
    geometry: RegionSetStorageGeometry,
    plan: RegionSetStorageLayoutPlan,
    layout: Layout,
}

fn resolve_backing(
    base: NonNull<u8>,
    ledger: Option<&mut AllocationLedger>,
) -> Result<ResolvedBacking, RegionSetStorageEvidenceRejection> {
    if let Some(ledger) = ledger {
        ledger.record_work(WorkCounter::DescriptorRead, 1);
    }
    // SAFETY: every published and sealed backing initializes the descriptor as
    // its first aligned object. Copying it does not create a backing borrow.
    let descriptor = unsafe { base.cast::<B4Descriptor>().as_ptr().read() };
    let decoded = descriptor.decode()?;
    Ok(ResolvedBacking {
        base,
        geometry: decoded.geometry,
        plan: decoded.plan,
        layout: decoded.layout,
    })
}

fn retire_decoded_backing(
    base: NonNull<u8>,
    resolved: ResolvedBacking,
    ledger: Option<&mut AllocationLedger>,
) {
    let section = resolved
        .plan
        .cold_slots
        .expect("an inhabited backing has a cold section");
    let cold = section_pointer::<AttachmentSlotState>(base, resolved.layout, section);
    // SAFETY: every capacity slot is initialized before publication and is
    // dropped exactly once before using the reconstructed exact layout.
    unsafe {
        for index in 0..resolved.geometry.cold_capacity {
            ptr::drop_in_place(cold.as_ptr().add(index));
        }
        dealloc(base.as_ptr(), resolved.layout);
    }
    if let Some(ledger) = ledger {
        ledger.record_work(WorkCounter::DeallocationLayoutReconstruction, 1);
        ledger.record_detached_backing_retirement(resolved.layout.size());
        ledger.record_deallocation(resolved.layout);
    }
}

fn section_pointer<T>(
    base: NonNull<u8>,
    layout: Layout,
    section: RegionSetLayoutSection,
) -> NonNull<T> {
    debug_assert!(section.offset <= layout.size());
    debug_assert!(section.bytes <= layout.size() - section.offset);
    // SAFETY: every section is produced by the checked planner. Arithmetic
    // starts at allocator provenance and stays in the same live allocation.
    unsafe { NonNull::new_unchecked(base.as_ptr().add(section.offset).cast::<T>()) }
}

fn pair_rank(
    len: usize,
    capacity: usize,
    maximum: usize,
    bits: u32,
) -> Result<u128, RegionSetStorageEvidenceRejection> {
    if len > capacity || capacity > maximum {
        return Err(RegionSetStorageEvidenceRejection::DescriptorEncoding);
    }
    let capacity = capacity as u128;
    let len = len as u128;
    let rank = capacity
        .checked_mul(capacity + 1)
        .and_then(|value| value.checked_div(2))
        .and_then(|value| value.checked_add(len))
        .ok_or(RegionSetStorageEvidenceRejection::DescriptorEncoding)?;
    if rank >= (1_u128 << bits) {
        return Err(RegionSetStorageEvidenceRejection::DescriptorEncoding);
    }
    Ok(rank)
}

fn pair_from_rank(
    rank: u128,
    maximum: usize,
) -> Result<(usize, usize), RegionSetStorageEvidenceRejection> {
    let mut low = 0_u128;
    let mut high = maximum as u128;
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        let triangular = middle
            .checked_mul(middle + 1)
            .and_then(|value| value.checked_div(2))
            .ok_or(RegionSetStorageEvidenceRejection::DescriptorEncoding)?;
        if triangular <= rank {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    let triangular = low
        .checked_mul(low + 1)
        .and_then(|value| value.checked_div(2))
        .ok_or(RegionSetStorageEvidenceRejection::DescriptorEncoding)?;
    let len = rank
        .checked_sub(triangular)
        .ok_or(RegionSetStorageEvidenceRejection::DescriptorEncoding)?;
    if len > low {
        return Err(RegionSetStorageEvidenceRejection::DescriptorEncoding);
    }
    Ok((
        usize::try_from(len).map_err(|_| RegionSetStorageEvidenceRejection::DescriptorEncoding)?,
        usize::try_from(low).map_err(|_| RegionSetStorageEvidenceRejection::DescriptorEncoding)?,
    ))
}

fn pack_geometry(
    geometry: RegionSetStorageGeometry,
) -> Result<[u64; 4], RegionSetStorageEvidenceRejection> {
    let young = pair_rank(
        geometry.young_len,
        geometry.young_capacity,
        MAX_PROCESS_HEAP_WORDS as usize,
        DIRECT_PAIR_BITS,
    )?;
    let old = pair_rank(
        geometry.old_len,
        geometry.old_capacity,
        MAX_PROCESS_HEAP_WORDS as usize,
        DIRECT_PAIR_BITS,
    )?;
    let cold = pair_rank(
        geometry.cold_len,
        geometry.cold_capacity,
        MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize,
        COLD_PAIR_BITS,
    )?;
    let young_high_mask = (1_u128 << 36) - 1;
    let old_low_mask = (1_u128 << 28) - 1;
    Ok([
        young as u64,
        ((young >> 64) & young_high_mask) as u64 | ((old & old_low_mask) as u64) << 36,
        (old >> 28) as u64,
        ((old >> 92) as u64 & 0xff) | ((cold as u64) << 8),
    ])
}

fn unpack_geometry(
    packed: [u64; 4],
) -> Result<RegionSetStorageGeometry, RegionSetStorageEvidenceRejection> {
    let young = u128::from(packed[0]) | (u128::from(packed[1] & ((1_u64 << 36) - 1)) << 64);
    let old = u128::from(packed[1] >> 36)
        | (u128::from(packed[2]) << 28)
        | (u128::from(packed[3] & 0xff) << 92);
    let cold = u128::from(packed[3] >> 8);
    let (young_len, young_capacity) = pair_from_rank(young, MAX_PROCESS_HEAP_WORDS as usize)?;
    let (old_len, old_capacity) = pair_from_rank(old, MAX_PROCESS_HEAP_WORDS as usize)?;
    let (cold_len, cold_capacity) =
        pair_from_rank(cold, MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize)?;
    Ok(RegionSetStorageGeometry {
        young_len,
        young_capacity,
        old_len,
        old_capacity,
        cold_len,
        cold_capacity,
    })
}

fn descriptor_checksum(packed: [u64; 4], allocation_bytes: u64) -> u32 {
    let mut checksum = 0x00b7_04ce_u32;
    for byte in packed
        .into_iter()
        .flat_map(u64::to_le_bytes)
        .chain(allocation_bytes.to_le_bytes())
    {
        checksum ^= u32::from(byte) << 16;
        for _ in 0..8 {
            checksum <<= 1;
            if checksum & 0x0100_0000 != 0 {
                checksum ^= 0x0186_4cfb;
            }
        }
    }
    checksum & DESCRIPTOR_CHECKSUM_MASK
}

fn validate_input(
    input: RegionSetB4EvidenceInput<'_>,
) -> Result<(), RegionSetStorageEvidenceRejection> {
    for (section, kind, expected, actual) in [
        (
            RegionSetStorageSection::Young,
            RegionSetStorageEvidenceInputKind::Words,
            input.geometry.young_len,
            input.young_words.len(),
        ),
        (
            RegionSetStorageSection::Young,
            RegionSetStorageEvidenceInputKind::Starts,
            input.geometry.young_len,
            input.young_starts.len(),
        ),
        (
            RegionSetStorageSection::Old,
            RegionSetStorageEvidenceInputKind::Words,
            input.geometry.old_len,
            input.old_words.len(),
        ),
        (
            RegionSetStorageSection::Old,
            RegionSetStorageEvidenceInputKind::Starts,
            input.geometry.old_len,
            input.old_starts.len(),
        ),
    ] {
        if expected != actual {
            return Err(RegionSetStorageEvidenceRejection::InputLengthMismatch {
                section,
                input: kind,
                expected,
                actual,
            });
        }
    }
    Ok(())
}

fn validate_growth_geometry(
    current: RegionSetStorageGeometry,
    requested: RegionSetStorageGeometry,
) -> Result<(), RegionSetStorageEvidenceRejection> {
    for (section, current_len, requested_len, current_capacity, requested_capacity) in [
        (
            RegionSetStorageSection::Young,
            current.young_len,
            requested.young_len,
            current.young_capacity,
            requested.young_capacity,
        ),
        (
            RegionSetStorageSection::Old,
            current.old_len,
            requested.old_len,
            current.old_capacity,
            requested.old_capacity,
        ),
        (
            RegionSetStorageSection::Cold,
            current.cold_len,
            requested.cold_len,
            current.cold_capacity,
            requested.cold_capacity,
        ),
    ] {
        if current_len != requested_len {
            return Err(RegionSetStorageEvidenceRejection::LiveLengthChanged {
                section,
                current: current_len,
                requested: requested_len,
            });
        }
        if requested_capacity < current_capacity {
            return Err(RegionSetStorageEvidenceRejection::CapacityShrink {
                section,
                current: current_capacity,
                requested: requested_capacity,
            });
        }
    }
    if current.young_capacity == requested.young_capacity
        && current.old_capacity == requested.old_capacity
        && current.cold_capacity == requested.cold_capacity
    {
        return Err(RegionSetStorageEvidenceRejection::NoCapacityGrowth);
    }
    Ok(())
}

fn validate_build_fault(
    fault: Option<RegionSetStorageEvidenceFaultPoint>,
    plan: RegionSetStorageLayoutPlan,
) -> Result<(), RegionSetStorageEvidenceRejection> {
    let Some(fault) = fault else {
        return Ok(());
    };
    let valid = match fault {
        RegionSetStorageEvidenceFaultPoint::Plan
        | RegionSetStorageEvidenceFaultPoint::OwnerAllocation
        | RegionSetStorageEvidenceFaultPoint::BeforePublication => true,
        RegionSetStorageEvidenceFaultPoint::StorageAllocation
        | RegionSetStorageEvidenceFaultPoint::DescriptorInitialization => {
            plan.storage_allocation.is_some()
        }
        RegionSetStorageEvidenceFaultPoint::YoungWordInitialization { completed } => {
            plan.storage_allocation.is_some() && completed <= plan.geometry.young_capacity
        }
        RegionSetStorageEvidenceFaultPoint::YoungStartInitialization { completed } => plan
            .young_starts
            .is_some_and(|section| completed <= section.bytes),
        RegionSetStorageEvidenceFaultPoint::OldWordInitialization { completed } => {
            plan.storage_allocation.is_some() && completed <= plan.geometry.old_capacity
        }
        RegionSetStorageEvidenceFaultPoint::OldStartInitialization { completed } => plan
            .old_starts
            .is_some_and(|section| completed <= section.bytes),
        RegionSetStorageEvidenceFaultPoint::ColdSlotInitialization { completed } => {
            plan.storage_allocation.is_some() && completed <= plan.geometry.cold_capacity
        }
        RegionSetStorageEvidenceFaultPoint::BeforeSwap => false,
    };
    if valid {
        Ok(())
    } else {
        Err(RegionSetStorageEvidenceRejection::InvalidFaultPoint { fault })
    }
}

fn validate_growth_fault(
    fault: Option<RegionSetStorageEvidenceFaultPoint>,
    plan: RegionSetStorageLayoutPlan,
) -> Result<(), RegionSetStorageEvidenceRejection> {
    let Some(fault) = fault else {
        return Ok(());
    };
    let valid = match fault {
        RegionSetStorageEvidenceFaultPoint::Plan
        | RegionSetStorageEvidenceFaultPoint::StorageAllocation
        | RegionSetStorageEvidenceFaultPoint::DescriptorInitialization
        | RegionSetStorageEvidenceFaultPoint::BeforeSwap => true,
        RegionSetStorageEvidenceFaultPoint::YoungWordInitialization { completed } => {
            completed <= plan.geometry.young_capacity
        }
        RegionSetStorageEvidenceFaultPoint::YoungStartInitialization { completed } => plan
            .young_starts
            .is_some_and(|section| completed <= section.bytes),
        RegionSetStorageEvidenceFaultPoint::OldWordInitialization { completed } => {
            completed <= plan.geometry.old_capacity
        }
        RegionSetStorageEvidenceFaultPoint::OldStartInitialization { completed } => plan
            .old_starts
            .is_some_and(|section| completed <= section.bytes),
        RegionSetStorageEvidenceFaultPoint::ColdSlotInitialization { completed } => {
            completed <= plan.geometry.cold_capacity
        }
        RegionSetStorageEvidenceFaultPoint::OwnerAllocation
        | RegionSetStorageEvidenceFaultPoint::BeforePublication => false,
    };
    if valid {
        Ok(())
    } else {
        Err(RegionSetStorageEvidenceRejection::InvalidFaultPoint { fault })
    }
}

fn failure(
    rejection: RegionSetStorageEvidenceRejection,
    mut ledger: AllocationLedger,
    backing: Option<PreparedBacking>,
    core: Option<PreparedCore>,
) -> RegionSetStorageEvidenceFailure {
    if let Some(backing) = backing {
        backing.retire(&mut ledger);
    }
    if let Some(core) = core {
        core.retire(&mut ledger);
    }
    RegionSetStorageEvidenceFailure {
        rejection,
        allocator: ledger.snapshot(),
    }
}

fn allocate_nonnull(
    layout: Layout,
    allocation: RegionSetStorageEvidenceAllocation,
    fault: Option<RegionSetStorageEvidenceFaultPoint>,
    ledger: &mut AllocationLedger,
) -> Result<NonNull<u8>, RegionSetStorageEvidenceRejection> {
    debug_assert_ne!(layout.size(), 0);
    ledger.record_attempt()?;
    let refusal = match allocation {
        RegionSetStorageEvidenceAllocation::OwnerCore => {
            RegionSetStorageEvidenceFaultPoint::OwnerAllocation
        }
        RegionSetStorageEvidenceAllocation::UnifiedBacking => {
            RegionSetStorageEvidenceFaultPoint::StorageAllocation
        }
    };
    if fault == Some(refusal) {
        ledger.record_refusal()?;
        return Err(RegionSetStorageEvidenceRejection::AllocationFailure {
            allocation,
            layout: layout.into(),
            failure: RegionSetStorageEvidenceAllocationFailure::InjectedShimRefusal,
        });
    }

    let mut successful = *ledger;
    successful.record_allocation(layout)?;
    // SAFETY: `layout` is nonzero and checked. Null becomes a typed failure.
    // All derived pointers preserve this allocator-returned provenance.
    let pointer = unsafe { alloc(layout) };
    let Some(pointer) = NonNull::new(pointer) else {
        ledger.record_refusal()?;
        return Err(RegionSetStorageEvidenceRejection::AllocationFailure {
            allocation,
            layout: layout.into(),
            failure: RegionSetStorageEvidenceAllocationFailure::SystemAllocatorNull,
        });
    };
    *ledger = successful;
    Ok(pointer)
}

fn layout_from_signature(
    signature: RegionSetAllocationLayout,
) -> Result<Layout, RegionSetStorageEvidenceRejection> {
    Layout::from_size_align(signature.bytes, signature.alignment).map_err(|_| {
        RegionSetStorageEvidenceRejection::Layout(
            super::RegionSetStorageKernelRejection::InvalidAllocationLayout,
        )
    })
}

fn packed_byte(
    capacity: usize,
    byte_index: usize,
    mut shape: impl FnMut(usize) -> Option<RegionSetObservedStartShape>,
) -> u8 {
    let mut byte = 0_u8;
    for lane in 0..4 {
        let word_index = byte_index * 4 + lane;
        if word_index >= capacity {
            break;
        }
        let encoded = shape(word_index).unwrap_or(RegionSetObservedStartShape::NotStart) as u8;
        byte |= encoded << (lane * 2);
    }
    byte
}

fn packed_byte_result(
    capacity: usize,
    byte_index: usize,
    mut shape: impl FnMut(
        usize,
    ) -> Result<
        Option<RegionSetObservedStartShape>,
        RegionSetStorageEvidenceRejection,
    >,
) -> Result<u8, RegionSetStorageEvidenceRejection> {
    let mut byte = 0_u8;
    for lane in 0..4 {
        let word_index = byte_index * 4 + lane;
        if word_index >= capacity {
            break;
        }
        let encoded = shape(word_index)?.unwrap_or(RegionSetObservedStartShape::NotStart) as u8;
        byte |= encoded << (lane * 2);
    }
    Ok(byte)
}

fn inject_exact(
    selected: Option<RegionSetStorageEvidenceFaultPoint>,
    reached: RegionSetStorageEvidenceFaultPoint,
) -> Result<(), RegionSetStorageEvidenceRejection> {
    if selected == Some(reached) {
        Err(RegionSetStorageEvidenceRejection::InjectedFault { fault: reached })
    } else {
        Ok(())
    }
}

fn inject_progress(
    selected: Option<RegionSetStorageEvidenceFaultPoint>,
    reached: RegionSetStorageEvidenceFaultPoint,
) -> Result<(), RegionSetStorageEvidenceRejection> {
    inject_exact(selected, reached)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;
    use crate::{VmIdentityDomain, VmIdentityRuntimeOwner, execution_word_proof};

    fn geometry() -> RegionSetStorageGeometry {
        RegionSetStorageGeometry {
            young_len: 2,
            young_capacity: 3,
            old_len: 1,
            old_capacity: 2,
            cold_len: 1,
            cold_capacity: 2,
        }
    }

    fn build_session(geometry: RegionSetStorageGeometry) -> B4Session {
        let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        let proof = execution_word_proof();
        let young_words: Vec<_> = (0..geometry.young_len)
            .map(|index| proof.object_word(index as u64 + 11))
            .collect();
        let old_words: Vec<_> = (0..geometry.old_len)
            .map(|index| proof.object_word(index as u64 + 101))
            .collect();
        let young_starts = vec![RegionSetObservedStartShape::Boxed; geometry.young_len];
        let old_starts = vec![RegionSetObservedStartShape::Cons; geometry.old_len];
        B4Session::build(
            &lease,
            RegionSetB4EvidenceInput {
                geometry,
                young_words: &young_words,
                young_starts: &young_starts,
                old_words: &old_words,
                old_starts: &old_starts,
            },
            None,
        )
        .unwrap()
    }

    #[test]
    fn b4_descriptor_pair_ranks_are_canonical_and_cover_exact_limits() {
        let mut observed = HashSet::new();
        for capacity in 0..=64 {
            for len in 0..=capacity {
                let rank = pair_rank(len, capacity, 64, 13).unwrap();
                assert!(observed.insert(rank));
                assert_eq!(pair_from_rank(rank, 64), Ok((len, capacity)));
            }
        }
        assert_eq!(observed.len(), (1..=65).sum::<usize>());

        let limits = RegionSetStorageGeometry {
            young_len: MAX_PROCESS_HEAP_WORDS as usize,
            young_capacity: MAX_PROCESS_HEAP_WORDS as usize,
            old_len: MAX_PROCESS_HEAP_WORDS as usize,
            old_capacity: MAX_PROCESS_HEAP_WORDS as usize,
            cold_len: MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize,
            cold_capacity: MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize,
        };
        let packed = pack_geometry(limits).unwrap();
        assert_eq!(unpack_geometry(packed), Ok(limits));
        assert_eq!(pack_geometry(unpack_geometry(packed).unwrap()), Ok(packed));

        for rejected in [
            RegionSetStorageGeometry {
                young_capacity: MAX_PROCESS_HEAP_WORDS as usize + 1,
                ..RegionSetStorageGeometry::default()
            },
            RegionSetStorageGeometry {
                old_capacity: MAX_PROCESS_HEAP_WORDS as usize + 1,
                ..RegionSetStorageGeometry::default()
            },
            RegionSetStorageGeometry {
                cold_capacity: MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize + 1,
                ..RegionSetStorageGeometry::default()
            },
            RegionSetStorageGeometry {
                young_len: usize::MAX,
                young_capacity: usize::MAX,
                ..RegionSetStorageGeometry::default()
            },
        ] {
            assert_eq!(
                pack_geometry(rejected),
                Err(RegionSetStorageEvidenceRejection::DescriptorEncoding)
            );
        }
        assert_eq!(
            pair_rank(1, 0, usize::MAX, 100),
            Err(RegionSetStorageEvidenceRejection::DescriptorEncoding)
        );

        let cold_max = pair_rank(
            MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize,
            MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize,
            MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize,
            COLD_PAIR_BITS,
        )
        .unwrap();
        let mut alternate = packed;
        alternate[3] = (alternate[3] & 0xff) | (((cold_max + 1) as u64) << 8);
        assert_eq!(
            unpack_geometry(alternate),
            Err(RegionSetStorageEvidenceRejection::DescriptorEncoding)
        );
    }

    #[test]
    fn b4_descriptor_round_trips_exact_requested_layout() {
        let expected =
            plan_storage_layout(RegionSetStorageCandidate::UnifiedBoxedCore, geometry()).unwrap();
        let descriptor = B4Descriptor::new(expected).unwrap();
        let decoded = descriptor.decode().unwrap();
        assert_eq!(decoded.geometry, expected.geometry);
        assert_eq!(decoded.plan, expected);
        assert_eq!(
            RegionSetAllocationLayout::from(decoded.layout),
            expected.storage_allocation.unwrap()
        );

        let canonical = B4Descriptor::new(decoded.plan).unwrap();
        assert_eq!(descriptor, canonical);
        let bytes = unsafe {
            core::slice::from_raw_parts(
                ptr::addr_of!(descriptor).cast::<u8>(),
                size_of::<B4Descriptor>(),
            )
        };
        assert_eq!(bytes.len(), 48);
    }

    #[test]
    fn b4_descriptor_detects_exact_tag_checksum_geometry_and_layout_corruption() {
        let plan =
            plan_storage_layout(RegionSetStorageCandidate::UnifiedBoxedCore, geometry()).unwrap();
        let descriptor = B4Descriptor::new(plan).unwrap();

        let mut signature = descriptor;
        signature.format ^= 1_u64 << 63;
        assert_eq!(
            signature.decode().map(|_| ()),
            Err(RegionSetStorageEvidenceRejection::DescriptorSignatureMismatch)
        );

        let mut candidate = descriptor;
        candidate.format = (candidate.format & !0xff) | 5;
        assert_eq!(
            candidate.decode().map(|_| ()),
            Err(RegionSetStorageEvidenceRejection::DescriptorCandidateMismatch { found: 5 })
        );

        for checksum_bit in 0..24 {
            let mut corrupt = descriptor;
            corrupt.format ^= 1_u64 << (8 + checksum_bit);
            assert_eq!(
                corrupt.decode().map(|_| ()),
                Err(RegionSetStorageEvidenceRejection::DescriptorChecksumMismatch)
            );
        }
        for bit in 0..256 {
            let mut corrupt = descriptor;
            corrupt.packed_geometry[bit / 64] ^= 1_u64 << (bit % 64);
            assert_eq!(
                corrupt.decode().map(|_| ()),
                Err(RegionSetStorageEvidenceRejection::DescriptorChecksumMismatch),
                "packed geometry bit {bit}"
            );
        }
        for bit in 0..64 {
            let mut corrupt = descriptor;
            corrupt.allocation_bytes ^= 1_u64 << bit;
            assert_eq!(
                corrupt.decode().map(|_| ()),
                Err(RegionSetStorageEvidenceRejection::DescriptorChecksumMismatch),
                "allocation byte bit {bit}"
            );
        }

        let mut geometry_corruption = descriptor;
        geometry_corruption.packed_geometry = pack_geometry(RegionSetStorageGeometry {
            young_capacity: geometry().young_capacity + 1,
            ..geometry()
        })
        .unwrap();
        geometry_corruption = geometry_corruption.with_checksum();
        assert!(matches!(
            geometry_corruption.decode(),
            Err(RegionSetStorageEvidenceRejection::DeallocationLayoutMismatch { .. })
        ));

        let mut layout_corruption = descriptor;
        layout_corruption.allocation_bytes += 8;
        layout_corruption = layout_corruption.with_checksum();
        assert!(matches!(
            layout_corruption.decode(),
            Err(RegionSetStorageEvidenceRejection::DeallocationLayoutMismatch { .. })
        ));

        let mut noncanonical = descriptor;
        noncanonical.packed_geometry[3] =
            (noncanonical.packed_geometry[3] & 0xff) | (u64::MAX << 8);
        noncanonical = noncanonical.with_checksum();
        assert_eq!(
            noncanonical.decode().map(|_| ()),
            Err(RegionSetStorageEvidenceRejection::DescriptorEncoding)
        );
    }

    #[test]
    fn b4_miri_swap_failures_restore_old_core_and_retire_candidate() {
        let initial = geometry();
        let grown = RegionSetStorageGeometry {
            young_capacity: 6,
            old_capacity: 5,
            cold_capacity: 4,
            ..initial
        };
        let mut session = build_session(initial);
        for mode in [CommitMode::Missed, CommitMode::WrongNull] {
            let rejection = session.grow_with_commit_for_test(grown, mode).unwrap_err();
            assert!(matches!(
                rejection,
                RegionSetStorageEvidenceRejection::CoreBackingCommitMismatch {
                    expected_inhabited: true,
                    prepared_observed: false,
                    ..
                }
            ));
            assert_eq!(session.geometry(), Ok(initial));
            assert_eq!(session.allocator_snapshot().core_pointer_swaps, 0);
            assert_eq!(session.allocator_snapshot().live_allocations, 2);
        }
        let report = session.grow_stopped(grown, None).unwrap();
        assert!(report.backing_relocated);
        assert_eq!(report.allocator.core_pointer_swaps, 1);
        assert_eq!(session.geometry(), Ok(grown));
        assert!(session.retire().is_fully_retired());
    }

    #[test]
    fn b4_miri_empty_first_growth_commits_one_backing_pointer() {
        let mut session = build_session(RegionSetStorageGeometry::default());
        assert_eq!(session.allocator_snapshot().live_allocations, 1);
        assert_eq!(
            session.allocator_snapshot().candidate_current_backing_bytes,
            0
        );
        let grown = RegionSetStorageGeometry {
            young_capacity: 2,
            old_capacity: 1,
            cold_capacity: 2,
            ..RegionSetStorageGeometry::default()
        };
        let report = session.grow_stopped(grown, None).unwrap();
        assert!(!report.backing_relocated);
        assert_eq!(report.previous, RegionSetStorageGeometry::default());
        assert_eq!(report.replacement, grown);
        assert_eq!(report.allocator.core_pointer_swaps, 1);
        assert_eq!(report.allocator.live_allocations, 2);
        assert!(session.retire().is_fully_retired());
    }

    #[test]
    fn b4_miri_corrupt_descriptor_clears_core_and_quarantines_backing() {
        let mut session = build_session(geometry());
        session.mutate_descriptor_for_test(|descriptor| {
            descriptor.format ^= 1_u64 << 8;
        });
        let (rejection, ledger) = session.retire_capturing_corruption_for_test();
        assert_eq!(
            rejection,
            Some(RegionSetStorageEvidenceRejection::DescriptorChecksumMismatch)
        );
        assert_eq!(ledger.deallocation_calls, 1);
        assert_eq!(ledger.live_allocations, 1);
        assert_eq!(ledger.candidate_current_backing_bytes, 0);
        assert_eq!(ledger.quarantined_allocations, 1);
        assert_eq!(
            ledger.quarantined_requested_bytes,
            ledger.live_requested_bytes
        );
        assert!(!ledger.is_fully_retired());
    }

    #[test]
    fn b4_miri_observer_unwind_runs_private_owner_guard() {
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _session = build_session(geometry());
            panic!("observer failure");
        }));
        assert!(result.is_err());
    }
}
