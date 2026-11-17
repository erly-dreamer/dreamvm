//! Safe stopped-collection, growth and reachability planning.

#![forbid(unsafe_code)]

use super::physical::DirectBuffer;
use super::*;
use crate::execution_word::fragment_lifecycle::{
    B5ExternalIdentityHandoff, JoinedFragmentBinaryProjection,
};
use crate::execution_word::structural_fragment::FragmentNumericProjection;
use crate::vm_identity::{LocalIdentityMaterialization, ValidatedLocalIdentityPayload};

/// Marks for the actual Young cold index and original retained carrier loci.
/// Old objects never acquire forwarding or retirement entries in this state.
#[derive(Clone, Default)]
pub(super) struct YoungColdMarks {
    marks: smallvec::SmallVec<[(usize, u8); 4]>,
    retained: HashMap<usize, u8>,
}

impl YoungColdMarks {
    fn mark(&self, index: usize) -> Option<&u8> {
        self.marks
            .binary_search_by_key(&index, |&(slot, _)| slot)
            .ok()
            .map(|ordinal| &self.marks[ordinal].1)
    }

    fn mark_mut(&mut self, index: usize) -> Option<&mut u8> {
        self.marks
            .binary_search_by_key(&index, |&(slot, _)| slot)
            .ok()
            .map(|ordinal| &mut self.marks[ordinal].1)
    }
}

/// Sorted by original slot, independently of the retained Old directory size.
/// Ordinary tiny cold cohorts stay inline; larger cohorts retain logarithmic
/// lookup without allocating a hash table or initializing Old-sized state.
#[derive(Default)]
pub(super) struct YoungColdDestinations {
    entries: smallvec::SmallVec<[(usize, YoungColdDestination); 4]>,
}

impl YoungColdDestinations {
    fn get(&self, index: &usize) -> Option<&YoungColdDestination> {
        self.entries
            .binary_search_by_key(index, |&(slot, _)| slot)
            .ok()
            .map(|ordinal| &self.entries[ordinal].1)
    }
}

#[derive(Clone, Copy)]
pub(super) struct YoungColdDestination {
    destination: usize,
    generation: DescriptorSlotGeneration,
    retained: u8,
}

impl B5Reachability {
    pub(super) fn is_young_only(&self) -> bool {
        self.minor_cold.is_some()
    }

    pub(super) fn cold_mark(&self, index: usize) -> u8 {
        self.minor_cold.as_ref().map_or_else(
            || self.descriptors.get(index).copied().unwrap_or(0),
            |young| young.mark(index).copied().unwrap_or(0),
        )
    }

    pub(super) fn cold_mark_mut(&mut self, index: usize) -> Result<&mut u8, B5RelocationRejection> {
        match self.minor_cold.as_mut() {
            Some(young) => young.mark_mut(index),
            None => self.descriptors.get_mut(index),
        }
        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)
    }

    pub(super) fn mark_magic_policy(
        &mut self,
        magic: &ResidentMagicRefDescriptor,
        age: HeapObjectAge,
    ) -> Result<(), B5RelocationRejection> {
        let generation = age.binary_generation();
        let index = usize::from(generation == BinaryLeaseGeneration::Old);
        let overflow = || B5RelocationRejection::BinaryVHeapAccountingOverflow { generation };
        self.binary_policy_credit[index] = self.binary_policy_credit[index]
            .checked_add(magic.policy_credited_words())
            .ok_or_else(overflow)?;
        self.binary_policy_charge[index] = self.binary_policy_charge[index]
            .checked_add(magic.policy_charge_words())
            .ok_or_else(overflow)?;
        if age == HeapObjectAge::Survivor {
            self.young_binary_policy_survivors = self
                .young_binary_policy_survivors
                .checked_add(magic.policy_charge_words())
                .ok_or_else(overflow)?;
        }
        Ok(())
    }

    pub(super) fn mark_binary_lease(
        &mut self,
        lease: ValidatedBinaryLease,
    ) -> Result<(), B5RelocationRejection> {
        if self.is_young_only() && lease.age == HeapObjectAge::Old {
            return Ok(());
        }
        if core::mem::replace(self.cold_mark_mut(lease.slot_index)?, 1) != 0
            || lease.slot_index < self.binary_charge_descriptor_start
            || lease.borrowed_immutable
        {
            return Ok(());
        }
        let generation = usize::from(lease.generation == BinaryLeaseGeneration::Old);
        let credited = self.binary_policy_credit[generation]
            .checked_add(lease.policy_credited_words)
            .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                generation: lease.generation,
            })?;
        let charge = self.binary_policy_charge[generation]
            .checked_add(lease.policy_charge_words)
            .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                generation: lease.generation,
            })?;
        let survivor_charge = if lease.age == HeapObjectAge::Survivor {
            self.young_binary_policy_survivors
                .checked_add(lease.policy_charge_words)
                .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                    generation: BinaryLeaseGeneration::Young,
                })?
        } else {
            self.young_binary_policy_survivors
        };
        fold_binary_lease_charge(
            lease.generation,
            lease.retained_words,
            1,
            &mut self.binary_vheap,
        )?;
        if lease.age == HeapObjectAge::Survivor {
            fold_binary_lease_charge(
                BinaryLeaseGeneration::Young,
                lease.retained_words,
                1,
                &mut self.young_binary_survivors,
            )?;
        }
        self.binary_policy_credit[generation] = credited;
        self.binary_policy_charge[generation] = charge;
        self.young_binary_policy_survivors = survivor_charge;
        Ok(())
    }
}

/// Reusable collection workspace owned by one scheduler worker.
///
/// Cached buffers retain no roots, publication marker or cold payload. Their
/// allocation origin remains the original workspace producer. Direct buffers
/// that grow into an actual process heap remain on the process owner's route.
#[doc(hidden)]
#[derive(Default)]
pub struct RegionSetGcScratch {
    retained_bytes: usize,
    young: CachedGcBuffer<DirectBuffer>,
    roots_out: CachedGcBuffer<Vec<ExecutionWord>>,
    young_marks: CachedGcBuffer<BuildVec<u8>>,
    pending: CachedGcBuffer<B5TraceQueue>,
    survivors: CachedGcBuffer<DirectPlanBuffers>,
    allocations: CachedGcBuffer<DirectPlanBuffers>,
    promoted_words: CachedGcBuffer<Vec<ObjectStorageWord>>,
    promoted_starts: CachedGcBuffer<Vec<DirectStartMetadata>>,
    cold_word_patches: CachedGcBuffer<Vec<PreparedB5MinorColdWordPatch>>,
    slot_updates: CachedGcBuffer<Vec<PreparedB5MinorSlotUpdate>>,
    dead_slots: CachedGcBuffer<Vec<(usize, DescriptorSlotGeneration)>>,
    cold_marks: CachedGcBuffer<smallvec::SmallVec<[(usize, u8); 4]>>,
    cold_destinations: CachedGcBuffer<smallvec::SmallVec<[(usize, YoungColdDestination); 4]>>,
    ordinary_marks: CachedGcBuffer<Vec<u8>>,
    retained_plan: CachedGcBuffer<DirectPlanBuffers>,
}

/// Only private inert buffers implement this contract. Elements with owners or
/// borrowed root slots cannot enter the generic vector implementations.
trait GcBuffer {
    fn clear(&mut self);
    fn backing_bytes(&self) -> usize;
}

impl<T: Copy> GcBuffer for Vec<T> {
    fn clear(&mut self) {
        self.clear();
    }
    fn backing_bytes(&self) -> usize {
        self.capacity().saturating_mul(core::mem::size_of::<T>())
    }
}

impl<T: Copy> GcBuffer for BuildVec<T> {
    fn clear(&mut self) {
        self.clear();
    }
    fn backing_bytes(&self) -> usize {
        self.capacity().saturating_mul(core::mem::size_of::<T>())
    }
}

impl<A: smallvec::Array> GcBuffer for smallvec::SmallVec<A>
where
    A::Item: Copy,
{
    fn clear(&mut self) {
        self.clear();
    }
    fn backing_bytes(&self) -> usize {
        if self.spilled() {
            self.capacity()
                .saturating_mul(core::mem::size_of::<A::Item>())
        } else {
            0
        }
    }
}

impl GcBuffer for B5TraceQueue {
    fn clear(&mut self) {
        self.words.clear();
        self.maps.clear();
    }
    fn backing_bytes(&self) -> usize {
        self.words
            .backing_bytes()
            .saturating_add(self.maps.backing_bytes())
    }
}

impl GcBuffer for DirectBuffer {
    fn clear(&mut self) {
        self.words.clear();
        self.starts.clear();
    }
    fn backing_bytes(&self) -> usize {
        self.words
            .backing_bytes()
            .saturating_add(self.starts.backing_bytes())
    }
}

#[derive(Default)]
struct DirectPlanBuffers {
    destinations: Vec<usize>,
    starts: Vec<DirectStartMetadata>,
    spans: Vec<(usize, usize)>,
}

impl GcBuffer for DirectPlanBuffers {
    fn clear(&mut self) {
        self.destinations.clear();
        self.starts.clear();
        self.spans.clear();
    }
    fn backing_bytes(&self) -> usize {
        self.destinations
            .backing_bytes()
            .saturating_add(self.starts.backing_bytes())
            .saturating_add(self.spans.backing_bytes())
    }
}

struct CachedGcBuffer<T>(Option<T>);

impl<T> Default for CachedGcBuffer<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: GcBuffer> CachedGcBuffer<T> {
    fn take(&mut self, retained: &mut usize, new: impl FnOnce() -> T) -> T {
        match self.0.take() {
            Some(buffer) => {
                *retained -= buffer.backing_bytes();
                buffer
            }
            None => new(),
        }
    }

    fn recycle(&mut self, retained: &mut usize, mut buffer: T) {
        buffer.clear();
        if let Some(previous) = self.0.take() {
            *retained -= previous.backing_bytes();
        }
        let bytes = buffer.backing_bytes();
        if bytes <= RegionSetGcScratch::RETAINED_BYTES_LIMIT.saturating_sub(*retained) {
            *retained += bytes;
            self.0 = Some(buffer);
        }
    }
}

fn gc_workspace_allocator() -> OriginAllocator {
    dreamvm_alloc::with_current_category(
        dreamvm_alloc::AllocationCategory::Other,
        capture_allocator,
    )
}

fn reserve_gc_buffer<T>(
    buffer: &mut Vec<T>,
    additional: usize,
) -> Result<(), B5RelocationRejection> {
    if additional <= buffer.capacity() - buffer.len() {
        return Ok(());
    }
    dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Other, || {
        buffer.try_reserve_exact(additional)
    })
    .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)
}

fn grow_gc_buffer<T>(buffer: &mut Vec<T>) -> Result<(), B5RelocationRejection> {
    if buffer.len() < buffer.capacity() {
        return Ok(());
    }
    dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Other, || {
        buffer.try_reserve(1)
    })
    .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)
}

impl RegionSetGcScratch {
    const RETAINED_BYTES_LIMIT: usize = 256 * 1024;

    /// Release all cached backing. This does not collect or mutate a heap.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    #[cfg(test)]
    pub(super) fn cached_young_identity_for_test(&self) -> Option<(usize, usize)> {
        self.young.0.as_ref().map(|young| {
            assert!(young.words.is_empty() && young.starts.is_empty());
            (young.words.as_ptr().addr(), young.starts.as_ptr().addr())
        })
    }

    #[cfg(test)]
    pub(super) fn cached_work_identity_for_test(&self) -> [usize; 8] {
        let marks = self.young_marks.0.as_ref().unwrap();
        let pending = self.pending.0.as_ref().unwrap();
        let survivors = self.survivors.0.as_ref().unwrap();
        let allocations = self.allocations.0.as_ref().unwrap();
        let promoted_words = self.promoted_words.0.as_ref().unwrap();
        let promoted_starts = self.promoted_starts.0.as_ref().unwrap();
        assert!(marks.is_empty() && pending.is_empty() && pending.maps.is_empty());
        assert!(survivors.destinations.is_empty() && survivors.starts.is_empty());
        assert!(allocations.destinations.is_empty() && allocations.starts.is_empty());
        assert!(promoted_words.is_empty() && promoted_starts.is_empty());
        self.assert_cached_budget_for_test();
        [
            marks.as_ptr().addr(),
            pending.as_ptr().addr(),
            survivors.destinations.as_ptr().addr(),
            survivors.starts.as_ptr().addr(),
            allocations.destinations.as_ptr().addr(),
            allocations.starts.as_ptr().addr(),
            promoted_words.as_ptr().addr(),
            promoted_starts.as_ptr().addr(),
        ]
    }

    #[cfg(test)]
    pub(super) fn assert_cached_budget_for_test(&self) {
        let bytes = self
            .cold_marks
            .0
            .as_ref()
            .map_or(0, GcBuffer::backing_bytes)
            + self
                .cold_destinations
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes)
            + self
                .ordinary_marks
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes)
            + self
                .retained_plan
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes)
            + self.roots_out.0.as_ref().map_or(0, GcBuffer::backing_bytes)
            + self.young.0.as_ref().map_or(0, GcBuffer::backing_bytes)
            + self
                .young_marks
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes)
            + self.pending.0.as_ref().map_or(0, GcBuffer::backing_bytes)
            + self.survivors.0.as_ref().map_or(0, GcBuffer::backing_bytes)
            + self
                .allocations
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes)
            + self
                .promoted_words
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes)
            + self
                .promoted_starts
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes)
            + self
                .cold_word_patches
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes)
            + self
                .slot_updates
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes)
            + self
                .dead_slots
                .0
                .as_ref()
                .map_or(0, GcBuffer::backing_bytes);
        assert!(self.roots_out.0.as_ref().is_none_or(Vec::is_empty));
        assert!(
            self.cold_marks
                .0
                .as_ref()
                .is_none_or(|marks| marks.is_empty())
        );
        assert!(
            self.cold_destinations
                .0
                .as_ref()
                .is_none_or(|destinations| destinations.is_empty())
        );
        assert!(self.ordinary_marks.0.as_ref().is_none_or(Vec::is_empty));
        assert!(
            self.retained_plan
                .0
                .as_ref()
                .is_none_or(|plan| { plan.destinations.is_empty() && plan.starts.is_empty() })
        );
        assert_eq!(self.retained_bytes, bytes);
        assert!(bytes <= Self::RETAINED_BYTES_LIMIT);
        assert!(self.cold_word_patches.0.as_ref().is_none_or(Vec::is_empty));
        assert!(self.slot_updates.0.as_ref().is_none_or(Vec::is_empty));
        assert!(self.dead_slots.0.as_ref().is_none_or(Vec::is_empty));
    }

    fn prepare_young(&mut self, words: usize) -> Result<DirectBuffer, B5BuildRejection> {
        let mut young = self.young.take(&mut self.retained_bytes, || {
            DirectBuffer::prepare(0, &gc_workspace_allocator())
                .expect("empty staging has no fallible backing")
        });
        debug_assert!(young.words.is_empty() && young.starts.is_empty());
        let starts = packed_start_bytes(words)?;
        young
            .words
            .try_reserve_exact(words)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        young
            .starts
            .try_reserve_exact(starts)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        young
            .words
            .resize_with(words, ObjectStorageWord::uninitialized);
        young.starts.resize(starts, 0);
        Ok(young)
    }

    fn recycle_young(&mut self, young: DirectBuffer) {
        self.young.recycle(&mut self.retained_bytes, young);
    }

    fn recycle_minor_plan(&mut self, collection: B5CollectionPlan) {
        let buffers = |plan: DirectCollectionPlan| DirectPlanBuffers {
            destinations: plan.destination_by_source_start,
            starts: plan.destination_starts,
            spans: plan.live_spans,
        };
        self.survivors.recycle(
            &mut self.retained_bytes,
            buffers(collection.young_survivors),
        );
        self.allocations.recycle(
            &mut self.retained_bytes,
            buffers(collection.young_allocations),
        );
        if let Some(retained) = collection.retained_fragments {
            self.retained_plan
                .recycle(&mut self.retained_bytes, buffers(retained));
        }
        if let Some(cold) = collection.cold.minor {
            self.cold_destinations
                .recycle(&mut self.retained_bytes, cold.entries);
        }
    }

    fn recycle_minor(&mut self, minor: PreparedB5Minor) {
        self.promoted_words
            .recycle(&mut self.retained_bytes, minor.promoted_words);
        self.promoted_starts
            .recycle(&mut self.retained_bytes, minor.promoted_starts);
        self.cold_word_patches
            .recycle(&mut self.retained_bytes, minor.cold_word_patches);
        self.slot_updates
            .recycle(&mut self.retained_bytes, minor.slot_updates);
        self.dead_slots
            .recycle(&mut self.retained_bytes, minor.dead_slots);
    }
}

pub(super) struct RetainedYoungCollectionDraft {
    young: DirectBuffer,
    marker: PublicationTargetMarker,
    layout_generation: u64,
    heap_word_stock: RegionSetHeapWordObservation,
    physical_binary_stock: B5BinaryVHeapScan,
    old_direct_object_count: usize,
}

enum MinorCollectionDraft {
    Growing(B5Draft),
    Retained(RetainedYoungCollectionDraft),
}

impl MinorCollectionDraft {
    fn destination_core<'a>(&'a self, source: &'a LiveB5Source<'_>) -> &'a RegionSetCore {
        match self {
            Self::Growing(draft) => draft.core(),
            Self::Retained(_) => source.core,
        }
    }

    fn young_mut(&mut self) -> &mut DirectBuffer {
        match self {
            Self::Growing(draft) => &mut draft.core_mut().young,
            Self::Retained(draft) => &mut draft.young,
        }
    }

    fn initialize_direct(
        &mut self,
        source: &LiveB5Source<'_>,
        direct: &DirectCollectionPlan,
        collection: &B5CollectionPlan,
        faults: &RelocationFaultSelector,
        work: &mut B5RelocationWork,
    ) -> Result<(), B5RelocationRejection> {
        match self {
            Self::Growing(draft) => {
                initialize_collected_direct_space(draft, source, direct, collection, faults, work)
            }
            Self::Retained(draft) => RegionSetOwner::rewrite_collected_direct_words(
                source,
                direct,
                collection,
                source.core,
                faults,
                work,
                |index, words| {
                    let end = index
                        .checked_add(words.len())
                        .ok_or(B5ProjectionRejection::IndexOutOfBounds)?;
                    draft
                        .young
                        .words
                        .get_mut(index..end)
                        .ok_or(B5ProjectionRejection::IndexOutOfBounds)?
                        .copy_from_slice(words);
                    Ok(())
                },
            ),
        }
    }
}

impl B5CollectionPlan {
    fn prepare_minor(
        source: &LiveB5Source<'_>,
        marks: &B5Reachability,
        retained_direct: &[u8],
        scratch: &mut RegionSetGcScratch,
    ) -> Result<Self, B5RelocationRejection> {
        if source.descriptor.old_capacity != 0
            && source
                .descriptor
                .old_len
                .checked_add(source.descriptor.young_len)
                .is_none_or(|required| required > source.descriptor.old_capacity)
        {
            return Err(B5BuildRejection::InvalidAllocationLayout.into());
        }
        let young = marks
            .minor_cold
            .as_ref()
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        let old = DirectCollectionPlan {
            source_space: DirectSpace::Old,
            source_start: 0,
            source_end: 0,
            destination_by_source_start: Vec::new(),
            destination_starts: Vec::new(),
            live_spans: Vec::new(),
            destination_space: DirectSpace::Old,
            destination_offset: 0,
            live_words: source.descriptor.old_len,
            fragment_words: 0,
            live_objects: source.core.old_direct_object_count,
        };
        let boundary = source.descriptor.young_survivor_words;
        let young_survivors = DirectCollectionPlan::prepare(
            source,
            DirectSpace::Young,
            0..boundary,
            &marks.young_object_starts,
            DirectSpace::Old,
            source.descriptor.old_len,
            B5CollectionMode::Minor,
            false,
            scratch
                .survivors
                .take(&mut scratch.retained_bytes, DirectPlanBuffers::default),
        )?;
        let mut ordinary = scratch
            .ordinary_marks
            .take(&mut scratch.retained_bytes, Vec::new);
        let ordinary_marks = if retained_direct.is_empty() {
            marks.young_object_starts.as_slice()
        } else {
            reserve_gc_buffer(&mut ordinary, marks.young_object_starts.len())?;
            ordinary.extend_from_slice(&marks.young_object_starts);
            for (index, mark) in retained_direct.iter().copied().enumerate() {
                if mark != 0 {
                    ordinary[index] = 0;
                }
            }
            &ordinary
        };
        let young_allocations = DirectCollectionPlan::prepare(
            source,
            DirectSpace::Young,
            boundary..source.descriptor.young_len,
            ordinary_marks,
            DirectSpace::Young,
            0,
            B5CollectionMode::Minor,
            false,
            scratch
                .allocations
                .take(&mut scratch.retained_bytes, DirectPlanBuffers::default),
        )?;
        scratch
            .ordinary_marks
            .recycle(&mut scratch.retained_bytes, ordinary);
        let retained_fragments = if retained_direct.is_empty() {
            None
        } else {
            Some(DirectCollectionPlan::prepare(
                source,
                DirectSpace::Young,
                boundary..source.descriptor.young_len,
                retained_direct,
                DirectSpace::Young,
                young_allocations.live_words,
                B5CollectionMode::Minor,
                true,
                scratch
                    .retained_plan
                    .take(&mut scratch.retained_bytes, DirectPlanBuffers::default),
            )?)
        };
        let mut cold = YoungColdDestinations {
            entries: scratch
                .cold_destinations
                .take(&mut scratch.retained_bytes, smallvec::SmallVec::new),
        };
        let cold_bound = source
            .core
            .young_cold_slots
            .len()
            .saturating_add(young.retained.len());
        if cold_bound > cold.entries.capacity() {
            dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Other, || {
                cold.entries.try_reserve(cold_bound)
            })
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        }
        for &raw_index in &source.core.young_cold_slots {
            let index = raw_index as usize;
            let slot = source.slot(index)?;
            let live = marks.cold_mark(index) != 0;
            let generation = if live {
                slot.generation
            } else {
                slot.generation.successor().map_err(|_| {
                    B5RelocationRejection::DescriptorSlotGenerationExhausted {
                        source_slot: index,
                        destination_slot: index,
                    }
                })?
            };
            cold.entries.push((
                index,
                YoungColdDestination {
                    destination: if live { index } else { COLLECTION_UNMAPPED },
                    generation,
                    retained: young.retained.get(&index).copied().unwrap_or(0),
                },
            ));
        }
        cold.entries.sort_unstable_by_key(|&(index, _)| index);
        let young_entry_count = cold.entries.len();
        for (&index, &retained) in &young.retained {
            if cold.entries[..young_entry_count]
                .binary_search_by_key(&index, |&(slot, _)| slot)
                .is_err()
            {
                let slot = source.slot(index)?;
                if retained != RETAINED_LITERAL_AREA_BINDING
                    || slot.age != HeapObjectAge::Old
                    || !matches!(source.core.cold[index].record, ColdRecord::LiteralArea(_))
                {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                cold.entries.push((
                    index,
                    YoungColdDestination {
                        destination: index,
                        generation: slot.generation,
                        retained,
                    },
                ));
            }
        }
        cold.entries.sort_unstable_by_key(|&(index, _)| index);
        Ok(Self {
            young_survivors,
            young_allocations,
            retained_fragments,
            old,
            cold: ColdCollectionPlan {
                minor: Some(cold),
                destination_by_source_slot: Vec::new(),
                destination_generations: Vec::new(),
                record_kinds: Vec::new(),
            },
            mode: B5CollectionMode::Minor,
            literal_release: None,
            literal_area_forwarding: LiteralAreaForwarding::default(),
            preserve_old: true,
            retain_young: false,
            retained_fragment_cold: Vec::new(),
        })
    }

    pub(super) fn cold_destination(
        &self,
        source: &LiveB5Source<'_>,
        index: usize,
    ) -> Result<usize, B5RelocationRejection> {
        if let Some(young) = &self.cold.minor {
            if let Some(entry) = young.get(&index) {
                return (entry.destination != COLLECTION_UNMAPPED)
                    .then_some(entry.destination)
                    .ok_or(
                        B5RelocationRejection::ReachableDescriptorMissingFromCollection {
                            source_slot: index,
                        },
                    );
            }
            let slot = source.slot(index)?;
            return if slot.age == HeapObjectAge::Old && !source.core.cold[index].record.is_vacant()
            {
                Ok(index)
            } else {
                Err(
                    B5RelocationRejection::ReachableDescriptorMissingFromCollection {
                        source_slot: index,
                    },
                )
            };
        }
        self.cold
            .destination_by_source_slot
            .get(index)
            .copied()
            .filter(|mapped| *mapped != COLLECTION_UNMAPPED)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)
    }

    pub(super) fn cold_generation(
        &self,
        source: &LiveB5Source<'_>,
        index: usize,
    ) -> Result<DescriptorSlotGeneration, B5RelocationRejection> {
        if let Some(young) = &self.cold.minor {
            return young.get(&index).map_or_else(
                || Ok(source.slot(index)?.generation),
                |entry| Ok(entry.generation),
            );
        }
        let destination = self.cold_destination(source, index)?;
        self.cold
            .destination_generations
            .get(destination)
            .copied()
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)
    }

    pub(super) fn retained_cold_mark(&self, index: usize) -> u8 {
        self.cold.minor.as_ref().map_or_else(
            || self.retained_fragment_cold.get(index).copied().unwrap_or(0),
            |young| young.get(&index).map_or(0, |entry| entry.retained),
        )
    }
}

/// Reserve OLD for the selected Young tail at moving allocation boundaries.
/// In-place Minor callers pass the retained Young extent when Old already
/// exists, or the selected Young capacity when Minor creates Old for the first
/// time. Semantic heap charge excludes literal and Fragment words, so it
/// cannot serve as this storage bound.
pub(super) fn physical_old_capacity(
    current: usize,
    old_len: usize,
    young_len: usize,
) -> Result<usize, B5RelocationRejection> {
    let required = old_len
        .checked_add(young_len)
        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
    if current != 0 && required <= current {
        return Ok(current);
    }
    // Young direct words do not need Old storage until a collection actually
    // promotes some of them. Keeping an unallocated Old buffer at zero avoids
    // turning ordinary Young growth into an Old-reservation miss.
    if current == 0 && old_len == 0 {
        return Ok(0);
    }
    Ok(required.max(current.saturating_mul(2)))
}

#[inline(always)]
pub(super) fn direct_tail_fits_ref(descriptor: &CanonicalDescriptor, young_end: usize) -> bool {
    descriptor.old_capacity == 0
        || descriptor
            .old_len
            .checked_add(young_end)
            .is_some_and(|physical_len| physical_len <= descriptor.old_capacity)
}

#[inline(always)]
pub(super) fn direct_tail_fits(descriptor: CanonicalDescriptor, young_end: usize) -> bool {
    direct_tail_fits_ref(&descriptor, young_end)
}

