//! Original generational root storage for selected yielding BIFs.
//!
//! Continuations retain opaque IDs. Their original process execution owner
//! inventories the occupied words and transfers this slab with that owner.
//! This module performs no dispatch, result publication or term allocation.

use dreamvm_term::{ExecutionWord as ProcessWord, PreparedMapUpdateCandidateSemanticWorkspace};

pub struct ResidentYieldingRootSlot {
    generation: core::num::NonZeroU64,
    value: Option<ProcessWord>,
    previous_free: Option<usize>,
    next_free: Option<usize>,
}

impl ResidentYieldingRootSlot {
    pub fn new(generation: core::num::NonZeroU64, value: Option<ProcessWord>) -> Self {
        Self {
            generation,
            value,
            previous_free: None,
            next_free: None,
        }
    }
}

/// Process-owned stable root storage for one selected yielding continuation.
///
/// Only occupied slots are resident roots. Releasing a slot never allocates;
/// its generation advances only when a later operation successfully reuses
/// it. A slot whose generation reached `u64::MAX` is permanently unavailable,
/// so neither slot nor wrapper identity can wrap onto a stale ID.
pub struct ResidentYieldingRootSlab {
    wrapper_generation: core::num::NonZeroU64,
    slots: Vec<ResidentYieldingRootSlot>,
    occupied: usize,
    free_head: Option<usize>,
    // Counts only, never a second word owner. Prefix work is bounded by the
    // machine index width even when the continuation retains a large slab.
    occupancy_index: Vec<usize>,
    #[cfg(test)]
    fail_next_index_reserve: bool,
    #[cfg(test)]
    fail_output_batch_reserve: Option<u8>,
}

impl ResidentYieldingRootSlab {
    pub fn storage_extent(&self) -> usize {
        self.slots.len()
    }

    pub fn wrapper_generation(&self) -> core::num::NonZeroU64 {
        self.wrapper_generation
    }

    pub fn word_mut(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<&mut ProcessWord, dreamvm_error::YieldingResumeFailure> {
        let index = self.validate(root)?;
        self.slots[index]
            .value
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)
    }

