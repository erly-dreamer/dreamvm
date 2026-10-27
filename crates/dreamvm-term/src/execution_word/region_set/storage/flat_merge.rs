//! Original Flat map reuse and its narrowly scoped literal-key mutation.

#![forbid(unsafe_code)]

use super::*;

type Failure = PreparedMapUpdateCandidateSemanticRootBankFailure;
type Rejection = PreparedMapUpdateSemanticPlanRejection;
type Progress = PreparedMapUpdateCandidateSemanticProgress;

/// One bounded advance of a Flat merge's original-map reuse path.
#[doc(hidden)]
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "pending forwards existing semantic capacity requests without allocating on each bounded advance"
)]
pub enum RegionSetFlatMapMergeReuseStep {
    /// More work or an existing semantic capacity reservation is required.
    Pending(PreparedMapUpdateCandidateSemanticRootBankStep),
    /// The operands require ordinary merge construction. Neither map changed.
    NotReusable,
    /// The original right map is the result. Any literal-key graft committed.
    Reused,
}

// Words here are current-publication comparison receipts, never read authority.
// The real holder owns the maps and the root-bank prefix. Only its existing
// collector-owned refresh may replace these receipts after collection.
pub(super) struct FlatMergeProgress {
    pub(super) generation: u64,
    pub(super) publication: RegionRootScanIdentity,
    sources: [ExecutionWord; 4],
    counts: [usize; 2],
    pub(super) next_key: usize,
    key_selected: bool,
    pub(super) young_index_cursor: usize,
    young_index_generation: u64,
    young_index_revision: u64,
}

/// A stopped publication's exclusive loan of one active Flat merge workspace.
///
/// This is a refresh request, not evidence that roots have moved. Only actual
/// collection or construction validates its original roots and refreshes from
/// its own result.
#[doc(hidden)]
pub struct RegionSetFlatMergeCollectionRefresh<'a> {
    generation: u64,
    workspace: &'a mut PreparedMapUpdateCandidateSemanticWorkspace,
    maps: [usize; 2],
    bank: core::ops::Range<usize>,
}

impl<'a> RegionSetFlatMergeCollectionRefresh<'a> {
    /// Bind the existing holder's map ordinals and semantic bank in the complete
    /// root buffer that the collector will validate and rewrite.
    #[must_use]
    pub fn new(
        generation: u64,
        workspace: &'a mut PreparedMapUpdateCandidateSemanticWorkspace,
        maps: [usize; 2],
        bank: core::ops::Range<usize>,
    ) -> Self {
        Self {
            generation,
            workspace,
            maps,
            bank,
        }
    }

    fn roots<'r>(
        &self,
        roots: &'r [ExecutionWord],
    ) -> Result<([ExecutionWord; 2], &'r [ExecutionWord]), Rejection> {
        let maps = self.maps.map(|index| roots.get(index).copied());
        let [Some(left), Some(right)] = maps else {
            return Err(Rejection::RoleMismatch);
        };
        let bank = roots
            .get(self.bank.clone())
            .ok_or(Rejection::RoleMismatch)?;
        Ok(([left, right], bank))
    }

    pub(super) fn validate(
        &self,
        owner: &RegionSetOwner,
        observed: &RegionRootScanIdentity,
        words: &[ExecutionWord],
    ) -> Result<(), Rejection> {
        let merge = self
            .workspace
            .flat_merge
            .as_ref()
            .ok_or(Rejection::RoleMismatch)?;
        if merge.generation != self.generation || !merge.publication.same_publication(observed) {
            return Err(Rejection::SourceChanged);
        }
        let (maps, bank) = self.roots(words)?;
        merge.check_sources(owner, maps, bank)?;
        if merge.key_selected {
            let mut key = ExecutionWord::nil();
            if !owner
                .project_owner_tuple_element_into(bank[0], merge.next_key, &mut key)
                .map_err(|_| Rejection::SourceChanged)?
                || bank[2] != key
            {
                return Err(Rejection::SourceChanged);
            }
        }
        let roots = PreparedMapUpdateResidentRootSet::new(&maps, bank);
        RegionSetOwner::validate_map_update_candidate_semantics_refresh(
            self.generation,
            self.workspace,
            &roots,
        )?;
        self.workspace
            .validate_pending_resident_roles(owner, roots, &mut None)?;
        // Each in-flight comparison role must still identify its admitted
        // object before the actual collector rewrites that exact root slot.
        for role in self.workspace.resident_roles.iter().copied() {
            let object = PreparedMapUpdateCandidateSemanticWorkspace::live_object_for_role(
                owner, roots, role,
            )?
            .ok_or(Rejection::SourceChanged)?;
            if self.workspace.resident_identities.get(&object) != Some(&role) {
                return Err(Rejection::SourceChanged);
            }
        }
        Ok(())
    }

    pub(super) fn refresh(
        self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
        words: &[ExecutionWord],
    ) {
        let (maps, bank) = self
            .roots(words)
            .expect("validated collector root coordinates remain present");
        let roots = PreparedMapUpdateResidentRootSet::new(&maps, bank);
        let observed = owner
            .root_scan_identity(lease)
            .expect("committed collector keeps its domain");
        self.workspace
            .refresh_resident_identities_after_collection(owner, roots, &observed)
            .expect("actual Flat merge root rewrite refresh is allocation-free");
    }
}