impl RegionSetOwner {
    pub(super) fn retarget_collection_trace(
        &self,
        source: &LiveB5Source<'_>,
        roots: &[ExecutionWord],
        trace: &mut PreparedB5CollectionTrace,
        mode: B5CollectionMode,
        fragments: &dyn RegionSetRetainedFragmentSource,
    ) -> Result<(), B5RelocationRejection> {
        if trace.mode == mode {
            return Ok(());
        }
        if trace.mode != B5CollectionMode::Minor || mode != B5CollectionMode::Full {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let mut excluded = trace.excluded;
        excluded.young_heap_words_after = excluded
            .young_heap_words_before
            .checked_add(excluded.old_heap_words_before)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        excluded.old_heap_words_after = 0;
        excluded.young_survivor_words_after = excluded
            .young_heap_words_after
            .checked_sub(excluded.young_fragment_words_after)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        excluded.young_direct_words_after = excluded
            .young_direct_words_before
            .checked_add(excluded.old_direct_words_before)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        excluded.old_direct_words_after = 0;
        excluded.young_binary_words_after = excluded
            .young_binary_words_before
            .checked_add(excluded.old_binary_words_before)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        excluded.old_binary_words_after = 0;
        excluded.young_binary_policy_words_after = trace.excluded_full_binary_policy_words;
        excluded.old_binary_policy_words_after = 0;
        excluded.promoted_heap_words = 0;
        let dense_query = trace.reachability.old_object_starts.len() == source.descriptor.old_len
            && trace.reachability.descriptors.len() == source.descriptor.cold_len;
        if dense_query {
            // Demanded exact attribution already visited the complete caller
            // graph. Removing its sparse Minor facet exposes those same marks.
            trace.reachability.minor_cold = None;
        } else {
            // A genuine failed Minor expands to the required Full graph here.
            // Build all fallible marks first so refusal retains the old trace.
            let mut reachability = trace_b5_collection_reachability(source, roots, mode)?;
            let (direct, cold) =
                extend_retained_fragment_reachability(source, &mut reachability, fragments)?;
            adjust_retained_magic(source, &mut reachability, fragments, 0)?;
            trace.reachability = reachability;
            trace.retained_fragment_starts = direct;
            trace.retained_fragment_cold = cold;
        }
        trace.mode = mode;
        trace.excluded = excluded;
        trace.marked_geometry = None;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn build(
        lease: &SchedulerTermLease,
        input: FreshB5Input,
    ) -> Result<Self, B5BuildRejection> {
        Self::build_inner(lease, input, FaultSelector::default(), true)
    }

    #[cfg(test)]
    pub(super) fn build_with_fault(
        lease: &SchedulerTermLease,
        input: FreshB5Input,
        fault: BuildFaultPoint,
    ) -> Result<Self, B5BuildRejection> {
        Self::build_inner(lease, input, FaultSelector::selected(fault), true)
    }

    #[cfg(test)]
    pub(super) fn build_without_occupancy_for_test(
        lease: &SchedulerTermLease,
        input: FreshB5Input,
    ) -> Result<Self, B5BuildRejection> {
        Self::build_inner(lease, input, FaultSelector::default(), false)
    }

    #[cfg(test)]
    fn build_inner(
        lease: &SchedulerTermLease,
        input: FreshB5Input,
        faults: FaultSelector,
        observe_heap_stock: bool,
    ) -> Result<Self, B5BuildRejection> {
        input.validate_external_domains(lease)?;
        let plan = B5LayoutPlan::prepare(&input)?;
        Self::build_fresh_with_plan(lease, input, plan, faults, observe_heap_stock)
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original owner and roots without another fallible allocation"
    )]
    pub(super) fn grow_stopped(
        self,
        roots: Box<[ExecutionWord]>,
        growth: B5Growth,
    ) -> Result<B5RelocationSuccess, B5RelocationFailure> {
        self.grow_stopped_inner(None, roots, growth, RelocationFaultSelector::default())
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original owner and roots without another fallible allocation"
    )]
    pub(super) fn collect_stopped(
        self,
        roots: Box<[ExecutionWord]>,
    ) -> Result<B5CollectionSuccess, B5CollectionFailure> {
        self.collect_stopped_inner(
            None,
            roots,
            B5CollectionMode::Preserve,
            None,
            RelocationFaultSelector::default(),
        )
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original owner and roots without another fallible allocation"
    )]
    pub(super) fn collect_stopped_for(
        self,
        lease: &SchedulerTermLease,
        roots: Box<[ExecutionWord]>,
        mode: B5CollectionMode,
        excluded: Option<RegionSetCollectionRootRange>,
    ) -> Result<B5CollectionSuccess, B5CollectionFailure> {
        self.collect_stopped_inner(
            Some(lease),
            roots,
            mode,
            excluded,
            RelocationFaultSelector::default(),
        )
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original owner and roots without another fallible allocation"
    )]
    pub(super) fn collect_stopped_with_fault(
        self,
        roots: Box<[ExecutionWord]>,
        fault: RelocationFaultPoint,
    ) -> Result<B5CollectionSuccess, B5CollectionFailure> {
        self.collect_stopped_inner(
            None,
            roots,
            B5CollectionMode::Preserve,
            None,
            RelocationFaultSelector::selected(fault),
        )
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original owner and roots without another fallible allocation"
    )]
    pub(super) fn collect_stopped_inner(
        self,
        lease: Option<&SchedulerTermLease>,
        roots: Box<[ExecutionWord]>,
        mode: B5CollectionMode,
        excluded: Option<RegionSetCollectionRootRange>,
        faults: RelocationFaultSelector,
    ) -> Result<B5CollectionSuccess, B5CollectionFailure> {
        match self.collect_stopped_inner_with_admission(
            lease,
            roots,
            mode,
            excluded,
            faults,
            |_| true,
            |_| 0,
        )? {
            B5CollectionOutcome::Collected(success) => Ok(success),
            B5CollectionOutcome::Refused { .. } => {
                unreachable!("unconditional collection admission cannot refuse")
            }
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "original admission and post-allow geometry have distinct failure boundaries"
    )]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original owner and roots without another fallible allocation"
    )]
    pub(super) fn collect_stopped_inner_with_admission(
        self,
        lease: Option<&SchedulerTermLease>,
        roots: Box<[ExecutionWord]>,
        mode: B5CollectionMode,
        excluded: Option<RegionSetCollectionRootRange>,
        faults: RelocationFaultSelector,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<B5CollectionOutcome, B5CollectionFailure> {
        self.collect_stopped_inner_with_fragments(
            lease,
            roots,
            mode,
            excluded.map(RegionSetCollectionRootSelection::Range),
            faults,
            &literal_area_scan::NoRetainedFragments,
            admit,
            select_layout,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one collection accepts original attribution and physical carrier loans"
    )]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the unchanged owner and roots without allocating"
    )]
    pub(super) fn collect_stopped_inner_with_fragments(
        self,
        lease: Option<&SchedulerTermLease>,
        roots: Box<[ExecutionWord]>,
        mode: B5CollectionMode,
        excluded: Option<RegionSetCollectionRootSelection<'_>>,
        faults: RelocationFaultSelector,
        fragments: &dyn RegionSetRetainedFragmentSource,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<B5CollectionOutcome, B5CollectionFailure> {
        self.collect_stopped_inner_with_fragments_in_scratch(
            lease,
            roots,
            mode,
            excluded,
            faults,
            fragments,
            admit,
            select_layout,
            &mut RegionSetGcScratch::default(),
        )
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "collection workspace is lent through the original transaction"
    )]
    pub(super) fn collect_stopped_inner_with_fragments_in_scratch<
        R: AsRef<[ExecutionWord]> + AsMut<[ExecutionWord]>,
    >(
        self,
        lease: Option<&SchedulerTermLease>,
        mut roots: R,
        mode: B5CollectionMode,
        excluded: Option<RegionSetCollectionRootSelection<'_>>,
        faults: RelocationFaultSelector,
        fragments: &dyn RegionSetRetainedFragmentSource,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
        scratch: &mut RegionSetGcScratch,
    ) -> Result<B5CollectionOutcome<R>, B5CollectionFailure<R>> {
        let mut admit = Some(admit);
        let mut select_layout = Some(select_layout);
        let mut empty_floor = None;
        if self.is_empty() == Ok(true) {
            if fragments.retained_fragment_count() != 0 {
                return Err(B5CollectionFailure {
                    owner: self,
                    roots,
                    rejection: B5RelocationRejection::CandidateReachabilityMismatch,
                });
            }
            let allowed = admit.take().expect("one original collection admission")(
                RegionSetCollectionExcludedReachability::default(),
            );
            if !allowed {
                return Ok(B5CollectionOutcome::Refused {
                    owner: self,
                    roots,
                    trace: None,
                });
            }
            let floor = select_layout.take().expect("one admitted layout selection")(
                RegionSetCollectionMarkedFacts::default(),
            );
            if floor != 0 && matches!(mode, B5CollectionMode::Minor | B5CollectionMode::Full) {
                empty_floor = Some(floor);
            } else {
                return Ok(B5CollectionOutcome::Collected(B5CollectionSuccess {
                    owner: self,
                    roots,
                    report: B5CollectionReport {
                        previous: CanonicalDescriptor::default(),
                        replacement: CanonicalDescriptor::default(),
                        reachable_young_objects: 0,
                        reachable_young_words: 0,
                        reachable_old_objects: 0,
                        reachable_old_words: 0,
                        reachable_descriptors: 0,
                        roots_rewritten: 0,
                        interior_words_rewritten: 0,
                        direct_references_rewritten: 0,
                        cold_references_rewritten: 0,
                        region_set_allocations_live_before_swap: 1,
                        binary_vheap: B5BinaryVHeapScan::default(),
                        promoted_heap_words: 0,
                        promoted_binary_words: 0,
                        young_binary_policy_words: 0,
                        promoted_binary_policy_words: 0,
                        excluded: RegionSetCollectionExcludedReachability::default(),
                    },
                    retirement_incident: None,
                    retained_fragment_spans: Box::new([]),
                }));
            }
        }
        #[cfg(feature = "test-observability")]
        let _observation =
            crate::collection_allocation_observation::CollectionScope::enter(match mode {
                B5CollectionMode::Minor => RegionSetCollectionKind::Minor,
                B5CollectionMode::Hibernate => RegionSetCollectionKind::Hibernate,
                _ => RegionSetCollectionKind::Full,
            });
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.relocation_attempts += 1);
        let prepared = match self.prepare_stopped_collection_with_fragments_in_scratch(
            lease,
            roots.as_ref(),
            mode,
            excluded,
            &faults,
            fragments,
            |excluded| {
                empty_floor.is_some()
                    || admit.take().expect("one original collection admission")(excluded)
            },
            |facts| {
                empty_floor.unwrap_or_else(|| {
                    select_layout.take().expect("one admitted layout selection")(facts)
                })
            },
            scratch,
        ) {
            Ok(PreparedB5CollectionAttempt::Ready(prepared)) => prepared,
            Ok(PreparedB5CollectionAttempt::Deferred(trace)) => {
                return Ok(B5CollectionOutcome::Refused {
                    owner: self,
                    roots,
                    trace: Some(trace),
                });
            }
            Err(rejection) => {
                return Err(B5CollectionFailure {
                    owner: self,
                    roots,
                    rejection,
                });
            }
        };

        let success = self.commit_prepared_collection_in_scratch(prepared, scratch);
        Ok(B5CollectionOutcome::Collected(success.map_roots(
            |rewritten| {
                roots.as_mut().copy_from_slice(&rewritten);
                scratch
                    .roots_out
                    .recycle(&mut scratch.retained_bytes, rewritten);
                roots
            },
        )))
    }

    pub(super) fn commit_prepared_collection(
        self,
        prepared: PreparedB5Collection,
    ) -> B5CollectionSuccess<Vec<ExecutionWord>> {
        self.commit_prepared_collection_in_scratch(prepared, &mut RegionSetGcScratch::default())
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "collection workspace is lent through the original transaction"
    )]
    pub(super) fn commit_prepared_collection_in_scratch(
        mut self,
        prepared: PreparedB5Collection,
        scratch: &mut RegionSetGcScratch,
    ) -> B5CollectionSuccess<Vec<ExecutionWord>> {
        let PreparedB5Collection {
            candidate,
            roots,
            report,
            retirement,
            retained_fragment_spans,
        } = prepared;
        let retirement_incident = match candidate {
            PreparedB5CollectionCandidate::GrowingMinor { candidate, minor } => self
                .commit_in_place_minor(
                    PreparedB5MinorDestination::Growing(candidate),
                    minor,
                    retirement,
                    scratch,
                ),
            PreparedB5CollectionCandidate::RetainedMinor { destination, minor } => self
                .commit_in_place_minor(
                    PreparedB5MinorDestination::Retained(destination),
                    minor,
                    retirement,
                    scratch,
                ),
            PreparedB5CollectionCandidate::Replacement(mut candidate) => self
                .commit_stopped_replacement(
                    &mut candidate,
                    retirement,
                    "a validated collection candidate publishes one handle",
                ),
        };
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.relocation_commits += 1);

        B5CollectionSuccess {
            owner: self,
            roots,
            report,
            retirement_incident,
            retained_fragment_spans,
        }
    }

    fn commit_in_place_minor(
        &mut self,
        mut destination: PreparedB5MinorDestination,
        minor: PreparedB5Minor,
        retirement: B5RetirementPlan,
        scratch: &mut RegionSetGcScratch,
    ) -> Option<B5RetirementIncident> {
        #[cfg(feature = "test-observability")]
        let candidate_bytes = match &destination {
            PreparedB5MinorDestination::Growing(candidate) => candidate
                .requested_bytes()
                .expect("a prepared Minor retains its staged backing"),
            PreparedB5MinorDestination::Retained(stage) => {
                stage.young.words.capacity() * core::mem::size_of::<ObjectStorageWord>()
                    + stage.young.starts.capacity()
            }
        };
        let source = self
            .core
            .as_deref_mut()
            .expect("an in-place Minor retains its original owner");
        let (
            young_len,
            young_capacity,
            old_capacity,
            young,
            old,
            marker,
            stock,
            binary_stock,
            old_objects,
            layout,
        ) = match &mut destination {
            PreparedB5MinorDestination::Growing(candidate) => {
                let core = candidate
                    .core
                    .as_deref_mut()
                    .expect("a growing Minor retains its initialized destination");
                (
                    core.descriptor.young_len,
                    core.descriptor.young_capacity,
                    core.descriptor.old_capacity,
                    &mut core.young,
                    Some(&mut core.old),
                    &mut core.marker,
                    core.heap_word_stock,
                    core.physical_binary_stock,
                    core.old_direct_object_count,
                    core.layout_generation,
                )
            }
            PreparedB5MinorDestination::Retained(stage) => (
                stage.young.words.len(),
                stage.young.words.len(),
                0,
                &mut stage.young,
                None,
                &mut stage.marker,
                stage.heap_word_stock,
                stage.physical_binary_stock,
                stage.old_direct_object_count,
                stage.layout_generation,
            ),
        };
        assert!(
            source.marker.same_domain(&retirement.publication)
                && source.marker.generation() == retirement.publication.generation()
                && source.marker.epoch() == retirement.publication.epoch(),
            "the prepared Minor names the unchanged publication"
        );
        let retained_young = minor.retained_young.map(|(capacity, old_len)| {
            assert_eq!(source.descriptor.young_capacity, capacity);
            assert_eq!(source.descriptor.young_len, old_len);
            let new_len = young_len;
            assert!(new_len <= old_len);
            assert_eq!(young_capacity, new_len);
            let new_bytes = new_len.div_ceil(STARTS_PER_BYTE);
            let old_bytes = old_len.div_ceil(STARTS_PER_BYTE);
            assert_eq!(young.starts.len(), new_bytes);
            assert!(old_bytes <= source.young.starts.len());
            if !new_len.is_multiple_of(STARTS_PER_BYTE) {
                assert_eq!(young.starts[new_bytes - 1] >> START_BITS, 0);
            }
            (old_len, new_len, old_bytes, new_bytes)
        });
        if source.descriptor.old_capacity != minor.descriptor.old_capacity {
            assert_eq!(source.descriptor.old_capacity, 0);
            assert_eq!(source.descriptor.old_len, 0);
            assert_eq!(old_capacity, minor.descriptor.old_capacity);
            core::mem::swap(
                &mut source.old,
                old.expect("first Old allocation has a growing destination"),
            );
        }
        let old_end = source
            .descriptor
            .old_len
            .checked_add(minor.promoted_words.len())
            .expect("prepared promotion extent fits the Old reservation");
        assert!(old_end <= minor.descriptor.old_capacity);
        assert_eq!(minor.promoted_starts.len(), minor.promoted_words.len());
        source.old.words[source.descriptor.old_len..old_end].copy_from_slice(&minor.promoted_words);
        for (offset, start) in minor.promoted_starts.iter().copied().enumerate() {
            source
                .old
                .set_start(source.descriptor.old_len + offset, start)
                .expect("the prepared promotion retains its Old reservation");
        }
        if let Some((old_len, new_len, old_bytes, new_bytes)) = retained_young {
            source.young.words[..new_len].copy_from_slice(&young.words[..new_len]);
            source.young.words[new_len..old_len].fill(ObjectStorageWord::uninitialized());
            // The staged final byte's unused nibble is Vacant, including when
            // the new live prefix ends halfway through the old used byte.
            source.young.starts[..new_bytes].copy_from_slice(&young.starts);
            source.young.starts[new_bytes..old_bytes].fill(0);
        } else {
            // Growth publishes the fully initialized candidate buffer.
            core::mem::swap(&mut source.young, young);
        }
        core::mem::swap(&mut source.marker, marker);

        for patch in &minor.cold_word_patches {
            let record = &mut source.cold[patch.slot].record;
            match record {
                ColdRecord::Fun(value) => value.children.slots[patch.child] = patch.word,
                ColdRecord::MatchContext(value) => {
                    debug_assert_eq!(patch.child, 0);
                    value.source = patch.word;
                }
                ColdRecord::NativeRecord(value) => value.children.slots[patch.child] = patch.word,
                _ => panic!("prepared child patches retain their typed source field"),
            }
        }
        for update in &minor.slot_updates {
            let generation = source.cold[update.slot].generation;
            source.set_slot_metadata_without_reindex(
                update.slot,
                generation,
                update.age,
                update.placement,
            );
            if update.settle_magic {
                match &mut source.cold[update.slot].record {
                    ColdRecord::MagicRef(record) => {
                        record.0.as_mut().expect("live magic shell").policy_settled = true
                    }
                    _ => panic!("magic settlement retains a magic shell"),
                }
            }
            if let Some(generation) = update.binary_generation {
                source.cold[update.slot]
                    .record
                    .settle_binary_generation(generation);
            }
        }
        let mut incident = None;
        for &(index, generation) in &minor.dead_slots {
            let record = source.vacate_slot_for_minor_batch(index, generation);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop_cold_record(record);
            }));
            if let Err(payload) = result {
                incident.get_or_insert(B5RetirementIncident::Descriptor(index));
                core::mem::forget(payload);
            }
        }
        // Slot metadata and vacancies are now final. Compact the young index
        // once, then append dead ordinals to the existing LIFO free stack.
        source.rebuild_young_cold_slots();
        assert!(
            source
                .free_cold_slots
                .len()
                .checked_add(minor.dead_slots.len())
                .is_some_and(|needed| needed <= source.free_cold_slots.capacity()),
            "the prepared dead-slot set fits the existing free index"
        );
        for &(index, _) in &minor.dead_slots {
            source
                .free_cold_slots
                .push(u32::try_from(index).expect("cold indices fit their wire slot"));
        }
        source.descriptor = minor.descriptor;
        source.heap_word_stock = stock;
        source.physical_binary_stock = binary_stock;
        source.old_direct_object_count = old_objects;
        source.layout_generation = layout;
        #[cfg(feature = "test-observability")]
        if let Some(kind) = crate::collection_allocation_observation::active_kind() {
            crate::collection_allocation_observation::record(
                crate::collection_allocation_observation::CollectionAllocationSnapshot {
                    kind,
                    phase: crate::collection_allocation_observation::CollectionAllocationPhase::Committed,
                    source_bytes: retirement.requested_bytes,
                    candidate_bytes,
                },
            );
        }
        if let PreparedB5MinorDestination::Retained(stage) = destination {
            scratch.recycle_young(stage.young);
        }
        scratch.recycle_minor(minor);
        incident
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original owner and roots without another fallible allocation"
    )]
    pub(super) fn grow_stopped_with_fault(
        self,
        roots: Box<[ExecutionWord]>,
        growth: B5Growth,
        fault: RelocationFaultPoint,
    ) -> Result<B5RelocationSuccess, B5RelocationFailure> {
        self.grow_stopped_inner(
            None,
            roots,
            growth,
            RelocationFaultSelector::selected(fault),
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original owner and roots without another fallible allocation"
    )]
    pub(super) fn grow_stopped_inner(
        mut self,
        lease: Option<&SchedulerTermLease>,
        roots: Box<[ExecutionWord]>,
        growth: B5Growth,
        faults: RelocationFaultSelector,
    ) -> Result<B5RelocationSuccess, B5RelocationFailure> {
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.relocation_attempts += 1);
        let prepared = match self.prepare_stopped_relocation(lease, &roots, growth, &faults) {
            Ok(prepared) => prepared,
            Err(rejection) => {
                return Err(B5RelocationFailure {
                    owner: self,
                    roots,
                    rejection,
                });
            }
        };

        let mut candidate = match prepared.draft.publish() {
            Ok(candidate) => candidate,
            Err(rejection) => {
                return Err(B5RelocationFailure {
                    owner: self,
                    roots,
                    rejection,
                });
            }
        };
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

    pub(super) fn commit_stopped_replacement(
        &mut self,
        candidate: &mut Self,
        retirement: B5RetirementPlan,
        message: &str,
    ) -> Option<B5RetirementIncident> {
        let core = self
            .core
            .as_ref()
            .expect("a stopped replacement consumes one live owner");
        assert!(
            core.marker.same_domain(&retirement.publication)
                && core.marker.generation() == retirement.publication.generation()
                && core.marker.epoch() == retirement.publication.epoch(),
            "the prepared retirement plan names the replaced publication"
        );
        let replacement = candidate.core.take().expect(message);
        let mut previous = self
            .core
            .replace(replacement)
            .expect("the original core stays installed until publication");
        #[cfg(feature = "test-observability")]
        if let Some(kind) = crate::collection_allocation_observation::active_kind() {
            crate::collection_allocation_observation::record(crate::collection_allocation_observation::CollectionAllocationSnapshot {
                kind,
                phase: crate::collection_allocation_observation::CollectionAllocationPhase::Committed,
                source_bytes: retirement.requested_bytes,
                candidate_bytes: self.requested_bytes().expect("published B5 backing retains its layout"),
            });
        }
        let incident = previous.retire_records();
        drop(previous);
        #[cfg(feature = "test-observability")]
        if let Some(kind) = crate::collection_allocation_observation::active_kind() {
            self.record_collection_allocation_phase(
                kind,
                crate::collection_allocation_observation::CollectionAllocationPhase::Retired,
            );
        }
        incident
    }

    fn prepare_stopped_relocation(
        &self,
        lease: Option<&SchedulerTermLease>,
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

        let old_capacity = physical_old_capacity(
            growth.old_capacity,
            source.descriptor.old_len,
            growth.young_capacity,
        )?;
        let replacement_descriptor = CanonicalDescriptor {
            young_len: source.descriptor.young_len,
            young_fragment_words: source.descriptor.young_fragment_words,
            young_survivor_words: source.descriptor.young_survivor_words,
            young_capacity: growth.young_capacity,
            old_len: source.descriptor.old_len,
            old_capacity,
            cold_len: source.descriptor.cold_len,
            cold_capacity: growth.cold_capacity,
        };
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(source.descriptor.cold_len)
            .map_err(|_| B5BuildRejection::AllocationFailure)?;
        record_kinds.extend(source.record_kinds());
        let plan = B5LayoutPlan::prepare_descriptor(Some(replacement_descriptor), &record_kinds)?;

        let mut draft = begin_stopped_replacement(
            lease,
            &source,
            Some(replacement_descriptor),
            plan,
            faults,
            None,
            None,
        )?;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            DirectSpace::Young,
            replacement_descriptor.young_capacity,
            faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )?;
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            DirectSpace::Old,
            replacement_descriptor.old_capacity,
            faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )?;

        let rewritten_roots =
            rewrite_stopped_roots(roots, &source, draft.core(), faults, &mut work)?;
        initialize_relocated_descriptors(&mut draft, &source, None, faults, &mut work)?;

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

    #[cfg(test)]
    pub(super) fn prepare_stopped_collection(
        &self,
        lease: Option<&SchedulerTermLease>,
        roots: &[ExecutionWord],
        mode: B5CollectionMode,
        excluded_range: Option<RegionSetCollectionRootRange>,
        faults: &RelocationFaultSelector,
    ) -> Result<PreparedB5Collection, B5RelocationRejection> {
        self.prepare_stopped_collection_with_admission(
            lease,
            roots,
            mode,
            excluded_range,
            faults,
            |_| true,
            |_| 0,
        )
        .map(|prepared| match prepared {
            PreparedB5CollectionAttempt::Ready(prepared) => prepared,
            PreparedB5CollectionAttempt::Deferred(_) => {
                unreachable!("unconditional collection admission cannot refuse")
            }
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "original admission and post-allow geometry have distinct failure boundaries"
    )]
    pub(super) fn prepare_stopped_collection_with_admission(
        &self,
        lease: Option<&SchedulerTermLease>,
        roots: &[ExecutionWord],
        mode: B5CollectionMode,
        excluded_range: Option<RegionSetCollectionRootRange>,
        faults: &RelocationFaultSelector,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<PreparedB5CollectionAttempt, B5RelocationRejection> {
        self.prepare_stopped_collection_with_fragments(
            lease,
            roots,
            mode,
            excluded_range.map(RegionSetCollectionRootSelection::Range),
            faults,
            &literal_area_scan::NoRetainedFragments,
            admit,
            select_layout,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "original admission, retained physical source and layout selection have separate boundaries"
    )]
    pub(super) fn prepare_stopped_collection_with_fragments(
        &self,
        lease: Option<&SchedulerTermLease>,
        roots: &[ExecutionWord],
        mode: B5CollectionMode,
        excluded_selection: Option<RegionSetCollectionRootSelection<'_>>,
        faults: &RelocationFaultSelector,
        fragments: &dyn RegionSetRetainedFragmentSource,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
    ) -> Result<PreparedB5CollectionAttempt, B5RelocationRejection> {
        self.prepare_stopped_collection_with_fragments_in_scratch(
            lease,
            roots,
            mode,
            excluded_selection,
            faults,
            fragments,
            admit,
            select_layout,
            &mut RegionSetGcScratch::default(),
        )
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "collection workspace is lent through the original transaction"
    )]
    pub(super) fn prepare_stopped_collection_with_fragments_in_scratch(
        &self,
        lease: Option<&SchedulerTermLease>,
        roots: &[ExecutionWord],
        mode: B5CollectionMode,
        excluded_selection: Option<RegionSetCollectionRootSelection<'_>>,
        faults: &RelocationFaultSelector,
        fragments: &dyn RegionSetRetainedFragmentSource,
        admit: impl FnOnce(RegionSetCollectionExcludedReachability) -> bool,
        select_layout: impl FnOnce(RegionSetCollectionMarkedFacts) -> usize,
        scratch: &mut RegionSetGcScratch,
    ) -> Result<PreparedB5CollectionAttempt, B5RelocationRejection> {
        faults.check(RelocationFaultPoint::BeforePlanning)?;
        let excluded_selection = match excluded_selection {
            Some(RegionSetCollectionRootSelection::Range(range)) => {
                range
                    .checked_end(roots.len())
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                (range.len != 0).then_some(RegionSetCollectionRootSelection::Range(range))
            }
            Some(RegionSetCollectionRootSelection::Placements(placements)) => {
                if placements.len() != roots.len() {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                placements
                    .iter()
                    .any(|placement| *placement != RegionSetHeapRootPlacement::Ordinary)
                    .then_some(RegionSetCollectionRootSelection::Placements(placements))
            }
            None => None,
        };
        let source = LiveB5Source::open(self)?;
        let traced_roots = roots;
        let mut existing_literals = None;
        let mut existing_totals = None;
        let mut excluded_full_binary_policy_words = 0;
        let (mut reachability, excluded, retained_fragment_starts, retained_fragment_cold) =
            match excluded_selection {
                None => (
                    trace_b5_collection_reachability_in_scratch(
                        &source,
                        traced_roots,
                        mode,
                        scratch,
                    )?,
                    RegionSetCollectionExcludedReachability::default(),
                    Vec::new(),
                    Vec::new(),
                ),
                Some(selection) => {
                    match selection {
                        RegionSetCollectionRootSelection::Range(range) => {
                            range
                                .checked_end(roots.len())
                                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                        }
                        RegionSetCollectionRootSelection::Placements(placements)
                            if placements.len() == roots.len() => {}
                        RegionSetCollectionRootSelection::Placements(_) => {
                            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                        }
                    }
                    let literal_marks = literal_reachability_marks(&source)?;
                    let (mut reachability, mut pending, traversal_bound) = if mode
                        == B5CollectionMode::Minor
                        && has_young_fragment_envelope(&source, roots, selection, fragments)?
                    {
                        new_young_reachability_trace(&source, roots.len(), scratch)?
                    } else {
                        new_b5_reachability_trace(&source, roots.len())?
                    };
                    let mut cursor = 0_usize;

                    // Ordinary process roots establish shared binary custody.
                    // On-heap attachments then join heap attribution before the
                    // final OffHeap extension. These are different selections.
                    let attached_root = |index: usize| match selection {
                        RegionSetCollectionRootSelection::Placements(placements) => {
                            placements[index] != RegionSetHeapRootPlacement::Ordinary
                        }
                        _ => selection.contains(index),
                    };
                    extend_b5_reachability(
                        &source,
                        &mut reachability,
                        &mut pending,
                        &mut cursor,
                        traversal_bound,
                        roots
                            .iter()
                            .copied()
                            .enumerate()
                            .filter(|(index, _)| !attached_root(*index))
                            .map(|(index, word)| (word, RelocationWordLocation::Root(index))),
                    )?;
                    let mut retained_magic =
                        adjust_retained_magic(&source, &mut reachability, fragments, 0)?;
                    let ordinary_binary_credit = reachability.binary_policy_credit;
                    let ordinary_binary_charge = reachability.binary_policy_charge;
                    let ordinary_binary_survivors = reachability.young_binary_policy_survivors;
                    if let RegionSetCollectionRootSelection::Placements(placements) = selection {
                        extend_b5_reachability(
                            &source,
                            &mut reachability,
                            &mut pending,
                            &mut cursor,
                            traversal_bound,
                            roots
                                .iter()
                                .copied()
                                .enumerate()
                                .filter(|(index, _)| {
                                    placements[*index] == RegionSetHeapRootPlacement::OnHeapFragment
                                })
                                .map(|(index, word)| (word, RelocationWordLocation::Root(index))),
                        )?;
                    }
                    retained_magic = adjust_retained_magic(
                        &source,
                        &mut reachability,
                        fragments,
                        retained_magic,
                    )?;
                    let ordinary = b5_reachability_totals(
                        &source,
                        &reachability,
                        literal_marks.as_ref(),
                        mode,
                    )?;
                    let retained_exclusive =
                        exclusive_retained_fragment_words(&source, &reachability, fragments)?;

                    // Extend the same mark state with the selected roots. The
                    // cumulative difference is exact exclusive reachability,
                    // including graph and binary aliases.
                    extend_b5_reachability(
                        &source,
                        &mut reachability,
                        &mut pending,
                        &mut cursor,
                        traversal_bound,
                        roots
                            .iter()
                            .copied()
                            .enumerate()
                            .filter(|(index, _)| selection.contains(*index))
                            .map(|(index, word)| (word, RelocationWordLocation::Root(index))),
                    )?;
                    scratch
                        .pending
                        .recycle(&mut scratch.retained_bytes, pending);
                    // The selected off-heap carrier owns its whole original
                    // hfrag, including unreachable garbage. Attribute those
                    // words before the original max-heap decision, after ordinary
                    // roots have claimed any shared allocation.
                    let (retained_direct, retained_cold) = extend_retained_fragment_reachability(
                        &source,
                        &mut reachability,
                        fragments,
                    )?;
                    adjust_retained_magic(&source, &mut reachability, fragments, retained_magic)?;
                    let with_excluded = b5_reachability_totals(
                        &source,
                        &reachability,
                        literal_marks.as_ref(),
                        mode,
                    )?;
                    let exclusive = checked_reachability_difference(with_excluded, ordinary)?;
                    let mut excluded = excluded_reachability_after_collection(exclusive, mode)?;
                    excluded.young_fragment_words_after = retained_exclusive;
                    if mode != B5CollectionMode::Preserve {
                        excluded.young_survivor_words_after = excluded
                            .young_survivor_words_after
                            .checked_sub(retained_exclusive)
                            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                    }
                    let garbage_credit =
                        untraced_attached_binary_credit(&source, &reachability, fragments)?;
                    excluded.young_binary_credited_words_before = reachability.binary_policy_credit
                        [0]
                    .checked_sub(ordinary_binary_credit[0])
                    .and_then(|n| n.checked_add(garbage_credit[0]))
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                    excluded.old_binary_credited_words_before = reachability.binary_policy_credit
                        [1]
                    .checked_sub(ordinary_binary_credit[1])
                    .and_then(|n| n.checked_add(garbage_credit[1]))
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                    let attached_charge = [
                        reachability.binary_policy_charge[0]
                            .checked_sub(ordinary_binary_charge[0])
                            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                        reachability.binary_policy_charge[1]
                            .checked_sub(ordinary_binary_charge[1])
                            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                    ];
                    let attached_survivors = reachability
                        .young_binary_policy_survivors
                        .checked_sub(ordinary_binary_survivors)
                        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                    excluded_full_binary_policy_words = attached_charge[0]
                        .checked_add(attached_charge[1])
                        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                    (
                        excluded.young_binary_policy_words_after,
                        excluded.old_binary_policy_words_after,
                    ) = policy_words_after(
                        mode,
                        attached_charge,
                        attached_survivors,
                        [
                            excluded.young_binary_credited_words_before,
                            excluded.old_binary_credited_words_before,
                        ],
                    )?;

                    if matches!(mode, B5CollectionMode::Full | B5CollectionMode::Hibernate) {
                        existing_totals = Some(with_excluded);
                    }
                    existing_literals = Some(literal_marks);
                    (reachability, excluded, retained_direct, retained_cold)
                }
            };
        let reused_young_trace = reachability.is_young_only();
        if mode == B5CollectionMode::Minor {
            enable_minor_cold_marks(
                &source,
                &mut reachability,
                &retained_fragment_cold,
                fragments,
            )?;
        }
        let mut trace = PreparedB5CollectionTrace {
            generation: source.marker().generation(),
            descriptor: source.descriptor,
            mode,
            reachability,
            excluded,
            excluded_full_binary_policy_words,
            marked_geometry: existing_totals
                .map(B5ReachabilityTotals::marked_geometry)
                .transpose()?,
            retained_fragment_starts,
            retained_fragment_cold,
        };
        // Preserve the original exclusion-only max-heap admission frontier.
        // Literal geometry and planner allocation belong only to an allowed
        // collection, including when no exclusion range is selected.
        if !admit(excluded) {
            return Ok(PreparedB5CollectionAttempt::Deferred(trace));
        }
        faults.check(RelocationFaultPoint::AfterReachability)?;
        seed_trace_retained_fragments(&source, &mut trace, fragments)?;
        let literals = match existing_literals {
            Some(literals) => literals,
            None => literal_reachability_marks(&source)?,
        };
        let totals = match existing_totals.filter(|_| fragments.retained_fragment_count() == 0) {
            Some(totals) => totals,
            None if mode == B5CollectionMode::Minor => {
                minor_reachability_totals(&source, &trace.reachability, true)?
            }
            None => b5_reachability_totals(&source, &trace.reachability, literals.as_ref(), mode)?,
        };
        let geometry = totals.marked_geometry()?;
        trace.marked_geometry = Some(geometry);
        let floor = select_layout(RegionSetCollectionMarkedFacts {
            excluded,
            heap_words_after: marked_words_after_with_retained(
                &source,
                geometry,
                mode,
                &trace.retained_fragment_starts,
                &trace.retained_fragment_cold,
                trace.reachability.minor_cold.as_ref(),
            )?,
            destination_young_words: geometry.destination_young_words,
        });
        let prepared = self.finish_stopped_collection_trace_with_fragments_in_scratch(
            lease, roots, source, &mut trace, floor, None, fragments, faults, scratch,
        );
        if reused_young_trace {
            scratch.young_marks.recycle(
                &mut scratch.retained_bytes,
                trace.reachability.young_object_starts,
            );
        }
        if reused_young_trace && let Some(cold) = trace.reachability.minor_cold {
            scratch
                .cold_marks
                .recycle(&mut scratch.retained_bytes, cold.marks);
        }
        prepared.map(PreparedB5CollectionAttempt::Ready)
    }

    #[cfg(test)]
    pub(super) fn marked_collection_facts(
        &self,
        source: &LiveB5Source<'_>,
        trace: &mut PreparedB5CollectionTrace,
    ) -> Result<RegionSetCollectionMarkedFacts, B5RelocationRejection> {
        self.marked_collection_facts_with_fragments(
            source,
            trace,
            &literal_area_scan::NoRetainedFragments,
        )
    }

    pub(super) fn marked_collection_facts_with_fragments(
        &self,
        source: &LiveB5Source<'_>,
        trace: &mut PreparedB5CollectionTrace,
        fragments: &dyn RegionSetRetainedFragmentSource,
    ) -> Result<RegionSetCollectionMarkedFacts, B5RelocationRejection> {
        seed_trace_retained_fragments(source, trace, fragments)?;
        let geometry = match trace.marked_geometry {
            Some(geometry) => geometry,
            None => {
                let literals = literal_reachability_marks(source)?;
                let totals = if trace.mode == B5CollectionMode::Minor {
                    minor_reachability_totals(source, &trace.reachability, true)?
                } else {
                    b5_reachability_totals(
                        source,
                        &trace.reachability,
                        literals.as_ref(),
                        trace.mode,
                    )?
                };
                let geometry = totals.marked_geometry()?;
                trace.marked_geometry = Some(geometry);
                geometry
            }
        };
        Ok(RegionSetCollectionMarkedFacts {
            excluded: trace.excluded,
            heap_words_after: marked_words_after_with_retained(
                source,
                geometry,
                trace.mode,
                &trace.retained_fragment_starts,
                &trace.retained_fragment_cold,
                trace.reachability.minor_cold.as_ref(),
            )?,
            destination_young_words: geometry.destination_young_words,
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the original retained trace selects one unpublished replacement"
    )]
    #[cfg(test)]
    pub(super) fn finish_stopped_collection_trace(
        &self,
        lease: Option<&SchedulerTermLease>,
        roots: &[ExecutionWord],
        source: LiveB5Source<'_>,
        trace: &mut PreparedB5CollectionTrace,
        young_capacity_floor: usize,
        released_area: Option<&ResidentLiteralArea>,
        faults: &RelocationFaultSelector,
    ) -> Result<PreparedB5Collection, B5RelocationRejection> {
        self.finish_stopped_collection_trace_with_fragments(
            lease,
            roots,
            source,
            trace,
            young_capacity_floor,
            released_area,
            &literal_area_scan::NoRetainedFragments,
            faults,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one collection transaction carries the retained physical source"
    )]
    pub(super) fn finish_stopped_collection_trace_with_fragments(
        &self,
        lease: Option<&SchedulerTermLease>,
        roots: &[ExecutionWord],
        source: LiveB5Source<'_>,
        trace: &mut PreparedB5CollectionTrace,
        young_capacity_floor: usize,
        released_area: Option<&ResidentLiteralArea>,
        fragments: &dyn RegionSetRetainedFragmentSource,
        faults: &RelocationFaultSelector,
    ) -> Result<PreparedB5Collection, B5RelocationRejection> {
        self.finish_stopped_collection_trace_with_fragments_in_scratch(
            lease,
            roots,
            source,
            trace,
            young_capacity_floor,
            released_area,
            fragments,
            faults,
            &mut RegionSetGcScratch::default(),
        )
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "collection workspace is lent through the original transaction"
    )]
    pub(super) fn finish_stopped_collection_trace_with_fragments_in_scratch(
        &self,
        lease: Option<&SchedulerTermLease>,
        roots: &[ExecutionWord],
        source: LiveB5Source<'_>,
        trace: &mut PreparedB5CollectionTrace,
        young_capacity_floor: usize,
        released_area: Option<&ResidentLiteralArea>,
        fragments: &dyn RegionSetRetainedFragmentSource,
        faults: &RelocationFaultSelector,
        scratch: &mut RegionSetGcScratch,
    ) -> Result<PreparedB5Collection, B5RelocationRejection> {
        let generation = trace.generation;
        let descriptor = trace.descriptor;
        let mode = trace.mode;
        if generation != source.marker().generation() || descriptor != source.descriptor {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        faults.check(RelocationFaultPoint::AfterReachability)?;
        // A retained trace can reach this admitted terminal directly, without
        // a layout-selection callback first requesting its marked facts.
        if trace.marked_geometry.is_none() {
            self.marked_collection_facts_with_fragments(&source, trace, fragments)?;
        }
        let reachability = &trace.reachability;
        let excluded = trace.excluded;
        let traced_roots = roots;
        let mut collection = B5CollectionPlan::prepare(
            &source,
            reachability,
            &trace.retained_fragment_starts,
            &trace.retained_fragment_cold,
            traced_roots,
            mode,
            released_area,
            faults,
            scratch,
        )?;
        let replacement_descriptor =
            collection.replacement_descriptor(&source, young_capacity_floor)?;
        if collection.preserve_old && mode == B5CollectionMode::Minor {
            collection.retain_young = replacement_descriptor.young_capacity
                == source.descriptor.young_capacity
                && replacement_descriptor.young_len < replacement_descriptor.young_capacity;
            let prepared = Self::prepare_in_place_minor_collection(
                lease,
                &source,
                roots,
                trace,
                &collection,
                replacement_descriptor,
                fragments,
                faults,
                scratch,
            );
            scratch.recycle_minor_plan(collection);
            return prepared;
        }
        let expected_binary_vheap = collection.expected_binary_vheap(&source, reachability)?;
        let descriptor_for_layout = (replacement_descriptor != CanonicalDescriptor::default())
            .then_some(replacement_descriptor);
        let plan =
            B5LayoutPlan::prepare_descriptor(descriptor_for_layout, &collection.cold.record_kinds)?;

        let mut draft = begin_stopped_replacement(
            lease,
            &source,
            descriptor_for_layout,
            plan,
            faults,
            Some(&collection),
            None,
        )?;
        let mut work = B5RelocationWork::default();
        for direct in collection.direct_plans() {
            initialize_collected_direct_space(
                &mut draft,
                &source,
                direct,
                &collection,
                faults,
                &mut work,
            )?;
        }
        initialize_collected_literal_area_allocations(
            &mut draft,
            &source,
            &collection,
            faults,
            &mut work,
        )?;
        initialize_collected_direct_tails_and_starts(
            &mut draft,
            replacement_descriptor,
            &collection,
            faults,
        )?;
        let rewritten_all_roots = Self::rewrite_collection_roots(
            traced_roots,
            &source,
            draft.core(),
            Some(&collection),
            faults,
            &mut work,
            scratch,
        )?;
        initialize_relocated_descriptors(
            &mut draft,
            &source,
            Some(&collection),
            faults,
            &mut work,
        )?;
        initialize_collected_literal_area_descriptors(
            &mut draft,
            &source,
            &collection,
            faults,
            &mut work,
        )?;
        if collection.literal_release.is_some() {
            // Literal release can append a record before assigning its Old
            // age. Finalize membership after the complete descriptor batch.
            draft.core_mut().rebuild_young_cold_slots();
        }

        let old_objects = collection
            .direct_plans()
            .filter(|plan| plan.destination_space == DirectSpace::Old)
            .try_fold(0_usize, |count, plan| count.checked_add(plan.live_objects))
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        let literal_old_objects = collection
            .literal_area_forwarding
            .iter()
            .filter(|entry| {
                matches!(
                    entry.destination(),
                    LiteralAreaDestination::Direct {
                        space: DirectSpace::Old,
                        ..
                    }
                )
            })
            .count();
        draft.core_mut().old_direct_object_count = old_objects
            .checked_add(literal_old_objects)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        draft.validate_before_publication(descriptor_for_layout)?;
        faults.check(RelocationFaultPoint::BeforeCandidateValidation)?;
        let candidate_stock = if collection.literal_release.is_none() {
            Some(collection_stock_with_retained_fragments(
                &source,
                trace
                    .marked_geometry
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                mode,
                &trace.retained_fragment_starts,
                &trace.retained_fragment_cold,
                trace.reachability.minor_cold.as_ref(),
            )?)
        } else {
            None
        };
        let candidate = match candidate_stock {
            Some(stock) => draft.publish_with_heap_word_stock(stock),
            None => draft.publish()?,
        };
        let retained_fragment_spans = prepare_retained_fragment_remaps(
            &source,
            candidate
                .core
                .as_deref()
                .expect("published candidate")
                .marker
                .generation(),
            candidate
                .core
                .as_deref()
                .expect("published candidate")
                .layout_generation,
            &collection,
            fragments,
        )?;
        #[cfg(any(test, debug_assertions))]
        {
            // The checked forwarding writers and marked stock establish the
            // production candidate. Independently reconstruct it as a debug
            // oracle without charging a second graph traversal in release.
            let candidate_source = LiveB5Source::open(&candidate)?;
            let mut candidate_reachability =
                trace_b5_collection_reachability(&candidate_source, &rewritten_all_roots, mode)?;
            let _ = extend_retained_fragment_reachability(
                &candidate_source,
                &mut candidate_reachability,
                &retained_fragment_spans,
            )?;
            if !candidate_reachability.is_complete(&candidate_source)?
                || candidate_reachability.binary_vheap != expected_binary_vheap
            {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
        }
        faults.check(RelocationFaultPoint::AfterCandidateValidation)?;
        // The writer receives exactly the complete caller roots.
        let rewritten_roots = rewritten_all_roots;
        faults.check(RelocationFaultPoint::BeforeSwap)?;

        #[cfg(feature = "test-observability")]
        if let Some(kind) = crate::collection_allocation_observation::active_kind() {
            crate::collection_allocation_observation::record(crate::collection_allocation_observation::CollectionAllocationSnapshot {
                kind,
                phase: crate::collection_allocation_observation::CollectionAllocationPhase::Prepared,
                source_bytes: self.requested_bytes().expect("qualified source retains its layout"),
                candidate_bytes: candidate.requested_bytes().expect("validated candidate retains its layout"),
            });
        }
        Ok(PreparedB5Collection {
            candidate: PreparedB5CollectionCandidate::Replacement(candidate),
            roots: rewritten_roots,
            report: B5CollectionReport {
                previous: source.descriptor,
                replacement: replacement_descriptor,
                reachable_young_objects: collection.young_survivors.live_objects
                    + collection.young_allocations.live_objects
                    + collection
                        .retained_fragments
                        .as_ref()
                        .map_or(0, |plan| plan.live_objects),
                reachable_young_words: collection.young_survivors.live_words
                    + collection.young_allocations.live_words
                    + collection
                        .retained_fragments
                        .as_ref()
                        .map_or(0, |plan| plan.live_words),
                reachable_old_objects: collection.old.live_objects,
                reachable_old_words: collection.old.live_words,
                reachable_descriptors: collection
                    .cold
                    .record_kinds
                    .iter()
                    .filter(|kind| **kind != DescriptorRecordKind::Vacant)
                    .count(),
                roots_rewritten: roots.len(),
                interior_words_rewritten: work.interior_words_rewritten,
                direct_references_rewritten: work.direct_references_rewritten,
                cold_references_rewritten: work.cold_references_validated,
                region_set_allocations_live_before_swap: 2,
                binary_vheap: expected_binary_vheap,
                young_binary_policy_words: policy_words_after(
                    mode,
                    reachability.binary_policy_charge,
                    reachability.young_binary_policy_survivors,
                    reachability.binary_policy_credit,
                )?
                .0,
                promoted_binary_policy_words: if mode == B5CollectionMode::Minor {
                    reachability.young_binary_policy_survivors
                } else {
                    0
                },
                promoted_heap_words: if mode == B5CollectionMode::Minor {
                    trace
                        .marked_geometry
                        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?
                        .ordinary_heap_words
                        .young_survivor_words
                } else {
                    0
                },
                promoted_binary_words: if mode == B5CollectionMode::Minor {
                    reachability.young_binary_survivors.young_words
                } else {
                    0
                },
                excluded,
            },
            retirement: source.retirement_plan(),
            retained_fragment_spans,
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "collection root staging keeps the original checked rewrite authorities"
    )]
    fn rewrite_collection_roots(
        roots: &[ExecutionWord],
        source: &LiveB5Source<'_>,
        destination: &RegionSetCore,
        collection: Option<&B5CollectionPlan>,
        faults: &RelocationFaultSelector,
        work: &mut B5RelocationWork,
        scratch: &mut RegionSetGcScratch,
    ) -> Result<Vec<ExecutionWord>, B5RelocationRejection> {
        faults.check(RelocationFaultPoint::BeforeRootAllocation)?;
        let mut rewritten = scratch
            .roots_out
            .take(&mut scratch.retained_bytes, Vec::new);
        reserve_gc_buffer(&mut rewritten, roots.len())
            .map_err(|_| B5RelocationRejection::RootAllocationFailure)?;
        rewrite_root_words(
            roots,
            source,
            destination,
            collection,
            faults,
            work,
            &mut rewritten,
        )?;
        Ok(rewritten)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Minor preparation binds the exact source, roots, retained carriers, and fault control"
    )]
    fn prepare_in_place_minor_collection(
        lease: Option<&SchedulerTermLease>,
        source: &LiveB5Source<'_>,
        roots: &[ExecutionWord],
        trace: &mut PreparedB5CollectionTrace,
        collection: &B5CollectionPlan,
        replacement: CanonicalDescriptor,
        fragments: &dyn RegionSetRetainedFragmentSource,
        faults: &RelocationFaultSelector,
        scratch: &mut RegionSetGcScratch,
    ) -> Result<PreparedB5Collection, B5RelocationRejection> {
        debug_assert!(collection.preserve_old);
        debug_assert_eq!(collection.mode, B5CollectionMode::Minor);
        debug_assert_eq!(replacement.cold_len, source.descriptor.cold_len);
        debug_assert!(
            replacement.old_capacity == source.descriptor.old_capacity
                || source.descriptor.old_capacity == 0
        );
        let expected_binary_vheap =
            collection.expected_binary_vheap(source, &trace.reachability)?;

        let young_len = collection.destination_live_words(DirectSpace::Young)?;
        if collection.retain_young && young_len > source.descriptor.young_len {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let promoted_words_len = collection.young_survivors.live_words;
        let candidate_old_capacity = if replacement.old_capacity == source.descriptor.old_capacity {
            0
        } else {
            replacement.old_capacity
        };
        let candidate_descriptor = CanonicalDescriptor {
            young_len,
            young_fragment_words: collection.young_allocations.fragment_words
                + collection
                    .retained_fragments
                    .as_ref()
                    .map_or(0, |plan| plan.fragment_words),
            young_survivor_words: replacement.young_survivor_words,
            young_capacity: if collection.retain_young {
                young_len
            } else {
                replacement.young_capacity
            },
            old_capacity: candidate_old_capacity,
            old_len: 0,
            cold_len: 0,
            cold_capacity: 0,
        };
        let mut draft = if collection.retain_young && candidate_old_capacity == 0 {
            faults.check(RelocationFaultPoint::BeforeAllocation)?;
            let marker = match lease {
                Some(lease) => source.marker().next_for_stopped_relocation(lease),
                #[cfg(test)]
                None => source.marker().next_for_stopped_relocation_for_test(),
                #[cfg(not(test))]
                None => unreachable!("production collection retains a scheduler lease"),
            }
            .map_err(B5BuildRejection::TermDomain)?;
            let young = scratch.prepare_young(young_len)?;
            let layout_generation = source
                .core
                .layout_generation
                .checked_add(1)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            faults.check(RelocationFaultPoint::AfterHeader)?;
            faults.check(RelocationFaultPoint::AfterDescriptor)?;
            MinorCollectionDraft::Retained(RetainedYoungCollectionDraft {
                young,
                marker,
                layout_generation,
                heap_word_stock: RegionSetHeapWordObservation::default(),
                physical_binary_stock: B5BinaryVHeapScan::default(),
                old_direct_object_count: 0,
            })
        } else {
            let plan = B5LayoutPlan::prepare_descriptor(Some(candidate_descriptor), &[])?;
            MinorCollectionDraft::Growing(begin_stopped_replacement(
                lease,
                source,
                Some(candidate_descriptor),
                plan,
                faults,
                Some(collection),
                None,
            )?)
        };
        let mut work = B5RelocationWork::default();
        draft.initialize_direct(
            source,
            &collection.young_allocations,
            collection,
            faults,
            &mut work,
        )?;
        for (index, start) in collection
            .young_allocations
            .destination_starts
            .iter()
            .copied()
            .enumerate()
        {
            draft.young_mut().set_start(
                collection.young_allocations.destination_offset + index,
                start,
            )?;
        }
        if let Some(retained) = collection.retained_fragments.as_ref() {
            draft.initialize_direct(source, retained, collection, faults, &mut work)?;
            for (index, start) in retained.destination_starts.iter().copied().enumerate() {
                draft
                    .young_mut()
                    .set_start(retained.destination_offset + index, start)?;
            }
        }

        let mut promoted_words = scratch
            .promoted_words
            .take(&mut scratch.retained_bytes, Vec::new);
        reserve_gc_buffer(&mut promoted_words, promoted_words_len)?;
        promoted_words.resize_with(promoted_words_len, ObjectStorageWord::uninitialized);
        Self::rewrite_collected_direct_words(
            source,
            &collection.young_survivors,
            collection,
            draft.destination_core(source),
            faults,
            &mut work,
            |destination_index, words| {
                let local_index = destination_index
                    .checked_sub(source.descriptor.old_len)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                let end = local_index
                    .checked_add(words.len())
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                promoted_words
                    .get_mut(local_index..end)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?
                    .copy_from_slice(words);
                Ok(())
            },
        )?;
        let mut promoted_starts = scratch
            .promoted_starts
            .take(&mut scratch.retained_bytes, Vec::new);
        reserve_gc_buffer(
            &mut promoted_starts,
            collection.young_survivors.destination_starts.len(),
        )?;
        promoted_starts.extend_from_slice(&collection.young_survivors.destination_starts);

        let PreparedB5MinorColdPatches {
            word_patches: cold_word_patches,
            slot_updates,
            dead_slots,
        } = Self::prepare_in_place_minor_cold_patches(
            source,
            draft.destination_core(source),
            collection,
            faults,
            &mut work,
            scratch,
        )?;
        let free_slots_needed = source
            .core
            .free_cold_slots
            .len()
            .checked_add(dead_slots.len())
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        if free_slots_needed > source.core.free_cold_slots.capacity() {
            return Err(B5ProjectionRejection::AllocationExtentMismatch.into());
        }
        let rewritten_roots = Self::rewrite_collection_roots(
            roots,
            source,
            draft.destination_core(source),
            Some(collection),
            faults,
            &mut work,
            scratch,
        )?;

        faults.check(RelocationFaultPoint::BeforeCandidateValidation)?;
        match &draft {
            MinorCollectionDraft::Growing(draft) => {
                draft.validate_before_publication(Some(candidate_descriptor))?;
            }
            MinorCollectionDraft::Retained(stage) => {
                validate_canonical_descriptor_for_build(candidate_descriptor)?;
                if stage.young.words.len() != candidate_descriptor.young_capacity
                    || stage.young.starts.len()
                        != packed_start_bytes(candidate_descriptor.young_capacity)?
                {
                    return Err(B5BuildRejection::InvalidAllocationLayout.into());
                }
            }
        }
        // The preserved Old prefix and prepared index-preserving map cover
        // its retained Young edges without another whole-owner graph trace.
        faults.check(RelocationFaultPoint::AfterCandidateValidation)?;
        let candidate_stock = collection_stock_with_retained_fragments(
            source,
            trace
                .marked_geometry
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
            B5CollectionMode::Minor,
            &trace.retained_fragment_starts,
            &trace.retained_fragment_cold,
            trace.reachability.minor_cold.as_ref(),
        )?;
        let old_objects = source
            .core
            .old_direct_object_count
            .checked_add(collection.young_survivors.live_objects)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        let (destination, generation, layout_generation, owner_count) = match draft {
            MinorCollectionDraft::Growing(mut draft) => {
                draft.core_mut().physical_binary_stock = expected_binary_vheap;
                draft.core_mut().old_direct_object_count = old_objects;
                let generation = draft.core().marker.generation();
                let layout = draft.core().layout_generation;
                (
                    PreparedB5MinorDestination::Growing(
                        draft.publish_with_heap_word_stock(candidate_stock),
                    ),
                    generation,
                    layout,
                    2,
                )
            }
            MinorCollectionDraft::Retained(mut stage) => {
                stage.heap_word_stock = candidate_stock;
                stage.physical_binary_stock = expected_binary_vheap;
                stage.old_direct_object_count = old_objects;
                let generation = stage.marker.generation();
                let layout = stage.layout_generation;
                (
                    PreparedB5MinorDestination::Retained(stage),
                    generation,
                    layout,
                    1,
                )
            }
        };
        let retained_fragment_spans = prepare_retained_fragment_remaps(
            source,
            generation,
            layout_generation,
            collection,
            fragments,
        )?;
        faults.check(RelocationFaultPoint::BeforeSwap)?;

        let dead_slot_count = dead_slots.len();
        let minor = PreparedB5Minor {
            descriptor: replacement,
            retained_young: collection.retain_young.then_some((
                source.descriptor.young_capacity,
                source.descriptor.young_len,
            )),
            promoted_words,
            promoted_starts,
            cold_word_patches,
            slot_updates,
            dead_slots,
        };
        let candidate = match destination {
            PreparedB5MinorDestination::Growing(candidate) => {
                PreparedB5CollectionCandidate::GrowingMinor { candidate, minor }
            }
            PreparedB5MinorDestination::Retained(destination) => {
                PreparedB5CollectionCandidate::RetainedMinor { destination, minor }
            }
        };
        Ok(PreparedB5Collection {
            candidate,
            roots: rewritten_roots,
            report: B5CollectionReport {
                previous: source.descriptor,
                replacement,
                reachable_young_objects: collection.young_survivors.live_objects
                    + collection.young_allocations.live_objects
                    + collection
                        .retained_fragments
                        .as_ref()
                        .map_or(0, |plan| plan.live_objects),
                reachable_young_words: collection.young_survivors.live_words
                    + collection.young_allocations.live_words
                    + collection
                        .retained_fragments
                        .as_ref()
                        .map_or(0, |plan| plan.live_words),
                reachable_old_objects: collection.old.live_objects,
                reachable_old_words: collection.old.live_words,
                reachable_descriptors: source
                    .core
                    .cold_occupied
                    .checked_sub(dead_slot_count)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                roots_rewritten: roots.len(),
                interior_words_rewritten: work.interior_words_rewritten,
                direct_references_rewritten: work.direct_references_rewritten,
                cold_references_rewritten: work.cold_references_validated,
                region_set_allocations_live_before_swap: owner_count,
                binary_vheap: expected_binary_vheap,
                young_binary_policy_words: policy_words_after(
                    B5CollectionMode::Minor,
                    trace.reachability.binary_policy_charge,
                    trace.reachability.young_binary_policy_survivors,
                    [0, 0],
                )?
                .0,
                promoted_binary_policy_words: trace.reachability.young_binary_policy_survivors,
                promoted_heap_words: trace
                    .marked_geometry
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?
                    .ordinary_heap_words
                    .young_survivor_words,
                promoted_binary_words: trace.reachability.young_binary_survivors.young_words,
                excluded: trace.excluded,
            },
            retirement: source.retirement_plan(),
            retained_fragment_spans,
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the Minor writer retains source, plans, destination and fault boundaries"
    )]
    fn rewrite_collected_direct_words(
        source: &LiveB5Source<'_>,
        direct: &DirectCollectionPlan,
        collection: &B5CollectionPlan,
        destination: &RegionSetCore,
        faults: &RelocationFaultSelector,
        work: &mut B5RelocationWork,
        mut write: impl FnMut(usize, &[ObjectStorageWord]) -> Result<(), B5RelocationRejection>,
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
                let mut destination = destination;
                let next_source_index = rewrite_direct_map_allocation_fields(
                    source,
                    &view,
                    destination_index,
                    &mut destination,
                    |field, destination, work| {
                        if direct.destination_space == DirectSpace::Old {
                            validate_minor_promoted_map_field(source, collection, field)?;
                        }
                        rewrite_collected_direct_map_field(
                            source,
                            field,
                            destination,
                            collection,
                            work,
                        )
                    },
                    |_, index, word| {
                        write(index, core::slice::from_ref(&word))?;
                        faults.check(match direct.destination_space {
                            DirectSpace::Young => RelocationFaultPoint::AfterYoungWord(index + 1),
                            DirectSpace::Old => RelocationFaultPoint::AfterOldWord(index + 1),
                        })
                    },
                    work,
                )?;
                if next_source_index != map_end {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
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
                        if direct.destination_space == DirectSpace::Old {
                            validate_minor_promoted_value(source, collection, child, location)?;
                        }
                        let rewritten = source.rewrite_collected_execution_word(
                            child,
                            location,
                            destination,
                            collection,
                            work,
                        )?;
                        write(
                            destination_index,
                            core::slice::from_ref(&ObjectStorageWord::execution(rewritten)),
                        )?;
                        destination_index += 1;
                        work.interior_words_rewritten = work
                            .interior_words_rewritten
                            .checked_add(1)
                            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                        faults.check(match direct.destination_space {
                            DirectSpace::Young => {
                                RelocationFaultPoint::AfterYoungWord(destination_index)
                            }
                            DirectSpace::Old => {
                                RelocationFaultPoint::AfterOldWord(destination_index)
                            }
                        })?;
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
                        B5FamilyAdmission::DirectBigInt => {
                            source.direct_bigint_view(space, source_index, header)?;
                            None
                        }
                        B5FamilyAdmission::DirectFloat => {
                            source.direct_float_bits(space, source_index, header)?;
                            None
                        }
                        B5FamilyAdmission::DirectRef => {
                            source.direct_ref_payload(space, source_index, header)?;
                            None
                        }
                        B5FamilyAdmission::DirectTuple
                        | B5FamilyAdmission::DirectFlatMap
                        | B5FamilyAdmission::DirectHamt => None,
                        B5FamilyAdmission::DirectBinaryWindow => {
                            Some(source.validate_collection_binary_window(
                                space,
                                source_index,
                                header,
                                collection.mode == B5CollectionMode::Minor,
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
                    if direct.destination_space == DirectSpace::Old
                        && let Some(CollectionBinaryWindow::Projected(ValidatedBinaryWindow {
                            lease: Some(lease),
                            ..
                        })) = binary
                        && collection.relocated_age(lease.slot_index, lease.age)
                            != HeapObjectAge::Old
                    {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                    write(destination_index, core::slice::from_ref(&stored))?;
                    destination_index += 1;
                    faults.check(match direct.destination_space {
                        DirectSpace::Young => {
                            RelocationFaultPoint::AfterYoungWord(destination_index)
                        }
                        DirectSpace::Old => RelocationFaultPoint::AfterOldWord(destination_index),
                    })?;
                    // These validated leaves contain raw payloads, never child words.
                    // Armed faults retain every original word checkpoint below.
                    if matches!(
                        family,
                        TermFamily::BigInt | TermFamily::Float | TermFamily::Ref
                    ) && !faults.has_any_fault()
                    {
                        let payload = owner_read::direct_live_words(source.core, space)
                            .and_then(|words| words.get(source_index + 1..end))
                            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                        write(destination_index, payload)?;
                        destination_index = destination_index
                            .checked_add(payload.len())
                            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                        work.interior_words_rewritten = work
                            .interior_words_rewritten
                            .checked_add(payload.len())
                            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                        continue;
                    }
                    for field_index in source_index + 1..end {
                        let rewritten_word = if let Some(window) = binary {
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
                        } else if matches!(
                            family,
                            TermFamily::BigInt | TermFamily::Float | TermFamily::Ref
                        ) || (family == TermFamily::FlatMap
                            && field_index == source_index + 1)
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
                            if direct.destination_space == DirectSpace::Old {
                                validate_minor_promoted_value(source, collection, child, location)?;
                            }
                            ObjectStorageWord::execution(source.rewrite_collected_execution_word(
                                child,
                                location,
                                destination,
                                collection,
                                work,
                            )?)
                        };
                        write(destination_index, core::slice::from_ref(&rewritten_word))?;
                        destination_index += 1;
                        work.interior_words_rewritten = work
                            .interior_words_rewritten
                            .checked_add(1)
                            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                        faults.check(match direct.destination_space {
                            DirectSpace::Young => {
                                RelocationFaultPoint::AfterYoungWord(destination_index)
                            }
                            DirectSpace::Old => {
                                RelocationFaultPoint::AfterOldWord(destination_index)
                            }
                        })?;
                    }
                    if matches!(
                        binary,
                        Some(CollectionBinaryWindow::Projected(ValidatedBinaryWindow {
                            lease: Some(_),
                            ..
                        }))
                    ) {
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

    fn prepare_in_place_minor_cold_patches(
        source: &LiveB5Source<'_>,
        destination_base: &RegionSetCore,
        collection: &B5CollectionPlan,
        faults: &RelocationFaultSelector,
        work: &mut B5RelocationWork,
        scratch: &mut RegionSetGcScratch,
    ) -> Result<PreparedB5MinorColdPatches, B5RelocationRejection> {
        let mut cold_word_patches = scratch
            .cold_word_patches
            .take(&mut scratch.retained_bytes, Vec::new);
        let mut slot_updates = scratch
            .slot_updates
            .take(&mut scratch.retained_bytes, Vec::new);
        let mut dead_slots = scratch
            .dead_slots
            .take(&mut scratch.retained_bytes, Vec::new);
        reserve_gc_buffer(&mut dead_slots, source.core.young_cold_slots.len())?;
        let mut prepare_slot = |index: usize| -> Result<(), B5RelocationRejection> {
            let entry = collection
                .cold
                .minor
                .as_ref()
                .and_then(|entries| entries.get(&index))
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            let mapped = entry.destination;
            let (slot, plan, record) = source.record_pointer(index)?;
            if mapped == COLLECTION_UNMAPPED {
                let generation = entry.generation;
                dead_slots.push((index, generation));
                return Ok(());
            }
            if mapped != index || plan.kind == DescriptorRecordKind::Vacant {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let one_based_slot = NonZeroU32::new(
                u32::try_from(index + 1).map_err(|_| B5ProjectionRejection::SlotOutOfBounds)?,
            )
            .ok_or(B5ProjectionRejection::SlotOutOfBounds)?;
            let mut rewrite_child = |child: usize, word: ExecutionWord| {
                let location = RelocationWordLocation::DescriptorChild {
                    one_based_slot,
                    index: child,
                };
                if collection.relocated_age(index, slot.age) == HeapObjectAge::Old {
                    validate_minor_promoted_value(source, collection, word, location)?;
                }
                let rewritten = source.rewrite_collected_execution_word(
                    word,
                    location,
                    destination_base,
                    collection,
                    work,
                )?;
                if rewritten != word {
                    grow_gc_buffer(&mut cold_word_patches)?;
                    cold_word_patches.push(PreparedB5MinorColdWordPatch {
                        slot: index,
                        child,
                        word: rewritten,
                    });
                }
                work.interior_words_rewritten = work
                    .interior_words_rewritten
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                faults.check(RelocationFaultPoint::AfterDescriptorChildRewrite {
                    one_based_slot: one_based_slot.get() as usize,
                    completed: child + 1,
                })
            };
            let mut binary_generation = None;
            match plan.kind {
                DescriptorRecordKind::Vacant => unreachable!("vacant slots are not retained"),
                DescriptorRecordKind::ResidentRef
                | DescriptorRecordKind::ResidentPort
                | DescriptorRecordKind::ResidentResource
                | DescriptorRecordKind::ResidentPid => {}
                DescriptorRecordKind::ResidentLiteralArea => {
                    let _ = record.literal_area();
                }
                DescriptorRecordKind::ResidentMagicRef => {
                    record
                        .magic_ref()
                        .validate_marker(source.marker())
                        .map_err(DescriptorPayloadRejection::MagicRef)?;
                }
                DescriptorRecordKind::ResidentFun => {
                    let descriptor = record.fun();
                    descriptor.validate_marker(source.marker())?;
                    for (child, word) in descriptor.children.slots.iter().copied().enumerate() {
                        rewrite_child(child, word)?;
                    }
                }
                DescriptorRecordKind::ResidentBinaryLease => {
                    record.binary_lease().validate_process_ownership()?;
                    binary_generation =
                        Some(collection.relocated_binary_generation(index, slot.age));
                }
                DescriptorRecordKind::ResidentMatchContext => {
                    let descriptor = record.match_context();
                    descriptor
                        .validate_cursor()
                        .map_err(DescriptorPayloadRejection::MatchContext)?;
                    source.validate_match_context_source(
                        descriptor,
                        RelocationWordLocation::DescriptorChild {
                            one_based_slot,
                            index: 0,
                        },
                    )?;
                    rewrite_child(0, descriptor.source)?;
                }
                DescriptorRecordKind::ResidentNativeRecord => {
                    let descriptor = record.native_record();
                    descriptor.validate()?;
                    for (child, word) in descriptor.children.slots.iter().copied().enumerate() {
                        rewrite_child(child, word)?;
                    }
                }
            }
            let age = collection.relocated_age(index, slot.age);
            let placement = collection.relocated_placement(index, slot.placement);
            let binary_generation_changed = match (record, binary_generation) {
                (record, Some(generation))
                    if record.kind() == DescriptorRecordKind::ResidentBinaryLease =>
                {
                    let lease = record.binary_lease();
                    lease.generation() != generation
                        || lease.policy_credited_words() != lease.policy_charge_words()
                }
                (_, None) => false,
                _ => unreachable!("binary generation updates retain a binary-bearing record"),
            };
            let settle_magic = matches!(record, ColdRecord::MagicRef(magic) if !magic.get().policy_settled)
                && collection.retained_cold_mark(index) == 0;
            if age != slot.age
                || placement != slot.placement
                || binary_generation_changed
                || settle_magic
            {
                grow_gc_buffer(&mut slot_updates)?;
                slot_updates.push(PreparedB5MinorSlotUpdate {
                    slot: index,
                    age,
                    placement,
                    binary_generation,
                    settle_magic,
                });
            }
            Ok(())
        };

        for &raw_index in &source.core.young_cold_slots {
            prepare_slot(raw_index as usize)?;
        }
        Ok(PreparedB5MinorColdPatches {
            word_patches: cold_word_patches,
            slot_updates,
            dead_slots,
        })
    }

    /// Record scalar physical backing at an owning collection checkpoint.
    /// Ordinary builds omit this diagnostic method and all calls.
    ///
    /// # Panics
    /// Panics if an admitted live B5 owner has lost its physical layout.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn record_collection_allocation_phase(
        &self,
        kind: RegionSetCollectionKind,
        phase: crate::collection_allocation_observation::CollectionAllocationPhase,
    ) {
        let bytes = self
            .requested_bytes()
            .expect("collection owner retains its physical layout");
        let retired = matches!(
            phase,
            crate::collection_allocation_observation::CollectionAllocationPhase::Retired
                | crate::collection_allocation_observation::CollectionAllocationPhase::Settled
        );
        crate::collection_allocation_observation::record(
            crate::collection_allocation_observation::CollectionAllocationSnapshot {
                kind,
                phase,
                source_bytes: if retired { 0 } else { bytes },
                candidate_bytes: if retired { bytes } else { 0 },
            },
        );
    }

    /// Exact requested extents of this owner's published physical backing.
    ///
    /// Excludes external manifests, borrowed literal owners and unpublished
    /// transaction candidates. This is not allocator usable size.
    ///
    /// # Panics
    /// Panics if the original published core geometry cannot be qualified.
    #[doc(hidden)]
    #[must_use]
    pub fn published_backing_requested_bytes(&self) -> usize {
        self.requested_bytes()
            .expect("the published heap retains its qualified physical layout")
    }

    pub(super) fn requested_bytes(&self) -> Result<usize, B5ProjectionRejection> {
        Ok(self.live_header()?.requested_bytes())
    }

    pub(super) fn is_empty(&self) -> Result<bool, B5ProjectionRejection> {
        Ok(self.live_header()?.descriptor == CanonicalDescriptor::default())
    }
}

pub(super) fn trace_b5_reachability(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
) -> Result<B5Reachability, B5RelocationRejection> {
    trace_b5_reachability_charging_descriptor_suffix(source, roots, 0)
}

pub(super) fn trace_b5_reachability_charging_descriptor_suffix(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    first_charged_descriptor: usize,
) -> Result<B5Reachability, B5RelocationRejection> {
    trace_b5_reachability_inner(source, roots, first_charged_descriptor, None)
}

fn trace_b5_collection_reachability(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    mode: B5CollectionMode,
) -> Result<B5Reachability, B5RelocationRejection> {
    trace_b5_collection_reachability_in_scratch(
        source,
        roots,
        mode,
        &mut RegionSetGcScratch::default(),
    )
}

fn trace_b5_collection_reachability_in_scratch(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    mode: B5CollectionMode,
    scratch: &mut RegionSetGcScratch,
) -> Result<B5Reachability, B5RelocationRejection> {
    if mode == B5CollectionMode::Minor {
        let (mut marks, mut pending, bound) =
            new_young_reachability_trace(source, roots.len(), scratch)?;
        let mut cursor = 0;
        extend_b5_reachability(
            source,
            &mut marks,
            &mut pending,
            &mut cursor,
            bound,
            roots
                .iter()
                .copied()
                .enumerate()
                .map(|(index, word)| (word, RelocationWordLocation::Root(index))),
        )?;
        scratch
            .pending
            .recycle(&mut scratch.retained_bytes, pending);
        return Ok(marks);
    }
    trace_b5_reachability_inner(source, roots, 0, None)
}

// Existing retained-cold marks distinguish the one opaque support record from
// ordinary Fresh Fragment allocations; they do not add an owning inventory.
pub(super) const RETAINED_LITERAL_AREA_BINDING: u8 = 2;

/// Add the entire attached allocation cohort after original root attribution
/// and max-heap admission. The receipt, not payload reachability, selects
/// physical hfrag allocations; their child edges use the collector's existing
/// public and private tracing paths.
fn extend_retained_fragment_reachability(
    source: &LiveB5Source<'_>,
    reachability: &mut B5Reachability,
    fragments: &dyn RegionSetRetainedFragmentSource,
) -> Result<(Vec<u8>, Vec<u8>), B5RelocationRejection> {
    let count = fragments.retained_fragment_count();
    if count == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut direct_marks = Vec::new();
    direct_marks
        .try_reserve_exact(source.descriptor.young_len)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    direct_marks.resize(source.descriptor.young_len, 0);
    let mut cold_marks = Vec::new();
    if !reachability.is_young_only() {
        cold_marks
            .try_reserve_exact(source.descriptor.cold_len)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        cold_marks.resize(source.descriptor.cold_len, 0);
    }
    let mut public_roots = Vec::new();
    let mut private_roots = Vec::new();
    let mut cold_roots = Vec::new();
    for ordinal in 0..count {
        let fragment = fragments
            .retained_fragment_span(ordinal)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        literal_area_scan::visit_fragment_allocations(
            source,
            fragment,
            |error| error,
            |allocation| {
                match allocation {
                    literal_area_scan::FragmentAllocation::Direct {
                        start, metadata, ..
                    } => {
                        if start < source.descriptor.young_survivor_words
                            || core::mem::replace(&mut direct_marks[start], 1) != 0
                        {
                            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                        }
                        if metadata.private_map_allocation {
                            private_roots
                                .try_reserve(1)
                                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                            private_roots.push((DirectSpace::Young, start));
                        } else {
                            public_roots
                                .try_reserve(1)
                                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                            public_roots.push((
                                source.direct_root_word(DirectSpace::Young, start)?,
                                RelocationWordLocation::Direct {
                                    space: DirectSpace::Young,
                                    index: start,
                                },
                            ));
                        }
                    }
                    literal_area_scan::FragmentAllocation::Cold { index, record } => {
                        let retained_mark = if matches!(record, ColdRecord::LiteralArea(_)) {
                            RETAINED_LITERAL_AREA_BINDING
                        } else {
                            1
                        };
                        let duplicate = if let Some(young) = reachability.minor_cold.as_mut() {
                            young
                                .retained
                                .try_reserve(1)
                                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                            young.retained.insert(index, retained_mark).is_some()
                        } else {
                            core::mem::replace(&mut cold_marks[index], retained_mark) != 0
                        };
                        if duplicate {
                            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                        }
                        if matches!(record, ColdRecord::LiteralArea(_)) {
                            // A Flat merge may co-age this same opaque binding
                            // while its original message still owns the receipt.
                            // Age this opaque support record like ordinary heap
                            // storage, without entering its immutable payload or
                            // reclassifying the original Fragment placement.
                            if !reachability.is_young_only()
                                || source.slot(index)?.age != HeapObjectAge::Old
                            {
                                *reachability.cold_mark_mut(index)? = 1;
                            }
                            return Ok(());
                        }
                        if source.slot(index)?.age != HeapObjectAge::Fresh {
                            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                        }
                        cold_roots
                            .try_reserve(1)
                            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                        cold_roots.push(index);
                    }
                }
                Ok(())
            },
        )?;
    }
    let root_bound = public_roots
        .len()
        .checked_add(private_roots.len())
        .and_then(|count| count.checked_add(cold_roots.len()))
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    let traversal_bound = if reachability.is_young_only() {
        young_trace_traversal_bound(source, root_bound)?
    } else {
        b5_trace_traversal_bound(source, root_bound)?
    };
    let allocator = capture_allocator();
    let mut pending = B5TraceQueue::new_in(allocator.clone());
    pending
        .try_reserve_exact(traversal_bound)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    let mut cursor = 0;
    extend_b5_reachability(
        source,
        reachability,
        &mut pending,
        &mut cursor,
        traversal_bound,
        public_roots,
    )?;
    extend_b5_private_map_roots(
        source,
        reachability,
        &mut pending,
        &mut cursor,
        traversal_bound,
        private_roots,
    )?;
    extend_cold_collection_roots(
        source,
        reachability,
        &mut pending,
        &mut cursor,
        traversal_bound,
        cold_roots,
        HeapObjectAge::Fresh,
        Some(HeapObjectPlacement::Fragment),
    )?;
    Ok((direct_marks, cold_marks))
}

fn seed_trace_retained_fragments(
    source: &LiveB5Source<'_>,
    trace: &mut PreparedB5CollectionTrace,
    fragments: &dyn RegionSetRetainedFragmentSource,
) -> Result<(), B5RelocationRejection> {
    if fragments.retained_fragment_count() == 0
        || !trace.retained_fragment_starts.is_empty()
        || !trace.retained_fragment_cold.is_empty()
        || trace
            .reachability
            .minor_cold
            .as_ref()
            .is_some_and(|young| !young.retained.is_empty())
    {
        return Ok(());
    }
    let (direct, cold) =
        extend_retained_fragment_reachability(source, &mut trace.reachability, fragments)?;
    adjust_retained_magic(source, &mut trace.reachability, fragments, 0)?;
    trace.retained_fragment_starts = direct;
    trace.retained_fragment_cold = cold;
    trace.marked_geometry = None;
    Ok(())
}

fn prepare_retained_fragment_remaps(
    source: &LiveB5Source<'_>,
    generation: RegionOwnerGeneration,
    layout_generation: u64,
    collection: &B5CollectionPlan,
    fragments: &dyn RegionSetRetainedFragmentSource,
) -> Result<Box<[RegionSetLiteralAreaFragmentSpan]>, B5RelocationRejection> {
    let count = fragments.retained_fragment_count();
    if count == 0 {
        return Ok(Box::new([]));
    }
    let mut spans = Vec::new();
    spans
        .try_reserve_exact(count)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    for index in 0..count {
        let original = fragments
            .retained_fragment_span(index)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        spans.push(original.prepare_collection_remap(
            source,
            generation,
            layout_generation,
            collection,
        )?);
    }
    finish_exact_box(spans, count).map_err(|_| B5RelocationRejection::TraversalAllocationFailure)
}

fn trace_b5_reachability_inner(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    first_charged_descriptor: usize,
    private_map_roots: Option<&[(DirectSpace, usize)]>,
) -> Result<B5Reachability, B5RelocationRejection> {
    let (mut reachability, mut pending, traversal_bound) =
        new_b5_reachability_trace(source, roots.len())?;
    reachability.binary_charge_descriptor_start = first_charged_descriptor;
    let mut cursor = 0;
    extend_b5_reachability(
        source,
        &mut reachability,
        &mut pending,
        &mut cursor,
        traversal_bound,
        roots
            .iter()
            .copied()
            .enumerate()
            .map(|(index, word)| (word, RelocationWordLocation::Root(index))),
    )?;
    if let Some(private_map_roots) = private_map_roots {
        extend_b5_private_map_roots(
            source,
            &mut reachability,
            &mut pending,
            &mut cursor,
            traversal_bound,
            private_map_roots.iter().copied(),
        )?;
    }
    Ok(reachability)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the shared traversal state and cold root qualification remain explicit"
)]
fn extend_cold_collection_roots(
    source: &LiveB5Source<'_>,
    reachability: &mut B5Reachability,
    pending: &mut B5TraceQueue,
    cursor: &mut usize,
    traversal_bound: usize,
    roots: impl IntoIterator<Item = usize>,
    age: HeapObjectAge,
    placement: Option<HeapObjectPlacement>,
) -> Result<(), B5RelocationRejection> {
    for index in roots {
        if reachability.cold_mark(index) != 0 {
            continue;
        }
        let Some(root) = source.cold_collection_root(index, age, placement)? else {
            continue;
        };
        match root {
            ImplicitOldColdRoot::Word(word) => extend_b5_reachability(
                source,
                reachability,
                pending,
                cursor,
                traversal_bound,
                [(word, RelocationWordLocation::Root(0))],
            )?,
            ImplicitOldColdRoot::BinaryLease(lease) => reachability.mark_binary_lease(lease)?,
            ImplicitOldColdRoot::LiteralArea => {
                *reachability.cold_mark_mut(index)? = 1;
            }
        }
    }
    Ok(())
}

fn new_b5_reachability_trace(
    source: &LiveB5Source<'_>,
    root_bound: usize,
) -> Result<PreparedB5ReachabilityTrace, B5RelocationRejection> {
    let traversal_bound = b5_trace_traversal_bound(source, root_bound)?;
    let allocator = capture_allocator();
    let mut pending = B5TraceQueue::new_in(allocator.clone());
    pending
        .try_reserve_exact(traversal_bound)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    let reachability = B5Reachability {
        young_object_starts: zeroed_trace_marks(source.descriptor.young_len, allocator.clone())?,
        old_object_starts: zeroed_trace_marks(source.descriptor.old_len, allocator.clone())?,
        descriptors: zeroed_trace_marks(source.descriptor.cold_len, allocator.clone())?,
        minor_cold: None,
        binary_charge_descriptor_start: 0,
        binary_vheap: B5BinaryVHeapScan::default(),
        young_binary_survivors: B5BinaryVHeapScan::default(),
        binary_policy_credit: [0; 2],
        binary_policy_charge: [0; 2],
        young_binary_policy_survivors: 0,
    };
    Ok((reachability, pending, traversal_bound))
}

fn new_young_reachability_trace(
    source: &LiveB5Source<'_>,
    root_bound: usize,
    scratch: &mut RegionSetGcScratch,
) -> Result<PreparedB5ReachabilityTrace, B5RelocationRejection> {
    let mut cold = YoungColdMarks {
        marks: scratch
            .cold_marks
            .take(&mut scratch.retained_bytes, smallvec::SmallVec::new),
        retained: HashMap::new(),
    };
    if source.core.young_cold_slots.len() > cold.marks.capacity() {
        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Other, || {
            cold.marks.try_reserve(source.core.young_cold_slots.len())
        })
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    }
    let mut traversal_bound = root_bound
        .checked_add(source.descriptor.young_len)
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    for &raw_index in &source.core.young_cold_slots {
        let index = raw_index as usize;
        let (slot, _, record) = source.record_pointer(index)?;
        if slot.age == HeapObjectAge::Old || record.is_vacant() {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        cold.marks.push((index, 0));
        let children = match record {
            ColdRecord::Fun(value) => value.children.len(),
            ColdRecord::NativeRecord(value) => value.children.len(),
            ColdRecord::MatchContext(_) => 1,
            _ => 0,
        };
        traversal_bound = traversal_bound
            .checked_add(children)
            .and_then(|n| n.checked_add(1))
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    }
    cold.marks.sort_unstable_by_key(|&(index, _)| index);
    if cold.marks.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let mut pending = scratch.pending.take(&mut scratch.retained_bytes, || {
        B5TraceQueue::new_in(gc_workspace_allocator())
    });
    let allocator = pending.allocator().clone();
    pending
        .try_reserve_exact(traversal_bound)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    let mut young_marks = scratch.young_marks.take(&mut scratch.retained_bytes, || {
        BuildVec::new_in(allocator.clone())
    });
    young_marks
        .try_reserve_exact(source.descriptor.young_len)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    young_marks.resize(source.descriptor.young_len, 0);
    Ok((
        B5Reachability {
            young_object_starts: young_marks,
            old_object_starts: BuildVec::new_in(allocator.clone()),
            descriptors: BuildVec::new_in(allocator),
            minor_cold: Some(cold),
            binary_charge_descriptor_start: 0,
            binary_vheap: B5BinaryVHeapScan::default(),
            young_binary_survivors: B5BinaryVHeapScan::default(),
            binary_policy_credit: [0; 2],
            binary_policy_charge: [0; 2],
            young_binary_policy_survivors: 0,
        },
        pending,
        traversal_bound,
    ))
}

fn enable_minor_cold_marks(
    source: &LiveB5Source<'_>,
    marks: &mut B5Reachability,
    retained: &[u8],
    fragments: &dyn RegionSetRetainedFragmentSource,
) -> Result<(), B5RelocationRejection> {
    if marks.minor_cold.is_some() {
        return Ok(());
    }
    let mut young = YoungColdMarks::default();
    young
        .marks
        .try_reserve(source.core.young_cold_slots.len())
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    for &index in &source.core.young_cold_slots {
        young
            .marks
            .push((index as usize, marks.descriptors[index as usize]));
    }
    for ordinal in 0..fragments.retained_fragment_count() {
        let span = fragments
            .retained_fragment_span(ordinal)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        young
            .retained
            .try_reserve(span.cold_loci().len())
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        for &(index, generation) in span.cold_loci() {
            if source.slot(index)?.generation != generation {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let mark = retained
                .get(index)
                .copied()
                .filter(|mark| *mark != 0)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            young.retained.insert(index, mark);
        }
    }
    young.marks.sort_unstable_by_key(|&(index, _)| index);
    if young.marks.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    marks.minor_cold = Some(young);
    Ok(())
}

fn young_trace_traversal_bound(
    source: &LiveB5Source<'_>,
    root_count: usize,
) -> Result<usize, B5RelocationRejection> {
    let mut bound = root_count
        .checked_add(source.descriptor.young_len)
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    for &index in &source.core.young_cold_slots {
        let (_, _, record) = source.record_pointer(index as usize)?;
        let children = match record {
            ColdRecord::Fun(value) => value.children.len(),
            ColdRecord::NativeRecord(value) => value.children.len(),
            ColdRecord::MatchContext(_) => 1,
            _ => 0,
        };
        bound = bound
            .checked_add(children)
            .and_then(|n| n.checked_add(1))
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    }
    Ok(bound)
}

/// Qualify the fast attribution domain from this unchanged owner and actual
/// carrier receipts. Placement tags and an attached count alone prove nothing.
fn has_young_fragment_envelope(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    selection: RegionSetCollectionRootSelection<'_>,
    fragments: &dyn RegionSetRetainedFragmentSource,
) -> Result<bool, B5RelocationRejection> {
    let RegionSetCollectionRootSelection::Placements(placements) = selection else {
        return Ok(false);
    };
    let attached = fragments.attached_fragment_count();
    if attached.is_none() && placements.contains(&RegionSetHeapRootPlacement::OnHeapFragment) {
        return Ok(false);
    }
    let count = attached.unwrap_or_else(|| fragments.retained_fragment_count());
    let span_at = |index| {
        if attached.is_some() {
            fragments.attached_fragment_span(index)
        } else {
            fragments.retained_fragment_span(index)
        }
    };
    let mut direct = Vec::new();
    direct
        .try_reserve_exact(source.descriptor.young_len)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    direct.resize(source.descriptor.young_len, 0_u8);
    let mut cold = HashSet::new();
    for ordinal in 0..count {
        let span = span_at(ordinal).ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        cold.try_reserve(span.cold_loci().len())
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        literal_area_scan::visit_fragment_allocations(
            source,
            span,
            |error| error,
            |allocation| {
                match allocation {
                    literal_area_scan::FragmentAllocation::Direct { start, .. } => {
                        direct[start] = 1;
                    }
                    literal_area_scan::FragmentAllocation::Cold { index, record } => {
                        let slot = source.slot(index)?;
                        if !matches!(record, ColdRecord::LiteralArea(_))
                            && slot.age != HeapObjectAge::Fresh
                        {
                            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                        }
                        cold.insert(index);
                    }
                }
                Ok(())
            },
        )?;
    }
    let member = |word: ExecutionWord,
                  location: RelocationWordLocation|
     -> Result<bool, B5RelocationRejection> {
        match word
            .decode()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
        {
            DecodedExecutionWord::Direct(reference) => {
                let coordinate = source.direct_allocation_coordinate(reference, location)?;
                Ok(coordinate.space == DirectSpace::Young
                    && direct[coordinate.index] != 0
                    && !coordinate.metadata.private_map_allocation)
            }
            DecodedExecutionWord::External(reference) => {
                let index = (reference.owner_slot() - 1) as usize;
                let (slot, plan, _) = source.record_pointer(index)?;
                if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
                    source.literal_area_binding(reference, location)?;
                    return Ok(true);
                }
                Ok(reference.kind() == ExternalKind::Boxed
                    && reference.word_offset() == 0
                    && slot.age == HeapObjectAge::Fresh
                    && slot.placement == HeapObjectPlacement::Fragment
                    && cold.contains(&index)
                    && !matches!(
                        plan.kind,
                        DescriptorRecordKind::Vacant | DescriptorRecordKind::ResidentBinaryLease
                    ))
            }
            _ => Ok(true),
        }
    };
    for (index, word) in roots.iter().copied().enumerate() {
        if placements[index] != RegionSetHeapRootPlacement::Ordinary
            && !member(word, RelocationWordLocation::Root(index))?
        {
            return Ok(false);
        }
    }
    let mut closed = true;
    for ordinal in 0..count {
        let span = span_at(ordinal).ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        literal_area_scan::visit_fragment_allocations(
            source,
            span,
            |error| error,
            |allocation| {
                match allocation {
                    literal_area_scan::FragmentAllocation::Direct {
                        start,
                        end,
                        metadata,
                    } => {
                        if metadata.shape == DirectStartShape::Boxed
                            && let Ok(ObjectStorageControl::Header(header)) =
                                source.word(DirectSpace::Young, start)?.decode_control()
                            && matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary)
                        {
                            match source.validate_collection_binary_window(
                                DirectSpace::Young,
                                start,
                                header,
                                true,
                            )? {
                                CollectionBinaryWindow::RetainedOld { .. } => {
                                    closed = false;
                                }
                                CollectionBinaryWindow::Projected(window) => {
                                    if let Some(lease) = window.lease {
                                        closed &= cold.contains(&lease.slot_index);
                                    }
                                }
                            }
                            return Ok(());
                        }
                        literal_area_scan::visit_direct_allocation_fields(
                            source,
                            DirectSpace::Young,
                            start,
                            end,
                            |field| {
                                match field {
                                    DirectMapAllocationField::PublicValue { location, value } => {
                                        closed &= member(value, location)?;
                                    }
                                    DirectMapAllocationField::PrivateMapLink {
                                        location,
                                        target,
                                    } => match target {
                                        DirectMapAllocationLink::Process {
                                            space, start, ..
                                        } => {
                                            closed &= space == DirectSpace::Young
                                                && direct.get(start).is_some_and(|mark| *mark != 0);
                                        }
                                        DirectMapAllocationLink::LiteralArea {
                                            reference,
                                            generation,
                                            kind,
                                        } => {
                                            let (slot, _) = source.literal_area_map_binding(
                                                reference, kind, location,
                                            )?;
                                            if slot.generation != generation {
                                                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                                            }
                                        }
                                    },
                                }
                                Ok(())
                            },
                        )?;
                    }
                    literal_area_scan::FragmentAllocation::Cold { index, record } => {
                        if matches!(record, ColdRecord::LiteralArea(_)) {
                            return Ok(());
                        }
                        RegionSetOwner::visit_unread_descriptor_fields(
                            source,
                            index,
                            |_, fields| {
                                for (child, &word) in fields.iter().enumerate() {
                                    let one_based_slot =
                                        NonZeroU32::new(u32::try_from(index + 1).map_err(
                                            |_| FragmentHeapCopyRejection::InvalidReference,
                                        )?)
                                        .unwrap();
                                    closed &= member(
                                        word,
                                        RelocationWordLocation::DescriptorChild {
                                            one_based_slot,
                                            index: child,
                                        },
                                    )
                                    .map_err(map_fragment_relocation_rejection)?;
                                }
                                Ok(())
                            },
                        )
                        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
                    }
                }
                Ok(())
            },
        )?;
    }
    Ok(closed)
}

#[derive(Default)]
pub(super) struct LiteralAreaForwarding {
    entries: Vec<LiteralAreaForwardingEntry>,
    binary_carriers: Vec<LiteralAreaBinaryCarrier>,
    cold_base: usize,
}

#[derive(Clone, Copy)]
struct LiteralAreaBinaryCarrier {
    root: ResolvedFragmentRoot,
    window: ExternalReference,
    slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiteralAreaAllocationKind {
    Map(DirectMapAllocationKind),
    Ordinary(FragmentObjectShape),
    // A leased context retains the original BinRef without an ordinary
    // SubBits shell. Its private Direct window carries only checked geometry.
    MatchContextBinary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiteralAreaDestination {
    LocalPid { id: u32, serial: u32 },
    Direct { space: DirectSpace, start: usize },
    Cold { slot: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LiteralAreaForwardingEntry {
    binding_slot: u32,
    generation: DescriptorSlotGeneration,
    word_offset: u64,
    kind: LiteralAreaAllocationKind,
    destination: LiteralAreaDestination,
    physical_words: usize,
}

impl LiteralAreaForwardingEntry {
    pub(super) const fn binding_slot(self) -> u32 {
        self.binding_slot
    }

    pub(super) const fn generation(self) -> DescriptorSlotGeneration {
        self.generation
    }

    pub(super) const fn word_offset(self) -> u64 {
        self.word_offset
    }

    pub(super) const fn kind(self) -> LiteralAreaAllocationKind {
        self.kind
    }

    pub(super) const fn destination(self) -> LiteralAreaDestination {
        self.destination
    }

    pub(super) const fn physical_words(self) -> usize {
        self.physical_words
    }
}

impl LiteralAreaForwarding {
    fn binary_carrier_slot(&self, root: ResolvedFragmentRoot) -> Option<usize> {
        self.binary_carriers
            .iter()
            .find(|entry| entry.root == root)
            .map(|entry| entry.slot)
    }

    fn next_cold_slot(&self) -> Result<usize, B5RelocationRejection> {
        self.entries
            .iter()
            .filter(|entry| matches!(entry.destination, LiteralAreaDestination::Cold { .. }))
            .count()
            .checked_add(self.cold_base)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn entry(&self, index: usize) -> Option<LiteralAreaForwardingEntry> {
        self.entries.get(index).copied()
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one forwarding entry keeps its source identity and destination coordinates explicit"
    )]
    pub(super) fn insert_direct(
        &mut self,
        binding_slot: u32,
        generation: DescriptorSlotGeneration,
        word_offset: u64,
        kind: LiteralAreaAllocationKind,
        physical_words: usize,
        destination_space: DirectSpace,
        destination_start: usize,
    ) -> Result<(), B5RelocationRejection> {
        if binding_slot == 0 {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        if physical_words == 0 {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        if self.entries.iter().any(|entry| {
            entry.word_offset == word_offset
                && entry.kind != kind
                && !matches!(
                    (entry.kind, kind),
                    (
                        LiteralAreaAllocationKind::MatchContextBinary,
                        LiteralAreaAllocationKind::Ordinary(
                            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                        )
                    ) | (
                        LiteralAreaAllocationKind::Ordinary(
                            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                        ),
                        LiteralAreaAllocationKind::MatchContextBinary
                    )
                )
        }) {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        if let Some(existing) = self
            .entries
            .iter()
            .find(|entry| entry.word_offset == word_offset && entry.kind == kind)
        {
            return if existing.destination
                == (LiteralAreaDestination::Direct {
                    space: destination_space,
                    start: destination_start,
                }) {
                Ok(())
            } else {
                Err(B5RelocationRejection::CandidateReachabilityMismatch)
            };
        }
        let destination_end = destination_start
            .checked_add(physical_words)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        if self.entries.iter().any(|entry| {
            let LiteralAreaDestination::Direct { space, start } = entry.destination else {
                return false;
            };
            if space != destination_space {
                return false;
            }
            start
                .checked_add(entry.physical_words)
                .is_none_or(|existing_end| {
                    destination_start < existing_end && start < destination_end
                })
        }) {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        self.entries
            .try_reserve(1)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        self.entries.push(LiteralAreaForwardingEntry {
            binding_slot,
            generation,
            word_offset,
            kind,
            destination: LiteralAreaDestination::Direct {
                space: destination_space,
                start: destination_start,
            },
            physical_words,
        });
        Ok(())
    }

    fn insert_local_pid(
        &mut self,
        reference: ExternalReference,
        generation: DescriptorSlotGeneration,
        id: u32,
        serial: u32,
    ) -> Result<(), B5RelocationRejection> {
        ExecutionWord::local_pid(id, serial)
            .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
        if reference.owner_slot() == 0
            || self
                .entries
                .iter()
                .any(|entry| entry.word_offset == reference.word_offset())
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        self.entries
            .try_reserve(1)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        self.entries.push(LiteralAreaForwardingEntry {
            binding_slot: reference.owner_slot(),
            generation,
            word_offset: reference.word_offset(),
            kind: LiteralAreaAllocationKind::Ordinary(FragmentObjectShape::Pid),
            destination: LiteralAreaDestination::LocalPid { id, serial },
            physical_words: 0,
        });
        Ok(())
    }

    pub(super) fn insert_cold(
        &mut self,
        binding_slot: u32,
        generation: DescriptorSlotGeneration,
        word_offset: u64,
        shape: FragmentObjectShape,
        physical_words: usize,
        slot: usize,
    ) -> Result<(), B5RelocationRejection> {
        if binding_slot == 0 || physical_words == 0 {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        if self
            .entries
            .iter()
            .any(|entry| entry.word_offset == word_offset)
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        if self
            .entries
            .iter()
            .any(|entry| entry.destination == LiteralAreaDestination::Cold { slot })
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        self.entries
            .try_reserve(1)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        self.entries.push(LiteralAreaForwardingEntry {
            binding_slot,
            generation,
            word_offset,
            kind: LiteralAreaAllocationKind::Ordinary(shape),
            destination: LiteralAreaDestination::Cold { slot },
            physical_words,
        });
        Ok(())
    }

    pub(super) fn get(
        &self,
        _binding_slot: u32,
        _generation: DescriptorSlotGeneration,
        word_offset: u64,
        kind: LiteralAreaAllocationKind,
    ) -> Option<(DirectSpace, usize)> {
        self.entries
            .iter()
            .find(|entry| entry.word_offset == word_offset && entry.kind == kind)
            .and_then(|entry| match entry.destination {
                LiteralAreaDestination::Direct { space, start } => Some((space, start)),
                LiteralAreaDestination::LocalPid { .. } | LiteralAreaDestination::Cold { .. } => {
                    None
                }
            })
    }

    fn get_public(
        &self,
        _binding_slot: u32,
        _generation: DescriptorSlotGeneration,
        word_offset: u64,
    ) -> Option<LiteralAreaForwardingEntry> {
        self.entries.iter().copied().find(|entry| {
            entry.word_offset == word_offset
                && matches!(
                    entry.kind,
                    LiteralAreaAllocationKind::Ordinary(_)
                        | LiteralAreaAllocationKind::Map(DirectMapAllocationKind::FlatMap { .. })
                        | LiteralAreaAllocationKind::Map(DirectMapAllocationKind::HamtHead { .. })
                )
        })
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = LiteralAreaForwardingEntry> + '_ {
        self.entries.iter().copied()
    }

    fn words_in(&self, space: DirectSpace) -> Result<usize, B5RelocationRejection> {
        self.entries
            .iter()
            .filter(|entry| matches!(entry.destination, LiteralAreaDestination::Direct { space: entry_space, .. } if entry_space == space))
            .try_fold(0_usize, |words, entry| {
                words
                    .checked_add(entry.physical_words)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)
            })
    }

    fn start_metadata(&self, space: DirectSpace, index: usize) -> Option<DirectStartMetadata> {
        self.entries.iter().find_map(|entry| {
            let LiteralAreaDestination::Direct {
                space: entry_space,
                start,
            } = entry.destination
            else {
                return None;
            };
            let local = index.checked_sub(start)?;
            if entry_space != space || local >= entry.physical_words {
                return None;
            }
            let shape = if local == 0 {
                match entry.kind {
                    LiteralAreaAllocationKind::Map(DirectMapAllocationKind::Leaf)
                    | LiteralAreaAllocationKind::Ordinary(FragmentObjectShape::Cons) => {
                        DirectStartShape::Cons
                    }
                    _ => DirectStartShape::Boxed,
                }
            } else {
                DirectStartShape::Interior
            };
            Some(
                if local == 0
                    && matches!(
                        entry.kind,
                        LiteralAreaAllocationKind::Map(DirectMapAllocationKind::Bitmap { .. })
                            | LiteralAreaAllocationKind::Map(DirectMapAllocationKind::Leaf)
                            | LiteralAreaAllocationKind::Map(
                                DirectMapAllocationKind::Collision { .. }
                            )
                    )
                {
                    DirectStartMetadata::private_map_allocation(shape, HeapObjectPlacement::Heap)
                } else {
                    DirectStartMetadata::heap(shape)
                },
            )
        })
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the actual context edge retains the original selected area and destination plan"
)]
fn enqueue_match_context_literal_source(
    source: &LiveB5Source<'_>,
    selected: &ResidentLiteralArea,
    word: ExecutionWord,
    location: RelocationWordLocation,
    destination_space: DirectSpace,
    direct_words: usize,
    forwarding: &mut LiteralAreaForwarding,
) -> Result<(), B5RelocationRejection> {
    let DecodedExecutionWord::External(reference) = word
        .decode()
        .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
    else {
        return Ok(());
    };
    let Some((slot, area)) = literal_area_binding_if_present(source, reference, location)? else {
        return Ok(());
    };
    if !area.same_source(selected) {
        return Ok(());
    }
    let root = area
        .resolve_external_root(reference)
        .filter(|root| area.contains_public_root(*root))
        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    let fragment = area
        .select_internal_root(root)
        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    let projection = fragment
        .joined_binary_projection(root)
        .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    if matches!(projection, JoinedFragmentBinaryProjection::Inline { .. }) {
        // HeapBits is the original object even for a context, and shares its
        // ordinary forwarding entry with any independently retained alias.
        return enqueue_public_literal_area_value(
            source,
            selected,
            word,
            location,
            true,
            destination_space,
            direct_words,
            forwarding,
        );
    }
    if forwarding
        .get(
            reference.owner_slot(),
            slot.generation,
            reference.word_offset(),
            LiteralAreaAllocationKind::MatchContextBinary,
        )
        .is_some()
    {
        return Ok(());
    }
    let destination = direct_words
        .checked_add(forwarding.words_in(destination_space)?)
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    forwarding.insert_direct(
        reference.owner_slot(),
        slot.generation,
        reference.word_offset(),
        LiteralAreaAllocationKind::MatchContextBinary,
        6,
        destination_space,
        destination,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "each checked public edge carries its source role and collection destination"
)]
fn enqueue_public_literal_area_value(
    source: &LiveB5Source<'_>,
    selected: &ResidentLiteralArea,
    word: ExecutionWord,
    location: RelocationWordLocation,
    published_root: bool,
    destination_space: DirectSpace,
    direct_words: usize,
    forwarding: &mut LiteralAreaForwarding,
) -> Result<(), B5RelocationRejection> {
    let DecodedExecutionWord::External(reference) = word
        .decode()
        .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
    else {
        return Ok(());
    };
    let Some((slot, area)) = literal_area_binding_if_present(source, reference, location)? else {
        return Ok(());
    };
    if !area.same_source(selected) {
        return Ok(());
    }
    let view = literal_area_object::LiteralAreaObjectView::at(source, reference, location)?;
    if view.generation() != slot.generation {
        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
    }
    if published_root {
        let root = area
            .resolve_external_root(reference)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        if !area.contains_public_root(root) {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
    }
    let map_kind = if published_root {
        LiteralAreaMapAllocationView::public_root_kind(source, reference, location)?
    } else {
        LiteralAreaMapAllocationView::public_value_kind(source, reference, location)?
    };
    if let Some(kind) = map_kind {
        return enqueue_literal_map_allocation(
            source,
            reference,
            Some(slot.generation),
            kind,
            location,
            selected,
            destination_space,
            direct_words,
            forwarding,
        );
    }
    let local_ref = literal_area_local_ref(source, &view, location)?;
    let cold_kind = if local_ref.is_some() {
        None
    } else {
        literal_area_cold_record_kind(view.shape())
    };
    if cold_kind.is_none()
        && !matches!(
            view.shape(),
            FragmentObjectShape::BigInt
                | FragmentObjectShape::Float
                | FragmentObjectShape::Ref
                | FragmentObjectShape::Cons
                | FragmentObjectShape::Tuple
                | FragmentObjectShape::Binary
                | FragmentObjectShape::BitBinary
        )
    {
        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
    }
    if let Some(existing) = forwarding.get_public(
        reference.owner_slot(),
        slot.generation,
        reference.word_offset(),
    ) {
        return if existing.kind() == LiteralAreaAllocationKind::Ordinary(view.shape()) {
            Ok(())
        } else {
            Err(B5RelocationRejection::CandidateReachabilityMismatch)
        };
    }
    if view.shape() == FragmentObjectShape::Pid {
        let root = area
            .resolve_external_root(reference)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        let owner = area
            .select_internal_root(root)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        let local = match owner
            .clone_external_identity_for_portable(root)
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
        {
            Some(B5ExternalIdentityHandoff::Pid(pid)) => pid.internal_parts_in_vm(&source.core.vm),
            Some(_) => return Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
            None => {
                if !owner.vm().same_vm(&source.core.vm) {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                let (backing, projected) = owner
                    .projection()
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                if projected != root {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                match backing
                    .identity_projection(root)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
                {
                    ValidatedLocalIdentityPayload::Pid { id, serial } => Some((id, serial)),
                    _ => return Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
                }
            }
        };
        if let Some((id, serial)) = local {
            return forwarding.insert_local_pid(reference, slot.generation, id, serial);
        }
    }
    if view.shape() == FragmentObjectShape::BigInt {
        let FragmentNumericProjection::BigInt { sign, limbs } = view
            .area()
            .fragment_storage()
            .numeric_projection(view.root())
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
        else {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        };
        let limb_count = limbs.len();
        let low = limbs
            .get(0)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        let high = limbs
            .get(limb_count.saturating_sub(1))
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        validate_canonical_bigint_bounds(sign, limb_count, low, high)
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        if view.physical_words() != limb_count + 2 {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
    }
    if view.shape() == FragmentObjectShape::Float {
        let FragmentNumericProjection::FloatBits(bits) = view
            .area()
            .fragment_storage()
            .numeric_projection(view.root())
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
        else {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        };
        if !f64::from_bits(bits).is_finite() || view.physical_words() != FLOAT_HEAP_WORDS {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
    }
    if cold_kind.is_some() {
        let destination_slot = forwarding.next_cold_slot()?;
        forwarding.insert_cold(
            reference.owner_slot(),
            slot.generation,
            reference.word_offset(),
            view.shape(),
            view.physical_words(),
            destination_slot,
        )
    } else {
        let physical_words = if matches!(
            view.shape(),
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
        ) {
            literal_area_binary_physical_words(area, reference, location)?
        } else if let Some(payload) = local_ref {
            payload.physical_words()
        } else {
            view.physical_words()
        };
        let destination_start = direct_words
            .checked_add(forwarding.words_in(destination_space)?)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        forwarding.insert_direct(
            reference.owner_slot(),
            slot.generation,
            reference.word_offset(),
            LiteralAreaAllocationKind::Ordinary(view.shape()),
            physical_words,
            destination_space,
            destination_start,
        )
    }
}

fn literal_area_local_ref(
    source: &LiveB5Source<'_>,
    view: &literal_area_object::LiteralAreaObjectView<'_>,
    location: RelocationWordLocation,
) -> Result<Option<LocalRefPayload>, B5RelocationRejection> {
    if view.shape() != FragmentObjectShape::Ref {
        return Ok(None);
    }
    let invalid = || B5RelocationRejection::PrivateDescriptorEscaped { location };
    let owner = view
        .area()
        .select_internal_root(view.root())
        .ok_or_else(invalid)?;
    if let Some(identity) = owner
        .clone_external_identity_for_portable(view.root())
        .map_err(|_| invalid())?
    {
        return match identity {
            B5ExternalIdentityHandoff::Ref(identity) => {
                LocalRefPayload::for_owner(&identity, &source.core.vm).map_err(|_| invalid())
            }
            _ => Err(invalid()),
        };
    }
    if !owner.vm().same_vm(&source.core.vm) {
        return Err(invalid());
    }
    let payload = view
        .area()
        .fragment_storage()
        .identity_projection(view.root())
        .map_err(|_| invalid())?;
    let payload = LocalRefPayload::from_validated(payload).map_err(|_| invalid())?;
    if view.physical_words() != payload.ids().len() + 1 {
        return Err(invalid());
    }
    Ok(Some(payload))
}

fn literal_area_binary_physical_words(
    area: &ResidentLiteralArea,
    reference: ExternalReference,
    location: RelocationWordLocation,
) -> Result<usize, B5RelocationRejection> {
    let root = area
        .resolve_external_root(reference)
        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    let owner = area
        .select_internal_root(root)
        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    match owner
        .joined_binary_projection(root)
        .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
    {
        JoinedFragmentBinaryProjection::Inline { data, .. } => data
            .len()
            .checked_add(3)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded),
        JoinedFragmentBinaryProjection::Leased { .. } => Ok(6),
    }
}

fn literal_area_cold_record_kind(shape: FragmentObjectShape) -> Option<DescriptorRecordKind> {
    Some(match shape {
        FragmentObjectShape::Ref => DescriptorRecordKind::ResidentRef,
        FragmentObjectShape::Port => DescriptorRecordKind::ResidentPort,
        FragmentObjectShape::Pid => DescriptorRecordKind::ResidentPid,
        FragmentObjectShape::Fun => DescriptorRecordKind::ResidentFun,
        FragmentObjectShape::NativeRecord => DescriptorRecordKind::ResidentNativeRecord,
        FragmentObjectShape::Resource => DescriptorRecordKind::ResidentResource,
        FragmentObjectShape::MagicRef => DescriptorRecordKind::ResidentMagicRef,
        FragmentObjectShape::BigInt
        | FragmentObjectShape::Float
        | FragmentObjectShape::Cons
        | FragmentObjectShape::Tuple
        | FragmentObjectShape::FlatMap
        | FragmentObjectShape::HamtMap
        | FragmentObjectShape::Binary
        | FragmentObjectShape::BitBinary => return None,
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "private map links retain the exact generation and destination context while tracing"
)]
fn enqueue_private_literal_map_link(
    source: &LiveB5Source<'_>,
    selected: &ResidentLiteralArea,
    reference: ExternalReference,
    expected_generation: DescriptorSlotGeneration,
    kind: DirectMapAllocationKind,
    location: RelocationWordLocation,
    destination_space: DirectSpace,
    direct_words: usize,
    forwarding: &mut LiteralAreaForwarding,
) -> Result<(), B5RelocationRejection> {
    let (slot, area) = source.literal_area_map_binding(reference, kind, location)?;
    if slot.generation != expected_generation {
        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
    }
    if !area.same_source(selected) {
        return Ok(());
    }
    enqueue_literal_map_allocation(
        source,
        reference,
        Some(expected_generation),
        kind,
        location,
        selected,
        destination_space,
        direct_words,
        forwarding,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "one checked map allocation carries its source identity and forwarding destination"
)]
fn enqueue_literal_map_allocation(
    source: &LiveB5Source<'_>,
    reference: ExternalReference,
    expected_generation: Option<DescriptorSlotGeneration>,
    kind: DirectMapAllocationKind,
    location: RelocationWordLocation,
    selected: &ResidentLiteralArea,
    destination_space: DirectSpace,
    direct_words: usize,
    forwarding: &mut LiteralAreaForwarding,
) -> Result<(), B5RelocationRejection> {
    let (slot, area) = source.literal_area_map_binding(reference, kind, location)?;
    if !area.same_source(selected)
        || expected_generation.is_some_and(|generation| generation != slot.generation)
    {
        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
    }
    if forwarding
        .get(
            reference.owner_slot(),
            slot.generation,
            reference.word_offset(),
            LiteralAreaAllocationKind::Map(kind),
        )
        .is_some()
    {
        return Ok(());
    }
    let view = LiteralAreaMapAllocationView::at(source, reference, kind, location)?;
    let physical_words = literal_map_physical_words(kind)?;
    if view.generation() != slot.generation || view.physical_words() != physical_words {
        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
    }
    let destination_start = direct_words
        .checked_add(forwarding.words_in(destination_space)?)
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    forwarding.insert_direct(
        reference.owner_slot(),
        slot.generation,
        reference.word_offset(),
        LiteralAreaAllocationKind::Map(kind),
        physical_words,
        destination_space,
        destination_start,
    )
}

fn literal_area_binding_if_present<'source>(
    source: &'source LiveB5Source<'_>,
    reference: ExternalReference,
    location: RelocationWordLocation,
) -> Result<Option<(ColdDescriptorSlot, &'source ResidentLiteralArea)>, B5RelocationRejection> {
    let index = usize::try_from(
        reference
            .owner_slot()
            .checked_sub(1)
            .ok_or(B5RelocationRejection::ExternalSlotOutOfBounds { location })?,
    )
    .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
    let (_, plan, _) = source.record_pointer(index)?;
    if plan.kind != DescriptorRecordKind::ResidentLiteralArea {
        return Ok(None);
    }
    source.literal_area_binding(reference, location).map(Some)
}

fn literal_map_reference(
    entry: LiteralAreaForwardingEntry,
) -> Result<ExternalReference, B5RelocationRejection> {
    let kind = match entry.kind() {
        LiteralAreaAllocationKind::Map(DirectMapAllocationKind::Leaf)
        | LiteralAreaAllocationKind::Ordinary(FragmentObjectShape::Cons) => ExternalKind::Cons,
        _ => ExternalKind::Boxed,
    };
    ExecutionWord::external(kind, entry.binding_slot(), entry.word_offset())
        .and_then(|word| word.decode())
        .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
            location: RelocationWordLocation::Root(0),
            error,
        })
        .and_then(|decoded| match decoded {
            DecodedExecutionWord::External(reference) => Ok(reference),
            _ => Err(B5RelocationRejection::CandidateReachabilityMismatch),
        })
}

pub(super) fn initialize_collected_literal_area_allocations(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    collection: &B5CollectionPlan,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    for entry in collection.literal_area_forwarding.iter() {
        let LiteralAreaDestination::Direct {
            space: destination_space,
            start: destination_start,
        } = entry.destination()
        else {
            continue;
        };
        let reference = literal_map_reference(entry)?;
        if matches!(
            entry.kind(),
            LiteralAreaAllocationKind::Ordinary(
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
            ) | LiteralAreaAllocationKind::MatchContextBinary
        ) {
            write_collected_literal_area_binary(
                draft,
                source,
                collection,
                reference,
                destination_space,
                destination_start,
                entry.physical_words(),
                entry.kind() == LiteralAreaAllocationKind::MatchContextBinary,
                faults,
                work,
            )?;
            continue;
        }
        let location = RelocationWordLocation::Root(0);
        let map = match entry.kind() {
            LiteralAreaAllocationKind::Map(kind) => Some(LiteralAreaMapAllocationView::at(
                source, reference, kind, location,
            )?),
            LiteralAreaAllocationKind::Ordinary(_)
            | LiteralAreaAllocationKind::MatchContextBinary => None,
        };
        let ordinary = match entry.kind() {
            LiteralAreaAllocationKind::Ordinary(shape) => {
                let view =
                    literal_area_object::LiteralAreaObjectView::at(source, reference, location)?;
                if view.shape() != shape {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                Some(view)
            }
            LiteralAreaAllocationKind::Map(_) | LiteralAreaAllocationKind::MatchContextBinary => {
                None
            }
        };
        if let Some(view) = &ordinary
            && let Some(payload) = literal_area_local_ref(source, view, location)?
        {
            if payload.physical_words() != entry.physical_words() {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            for (index, word) in payload
                .object_words()
                .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
                [..payload.physical_words()]
                .iter()
                .copied()
                .enumerate()
            {
                write_relocated_direct_word(
                    draft,
                    destination_space,
                    destination_start + index,
                    word,
                    faults,
                )?;
                if index != 0 {
                    work.interior_words_rewritten = work
                        .interior_words_rewritten
                        .checked_add(1)
                        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                }
            }
            continue;
        }
        let words = map.as_ref().map_or_else(
            || {
                ordinary
                    .as_ref()
                    .expect("ordinary entry has a view")
                    .words()
            },
            LiteralAreaMapAllocationView::words,
        );
        if words.len() != entry.physical_words() {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        for (index, word) in words.iter().copied().enumerate() {
            let rewritten = if let Some(view) = &map {
                match view.field_at(index, location)? {
                    Some(LiteralAreaMapAllocationField::PublicValue { value }) => {
                        ObjectStorageWord::execution(source.rewrite_collected_execution_word(
                            value,
                            location,
                            draft.core(),
                            collection,
                            work,
                        )?)
                    }
                    Some(LiteralAreaMapAllocationField::PrivateMapLink { reference, kind }) => {
                        let Some((space, start)) = collection.literal_area_forwarding.get(
                            reference.owner_slot(),
                            entry.generation(),
                            reference.word_offset(),
                            LiteralAreaAllocationKind::Map(kind),
                        ) else {
                            return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                                location,
                            });
                        };
                        let pointer = destination_direct_pointer(draft.core(), space, start)?;
                        work.direct_references_rewritten = work
                            .direct_references_rewritten
                            .checked_add(1)
                            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                        ObjectStorageWord::execution(
                            ExecutionWord::direct(pointer, direct_kind_for_map_allocation(kind))
                                .map_err(|error| B5RelocationRejection::InvalidExecutionWord {
                                    location,
                                    error,
                                })?,
                        )
                    }
                    None => ObjectStorageWord::from_raw(word.raw()),
                }
            } else if let Some(value) = ordinary
                .as_ref()
                .expect("ordinary entry has a view")
                .public_value_at(index, location)?
            {
                ObjectStorageWord::execution(source.rewrite_collected_execution_word(
                    value,
                    location,
                    draft.core(),
                    collection,
                    work,
                )?)
            } else {
                ObjectStorageWord::from_raw(word.raw())
            };
            let destination_index = destination_start
                .checked_add(index)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            write_relocated_direct_word(
                draft,
                destination_space,
                destination_index,
                rewritten,
                faults,
            )?;
            if index != 0
                || matches!(
                    entry.kind(),
                    LiteralAreaAllocationKind::Map(DirectMapAllocationKind::Leaf)
                        | LiteralAreaAllocationKind::Ordinary(FragmentObjectShape::Cons)
                )
            {
                work.interior_words_rewritten = work
                    .interior_words_rewritten
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            }
        }
    }
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "the binary writer keeps source, destination, and fault authority explicit"
)]
fn write_collected_literal_area_binary(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    collection: &B5CollectionPlan,
    reference: ExternalReference,
    destination_space: DirectSpace,
    destination_start: usize,
    physical_words: usize,
    context_source: bool,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    let location = RelocationWordLocation::Root(0);
    let release = collection
        .literal_release
        .as_ref()
        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
    let view = literal_area_object::LiteralAreaObjectView::at(source, reference, location)?;
    if !matches!(
        view.shape(),
        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
    ) {
        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
    }
    let root = release
        .area
        .resolve_external_root(reference)
        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    let owner = release
        .area
        .select_internal_root(root)
        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    let projection = owner
        .joined_binary_projection(root)
        .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    let mut words = Vec::new();
    words
        .try_reserve_exact(physical_words)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    if !has_exact_capacity(&words, physical_words) {
        return Err(B5RelocationRejection::TraversalAllocationFailure);
    }
    match projection {
        JoinedFragmentBinaryProjection::Inline {
            kind,
            bit_len,
            data,
        } => {
            if context_source {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let payload = u64::try_from(
                data.len()
                    .checked_add(2)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
            )
            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            words.push(
                ObjectStorageWord::header(kind, payload)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?,
            );
            words.push(ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE));
            words.push(ObjectStorageWord::from_raw(bit_len));
            words.extend(
                data.iter()
                    .map(|word| ObjectStorageWord::from_raw(word.scalar_payload_bits())),
            );
        }
        JoinedFragmentBinaryProjection::Leased {
            kind,
            bit_len,
            bit_start,
            carrier,
            ..
        } => {
            let slot = collection
                .literal_area_forwarding
                .binary_carrier_slot(carrier)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            let one_based = u32::try_from(slot + 1)
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            let lease_word = ExecutionWord::external(ExternalKind::Boxed, one_based, 0)
                .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?;
            let generation = collection
                .cold
                .destination_generations
                .get(slot)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            words.extend([
                ObjectStorageWord::header(kind, 5)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?,
                ObjectStorageWord::from_raw(if context_source {
                    BINARY_WINDOW_MATCH_BACKING
                } else {
                    BINARY_WINDOW_LEASED
                }),
                ObjectStorageWord::from_raw(bit_len),
                ObjectStorageWord::from_raw(bit_start),
                ObjectStorageWord::execution(lease_word),
                ObjectStorageWord::from_raw(generation.get()),
            ]);
        }
    }
    if words.len() != physical_words {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    for (index, word) in words.into_iter().enumerate() {
        let destination_index = destination_start
            .checked_add(index)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        write_relocated_direct_word(draft, destination_space, destination_index, word, faults)?;
    }
    work.interior_words_rewritten = work
        .interior_words_rewritten
        .checked_add(physical_words - 1)
        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "descriptor relocation keeps its exact source, destination, and fault receipts explicit"
)]
fn rewrite_literal_area_descriptor_children(
    view: &literal_area_object::LiteralAreaObjectView<'_>,
    fields: &[FragmentStorageWord],
    source: &LiveB5Source<'_>,
    draft: &B5Draft,
    collection: &B5CollectionPlan,
    destination_slot: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<Box<[ExecutionWord]>, B5RelocationRejection> {
    let one_based_slot = NonZeroU32::new(
        u32::try_from(destination_slot + 1)
            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
    )
    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    let mut children = Vec::new();
    children
        .try_reserve_exact(fields.len())
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    if !has_exact_capacity(&children, fields.len()) {
        return Err(B5RelocationRejection::TraversalAllocationFailure);
    }
    for (index, field) in fields.iter().copied().enumerate() {
        let location = RelocationWordLocation::DescriptorChild {
            one_based_slot,
            index,
        };
        let value = view.execution_value(field, location)?;
        children.push(source.rewrite_collected_execution_word(
            value,
            location,
            draft.core(),
            collection,
            work,
        )?);
        work.interior_words_rewritten = work
            .interior_words_rewritten
            .checked_add(1)
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        faults.check(RelocationFaultPoint::AfterDescriptorChildRewrite {
            one_based_slot: usize::try_from(one_based_slot.get())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            completed: index + 1,
        })?;
    }
    finish_exact_box(children, fields.len())
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)
}

pub(super) fn initialize_collected_literal_area_descriptors(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    collection: &B5CollectionPlan,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    let Some(release) = &collection.literal_release else {
        return Ok(());
    };
    for entry in collection.literal_area_forwarding.iter() {
        let LiteralAreaDestination::Cold { slot } = entry.destination() else {
            continue;
        };
        let location = RelocationWordLocation::Root(0);
        let reference = literal_map_reference(entry)?;
        let view = literal_area_object::LiteralAreaObjectView::at(source, reference, location)?;
        let root = release
            .area
            .resolve_external_root(reference)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        if view.shape() != root.shape() || view.generation() != entry.generation() {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        let owner = release
            .area
            .select_internal_root(root)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        let (backing, projected) = owner
            .projection()
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        if projected != root {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        faults.check(RelocationFaultPoint::BeforeDescriptorAllocation(slot + 1))?;
        let record = match view.shape() {
            FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid => {
                let identity = match owner
                    .clone_external_identity_for_portable(root)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
                {
                    Some(B5ExternalIdentityHandoff::Ref(identity)) => {
                        LocalIdentityMaterialization::Ref(identity)
                    }
                    Some(B5ExternalIdentityHandoff::Port(identity)) => {
                        LocalIdentityMaterialization::Port(identity)
                    }
                    Some(B5ExternalIdentityHandoff::Pid(identity)) => {
                        LocalIdentityMaterialization::Pid(identity)
                    }
                    None => backing
                        .identity_projection(root)
                        .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
                        .materialize(owner.vm()),
                };
                match (view.shape(), identity) {
                    (FragmentObjectShape::Ref, LocalIdentityMaterialization::Ref(identity)) => {
                        ResidentDescriptorInput::Ref(ResidentRefDescriptor { identity })
                    }
                    (FragmentObjectShape::Port, LocalIdentityMaterialization::Port(identity)) => {
                        ResidentDescriptorInput::Port(ResidentPortDescriptor { identity })
                    }
                    (FragmentObjectShape::Pid, LocalIdentityMaterialization::Pid(identity)) => {
                        ResidentDescriptorInput::Pid(ResidentPidDescriptor { identity })
                    }
                    _ => return Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
                }
            }
            FragmentObjectShape::Fun => {
                let projection = backing
                    .fun_projection(root)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                let creator = match projection
                    .creator
                    .map(|payload| payload.materialize(owner.vm()))
                {
                    Some(LocalIdentityMaterialization::Pid(pid)) => Some(pid),
                    None => None,
                    _ => return Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
                };
                let children = rewrite_literal_area_descriptor_children(
                    &view,
                    projection.env,
                    source,
                    draft,
                    collection,
                    slot,
                    faults,
                    work,
                )?;
                ResidentDescriptorInput::Fun(ResidentFunDescriptor {
                    module: projection.module,
                    function: projection.function,
                    creator,
                    children: ResidentChildren::new(children),
                    new_uniq: projection.new_uniq,
                    arity: projection.arity,
                    fun_label: projection.fun_label,
                    index: projection.index,
                    old_index: projection.old_index,
                    old_uniq: projection.old_uniq,
                    carrier: projection.carrier,
                })
            }
            FragmentObjectShape::NativeRecord => {
                let projection = backing
                    .native_record_projection(root)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                let children = rewrite_literal_area_descriptor_children(
                    &view,
                    projection.physical_children,
                    source,
                    draft,
                    collection,
                    slot,
                    faults,
                    work,
                )?;
                ResidentDescriptorInput::NativeRecord(ResidentNativeRecordDescriptor {
                    children: ResidentChildren::new(children),
                })
            }
            FragmentObjectShape::Resource => {
                let identity = owner
                    .joined_resource_identity(root)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                ResidentDescriptorInput::Resource(ContainedResourceDescriptor::new(
                    identity.clone_resource(),
                ))
            }
            FragmentObjectShape::MagicRef => {
                let projection = owner
                    .joined_magic_projection(root)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                ResidentDescriptorInput::MagicRef(ContainedMagicRefDescriptor::deferred(
                    projection.identity.clone(),
                    projection.payload.clone(),
                ))
            }
            _ => return Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
        };
        faults.check(RelocationFaultPoint::AfterDescriptorPayloadClone(slot + 1))?;
        let plan = write_resident_descriptor_record(draft, slot, record)?;
        faults.check(RelocationFaultPoint::AfterDescriptorRecord(slot + 1))?;
        initialize_relocated_descriptor_slot(
            draft,
            slot,
            collection.cold.destination_generations[slot],
            HeapObjectAge::Old,
            HeapObjectPlacement::Heap,
            plan,
            faults,
        )?;
    }
    for carrier in &collection.literal_area_forwarding.binary_carriers {
        let location = RelocationWordLocation::Root(0);
        let view =
            literal_area_object::LiteralAreaObjectView::at(source, carrier.window, location)?;
        if !matches!(
            view.shape(),
            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
        ) {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        let root = release
            .area
            .resolve_external_root(carrier.window)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        let fragment = release
            .area
            .select_internal_root(root)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        let JoinedFragmentBinaryProjection::Leased {
            carrier: actual,
            owner,
            ..
        } = fragment
            .joined_binary_projection(root)
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
        else {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        };
        if actual != carrier.root {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        owner
            .validate()
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        faults.check(RelocationFaultPoint::BeforeDescriptorAllocation(
            carrier.slot + 1,
        ))?;
        let mut lease = ResidentBinaryLeaseDescriptor::from_validated_owner(
            BinaryLeaseGeneration::Old,
            owner.clone_exact(),
        );
        // Literal relocation is not another ordinary off-heap sweep.
        lease.policy_credited_words = 0;
        let record = ResidentDescriptorInput::BinaryLease(lease);
        faults.check(RelocationFaultPoint::AfterDescriptorPayloadClone(
            carrier.slot + 1,
        ))?;
        let plan = write_resident_descriptor_record(draft, carrier.slot, record)?;
        faults.check(RelocationFaultPoint::AfterDescriptorRecord(
            carrier.slot + 1,
        ))?;
        initialize_relocated_descriptor_slot(
            draft,
            carrier.slot,
            collection.cold.destination_generations[carrier.slot],
            HeapObjectAge::Old,
            HeapObjectPlacement::Heap,
            plan,
            faults,
        )?;
    }
    Ok(())
}

pub(super) fn visit_direct_public_values(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    start: usize,
    end: usize,
    mut visit: impl FnMut(RelocationWordLocation, ExecutionWord) -> Result<(), B5RelocationRejection>,
) -> Result<(), B5RelocationRejection> {
    let first = match source.start(space, start)? {
        DirectStartShape::Cons => start,
        DirectStartShape::Boxed => {
            let header = match source.word(space, start)?.decode_control() {
                Ok(ObjectStorageControl::Header(header)) => header,
                Ok(_) => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
                Err(error) => {
                    return Err(B5RelocationRejection::InvalidObjectStorage {
                        space,
                        index: start,
                        error,
                    });
                }
            };
            match header.kind() {
                ObjectKind::Tuple => start + 1,
                ObjectKind::Binary | ObjectKind::BitBinary => return Ok(()),
                ObjectKind::FlatMap | ObjectKind::HamtMap => {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                _ => return Ok(()),
            }
        }
        DirectStartShape::Vacant | DirectStartShape::Interior => {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
    };
    for index in first..end {
        let location = RelocationWordLocation::Direct { space, index };
        let value = source
            .word(space, index)?
            .decode_execution()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?;
        visit(location, value)?;
    }
    Ok(())
}

fn literal_map_physical_words(
    kind: DirectMapAllocationKind,
) -> Result<usize, B5RelocationRejection> {
    match kind {
        DirectMapAllocationKind::FlatMap { pair_count } => pair_count
            .checked_add(3)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded),
        DirectMapAllocationKind::HamtHead { bitmap, .. } => 3_usize
            .checked_add(bitmap.count_ones() as usize)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded),
        DirectMapAllocationKind::Bitmap { bitmap } => 2_usize
            .checked_add(bitmap.count_ones() as usize)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded),
        DirectMapAllocationKind::Leaf => Ok(2),
        DirectMapAllocationKind::Collision { entry_count } => entry_count
            .checked_add(1)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded),
    }
}

// Physical direct extents remain relocation quantities. Semantic heap words
// follow OTP's HeapBits/SubBits layout and count an owned BinRef separately.
pub(super) fn direct_object_heap_words(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
    end: usize,
) -> Result<usize, B5RelocationRejection> {
    direct_object_heap_words_with_purpose(source, space, index, end, false)
}

fn direct_object_heap_words_for_minor(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
    end: usize,
) -> Result<usize, B5RelocationRejection> {
    direct_object_heap_words_with_purpose(source, space, index, end, true)
}

fn direct_object_heap_words_with_purpose(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
    end: usize,
    young_only: bool,
) -> Result<usize, B5RelocationRejection> {
    let metadata = source.start_metadata(space, index)?;
    if metadata.shape == DirectStartShape::Cons {
        if !metadata.private_map_allocation {
            return Ok(end - index);
        }
        if let Some(map) = DirectMapAllocationView::at(source, space, index)? {
            return usize::try_from(map.semantic_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded);
        }
        return Ok(end - index);
    }
    let mut words = end - index;
    if metadata.shape == DirectStartShape::Boxed {
        let header = match source.word(space, index)?.decode_control() {
            Ok(ObjectStorageControl::Header(header)) => header,
            _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
        };
        let kind = header.kind();
        if kind == ObjectKind::Ref {
            let payload = source.direct_ref_payload(space, index, header)?;
            if end != index + payload.physical_words() {
                return Err(B5RelocationRejection::InvalidDirectRef { space, index });
            }
            return Ok(payload.semantic_words());
        }
        if kind == ObjectKind::BigInt {
            let payload = source.direct_bigint_view(space, index, header)?;
            if end != index + payload.physical_words() {
                return Err(B5RelocationRejection::InvalidDirectBigInt { space, index });
            }
            return Ok(payload.semantic_words());
        }
        if kind == ObjectKind::Float {
            source.direct_float_bits(space, index, header)?;
            if end != index + 2 {
                return Err(B5RelocationRejection::InvalidDirectFloat { space, index });
            }
            return Ok(FLOAT_HEAP_WORDS);
        }

        if (metadata.private_map_allocation
            || matches!(kind, ObjectKind::FlatMap | ObjectKind::HamtMap))
            && let Some(map) = DirectMapAllocationView::at(source, space, index)?
        {
            return usize::try_from(map.semantic_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded);
        }
        if matches!(kind, ObjectKind::Binary | ObjectKind::BitBinary) {
            source.validate_collection_binary_window(space, index, header, young_only)?;
            let mode = source.word(space, index + 1)?.raw();
            if mode == BINARY_WINDOW_MATCH_BACKING {
                return Ok(0);
            }
            if matches!(
                mode,
                BINARY_WINDOW_TEMP_INLINE | BINARY_WINDOW_PADDED_INLINE
            ) {
                let bits = source.word(space, index + 2)?.raw();
                return usize::try_from(bits.div_ceil(64))
                    .ok()
                    .and_then(|n| n.checked_add(2))
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded);
            }
            words = words
                .checked_sub(if mode == BINARY_WINDOW_ACTIVE_WRITABLE {
                    2
                } else {
                    1
                })
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        }
    }
    Ok(words)
}

/// Checked address geometry for a moving draft or retained direct buffers.
pub(super) trait DirectRewriteDestination {
    fn destination_core(&self) -> &RegionSetCore;
}

impl DirectRewriteDestination for B5Draft {
    fn destination_core(&self) -> &RegionSetCore {
        self.core()
    }
}

impl DirectRewriteDestination for &RegionSetCore {
    fn destination_core(&self) -> &RegionSetCore {
        self
    }
}

/// Copy one typed map allocation, leaving its scalar/control fields untouched
/// and rewriting only fields the map visitor qualifies as values or links.
/// The writer owns the destination space and fault boundary for each word.
pub(super) fn rewrite_direct_map_allocation_fields<Destination: DirectRewriteDestination>(
    source: &LiveB5Source<'_>,
    view: &DirectMapAllocationView<'_, '_>,
    destination_start: usize,
    draft: &mut Destination,
    mut rewrite_field: impl FnMut(
        DirectMapAllocationField,
        &RegionSetCore,
        &mut B5RelocationWork,
    ) -> Result<ObjectStorageWord, B5RelocationRejection>,
    mut write: impl FnMut(
        &mut Destination,
        usize,
        ObjectStorageWord,
    ) -> Result<(), B5RelocationRejection>,
    work: &mut B5RelocationWork,
) -> Result<usize, B5RelocationRejection> {
    let source_space = view.space();
    let source_start = view.start();
    let source_end = view.end();
    let boxed = source.start(source_space, source_start)? == DirectStartShape::Boxed;
    let mut source_index = source_start;
    let mut destination_index = destination_start;

    view.visit_fields(|field| {
        let location = match field {
            DirectMapAllocationField::PublicValue { location, .. }
            | DirectMapAllocationField::PrivateMapLink { location, .. } => location,
        };
        let field_index = match location {
            RelocationWordLocation::Direct { space, index } if space == source_space => index,
            _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
        };
        if field_index < source_index || field_index >= source_end {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }

        while source_index < field_index {
            let word = source.word(source_space, source_index)?;
            write(draft, destination_index, word)?;
            account_direct_map_interior(source_index, source_start, boxed, work)?;
            source_index += 1;
            destination_index += 1;
        }

        let word = rewrite_field(field, draft.destination_core(), work)?;
        write(draft, destination_index, word)?;
        account_direct_map_interior(source_index, source_start, boxed, work)?;
        source_index += 1;
        destination_index += 1;
        Ok(())
    })?;

    while source_index < source_end {
        let word = source.word(source_space, source_index)?;
        write(draft, destination_index, word)?;
        account_direct_map_interior(source_index, source_start, boxed, work)?;
        source_index += 1;
        destination_index += 1;
    }

    let expected_end = destination_start
        .checked_add(source_end - source_start)
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    if destination_index != expected_end {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    Ok(source_end)
}

/// Relocate one direct map allocation without changing its coordinates.
///
/// Stopped growth keeps each source locus and cold slot stable, but rewrites
/// every pointer against the replacement buffers. Ordinary values and typed
/// private links use separate qualification paths.
pub(super) fn relocate_direct_map_allocation(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    start: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<Option<usize>, B5RelocationRejection> {
    let Some(view) = DirectMapAllocationView::at(source, space, start)? else {
        return Ok(None);
    };
    let end = view.end();
    rewrite_direct_map_allocation_fields(
        source,
        &view,
        start,
        draft,
        |field, destination, work| {
            rewrite_relocated_direct_map_field(source, field, destination, work)
        },
        |draft, index, word| write_relocated_direct_word(draft, space, index, word, faults),
        work,
    )?;
    Ok(Some(end))
}

pub(super) fn rewrite_relocated_direct_map_field(
    source: &LiveB5Source<'_>,
    field: DirectMapAllocationField,
    destination: &RegionSetCore,
    work: &mut B5RelocationWork,
) -> Result<ObjectStorageWord, B5RelocationRejection> {
    match field {
        DirectMapAllocationField::PublicValue { location, value } => source
            .rewrite_execution_word(value, location, destination, work)
            .map(ObjectStorageWord::execution),
        DirectMapAllocationField::PrivateMapLink { location, target } => {
            let (pointer, kind) = match target {
                DirectMapAllocationLink::Process { space, start, kind } => {
                    let target_view = DirectMapAllocationView::at(source, space, start)?
                        .filter(|view| view.is_private() && view.kind() == kind)
                        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                    let pointer =
                        destination_direct_pointer(destination, space, target_view.start())?;
                    (pointer, direct_kind_for_map_allocation(kind))
                }
                DirectMapAllocationLink::LiteralArea {
                    reference,
                    generation,
                    kind,
                } => {
                    let (slot, _) = source.literal_area_map_binding(reference, kind, location)?;
                    if slot.generation != generation {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    work.cold_references_validated = work
                        .cold_references_validated
                        .checked_add(1)
                        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                    return ExecutionWord::external(
                        reference.kind(),
                        reference.owner_slot(),
                        reference.word_offset(),
                    )
                    .map(ObjectStorageWord::execution)
                    .map_err(|error| {
                        B5RelocationRejection::InvalidExecutionWord { location, error }
                    });
                }
            };
            work.direct_references_rewritten = work
                .direct_references_rewritten
                .checked_add(1)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            ExecutionWord::direct(pointer, kind)
                .map(ObjectStorageWord::execution)
                .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "one selected direct map rewrite applies the exact collection plan and write faults"
)]
pub(super) fn rewrite_collected_direct_map_allocation(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    view: &DirectMapAllocationView<'_, '_>,
    destination_space: DirectSpace,
    destination_start: usize,
    collection: &B5CollectionPlan,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    rewrite_direct_map_allocation_fields(
        source,
        view,
        destination_start,
        draft,
        |field, destination, work| {
            rewrite_collected_direct_map_field(source, field, destination, collection, work)
        },
        |draft, index, word| {
            write_relocated_direct_word(draft, destination_space, index, word, faults)
        },
        work,
    )?;
    Ok(())
}

fn rewrite_collected_direct_map_field(
    source: &LiveB5Source<'_>,
    field: DirectMapAllocationField,
    destination: &RegionSetCore,
    collection: &B5CollectionPlan,
    work: &mut B5RelocationWork,
) -> Result<ObjectStorageWord, B5RelocationRejection> {
    match field {
        DirectMapAllocationField::PublicValue { location, value } => {
            if let DecodedExecutionWord::External(reference) = value
                .decode()
                .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
                && let Some(rewritten) = collection.rewrite_selected_literal_area_value(
                    source,
                    reference,
                    location,
                    destination,
                    work,
                )?
            {
                return Ok(ObjectStorageWord::execution(rewritten));
            }
            source
                .rewrite_collected_execution_word(value, location, destination, collection, work)
                .map(ObjectStorageWord::execution)
        }
        DirectMapAllocationField::PrivateMapLink { location, target } => {
            let (pointer, kind) = match target {
                DirectMapAllocationLink::Process { space, start, kind } => {
                    if collection.mode == B5CollectionMode::Minor && space == DirectSpace::Old {
                        let metadata = source.start_metadata(space, start)?;
                        let expected = match kind {
                            DirectMapAllocationKind::Leaf => DirectStartShape::Cons,
                            _ => DirectStartShape::Boxed,
                        };
                        if !metadata.private_map_allocation || metadata.shape != expected {
                            return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                                location,
                            });
                        }
                        return ExecutionWord::direct(
                            destination_direct_pointer(source.core, space, start)?,
                            direct_kind_for_map_allocation(kind),
                        )
                        .map(ObjectStorageWord::execution)
                        .map_err(|error| {
                            B5RelocationRejection::InvalidExecutionWord { location, error }
                        });
                    }
                    let target_view = DirectMapAllocationView::at(source, space, start)?
                        .filter(|view| view.is_private() && view.kind() == kind)
                        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                    let direct = collection.direct(space, target_view.start());
                    let destination_index = direct
                        .destination_by_source_start
                        .get(target_view.start() - direct.source_start)
                        .copied()
                        .filter(|index| *index != COLLECTION_UNMAPPED)
                        .ok_or(
                            B5RelocationRejection::ReachableDirectObjectMissingFromCollection {
                                space,
                                source_index: target_view.start(),
                            },
                        )?;
                    (
                        collection.destination_pointer(
                            source,
                            destination,
                            direct.destination_space,
                            destination_index,
                        )?,
                        direct_kind_for_map_allocation(kind),
                    )
                }
                DirectMapAllocationLink::LiteralArea {
                    reference,
                    generation,
                    kind,
                } => {
                    let (slot, area) =
                        source.literal_area_map_binding(reference, kind, location)?;
                    if slot.generation != generation {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    let source_slot = usize::try_from(reference.owner_slot() - 1)
                        .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
                    let selected_release = collection
                        .literal_release
                        .as_ref()
                        .is_some_and(|release| release.area.same_source(area));
                    if selected_release {
                        let Some((destination_space, destination_index)) =
                            collection.literal_area_forwarding.get(
                                reference.owner_slot(),
                                generation,
                                reference.word_offset(),
                                LiteralAreaAllocationKind::Map(kind),
                            )
                        else {
                            return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                                location,
                            });
                        };
                        (
                            destination_direct_pointer(
                                destination,
                                destination_space,
                                destination_index,
                            )?,
                            direct_kind_for_map_allocation(kind),
                        )
                    } else {
                        let destination_index = collection.cold_destination(source, source_slot)?;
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
                        return ExecutionWord::external(
                            reference.kind(),
                            one_based,
                            reference.word_offset(),
                        )
                        .map(ObjectStorageWord::execution)
                        .map_err(|error| {
                            B5RelocationRejection::InvalidExecutionWord { location, error }
                        });
                    }
                }
            };
            work.direct_references_rewritten = work
                .direct_references_rewritten
                .checked_add(1)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            ExecutionWord::direct(pointer, kind)
                .map(ObjectStorageWord::execution)
                .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })
        }
    }
}

fn validate_minor_promoted_value(
    source: &LiveB5Source<'_>,
    collection: &B5CollectionPlan,
    word: ExecutionWord,
    location: RelocationWordLocation,
) -> Result<(), B5RelocationRejection> {
    match word
        .decode()
        .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
    {
        DecodedExecutionWord::Direct(reference) => {
            let coordinate = source.direct_allocation_coordinate(reference, location)?;
            if coordinate.space == DirectSpace::Young
                && collection
                    .direct(coordinate.space, coordinate.index)
                    .destination_space
                    != DirectSpace::Old
            {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
        }
        DecodedExecutionWord::External(reference) => {
            let index = (reference.owner_slot() - 1) as usize;
            let slot = source.slot(index)?;
            if collection.relocated_age(index, slot.age) != HeapObjectAge::Old {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_minor_promoted_map_field(
    source: &LiveB5Source<'_>,
    collection: &B5CollectionPlan,
    field: DirectMapAllocationField,
) -> Result<(), B5RelocationRejection> {
    match field {
        DirectMapAllocationField::PublicValue { location, value } => {
            validate_minor_promoted_value(source, collection, value, location)
        }
        DirectMapAllocationField::PrivateMapLink { location, target } => {
            let old = match target {
                DirectMapAllocationLink::Process { space, start, .. } => {
                    space == DirectSpace::Old
                        || collection.direct(space, start).destination_space == DirectSpace::Old
                }
                DirectMapAllocationLink::LiteralArea {
                    reference,
                    generation,
                    kind,
                } => {
                    let (slot, _) = source.literal_area_map_binding(reference, kind, location)?;
                    slot.generation == generation
                        && collection.relocated_age((reference.owner_slot() - 1) as usize, slot.age)
                            == HeapObjectAge::Old
                }
            };
            if old {
                Ok(())
            } else {
                Err(B5RelocationRejection::CandidateReachabilityMismatch)
            }
        }
    }
}

fn direct_kind_for_map_allocation(kind: DirectMapAllocationKind) -> DirectKind {
    match kind {
        DirectMapAllocationKind::Leaf => DirectKind::Cons,
        DirectMapAllocationKind::FlatMap { .. }
        | DirectMapAllocationKind::HamtHead { .. }
        | DirectMapAllocationKind::Bitmap { .. }
        | DirectMapAllocationKind::Collision { .. } => DirectKind::Boxed,
    }
}

fn account_direct_map_interior(
    source_index: usize,
    source_start: usize,
    boxed: bool,
    work: &mut B5RelocationWork,
) -> Result<(), B5RelocationRejection> {
    if boxed && source_index == source_start {
        return Ok(());
    }
    work.interior_words_rewritten = work
        .interior_words_rewritten
        .checked_add(1)
        .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
    Ok(())
}

pub(super) fn appended_direct_heap_word_stock(
    core: &RegionSetCore,
    space: DirectSpace,
    start: usize,
    end: usize,
) -> Result<RegionSetHeapWordObservation, B5RelocationRejection> {
    let source = LiveB5Source::from_core(core)?;
    let live_end = direct_live_len(&source, space);
    if start > end || end > live_end {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let mut stock = RegionSetHeapWordObservation::default();
    let mut index = start;
    while index < end {
        let object_end = direct_object_end(&source, space, index)?;
        if object_end > end {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let age = match space {
            DirectSpace::Old => HeapObjectAge::Old,
            DirectSpace::Young if index < source.descriptor.young_survivor_words => {
                HeapObjectAge::Survivor
            }
            DirectSpace::Young => HeapObjectAge::Fresh,
        };
        let metadata = source.start_metadata(space, index)?;
        stock.include_cold(
            age,
            metadata.placement,
            direct_object_heap_words(&source, space, index, object_end)?,
        )?;
        index = object_end;
    }
    if index != end {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    Ok(stock)
}

pub(super) fn appended_cold_heap_word_stock_for_slots(
    core: &RegionSetCore,
    indices: impl IntoIterator<Item = usize>,
) -> Result<RegionSetHeapWordObservation, B5RelocationRejection> {
    let mut stock = RegionSetHeapWordObservation::default();
    for index in indices {
        let slot = core
            .cold
            .get(index)
            .filter(|slot| !slot.record.is_vacant())
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        let words = slot.record.ordinary_heap_words()?;
        if words != 0 {
            stock.include_cold(slot.age, slot.placement, words)?;
        }
    }
    Ok(stock)
}

fn b5_reachability_totals(
    source: &LiveB5Source<'_>,
    reachability: &B5Reachability,
    literal_marks: Option<&B5Reachability>,
    mode: B5CollectionMode,
) -> Result<B5ReachabilityTotals, B5RelocationRejection> {
    if reachability.is_young_only() {
        let mut totals = minor_reachability_totals(source, reachability, false)?;
        // Retained carrier qualification can precede the final retained marks.
        // These scalars already reflect the current staged attribution.
        totals.binary_policy_credit = reachability.binary_policy_credit;
        totals.binary_policy_charge = reachability.binary_policy_charge;
        totals.young_binary_policy_survivors = reachability.young_binary_policy_survivors;
        return Ok(totals);
    }
    if source.descriptor.young_survivor_words > source.descriptor.young_len {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let survivor_end = source.descriptor.young_survivor_words;
    if survivor_end != 0
        && survivor_end < source.descriptor.young_len
        && !matches!(
            source
                .start_metadata(DirectSpace::Young, survivor_end)?
                .shape,
            DirectStartShape::Boxed | DirectStartShape::Cons
        )
    {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let cold_words = reachable_cold_heap_words(source, &reachability.descriptors, literal_marks)?;
    let mut totals = B5ReachabilityTotals {
        marked_heap_words: cold_words.marked_heap_words,
        binary_vheap: reachability.binary_vheap,
        young_binary_survivors: reachability.young_binary_survivors,
        binary_policy_credit: reachability.binary_policy_credit,
        binary_policy_charge: reachability.binary_policy_charge,
        young_binary_policy_survivors: reachability.young_binary_policy_survivors,
        ..B5ReachabilityTotals::default()
    };
    for space in [DirectSpace::Young, DirectSpace::Old] {
        // Both public and private retained starts have completed trace marks.
        // Dead allocation headers cannot change survivor geometry or pricing.
        for (index, mark) in reachability.object_marks(space)[..direct_live_len(source, space)]
            .iter()
            .copied()
            .enumerate()
        {
            if mark == 0 {
                continue;
            }
            let end = direct_object_end(source, space, index)?;
            if space == DirectSpace::Young
                && index < source.descriptor.young_survivor_words
                && end > source.descriptor.young_survivor_words
            {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let age = match space {
                DirectSpace::Old => HeapObjectAge::Old,
                DirectSpace::Young if index < source.descriptor.young_survivor_words => {
                    HeapObjectAge::Survivor
                }
                DirectSpace::Young => HeapObjectAge::Fresh,
            };
            if collected_direct_destination(mode, age, false) == DirectSpace::Young {
                totals.destination_young_words = totals
                    .destination_young_words
                    .checked_add(end - index)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            }
            let is_literal = literal_marks.is_some_and(|lit| lit.object_marks(space)[index] == 1);
            if mark == 1 && !is_literal {
                let physical_words = end - index;
                let direct = match space {
                    DirectSpace::Young => &mut totals.young_direct_words,
                    DirectSpace::Old => &mut totals.old_direct_words,
                };
                *direct = direct
                    .checked_add(physical_words)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                if age == HeapObjectAge::Survivor {
                    totals.young_survivor_direct_words = totals
                        .young_survivor_direct_words
                        .checked_add(physical_words)
                        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                }
                totals.marked_heap_words.include_cold(
                    age,
                    source.start_metadata(space, index)?.placement,
                    direct_object_heap_words(source, space, index, end)?,
                )?;
            }
        }
    }
    Ok(totals)
}

fn minor_reachability_totals(
    source: &LiveB5Source<'_>,
    marks: &B5Reachability,
    retain_old: bool,
) -> Result<B5ReachabilityTotals, B5RelocationRejection> {
    let mut totals = B5ReachabilityTotals::default();
    if retain_old {
        totals.old_direct_words = source.descriptor.old_len;
        totals.marked_heap_words.old_words = source.core.heap_word_stock.old_words;
        totals.binary_vheap.old_words = source.core.physical_binary_stock.old_words;
        totals.binary_vheap.old_leases = source.core.physical_binary_stock.old_leases;
    }
    // The completed trace qualifies these exact live starts. Dead allocation
    // headers do not contribute to the retained geometry or semantic stock.
    for (index, mark) in marks.young_object_starts[..source.descriptor.young_len]
        .iter()
        .copied()
        .enumerate()
    {
        if mark != 0 {
            let end = direct_object_end(source, DirectSpace::Young, index)?;
            let survivor = index < source.descriptor.young_survivor_words;
            let age = if survivor {
                HeapObjectAge::Survivor
            } else {
                HeapObjectAge::Fresh
            };
            totals.young_direct_words = totals
                .young_direct_words
                .checked_add(end - index)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            if survivor {
                totals.young_survivor_direct_words = totals
                    .young_survivor_direct_words
                    .checked_add(end - index)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            } else {
                totals.destination_young_words = totals
                    .destination_young_words
                    .checked_add(end - index)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            }
            totals.marked_heap_words.include_cold(
                age,
                source.start_metadata(DirectSpace::Young, index)?.placement,
                direct_object_heap_words_for_minor(source, DirectSpace::Young, index, end)?,
            )?;
        }
    }
    for &raw_index in &source.core.young_cold_slots {
        let index = raw_index as usize;
        if marks.cold_mark(index) == 0 {
            continue;
        }
        let (slot, _, record) = source.record_pointer(index)?;
        let words = record.ordinary_heap_words()?;
        if words != 0 {
            totals
                .marked_heap_words
                .include_cold(slot.age, slot.placement, words)?;
        }
        if let ColdRecord::MagicRef(magic) = record {
            let generation = slot.age.binary_generation();
            let index = usize::from(generation == BinaryLeaseGeneration::Old);
            let overflow = || B5RelocationRejection::BinaryVHeapAccountingOverflow { generation };
            totals.binary_policy_credit[index] = totals.binary_policy_credit[index]
                .checked_add(magic.get().policy_credited_words())
                .ok_or_else(overflow)?;
            let retained = marks
                .minor_cold
                .as_ref()
                .is_some_and(|young| young.retained.contains_key(&(raw_index as usize)));
            let charge = if retained {
                magic.get().policy_credited_words()
            } else {
                magic.get().policy_charge_words()
            };
            totals.binary_policy_charge[index] = totals.binary_policy_charge[index]
                .checked_add(charge)
                .ok_or_else(overflow)?;
            if slot.age == HeapObjectAge::Survivor {
                totals.young_binary_policy_survivors = totals
                    .young_binary_policy_survivors
                    .checked_add(magic.get().policy_charge_words())
                    .ok_or_else(overflow)?;
            }
        }
        if record.kind() == DescriptorRecordKind::ResidentBinaryLease
            && let lease = record.binary_lease()
            && !lease.borrowed_immutable()
        {
            let generation = usize::from(lease.generation() == BinaryLeaseGeneration::Old);
            totals.binary_policy_credit[generation] = totals.binary_policy_credit[generation]
                .checked_add(lease.policy_credited_words())
                .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                    generation: lease.generation(),
                })?;
            totals.binary_policy_charge[generation] = totals.binary_policy_charge[generation]
                .checked_add(lease.policy_charge_words())
                .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                    generation: lease.generation(),
                })?;
            if slot.age == HeapObjectAge::Survivor {
                totals.young_binary_policy_survivors = totals
                    .young_binary_policy_survivors
                    .checked_add(lease.policy_charge_words())
                    .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                        generation: BinaryLeaseGeneration::Young,
                    })?;
            }
            fold_binary_lease_charge(
                lease.generation(),
                lease.retained_words(),
                1,
                &mut totals.binary_vheap,
            )?;
            if slot.age == HeapObjectAge::Survivor {
                fold_binary_lease_charge(
                    BinaryLeaseGeneration::Young,
                    lease.retained_words(),
                    1,
                    &mut totals.young_binary_survivors,
                )?;
            }
        }
    }
    Ok(totals)
}

fn retained_semantic_fragment_words(
    source: &LiveB5Source<'_>,
    direct_marks: &[u8],
    cold_marks: &[u8],
    minor: Option<&YoungColdMarks>,
) -> Result<(usize, usize), B5RelocationRejection> {
    if direct_marks.is_empty()
        && cold_marks.is_empty()
        && minor.is_none_or(|marks| marks.retained.is_empty())
    {
        return Ok((0, 0));
    }
    let literals = literal_reachability_marks(source)?;
    let mut direct_words = 0_usize;
    let mut index = source.descriptor.young_survivor_words;
    while index < source.descriptor.young_len {
        let end = direct_object_end(source, DirectSpace::Young, index)?;
        if direct_marks.get(index).copied() == Some(1)
            && literals
                .as_ref()
                .is_none_or(|marks| marks.object_marks(DirectSpace::Young)[index] == 0)
        {
            direct_words = direct_words
                .checked_add(direct_object_heap_words(
                    source,
                    DirectSpace::Young,
                    index,
                    end,
                )?)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        }
        index = end;
    }
    let cold_words = if let Some(minor) = minor {
        let mut words = 0_usize;
        for (&index, &mark) in &minor.retained {
            if mark == RETAINED_LITERAL_AREA_BINDING {
                continue;
            }
            let (slot, _, record) = source.record_pointer(index)?;
            if slot.age != HeapObjectAge::Fresh || slot.placement != HeapObjectPlacement::Fragment {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            words = words
                .checked_add(record.ordinary_heap_words()?)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        }
        words
    } else {
        reachable_cold_heap_words(source, cold_marks, literals.as_ref())?
            .marked_heap_words
            .young_fragment_words
    };
    let marked = direct_words
        .checked_add(cold_words)
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    Ok((marked, marked))
}

fn exclusive_retained_fragment_words(
    source: &LiveB5Source<'_>,
    ordinary: &B5Reachability,
    fragments: &dyn RegionSetRetainedFragmentSource,
) -> Result<usize, B5RelocationRejection> {
    let mut words = 0_usize;
    for ordinal in 0..fragments.retained_fragment_count() {
        let span = fragments
            .retained_fragment_span(ordinal)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        literal_area_scan::visit_fragment_allocations(
            source,
            span,
            |error| error,
            |allocation| {
                let extent = match allocation {
                    literal_area_scan::FragmentAllocation::Direct { start, end, .. }
                        if ordinary.young_object_starts[start] == 0 =>
                    {
                        direct_object_heap_words_with_purpose(
                            source,
                            DirectSpace::Young,
                            start,
                            end,
                            ordinary.is_young_only(),
                        )?
                    }
                    literal_area_scan::FragmentAllocation::Cold { index, record }
                        if ordinary.cold_mark(index) == 0 =>
                    {
                        record.ordinary_heap_words()?
                    }
                    _ => 0,
                };
                words = words
                    .checked_add(extent)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                Ok(())
            },
        )?;
    }
    Ok(words)
}

// Retained message fragments are physically relocated without collecting their
// shells. Replace the prospective charge with their already settled credit.
fn retained_magic_deferred_words(
    source: &LiveB5Source<'_>,
    marks: &B5Reachability,
    fragments: &dyn RegionSetRetainedFragmentSource,
) -> Result<usize, B5RelocationRejection> {
    let mut words = 0_usize;
    for ordinal in 0..fragments.retained_fragment_count() {
        let span = fragments
            .retained_fragment_span(ordinal)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        for &(index, generation) in span.cold_loci() {
            if marks.cold_mark(index) == 0 {
                continue;
            }
            let (slot, _, record) = source.record_pointer(index)?;
            if slot.generation != generation {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            if let ColdRecord::MagicRef(magic) = record
                && !magic.get().policy_settled
            {
                words = words
                    .checked_add(magic.get().policy_charge_words())
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            }
        }
    }
    Ok(words)
}

fn adjust_retained_magic(
    source: &LiveB5Source<'_>,
    marks: &mut B5Reachability,
    fragments: &dyn RegionSetRetainedFragmentSource,
    previous: usize,
) -> Result<usize, B5RelocationRejection> {
    let total = retained_magic_deferred_words(source, marks, fragments)?;
    let newly_deferred = total
        .checked_sub(previous)
        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
    marks.binary_policy_charge[0] = marks.binary_policy_charge[0]
        .checked_sub(newly_deferred)
        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
    Ok(total)
}

/// Attribute actual attached garbage without adding it to physical live marks.
/// OffHeap retained allocations are already traced; OnHeap attached garbage
/// can disappear in this collection while still owning original policy credit.
fn untraced_attached_binary_credit(
    source: &LiveB5Source<'_>,
    traced: &B5Reachability,
    fragments: &dyn RegionSetRetainedFragmentSource,
) -> Result<[usize; 2], B5RelocationRejection> {
    let complete = fragments.attached_fragment_count();
    let count = complete.unwrap_or_else(|| fragments.retained_fragment_count());
    let mut seen = HashSet::new();
    let mut credit = [0_usize; 2];
    for ordinal in 0..count {
        let span = if complete.is_some() {
            fragments.attached_fragment_span(ordinal)
        } else {
            fragments.retained_fragment_span(ordinal)
        }
        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        seen.try_reserve(span.cold_loci().len())
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        literal_area_scan::visit_fragment_allocations(
            source,
            span,
            |error| error,
            |allocation| {
                if let literal_area_scan::FragmentAllocation::Cold {
                    index,
                    record: ColdRecord::MagicRef(magic),
                } = allocation
                    && traced.cold_mark(index) == 0
                    && seen.insert(index)
                {
                    let generation = source.slot(index)?.age.binary_generation();
                    let ordinal = usize::from(generation == BinaryLeaseGeneration::Old);
                    credit[ordinal] = credit[ordinal]
                        .checked_add(magic.get().policy_credited_words())
                        .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                            generation,
                        })?;
                }
                if let literal_area_scan::FragmentAllocation::Cold { index, record } = allocation
                    && record.kind() == DescriptorRecordKind::ResidentBinaryLease
                    && let lease = record.binary_lease()
                    && traced.cold_mark(index) == 0
                    && seen.insert(index)
                    && !lease.borrowed_immutable()
                    && lease.purpose() != BinaryLeasePurpose::TemporaryInline
                {
                    let generation = usize::from(lease.generation() == BinaryLeaseGeneration::Old);
                    credit[generation] = credit[generation]
                        .checked_add(lease.policy_credited_words())
                        .ok_or(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                            generation: lease.generation(),
                        })?;
                }
                Ok(())
            },
        )?;
    }
    Ok(credit)
}

fn collection_stock_with_retained_fragments(
    source: &LiveB5Source<'_>,
    geometry: B5MarkedCollectionGeometry,
    mode: B5CollectionMode,
    direct_marks: &[u8],
    cold_marks: &[u8],
    minor: Option<&YoungColdMarks>,
) -> Result<RegionSetHeapWordObservation, B5RelocationRejection> {
    let mut stock = geometry.ordinary_heap_words.after_collection(mode)?;
    let (_, retained) = retained_semantic_fragment_words(source, direct_marks, cold_marks, minor)?;
    stock.young_fragment_words = retained;
    if mode != B5CollectionMode::Preserve {
        stock.young_survivor_words = stock
            .young_survivor_words
            .checked_sub(retained)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
    }
    Ok(stock)
}

fn marked_words_after_with_retained(
    source: &LiveB5Source<'_>,
    geometry: B5MarkedCollectionGeometry,
    mode: B5CollectionMode,
    direct_marks: &[u8],
    cold_marks: &[u8],
    minor: Option<&YoungColdMarks>,
) -> Result<RegionSetHeapWordObservation, B5RelocationRejection> {
    let mut words = geometry.marked_heap_words.after_collection(mode)?;
    let (retained, _) = retained_semantic_fragment_words(source, direct_marks, cold_marks, minor)?;
    words.young_fragment_words = retained;
    if mode != B5CollectionMode::Preserve {
        words.young_survivor_words = words
            .young_survivor_words
            .checked_sub(retained)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
    }
    Ok(words)
}

fn checked_reachability_difference(
    after: B5ReachabilityTotals,
    before: B5ReachabilityTotals,
) -> Result<B5ReachabilityTotals, B5RelocationRejection> {
    Ok(B5ReachabilityTotals {
        binary_policy_credit: [
            after.binary_policy_credit[0]
                .checked_sub(before.binary_policy_credit[0])
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
            after.binary_policy_credit[1]
                .checked_sub(before.binary_policy_credit[1])
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
        ],
        binary_policy_charge: [
            after.binary_policy_charge[0]
                .checked_sub(before.binary_policy_charge[0])
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
            after.binary_policy_charge[1]
                .checked_sub(before.binary_policy_charge[1])
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
        ],
        young_binary_policy_survivors: after
            .young_binary_policy_survivors
            .checked_sub(before.young_binary_policy_survivors)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
        marked_heap_words: after
            .marked_heap_words
            .checked_difference(before.marked_heap_words)?,
        young_direct_words: after
            .young_direct_words
            .checked_sub(before.young_direct_words)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
        young_survivor_direct_words: after
            .young_survivor_direct_words
            .checked_sub(before.young_survivor_direct_words)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
        old_direct_words: after
            .old_direct_words
            .checked_sub(before.old_direct_words)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
        destination_young_words: after
            .destination_young_words
            .checked_sub(before.destination_young_words)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
        binary_vheap: after.binary_vheap.checked_difference(before.binary_vheap)?,
        young_binary_survivors: after
            .young_binary_survivors
            .checked_difference(before.young_binary_survivors)?,
    })
}

fn policy_words_after(
    mode: B5CollectionMode,
    charge: [usize; 2],
    young_survivors: usize,
    credit: [usize; 2],
) -> Result<(usize, usize), B5RelocationRejection> {
    match mode {
        B5CollectionMode::Preserve => Ok((credit[0], credit[1])),
        B5CollectionMode::Minor => Ok((
            charge[0]
                .checked_sub(young_survivors)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
            credit[1]
                .checked_add(young_survivors)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
        )),
        B5CollectionMode::Full | B5CollectionMode::Hibernate => Ok((
            charge[0]
                .checked_add(charge[1])
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
            0,
        )),
    }
}

fn excluded_reachability_after_collection(
    before: B5ReachabilityTotals,
    mode: B5CollectionMode,
) -> Result<RegionSetCollectionExcludedReachability, B5RelocationRejection> {
    let after_binary = before
        .binary_vheap
        .after_collection(mode, before.young_binary_survivors)?;
    let (young_direct_words_after, old_direct_words_after) = match mode {
        B5CollectionMode::Preserve => (before.young_direct_words, before.old_direct_words),
        B5CollectionMode::Minor => (
            before
                .young_direct_words
                .checked_sub(before.young_survivor_direct_words)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
            before
                .old_direct_words
                .checked_add(before.young_survivor_direct_words)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
        ),
        B5CollectionMode::Full | B5CollectionMode::Hibernate => (
            before
                .young_direct_words
                .checked_add(before.old_direct_words)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
            0,
        ),
    };
    let (young_binary_policy_words_after, old_binary_policy_words_after) = policy_words_after(
        mode,
        before.binary_policy_charge,
        before.young_binary_policy_survivors,
        before.binary_policy_credit,
    )?;
    Ok(RegionSetCollectionExcludedReachability {
        young_heap_words_before: before.marked_heap_words.young_words,
        young_fragment_words_before: before.marked_heap_words.young_fragment_words,
        old_heap_words_before: before.marked_heap_words.old_words,
        young_survivor_words_before: before.marked_heap_words.young_survivor_words,
        promoted_heap_words: if mode == B5CollectionMode::Minor {
            before.marked_heap_words.young_survivor_words
        } else {
            0
        },
        young_fragment_words_after: 0,
        young_binary_policy_words_after,
        old_binary_policy_words_after,
        young_binary_credited_words_before: before.binary_policy_credit[0],
        old_binary_credited_words_before: before.binary_policy_credit[1],
        young_heap_words_after: before.marked_heap_words.after_collection(mode)?.young_words,
        young_survivor_words_after: before
            .marked_heap_words
            .after_collection(mode)?
            .young_survivor_words,
        old_heap_words_after: before.marked_heap_words.after_collection(mode)?.old_words,
        young_direct_words_before: before.young_direct_words,
        old_direct_words_before: before.old_direct_words,
        young_binary_words_before: before.binary_vheap.young_words,
        old_binary_words_before: before.binary_vheap.old_words,
        young_direct_words_after,
        old_direct_words_after,
        young_binary_words_after: after_binary.young_words,
        old_binary_words_after: after_binary.old_words,
    })
}

pub(super) fn scan_reachable_binary_leases(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
) -> Result<B5BinaryVHeapScan, B5RelocationRejection> {
    Ok(trace_b5_reachability(source, roots)?.binary_vheap)
}

impl B5Reachability {
    #[cfg(any(test, debug_assertions))]
    pub(super) fn is_complete(
        &self,
        source: &LiveB5Source<'_>,
    ) -> Result<bool, B5RelocationRejection> {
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

// The same placement rule selects planner ranges and physical marked totals.
// Semantic occupancy separately excludes immutable literal words.
fn collected_direct_destination(
    mode: B5CollectionMode,
    age: HeapObjectAge,
    releasing_literals: bool,
) -> DirectSpace {
    match (mode, age) {
        (B5CollectionMode::Full | B5CollectionMode::Hibernate, _) | (_, HeapObjectAge::Fresh) => {
            DirectSpace::Young
        }
        (B5CollectionMode::Preserve, HeapObjectAge::Survivor) if !releasing_literals => {
            DirectSpace::Young
        }
        _ => DirectSpace::Old,
    }
}

impl B5CollectionPlan {
    pub(super) fn destination_pointer(
        &self,
        source: &LiveB5Source<'_>,
        candidate: &RegionSetCore,
        space: DirectSpace,
        index: usize,
    ) -> Result<NonNull<ObjectStorageWord>, B5ProjectionRejection> {
        let retain = match space {
            DirectSpace::Young => self.retain_young,
            DirectSpace::Old => self.preserve_old && source.descriptor.old_capacity != 0,
        };
        destination_direct_pointer(if retain { source.core } else { candidate }, space, index)
    }

    pub(super) fn rewrite_match_context_source(
        &self,
        source: &LiveB5Source<'_>,
        word: ExecutionWord,
        location: RelocationWordLocation,
        destination: &RegionSetCore,
        work: &mut B5RelocationWork,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        if let Some(release) = &self.literal_release
            && let DecodedExecutionWord::External(reference) = word
                .decode()
                .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
            && let Some((slot, area)) =
                literal_area_binding_if_present(source, reference, location)?
            && area.same_source(&release.area)
        {
            let root = area
                .resolve_external_root(reference)
                .filter(|root| area.contains_public_root(*root))
                .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
            let fragment = area
                .select_internal_root(root)
                .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
            if matches!(
                fragment
                    .joined_binary_projection(root)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?,
                JoinedFragmentBinaryProjection::Leased { .. }
            ) {
                let (space, start) = self
                    .literal_area_forwarding
                    .get(
                        reference.owner_slot(),
                        slot.generation,
                        reference.word_offset(),
                        LiteralAreaAllocationKind::MatchContextBinary,
                    )
                    .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                work.direct_references_rewritten = work
                    .direct_references_rewritten
                    .checked_add(1)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                return ExecutionWord::direct(
                    destination_direct_pointer(destination, space, start)?,
                    DirectKind::Boxed,
                )
                .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error });
            }
        }
        source.rewrite_collected_execution_word(word, location, destination, self, work)
    }

    pub(super) fn rewrite_selected_literal_area_value(
        &self,
        source: &LiveB5Source<'_>,
        reference: ExternalReference,
        location: RelocationWordLocation,
        destination: &RegionSetCore,
        work: &mut B5RelocationWork,
    ) -> Result<Option<ExecutionWord>, B5RelocationRejection> {
        let Some(release) = &self.literal_release else {
            return Ok(None);
        };
        let source_index = usize::try_from(
            reference
                .owner_slot()
                .checked_sub(1)
                .ok_or(B5RelocationRejection::ExternalSlotOutOfBounds { location })?,
        )
        .map_err(|_| B5RelocationRejection::ExternalSlotOutOfBounds { location })?;
        let (_, source_plan, _) = source.record_pointer(source_index)?;
        if source_plan.kind != DescriptorRecordKind::ResidentLiteralArea {
            return Ok(None);
        }
        let (slot, area) = source.literal_area_binding(reference, location)?;
        if !release.area.same_source(area) {
            return Ok(None);
        }
        let Some(entry) = self.literal_area_forwarding.get_public(
            reference.owner_slot(),
            slot.generation,
            reference.word_offset(),
        ) else {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        };
        let rewritten = match entry.destination() {
            LiteralAreaDestination::LocalPid { id, serial } => ExecutionWord::local_pid(id, serial),
            LiteralAreaDestination::Direct { space, start } => {
                let kind = match entry.kind() {
                    LiteralAreaAllocationKind::Map(kind) => direct_kind_for_map_allocation(kind),
                    LiteralAreaAllocationKind::Ordinary(FragmentObjectShape::Cons) => {
                        DirectKind::Cons
                    }
                    LiteralAreaAllocationKind::Ordinary(_) => DirectKind::Boxed,
                    LiteralAreaAllocationKind::MatchContextBinary => {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                };
                work.direct_references_rewritten = work
                    .direct_references_rewritten
                    .checked_add(1)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
                ExecutionWord::direct(destination_direct_pointer(destination, space, start)?, kind)
            }
            LiteralAreaDestination::Cold { slot } => {
                let one_based = u32::try_from(slot + 1)
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
                ExecutionWord::external(ExternalKind::Boxed, one_based, 0)
            }
        };
        rewritten
            .map(Some)
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })
    }

    fn prepare_literal_area_forwarding(
        &mut self,
        source: &LiveB5Source<'_>,
        reachability: &B5Reachability,
        roots: &[ExecutionWord],
        released: &ResidentLiteralArea,
    ) -> Result<(), B5RelocationRejection> {
        if !self
            .literal_release
            .as_ref()
            .is_some_and(|selection| selection.area.same_source(released))
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let destination_space =
            collected_direct_destination(self.mode, HeapObjectAge::Survivor, true);
        let direct_words = self.direct_words_in(destination_space)?;
        let forwarding = &mut self.literal_area_forwarding;
        forwarding.cold_base = self.cold.record_kinds.len();

        for (ordinal, word) in roots.iter().copied().enumerate() {
            let location = RelocationWordLocation::Root(ordinal);
            enqueue_public_literal_area_value(
                source,
                released,
                word,
                location,
                true,
                destination_space,
                direct_words,
                forwarding,
            )?;
        }

        for space in [DirectSpace::Young, DirectSpace::Old] {
            let marks = reachability.object_marks(space);
            let mut index = 0;
            while index < direct_live_len(source, space) {
                let end = direct_object_end(source, space, index)?;
                if marks.get(index).copied() != Some(0) {
                    if let Some(view) = DirectMapAllocationView::at(source, space, index)? {
                        view.visit_fields(|field| match field {
                            DirectMapAllocationField::PublicValue { location, value } => {
                                enqueue_public_literal_area_value(
                                    source,
                                    released,
                                    value,
                                    location,
                                    true,
                                    destination_space,
                                    direct_words,
                                    forwarding,
                                )
                            }
                            DirectMapAllocationField::PrivateMapLink {
                                location,
                                target:
                                    DirectMapAllocationLink::LiteralArea {
                                        reference,
                                        generation,
                                        kind,
                                    },
                            } => enqueue_private_literal_map_link(
                                source,
                                released,
                                reference,
                                generation,
                                kind,
                                location,
                                destination_space,
                                direct_words,
                                forwarding,
                            ),
                            DirectMapAllocationField::PrivateMapLink { .. } => Ok(()),
                        })?;
                    } else {
                        visit_direct_public_values(
                            source,
                            space,
                            index,
                            end,
                            |location, value| {
                                enqueue_public_literal_area_value(
                                    source,
                                    released,
                                    value,
                                    location,
                                    true,
                                    destination_space,
                                    direct_words,
                                    forwarding,
                                )
                            },
                        )?;
                    }
                }
                index = end;
            }
        }

        for (index, mark) in reachability.descriptors.iter().copied().enumerate() {
            if mark == 0 {
                continue;
            }
            let (_, plan, record) = source.record_pointer(index)?;
            if plan.kind == DescriptorRecordKind::ResidentMatchContext {
                let context = record.match_context();
                let location = RelocationWordLocation::DescriptorChild {
                    one_based_slot: NonZeroU32::new(
                        u32::try_from(index + 1)
                            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
                    index: 0,
                };
                source.validate_match_context_source(context, location)?;
                enqueue_match_context_literal_source(
                    source,
                    released,
                    context.source,
                    location,
                    destination_space,
                    direct_words,
                    forwarding,
                )?;
                continue;
            }
            RegionSetOwner::visit_unread_descriptor_fields(source, index, |slot, fields| {
                let one_based_slot = NonZeroU32::new(
                    u32::try_from(slot + 1).map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                )
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                for (child, value) in fields.iter().copied().enumerate() {
                    enqueue_public_literal_area_value(
                        source,
                        released,
                        value,
                        RelocationWordLocation::DescriptorChild {
                            one_based_slot,
                            index: child,
                        },
                        true,
                        destination_space,
                        direct_words,
                        forwarding,
                    )
                    .map_err(map_fragment_relocation_rejection)?;
                }
                Ok(())
            })
            .map_err(|error| match error {
                FragmentHeapCopyRejection::Allocation => {
                    B5RelocationRejection::TraversalAllocationFailure
                }
                _ => B5RelocationRejection::CandidateReachabilityMismatch,
            })?;
        }

        let mut cursor = 0;
        while cursor < forwarding.len() {
            let entry = forwarding
                .entry(cursor)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            let reference = literal_map_reference(entry)?;
            let location = RelocationWordLocation::Root(0);
            match entry.kind() {
                LiteralAreaAllocationKind::MatchContextBinary => {
                    let (slot, area) = source.literal_area_binding(reference, location)?;
                    let root = area
                        .resolve_external_root(reference)
                        .filter(|root| area.contains_public_root(*root))
                        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                    let fragment = area
                        .select_internal_root(root)
                        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                    if slot.generation != entry.generation()
                        || entry.physical_words() != 6
                        || !matches!(
                            fragment.joined_binary_projection(root).map_err(|_| {
                                B5RelocationRejection::PrivateDescriptorEscaped { location }
                            })?,
                            JoinedFragmentBinaryProjection::Leased { .. }
                        )
                    {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                }
                LiteralAreaAllocationKind::Map(kind) => {
                    let view = LiteralAreaMapAllocationView::at(source, reference, kind, location)?;
                    if view.generation() != entry.generation()
                        || view.physical_words() != entry.physical_words()
                    {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    view.visit_fields(
                        |field| match field {
                            LiteralAreaMapAllocationField::PublicValue { value } => {
                                enqueue_public_literal_area_value(
                                    source,
                                    released,
                                    value,
                                    location,
                                    false,
                                    destination_space,
                                    direct_words,
                                    forwarding,
                                )
                            }
                            LiteralAreaMapAllocationField::PrivateMapLink { reference, kind } => {
                                enqueue_private_literal_map_link(
                                    source,
                                    released,
                                    reference,
                                    entry.generation(),
                                    kind,
                                    location,
                                    destination_space,
                                    direct_words,
                                    forwarding,
                                )
                            }
                        },
                        location,
                    )?;
                }
                LiteralAreaAllocationKind::Ordinary(shape) => {
                    let view = literal_area_object::LiteralAreaObjectView::at(
                        source, reference, location,
                    )?;
                    if view.generation() != entry.generation()
                        || view.shape() != shape
                        || (if matches!(
                            entry.destination(),
                            LiteralAreaDestination::LocalPid { .. }
                        ) {
                            if shape != FragmentObjectShape::Pid || view.physical_words() != 3 {
                                return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                                    location,
                                });
                            }
                            0
                        } else if matches!(
                            shape,
                            FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                        ) {
                            literal_area_binary_physical_words(released, reference, location)?
                        } else if matches!(
                            entry.destination(),
                            LiteralAreaDestination::Direct { .. }
                        ) && let Some(payload) =
                            literal_area_local_ref(source, &view, location)?
                        {
                            payload.physical_words()
                        } else {
                            view.physical_words()
                        }) != entry.physical_words()
                    {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    view.visit_public_values(location, |value| {
                        enqueue_public_literal_area_value(
                            source,
                            released,
                            value,
                            location,
                            false,
                            destination_space,
                            direct_words,
                            forwarding,
                        )
                    })?;
                }
            }
            cursor += 1;
        }
        for entry in forwarding.iter() {
            let LiteralAreaDestination::Cold { slot } = entry.destination() else {
                continue;
            };
            if slot != self.cold.record_kinds.len() {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let LiteralAreaAllocationKind::Ordinary(shape) = entry.kind() else {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            };
            let kind = literal_area_cold_record_kind(shape)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            let source_slot = usize::try_from(entry.binding_slot() - 1)
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            let generation = if slot < source.descriptor.cold_len {
                source.slot(slot)?.generation.successor().map_err(|_| {
                    B5RelocationRejection::DescriptorSlotGenerationExhausted {
                        source_slot,
                        destination_slot: slot,
                    }
                })?
            } else {
                DescriptorSlotGeneration::INITIAL
            };
            self.cold
                .record_kinds
                .try_reserve(1)
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            self.cold
                .destination_generations
                .try_reserve(1)
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            self.cold.record_kinds.push(kind);
            self.cold.destination_generations.push(generation);
        }
        for ordinal in 0..forwarding.len() {
            let entry = forwarding
                .entry(ordinal)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            if !matches!(
                entry.kind(),
                LiteralAreaAllocationKind::Ordinary(
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                ) | LiteralAreaAllocationKind::MatchContextBinary
            ) {
                continue;
            }
            let reference = literal_map_reference(entry)?;
            let location = RelocationWordLocation::Root(0);
            let root = released
                .resolve_external_root(reference)
                .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
            let owner = released
                .select_internal_root(root)
                .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
            let JoinedFragmentBinaryProjection::Leased {
                carrier,
                owner: lease,
                ..
            } = owner
                .joined_binary_projection(root)
                .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
            else {
                continue;
            };
            if forwarding.binary_carrier_slot(carrier).is_some() {
                continue;
            }
            lease
                .validate()
                .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
            let slot = self.cold.record_kinds.len();
            let generation = if slot < source.descriptor.cold_len {
                source.slot(slot)?.generation.successor().map_err(|_| {
                    B5RelocationRejection::DescriptorSlotGenerationExhausted {
                        source_slot: usize::try_from(entry.binding_slot() - 1)
                            .unwrap_or(usize::MAX),
                        destination_slot: slot,
                    }
                })?
            } else {
                DescriptorSlotGeneration::INITIAL
            };
            self.cold
                .record_kinds
                .try_reserve(1)
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            self.cold
                .destination_generations
                .try_reserve(1)
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            forwarding
                .binary_carriers
                .try_reserve(1)
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            self.cold
                .record_kinds
                .push(DescriptorRecordKind::ResidentBinaryLease);
            self.cold.destination_generations.push(generation);
            forwarding.binary_carriers.push(LiteralAreaBinaryCarrier {
                root: carrier,
                window: reference,
                slot,
            });
            let release = self
                .literal_release
                .as_mut()
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            fold_binary_lease_charge(
                BinaryLeaseGeneration::Old,
                lease.referenced_byte_size() / BEAM_WORD_BYTES,
                1,
                &mut release.binary_vheap,
            )?;
        }
        Ok(())
    }

    fn direct_words_in(&self, space: DirectSpace) -> Result<usize, B5RelocationRejection> {
        self.direct_plans()
            .filter(|plan| plan.destination_space == space)
            .try_fold(0_usize, |words, plan| {
                words
                    .checked_add(plan.live_words)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)
            })
    }

    fn expected_binary_vheap(
        &self,
        source: &LiveB5Source<'_>,
        reachability: &B5Reachability,
    ) -> Result<B5BinaryVHeapScan, B5RelocationRejection> {
        if self.mode == B5CollectionMode::Minor {
            let totals = minor_reachability_totals(source, reachability, true)?;
            return totals
                .binary_vheap
                .after_collection(self.mode, totals.young_binary_survivors);
        }
        match &self.literal_release {
            Some(release) => Ok(release.binary_vheap),
            None => reachability
                .binary_vheap
                .after_collection(self.mode, reachability.young_binary_survivors),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one collection plan binds source reachability, roots, policy, and release inputs before publication"
    )]
    fn prepare(
        source: &LiveB5Source<'_>,
        reachability: &B5Reachability,
        retained_fragment_starts: &[u8],
        retained_fragment_cold: &[u8],
        roots: &[ExecutionWord],
        mode: B5CollectionMode,
        released_area: Option<&ResidentLiteralArea>,
        faults: &RelocationFaultSelector,
        scratch: &mut RegionSetGcScratch,
    ) -> Result<Self, B5RelocationRejection> {
        faults.check(RelocationFaultPoint::BeforeCollectionPlan)?;
        if mode == B5CollectionMode::Minor {
            if released_area.is_some() {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            return Self::prepare_minor(source, reachability, retained_fragment_starts, scratch);
        }
        let release = released_area
            .map(|released| LiteralReleaseSelection::prepare(source, reachability, released))
            .transpose()?;
        let old_destination =
            collected_direct_destination(mode, HeapObjectAge::Old, release.is_some());
        let survivor_destination =
            collected_direct_destination(mode, HeapObjectAge::Survivor, release.is_some());
        let old = DirectCollectionPlan::prepare(
            source,
            DirectSpace::Old,
            0..source.descriptor.old_len,
            reachability.object_marks(DirectSpace::Old),
            old_destination,
            0,
            mode,
            false,
            DirectPlanBuffers::default(),
        )?;
        let survivor_end = source.descriptor.young_survivor_words;
        if survivor_end < source.descriptor.young_len
            && !matches!(
                source.start(DirectSpace::Young, survivor_end)?,
                DirectStartShape::Cons | DirectStartShape::Boxed
            )
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let survivor_offset = if survivor_destination == old_destination {
            old.live_words
        } else {
            0
        };
        let mut selected_marks = Vec::new();
        if let Some((_, selected, _)) = release.as_ref()
            && !retained_fragment_starts.is_empty()
        {
            selected_marks
                .try_reserve_exact(selected.len())
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            selected_marks.extend_from_slice(selected);
            for (mark, retained) in selected_marks
                .iter_mut()
                .zip(retained_fragment_starts.iter())
            {
                if *retained != 0 {
                    *mark = 0;
                }
            }
        }
        let young_survivors = DirectCollectionPlan::prepare(
            source,
            DirectSpace::Young,
            0..if release.is_some() {
                source.descriptor.young_len
            } else {
                survivor_end
            },
            if selected_marks.is_empty() {
                release.as_ref().map_or_else(
                    || reachability.object_marks(DirectSpace::Young),
                    |(_, released, _)| released.as_slice(),
                )
            } else {
                &selected_marks
            },
            survivor_destination,
            survivor_offset,
            mode,
            false,
            DirectPlanBuffers::default(),
        )?;
        let allocation_offset = [&old, &young_survivors]
            .into_iter()
            .filter(|plan| plan.destination_space == DirectSpace::Young)
            .try_fold(0_usize, |offset, plan| offset.checked_add(plan.live_words))
            .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        let mut ordinary_marks = Vec::new();
        if (!retained_fragment_starts.is_empty() || !retained_fragment_cold.is_empty())
            && (retained_fragment_starts.len() != source.descriptor.young_len
                || retained_fragment_cold.len() != source.descriptor.cold_len)
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        if !retained_fragment_starts.is_empty() {
            ordinary_marks
                .try_reserve_exact(source.descriptor.young_len)
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            ordinary_marks.extend_from_slice(release.as_ref().map_or_else(
                || reachability.object_marks(DirectSpace::Young),
                |(_, _, ordinary)| ordinary.as_slice(),
            ));
            for (mark, retained) in ordinary_marks
                .iter_mut()
                .zip(retained_fragment_starts.iter())
            {
                if *retained != 0 {
                    *mark = 0;
                }
            }
        }
        let young_allocations = DirectCollectionPlan::prepare(
            source,
            DirectSpace::Young,
            if release.is_some() { 0 } else { survivor_end }..source.descriptor.young_len,
            if ordinary_marks.is_empty() {
                release.as_ref().map_or_else(
                    || reachability.object_marks(DirectSpace::Young),
                    |(_, _, ordinary)| ordinary.as_slice(),
                )
            } else {
                &ordinary_marks
            },
            collected_direct_destination(mode, HeapObjectAge::Fresh, release.is_some()),
            allocation_offset,
            mode,
            false,
            DirectPlanBuffers::default(),
        )?;
        let retained_fragments = if retained_fragment_starts.is_empty() {
            None
        } else {
            let offset = allocation_offset
                .checked_add(young_allocations.live_words)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            Some(DirectCollectionPlan::prepare(
                source,
                DirectSpace::Young,
                if release.is_some() { 0 } else { survivor_end }..source.descriptor.young_len,
                retained_fragment_starts,
                DirectSpace::Young,
                offset,
                mode,
                true,
                DirectPlanBuffers::default(),
            )?)
        };

        let preserve_old = false;
        let mut destination_by_source_slot = Vec::new();
        destination_by_source_slot
            .try_reserve_exact(source.descriptor.cold_len)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        destination_by_source_slot.resize(source.descriptor.cold_len, COLLECTION_UNMAPPED);
        let mut destination_generations = Vec::new();
        let mut record_kinds = Vec::new();

        let survivor_count = reachability
            .descriptors
            .iter()
            .filter(|mark| **mark != 0)
            .count();
        destination_generations
            .try_reserve_exact(survivor_count)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        record_kinds
            .try_reserve_exact(survivor_count)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        for (source_index, destination_entry) in destination_by_source_slot.iter_mut().enumerate() {
            let (_, plan, _) = source.record_pointer(source_index)?;
            // A selected area binding disappears after its objects move.
            // Selected borrowed binary leases instead become owned Old
            // leases and must retain a destination for their windows.
            let released = plan.kind == DescriptorRecordKind::ResidentLiteralArea
                && release
                    .as_ref()
                    .is_some_and(|(selection, _, _)| selection.cold[source_index] != 0);
            if reachability.descriptors[source_index] == 0 || released {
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
            record_kinds.push(plan.kind);
        }

        let mut selected_cold = Vec::new();
        selected_cold
            .try_reserve_exact(retained_fragment_cold.len())
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        selected_cold.extend_from_slice(retained_fragment_cold);
        let mut collection = Self {
            young_survivors,
            young_allocations,
            retained_fragments,
            old,
            cold: ColdCollectionPlan {
                minor: None,
                destination_by_source_slot,
                destination_generations,
                record_kinds,
            },
            mode,
            literal_release: release.map(|(selection, _, _)| selection),
            literal_area_forwarding: LiteralAreaForwarding::default(),
            preserve_old,
            retain_young: false,
            retained_fragment_cold: selected_cold,
        };
        if let Some(released) = released_area {
            collection.prepare_literal_area_forwarding(source, reachability, roots, released)?;
        }
        Ok(collection)
    }

    pub(super) fn direct(&self, space: DirectSpace, index: usize) -> &DirectCollectionPlan {
        if space == DirectSpace::Young
            && self.retained_fragments.as_ref().is_some_and(|retained| {
                index >= retained.source_start
                    && index < retained.source_end
                    && retained.destination_by_source_start[index - retained.source_start]
                        != COLLECTION_UNMAPPED
            })
        {
            return self
                .retained_fragments
                .as_ref()
                .expect("checked retained plan");
        }
        match space {
            DirectSpace::Young
                if index < self.young_survivors.source_end
                    && (self.literal_release.is_none()
                        || self.young_survivors.destination_by_source_start[index]
                            != COLLECTION_UNMAPPED) =>
            {
                &self.young_survivors
            }
            DirectSpace::Young => &self.young_allocations,
            DirectSpace::Old => &self.old,
        }
    }

    fn direct_plans(&self) -> impl Iterator<Item = &DirectCollectionPlan> {
        [&self.old, &self.young_survivors, &self.young_allocations]
            .into_iter()
            .chain(self.retained_fragments.as_ref())
    }

    fn destination_live_words(&self, space: DirectSpace) -> Result<usize, B5RelocationRejection> {
        let mut words = 0_usize;
        for plan in self.direct_plans() {
            if plan.destination_space == space {
                words = words
                    .checked_add(plan.live_words)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            }
        }
        words = words
            .checked_add(self.literal_area_forwarding.words_in(space)?)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        Ok(words)
    }

    pub(super) fn destination_start(
        &self,
        space: DirectSpace,
        index: usize,
    ) -> DirectStartMetadata {
        for plan in self.direct_plans() {
            if plan.destination_space != space || index < plan.destination_offset {
                continue;
            }
            if let Some(shape) = plan
                .destination_starts
                .get(index - plan.destination_offset)
                .copied()
            {
                return shape;
            }
        }
        if let Some(shape) = self.literal_area_forwarding.start_metadata(space, index) {
            return shape;
        }
        DirectStartMetadata::heap(DirectStartShape::Vacant)
    }

    fn replacement_descriptor(
        &self,
        source: &LiveB5Source<'_>,
        young_capacity_floor: usize,
    ) -> Result<CanonicalDescriptor, B5RelocationRejection> {
        let young_len = self.destination_live_words(DirectSpace::Young)?;
        let old_len = self.destination_live_words(DirectSpace::Old)?;
        let cold_len = if self.mode == B5CollectionMode::Minor {
            source.descriptor.cold_len
        } else {
            self.cold.record_kinds.len()
        };
        let empty = young_len == 0 && old_len == 0 && cold_len == 0;
        if self.mode != B5CollectionMode::Preserve
            && empty
            && !(self.mode == B5CollectionMode::Minor && self.preserve_old)
        {
            return Ok(CanonicalDescriptor {
                young_capacity: if matches!(
                    self.mode,
                    B5CollectionMode::Minor | B5CollectionMode::Full
                ) {
                    young_capacity_floor
                } else {
                    0
                },
                ..CanonicalDescriptor::default()
            });
        }
        let (young_capacity, old_capacity) = match self.mode {
            B5CollectionMode::Preserve => (
                source.descriptor.young_capacity.max(young_len),
                physical_old_capacity(
                    source.descriptor.old_capacity,
                    old_len,
                    source.descriptor.young_capacity.max(young_len),
                )?,
            ),
            B5CollectionMode::Minor => {
                let next_young = source.descriptor.young_capacity.max(young_capacity_floor);
                (
                    next_young,
                    physical_old_capacity(
                        source.descriptor.old_capacity,
                        old_len,
                        if source.descriptor.old_capacity == 0 {
                            if young_capacity_floor > 0 {
                                next_young.saturating_mul(2)
                            } else {
                                next_young
                            }
                        } else {
                            young_len
                        },
                    )?,
                )
            }
            B5CollectionMode::Full => (
                source
                    .descriptor
                    .young_capacity
                    .max(young_len)
                    .max(young_capacity_floor),
                0,
            ),
            B5CollectionMode::Hibernate => (young_len, 0),
        };
        Ok(CanonicalDescriptor {
            young_len,
            young_fragment_words: self
                .direct_plans()
                .filter(|plan| plan.destination_space == DirectSpace::Young)
                .try_fold(0_usize, |words, plan| {
                    words.checked_add(plan.fragment_words)
                })
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?,
            young_survivor_words: match self.mode {
                B5CollectionMode::Preserve if self.literal_release.is_some() => {
                    young_len
                        - self
                            .retained_fragments
                            .as_ref()
                            .map_or(0, |plan| plan.live_words)
                }
                B5CollectionMode::Preserve => self.young_survivors.live_words,
                _ => {
                    young_len
                        - self
                            .retained_fragments
                            .as_ref()
                            .map_or(0, |plan| plan.live_words)
                }
            },
            young_capacity,
            old_len,
            old_capacity,
            cold_len,
            cold_capacity: if self.mode == B5CollectionMode::Hibernate {
                cold_len
            } else {
                source.descriptor.cold_capacity.max(cold_len)
            },
        })
    }

    pub(super) fn relocated_binary_generation(
        &self,
        source_index: usize,
        source: HeapObjectAge,
    ) -> BinaryLeaseGeneration {
        self.relocated_age(source_index, source).binary_generation()
    }

    pub(super) fn releases_cold(&self, source_index: usize) -> bool {
        self.literal_release
            .as_ref()
            .is_some_and(|release| release.cold[source_index] != 0)
    }

    pub(super) fn relocated_age(
        &self,
        source_index: usize,
        source: HeapObjectAge,
    ) -> HeapObjectAge {
        if self.retained_cold_mark(source_index) == RETAINED_LITERAL_AREA_BINDING {
            // Only the typed literal binding gate can admit this mark. Its
            // immutable external graph has no Young process children. Follow
            // ordinary heap aging so a grafted head and binding stay co-aged.
            if self.releases_cold(source_index) {
                HeapObjectAge::Old
            } else {
                source.after_collection(self.mode)
            }
        } else if self.retained_cold_mark(source_index) != 0 {
            HeapObjectAge::Fresh
        } else if self.releases_cold(source_index) {
            HeapObjectAge::Old
        } else {
            source.after_collection(self.mode)
        }
    }

    pub(super) fn relocated_placement(
        &self,
        source_index: usize,
        source: HeapObjectPlacement,
    ) -> HeapObjectPlacement {
        if self.retained_cold_mark(source_index) != 0 {
            HeapObjectPlacement::Fragment
        } else {
            source.after_collection(self.mode)
        }
    }
}

impl LiteralReleaseSelection {
    fn prepare(
        source: &LiveB5Source<'_>,
        reachability: &B5Reachability,
        released: &ResidentLiteralArea,
    ) -> Result<(Self, Vec<u8>, Vec<u8>), B5RelocationRejection> {
        if !released.is_retiring()
            || released.outstanding_admissions() != 0
            || source.descriptor.old_len != 0
            || source.descriptor.young_survivor_words > source.descriptor.young_len
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let mut selected = Vec::new();
        let mut ordinary = Vec::new();
        let mut cold = Vec::new();
        selected
            .try_reserve_exact(source.descriptor.young_len)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        selected.resize(source.descriptor.young_len, 0);
        ordinary
            .try_reserve_exact(source.descriptor.young_len)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        ordinary.extend_from_slice(reachability.object_marks(DirectSpace::Young));
        cold.try_reserve_exact(source.descriptor.cold_len)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        cold.resize(source.descriptor.cold_len, 0);
        for (index, selected) in cold.iter_mut().enumerate() {
            let (_, plan, record) = source.record_pointer(index)?;
            if plan.kind == DescriptorRecordKind::ResidentLiteralArea
                && record.literal_area().same_source(released)
            {
                *selected = 1;
            }
        }
        let binary_vheap = reachability.binary_vheap;

        Ok((
            Self {
                area: released.clone(),
                cold,
                binary_vheap,
            },
            selected,
            ordinary,
        ))
    }
}

pub(super) fn collected_descriptor_generation(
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
    #[allow(
        clippy::too_many_arguments,
        reason = "one direct plan binds a source range and marks to its destination and retention policy"
    )]
    fn prepare(
        source: &LiveB5Source<'_>,
        space: DirectSpace,
        source_range: core::ops::Range<usize>,
        marks: &[u8],
        destination_space: DirectSpace,
        destination_offset: usize,
        mode: B5CollectionMode,
        retain_fragment: bool,
        buffers: DirectPlanBuffers,
    ) -> Result<Self, B5RelocationRejection> {
        let live_len = direct_live_len(source, space);
        if marks.len() != live_len
            || source_range.start > source_range.end
            || source_range.end > live_len
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let DirectPlanBuffers {
            destinations: mut destination_by_source_start,
            starts: mut destination_starts,
            spans: mut live_spans,
        } = buffers;
        reserve_gc_buffer(&mut destination_by_source_start, source_range.len())?;
        destination_by_source_start.resize(source_range.len(), COLLECTION_UNMAPPED);
        reserve_gc_buffer(&mut destination_starts, source_range.len())?;

        // Range boundaries remain allocation boundaries even when the first
        // allocation is dead. The trace already validates every marked start.
        if !source_range.is_empty() {
            if direct_object_end(source, space, source_range.start)? > source_range.end {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            if source_range.end < live_len
                && !matches!(
                    source.start_metadata(space, source_range.end)?.shape,
                    DirectStartShape::Boxed | DirectStartShape::Cons
                )
            {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
        }
        let mut live_objects = 0_usize;
        let mut fragment_words = 0_usize;
        for (local_index, mark) in marks[source_range.clone()].iter().copied().enumerate() {
            if mark == 0 {
                continue;
            }
            let source_index = source_range.start + local_index;
            let mut start = source.start_metadata(space, source_index)?;
            if !retain_fragment {
                start.placement = start.placement.after_collection(mode);
            }
            let end = direct_object_end(source, space, source_index)?;
            if end > source_range.end {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let span = end
                .checked_sub(source_index)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            if retain_fragment
                && (start.placement != HeapObjectPlacement::Fragment
                    || space != DirectSpace::Young
                    || source_index < source.descriptor.young_survivor_words)
            {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let destination_index = destination_offset
                .checked_add(destination_starts.len())
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            destination_by_source_start[source_index - source_range.start] = destination_index;
            grow_gc_buffer(&mut live_spans)?;
            live_spans.push((source_index, end));
            if start.placement == HeapObjectPlacement::Fragment {
                fragment_words = fragment_words
                    .checked_add(span)
                    .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
            }
            destination_starts.push(start);
            destination_starts.extend(std::iter::repeat_n(
                DirectStartMetadata::heap(DirectStartShape::Interior),
                span.saturating_sub(1),
            ));
            live_objects = live_objects
                .checked_add(1)
                .ok_or(B5BuildRejection::InvalidAllocationLayout)?;
        }
        let live_words = destination_starts.len();
        Ok(Self {
            source_space: space,
            source_start: source_range.start,
            source_end: source_range.end,
            destination_by_source_start,
            destination_starts,
            live_spans,
            destination_space,
            destination_offset,
            live_words,
            fragment_words,
            live_objects,
        })
    }
}

#[inline(always)]
pub(super) fn direct_live_len(source: &LiveB5Source<'_>, space: DirectSpace) -> usize {
    match space {
        DirectSpace::Young => source.descriptor.young_len,
        DirectSpace::Old => source.descriptor.old_len,
    }
}

impl LiveB5Source<'_> {
    pub(super) fn direct_float_bits(
        &self,
        space: DirectSpace,
        index: usize,
        header: crate::execution_word::ObjectHeader,
    ) -> Result<u64, B5RelocationRejection> {
        if self.start(space, index)? != DirectStartShape::Boxed
            || header.kind() != ObjectKind::Float
            || header.payload_words() != 1
        {
            return Err(B5RelocationRejection::InvalidDirectFloat { space, index });
        }
        let end = index
            .checked_add(2)
            .filter(|end| *end <= direct_live_len(self, space))
            .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
        self.core
            .direct(space)
            .validate_interior_range(space, index + 1, end)?;
        let bits = self.word(space, index + 1)?.raw();
        if !f64::from_bits(bits).is_finite() {
            return Err(B5RelocationRejection::InvalidDirectFloat { space, index });
        }
        Ok(bits)
    }
}

#[inline(always)]
pub(super) fn direct_object_end(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
) -> Result<usize, B5RelocationRejection> {
    let live_len = direct_live_len(source, space);
    let direct = source.core.direct(space);
    match direct.start(index)?.shape {
        DirectStartShape::Cons => {
            let end = index
                .checked_add(2)
                .filter(|end| *end <= live_len)
                .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent { space, index })?;
            direct.validate_interior_range(space, index + 1, end)?;
            Ok(end)
        }
        DirectStartShape::Boxed => {
            let header = match direct.word(index)?.decode_control() {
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
            direct.validate_interior_range(space, index + 1, end)?;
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

fn literal_reachability_marks(
    _source: &LiveB5Source<'_>,
) -> Result<Option<B5Reachability>, B5RelocationRejection> {
    Ok(None)
}

pub(super) fn semantic_heap_observation(
    owner: &RegionSetOwner,
    marks: Option<&B5Reachability>,
    binary_placement: Option<HeapObjectPlacement>,
    qualified_core: Option<&RegionSetCore>,
) -> Result<(RegionSetHeapWordObservation, [usize; 2]), B5RelocationRejection> {
    let source = LiveB5Source::open_detach_in(owner, qualified_core)?;
    let literal_marks = literal_reachability_marks(&source)?;
    let mut words = RegionSetHeapWordObservation::default();
    let mut binaries = [0usize; 2];
    for (space, len) in [
        (DirectSpace::Young, source.descriptor.young_len),
        (DirectSpace::Old, source.descriptor.old_len),
    ] {
        let mut index = 0usize;
        while index < len {
            let end = direct_object_end(&source, space, index)?;
            let metadata = source.start_metadata(space, index)?;
            if !metadata.private_map_allocation {
                source.direct_root_word(space, index)?;
            }
            let is_literal = literal_marks
                .as_ref()
                .is_some_and(|lit| lit.object_marks(space)[index] == 1);
            if marks.is_none_or(|marks| marks.object_marks(space)[index] == 1) && !is_literal {
                let count = direct_object_heap_words(&source, space, index, end)?;
                let age = match space {
                    DirectSpace::Old => HeapObjectAge::Old,
                    DirectSpace::Young if index < source.descriptor.young_survivor_words => {
                        HeapObjectAge::Survivor
                    }
                    DirectSpace::Young => HeapObjectAge::Fresh,
                };
                words.include_cold(age, metadata.placement, count)?;
            }
            index = end;
        }
    }
    let (owner_generation, scope_epoch) = owner.owner_identity()?;
    for index in 0..source.descriptor.cold_len {
        let (slot, plan, record) = source.record_pointer(index)?;
        let is_literal = literal_marks
            .as_ref()
            .is_some_and(|lit| lit.descriptors[index] == 1);
        if marks.is_some_and(|marks| marks.descriptors[index] == 0) || is_literal {
            continue;
        }
        if plan.kind == DescriptorRecordKind::ResidentFun {
            let fun = record.fun();
            fun.validate_marker(source.marker())?;
            let count = fun
                .carrier
                .heap_words(fun.children.len())
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            words.include_cold(slot.age, slot.placement, count)?;
            continue;
        }
        match plan.kind {
            DescriptorRecordKind::ResidentMagicRef => {
                let magic = record.magic_ref();
                magic
                    .validate_marker(source.marker())
                    .map_err(DescriptorPayloadRejection::MagicRef)?;
                if binary_placement.is_none_or(|placement| placement == slot.placement) {
                    let generation =
                        usize::from(slot.age.binary_generation() == BinaryLeaseGeneration::Old);
                    binaries[generation] = binaries[generation]
                        .checked_add(magic.policy_credited_words())
                        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                }
            }
            DescriptorRecordKind::ResidentMatchContext => record
                .match_context()
                .validate_cursor()
                .map_err(DescriptorPayloadRejection::MatchContext)?,
            DescriptorRecordKind::ResidentNativeRecord => record.native_record().validate()?,
            DescriptorRecordKind::ResidentResource => {}
            _ => {
                // Remaining selected families use their qualified projection below.
                if !matches!(
                    plan.kind,
                    DescriptorRecordKind::ResidentRef
                        | DescriptorRecordKind::ResidentPort
                        | DescriptorRecordKind::ResidentPid
                        | DescriptorRecordKind::ResidentBinaryLease
                ) {
                    continue;
                }
                // Keep the existing projection path for those families.
                let reference = DescriptorReference {
                    one_based_slot: NonZeroU32::new(
                        u32::try_from(index + 1)
                            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
                    )
                    .unwrap(),
                    owner_generation,
                    scope_epoch,
                    generation: slot.generation,
                    kind: plan.kind,
                };
                let value = owner
                    .project_descriptor_at_checked_locus(reference, slot, plan.kind, record)?;
                let count = match value {
                    ResidentDescriptorView::Ref(value) => {
                        usize::try_from(value.identity.beam_heap_words()).unwrap()
                    }
                    ResidentDescriptorView::Port(value) => {
                        usize::try_from(value.identity.beam_heap_words()).unwrap()
                    }
                    ResidentDescriptorView::Pid(value) => {
                        usize::try_from(value.identity.beam_heap_words()).unwrap()
                    }
                    ResidentDescriptorView::BinaryLease(value) => {
                        if value.borrowed_immutable() {
                            continue;
                        }
                        let generation =
                            usize::from(value.generation() == BinaryLeaseGeneration::Old);
                        if binary_placement.is_none_or(|placement| placement == slot.placement) {
                            binaries[generation] = binaries[generation]
                                .checked_add(value.policy_credited_words())
                                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                        }
                        if value.purpose() == BinaryLeasePurpose::Ordinary {
                            3
                        } else {
                            0
                        }
                    }
                    _ => unreachable!("the selected qualified record has a semantic extent"),
                };
                words.include_cold(slot.age, slot.placement, count)?;
                continue;
            }
        }
        words.include_cold(slot.age, slot.placement, record.ordinary_heap_words()?)?;
        continue;
    }
    Ok((words, binaries))
}

impl RegionSetOwner {
    /// Observe current semantic words and binary descriptors under complete roots.
    ///
    /// Returns visible generation words, all allocated Fragment words for
    /// process memory, and young/old binary payload words exclusive to the
    /// original Inbox range. Its boolean is the original off-heap queue mode.
    /// Off-heap unread words and binary credit stay excluded across placements.
    /// On-heap unread words remain visible, while only exclusive Fragment
    /// binary credit is hidden. Ordinary shared references stay attributed.
    ///
    /// # Errors
    /// Returns domain, root, range, scratch or original storage refusal.
    #[doc(hidden)]
    pub fn heap_word_observation_for_roots(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        inbox: Option<(RegionSetCollectionRootRange, bool)>,
    ) -> Result<(RegionSetHeapWordObservation, usize, [usize; 2]), RegionSetCollectionRejection>
    {
        if let Some((range, _)) = inbox
            && range.checked_end(roots.len()).is_none()
        {
            return Err(RegionSetCollectionRejection::RootRange {
                start: range.start,
                len: range.len,
                roots: roots.len(),
            });
        }
        self.heap_word_observation_by_placement(
            lease,
            roots,
            |index| match inbox {
                Some((range, true)) if index >= range.start && index < range.start + range.len => {
                    RegionSetHeapRootPlacement::OffHeap
                }
                Some((range, false)) if index >= range.start && index < range.start + range.len => {
                    RegionSetHeapRootPlacement::OnHeapFragment
                }
                _ => RegionSetHeapRootPlacement::Ordinary,
            },
            &literal_area_scan::NoRetainedFragments,
        )
    }

    /// Observe mixed committed message placement from one sealed root view.
    /// Exact off-heap receipts add attached garbage after ordinary and on-heap
    /// roots have claimed any shared allocations.
    #[doc(hidden)]
    pub fn heap_word_observation_for_roots_with_placements(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        placements: Option<&[RegionSetHeapRootPlacement]>,
        fragments: &dyn RegionSetRetainedFragmentSource,
    ) -> Result<(RegionSetHeapWordObservation, usize, [usize; 2]), RegionSetCollectionRejection>
    {
        if let Some(placements) = placements
            && placements.len() != roots.len()
        {
            return Err(RegionSetCollectionRejection::RootRange {
                start: 0,
                len: placements.len(),
                roots: roots.len(),
            });
        }
        if placements.is_none() && fragments.retained_fragment_count() != 0 {
            return Err(RegionSetCollectionRejection::DeferredSourceChanged);
        }
        self.heap_word_observation_by_placement(
            lease,
            roots,
            |index| placements.map_or(RegionSetHeapRootPlacement::Ordinary, |rows| rows[index]),
            fragments,
        )
    }

    fn heap_word_observation_by_placement(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        placement: impl Fn(usize) -> RegionSetHeapRootPlacement,
        fragments: &dyn RegionSetRetainedFragmentSource,
    ) -> Result<(RegionSetHeapWordObservation, usize, [usize; 2]), RegionSetCollectionRejection>
    {
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetCollectionRejection::TermDomain)?;
        for (index, root) in roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|rejection| RegionSetCollectionRejection::Root { index, rejection })?;
        }
        let result = (|| {
            let mut visible = self.heap_word_observation();
            let mut excluded_binary = [0usize; 2];
            let fragment_words = visible.young_fragment_words;
            let has_on_heap = (0..roots.len())
                .any(|index| placement(index) == RegionSetHeapRootPlacement::OnHeapFragment);
            let has_off_heap = fragments.retained_fragment_count() != 0
                || (0..roots.len())
                    .any(|index| placement(index) == RegionSetHeapRootPlacement::OffHeap);
            if has_on_heap
                || has_off_heap
                || fragments
                    .attached_fragment_count()
                    .is_some_and(|count| count != 0)
            {
                let source = LiveB5Source::open(self)?;
                let (mut marks, mut pending, bound) =
                    new_b5_reachability_trace(&source, roots.len())?;
                let mut cursor = 0usize;
                extend_b5_reachability(
                    &source,
                    &mut marks,
                    &mut pending,
                    &mut cursor,
                    bound,
                    roots
                        .iter()
                        .copied()
                        .enumerate()
                        .filter(|(index, _)| {
                            placement(*index) == RegionSetHeapRootPlacement::Ordinary
                        })
                        .map(|(index, word)| (word, RelocationWordLocation::Root(index))),
                )?;
                if has_on_heap {
                    let (_, ordinary_binary) = semantic_heap_observation(
                        self,
                        Some(&marks),
                        Some(HeapObjectPlacement::Fragment),
                        None,
                    )?;
                    extend_b5_reachability(
                        &source,
                        &mut marks,
                        &mut pending,
                        &mut cursor,
                        bound,
                        roots
                            .iter()
                            .copied()
                            .enumerate()
                            .filter_map(|(index, word)| {
                                (placement(index) == RegionSetHeapRootPlacement::OnHeapFragment)
                                    .then_some((word, RelocationWordLocation::Root(index)))
                            }),
                    )?;
                    let (_, on_heap_binary) = semantic_heap_observation(
                        self,
                        Some(&marks),
                        Some(HeapObjectPlacement::Fragment),
                        None,
                    )?;
                    for generation in 0..2 {
                        excluded_binary[generation] = on_heap_binary[generation]
                            .checked_sub(ordinary_binary[generation])
                            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                    }
                }
                if has_off_heap {
                    let (normal, normal_binary) =
                        semantic_heap_observation(self, Some(&marks), None, None)?;
                    extend_b5_reachability(
                        &source,
                        &mut marks,
                        &mut pending,
                        &mut cursor,
                        bound,
                        roots
                            .iter()
                            .copied()
                            .enumerate()
                            .filter_map(|(index, word)| {
                                (placement(index) == RegionSetHeapRootPlacement::OffHeap)
                                    .then_some((word, RelocationWordLocation::Root(index)))
                            }),
                    )?;
                    let _ = extend_retained_fragment_reachability(&source, &mut marks, fragments)?;
                    let (combined, combined_binary) =
                        semantic_heap_observation(self, Some(&marks), None, None)?;
                    let exclusive = combined.checked_difference(normal)?;
                    visible = visible.checked_difference(exclusive)?;
                    for generation in 0..2 {
                        excluded_binary[generation] = excluded_binary[generation]
                            .checked_add(
                                combined_binary[generation]
                                    .checked_sub(normal_binary[generation])
                                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                            )
                            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                    }
                }
                let untraced = untraced_attached_binary_credit(&source, &marks, fragments)?;
                for generation in 0..2 {
                    excluded_binary[generation] = excluded_binary[generation]
                        .checked_add(untraced[generation])
                        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                }
            }
            Ok((visible, fragment_words, excluded_binary))
        })();
        result.map_err(map_production_collection_rejection)
    }
}

pub(super) fn collect_live_binary_process_info(
    owner: &RegionSetOwner,
) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    let Ok(source) = LiveB5Source::open_detach_in(owner, None) else {
        return out;
    };
    let literal_marks = literal_reachability_marks(&source).ok().flatten();
    let Ok((owner_generation, scope_epoch)) = owner.owner_identity() else {
        return out;
    };
    for index in 0..source.descriptor.cold_len {
        let Ok((slot, plan, record)) = source.record_pointer(index) else {
            continue;
        };
        let is_literal = literal_marks
            .as_ref()
            .is_some_and(|lit| lit.descriptors[index] == 1);
        if is_literal {
            continue;
        }
        if plan.kind != DescriptorRecordKind::ResidentBinaryLease {
            continue;
        }
        let Some(one_based_slot) = u32::try_from(index + 1).ok().and_then(NonZeroU32::new) else {
            continue;
        };
        let reference = DescriptorReference {
            one_based_slot,
            owner_generation,
            scope_epoch,
            generation: slot.generation,
            kind: plan.kind,
        };
        if let Ok(ResidentDescriptorView::BinaryLease(lease)) =
            owner.project_descriptor_at_checked_locus(reference, slot, plan.kind, record)
            && !lease.borrowed_immutable()
            && lease.purpose() != BinaryLeasePurpose::TemporaryInline
        {
            let info = lease.owner().refc_info();
            out.push((info.id, info.size, info.refcount));
        }
    }
    out
}