    pub fn pop_list_root(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingListCell, dreamvm_error::YieldingResumeFailure> {
        let head = self.retain(source)?;
        let projected = {
            let (source_slot, head_slot) = self.slots_mut(source, head)?;
            scope.project_list_cell_into(source_slot, head_slot)
        };
        match projected {
            Ok(dreamvm_term::RegionSetResidentListCell::Cons) => {
                Ok(dreamvm_error::YieldingListCell::Cons { head })
            }
            Ok(dreamvm_term::RegionSetResidentListCell::Nil) => {
                self.release(head)?;
                Ok(dreamvm_error::YieldingListCell::Nil)
            }
            Ok(dreamvm_term::RegionSetResidentListCell::Improper) => {
                self.release(head)?;
                Ok(dreamvm_error::YieldingListCell::Improper)
            }
            Err(_) => {
                self.release(head)?;
                Err(dreamvm_error::YieldingResumeFailure::Projection)
            }
        }
    }

    pub fn drain_byte_list_prefix(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        list_root: dreamvm_error::YieldingRootId,
        buf: &mut [u8],
    ) -> Result<usize, dreamvm_error::YieldingResumeFailure> {
        let source_slot = self.word_mut(list_root)?;
        scope
            .drain_byte_list_prefix_into(source_slot, buf)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    pub fn tuple_arity(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        tuple: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        let word = self.word(tuple)?;
        scope
            .with_term_ref(word, |term| term.tuple_arity())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    pub fn binary_len(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        let word = self.word(root)?;
        scope
            .with_term_ref(word, |term| term.binary_len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    // Return the sole slab and its separately ordered seed and argument IDs
    // together without introducing another root owner or allocation.
    #[allow(clippy::type_complexity)]
    pub fn prepare(
        wrapper_generation: core::num::NonZeroU64,
        start: &dreamvm_error::YieldingBifStart,
        arguments: &[ProcessWord],
        retain_arguments: bool,
        nil: ProcessWord,
    ) -> Result<
        (
            Self,
            Vec<dreamvm_error::YieldingRootId>,
            Box<[dreamvm_error::YieldingRootId]>,
        ),
        dreamvm_error::YieldingResumeFailure,
    > {
        let root_count = start.root_seed_count();
        let argument_root_count = if retain_arguments { arguments.len() } else { 0 };
        let total_root_count = root_count
            .checked_add(argument_root_count)
            .ok_or(dreamvm_error::YieldingResumeFailure::Allocation)?;
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(total_root_count)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        let mut ids = Vec::new();
        ids.try_reserve_exact(root_count)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        let mut argument_ids = Vec::new();
        argument_ids
            .try_reserve_exact(argument_root_count)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        let initial_generation = core::num::NonZeroU64::MIN;

        for index in 0..root_count {
            let value = match start.root_seed(index) {
                Some(dreamvm_error::YieldingRootSeed::Argument(argument)) => arguments
                    .get(argument)
                    .copied()
                    .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?,
                Some(dreamvm_error::YieldingRootSeed::Nil) => nil,
                None => return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot),
            };
            slots.push(ResidentYieldingRootSlot::new(
                initial_generation,
                Some(value),
            ));
            ids.push(dreamvm_error::YieldingRootId::from_resident_parts(
                wrapper_generation,
                index,
                initial_generation,
            ));
        }
        if start.root_seed(root_count).is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }

        for value in arguments.iter().copied().take(argument_root_count) {
            let index = slots.len();
            slots.push(ResidentYieldingRootSlot::new(
                initial_generation,
                Some(value),
            ));
            argument_ids.push(dreamvm_error::YieldingRootId::from_resident_parts(
                wrapper_generation,
                index,
                initial_generation,
            ));
        }

        Ok((
            Self::from_slots(wrapper_generation, slots)?,
            ids,
            argument_ids.into_boxed_slice(),
        ))
    }

    pub fn from_slots(
        wrapper_generation: core::num::NonZeroU64,
        slots: Vec<ResidentYieldingRootSlot>,
    ) -> Result<Self, dreamvm_error::YieldingResumeFailure> {
        let mut occupancy_index = Vec::new();
        occupancy_index
            .try_reserve_exact(slots.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        occupancy_index.extend(slots.iter().map(|slot| usize::from(slot.value.is_some())));
        for index in 1..=slots.len() {
            if let Some(parent) = index.checked_add(index & index.wrapping_neg())
                && parent <= slots.len()
            {
                let count = occupancy_index[index - 1];
                occupancy_index[parent - 1] += count;
            }
        }
        let occupied = slots.iter().filter(|slot| slot.value.is_some()).count();
        let mut slab = Self {
            wrapper_generation,
            slots,
            occupied,
            free_head: None,
            occupancy_index,
            #[cfg(test)]
            fail_next_index_reserve: false,
            #[cfg(test)]
            fail_output_batch_reserve: None,
        };
        for index in 0..slab.slots.len() {
            if slab.slots[index].value.is_none() {
                slab.link_free(index);
            }
        }
        Ok(slab)
    }

    fn link_free(&mut self, index: usize) {
        if self.slots[index].generation.get() == u64::MAX {
            return;
        }
        let next = self.free_head;
        self.slots[index].previous_free = None;
        self.slots[index].next_free = next;
        if let Some(next) = next {
            self.slots[next].previous_free = Some(index);
        }
        self.free_head = Some(index);
    }

    fn unlink_free(&mut self, index: usize) {
        if self.slots[index].generation.get() == u64::MAX {
            return;
        }
        let previous = self.slots[index].previous_free.take();
        let next = self.slots[index].next_free.take();
        if let Some(previous) = previous {
            self.slots[previous].next_free = next;
        } else {
            assert_eq!(
                self.free_head,
                Some(index),
                "a vacant reusable root is indexed"
            );
            self.free_head = next;
        }
        if let Some(next) = next {
            self.slots[next].previous_free = previous;
        }
    }

    fn prefix_occupied(&self, mut end: usize) -> usize {
        let mut count = 0;
        while end != 0 {
            count += self.occupancy_index[end - 1];
            end &= end - 1;
        }
        count
    }

    fn update_occupancy(&mut self, index: usize, occupied: bool) {
        let mut index = index + 1;
        while index <= self.occupancy_index.len() {
            if occupied {
                self.occupancy_index[index - 1] += 1;
            } else {
                self.occupancy_index[index - 1] -= 1;
            }
            let Some(next) = index.checked_add(index & index.wrapping_neg()) else {
                break;
            };
            index = next;
        }
    }

    pub fn validate(
        &self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<usize, dreamvm_error::YieldingResumeFailure> {
        let (wrapper_generation, index, slot_generation) = root.resident_parts();
        if wrapper_generation != self.wrapper_generation {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let Some(slot) = self.slots.get(index) else {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        };
        if slot.generation != slot_generation || slot.value.is_none() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        Ok(index)
    }

    pub fn word(
        &self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<ProcessWord, dreamvm_error::YieldingResumeFailure> {
        let index = self.validate(root)?;
        self.slots[index]
            .value
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)
    }

    pub fn slots_mut(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
    ) -> Result<(&mut ProcessWord, &mut ProcessWord), dreamvm_error::YieldingResumeFailure> {
        let left_index = self.validate(left)?;
        let right_index = self.validate(right)?;
        if left_index == right_index {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let (left_slot, right_slot) = if left_index < right_index {
            let (before_right, from_right) = self.slots.split_at_mut(right_index);
            (&mut before_right[left_index], &mut from_right[0])
        } else {
            let (before_left, from_left) = self.slots.split_at_mut(left_index);
            (&mut from_left[0], &mut before_left[right_index])
        };
        let left_value = left_slot
            .value
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let right_value = right_slot
            .value
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        Ok((left_value, right_value))
    }

    pub fn retain(
        &mut self,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        let value = self.word(source)?;
        self.insert(value)
    }

    pub fn insert(
        &mut self,
        value: ProcessWord,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.occupied
            .checked_add(1)
            .ok_or(dreamvm_error::YieldingResumeFailure::Allocation)?;
        if self.free_head.is_none() {
            self.slots
                .len()
                .checked_add(1)
                .ok_or(dreamvm_error::YieldingResumeFailure::Allocation)?;
            self.slots
                .try_reserve(1)
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
            #[cfg(test)]
            if core::mem::take(&mut self.fail_next_index_reserve) {
                return Err(dreamvm_error::YieldingResumeFailure::Allocation);
            }
            self.occupancy_index
                .try_reserve(1)
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        }
        Ok(self.insert_admitted(value))
    }

    /// Atomically promote a completed output's qualified words into this slab.
    ///
    /// The caller must keep the original heap's immutable read loan and joined
    /// holder claim through this operation. The destination IDs belong to its
    /// original output body and must be empty. All allocation and cardinality
    /// checks precede the first insertion; refusal publishes no root.
    ///
    /// # Errors
    /// Rejects a nonempty destination, overflow or capacity refusal without
    /// changing occupied roots or output IDs.
    #[doc(hidden)]
    pub fn insert_output_batch(
        &mut self,
        words: &[ProcessWord],
        ids: &mut Vec<dreamvm_error::YieldingRootId>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        if !ids.is_empty() {
            return Err(Failure::BackendInvariant);
        }
        self.slots
            .len()
            .checked_add(words.len())
            .ok_or(Failure::Allocation)?;
        self.occupied
            .checked_add(words.len())
            .ok_or(Failure::Allocation)?;
        #[cfg(test)]
        self.check_output_batch_reserve(0)?;
        self.slots
            .try_reserve(words.len())
            .map_err(|_| Failure::Allocation)?;
        #[cfg(test)]
        if core::mem::take(&mut self.fail_next_index_reserve) {
            return Err(Failure::Allocation);
        }
        #[cfg(test)]
        self.check_output_batch_reserve(1)?;
        self.occupancy_index
            .try_reserve(words.len())
            .map_err(|_| Failure::Allocation)?;
        #[cfg(test)]
        self.check_output_batch_reserve(2)?;
        ids.try_reserve(words.len())
            .map_err(|_| Failure::Allocation)?;
        for &word in words {
            ids.push(self.insert_admitted(word));
        }
        Ok(())
    }

    #[cfg(test)]
    fn check_output_batch_reserve(
        &mut self,
        point: u8,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.fail_output_batch_reserve == Some(point) {
            self.fail_output_batch_reserve = None;
            return Err(dreamvm_error::YieldingResumeFailure::Allocation);
        }
        Ok(())
    }

    // Both single insertion and completed output promotion admit every seat
    // before reaching this common, allocation-free publication engine.
    fn insert_admitted(&mut self, value: ProcessWord) -> dreamvm_error::YieldingRootId {
        if let Some(index) = self.free_head {
            let generation = core::num::NonZeroU64::new(self.slots[index].generation.get() + 1)
                .expect("the vacancy chain excludes exhausted generations");
            self.unlink_free(index);
            let slot = &mut self.slots[index];
            slot.generation = generation;
            slot.value = Some(value);
            self.update_occupancy(index, true);
            self.occupied += 1;
            return dreamvm_error::YieldingRootId::from_resident_parts(
                self.wrapper_generation,
                index,
                generation,
            );
        }

        let index = self.slots.len();
        let end = index
            .checked_add(1)
            .expect("root extent was admitted before publication");
        let begin = end - (end & end.wrapping_neg());
        let count = self.prefix_occupied(index) - self.prefix_occupied(begin) + 1;
        let generation = core::num::NonZeroU64::MIN;
        self.slots.push(ResidentYieldingRootSlot {
            generation,
            value: Some(value),
            previous_free: None,
            next_free: None,
        });
        self.occupancy_index.push(count);
        self.occupied = self
            .occupied
            .checked_add(1)
            .expect("yielding root occupancy overflowed");
        dreamvm_error::YieldingRootId::from_resident_parts(
            self.wrapper_generation,
            index,
            generation,
        )
    }

    pub fn release(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let index = self.validate(root)?;
        self.slots[index].value = None;
        self.update_occupancy(index, false);
        self.link_free(index);
        self.occupied = self
            .occupied
            .checked_sub(1)
            .expect("validated yielding root occupancy underflowed");
        Ok(())
    }

    pub fn take(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<ProcessWord, dreamvm_error::YieldingResumeFailure> {
        let index = self.validate(root)?;
        let value = self.slots[index]
            .value
            .take()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        self.update_occupancy(index, false);
        self.link_free(index);
        self.occupied = self
            .occupied
            .checked_sub(1)
            .expect("validated yielding root occupancy underflowed");
        Ok(value)
    }

    pub fn restore_taken(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        value: ProcessWord,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let (wrapper_generation, index, slot_generation) = root.resident_parts();
        let slot = self
            .slots
            .get_mut(index)
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper_generation != self.wrapper_generation
            || slot.generation != slot_generation
            || slot.value.is_some()
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        self.unlink_free(index);
        self.slots[index].value = Some(value);
        self.update_occupancy(index, true);
        self.occupied = self
            .occupied
            .checked_add(1)
            .expect("yielding root occupancy overflowed");
        Ok(())
    }

    pub fn root_count(&self) -> usize {
        self.occupied
    }

    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ProcessWord),
    ) {
        let mut observed = 0usize;
        for slot in &mut self.slots {
            if let Some(value) = slot.value.as_mut() {
                observed = observed
                    .checked_add(1)
                    .expect("yielding root observation overflowed");
                visit(value);
            }
        }
        assert_eq!(
            observed, self.occupied,
            "yielding root declaration diverged from occupied slab slots"
        );
    }

    pub fn category_ordinal(
        &self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<usize, dreamvm_error::YieldingResumeFailure> {
        let index = self.validate(root)?;
        Ok(self.prefix_occupied(index))
    }
}

/// Original resident semantic pair used by selected yielding primitives.
///
/// Execution owners inventory `semantic_roots` and preserve the exact source
/// IDs and workspace through collection and prepared owner transfer. Runtime
/// consumers lend these fields together under their original holder request;
/// the workspace never becomes a second word owner.
pub struct ResidentYieldingSemanticPair {
    pub identity: Option<(
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingSemanticPurpose,
    )>,
    pub semantic_roots: Vec<ProcessWord>,
    pub semantic_root_admission: Option<usize>,
    pub semantics: PreparedMapUpdateCandidateSemanticWorkspace,
    pub postcollection_left_category_ordinal: Option<usize>,
    pub postcollection_right_category_ordinal: Option<usize>,
}

impl Default for ResidentYieldingSemanticPair {
    fn default() -> Self {
        Self::new()
    }
}

impl ResidentYieldingSemanticPair {
    pub fn new() -> Self {
        Self {
            identity: None,
            semantic_roots: Vec::new(),
            semantic_root_admission: None,
            semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
            postcollection_left_category_ordinal: None,
            postcollection_right_category_ordinal: None,
        }
    }

    pub fn clear(&mut self) {
        self.identity = None;
        self.semantic_roots.clear();
        self.semantic_root_admission = None;
        self.semantics.clear();
        self.postcollection_left_category_ordinal = None;
        self.postcollection_right_category_ordinal = None;
    }
}

pub struct ResidentYieldingSemanticPairOwnerFlight {
    identity: Option<(
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingSemanticPurpose,
    )>,
    semantic_roots: Vec<ProcessWord>,
    semantic_root_admission: Option<usize>,
    semantics: dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceTransfer,
    postcollection_left_category_ordinal: Option<usize>,
    postcollection_right_category_ordinal: Option<usize>,
}
impl ResidentYieldingSemanticPair {
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (
            dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
            dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
        ),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let forward = scope
            .prepare_map_update_semantic_workspace_owner_transfer_storage(lease, &self.semantics)?;
        let inverse = scope
            .prepare_map_update_semantic_workspace_owner_rollback_storage(lease, &self.semantics)?;
        Ok((forward, inverse))
    }
    pub fn into_prepared_owner_transfer(
        self,
        storage: dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
    ) -> ResidentYieldingSemanticPairOwnerFlight {
        let ResidentYieldingSemanticPair {
            identity,
            semantic_roots,
            semantic_root_admission,
            semantics,
            postcollection_left_category_ordinal,
            postcollection_right_category_ordinal,
        } = self;
        ResidentYieldingSemanticPairOwnerFlight {
            identity,
            semantic_roots,
            semantic_root_admission,
            semantics: semantics.into_prepared_owner_transfer(storage),
            postcollection_left_category_ordinal,
            postcollection_right_category_ordinal,
        }
    }
}
impl ResidentYieldingSemanticPairOwnerFlight {
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        scope.prepare_map_update_semantic_workspace_owner_restore_storage(lease, &self.semantics)
    }
    pub fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        scope.validate_map_update_semantic_workspace_owner_restore(lease, &self.semantics)
    }
    pub fn into_prepared_owner_restore(
        self,
        storage: dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
    ) -> ResidentYieldingSemanticPair {
        let ResidentYieldingSemanticPairOwnerFlight {
            identity,
            semantic_roots,
            semantic_root_admission,
            semantics,
            postcollection_left_category_ordinal,
            postcollection_right_category_ordinal,
        } = self;
        ResidentYieldingSemanticPair {
            identity,
            semantic_roots,
            semantic_root_admission,
            semantics: semantics.into_prepared_owner_restore(storage),
            postcollection_left_category_ordinal,
            postcollection_right_category_ordinal,
        }
    }
}

impl ResidentYieldingSemanticPair {
    #[allow(clippy::too_many_arguments)]
    pub fn advance_activated_comparison(
        &mut self,
        roots: &mut ResidentYieldingRootSlab,
        loan: &mut dreamvm_term::RegionSetSemanticPairLoan<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: usize,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        allow_root_reservation: impl FnMut(usize) -> bool,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankStep,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.advance_comparison(
            roots,
            loan,
            lease,
            left,
            right,
            purpose,
            work_budget,
            Some(capability),
            allow_root_reservation,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn advance_resident_comparison(
        &mut self,
        roots: &mut ResidentYieldingRootSlab,
        loan: &mut dreamvm_term::RegionSetSemanticPairLoan<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: usize,
        allow_root_reservation: impl FnMut(usize) -> bool,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankStep,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.advance_comparison(
            roots,
            loan,
            lease,
            left,
            right,
            purpose,
            work_budget,
            None,
            allow_root_reservation,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_comparison(
        &mut self,
        roots: &mut ResidentYieldingRootSlab,
        loan: &mut dreamvm_term::RegionSetSemanticPairLoan<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: usize,
        capability: Option<&dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>>,
        allow_root_reservation: impl FnMut(usize) -> bool,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankStep,
        dreamvm_error::YieldingResumeFailure,
    > {
        use dreamvm_term::{PreparedLexicalSemanticOperandRef, PreparedLexicalSemanticPurpose};
        if matches!(
            purpose,
            dreamvm_error::YieldingSemanticPurpose::ExactHash
                | dreamvm_error::YieldingSemanticPurpose::FlatMapMerge
        ) || work_budget == 0
            || self.semantic_root_admission.is_some()
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let identity = (left, right, purpose);
        match self.identity {
            None if self.semantics.is_clear() && self.semantic_roots.is_empty() => {
                roots.validate(left)?;
                roots.validate(right)?;
                self.identity = Some(identity);
            }
            Some(retained) if retained == identity => {}
            _ => return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot),
        }
        let left_word = roots.word(left)?;
        let right_word = roots.word(right)?;
        let purpose = match purpose {
            dreamvm_error::YieldingSemanticPurpose::ExactEquality => {
                PreparedLexicalSemanticPurpose::ExactEquality
            }
            dreamvm_error::YieldingSemanticPurpose::ArithmeticOrder => {
                PreparedLexicalSemanticPurpose::ArithmeticOrder
            }
            dreamvm_error::YieldingSemanticPurpose::TotalOrder => {
                PreparedLexicalSemanticPurpose::TotalOrder
            }
            dreamvm_error::YieldingSemanticPurpose::MapValue => {
                PreparedLexicalSemanticPurpose::GetMapElements
            }
            dreamvm_error::YieldingSemanticPurpose::ExactHash => {
                unreachable!("hash remains on its rooted operation path")
            }
            dreamvm_error::YieldingSemanticPurpose::FlatMapMerge => {
                unreachable!("merge reuse owns its separate operation")
            }
        };
        let progress = match capability {
            Some(capability) => loan.advance_lexical_with_resident_root_bank(
                lease,
                roots.wrapper_generation().get(),
                &mut self.semantics,
                [left_word, right_word],
                &mut self.semantic_roots,
                capability,
                purpose,
                PreparedLexicalSemanticOperandRef::Resident(left_word),
                Some(0),
                None,
                PreparedLexicalSemanticOperandRef::Resident(right_word),
                Some(1),
                None,
                work_budget,
                allow_root_reservation,
            ),
            None => loan.advance_resident_with_root_bank(
                lease,
                roots.wrapper_generation().get(),
                &mut self.semantics,
                [left_word, right_word],
                &mut self.semantic_roots,
                purpose,
                work_budget,
                allow_root_reservation,
            ),
        };
        match progress {
            Ok(step) => Ok(step),
            Err(failure) => {
                self.clear();
                match failure {
                    dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankFailure::Plan(
                        dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                    ) => Err(dreamvm_error::YieldingResumeFailure::Allocation),
                    dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankFailure::Plan(_)
                    | dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankFailure::Candidate(
                        _,
                    ) => Err(dreamvm_error::YieldingResumeFailure::Projection),
                    dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankFailure::RootAdmission(
                        _,
                    ) => Err(dreamvm_error::YieldingResumeFailure::InvalidRoot),
                    dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankFailure::RootFulfillment(
                        dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                    ) => Err(dreamvm_error::YieldingResumeFailure::Allocation),
                    dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankFailure::RootFulfillment(
                        _,
                    ) => Err(dreamvm_error::YieldingResumeFailure::RootInventory),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::num::NonZeroU64;
    use dreamvm_error::{YieldingResumeFailure, YieldingRootId};

    fn root(wrapper: u64, slot: usize, generation: u64) -> YieldingRootId {
        YieldingRootId::from_resident_parts(
            NonZeroU64::new(wrapper).unwrap(),
            slot,
            NonZeroU64::new(generation).unwrap(),
        )
    }

    #[test]
    fn installed_roots_reject_foreign_released_and_stale_ids() {
        let proof = dreamvm_term::execution_word_proof();
        let value = proof.small(17).unwrap();
        let wrapper = NonZeroU64::new(7).unwrap();
        let mut slab = ResidentYieldingRootSlab::from_slots(
            wrapper,
            vec![
                ResidentYieldingRootSlot {
                    generation: NonZeroU64::MIN,
                    value: Some(value),
                    previous_free: None,
                    next_free: None,
                },
                ResidentYieldingRootSlot {
                    generation: NonZeroU64::MIN,
                    value: None,
                    previous_free: None,
                    next_free: None,
                },
            ],
        )
        .unwrap();
        let original = root(7, 0, 1);
        let released = root(7, 1, 1);
        let foreign = root(8, 0, 1);

        assert_eq!(slab.word(original).unwrap(), value);
        assert_eq!(slab.word(foreign), Err(YieldingResumeFailure::InvalidRoot));
        assert_eq!(slab.word(released), Err(YieldingResumeFailure::InvalidRoot));

        let retained = slab.retain(original).unwrap();
        assert_eq!(retained, root(7, 1, 2));
        assert_eq!(slab.root_count(), 2);
        slab.release(retained).unwrap();
        assert_eq!(slab.root_count(), 1);
        assert_eq!(slab.word(retained), Err(YieldingResumeFailure::InvalidRoot));

        let reused = slab.retain(original).unwrap();
        assert_eq!(reused, root(7, 1, 3));
        assert_eq!(slab.word(retained), Err(YieldingResumeFailure::InvalidRoot));
        assert_eq!(slab.word(reused).unwrap(), value);
    }

    #[test]
    fn completed_output_root_batch_refuses_every_capacity_before_publication() {
        let proof = dreamvm_term::execution_word_proof();
        let original = proof.small(7).unwrap();
        let words = [proof.small(11).unwrap(), proof.small(13).unwrap()];
        for point in 0..3 {
            let mut slab = ResidentYieldingRootSlab::from_slots(
                NonZeroU64::new(7).unwrap(),
                vec![slot(Some(original), 1), slot(None, 1)],
            )
            .unwrap();
            let mut ids = Vec::new();
            slab.fail_output_batch_reserve = Some(point);
            assert_eq!(
                slab.insert_output_batch(&words, &mut ids),
                Err(YieldingResumeFailure::Allocation)
            );
            assert!(ids.is_empty());
            assert_eq!(slab.root_count(), 1);
            assert_eq!(slab.word(root(7, 0, 1)), Ok(original));
            slab.insert_output_batch(&words, &mut ids).unwrap();
            assert_eq!(slab.root_count(), 3);
            assert_eq!(
                ids.iter()
                    .map(|id| slab.word(*id).unwrap())
                    .collect::<Vec<_>>(),
                words
            );
            assert_eq!(
                slab.insert_output_batch(&words, &mut ids),
                Err(YieldingResumeFailure::BackendInvariant)
            );
            assert_eq!(slab.root_count(), 3);
        }
    }

    #[test]
    fn portable_hash_source_transfer_is_one_shot_and_exactly_recoverable() {
        let proof = dreamvm_term::execution_word_proof();
        let value = proof.small(31).unwrap();
        let source = root(12, 0, 1);
        let mut slab = ResidentYieldingRootSlab::from_slots(
            NonZeroU64::new(12).unwrap(),
            vec![ResidentYieldingRootSlot {
                generation: NonZeroU64::MIN,
                value: Some(value),
                previous_free: None,
                next_free: None,
            }],
        )
        .unwrap();

        assert_eq!(slab.take(source), Ok(value));
        assert_eq!(slab.root_count(), 0);
        assert_eq!(slab.take(source), Err(YieldingResumeFailure::InvalidRoot));
        slab.restore_taken(source, value).unwrap();
        assert_eq!(slab.word(source), Ok(value));
        assert_eq!(slab.root_count(), 1);
    }

    fn slot(value: Option<super::ProcessWord>, generation: u64) -> ResidentYieldingRootSlot {
        ResidentYieldingRootSlot {
            generation: NonZeroU64::new(generation).unwrap(),
            value,
            previous_free: None,
            next_free: None,
        }
    }

    #[test]
    fn large_slab_ranks_match_complete_collector_order_after_reuse_and_restore() {
        let proof = dreamvm_term::execution_word_proof();
        let mut slab =
            ResidentYieldingRootSlab::from_slots(NonZeroU64::new(21).unwrap(), Vec::new()).unwrap();
        let mut live = Vec::new();
        for value in 0..8193 {
            live.push(Some(slab.insert(proof.small(value).unwrap()).unwrap()));
        }
        for index in (1..live.len()).step_by(3) {
            slab.release(live[index].take().unwrap()).unwrap();
        }
        // Rollback removes a vacancy from the middle of the intrusive chain.
        let restored = live[3000].unwrap();
        let value = slab.take(restored).unwrap();
        let other = live[6000].take().unwrap();
        slab.release(other).unwrap();
        slab.restore_taken(restored, value).unwrap();
        let reused = slab.insert(proof.small(9999).unwrap()).unwrap();
        assert_eq!(reused.resident_parts().1, other.resident_parts().1);
        assert_eq!(slab.word(other), Err(YieldingResumeFailure::InvalidRoot));
        live[6000] = Some(reused);

        let mut observed = Vec::new();
        slab.visit_roots_mut(|word| observed.push(*word));
        let mut ordinal = 0;
        for root in live.into_iter().flatten() {
            assert_eq!(slab.category_ordinal(root).unwrap(), ordinal);
            assert_eq!(slab.word(root).unwrap(), observed[ordinal]);
            ordinal += 1;
        }
        assert_eq!(ordinal, slab.root_count());
    }

    #[test]
    fn failed_new_slot_reservation_keeps_root_identity_and_occupancy() {
        let proof = dreamvm_term::execution_word_proof();
        let value = proof.small(41).unwrap();
        let mut slab = ResidentYieldingRootSlab::from_slots(
            NonZeroU64::new(22).unwrap(),
            vec![slot(Some(value), 1)],
        )
        .unwrap();
        let original = root(22, 0, 1);
        slab.fail_next_index_reserve = true;
        assert_eq!(slab.insert(value), Err(YieldingResumeFailure::Allocation));
        assert_eq!(slab.root_count(), 1);
        assert_eq!(slab.word(original), Ok(value));
        assert_eq!(slab.category_ordinal(original), Ok(0));
        assert_eq!(slab.slots.len(), slab.occupancy_index.len());
        let inserted = slab.insert(value).unwrap();
        assert_eq!(inserted, root(22, 1, 1));
        assert_eq!(slab.category_ordinal(inserted), Ok(1));
    }

    #[test]
    fn exhausted_slot_generation_never_reenters_vacancy_chain() {
        let proof = dreamvm_term::execution_word_proof();
        let value = proof.small(43).unwrap();
        let mut slab = ResidentYieldingRootSlab::from_slots(
            NonZeroU64::new(23).unwrap(),
            vec![slot(Some(value), u64::MAX)],
        )
        .unwrap();
        let exhausted = root(23, 0, u64::MAX);
        let taken = slab.take(exhausted).unwrap();
        slab.restore_taken(exhausted, taken).unwrap();
        assert_eq!(slab.word(exhausted), Ok(value));
        slab.release(exhausted).unwrap();
        let fresh = slab.insert(value).unwrap();
        assert_eq!(fresh, root(23, 1, 1));
        assert_eq!(
            slab.word(exhausted),
            Err(YieldingResumeFailure::InvalidRoot)
        );
        assert_eq!(slab.category_ordinal(fresh), Ok(0));
    }
}