fn pending(work: usize) -> RegionSetFlatMapMergeReuseStep {
    RegionSetFlatMapMergeReuseStep::Pending(PreparedMapUpdateCandidateSemanticRootBankStep {
        progress: Progress::Pending { work_charged: work },
        work,
    })
}

impl FlatMergeProgress {
    fn check_sources(
        &self,
        owner: &RegionSetOwner,
        maps: [ExecutionWord; 2],
        bank: &[ExecutionWord],
    ) -> Result<(), Rejection> {
        if bank.len() < 3 || [maps[0], maps[1], bank[0], bank[1]] != self.sources {
            return Err(Rejection::SourceChanged);
        }
        for (ordinal, map) in maps.into_iter().enumerate() {
            let shape = owner
                .map_update_direct_flat_shape(map)?
                .ok_or(Rejection::SourceChanged)?;
            if shape.pair_count != self.counts[ordinal] || shape.keys_tuple != bank[ordinal] {
                return Err(Rejection::SourceChanged);
            }
        }
        Ok(())
    }

    pub(super) fn refresh_after_collection(
        &mut self,
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        observed: &RegionRootScanIdentity,
    ) -> Result<(), Rejection> {
        let mut sources = [ExecutionWord::nil(); 4];
        for (role, word) in sources.iter_mut().enumerate() {
            *word = roots.word(role).ok_or(Rejection::RoleMismatch)?;
        }
        for ordinal in 0..2 {
            let shape = owner
                .map_update_direct_flat_shape(sources[ordinal])?
                .ok_or(Rejection::SourceChanged)?;
            if shape.pair_count != self.counts[ordinal] || shape.keys_tuple != sources[ordinal + 2]
            {
                return Err(Rejection::SourceChanged);
            }
        }
        self.sources = sources;
        self.publication = observed.clone();
        let core = owner.core.as_deref().ok_or(Rejection::SourceChanged)?;
        self.refresh_young_index(core);
        Ok(())
    }

    fn refresh_young_index(&mut self, core: &RegionSetCore) {
        // Collection changes coordinates; another merge may reorder Young
        // membership without moving objects. Neither invalidates key proof.
        if self.young_index_generation != core.layout_generation
            || self.young_index_revision != core.young_cold_order_revision
        {
            self.young_index_cursor = 0;
            self.young_index_generation = core.layout_generation;
            self.young_index_revision = core.young_cold_order_revision;
        }
    }
}

impl PreparedMapUpdateCandidateSemanticWorkspace {
    /// Whether this workspace requires the actual collector's scoped refresh.
    #[doc(hidden)]
    #[must_use]
    pub fn flat_map_merge_in_progress(&self) -> bool {
        self.flat_merge.is_some()
    }

    /// Validate the original Flat merge sources before sealing their GC category.
    ///
    /// # Errors
    /// Rejects a substituted map or tuple without changing proof progress.
    #[doc(hidden)]
    pub fn validate_flat_map_merge_sources(
        &self,
        maps: [ExecutionWord; 2],
        semantic_roots: &[ExecutionWord],
    ) -> Result<(), Rejection> {
        if let Some(merge) = &self.flat_merge
            && (semantic_roots.len() < 3
                || [maps[0], maps[1], semantic_roots[0], semantic_roots[1]] != merge.sources)
        {
            return Err(Rejection::SourceChanged);
        }
        Ok(())
    }
}

impl RegionSetOwner {
    /// Prove a Flat left-key subset with the existing bounded exact workspace,
    /// then retain the right map and commit its permitted literal-key graft.
    ///
    /// The original map seeds and the bank prefix stay in the caller's complete
    /// root inventory. Callers cannot supply membership results or a graft
    /// permission. Generic comparison entrypoints reject this active operation.
    ///
    /// # Errors
    /// Rejects changed sources, invalid roles or malformed storage before mutation.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn advance_flat_map_merge_reuse(
        &mut self,
        lease: &SchedulerTermLease,
        generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        maps: [ExecutionWord; 2],
        bank: &mut Vec<ExecutionWord>,
        capability: &ActivatedModuleLiteralSemanticCapability<'_>,
        work_budget: usize,
    ) -> Result<RegionSetFlatMapMergeReuseStep, Failure> {
        let result = self.advance_flat_map_merge_reuse_inner(
            lease,
            generation,
            workspace,
            maps,
            bank,
            capability,
            work_budget.min(64),
        );
        if result.is_err() {
            workspace.clear();
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn advance_flat_map_merge_reuse_inner(
        &mut self,
        lease: &SchedulerTermLease,
        generation: u64,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        maps: [ExecutionWord; 2],
        bank: &mut Vec<ExecutionWord>,
        capability: &ActivatedModuleLiteralSemanticCapability<'_>,
        work_budget: usize,
    ) -> Result<RegionSetFlatMapMergeReuseStep, Failure> {
        if work_budget == 0 {
            return Err(Rejection::Candidate.into());
        }
        let observed = self
            .root_scan_identity(lease)
            .map_err(Rejection::TermDomain)?;
        if !lease.belongs_to_vm(capability.vm()) {
            return Err(Rejection::RoleMismatch.into());
        }
        let mut merge = match workspace.flat_merge.take() {
            Some(merge) => merge,
            None => {
                if !workspace.is_clear() {
                    return Err(Rejection::RoleMismatch.into());
                }
                // A raw-slice refresh discards merge proof. Its previous bank
                // is scratch owned by this operation and is rebuilt here.
                bank.clear();
                let Some(left) = self.map_update_direct_flat_shape(maps[0])? else {
                    return Ok(RegionSetFlatMapMergeReuseStep::NotReusable);
                };
                let Some(right) = self.map_update_direct_flat_shape(maps[1])? else {
                    return Ok(RegionSetFlatMapMergeReuseStep::NotReusable);
                };
                if left.pair_count > right.pair_count {
                    return Ok(RegionSetFlatMapMergeReuseStep::NotReusable);
                }
                let state = FlatMergeProgress {
                    generation,
                    publication: observed.clone(),
                    sources: [maps[0], maps[1], left.keys_tuple, right.keys_tuple],
                    counts: [left.pair_count, right.pair_count],
                    next_key: 0,
                    key_selected: false,
                    young_index_cursor: 0,
                    young_index_generation: self
                        .core
                        .as_ref()
                        .map_or(0, |core| core.layout_generation),
                    young_index_revision: self
                        .core
                        .as_ref()
                        .map_or(0, |core| core.young_cold_order_revision),
                };
                #[cfg(test)]
                if REFUSE_STATE_ADMISSION.with(|refuse| refuse.replace(false)) {
                    return Ok(pending(1));
                }
                let Ok(merge) = ControlBox::try_new_in(state, capture_allocator()) else {
                    return Ok(pending(1));
                };
                if bank.try_reserve(3).is_err() {
                    return Ok(pending(1));
                }
                bank.extend([left.keys_tuple, right.keys_tuple, ExecutionWord::nil()]);
                workspace.flat_merge = Some(merge);
                return Ok(pending(1));
            }
        };
        if generation != merge.generation || !merge.publication.same_publication(&observed) {
            return Err(Rejection::SourceChanged.into());
        }
        merge.check_sources(self, maps, bank)?;
        if merge.next_key == merge.counts[0] {
            let settled = self.settle_flat_map_merge_reuse(&mut merge, work_budget)?;
            if !settled {
                workspace.flat_merge = Some(merge);
                return Ok(pending(work_budget));
            }
            workspace.clear();
            return Ok(RegionSetFlatMapMergeReuseStep::Reused);
        }
        let mut work = 0;
        let equal_size = merge.counts[0] == merge.counts[1];
        if !equal_size && !merge.key_selected {
            if bank.len() != 3 || !workspace.is_clear() {
                return Err(Rejection::RoleMismatch.into());
            }
            let keys_tuple = bank[0];
            if !self
                .project_owner_tuple_element_into(keys_tuple, merge.next_key, &mut bank[2])
                .map_err(|_| Rejection::SourceChanged)?
            {
                return Err(Rejection::SourceChanged.into());
            }
            merge.key_selected = true;
            work = 1;
        } else if !equal_size {
            let mut expected = ExecutionWord::nil();
            if !self
                .project_owner_tuple_element_into(bank[0], merge.next_key, &mut expected)
                .map_err(|_| Rejection::SourceChanged)?
                || bank[2] != expected
            {
                return Err(Rejection::SourceChanged.into());
            }
        }
        if work == work_budget {
            workspace.flat_merge = Some(merge);
            return Ok(pending(work));
        }
        // OTP's raw literal-tuple substitution requires equal key tuples,
        // including their physical sequence. Equal key sets alone cannot
        // authorize replacing the tuple over the original right values.
        let (purpose, left, left_role, right, right_role) = if equal_size {
            (
                PreparedLexicalSemanticPurpose::ExactEquality,
                bank[0],
                2,
                bank[1],
                3,
            )
        } else {
            (
                PreparedLexicalSemanticPurpose::MapMembership,
                maps[1],
                1,
                bank[2],
                4,
            )
        };
        let result = self.with_yielding_semantic_pair_loan(|loan| {
            loan.advance_lexical_with_resident_root_bank(
                lease,
                generation,
                workspace,
                maps,
                bank,
                capability,
                purpose,
                PreparedLexicalSemanticOperandRef::Resident(left),
                Some(left_role),
                None,
                PreparedLexicalSemanticOperandRef::Resident(right),
                Some(right_role),
                None,
                work_budget - work,
                |_| true,
            )
        });
        let step = match result {
            Ok(mut step) => {
                step.work += work;
                step
            }
            Err(Failure::Plan(Rejection::Allocation))
            | Err(Failure::RootAdmission(Rejection::Allocation))
            | Err(Failure::RootFulfillment(Rejection::Allocation)) => {
                workspace.flat_merge = Some(merge);
                return Ok(pending(work_budget));
            }
            Err(failure) => return Err(failure),
        };
        match step.progress {
            Progress::Ready { equal, .. } if equal_size => {
                workspace.clear();
                if !equal {
                    return Ok(RegionSetFlatMapMergeReuseStep::NotReusable);
                }
                bank.truncate(3);
                merge.next_key = merge.counts[0];
                workspace.flat_merge = Some(merge);
                Ok(pending(step.work))
            }
            Progress::ReadyMembership { selected: None, .. } => {
                workspace.clear();
                Ok(RegionSetFlatMapMergeReuseStep::NotReusable)
            }
            Progress::ReadyMembership {
                selected: Some(_), ..
            } => {
                workspace.clear();
                bank.truncate(3);
                merge.next_key += 1;
                merge.key_selected = false;
                bank[2] = ExecutionWord::nil();
                workspace.flat_merge = Some(merge);
                Ok(pending(step.work))
            }
            _ => {
                workspace.flat_merge = Some(merge);
                Ok(RegionSetFlatMapMergeReuseStep::Pending(step))
            }
        }
    }

    // This is private: only the operation above can establish completed subset
    // proof. OTP erl_map.c flatmap_merge permits the graft for equal key sets.
    fn settle_flat_map_merge_reuse(
        &mut self,
        merge: &mut FlatMergeProgress,
        budget: usize,
    ) -> Result<bool, Rejection> {
        if merge.counts[0] != merge.counts[1] || merge.counts[0] == 0 {
            return Ok(true);
        }
        let source =
            LiveB5Source::open_region_set_detach(self).map_err(|_| Rejection::SourceChanged)?;
        merge.refresh_young_index(source.core);
        let DecodedExecutionWord::External(keys) = merge.sources[2]
            .decode()
            .map_err(|_| Rejection::SourceChanged)?
        else {
            return Ok(true);
        };
        let (binding, _) = match source.literal_area_binding(keys, RelocationWordLocation::Root(2))
        {
            Ok(binding) => binding,
            Err(_) => return Ok(true),
        };
        if let Ok(DecodedExecutionWord::External(right_keys)) = merge.sources[3].decode()
            && source
                .literal_area_binding(right_keys, RelocationWordLocation::Root(3))
                .is_ok()
        {
            return Ok(true);
        }
        let DecodedExecutionWord::Direct(target) = merge.sources[1]
            .decode()
            .map_err(|_| Rejection::SourceChanged)?
        else {
            return Err(Rejection::SourceChanged);
        };
        let (space, start, _) = source
            .direct_coordinate(target, RelocationWordLocation::Root(1))
            .map_err(|_| Rejection::SourceChanged)?;
        let target_age = match space {
            DirectSpace::Old => HeapObjectAge::Old,
            DirectSpace::Young if start < source.descriptor.young_survivor_words => {
                HeapObjectAge::Survivor
            }
            DirectSpace::Young => HeapObjectAge::Fresh,
        };
        let index = usize::try_from(keys.owner_slot() - 1).map_err(|_| Rejection::SourceChanged)?;
        let needs_old = target_age == HeapObjectAge::Old && binding.age != HeapObjectAge::Old;
        let mut young_position = None;
        if needs_old {
            let end = merge
                .young_index_cursor
                .saturating_add(budget)
                .min(source.core.young_cold_slots.len());
            while merge.young_index_cursor < end {
                let position = merge.young_index_cursor;
                merge.young_index_cursor += 1;
                if source.core.young_cold_slots[position] as usize == index {
                    young_position = Some(position);
                    break;
                }
            }
            if young_position.is_none() {
                if merge.young_index_cursor == source.core.young_cold_slots.len() {
                    return Err(Rejection::SourceChanged);
                }
                return Ok(false);
            }
        }
        let next_order_revision = if young_position
            .is_some_and(|position| position + 1 < source.core.young_cold_slots.len())
        {
            Some(
                source
                    .core
                    .young_cold_order_revision
                    .checked_add(1)
                    .ok_or(Rejection::Candidate)?,
            )
        } else {
            None
        };
        // Everything below is infallible. Keep this binding's original slot,
        // generation, source and placement; abandoned owned keys stay occupied.
        let core = self.core.as_deref_mut().ok_or(Rejection::SourceChanged)?;
        if let Some(position) = young_position {
            core.young_cold_slots.swap_remove(position);
            if let Some(revision) = next_order_revision {
                core.young_cold_order_revision = revision;
            }
            core.cold[index].age = HeapObjectAge::Old;
        } else if target_age == HeapObjectAge::Survivor && binding.age == HeapObjectAge::Fresh {
            core.cold[index].age = HeapObjectAge::Survivor;
        }
        core.direct_mut(space).words[start + 2] = ObjectStorageWord::execution(merge.sources[2]);
        Ok(true)
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static REFUSE_STATE_ADMISSION: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}
