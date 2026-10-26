//! Resident map update and get_map_elements requests and settlement.

use crate::*;

pub(crate) struct ResidentGetMapElementsHolder {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) kind: ResidentMapQueryKind,
    pub(crate) fail: Label,
    pub(crate) fail_ip: Option<usize>,
    pub(crate) source: ResidentMapUpdateOperandLocus,
    pub(crate) keys: Box<[ResidentMapUpdateOperandLocus]>,
    pub(crate) default: Option<ResidentMapUpdateOperandLocus>,
    pub(crate) resident_coordinates: Box<[Register]>,
    pub(crate) activated_values: Box<[ModuleValue]>,
    pub(crate) roots: Box<[ProcessWord]>,
    pub(crate) semantic_roots: Vec<ProcessWord>,
    pub(crate) semantic_root_admission: Option<usize>,
    pub(crate) candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace,
    pub(crate) destinations: Box<[(Register, ResidentOperandDestination)]>,
    pub(crate) next_pair: usize,
    pub(crate) selection: Option<PreparedGetMapElementsSelectionBatch>,
    pub(crate) missing: bool,
    pub(crate) result: ProcessWord,
    pub(crate) result_initialized: bool,
    pub(crate) result_complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentMapQueryKind {
    GetMapElements,
    HasMapFields,
    Bif {
        operation: ResidentMapQueryBifOperation,
        site: ResidentStatelessBifSite,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentMapQueryBifOperation {
    ErlangMapGet,
    ErlangIsMapKey,
    MapsGet,
    MapsGetDefault,
    MapsFind,
    MapsTake,
    MapsIsKey,
}

/// Operation retained by one selected map-update transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentMapUpdateOperation {
    Assoc,
    Exact,
    Remove,
}

/// One logical map-update operand after entry-time root deduplication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentMapUpdateOperandLocus {
    Resident(usize),
    Activated(usize),
}

impl ResidentGetMapElementsHolder {
    pub(crate) fn category_word(&self, ordinal: usize) -> Option<ProcessWord> {
        if ordinal < self.roots.len() {
            self.roots.get(ordinal).copied()
        } else {
            self.semantic_roots.get(ordinal - self.roots.len()).copied()
        }
    }

    fn retire_completed_query_roots(&mut self) -> Result<(), GetMapElementsSettlementFailure> {
        let Some(prefix) = self
            .candidate_semantics
            .routed_lookup_retained_root_prefix()
        else {
            return Ok(());
        };
        let retained = prefix
            .checked_sub(self.roots.len())
            .filter(|retained| *retained <= self.semantic_roots.len())
            .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
        if self.semantic_root_admission.is_some() {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        self.semantic_roots.truncate(retained);
        Ok(())
    }

    fn retire_duplicate_resident_root(
        &mut self,
        duplicate_role: usize,
        canonical_role: usize,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let duplicate_semantic = duplicate_role
            .checked_sub(self.roots.len())
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if duplicate_semantic.checked_add(1) != Some(self.semantic_roots.len())
            || canonical_role >= duplicate_role
            || self.semantic_root_admission.is_some()
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        self.semantic_roots.pop();
        Ok(())
    }

    pub(crate) fn map_query_bif_exception_roots_match(
        &self,
        owner: &ExecutionModuleDispatchBorrow,
        resident_roles: &[usize],
        activated_values: &[ModuleValue],
    ) -> bool {
        let ResidentMapQueryKind::Bif { operation, .. } = self.kind else {
            return false;
        };
        let Some(key) = self.keys.first().copied() else {
            return false;
        };
        let loci = [key, self.source, self.default.unwrap_or(self.source)];
        let mut expected_resident = [usize::MAX; 3];
        let mut expected_resident_len = 0;
        let mut expected_activated = [None; 3];
        let mut expected_activated_len = 0;
        for locus in loci.into_iter().take(operation.arity()) {
            match locus {
                ResidentMapUpdateOperandLocus::Resident(role) => {
                    if !expected_resident[..expected_resident_len].contains(&role) {
                        expected_resident[expected_resident_len] = role;
                        expected_resident_len += 1;
                    }
                }
                ResidentMapUpdateOperandLocus::Activated(ordinal) => {
                    let Some(value) = self.activated_values.get(ordinal).copied() else {
                        return false;
                    };
                    if !expected_activated[..expected_activated_len].contains(&Some(value)) {
                        expected_activated[expected_activated_len] = Some(value);
                        expected_activated_len += 1;
                    }
                }
            }
        }
        self.owner.same_dispatch_owner(owner)
            && resident_roles == &expected_resident[..expected_resident_len]
            && activated_values.len() == expected_activated_len
            && activated_values
                .iter()
                .zip(&expected_activated)
                .all(|(observed, expected)| Some(*observed) == *expected)
    }
}

/// Resumable stable merge state for OTP loader key order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResidentMapUpdateMergeState {
    width: usize,
    left: usize,
    left_end: usize,
    right: usize,
    right_end: usize,
    output: usize,
}

impl ResidentMapUpdateMergeState {
    fn first(pair_count: usize) -> Self {
        Self::for_run(pair_count, 1, 0, 0)
    }

    fn for_run(pair_count: usize, width: usize, run_start: usize, output: usize) -> Self {
        let left_end = run_start.saturating_add(width).min(pair_count);
        let right_end = left_end.saturating_add(width).min(pair_count);
        Self {
            width,
            left: run_start,
            left_end,
            right: left_end,
            right_end,
            output,
        }
    }
}

/// Pre-settlement stage of one selected map update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentMapUpdateStage {
    ClassifySource,
    Ordering(ResidentMapUpdateMergeState),
    Grouping {
        group_start: usize,
        probe: usize,
    },
    Hash {
        pair_position: usize,
        next_position: usize,
    },
    Query {
        pair_position: usize,
        next_position: usize,
        hash: u64,
        candidate: usize,
    },
    Selected {
        pair_position: usize,
        next_position: usize,
        hash: u64,
        candidate: Option<usize>,
    },
    BadKey {
        pair_position: usize,
    },
    Validated,
    PointStart {
        selection: usize,
    },
    PointFlatQuery {
        selection: usize,
        pair_count: usize,
    },
    PointFlatInsertion {
        selection: usize,
        candidate: usize,
        pair_count: usize,
    },
    PointFlatPromotionHash {
        selection: usize,
        insertion: usize,
        pair_count: usize,
        pair: usize,
    },
    PointFlatPromotionOrder {
        selection: usize,
        insertion: usize,
        pair_count: usize,
        sorted: usize,
        cursor: usize,
    },
    PointQuery {
        selection: usize,
        candidate: usize,
        overlay_candidates: usize,
        base_candidates: usize,
    },
    PointInsertion {
        selection: usize,
        candidate: usize,
        insertion: usize,
        overlay_candidates: usize,
        selected_base_candidate: Option<usize>,
    },
    DirectHamtLeafHash {
        selection: usize,
    },
    DirectHamtCollisionOrder {
        selection: usize,
        candidate: usize,
    },
    PointReady {
        selection: usize,
        route: PreparedMapUpdatePointRoute,
    },
    PointsComplete,
    BadMap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentMapUpdateExceptionKind {
    BadKey { pair_position: usize },
    BadMap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentMapUpdateOrderingAction {
    Compare { left: usize, right: usize },
    Copy { from_left: bool },
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResidentMapUpdateSelection {
    pair_position: usize,
    hash: u64,
    route: ResidentMapUpdateSelectedRoute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentMapUpdateSelectedRoute {
    Missing,
    FlatMembership(usize),
    ActivatedMembership(usize),
    HamtCandidate(usize),
    DirectHamtCandidate(usize),
}

/// Complete resident authority for one selected map update.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResidentMapUpdateCompletion {
    Opcode,
    Take {
        value_semantic_ordinal: usize,
        wrapped: bool,
        site: ResidentStatelessBifSite,
    },
    InitConfigFd {
        generation: core::num::NonZeroU64,
        imported: bool,
    },
}

pub(crate) struct ResidentMapUpdateHolder {
    pub(crate) completion: ResidentMapUpdateCompletion,
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) next_ip: usize,
    pub(crate) bif_tail: bool,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) operation: ResidentMapUpdateOperation,
    pub(crate) fail: Label,
    pub(crate) fail_ip: Option<usize>,
    pub(crate) destination: Register,
    pub(crate) dst: ResidentOperandDestination,
    pub(crate) live: usize,
    pub(crate) y_extent: usize,
    pub(crate) source: ResidentMapUpdateOperandLocus,
    pub(crate) resolved_source_role: Option<usize>,
    pub(crate) pairs: Box<[(ResidentMapUpdateOperandLocus, ResidentMapUpdateOperandLocus)]>,
    pub(crate) resident_coordinates: Box<[Register]>,
    pub(crate) activated_values: Box<[ModuleValue]>,
    pub(crate) resolved_activated_roles: Box<[Option<usize>]>,
    pub(crate) destination_root_ordinal: usize,
    pub(crate) roots: Box<[ProcessWord]>,
    pub(crate) semantic_roots: Vec<ProcessWord>,
    pub(crate) semantic_root_prefix: usize,
    pub(crate) semantic_root_admission: Option<usize>,
    pub(crate) result: ProcessWord,
    pub(crate) result_initialized: bool,
    pub(crate) pair_order: Box<[usize]>,
    pub(crate) pair_scratch: Box<[usize]>,
    pub(crate) selections: Vec<ResidentMapUpdateSelection>,
    pub(crate) semantic_plan: Option<PreparedMapUpdateSemanticPlanReceipt>,
    pub(crate) direct_hamt_candidates: Option<PreparedDirectHamtPointCandidates>,
    pub(crate) source_kind: Option<PreparedMapUpdateSourceKind>,
    pub(crate) candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace,
    pub(crate) resident_candidate_root: Option<(usize, usize)>,
    pub(crate) flat_promotion_hashes: Vec<u64>,
    pub(crate) flat_promotion_roles: Vec<usize>,
    pub(crate) flat_promotion_order: Vec<usize>,
    pub(crate) current_result_semantic_ordinal: Option<usize>,
    pub(crate) pending_point: Option<dreamvm_gc::PreparedProcessRegionMapUpdatePoint>,
    pub(crate) prepared_action:
        Option<Result<MapUpdateSettlementProgress, MapUpdateSettlementFailure>>,
    pub(crate) stage: ResidentMapUpdateStage,
}

impl ResidentMapUpdateHolder {
    pub(crate) fn failure_locus(
        &self,
        failure: ResidentMapUpdateExceptionKind,
    ) -> Result<ResidentMapUpdateOperandLocus, MapUpdateSettlementFailure> {
        match failure {
            ResidentMapUpdateExceptionKind::BadMap => {
                if self.stage != ResidentMapUpdateStage::BadMap {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                Ok(self.source)
            }
            ResidentMapUpdateExceptionKind::BadKey { pair_position } => {
                if self.stage != (ResidentMapUpdateStage::BadKey { pair_position }) {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                let pair = self
                    .pair_order
                    .get(pair_position)
                    .copied()
                    .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
                self.pairs
                    .get(pair)
                    .map(|(key, _)| *key)
                    .ok_or(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    fn enter_failure(
        &mut self,
        failure: ResidentMapUpdateExceptionKind,
    ) -> Result<(), MapUpdateSettlementFailure> {
        if self.result_initialized
            || self.current_result_semantic_ordinal.is_some()
            || self.semantic_root_admission.is_some()
            || self.semantic_roots.len() < self.semantic_root_prefix
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        self.candidate_semantics.clear();
        self.semantic_roots.truncate(self.semantic_root_prefix);
        self.resident_candidate_root = None;
        self.flat_promotion_hashes.clear();
        self.flat_promotion_roles.clear();
        self.flat_promotion_order.clear();
        self.semantic_plan = None;
        self.direct_hamt_candidates = None;
        self.stage = match failure {
            ResidentMapUpdateExceptionKind::BadKey { pair_position } => {
                ResidentMapUpdateStage::BadKey { pair_position }
            }
            ResidentMapUpdateExceptionKind::BadMap => ResidentMapUpdateStage::BadMap,
        };
        Ok(())
    }

    pub(crate) fn failure_is_clean(&self) -> bool {
        !self.result_initialized
            && self.current_result_semantic_ordinal.is_none()
            && self.semantic_root_admission.is_none()
            && self.semantic_roots.len() == self.semantic_root_prefix
            && self.resident_candidate_root.is_none()
            && self.semantic_plan.is_none()
            && self.direct_hamt_candidates.is_none()
            && self.candidate_semantics.is_clear()
            && self.flat_promotion_hashes.is_empty()
            && self.flat_promotion_roles.is_empty()
            && self.flat_promotion_order.is_empty()
    }

    fn next_unresolved_effective_activated_ordinal(
        &self,
    ) -> Result<Option<usize>, MapUpdateSettlementFailure> {
        let unresolved = |ordinal: usize| {
            self.resolved_activated_roles
                .get(ordinal)
                .copied()
                .ok_or(MapUpdateSettlementFailure::RootInventory)
                .map(|role| role.is_none())
        };
        if let ResidentMapUpdateOperandLocus::Activated(ordinal) = self.source
            && unresolved(ordinal)?
        {
            return Ok(Some(ordinal));
        }
        for selection in &self.selections {
            let pair_index = self
                .pair_order
                .get(selection.pair_position)
                .copied()
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let (key, value) = self
                .pairs
                .get(pair_index)
                .copied()
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            for locus in [key, value] {
                if let ResidentMapUpdateOperandLocus::Activated(ordinal) = locus
                    && unresolved(ordinal)?
                {
                    return Ok(Some(ordinal));
                }
            }
        }
        Ok(None)
    }

    fn category_word(&self, ordinal: usize) -> Option<ProcessWord> {
        if ordinal < self.roots.len() {
            self.roots.get(ordinal).copied()
        } else {
            self.semantic_roots.get(ordinal - self.roots.len()).copied()
        }
    }

    fn resident_candidate(&self, candidate: usize) -> Option<(usize, ProcessWord)> {
        let (bound_candidate, role) = self.resident_candidate_root?;
        (bound_candidate == candidate).then(|| self.category_word(role).map(|word| (role, word)))?
    }

    fn direct_hamt_candidate_root_matches(&self, candidate: usize, last_role: usize) -> bool {
        self.resident_candidate_root.is_some_and(|(active, role)| {
            active == candidate && role <= last_role && self.category_word(role).is_some()
        })
    }

    fn retire_duplicate_resident_root(
        &mut self,
        duplicate_role: usize,
        canonical_role: usize,
    ) -> Result<(), MapUpdateSettlementFailure> {
        let duplicate_semantic = duplicate_role
            .checked_sub(self.roots.len())
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if duplicate_semantic.checked_add(1) != Some(self.semantic_roots.len())
            || canonical_role >= duplicate_role
            || self.semantic_root_admission.is_some()
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        if let Some((candidate, role)) = self.resident_candidate_root
            && role == duplicate_role
        {
            self.resident_candidate_root = Some((candidate, canonical_role));
        }
        self.semantic_roots.pop();
        Ok(())
    }

    fn current_result_category_ordinal(&self) -> Result<usize, MapUpdateSettlementFailure> {
        let semantic_ordinal = self
            .current_result_semantic_ordinal
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if !self.result_initialized
            || semantic_ordinal != self.semantic_root_prefix
            || self.semantic_roots.get(semantic_ordinal).is_none()
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        self.roots
            .len()
            .checked_add(semantic_ordinal)
            .ok_or(MapUpdateSettlementFailure::RootInventory)
    }

    fn current_result_word(&self) -> Result<ProcessWord, MapUpdateSettlementFailure> {
        let semantic_ordinal = self
            .current_result_semantic_ordinal
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if !self.result_initialized || semantic_ordinal != self.semantic_root_prefix {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        self.semantic_roots
            .get(semantic_ordinal)
            .copied()
            .ok_or(MapUpdateSettlementFailure::RootInventory)
    }

    fn clear_point_semantic_suffix(&mut self) -> Result<(), MapUpdateSettlementFailure> {
        let semantic_ordinal = self
            .current_result_semantic_ordinal
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if !self.result_initialized
            || semantic_ordinal != self.semantic_root_prefix
            || self.semantic_root_admission.is_some()
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let retained = semantic_ordinal
            .checked_add(1)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        if self.semantic_roots.len() < retained {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        self.semantic_roots.truncate(retained);
        self.resident_candidate_root = None;
        Ok(())
    }

    fn reserve_flat_promotion(
        &mut self,
        pair_count: usize,
    ) -> Result<(), MapUpdateSettlementFailure> {
        let promoted_count = pair_count
            .checked_add(1)
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        if pair_count < 32
            || !self.flat_promotion_hashes.is_empty()
            || !self.flat_promotion_roles.is_empty()
            || !self.flat_promotion_order.is_empty()
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        self.flat_promotion_hashes
            .try_reserve_exact(pair_count)
            .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
        self.flat_promotion_roles
            .try_reserve_exact(pair_count)
            .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
        self.flat_promotion_order
            .try_reserve_exact(promoted_count)
            .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
        if self.flat_promotion_hashes.capacity() < pair_count
            || self.flat_promotion_roles.capacity() < pair_count
            || self.flat_promotion_order.capacity() < promoted_count
        {
            return Err(MapUpdateSettlementFailure::Allocation);
        }
        Ok(())
    }

    fn truncate_flat_promotion_hash_suffix(&mut self) -> Result<(), MapUpdateSettlementFailure> {
        let current = self
            .current_result_semantic_ordinal
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let mut retained = current
            .checked_add(1)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        for role in self.flat_promotion_roles.iter().copied() {
            if let Some(semantic) = role.checked_sub(self.roots.len()) {
                retained = retained.max(
                    semantic
                        .checked_add(1)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?,
                );
            }
        }
        if retained > self.semantic_roots.len() || self.semantic_root_admission.is_some() {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        self.semantic_roots.truncate(retained);
        self.resident_candidate_root = None;
        Ok(())
    }

    fn flat_promotion_output_role(
        &self,
        selection: usize,
        insertion: usize,
        output_pair: usize,
    ) -> Result<usize, MapUpdateSettlementFailure> {
        if output_pair == insertion {
            return self.selected_point_roles(selection).map(|roles| roles.0);
        }
        let source_pair = if output_pair > insertion {
            output_pair
                .checked_sub(1)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?
        } else {
            output_pair
        };
        self.flat_promotion_roles
            .get(source_pair)
            .copied()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)
    }

    fn selected_point_roles(
        &self,
        selection: usize,
    ) -> Result<(usize, usize, u64), MapUpdateSettlementFailure> {
        let selection = self
            .selections
            .get(selection)
            .copied()
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        let pair_index = self
            .pair_order
            .get(selection.pair_position)
            .copied()
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        let (key, value) = self
            .pairs
            .get(pair_index)
            .copied()
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        let role = |locus| match locus {
            ResidentMapUpdateOperandLocus::Resident(ordinal) => Some(ordinal),
            ResidentMapUpdateOperandLocus::Activated(ordinal) => self
                .resolved_activated_roles
                .get(ordinal)
                .copied()
                .flatten(),
        };
        Ok((
            role(key).ok_or(MapUpdateSettlementFailure::RootInventory)?,
            role(value).ok_or(MapUpdateSettlementFailure::RootInventory)?,
            selection.hash,
        ))
    }

    fn begin_key_processing(&mut self) -> Result<(), MapUpdateSettlementFailure> {
        if !matches!(self.stage, ResidentMapUpdateStage::ClassifySource) {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let needs_ordering = self.pairs.len() > 1
            && self
                .pairs
                .iter()
                .all(|(key, _)| matches!(key, ResidentMapUpdateOperandLocus::Activated(_)));
        self.stage = if needs_ordering {
            ResidentMapUpdateStage::Ordering(ResidentMapUpdateMergeState::first(self.pairs.len()))
        } else {
            ResidentMapUpdateStage::Grouping {
                group_start: 0,
                probe: 1,
            }
        };
        self.normalize_ordering()?;
        self.normalize_grouping()
    }

    fn normalize_ordering(&mut self) -> Result<(), MapUpdateSettlementFailure> {
        loop {
            let ResidentMapUpdateStage::Ordering(mut state) = self.stage else {
                return Ok(());
            };
            let pair_count = self.pair_order.len();
            if pair_count <= 1 || state.width >= pair_count {
                self.stage = ResidentMapUpdateStage::Grouping {
                    group_start: 0,
                    probe: 1,
                };
                return Ok(());
            }
            if state.left < state.left_end || state.right < state.right_end {
                return Ok(());
            }
            if state.right_end < pair_count {
                state = ResidentMapUpdateMergeState::for_run(
                    pair_count,
                    state.width,
                    state.right_end,
                    state.output,
                );
                self.stage = ResidentMapUpdateStage::Ordering(state);
                continue;
            }
            if state.output != pair_count {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            core::mem::swap(&mut self.pair_order, &mut self.pair_scratch);
            let next_width = state
                .width
                .checked_mul(2)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            self.stage = if next_width >= pair_count {
                ResidentMapUpdateStage::Grouping {
                    group_start: 0,
                    probe: 1,
                }
            } else {
                ResidentMapUpdateStage::Ordering(ResidentMapUpdateMergeState::for_run(
                    pair_count, next_width, 0, 0,
                ))
            };
        }
    }

    fn normalize_grouping(&mut self) -> Result<(), MapUpdateSettlementFailure> {
        let ResidentMapUpdateStage::Grouping { group_start, probe } = self.stage else {
            return Ok(());
        };
        if group_start >= self.pair_order.len() || probe <= group_start {
            return Err(MapUpdateSettlementFailure::InvalidInstruction);
        }
        if probe >= self.pair_order.len() {
            self.stage = ResidentMapUpdateStage::Hash {
                pair_position: probe
                    .checked_sub(1)
                    .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
                next_position: probe,
            };
        }
        Ok(())
    }

    fn advance_grouping(&mut self, equal: bool) -> Result<(), MapUpdateSettlementFailure> {
        let ResidentMapUpdateStage::Grouping { group_start, probe } = self.stage else {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        };
        if group_start >= self.pair_order.len() || probe >= self.pair_order.len() {
            return Err(MapUpdateSettlementFailure::InvalidInstruction);
        }
        self.stage = if equal {
            ResidentMapUpdateStage::Grouping {
                group_start,
                probe: probe
                    .checked_add(1)
                    .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
            }
        } else {
            ResidentMapUpdateStage::Hash {
                pair_position: probe
                    .checked_sub(1)
                    .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
                next_position: probe,
            }
        };
        self.normalize_grouping()
    }

    fn ordering_action(
        &mut self,
    ) -> Result<ResidentMapUpdateOrderingAction, MapUpdateSettlementFailure> {
        self.normalize_ordering()?;
        self.normalize_grouping()?;
        let ResidentMapUpdateStage::Ordering(state) = self.stage else {
            return Ok(ResidentMapUpdateOrderingAction::Ready);
        };
        if state.left < state.left_end && state.right < state.right_end {
            return Ok(ResidentMapUpdateOrderingAction::Compare {
                left: self.pair_order[state.left],
                right: self.pair_order[state.right],
            });
        }
        if state.left < state.left_end {
            return Ok(ResidentMapUpdateOrderingAction::Copy { from_left: true });
        }
        if state.right < state.right_end {
            return Ok(ResidentMapUpdateOrderingAction::Copy { from_left: false });
        }
        Err(MapUpdateSettlementFailure::InvalidInstruction)
    }

    fn advance_ordering(&mut self, from_left: bool) -> Result<(), MapUpdateSettlementFailure> {
        let ResidentMapUpdateStage::Ordering(mut state) = self.stage else {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        };
        let source = if from_left {
            if state.left >= state.left_end {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            let source = state.left;
            state.left += 1;
            source
        } else {
            if state.right >= state.right_end {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            let source = state.right;
            state.right += 1;
            source
        };
        let value = self
            .pair_order
            .get(source)
            .copied()
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        let output = self
            .pair_scratch
            .get_mut(state.output)
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        *output = value;
        state.output += 1;
        self.stage = ResidentMapUpdateStage::Ordering(state);
        self.normalize_ordering()
    }
}

/// Rootless request for one scheduler-owned map-update transaction.
#[doc(hidden)]
#[must_use = "a map-update request must settle or retire"]
pub struct MapUpdateSettlementRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) live: usize,
    pub(crate) y_extent: usize,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One bounded action selected by the interpreter-owned map-update driver.
#[doc(hidden)]
#[must_use = "a selected map-update action must settle or retire"]
pub enum MapUpdateSettlementAction {
    /// Semantic work or source-free capacity admission requires another slice.
    Service { allocation_retry: bool },
    /// One overlay candidate needs an inventoried resident key root.
    NeedResidentSemanticRoot {
        admission: MapUpdateSemanticRootAdmission,
    },
    /// One effective activated source, key, or value joins the resident cohort.
    NeedActivatedOperand {
        admission: MapUpdateActivatedOperandAdmission,
        literals: PreparedModuleLiteralValueBatch,
    },
    /// One current-result point is semantically prepared for stopped install.
    NeedPointInstall {
        selection: usize,
        current_map_role: usize,
        key_role: usize,
        value_role: usize,
        hash: u64,
        route: PreparedMapUpdatePointRoute,
        promotion: Option<PreparedMapUpdateFlatPromotion>,
    },
    /// One selected remove/2 point is ready for the stopped delete installer.
    NeedPointRemove {
        selection: usize,
        current_map_role: usize,
        key_role: usize,
        hash: u64,
        route: PreparedMapUpdatePointRoute,
    },
    /// Exact source lookup settled and mutation preparation may begin.
    QueryReady,
    /// The removed map and captured value need their final take tuple.
    TakeWrap,
    /// One exact group is absent from the retained source map.
    BadKey,
    /// The retained original source is not a map.
    BadMap,
}

enum MapUpdateSemanticPairStep {
    Continue { allocation_retry: bool },
    NeedResidentSemanticRoot(MapUpdateSemanticRootAdmission),
    Ready(PreparedMapUpdateCandidateSemanticProgress),
}

/// One original bounded map-update drive under the current term lender.
#[doc(hidden)]
#[must_use = "map progress must settle or retain its original stop"]
#[allow(
    clippy::large_enum_variant,
    reason = "the original move-only action must escape without allocating"
)]
pub enum MapUpdateSettlementProgress {
    /// One original action needs publication or canonical service.
    Action(MapUpdateSettlementAction),
    /// Uncharged stage transitions reach the original bounded drive limit.
    BoundReached,
}

/// One terminal disposition for a retained map-update failure.
#[doc(hidden)]
#[must_use = "a map-update failure must branch, materialize, or retry"]
// The exception request must survive allocation refusal without allocating a box.
#[allow(clippy::large_enum_variant)]
pub enum MapUpdateFailureSettlement {
    /// A real failure label received control and the holder was retired.
    Branched,
    /// A NO_FAIL body instruction retained its holder through exception build.
    Exception(ResidentExceptionMaterializationRequest),
    /// The exception build plan could not reserve its complete storage.
    RetryAllocation,
}

/// One staged dynamic semantic root under an exact map-update holder.
///
/// The need is owner-free. Source and target ordinals name the
/// `ResidentMapUpdate` category in the next complete running root inventory;
/// no slot pointer survives the capacity reservation that creates the target.
#[doc(hidden)]
#[must_use = "a semantic-root admission must fulfill or cancel"]
pub struct MapUpdateSemanticRootAdmission {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    source_role: usize,
    semantic_ordinal: usize,
    source_category_ordinal: usize,
    target_category_ordinal: usize,
    appended_placeholder: bool,
    need: PreparedMapUpdateResidentSemanticRootNeed,
    fulfillment: MapUpdateSemanticRootFulfillmentState,
}

/// One postvalidation effective activated-operand placeholder.
#[doc(hidden)]
#[must_use = "an activated map operand admission must install or cancel"]
pub struct MapUpdateActivatedOperandAdmission {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    activated_ordinal: usize,
    semantic_ordinal: usize,
    target_category_ordinal: usize,
    fulfillment: MapUpdateSemanticRootFulfillmentState,
}

impl MapUpdateActivatedOperandAdmission {
    #[doc(hidden)]
    pub fn begin_fulfillment(&mut self) -> bool {
        if self.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending {
            return false;
        }
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::InFlight;
        true
    }

    #[doc(hidden)]
    pub fn restore_unfulfilled(&mut self) {
        assert_eq!(
            self.fulfillment,
            MapUpdateSemanticRootFulfillmentState::InFlight,
            "only one failed activated source transaction restores admission"
        );
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::Pending;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MapUpdateSemanticRootFulfillmentState {
    Pending,
    InFlight,
    Fulfilled,
}

impl MapUpdateSemanticRootAdmission {
    #[doc(hidden)]
    #[must_use]
    pub const fn update_generation(&self) -> u64 {
        self.generation.get()
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn source_role(&self) -> usize {
        self.source_role
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn source_category_ordinal(&self) -> usize {
        self.source_category_ordinal
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn target_category_ordinal(&self) -> usize {
        self.target_category_ordinal
    }

    #[doc(hidden)]
    #[must_use]
    pub fn need(&self) -> &PreparedMapUpdateResidentSemanticRootNeed {
        &self.need
    }

    #[doc(hidden)]
    pub fn begin_fulfillment(&mut self) -> bool {
        if self.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending {
            return false;
        }
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::InFlight;
        true
    }

    #[doc(hidden)]
    pub fn restore_unfulfilled(&mut self) {
        assert_eq!(
            self.fulfillment,
            MapUpdateSemanticRootFulfillmentState::InFlight,
            "only one failed fused root transaction restores its admission"
        );
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::Pending;
    }

    #[doc(hidden)]
    pub fn mark_fulfilled(&mut self) {
        assert_eq!(
            self.fulfillment,
            MapUpdateSemanticRootFulfillmentState::InFlight,
            "only one successful fused root transaction commits its admission"
        );
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::Fulfilled;
    }
}

impl core::fmt::Debug for MapUpdateSettlementRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("MapUpdateSettlementRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("live", &self.live)
            .field("y_extent", &self.y_extent)
            .field("module", &self.owner.module().module_name())
            .finish()
    }
}

impl MapUpdateSettlementRequest {
    /// Exact opcode generation retained by this settlement request.
    #[doc(hidden)]
    #[must_use]
    pub const fn update_generation(&self) -> u64 {
        self.generation.get()
    }

    /// Exact OTP live X prefix retained by this instruction.
    #[doc(hidden)]
    #[must_use]
    pub const fn live(&self) -> usize {
        self.live
    }

    /// Exact initialized Y-stack extent retained by this instruction.
    #[doc(hidden)]
    #[must_use]
    pub const fn y_extent(&self) -> usize {
        self.y_extent
    }

    /// Lend the exact activated-code qualification retained by this opcode.
    #[must_use]
    pub fn lexical_semantic_capability(&self) -> ActivatedModuleLiteralSemanticCapability<'_> {
        self.owner.activated_module().lexical_semantic_capability()
    }
}

/// Failure of one selected map-update admission or settlement.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[doc(hidden)]
pub enum MapUpdateSettlementFailure {
    #[error("stale map-update request")]
    StaleRequest,
    #[error("map-update holder allocation failed")]
    Allocation,
    #[error("map-update root inventory rejected")]
    RootInventory,
    #[error("map-update instruction shape is invalid")]
    InvalidInstruction,
}

/// Rootless request for one completed GetMapElements semantic selection.
#[doc(hidden)]
#[must_use = "a GetMapElements request must settle or retire"]
pub struct GetMapElementsSettlementRequest {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) prepared_progress:
        Option<Result<GetMapElementsOpcodeProgress, GetMapElementsSettlementFailure>>,
    pub(crate) _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

// Actual opcode progress has no resident word, strong source owner or loan.
// The original holder inventories the selection and every semantic source.
#[allow(
    clippy::large_enum_variant,
    reason = "escape moves the original semantic admission without a new allocation"
)]
pub(crate) enum GetMapElementsOpcodeProgress {
    Service {
        allocation_retry: bool,
    },
    NeedResidentSemanticRoot {
        admission: GetMapElementsSemanticRootAdmission,
    },
    Ready,
    Missing,
}

impl core::fmt::Debug for GetMapElementsSettlementRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("GetMapElementsSettlementRequest")
            .field("generation", &self.generation)
            .field("resume_ip", &self.resume_ip)
            .field("module", &self.owner.module().module_name())
            .finish()
    }
}

impl GetMapElementsSettlementRequest {
    /// Consume the original lexical opcode progress without advancing it again.
    /// Its source words and selection remain in the original process holder.
    /// # Errors
    /// Returns the exact refusal produced by the original lexical transaction.
    #[doc(hidden)]
    pub fn take_prepared_opcode_progress(
        &mut self,
    ) -> Option<Result<GetMapElementsSettlementAction, GetMapElementsSettlementFailure>> {
        self.prepared_progress.take().map(|progress| {
            progress.map(|progress| match progress {
                GetMapElementsOpcodeProgress::Service { allocation_retry } => {
                    GetMapElementsSettlementAction::Service { allocation_retry }
                }
                GetMapElementsOpcodeProgress::NeedResidentSemanticRoot { admission } => {
                    GetMapElementsSettlementAction::NeedResidentSemanticRoot { admission }
                }
                GetMapElementsOpcodeProgress::Ready => GetMapElementsSettlementAction::Ready,
                GetMapElementsOpcodeProgress::Missing => GetMapElementsSettlementAction::Missing,
            })
        })
    }

    /// Lend the exact activated-code qualification retained by this opcode.
    #[must_use]
    pub fn lexical_semantic_capability(&self) -> ActivatedModuleLiteralSemanticCapability<'_> {
        self.owner.activated_module().lexical_semantic_capability()
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation.get()
    }
}

/// One finite map-query drive under the current term lender.
#[doc(hidden)]
#[must_use = "map progress must settle or retain its original stop"]
#[allow(
    clippy::large_enum_variant,
    reason = "the original move-only action must escape without allocating"
)]
pub enum GetMapElementsSettlementProgress {
    /// One original action needs publication or canonical service.
    Action(GetMapElementsSettlementAction),
    /// Uncharged stage transitions reach the bounded drive limit.
    BoundReached,
}

/// One bounded semantic action for the current GetMapElements pair.
#[doc(hidden)]
#[must_use = "a GetMapElements semantic action must settle or retire"]
pub enum GetMapElementsSettlementAction {
    Service {
        allocation_retry: bool,
    },
    NeedResidentSemanticRoot {
        admission: GetMapElementsSemanticRootAdmission,
    },
    Ready,
    Completed,
    Missing,
    BifBoolean(bool),
    BifAtom(&'static str),
    BifResidentDefault,
    BifActivatedDefault {
        literals: PreparedModuleLiteralValueBatch,
    },
    BifFindWrap,
    /// A take value is retained and may transfer into the point-delete owner.
    BifTakeDelete,
}

/// Terminal disposition for one missing GetMapElements key.
#[doc(hidden)]
#[must_use = "a missing GetMapElements key must branch, raise, or retry"]
// The exception request must survive allocation refusal without allocating a box.
#[allow(clippy::large_enum_variant)]
pub enum GetMapElementsFailureSettlement {
    Branched,
    Exception(ResidentExceptionMaterializationRequest),
    RetryAllocation,
}

/// One source-free semantic-root need under the GetMapElements holder.
#[doc(hidden)]
#[must_use = "a GetMapElements semantic root must fulfill or cancel"]
pub struct GetMapElementsSemanticRootAdmission {
    generation: core::num::NonZeroU64,
    resume_ip: usize,
    source_role: usize,
    semantic_ordinal: usize,
    source_category_ordinal: usize,
    target_category_ordinal: usize,
    need: PreparedMapUpdateResidentSemanticRootNeed,
    fulfillment: MapUpdateSemanticRootFulfillmentState,
}

impl GetMapElementsSemanticRootAdmission {
    #[doc(hidden)]
    #[must_use]
    pub const fn update_generation(&self) -> u64 {
        self.generation.get()
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn source_role(&self) -> usize {
        self.source_role
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn source_category_ordinal(&self) -> usize {
        self.source_category_ordinal
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn target_category_ordinal(&self) -> usize {
        self.target_category_ordinal
    }

    #[doc(hidden)]
    #[must_use]
    pub fn need(&self) -> &PreparedMapUpdateResidentSemanticRootNeed {
        &self.need
    }

    #[doc(hidden)]
    pub fn begin_fulfillment(&mut self) -> bool {
        if self.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending {
            return false;
        }
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::InFlight;
        true
    }

    #[doc(hidden)]
    pub fn restore_unfulfilled(&mut self) {
        assert_eq!(
            self.fulfillment,
            MapUpdateSemanticRootFulfillmentState::InFlight,
            "only one failed GetMapElements root transaction restores admission"
        );
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::Pending;
    }

    #[doc(hidden)]
    pub fn mark_fulfilled(&mut self) {
        assert_eq!(
            self.fulfillment,
            MapUpdateSemanticRootFulfillmentState::InFlight,
            "only one successful GetMapElements root transaction commits admission"
        );
        self.fulfillment = MapUpdateSemanticRootFulfillmentState::Fulfilled;
    }
}

/// Failure of one sequential selected GetMapElements pair settlement.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[doc(hidden)]
pub enum GetMapElementsSettlementFailure {
    #[error("stale GetMapElements request")]
    StaleRequest,
    #[error("GetMapElements holder allocation failed")]
    Allocation,
    #[error("GetMapElements complete root inventory rejected")]
    RootInventory,
    #[error("GetMapElements heap install rejected")]
    HeapInstall,
    #[error("GetMapElements result cardinality changed")]
    ResultCardinality,
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    /// Preadmit one rooted semantic descendant for GetMapElements.
    #[doc(hidden)]
    pub fn prepare_get_map_elements_semantic_root_admission(
        &mut self,
        request: &GetMapElementsSettlementRequest,
        need: PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<GetMapElementsSemanticRootAdmission, GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        let source_role = need.source_role();
        let role_count = holder
            .roots
            .len()
            .checked_add(holder.semantic_roots.len())
            .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || holder.selection.is_some()
            || holder.missing
            || holder.semantic_root_admission.is_some()
            || source_role >= role_count
            || need.flat_point_candidate().is_some()
            || !holder
                .candidate_semantics
                .expects_resident_semantic_root(&need)
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        if holder.semantic_roots.len() == holder.semantic_roots.capacity() {
            holder
                .semantic_roots
                .try_reserve(1)
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        }
        let semantic_ordinal = holder.semantic_roots.len();
        let target_category_ordinal = holder
            .roots
            .len()
            .checked_add(semantic_ordinal)
            .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
        holder.semantic_roots.push(self.nil_word);
        holder.semantic_root_admission = Some(semantic_ordinal);
        Ok(GetMapElementsSemanticRootAdmission {
            generation: holder.generation,
            resume_ip: holder.resume_ip,
            source_role,
            semantic_ordinal,
            source_category_ordinal: source_role,
            target_category_ordinal,
            need,
            fulfillment: MapUpdateSemanticRootFulfillmentState::Pending,
        })
    }

    /// Lend the exact retained source and nil tail placeholder for nonmoving
    /// GetMapElements semantic projection under the current holder purpose.
    #[doc(hidden)]
    pub fn with_get_map_elements_semantic_root_slots<Error>(
        &mut self,
        request: &GetMapElementsSettlementRequest,
        admission: &mut GetMapElementsSemanticRootAdmission,
        project: impl FnOnce(
            u64,
            usize,
            &PreparedMapUpdateResidentSemanticRootNeed,
            ProcessWord,
            &mut ProcessWord,
        ) -> Result<(), Error>,
    ) -> Result<Result<(), Error>, GetMapElementsSettlementFailure> {
        use GetMapElementsSettlementFailure as Failure;
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .ok_or(Failure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.generation != admission.generation
            || holder.resume_ip != admission.resume_ip
            || self.ip != admission.resume_ip
            || holder.selection.is_some()
            || holder.missing
            || admission.semantic_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
            || holder.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.source_role != admission.source_category_ordinal
            || admission.source_role != admission.need.source_role()
            || admission.source_role >= admission.target_category_ordinal
            || holder.roots.len().checked_add(admission.semantic_ordinal)
                != Some(admission.target_category_ordinal)
            || admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending
            || holder
                .semantic_roots
                .get(admission.semantic_ordinal)
                .copied()
                != Some(self.nil_word)
            || admission.need.flat_point_candidate().is_some()
            || !holder
                .candidate_semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(Failure::StaleRequest);
        }
        let source = if admission.source_role < holder.roots.len() {
            holder.roots.get(admission.source_role)
        } else {
            holder
                .semantic_roots
                .get(admission.source_role - holder.roots.len())
        }
        .copied()
        .ok_or(Failure::StaleRequest)?;
        if !admission.begin_fulfillment() {
            return Err(Failure::StaleRequest);
        }
        let outcome = project(
            admission.update_generation(),
            admission.source_role,
            &admission.need,
            source,
            &mut holder.semantic_roots[admission.semantic_ordinal],
        );
        match &outcome {
            Ok(()) => admission.mark_fulfilled(),
            Err(_) => admission.restore_unfulfilled(),
        }
        Ok(outcome)
    }

    /// Commit one fulfilled GetMapElements descendant placeholder.
    #[doc(hidden)]
    pub fn finish_get_map_elements_semantic_root_admission(
        &mut self,
        admission: GetMapElementsSemanticRootAdmission,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != admission.generation
            || holder.resume_ip != admission.resume_ip
            || self.ip != admission.resume_ip
            || admission.semantic_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
            || holder.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.source_role != admission.source_category_ordinal
            || admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Fulfilled
            || holder.roots.len().checked_add(admission.semantic_ordinal)
                != Some(admission.target_category_ordinal)
            || admission.need.flat_point_candidate().is_some()
            || !holder
                .candidate_semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        holder
            .candidate_semantics
            .bind_resident_semantic_root(&admission.need, admission.target_category_ordinal)
            .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?;
        holder.semantic_root_admission = None;
        Ok(())
    }

    /// Retire one unfulfilled GetMapElements descendant placeholder.
    #[doc(hidden)]
    pub fn cancel_get_map_elements_semantic_root_admission(
        &mut self,
        admission: GetMapElementsSemanticRootAdmission,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != admission.generation
            || holder.resume_ip != admission.resume_ip
            || self.ip != admission.resume_ip
            || admission.semantic_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
            || holder.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending
            || holder.roots.len().checked_add(admission.semantic_ordinal)
                != Some(admission.target_category_ordinal)
            || !holder
                .candidate_semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        holder.semantic_roots.pop();
        holder.semantic_root_admission = None;
        Ok(())
    }

    fn validate_get_map_elements_request(
        &self,
        request: &GetMapElementsSettlementRequest,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_ref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !(holder.kind == ResidentMapQueryKind::GetMapElements
                || matches!(
                    holder.kind,
                    ResidentMapQueryKind::Bif { operation, .. } if operation.selects_value()
                ))
            || holder.selection.is_none()
            || holder.missing
            || holder.result_initialized
            || holder.result_complete
            || {
                if holder.kind == ResidentMapQueryKind::GetMapElements {
                    !holder.destinations.get(holder.next_pair).is_some_and(
                        |(register, prepared)| {
                            self.prepared_operand_destination_matches(*register, *prepared)
                        },
                    )
                } else {
                    holder.destinations.iter().any(|(register, prepared)| {
                        !self.prepared_operand_destination_matches(*register, *prepared)
                    })
                }
            }
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        Ok(())
    }

    /// Consume successful private stages within the current open slot.
    /// Already-produced opcode progress is consumed exactly once. Allocation
    /// refusal and exhausted reduction budgets retain their original stop.
    ///
    /// # Errors
    /// Returns the original driver's allocation or qualification refusal.
    #[doc(hidden)]
    pub fn drive_get_map_elements_settlement(
        &mut self,
        request: &mut GetMapElementsSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<GetMapElementsSettlementProgress, GetMapElementsSettlementFailure> {
        let mut prepared = request.take_prepared_opcode_progress();
        for _ in 0..128 {
            let action = match prepared.take() {
                Some(progress) => progress?,
                None => self.start_or_resume_get_map_elements_settlement(request, terms, lease)?,
            };
            match action {
                GetMapElementsSettlementAction::Service {
                    allocation_retry: false,
                } if self.fcalls > 0 => {}
                action => return Ok(GetMapElementsSettlementProgress::Action(action)),
            }
        }
        Ok(GetMapElementsSettlementProgress::BoundReached)
    }

    /// Drive one bounded rooted membership read for GetMapElements.
    #[doc(hidden)]
    pub fn start_or_resume_get_map_elements_settlement(
        &mut self,
        request: &GetMapElementsSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<GetMapElementsSettlementAction, GetMapElementsSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let (retained_missing, result_initialized, result_complete, kind, default) = {
            let holder = self
                .resident_get_map_elements
                .as_ref()
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            if holder.generation != request.generation
                || holder.resume_ip != request.resume_ip
                || !holder.owner.same_dispatch_owner(&request.owner)
                || self.ip != request.resume_ip
            {
                return Err(GetMapElementsSettlementFailure::StaleRequest);
            }
            (
                holder.missing,
                holder.result_initialized,
                holder.result_complete,
                holder.kind,
                holder.default,
            )
        };
        if result_complete {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        if result_initialized {
            let holder = self
                .resident_get_map_elements
                .as_ref()
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            if retained_missing
                || !matches!(
                    kind,
                    ResidentMapQueryKind::Bif {
                        operation: ResidentMapQueryBifOperation::MapsFind
                            | ResidentMapQueryBifOperation::MapsTake,
                        ..
                    }
                )
                || holder.next_pair != holder.keys.len()
                || holder.selection.is_some()
                || holder.semantic_root_admission.is_some()
                || !holder.semantic_roots.is_empty()
                || !holder.candidate_semantics.is_clear()
            {
                return Err(GetMapElementsSettlementFailure::StaleRequest);
            }
            return Ok(
                if matches!(
                    kind,
                    ResidentMapQueryKind::Bif {
                        operation: ResidentMapQueryBifOperation::MapsTake,
                        ..
                    }
                ) {
                    GetMapElementsSettlementAction::BifTakeDelete
                } else {
                    GetMapElementsSettlementAction::BifFindWrap
                },
            );
        }
        if retained_missing {
            let holder = self
                .resident_get_map_elements
                .as_ref()
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            if holder.selection.is_some()
                || holder.semantic_root_admission.is_some()
                || !holder.semantic_roots.is_empty()
                || !holder.candidate_semantics.is_clear()
            {
                return Err(GetMapElementsSettlementFailure::StaleRequest);
            }
            return match kind {
                ResidentMapQueryKind::Bif {
                    operation:
                        ResidentMapQueryBifOperation::MapsFind | ResidentMapQueryBifOperation::MapsTake,
                    ..
                } => Ok(GetMapElementsSettlementAction::BifAtom("error")),
                ResidentMapQueryKind::Bif {
                    operation: ResidentMapQueryBifOperation::MapsGetDefault,
                    ..
                } => match default.ok_or(GetMapElementsSettlementFailure::StaleRequest)? {
                    ResidentMapUpdateOperandLocus::Resident(_) => {
                        Ok(GetMapElementsSettlementAction::BifResidentDefault)
                    }
                    ResidentMapUpdateOperandLocus::Activated(activated_ordinal) => {
                        let value = holder
                            .activated_values
                            .get(activated_ordinal)
                            .copied()
                            .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                        let coordinates = [ResidentActivatedOperandCoordinate::Literal {
                            owner: ResidentActivatedOperandOwner::Execution,
                            value,
                        }];
                        let literals = prepare_resident_module_literal_batch(
                            &holder.owner,
                            None,
                            coordinates.iter().copied(),
                            lease,
                        )
                        .map_err(|rejection| match rejection {
                            ModuleLiteralValueBatchPreparationRejection::Storage => {
                                GetMapElementsSettlementFailure::Allocation
                            }
                            _ => GetMapElementsSettlementFailure::StaleRequest,
                        })?;
                        Ok(GetMapElementsSettlementAction::BifActivatedDefault { literals })
                    }
                },
                ResidentMapQueryKind::Bif { .. }
                | ResidentMapQueryKind::GetMapElements
                | ResidentMapQueryKind::HasMapFields => Ok(GetMapElementsSettlementAction::Missing),
            };
        }

        let progress = {
            let holder = self
                .resident_get_map_elements
                .as_mut()
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            if holder.generation != request.generation
                || holder.resume_ip != request.resume_ip
                || !holder.owner.same_dispatch_owner(&request.owner)
                || self.ip != request.resume_ip
                || holder.selection.is_some()
                || holder.missing
                || holder.result_initialized
                || holder.result_complete
                || holder.semantic_root_admission.is_some()
                || match holder.kind {
                    ResidentMapQueryKind::GetMapElements => {
                        holder.keys.len() != holder.destinations.len()
                    }
                    ResidentMapQueryKind::HasMapFields => !holder.destinations.is_empty(),
                    ResidentMapQueryKind::Bif { .. } => {
                        holder.keys.len() != 1 || holder.destinations.len() != 1
                    }
                }
                || holder.next_pair >= holder.keys.len()
            {
                return Err(GetMapElementsSettlementFailure::StaleRequest);
            }
            let key = holder.keys[holder.next_pair];
            let roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            let key_only = matches!(holder.kind, ResidentMapQueryKind::HasMapFields)
                || matches!(holder.kind, ResidentMapQueryKind::Bif { operation, .. }
                    if operation.is_key_test());
            let routed_key_only = if key_only
                && let ResidentMapUpdateOperandLocus::Resident(map_role) = holder.source
            {
                let map = holder
                    .category_word(map_role)
                    .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                terms
                    .map_update_source_kind(lease, map)
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?
                    == PreparedMapUpdateSourceKind::DirectHamt
            } else {
                false
            };
            // Key-only HAMT queries consume the same routed presence result.
            // Their terminal clears the selection before projecting a value.
            // Flat queries keep their existing immediate membership shortcut.
            let purpose = if !key_only || routed_key_only {
                PreparedLexicalSemanticPurpose::GetMapElements
            } else {
                PreparedLexicalSemanticPurpose::MapMembership
            };
            match (holder.source, key) {
                (
                    ResidentMapUpdateOperandLocus::Resident(map_role),
                    ResidentMapUpdateOperandLocus::Resident(key_role),
                ) => {
                    let map = holder
                        .category_word(map_role)
                        .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                    let key = holder
                        .category_word(key_role)
                        .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                    terms.start_or_resume_map_update_semantic_pair(
                        lease,
                        request.generation.get(),
                        &mut holder.candidate_semantics,
                        roots,
                        &capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Resident(map),
                        Some(map_role),
                        None,
                        PreparedLexicalSemanticOperandRef::Resident(key),
                        Some(key_role),
                        None,
                        SEMANTIC_SLICE_WORK,
                    )
                }
                (
                    ResidentMapUpdateOperandLocus::Resident(map_role),
                    ResidentMapUpdateOperandLocus::Activated(key_ordinal),
                ) => {
                    let map = holder
                        .category_word(map_role)
                        .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                    let key = holder
                        .activated_values
                        .get(key_ordinal)
                        .and_then(|value| holder.owner.activated_module().operand(value).ok())
                        .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
                    key.with_term_ref(|key| {
                        terms.start_or_resume_map_update_semantic_pair(
                            lease,
                            request.generation.get(),
                            &mut holder.candidate_semantics,
                            roots,
                            &capability,
                            purpose,
                            PreparedLexicalSemanticOperandRef::Resident(map),
                            Some(map_role),
                            None,
                            PreparedLexicalSemanticOperandRef::Activated(&key),
                            None,
                            Some(key_ordinal),
                            SEMANTIC_SLICE_WORK,
                        )
                    })
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?
                }
                (
                    ResidentMapUpdateOperandLocus::Activated(map_ordinal),
                    ResidentMapUpdateOperandLocus::Resident(key_role),
                ) => {
                    let key = holder
                        .category_word(key_role)
                        .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                    let map = holder
                        .activated_values
                        .get(map_ordinal)
                        .and_then(|value| holder.owner.activated_module().operand(value).ok())
                        .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
                    map.with_term_ref(|map| {
                        terms.start_or_resume_map_update_semantic_pair(
                            lease,
                            request.generation.get(),
                            &mut holder.candidate_semantics,
                            roots,
                            &capability,
                            purpose,
                            PreparedLexicalSemanticOperandRef::Activated(&map),
                            None,
                            Some(map_ordinal),
                            PreparedLexicalSemanticOperandRef::Resident(key),
                            Some(key_role),
                            None,
                            SEMANTIC_SLICE_WORK,
                        )
                    })
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?
                }
                (
                    ResidentMapUpdateOperandLocus::Activated(map_ordinal),
                    ResidentMapUpdateOperandLocus::Activated(key_ordinal),
                ) => {
                    let map = holder
                        .activated_values
                        .get(map_ordinal)
                        .and_then(|value| holder.owner.activated_module().operand(value).ok())
                        .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
                    let key = holder
                        .activated_values
                        .get(key_ordinal)
                        .and_then(|value| holder.owner.activated_module().operand(value).ok())
                        .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
                    map.with_term_ref(|map| {
                        key.with_term_ref(|key| {
                            terms.start_or_resume_map_update_semantic_pair(
                                lease,
                                request.generation.get(),
                                &mut holder.candidate_semantics,
                                roots,
                                &capability,
                                purpose,
                                PreparedLexicalSemanticOperandRef::Activated(&map),
                                None,
                                Some(map_ordinal),
                                PreparedLexicalSemanticOperandRef::Activated(&key),
                                None,
                                Some(key_ordinal),
                                SEMANTIC_SLICE_WORK,
                            )
                        })
                    })
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?
                }
            }
        };
        let progress = progress.map_err(|failure| {
            charge_lexical_semantic_work(
                &mut self.fcalls,
                &mut self.virtual_reduction_adjustment,
                failure.work_charged,
            );
            GetMapElementsSettlementFailure::StaleRequest
        })?;
        self.resident_get_map_elements
            .as_mut()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?
            .retire_completed_query_roots()?;
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                Ok(GetMapElementsSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_get_map_elements
                    .as_mut()
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hash_capacity();
                match reservation {
                    Ok(()) => Ok(GetMapElementsSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(GetMapElementsSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(_) => Err(GetMapElementsSettlementFailure::StaleRequest),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_get_map_elements
                    .as_mut()
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_pair_capacity();
                match reservation {
                    Ok(()) => Ok(GetMapElementsSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(GetMapElementsSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(_) => Err(GetMapElementsSettlementFailure::StaleRequest),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_get_map_elements
                    .as_mut()
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_binding_capacity();
                match reservation {
                    Ok(()) => Ok(GetMapElementsSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(GetMapElementsSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(_) => Err(GetMapElementsSettlementFailure::StaleRequest),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                Err(GetMapElementsSettlementFailure::StaleRequest)
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission =
                    self.prepare_get_map_elements_semantic_root_admission(request, need)?;
                Ok(GetMapElementsSettlementAction::NeedResidentSemanticRoot { admission })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_get_map_elements
                    .as_mut()
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_resident_identity_capacity();
                match reservation {
                    Ok(()) => Ok(GetMapElementsSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(GetMapElementsSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(_) => Err(GetMapElementsSettlementFailure::StaleRequest),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_get_map_elements
                    .as_mut()
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hybrid_schedule_capacity();
                match reservation {
                    Ok(()) => Ok(GetMapElementsSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(GetMapElementsSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(_) => Err(GetMapElementsSettlementFailure::StaleRequest),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                self.resident_get_map_elements
                    .as_mut()
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?
                    .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                Ok(GetMapElementsSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                work_charged,
                selected,
            } => self.finish_get_map_elements_membership(
                request,
                terms,
                lease,
                work_charged,
                selected.is_some(),
            ),
            PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership {
                work_charged,
                found,
            } => {
                self.finish_get_map_elements_membership(request, terms, lease, work_charged, found)
            }
            // The generic semantic-pair entrypoint keeps this route on the
            // existing single-root preflight. Only the dedicated yielding
            // entrypoint can produce paired root progress.
            PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                Err(GetMapElementsSettlementFailure::StaleRequest)
            }
        }
    }

    fn finish_get_map_elements_membership(
        &mut self,
        request: &GetMapElementsSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        work_charged: usize,
        found: bool,
    ) -> Result<GetMapElementsSettlementAction, GetMapElementsSettlementFailure> {
        charge_lexical_semantic_work(
            &mut self.fcalls,
            &mut self.virtual_reduction_adjustment,
            work_charged,
        );
        if !found {
            let holder = self
                .resident_get_map_elements
                .as_mut()
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            holder.candidate_semantics.clear();
            holder.semantic_roots.clear();
            holder.missing = true;
            return if matches!(
                holder.kind,
                ResidentMapQueryKind::Bif { operation, .. } if operation.is_key_test()
            ) {
                holder.next_pair = holder
                    .next_pair
                    .checked_add(1)
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
                Ok(GetMapElementsSettlementAction::BifBoolean(false))
            } else if matches!(
                holder.kind,
                ResidentMapQueryKind::Bif {
                    operation: ResidentMapQueryBifOperation::MapsFind
                        | ResidentMapQueryBifOperation::MapsTake,
                    ..
                }
            ) {
                Ok(GetMapElementsSettlementAction::BifAtom("error"))
            } else {
                Ok(GetMapElementsSettlementAction::Missing)
            };
        }
        let kind = self
            .resident_get_map_elements
            .as_ref()
            .map(|holder| holder.kind)
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if matches!(kind, ResidentMapQueryKind::HasMapFields)
            || matches!(
                kind,
                ResidentMapQueryKind::Bif { operation, .. } if operation.is_key_test()
            )
        {
            let holder = self
                .resident_get_map_elements
                .as_mut()
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            holder.candidate_semantics.clear();
            holder.semantic_roots.clear();
            holder.next_pair = holder
                .next_pair
                .checked_add(1)
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            return if matches!(
                holder.kind,
                ResidentMapQueryKind::Bif { operation, .. } if operation.is_key_test()
            ) {
                Ok(GetMapElementsSettlementAction::BifBoolean(true))
            } else if holder.next_pair == holder.keys.len() {
                Ok(GetMapElementsSettlementAction::Completed)
            } else {
                Ok(GetMapElementsSettlementAction::Service {
                    allocation_retry: false,
                })
            };
        }
        let selection = {
            let holder = self
                .resident_get_map_elements
                .as_mut()
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            let roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            match holder.source {
                ResidentMapUpdateOperandLocus::Resident(role) => {
                    let map = holder
                        .category_word(role)
                        .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                    terms.finish_map_update_get_map_elements_selection(
                        lease,
                        request.generation.get(),
                        &mut holder.candidate_semantics,
                        roots,
                        &capability,
                        PreparedLexicalSemanticOperandRef::Resident(map),
                        Some(role),
                        None,
                    )
                }
                ResidentMapUpdateOperandLocus::Activated(ordinal) => {
                    let map = holder
                        .activated_values
                        .get(ordinal)
                        .and_then(|value| holder.owner.activated_module().operand(value).ok())
                        .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
                    map.with_term_ref(|map| {
                        terms.finish_map_update_get_map_elements_selection(
                            lease,
                            request.generation.get(),
                            &mut holder.candidate_semantics,
                            roots,
                            &capability,
                            PreparedLexicalSemanticOperandRef::Activated(&map),
                            None,
                            Some(ordinal),
                        )
                    })
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?
                }
            }
        }
        .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?;
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.selection.is_some() || holder.semantic_root_admission.is_some() {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        holder.semantic_roots.clear();
        holder.selection = Some(selection);
        Ok(GetMapElementsSettlementAction::Ready)
    }

    /// Branch or request the exact `badmatch` exception for a missing key.
    #[doc(hidden)]
    pub fn settle_get_map_elements_failure(
        &mut self,
        request: &GetMapElementsSettlementRequest,
    ) -> Result<GetMapElementsFailureSettlement, GetMapElementsSettlementFailure> {
        let (generation, owner, kind, fail, fail_ip, source) = {
            let holder = self
                .resident_get_map_elements
                .as_ref()
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            if holder.generation != request.generation
                || holder.resume_ip != request.resume_ip
                || !holder.owner.same_dispatch_owner(&request.owner)
                || self.ip != request.resume_ip
                || holder.selection.is_some()
                || !holder.missing
                || holder.result_initialized
                || holder.result_complete
                || holder.semantic_root_admission.is_some()
                || !holder.semantic_roots.is_empty()
                || !holder.candidate_semantics.is_clear()
            {
                return Err(GetMapElementsSettlementFailure::StaleRequest);
            }
            (
                holder.generation,
                holder.owner.shared_dispatch_borrow(),
                holder.kind,
                holder.fail,
                holder.fail_ip,
                holder.source,
            )
        };
        if let Some(fail_ip) = fail_ip {
            if fail == Label::NO_FAIL {
                return Err(GetMapElementsSettlementFailure::StaleRequest);
            }
            self.ip = fail_ip;
            self.resident_get_map_elements = None;
            return Ok(GetMapElementsFailureSettlement::Branched);
        }
        if fail != Label::NO_FAIL {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        if matches!(
            kind,
            ResidentMapQueryKind::Bif {
                operation: ResidentMapQueryBifOperation::ErlangMapGet
                    | ResidentMapQueryBifOperation::MapsGet,
                ..
            }
        ) {
            return match self.request_map_query_bif_badkey_materialization(generation) {
                Ok(InterpError::ResidentExceptionMaterializationRequested { request }) => {
                    Ok(GetMapElementsFailureSettlement::Exception(request))
                }
                Ok(_) => Err(GetMapElementsSettlementFailure::StaleRequest),
                Err(GetMapElementsSettlementFailure::Allocation) => {
                    Ok(GetMapElementsFailureSettlement::RetryAllocation)
                }
                Err(failure) => Err(failure),
            };
        }
        if matches!(kind, ResidentMapQueryKind::Bif { .. }) {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        let plan = match Self::prepare_get_map_elements_badmatch_plan() {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Ok(GetMapElementsFailureSettlement::RetryAllocation);
            }
            Err(_) => return Err(GetMapElementsSettlementFailure::StaleRequest),
        };
        let requested = match source {
            ResidentMapUpdateOperandLocus::Resident(root_ordinal) => self
                .request_get_map_elements_badmatch_materialization(generation, root_ordinal, plan),
            ResidentMapUpdateOperandLocus::Activated(activated_ordinal) => {
                let value = self
                    .resident_get_map_elements
                    .as_ref()
                    .and_then(|holder| holder.activated_values.get(activated_ordinal))
                    .copied()
                    .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
                self.request_get_map_elements_activated_badmatch_materialization(
                    generation, owner, value, plan,
                )
            }
        };
        let requested = match requested {
            Ok(requested) => requested,
            Err(_) => return Err(GetMapElementsSettlementFailure::StaleRequest),
        };
        let InterpError::ResidentExceptionMaterializationRequested { request } = requested else {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        };
        Ok(GetMapElementsFailureSettlement::Exception(request))
    }

    /// Withdraw the exact completed semantic selection for scheduler install.
    #[doc(hidden)]
    pub fn take_get_map_elements_selection(
        &mut self,
        request: &GetMapElementsSettlementRequest,
    ) -> Result<PreparedGetMapElementsSelectionBatch, GetMapElementsSettlementFailure> {
        self.validate_get_map_elements_request(request)?;
        self.resident_get_map_elements
            .as_mut()
            .and_then(|holder| holder.selection.take())
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)
    }

    /// Retire only the current unpublished pair so the unchanged opcode can
    /// rebuild it without losing the source or already committed prefix.
    #[doc(hidden)]
    pub fn retry_get_map_elements_settlement(
        &mut self,
        request: GetMapElementsSettlementRequest,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_ref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || holder.selection.is_some()
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        Ok(())
    }

    /// Commit one all-present HasMapFields result without publishing a slot.
    #[doc(hidden)]
    pub fn finish_has_map_fields_settlement(
        &mut self,
        request: GetMapElementsSettlementRequest,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_ref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || holder.kind != ResidentMapQueryKind::HasMapFields
            || holder.next_pair != holder.keys.len()
            || !holder.destinations.is_empty()
            || holder.selection.is_some()
            || holder.missing
            || holder.result_initialized
            || holder.result_complete
            || holder.semantic_root_admission.is_some()
            || !holder.semantic_roots.is_empty()
            || !holder.candidate_semantics.is_clear()
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        let next_ip = self
            .ip
            .checked_add(1)
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        self.ip = next_ip;
        self.resident_get_map_elements = None;
        Ok(())
    }

    /// Retain one scalar selected map-BIF result until the exact opcode or
    /// call site re-enters and performs its ordinary return transition.
    #[doc(hidden)]
    pub fn finish_map_query_bif_boolean_settlement(
        &mut self,
        request: GetMapElementsSettlementRequest,
        result: ProcessWord,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(
                holder.kind,
                ResidentMapQueryKind::Bif {
                    operation,
                    ..
                } if operation.is_key_test()
            )
            || holder.next_pair != holder.keys.len()
            || holder.destinations.len() != 1
            || holder.selection.is_some()
            || holder.semantic_root_admission.is_some()
            || !holder.semantic_roots.is_empty()
            || !holder.candidate_semantics.is_clear()
            || holder.result_initialized
            || holder.result_complete
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        holder.result = result;
        holder.result_initialized = true;
        holder.result_complete = true;
        Ok(())
    }

    /// Retain one immediate terminal atom for a selected map BIF.
    #[doc(hidden)]
    pub fn finish_map_query_bif_missing_atom_settlement(
        &mut self,
        request: GetMapElementsSettlementRequest,
        result: ProcessWord,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(
                holder.kind,
                ResidentMapQueryKind::Bif {
                    operation: ResidentMapQueryBifOperation::MapsFind
                        | ResidentMapQueryBifOperation::MapsTake,
                    ..
                }
            )
            || !holder.missing
            || holder.next_pair != 0
            || holder.keys.len() != 1
            || holder.selection.is_some()
            || holder.semantic_root_admission.is_some()
            || !holder.semantic_roots.is_empty()
            || !holder.candidate_semantics.is_clear()
            || holder.result_initialized
            || holder.result_complete
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        holder.result = result;
        holder.result_initialized = true;
        holder.result_complete = true;
        holder.next_pair = 1;
        Ok(())
    }

    /// Retain the resident default from one missing `maps:get/3` lookup.
    #[doc(hidden)]
    pub fn finish_map_query_bif_resident_default_settlement(
        &mut self,
        request: GetMapElementsSettlementRequest,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        let ResidentMapUpdateOperandLocus::Resident(default_role) = holder
            .default
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?
        else {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        };
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(
                holder.kind,
                ResidentMapQueryKind::Bif {
                    operation: ResidentMapQueryBifOperation::MapsGetDefault,
                    ..
                }
            )
            || !holder.missing
            || holder.next_pair != 0
            || holder.keys.len() != 1
            || holder.selection.is_some()
            || holder.semantic_root_admission.is_some()
            || !holder.semantic_roots.is_empty()
            || !holder.candidate_semantics.is_clear()
            || holder.result_initialized
            || holder.result_complete
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        let result = holder
            .category_word(default_role)
            .ok_or(GetMapElementsSettlementFailure::RootInventory)?;
        holder.result = result;
        holder.result_initialized = true;
        holder.result_complete = true;
        holder.next_pair = 1;
        Ok(())
    }

    /// Publish one imported activated default into the selected map BIF root.
    #[doc(hidden)]
    pub fn finish_map_query_bif_activated_default_settlement(
        &mut self,
        request: GetMapElementsSettlementRequest,
        results: dreamvm_gc::ProcessBuiltTermCohort,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(
                (holder.kind, holder.default),
                (
                    ResidentMapQueryKind::Bif {
                        operation: ResidentMapQueryBifOperation::MapsGetDefault,
                        ..
                    },
                    Some(ResidentMapUpdateOperandLocus::Activated(_))
                )
            )
            || !holder.missing
            || holder.next_pair != 0
            || holder.keys.len() != 1
            || holder.selection.is_some()
            || holder.semantic_root_admission.is_some()
            || !holder.semantic_roots.is_empty()
            || !holder.candidate_semantics.is_clear()
            || holder.result_initialized
            || holder.result_complete
            || results.len() != 1
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        let mut result = results
            .into_values()
            .next()
            .ok_or(GetMapElementsSettlementFailure::ResultCardinality)?;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(&mut holder.result);
        holder.result_initialized = true;
        holder.result_complete = true;
        holder.next_pair = 1;
        drop(literal_area_admissions);
        Ok(())
    }

    /// Transfer a completed take query into the existing point-delete owner.
    #[doc(hidden)]
    pub fn bridge_map_take_query(
        &mut self,
        request: &GetMapElementsSettlementRequest,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let query = self
            .resident_get_map_elements
            .as_ref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        let site = match query.kind {
            ResidentMapQueryKind::Bif {
                operation: ResidentMapQueryBifOperation::MapsTake,
                site,
            } => site,
            _ => return Err(GetMapElementsSettlementFailure::StaleRequest),
        };
        if query.generation != request.generation
            || query.resume_ip != self.ip
            || query.resume_ip != request.resume_ip
            || !query.owner.same_dispatch_owner(&request.owner)
            || !query.result_initialized
            || query.result_complete
            || query.missing
            || query.keys.len() != 1
            || query.next_pair != 1
            || query.destinations.len() != 1
            || query.selection.is_some()
            || query.semantic_root_admission.is_some()
            || !query.semantic_roots.is_empty()
            || !query.candidate_semantics.is_clear()
            || self.resident_map_update.is_some()
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        let (destination, dst) = query.destinations[0];
        let generation = self
            .next_map_update_generation
            .ok_or(GetMapElementsSettlementFailure::Allocation)?;
        let next_ip = self
            .ip
            .checked_add(1)
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        let prior = self
            .resident_process_word(destination)
            .map_err(|_| GetMapElementsSettlementFailure::RootInventory)?;
        let mut coordinates = Vec::new();
        let mut roots = Vec::new();
        let mut semantics = Vec::new();
        let mut pairs = Vec::new();
        let mut pair_order = Vec::new();
        let mut pair_scratch = Vec::new();
        let mut resolved = Vec::new();
        let mut selections = Vec::new();
        coordinates
            .try_reserve_exact(query.resident_coordinates.len() + 1)
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        roots
            .try_reserve_exact(query.roots.len() + 1)
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        semantics
            .try_reserve_exact(1)
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        pairs
            .try_reserve_exact(1)
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        pair_order
            .try_reserve_exact(1)
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        pair_scratch
            .try_reserve_exact(1)
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        resolved
            .try_reserve_exact(query.activated_values.len())
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        selections
            .try_reserve_exact(1)
            .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
        coordinates.extend_from_slice(&query.resident_coordinates);
        roots.extend_from_slice(&query.roots);
        let destination_root_ordinal = match coordinates
            .iter()
            .position(|register| *register == destination)
        {
            Some(ordinal) => ordinal,
            None => {
                let ordinal = roots.len();
                coordinates.push(destination);
                roots.push(prior);
                ordinal
            }
        };
        semantics.push(query.result);
        pairs.push((query.keys[0], query.keys[0]));
        pair_order.push(0);
        pair_scratch.push(0);
        resolved.resize(query.activated_values.len(), None);
        // All storage is ready before moving the sole query authority. The
        // captured value becomes an ordinary inventoried semantic-prefix seat.
        let query = self
            .resident_get_map_elements
            .take()
            .expect("validated take query");
        self.resident_map_update = Some(ResidentMapUpdateHolder {
            completion: ResidentMapUpdateCompletion::Take {
                value_semantic_ordinal: 0,
                wrapped: false,
                site,
            },
            generation,
            resume_ip: query.resume_ip,
            next_ip,
            bif_tail: matches!(
                site,
                ResidentStatelessBifSite::CallExtOnly | ResidentStatelessBifSite::TailApply
            ),
            owner: query.owner,
            operation: ResidentMapUpdateOperation::Remove,
            fail: query.fail,
            fail_ip: query.fail_ip,
            destination,
            dst,
            live: self.x_regs.len(),
            y_extent: self.y_top,
            source: query.source,
            resolved_source_role: match query.source {
                ResidentMapUpdateOperandLocus::Resident(role) => Some(role),
                _ => None,
            },
            pairs: pairs.into_boxed_slice(),
            resident_coordinates: coordinates.into_boxed_slice(),
            activated_values: query.activated_values,
            resolved_activated_roles: resolved.into_boxed_slice(),
            destination_root_ordinal,
            roots: roots.into_boxed_slice(),
            semantic_roots: semantics,
            semantic_root_prefix: 1,
            semantic_root_admission: None,
            result: self.nil_word,
            result_initialized: false,
            pair_order: pair_order.into_boxed_slice(),
            pair_scratch: pair_scratch.into_boxed_slice(),
            selections,
            semantic_plan: None,
            direct_hamt_candidates: None,
            source_kind: None,
            candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
            resident_candidate_root: None,
            flat_promotion_hashes: Vec::new(),
            flat_promotion_roles: Vec::new(),
            flat_promotion_order: Vec::new(),
            current_result_semantic_ordinal: None,
            pending_point: None,
            prepared_action: None,
            stage: ResidentMapUpdateStage::ClassifySource,
        });
        self.next_map_update_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        Ok(())
    }

    /// Locate the retained take value and removed map in the full inventory.
    #[doc(hidden)]
    pub fn map_take_result_root_ordinals(
        &self,
        request: &MapUpdateSettlementRequest,
    ) -> Result<[usize; 2], MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let value = match holder.completion {
            ResidentMapUpdateCompletion::Take {
                value_semantic_ordinal,
                wrapped: false,
                ..
            } => value_semantic_ordinal,
            _ => return Err(MapUpdateSettlementFailure::StaleRequest),
        };
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || self.ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || holder.stage != ResidentMapUpdateStage::PointsComplete
            || !holder.result_initialized
            || holder.semantic_roots.len() != holder.semantic_root_prefix
            || value >= holder.semantic_root_prefix
            || holder.semantic_root_admission.is_some()
            || holder.resident_candidate_root.is_some()
            || holder.current_result_semantic_ordinal.is_some()
            || !holder.candidate_semantics.is_clear()
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        Ok([
            holder
                .roots
                .len()
                .checked_add(value)
                .ok_or(MapUpdateSettlementFailure::RootInventory)?,
            holder
                .roots
                .len()
                .checked_add(holder.semantic_roots.len())
                .ok_or(MapUpdateSettlementFailure::RootInventory)?,
        ])
    }

    /// Publish the prepared take tuple into the sole map transaction result.
    #[doc(hidden)]
    pub fn finish_map_take_wrap(
        &mut self,
        request: &MapUpdateSettlementRequest,
        result: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), MapUpdateSettlementFailure> {
        self.map_take_result_root_ordinals(request)?;
        let holder = self
            .resident_map_update
            .as_mut()
            .expect("validated take tuple target");
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(&mut holder.result);
        let ResidentMapUpdateCompletion::Take { wrapped, .. } = &mut holder.completion else {
            unreachable!()
        };
        *wrapped = true;
        drop(literal_area_admissions);
        Ok(())
    }

    /// Resolve the complete-inventory ordinal of a retained `maps:find/2`
    /// value before constructing its `{ok, Value}` result.
    #[doc(hidden)]
    pub fn map_query_bif_find_result_root_ordinal(
        &self,
        request: &GetMapElementsSettlementRequest,
    ) -> Result<usize, GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_ref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(
                holder.kind,
                ResidentMapQueryKind::Bif {
                    operation: ResidentMapQueryBifOperation::MapsFind,
                    ..
                }
            )
            || holder.missing
            || holder.next_pair != holder.keys.len()
            || holder.selection.is_some()
            || holder.semantic_root_admission.is_some()
            || !holder.semantic_roots.is_empty()
            || !holder.candidate_semantics.is_clear()
            || !holder.result_initialized
            || holder.result_complete
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        holder
            .roots
            .len()
            .checked_add(holder.semantic_roots.len())
            .ok_or(GetMapElementsSettlementFailure::RootInventory)
    }

    /// Replace the retained raw `maps:find/2` value with `{ok, Value}`.
    #[doc(hidden)]
    pub fn finish_map_query_bif_find_wrap_settlement(
        &mut self,
        request: GetMapElementsSettlementRequest,
        result: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        self.map_query_bif_find_result_root_ordinal(&request)?;
        let holder = self
            .resident_get_map_elements
            .as_mut()
            .expect("a validated maps:find transaction retains its holder");
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(&mut holder.result);
        holder.result_complete = true;
        drop(literal_area_admissions);
        Ok(())
    }

    /// Publish the current matched value and advance the pair cursor.
    #[doc(hidden)]
    pub fn finish_get_map_elements_settlement(
        &mut self,
        request: GetMapElementsSettlementRequest,
        results: dreamvm_gc::ProcessBuiltTermCohort,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let mut holder = self
            .resident_get_map_elements
            .take()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !(holder.kind == ResidentMapQueryKind::GetMapElements
                || matches!(
                    holder.kind,
                    ResidentMapQueryKind::Bif { operation, .. } if operation.selects_value()
                ))
            || holder.selection.is_some()
            || holder.missing
            || holder.result_initialized
            || holder.result_complete
            || holder.semantic_root_admission.is_some()
            || !holder.semantic_roots.is_empty()
            || !holder.candidate_semantics.is_clear()
        {
            self.resident_get_map_elements = Some(holder);
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        if results.len() != 1 || holder.next_pair >= holder.destinations.len() {
            self.resident_get_map_elements = Some(holder);
            return Err(GetMapElementsSettlementFailure::ResultCardinality);
        }
        if holder.kind == ResidentMapQueryKind::GetMapElements
            && !holder
                .destinations
                .get(holder.next_pair)
                .is_some_and(|(register, prepared)| {
                    self.prepared_operand_destination_matches(*register, *prepared)
                })
        {
            self.resident_get_map_elements = Some(holder);
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        let result = results
            .into_values()
            .next()
            .ok_or(GetMapElementsSettlementFailure::ResultCardinality)?;
        if matches!(holder.kind, ResidentMapQueryKind::Bif { .. }) {
            let next_pair = holder
                .next_pair
                .checked_add(1)
                .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
            if next_pair != holder.keys.len() {
                self.resident_get_map_elements = Some(holder);
                return Err(GetMapElementsSettlementFailure::ResultCardinality);
            }
            let mut result = result;
            let literal_area_admissions = result.take_literal_area_admission_custody();
            result.publish_into(&mut holder.result);
            holder.next_pair = next_pair;
            holder.result_initialized = true;
            holder.result_complete = !matches!(
                holder.kind,
                ResidentMapQueryKind::Bif {
                    operation: ResidentMapQueryBifOperation::MapsFind
                        | ResidentMapQueryBifOperation::MapsTake,
                    ..
                }
            );
            self.resident_get_map_elements = Some(holder);
            drop(literal_area_admissions);
            return Ok(());
        }
        let destination = holder.destinations[holder.next_pair].1;
        let next_pair = holder
            .next_pair
            .checked_add(1)
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        let next_ip = if next_pair == holder.destinations.len() {
            Some(
                self.ip
                    .checked_add(1)
                    .ok_or(GetMapElementsSettlementFailure::StaleRequest)?,
            )
        } else {
            None
        };
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(self.prepared_operand_destination_slot(destination));
        holder.next_pair = next_pair;
        if let Some(next_ip) = next_ip {
            self.ip = next_ip;
        } else {
            self.resident_get_map_elements = Some(holder);
        }
        drop(literal_area_admissions);
        Ok(())
    }

    /// Drop a failed selected map transaction without publishing a register.
    #[doc(hidden)]
    pub fn abort_get_map_elements_settlement(
        &mut self,
        request: GetMapElementsSettlementRequest,
    ) -> Result<(), GetMapElementsSettlementFailure> {
        let holder = self
            .resident_get_map_elements
            .as_ref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || !holder.owner.same_dispatch_owner(&request.owner)
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest);
        }
        self.resident_get_map_elements = None;
        Ok(())
    }

    /// Preadmit one nil semantic-root placeholder before root enumeration.
    ///
    /// Capacity growth completes before the placeholder is pushed, and no
    /// slot reference survives that growth. The returned ordinals name only
    /// the next complete `ResidentMapUpdate` category inventory.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_root_admission(
        &mut self,
        request: &MapUpdateSettlementRequest,
        need: PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<MapUpdateSemanticRootAdmission, MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || holder.semantic_root_admission.is_some()
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let stage_overlay_source = match holder.stage {
            ResidentMapUpdateStage::Query { .. } => {
                let ResidentMapUpdateOperandLocus::Resident(source_role) = holder.source else {
                    return Err(MapUpdateSettlementFailure::InvalidInstruction);
                };
                Some(source_role)
            }
            ResidentMapUpdateStage::PointQuery { .. }
            | ResidentMapUpdateStage::PointInsertion { .. }
            | ResidentMapUpdateStage::PointFlatQuery { .. }
            | ResidentMapUpdateStage::PointFlatInsertion { .. }
            | ResidentMapUpdateStage::PointFlatPromotionHash { .. }
            | ResidentMapUpdateStage::PointFlatPromotionOrder { .. }
            | ResidentMapUpdateStage::DirectHamtLeafHash { .. }
            | ResidentMapUpdateStage::DirectHamtCollisionOrder { .. } => {
                Some(holder.current_result_category_ordinal()?)
            }
            ResidentMapUpdateStage::Hash { .. }
            | ResidentMapUpdateStage::Ordering(_)
            | ResidentMapUpdateStage::Grouping { .. } => None,
            _ => return Err(MapUpdateSettlementFailure::StaleRequest),
        };
        let source_role = need.source_role();
        let role_count = holder
            .roots
            .len()
            .checked_add(holder.semantic_roots.len())
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        let flat_candidate_matches = match need.flat_point_candidate() {
            Some(candidate) => {
                matches!(
                    holder.stage,
                    ResidentMapUpdateStage::PointFlatInsertion {
                        candidate: active_candidate,
                        ..
                    } | ResidentMapUpdateStage::PointFlatPromotionHash {
                        pair: active_candidate,
                        ..
                    } if active_candidate == candidate
                ) && stage_overlay_source == Some(source_role)
                    && holder.resident_candidate_root.is_none()
            }
            None => true,
        };
        if source_role >= role_count
            || !holder
                .candidate_semantics
                .expects_resident_semantic_root(&need)
            || !flat_candidate_matches
            || need.is_overlay_candidate()
                && (stage_overlay_source != Some(source_role)
                    || holder.resident_candidate_root.is_some())
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        if holder.semantic_roots.len() == holder.semantic_roots.capacity() {
            holder
                .semantic_roots
                .try_reserve(1)
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
        }
        let semantic_ordinal = holder.semantic_roots.len();
        let target_category_ordinal = holder
            .roots
            .len()
            .checked_add(semantic_ordinal)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        holder.semantic_roots.push(self.nil_word);
        holder.semantic_root_admission = Some(semantic_ordinal);
        Ok(MapUpdateSemanticRootAdmission {
            generation: holder.generation,
            resume_ip: holder.resume_ip,
            source_role,
            semantic_ordinal,
            source_category_ordinal: source_role,
            target_category_ordinal,
            appended_placeholder: true,
            need,
            fulfillment: MapUpdateSemanticRootFulfillmentState::Pending,
        })
    }

    fn prepare_map_update_activated_operand_admission(
        &mut self,
        request: &MapUpdateSettlementRequest,
        activated_ordinal: usize,
    ) -> Result<MapUpdateActivatedOperandAdmission, MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(holder.stage, ResidentMapUpdateStage::Validated)
            || holder.semantic_root_admission.is_some()
            || holder.result_initialized
            || holder.semantic_roots.len() != holder.semantic_root_prefix
            || !matches!(
                holder.resolved_activated_roles.get(activated_ordinal),
                Some(None)
            )
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        if holder.semantic_roots.len() == holder.semantic_roots.capacity() {
            holder
                .semantic_roots
                .try_reserve(1)
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
        }
        let semantic_ordinal = holder.semantic_roots.len();
        let target_category_ordinal = holder
            .roots
            .len()
            .checked_add(semantic_ordinal)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        holder.semantic_roots.push(self.nil_word);
        holder.semantic_root_admission = Some(semantic_ordinal);
        Ok(MapUpdateActivatedOperandAdmission {
            generation: holder.generation,
            resume_ip: holder.resume_ip,
            activated_ordinal,
            semantic_ordinal,
            target_category_ordinal,
            fulfillment: MapUpdateSemanticRootFulfillmentState::Pending,
        })
    }

    /// Publish one postvalidation effective operand into its inventoried slot.
    #[doc(hidden)]
    pub fn finish_map_update_activated_operand_admission(
        &mut self,
        admission: MapUpdateActivatedOperandAdmission,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != admission.generation
            || holder.resume_ip != admission.resume_ip
            || self.ip != admission.resume_ip
            || admission.semantic_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
            || holder.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.fulfillment != MapUpdateSemanticRootFulfillmentState::InFlight
            || holder.roots.len().checked_add(admission.semantic_ordinal)
                != Some(admission.target_category_ordinal)
            || !matches!(holder.stage, ResidentMapUpdateStage::Validated)
            || holder.result_initialized
            || !matches!(
                holder
                    .resolved_activated_roles
                    .get(admission.activated_ordinal),
                Some(None)
            )
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let target = holder
            .semantic_roots
            .get_mut(admission.semantic_ordinal)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        if *target != self.nil_word {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let mut built = built;
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(target);
        holder.resolved_activated_roles[admission.activated_ordinal] =
            Some(admission.target_category_ordinal);
        if holder.source == ResidentMapUpdateOperandLocus::Activated(admission.activated_ordinal) {
            holder.resolved_source_role = Some(admission.target_category_ordinal);
        }
        holder.semantic_root_prefix = holder.semantic_roots.len();
        holder.semantic_root_admission = None;
        drop(literal_area_admissions);
        Ok(())
    }

    /// Retire one exact uninstalled postvalidation operand placeholder.
    #[doc(hidden)]
    pub fn cancel_map_update_activated_operand_admission(
        &mut self,
        admission: MapUpdateActivatedOperandAdmission,
    ) -> Result<(), MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != admission.generation
            || holder.resume_ip != admission.resume_ip
            || self.ip != admission.resume_ip
            || admission.semantic_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
            || holder.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending
            || holder.roots.len().checked_add(admission.semantic_ordinal)
                != Some(admission.target_category_ordinal)
            || !matches!(holder.stage, ResidentMapUpdateStage::Validated)
            || holder.result_initialized
            || !matches!(
                holder
                    .resolved_activated_roles
                    .get(admission.activated_ordinal),
                Some(None)
            )
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        holder.semantic_roots.pop();
        holder.semantic_root_admission = None;
        Ok(())
    }

    /// Lend the exact map-update source and pending nil tail to a nonmoving projection.
    ///
    /// The settlement request, holder stage and logical need are requalified
    /// before either word is lent. The projector must assign the destination
    /// only after its checks succeed and must not move resident storage.
    #[doc(hidden)]
    pub fn with_resident_map_update_semantic_root_slots<Error>(
        &mut self,
        request: &MapUpdateSettlementRequest,
        admission: &mut MapUpdateSemanticRootAdmission,
        project: impl FnOnce(
            u64,
            usize,
            &PreparedMapUpdateResidentSemanticRootNeed,
            ProcessWord,
            &mut ProcessWord,
        ) -> Result<(), Error>,
    ) -> Result<Result<(), Error>, MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.generation != admission.generation
            || holder.resume_ip != admission.resume_ip
            || self.ip != admission.resume_ip
            || admission.semantic_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
            || holder.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.source_role != admission.source_category_ordinal
            || admission.source_role != admission.need.source_role()
            || admission.source_role >= admission.target_category_ordinal
            || admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending
            || holder.roots.len().checked_add(admission.semantic_ordinal)
                != Some(admission.target_category_ordinal)
            || !admission.appended_placeholder
            || holder
                .semantic_roots
                .get(admission.semantic_ordinal)
                .copied()
                != Some(self.nil_word)
            || !holder
                .candidate_semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let stage_source = match holder.stage {
            ResidentMapUpdateStage::Query { .. } => {
                let ResidentMapUpdateOperandLocus::Resident(role) = holder.source else {
                    return Err(MapUpdateSettlementFailure::InvalidInstruction);
                };
                Some(role)
            }
            ResidentMapUpdateStage::PointQuery { .. }
            | ResidentMapUpdateStage::PointInsertion { .. }
            | ResidentMapUpdateStage::PointFlatQuery { .. }
            | ResidentMapUpdateStage::PointFlatInsertion { .. }
            | ResidentMapUpdateStage::PointFlatPromotionHash { .. }
            | ResidentMapUpdateStage::PointFlatPromotionOrder { .. }
            | ResidentMapUpdateStage::DirectHamtLeafHash { .. }
            | ResidentMapUpdateStage::DirectHamtCollisionOrder { .. } => {
                Some(holder.current_result_category_ordinal()?)
            }
            ResidentMapUpdateStage::Hash { .. }
            | ResidentMapUpdateStage::Ordering(_)
            | ResidentMapUpdateStage::Grouping { .. } => None,
            _ => return Err(MapUpdateSettlementFailure::StaleRequest),
        };
        if admission.need.is_overlay_candidate()
            && (stage_source != Some(admission.source_role)
                || holder.resident_candidate_root.is_some())
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        if let Some(candidate) = admission.need.flat_point_candidate()
            && (!matches!(holder.stage,
                ResidentMapUpdateStage::PointFlatInsertion { candidate: active, .. }
                | ResidentMapUpdateStage::PointFlatPromotionHash { pair: active, .. }
                    if active == candidate)
                || stage_source != Some(admission.source_role)
                || holder.resident_candidate_root.is_some())
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let source = if admission.source_role < holder.roots.len() {
            holder.roots.get(admission.source_role)
        } else {
            holder
                .semantic_roots
                .get(admission.source_role - holder.roots.len())
        }
        .copied()
        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if !admission.begin_fulfillment() {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let outcome = project(
            admission.update_generation(),
            admission.source_role,
            &admission.need,
            source,
            &mut holder.semantic_roots[admission.semantic_ordinal],
        );
        match &outcome {
            Ok(()) => admission.mark_fulfilled(),
            Err(_) => admission.restore_unfulfilled(),
        }
        Ok(outcome)
    }

    /// Commit one fulfilled tail placeholder to its holder root ordinal.
    #[doc(hidden)]
    pub fn finish_map_update_semantic_root_admission(
        &mut self,
        admission: MapUpdateSemanticRootAdmission,
    ) -> Result<usize, MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let stage_candidate = match holder.stage {
            ResidentMapUpdateStage::Query { candidate, .. } => Some(candidate),
            ResidentMapUpdateStage::PointQuery { candidate, .. }
            | ResidentMapUpdateStage::PointInsertion { candidate, .. }
            | ResidentMapUpdateStage::PointFlatInsertion { candidate, .. }
            | ResidentMapUpdateStage::DirectHamtCollisionOrder { candidate, .. }
            | ResidentMapUpdateStage::PointFlatPromotionHash {
                pair: candidate, ..
            } => Some(candidate),
            ResidentMapUpdateStage::PointFlatQuery { .. }
            | ResidentMapUpdateStage::PointFlatPromotionOrder { .. }
            | ResidentMapUpdateStage::DirectHamtLeafHash { .. }
            | ResidentMapUpdateStage::Hash { .. }
            | ResidentMapUpdateStage::Ordering(_)
            | ResidentMapUpdateStage::Grouping { .. } => None,
            _ => return Err(MapUpdateSettlementFailure::StaleRequest),
        };
        if holder.generation != admission.generation
            || holder.resume_ip != admission.resume_ip
            || self.ip != admission.resume_ip
            || admission.semantic_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
            || holder.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.source_role != admission.source_category_ordinal
            || admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Fulfilled
            || holder.roots.len().checked_add(admission.semantic_ordinal)
                != Some(admission.target_category_ordinal)
            || !admission.appended_placeholder
            || !holder
                .candidate_semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        if admission.need.is_overlay_candidate() {
            let candidate = stage_candidate.ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            holder.resident_candidate_root = Some((candidate, admission.target_category_ordinal));
        } else if let Some(candidate) = admission.need.flat_point_candidate() {
            if stage_candidate != Some(candidate) || holder.resident_candidate_root.is_some() {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            holder
                .candidate_semantics
                .accept_flat_point_candidate_root(&admission.need)
                .map_err(map_map_update_semantic_plan_failure)?;
            holder.resident_candidate_root = Some((candidate, admission.target_category_ordinal));
        } else {
            holder
                .candidate_semantics
                .bind_resident_semantic_root(&admission.need, admission.target_category_ordinal)
                .map_err(map_map_update_semantic_plan_failure)?;
        }
        holder.semantic_root_admission = None;
        Ok(admission.semantic_ordinal)
    }

    fn advance_selected_map_update_group(
        &mut self,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let ResidentMapUpdateStage::Selected {
            pair_position,
            next_position,
            hash,
            candidate,
        } = holder.stage
        else {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        };
        if next_position <= pair_position
            || next_position > holder.pair_order.len()
            || holder.selections.len() >= holder.selections.capacity()
        {
            return Err(MapUpdateSettlementFailure::InvalidInstruction);
        }
        if holder.operation == ResidentMapUpdateOperation::Exact && candidate.is_none() {
            holder.enter_failure(ResidentMapUpdateExceptionKind::BadKey { pair_position })?;
            return Ok(MapUpdateSettlementAction::BadKey);
        }
        let route = match (holder.source, holder.source_kind, candidate) {
            (_, _, None) => ResidentMapUpdateSelectedRoute::Missing,
            (
                ResidentMapUpdateOperandLocus::Resident(_),
                Some(PreparedMapUpdateSourceKind::Flat),
                Some(pair),
            ) => ResidentMapUpdateSelectedRoute::FlatMembership(pair),
            (
                ResidentMapUpdateOperandLocus::Resident(_),
                Some(PreparedMapUpdateSourceKind::Hamt),
                Some(candidate),
            ) => ResidentMapUpdateSelectedRoute::HamtCandidate(candidate),
            (
                ResidentMapUpdateOperandLocus::Resident(_),
                Some(PreparedMapUpdateSourceKind::DirectHamt),
                Some(candidate),
            ) => ResidentMapUpdateSelectedRoute::DirectHamtCandidate(candidate),
            (ResidentMapUpdateOperandLocus::Activated(_), None, Some(pair)) => {
                ResidentMapUpdateSelectedRoute::ActivatedMembership(pair)
            }
            _ => return Err(MapUpdateSettlementFailure::StaleRequest),
        };
        holder.selections.push(ResidentMapUpdateSelection {
            pair_position,
            hash,
            route,
        });
        holder.candidate_semantics.clear();
        holder.semantic_roots.truncate(holder.semantic_root_prefix);
        holder.resident_candidate_root = None;
        holder.direct_hamt_candidates = None;
        if next_position < holder.pair_order.len() {
            holder.stage = ResidentMapUpdateStage::Grouping {
                group_start: next_position,
                probe: next_position
                    .checked_add(1)
                    .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
            };
            holder.normalize_grouping()?;
            Ok(MapUpdateSettlementAction::Service {
                allocation_retry: false,
            })
        } else {
            holder.stage = ResidentMapUpdateStage::Validated;
            Ok(MapUpdateSettlementAction::Service {
                allocation_retry: false,
            })
        }
    }

    fn start_or_resume_flat_map_update_point(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        current: ExecutionWord,
        lease: &SchedulerTermLease,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let stage = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?
            .stage;
        if let ResidentMapUpdateStage::PointStart { selection } = stage {
            let pair_count = terms
                .map_update_flat_pair_count(lease, current)
                .map_err(map_map_update_semantic_plan_failure)?;
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if holder.stage != stage
                || holder.semantic_root_admission.is_some()
                || holder.resident_candidate_root.is_some()
                || !holder.candidate_semantics.is_clear()
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            holder.stage = ResidentMapUpdateStage::PointFlatQuery {
                selection,
                pair_count,
            };
            return Ok(MapUpdateSettlementAction::Service {
                allocation_retry: false,
            });
        }

        if let ResidentMapUpdateStage::PointFlatQuery {
            selection,
            pair_count,
        } = stage
        {
            let progress = {
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let current_role = holder.current_result_category_ordinal()?;
                let (key_role, _, _) = holder.selected_point_roles(selection)?;
                let incoming = holder
                    .category_word(key_role)
                    .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                let roots =
                    PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
                let capability = holder
                    .owner
                    .activated_module()
                    .lexical_semantic_capability();
                terms.start_or_resume_map_update_semantic_pair(
                    lease,
                    request.generation.get(),
                    &mut holder.candidate_semantics,
                    roots,
                    &capability,
                    PreparedLexicalSemanticPurpose::MapMembership,
                    PreparedLexicalSemanticOperandRef::Resident(current),
                    Some(current_role),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(incoming),
                    Some(key_role),
                    None,
                    SEMANTIC_SLICE_WORK,
                )
            };
            let progress = progress.map_err(|failure| {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    failure.work_charged,
                );
                MapUpdateSettlementFailure::InvalidInstruction
            })?;
            return match progress {
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                    work_charged,
                    ..
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_pair_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                    work_charged,
                    ..
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_binding_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                    ..
                } => Err(MapUpdateSettlementFailure::InvalidInstruction),
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let admission =
                        self.prepare_map_update_semantic_root_admission(request, need)?;
                    Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                    work_charged,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_resident_identity_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                    work_charged,
                    duplicate_role,
                    canonical_role,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    self.resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                    work_charged,
                    selected,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let holder = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    holder.candidate_semantics.clear();
                    holder.clear_point_semantic_suffix()?;
                    holder.stage = match selected {
                        Some(pair) if pair < pair_count => ResidentMapUpdateStage::PointReady {
                            selection,
                            route: if holder.operation == ResidentMapUpdateOperation::Remove {
                                PreparedMapUpdatePointRoute::FlatRemove { pair, pair_count }
                            } else {
                                PreparedMapUpdatePointRoute::FlatReplace { pair, pair_count }
                            },
                        },
                        None if holder.operation == ResidentMapUpdateOperation::Assoc => {
                            ResidentMapUpdateStage::PointFlatInsertion {
                                selection,
                                candidate: 0,
                                pair_count,
                            }
                        }
                        None if holder.operation == ResidentMapUpdateOperation::Remove => {
                            ResidentMapUpdateStage::PointReady {
                                selection,
                                route: PreparedMapUpdatePointRoute::RemoveMissing,
                            }
                        }
                        _ => return Err(MapUpdateSettlementFailure::InvalidInstruction),
                    };
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                    work_charged,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_hybrid_schedule_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
                | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                    Err(MapUpdateSettlementFailure::InvalidInstruction)
                }
            };
        }

        if let ResidentMapUpdateStage::PointFlatPromotionHash {
            selection,
            insertion,
            pair_count,
            pair,
        } = stage
        {
            if pair_count < 32 || insertion > pair_count || pair > pair_count {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            if pair == pair_count {
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if holder.flat_promotion_hashes.len() != pair_count
                    || holder.flat_promotion_roles.len() != pair_count
                    || !holder.flat_promotion_order.is_empty()
                    || holder.flat_promotion_order.capacity() < pair_count + 1
                    || holder.semantic_root_admission.is_some()
                    || holder.resident_candidate_root.is_some()
                    || !holder.candidate_semantics.is_clear()
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                holder.flat_promotion_order.extend(0..=pair_count);
                holder.stage = ResidentMapUpdateStage::PointFlatPromotionOrder {
                    selection,
                    insertion,
                    pair_count,
                    sorted: 1,
                    cursor: 1,
                };
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                });
            }

            let needs_root = self
                .resident_map_update
                .as_ref()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                .resident_candidate_root
                .is_none();
            if needs_root {
                let need = {
                    let holder = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    if holder.flat_promotion_hashes.len() != pair
                        || holder.flat_promotion_roles.len() != pair
                    {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                    let current_role = holder.current_result_category_ordinal()?;
                    terms
                        .prepare_map_update_flat_key_root_need(
                            lease,
                            request.generation.get(),
                            current_role,
                            current,
                            pair,
                            &mut holder.candidate_semantics,
                        )
                        .map_err(map_map_update_semantic_plan_failure)?
                };
                let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
                return Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission });
            }

            let progress = {
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let (root_role, _) = holder
                    .resident_candidate(pair)
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let roots =
                    PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
                let capability = holder
                    .owner
                    .activated_module()
                    .lexical_semantic_capability();
                terms.start_or_resume_map_update_rooted_hash(
                    lease,
                    request.generation.get(),
                    root_role,
                    roots,
                    &mut holder.candidate_semantics,
                    &capability,
                    SEMANTIC_SLICE_WORK,
                )
            };
            let progress = progress.map_err(|failure| {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    failure.work_charged,
                );
                MapUpdateSettlementFailure::InvalidInstruction
            })?;
            return match progress {
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                    work_charged,
                    ..
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_hash_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                    work_charged,
                    ..
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_binding_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                    ..
                } => Err(MapUpdateSettlementFailure::InvalidInstruction),
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let admission =
                        self.prepare_map_update_semantic_root_admission(request, need)?;
                    Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                    work_charged,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_resident_identity_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                    work_charged,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_hybrid_schedule_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                    work_charged,
                    duplicate_role,
                    canonical_role,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    self.resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::ReadyHash { work_charged, hash } => {
                    let holder = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    let (role, _) = holder
                        .resident_candidate(pair)
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    if holder.stage != stage
                        || holder.flat_promotion_hashes.len() != pair
                        || holder.flat_promotion_roles.len() != pair
                        || holder.flat_promotion_hashes.len()
                            == holder.flat_promotion_hashes.capacity()
                        || holder.flat_promotion_roles.len()
                            == holder.flat_promotion_roles.capacity()
                    {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    holder.flat_promotion_hashes.push(hash);
                    holder.flat_promotion_roles.push(role);
                    holder.candidate_semantics.clear();
                    holder.truncate_flat_promotion_hash_suffix()?;
                    holder.stage = ResidentMapUpdateStage::PointFlatPromotionHash {
                        selection,
                        insertion,
                        pair_count,
                        pair: pair
                            .checked_add(1)
                            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
                    };
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity { .. }
                | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                    Err(MapUpdateSettlementFailure::InvalidInstruction)
                }
            };
        }

        if let ResidentMapUpdateStage::PointFlatPromotionOrder {
            selection,
            insertion,
            pair_count,
            sorted,
            cursor,
        } = stage
        {
            let promoted_count = pair_count
                .checked_add(1)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            if pair_count < 32
                || insertion > pair_count
                || sorted == 0
                || sorted >= promoted_count
                || cursor == 0
                || cursor > sorted
            {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            let (left_role, right_role, left, right) = {
                let holder = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if holder.flat_promotion_hashes.len() != pair_count
                    || holder.flat_promotion_roles.len() != pair_count
                    || holder.flat_promotion_order.len() != promoted_count
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                let left_pair = *holder
                    .flat_promotion_order
                    .get(cursor)
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let right_pair = *holder
                    .flat_promotion_order
                    .get(cursor - 1)
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let left_role =
                    holder.flat_promotion_output_role(selection, insertion, left_pair)?;
                let right_role =
                    holder.flat_promotion_output_role(selection, insertion, right_pair)?;
                let left = holder
                    .category_word(left_role)
                    .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                let right = holder
                    .category_word(right_role)
                    .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                (left_role, right_role, left, right)
            };
            let progress = {
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let roots =
                    PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
                let capability = holder
                    .owner
                    .activated_module()
                    .lexical_semantic_capability();
                terms.start_or_resume_map_update_semantic_pair(
                    lease,
                    request.generation.get(),
                    &mut holder.candidate_semantics,
                    roots,
                    &capability,
                    PreparedLexicalSemanticPurpose::TotalOrder,
                    PreparedLexicalSemanticOperandRef::Resident(left),
                    Some(left_role),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(right),
                    Some(right_role),
                    None,
                    SEMANTIC_SLICE_WORK,
                )
            };
            let progress = progress.map_err(|failure| {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    failure.work_charged,
                );
                MapUpdateSettlementFailure::InvalidInstruction
            })?;
            return match progress {
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                    work_charged,
                    ..
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_pair_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                    work_charged,
                    ..
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_binding_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                    ..
                } => Err(MapUpdateSettlementFailure::InvalidInstruction),
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let admission =
                        self.prepare_map_update_semantic_root_admission(request, need)?;
                    Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                    work_charged,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_resident_identity_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                    work_charged,
                    duplicate_role,
                    canonical_role,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    self.resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                    work_charged,
                    order,
                } => {
                    if order == core::cmp::Ordering::Equal {
                        return Err(MapUpdateSettlementFailure::InvalidInstruction);
                    }
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let holder = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    if holder.stage != stage {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                    if order == core::cmp::Ordering::Less {
                        holder.flat_promotion_order.swap(cursor, cursor - 1);
                    }
                    holder.candidate_semantics.clear();
                    holder.truncate_flat_promotion_hash_suffix()?;
                    let inserted = order == core::cmp::Ordering::Greater || cursor == 1;
                    let next_sorted = if inserted { sorted + 1 } else { sorted };
                    let next_cursor = if inserted { next_sorted } else { cursor - 1 };
                    if next_sorted == promoted_count {
                        holder.flat_promotion_roles.clear();
                        holder.clear_point_semantic_suffix()?;
                        holder.stage = ResidentMapUpdateStage::PointReady {
                            selection,
                            route: PreparedMapUpdatePointRoute::FlatPromote {
                                insertion,
                                pair_count,
                            },
                        };
                    } else {
                        holder.stage = ResidentMapUpdateStage::PointFlatPromotionOrder {
                            selection,
                            insertion,
                            pair_count,
                            sorted: next_sorted,
                            cursor: next_cursor,
                        };
                    }
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                    work_charged,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reserved = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_hybrid_schedule_capacity();
                    match reserved {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
                | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. } => {
                    Err(MapUpdateSettlementFailure::InvalidInstruction)
                }
            };
        }

        let ResidentMapUpdateStage::PointFlatInsertion {
            selection,
            candidate,
            pair_count,
        } = stage
        else {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        };
        if candidate > pair_count {
            return Err(MapUpdateSettlementFailure::InvalidInstruction);
        }
        if pair_count >= 32 {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            match holder.reserve_flat_promotion(pair_count) {
                Ok(()) => {}
                Err(MapUpdateSettlementFailure::Allocation) => {
                    return Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: true,
                    });
                }
                Err(failure) => return Err(failure),
            }
        }
        if candidate == pair_count {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if pair_count >= 32 {
                holder.stage = ResidentMapUpdateStage::PointFlatPromotionHash {
                    selection,
                    insertion: candidate,
                    pair_count,
                    pair: 0,
                };
            } else {
                holder.stage = ResidentMapUpdateStage::PointReady {
                    selection,
                    route: PreparedMapUpdatePointRoute::FlatInsert {
                        insertion: candidate,
                        pair_count,
                    },
                };
            }
            return Ok(MapUpdateSettlementAction::Service {
                allocation_retry: false,
            });
        }
        let needs_root = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?
            .resident_candidate_root
            .is_none();
        let progress = if needs_root {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let current_role = holder.current_result_category_ordinal()?;
            let (key_role, _, _) = holder.selected_point_roles(selection)?;
            let roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            let progress = terms.prepare_map_update_flat_key_order(
                lease,
                request.generation.get(),
                current_role,
                candidate,
                key_role,
                roots,
                &capability,
                &mut holder.candidate_semantics,
                SEMANTIC_SLICE_WORK,
            );
            progress.map_err(|failure| {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    failure.work_charged,
                );
                match failure.rejection {
                    dreamvm_term::PreparedMapUpdateCandidateSemanticRejection::Plan(rejection) => {
                        map_map_update_semantic_plan_failure(rejection)
                    }
                    dreamvm_term::PreparedMapUpdateCandidateSemanticRejection::Semantic(_) => {
                        MapUpdateSettlementFailure::InvalidInstruction
                    }
                }
            })?
        } else {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let (key_role, _, _) = holder.selected_point_roles(selection)?;
            let incoming = holder
                .category_word(key_role)
                .ok_or(MapUpdateSettlementFailure::RootInventory)?;
            let (candidate_role, candidate_word) = holder
                .resident_candidate(candidate)
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            terms
                .start_or_resume_map_update_semantic_pair(
                    lease,
                    request.generation.get(),
                    &mut holder.candidate_semantics,
                    roots,
                    &capability,
                    PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
                    PreparedLexicalSemanticOperandRef::Resident(incoming),
                    Some(key_role),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(candidate_word),
                    Some(candidate_role),
                    None,
                    SEMANTIC_SLICE_WORK,
                )
                .map_err(|failure| {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        failure.work_charged,
                    );
                    MapUpdateSettlementFailure::InvalidInstruction
                })?
        };
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_pair_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_binding_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
                Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_resident_identity_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                self.resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                work_charged,
                order,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                holder.candidate_semantics.clear();
                holder.clear_point_semantic_suffix()?;
                holder.stage = match order {
                    core::cmp::Ordering::Less if pair_count >= 32 => {
                        ResidentMapUpdateStage::PointFlatPromotionHash {
                            selection,
                            insertion: candidate,
                            pair_count,
                            pair: 0,
                        }
                    }
                    core::cmp::Ordering::Less => ResidentMapUpdateStage::PointReady {
                        selection,
                        route: PreparedMapUpdatePointRoute::FlatInsert {
                            insertion: candidate,
                            pair_count,
                        },
                    },
                    core::cmp::Ordering::Greater => ResidentMapUpdateStage::PointFlatInsertion {
                        selection,
                        candidate: candidate
                            .checked_add(1)
                            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
                        pair_count,
                    },
                    core::cmp::Ordering::Equal => {
                        return Err(MapUpdateSettlementFailure::InvalidInstruction);
                    }
                };
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hybrid_schedule_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    fn advance_direct_hamt_semantic_pair(
        &mut self,
        request: &MapUpdateSettlementRequest,
        progress: Result<
            PreparedMapUpdateCandidateSemanticProgress,
            PreparedMapUpdateCandidateSemanticFailure,
        >,
    ) -> Result<MapUpdateSemanticPairStep, MapUpdateSettlementFailure> {
        let progress = progress.map_err(|failure| {
            charge_lexical_semantic_work(
                &mut self.fcalls,
                &mut self.virtual_reduction_adjustment,
                failure.work_charged,
            );
            MapUpdateSettlementFailure::InvalidInstruction
        })?;
        let reserve = |holder: &mut ResidentMapUpdateHolder,
                       capacity: fn(
            &mut PreparedMapUpdateCandidateSemanticWorkspace,
        )
            -> Result<(), PreparedMapUpdateSemanticPlanRejection>| {
            match capacity(&mut holder.candidate_semantics) {
                Ok(()) => Ok(false),
                Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => Ok(true),
                Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
            }
        };
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                Ok(MapUpdateSemanticPairStep::Continue {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let retry = reserve(
                    self.resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?,
                    PreparedMapUpdateCandidateSemanticWorkspace::try_reserve_pending_pair_capacity,
                )?;
                Ok(MapUpdateSemanticPairStep::Continue {
                    allocation_retry: retry,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let retry = reserve(
                    self.resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?,
                    PreparedMapUpdateCandidateSemanticWorkspace::try_reserve_pending_hash_capacity,
                )?;
                Ok(MapUpdateSemanticPairStep::Continue {
                    allocation_retry: retry,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let retry = reserve(
                    self.resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?,
                    PreparedMapUpdateCandidateSemanticWorkspace::try_reserve_pending_binding_capacity,
                )?;
                Ok(MapUpdateSemanticPairStep::Continue {
                    allocation_retry: retry,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
                Ok(MapUpdateSemanticPairStep::NeedResidentSemanticRoot(
                    admission,
                ))
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let retry = reserve(
                    self.resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?,
                    PreparedMapUpdateCandidateSemanticWorkspace::try_reserve_pending_resident_identity_capacity,
                )?;
                Ok(MapUpdateSemanticPairStep::Continue {
                    allocation_retry: retry,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let retry = reserve(
                    self.resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?,
                    PreparedMapUpdateCandidateSemanticWorkspace::try_reserve_pending_hybrid_schedule_capacity,
                )?;
                Ok(MapUpdateSemanticPairStep::Continue {
                    allocation_retry: retry,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                self.resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                Ok(MapUpdateSemanticPairStep::Continue {
                    allocation_retry: false,
                })
            }
            ready @ (PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership {
                ..
            }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. }) => {
                Ok(MapUpdateSemanticPairStep::Ready(ready))
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the join keeps exact update, term context, lease, source, role, receipt, candidate and root-prefix qualifications explicit"
    )]
    fn ensure_direct_hamt_candidate_root(
        &mut self,
        update_generation: u64,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        source_role: usize,
        receipt: &PreparedDirectHamtPointCandidates,
        candidate: usize,
        base_semantic_len: usize,
    ) -> Result<Option<usize>, MapUpdateSettlementFailure> {
        let existing_role = {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let candidate_root = holder.resident_candidate_root;
            if let Some((active, role)) = candidate_root {
                if active != candidate
                    || role
                        > holder
                            .roots
                            .len()
                            .checked_add(base_semantic_len)
                            .ok_or(MapUpdateSettlementFailure::RootInventory)?
                    || holder.category_word(role).is_none()
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                Some(role)
            } else {
                if holder.semantic_root_admission.is_some()
                    || holder.semantic_roots.len() != base_semantic_len
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                if holder.semantic_roots.try_reserve(1).is_err() {
                    return Ok(None);
                }
                None
            }
        };
        let key = match terms.direct_hamt_point_candidate_key(
            lease,
            source,
            update_generation,
            source_role,
            receipt,
            candidate,
        ) {
            Ok(key) => key,
            Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => return Ok(None),
            Err(rejection) => return Err(map_map_update_semantic_plan_failure(rejection)),
        };
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if let Some(role) = existing_role {
            if holder.category_word(role) != Some(key) {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            return Ok(Some(role));
        }
        if holder.resident_candidate_root.is_some()
            || holder.semantic_root_admission.is_some()
            || holder.semantic_roots.len() != base_semantic_len
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let semantic_ordinal = holder.semantic_roots.len();
        let role = holder
            .roots
            .len()
            .checked_add(semantic_ordinal)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        holder.semantic_roots.push(key);
        holder.resident_candidate_root = Some((candidate, role));
        Ok(Some(role))
    }

    fn prepare_direct_hamt_candidates(
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<PreparedDirectHamtPointCandidates, MapUpdateSettlementFailure> {
        let receipt = terms
            .prepare_direct_hamt_point_candidates(
                lease,
                source,
                update_generation,
                source_role,
                hash,
            )
            .map_err(map_map_update_semantic_plan_failure)?;
        let terminal_matches = match receipt.terminal() {
            PreparedDirectHamtPointTerminal::EmptySlot => receipt.candidate_count() == 0,
            PreparedDirectHamtPointTerminal::Leaf => receipt.candidate_count() == 1,
            PreparedDirectHamtPointTerminal::Collision => receipt.candidate_count() != 0,
        };
        if receipt.update_generation() != update_generation
            || receipt.source_role() != source_role
            || receipt.hash() != hash
            || receipt.candidate_count() > receipt.pair_count()
            || !terminal_matches
        {
            return Err(MapUpdateSettlementFailure::InvalidInstruction);
        }
        Ok(receipt)
    }

    fn start_or_resume_direct_hamt_semantic_pair(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        left: ResidentMapUpdateOperandLocus,
        right_role: usize,
        purpose: PreparedLexicalSemanticPurpose,
    ) -> Result<MapUpdateSemanticPairStep, MapUpdateSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let progress = {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let right = holder
                .category_word(right_role)
                .ok_or(MapUpdateSettlementFailure::RootInventory)?;
            let roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            match left {
                ResidentMapUpdateOperandLocus::Resident(role) => {
                    let left = holder
                        .category_word(role)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    terms.start_or_resume_map_update_semantic_pair(
                        lease,
                        request.generation.get(),
                        &mut holder.candidate_semantics,
                        roots,
                        &capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Resident(left),
                        Some(role),
                        None,
                        PreparedLexicalSemanticOperandRef::Resident(right),
                        Some(right_role),
                        None,
                        SEMANTIC_SLICE_WORK,
                    )
                }
                ResidentMapUpdateOperandLocus::Activated(ordinal) => {
                    let value = holder
                        .activated_values
                        .get(ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let operand = holder
                        .owner
                        .activated_module()
                        .operand(value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    operand
                        .with_term_ref(|left| {
                            terms.start_or_resume_map_update_semantic_pair(
                                lease,
                                request.generation.get(),
                                &mut holder.candidate_semantics,
                                roots,
                                &capability,
                                purpose,
                                PreparedLexicalSemanticOperandRef::Activated(&left),
                                None,
                                Some(ordinal),
                                PreparedLexicalSemanticOperandRef::Resident(right),
                                Some(right_role),
                                None,
                                SEMANTIC_SLICE_WORK,
                            )
                        })
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                }
            }
        };
        self.advance_direct_hamt_semantic_pair(request, progress)
    }

    fn start_or_resume_direct_hamt_map_update_query(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        source_role: usize,
        source: ExecutionWord,
        lease: &SchedulerTermLease,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        let (pair_position, next_position, hash, candidate, prefix, retained) = {
            let holder = self
                .resident_map_update
                .as_ref()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let ResidentMapUpdateStage::Query {
                pair_position,
                next_position,
                hash,
                candidate,
            } = holder.stage
            else {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            };
            if holder.source_kind != Some(PreparedMapUpdateSourceKind::DirectHamt)
                || holder.semantic_plan.is_some()
                || holder.semantic_root_admission.is_some()
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            (
                pair_position,
                next_position,
                hash,
                candidate,
                holder.semantic_root_prefix,
                holder.direct_hamt_candidates,
            )
        };
        let receipt = match retained {
            Some(receipt)
                if receipt.update_generation() == request.generation.get()
                    && receipt.source_role() == source_role
                    && receipt.hash() == hash =>
            {
                receipt
            }
            Some(_) if candidate != 0 => {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            _ if candidate == 0 => {
                let receipt = Self::prepare_direct_hamt_candidates(
                    terms,
                    lease,
                    source,
                    request.generation.get(),
                    source_role,
                    hash,
                )?;
                self.resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .direct_hamt_candidates = Some(receipt);
                receipt
            }
            _ => return Err(MapUpdateSettlementFailure::StaleRequest),
        };
        let candidate_count = receipt.candidate_count();
        if candidate > candidate_count {
            return Err(MapUpdateSettlementFailure::InvalidInstruction);
        }
        if candidate == candidate_count {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if holder.semantic_roots.len() != prefix
                || holder.resident_candidate_root.is_some()
                || !holder.candidate_semantics.is_clear()
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            holder.direct_hamt_candidates = None;
            holder.stage = ResidentMapUpdateStage::Selected {
                pair_position,
                next_position,
                hash,
                candidate: None,
            };
            return Ok(MapUpdateSettlementAction::Service {
                allocation_retry: false,
            });
        }
        let pair_index = self
            .resident_map_update
            .as_ref()
            .and_then(|holder| holder.pair_order.get(pair_position).copied())
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        let left = self
            .resident_map_update
            .as_ref()
            .and_then(|holder| holder.pairs.get(pair_index).map(|pair| pair.0))
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        let Some(candidate_role) = self.ensure_direct_hamt_candidate_root(
            request.generation.get(),
            terms,
            lease,
            source,
            source_role,
            &receipt,
            candidate,
            prefix,
        )?
        else {
            return Ok(MapUpdateSettlementAction::Service {
                allocation_retry: true,
            });
        };
        let step = self.start_or_resume_direct_hamt_semantic_pair(
            request,
            terms,
            lease,
            left,
            candidate_role,
            PreparedLexicalSemanticPurpose::ExactEquality,
        )?;
        match step {
            MapUpdateSemanticPairStep::Continue { allocation_retry } => {
                Ok(MapUpdateSettlementAction::Service { allocation_retry })
            }
            MapUpdateSemanticPairStep::NeedResidentSemanticRoot(admission) => {
                Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
            }
            MapUpdateSemanticPairStep::Ready(
                PreparedMapUpdateCandidateSemanticProgress::Ready {
                    work_charged,
                    equal,
                },
            ) => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if holder.stage
                    != (ResidentMapUpdateStage::Query {
                        pair_position,
                        next_position,
                        hash,
                        candidate,
                    })
                    || holder.direct_hamt_candidates != Some(receipt)
                    || !holder.direct_hamt_candidate_root_matches(
                        candidate,
                        holder
                            .roots
                            .len()
                            .checked_add(prefix)
                            .ok_or(MapUpdateSettlementFailure::RootInventory)?,
                    )
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                holder.candidate_semantics.clear();
                holder.semantic_roots.truncate(prefix);
                holder.resident_candidate_root = None;
                if equal {
                    holder.direct_hamt_candidates = None;
                    holder.stage = ResidentMapUpdateStage::Selected {
                        pair_position,
                        next_position,
                        hash,
                        candidate: Some(candidate),
                    };
                } else if candidate + 1 < candidate_count {
                    holder.stage = ResidentMapUpdateStage::Query {
                        pair_position,
                        next_position,
                        hash,
                        candidate: candidate + 1,
                    };
                } else {
                    holder.direct_hamt_candidates = None;
                    holder.stage = ResidentMapUpdateStage::Selected {
                        pair_position,
                        next_position,
                        hash,
                        candidate: None,
                    };
                }
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            MapUpdateSemanticPairStep::Ready(_) => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    fn start_or_resume_direct_hamt_map_update_point(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let stage = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?
            .stage;
        if let ResidentMapUpdateStage::PointStart { selection } = stage {
            let (current_role, current, hash) = {
                let holder = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if holder.semantic_plan.is_some()
                    || holder.direct_hamt_candidates.is_some()
                    || holder.resident_candidate_root.is_some()
                    || !holder.candidate_semantics.is_clear()
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                let current_role = holder.current_result_category_ordinal()?;
                let (_, _, hash) = holder.selected_point_roles(selection)?;
                (current_role, holder.current_result_word()?, hash)
            };
            let receipt = Self::prepare_direct_hamt_candidates(
                terms,
                lease,
                current,
                request.generation.get(),
                current_role,
                hash,
            )?;
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if holder.stage != stage
                || holder.direct_hamt_candidates.is_some()
                || holder.semantic_root_admission.is_some()
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            holder.direct_hamt_candidates = Some(receipt);
            holder.stage = ResidentMapUpdateStage::PointQuery {
                selection,
                candidate: 0,
                overlay_candidates: 0,
                base_candidates: receipt.candidate_count(),
            };
            return Ok(MapUpdateSettlementAction::Service {
                allocation_retry: false,
            });
        }

        if let ResidentMapUpdateStage::PointQuery {
            selection,
            candidate,
            overlay_candidates: 0,
            base_candidates,
        } = stage
        {
            let (current_role, current, key_role, operation, receipt, base_semantic_len) = {
                let holder = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let current_role = holder.current_result_category_ordinal()?;
                let (key_role, _, hash) = holder.selected_point_roles(selection)?;
                let receipt = holder
                    .direct_hamt_candidates
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if receipt.update_generation() != request.generation.get()
                    || receipt.source_role() != current_role
                    || receipt.hash() != hash
                    || receipt.candidate_count() != base_candidates
                    || holder.semantic_plan.is_some()
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                let current_ordinal = holder
                    .current_result_semantic_ordinal
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let base_semantic_len = current_ordinal
                    .checked_add(1)
                    .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                (
                    current_role,
                    holder.current_result_word()?,
                    key_role,
                    holder.operation,
                    receipt,
                    base_semantic_len,
                )
            };
            if candidate > base_candidates {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            if candidate == base_candidates {
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if holder.resident_candidate_root.is_some()
                    || holder.semantic_roots.len() != base_semantic_len
                    || !holder.candidate_semantics.is_clear()
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                match operation {
                    ResidentMapUpdateOperation::Remove => {
                        holder.direct_hamt_candidates = None;
                        holder.stage = ResidentMapUpdateStage::PointReady {
                            selection,
                            route: PreparedMapUpdatePointRoute::RemoveMissing,
                        };
                    }
                    ResidentMapUpdateOperation::Assoc => match receipt.terminal() {
                        PreparedDirectHamtPointTerminal::EmptySlot => {
                            holder.direct_hamt_candidates = None;
                            holder.stage = ResidentMapUpdateStage::PointReady {
                                selection,
                                route: PreparedMapUpdatePointRoute::DirectHamtInsert {
                                    pair_count: receipt.pair_count(),
                                    route: PreparedDirectHamtInsertRoute::EmptySlot,
                                },
                            };
                        }
                        PreparedDirectHamtPointTerminal::Leaf => {
                            holder.stage = ResidentMapUpdateStage::DirectHamtLeafHash { selection };
                        }
                        PreparedDirectHamtPointTerminal::Collision => {
                            holder.stage = ResidentMapUpdateStage::DirectHamtCollisionOrder {
                                selection,
                                candidate: 0,
                            };
                        }
                    },
                    ResidentMapUpdateOperation::Exact => {
                        return Err(MapUpdateSettlementFailure::InvalidInstruction);
                    }
                }
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                });
            }

            let Some(candidate_role) = self.ensure_direct_hamt_candidate_root(
                request.generation.get(),
                terms,
                lease,
                current,
                current_role,
                &receipt,
                candidate,
                base_semantic_len,
            )?
            else {
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: true,
                });
            };
            let step = self.start_or_resume_direct_hamt_semantic_pair(
                request,
                terms,
                lease,
                ResidentMapUpdateOperandLocus::Resident(key_role),
                candidate_role,
                PreparedLexicalSemanticPurpose::ExactEquality,
            )?;
            return match step {
                MapUpdateSemanticPairStep::Continue { allocation_retry } => {
                    Ok(MapUpdateSettlementAction::Service { allocation_retry })
                }
                MapUpdateSemanticPairStep::NeedResidentSemanticRoot(admission) => {
                    Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
                }
                MapUpdateSemanticPairStep::Ready(
                    PreparedMapUpdateCandidateSemanticProgress::Ready {
                        work_charged,
                        equal,
                    },
                ) => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let holder = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    if holder.stage != stage
                        || holder.direct_hamt_candidates != Some(receipt)
                        || !holder.direct_hamt_candidate_root_matches(
                            candidate,
                            holder
                                .roots
                                .len()
                                .checked_add(base_semantic_len)
                                .ok_or(MapUpdateSettlementFailure::RootInventory)?,
                        )
                    {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                    holder.candidate_semantics.clear();
                    holder.clear_point_semantic_suffix()?;
                    if equal {
                        holder.direct_hamt_candidates = None;
                        holder.stage = ResidentMapUpdateStage::PointReady {
                            selection,
                            route: if operation == ResidentMapUpdateOperation::Remove {
                                PreparedMapUpdatePointRoute::DirectHamtRemove {
                                    candidate,
                                    pair_count: receipt.pair_count(),
                                }
                            } else {
                                PreparedMapUpdatePointRoute::DirectHamtReplace {
                                    candidate,
                                    pair_count: receipt.pair_count(),
                                }
                            },
                        };
                    } else {
                        holder.stage = ResidentMapUpdateStage::PointQuery {
                            selection,
                            candidate: candidate + 1,
                            overlay_candidates: 0,
                            base_candidates,
                        };
                    }
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                MapUpdateSemanticPairStep::Ready(_) => {
                    Err(MapUpdateSettlementFailure::InvalidInstruction)
                }
            };
        }

        if let ResidentMapUpdateStage::DirectHamtLeafHash { selection } = stage {
            let (current_role, current, hash, receipt, base_semantic_len) = {
                let holder = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let current_role = holder.current_result_category_ordinal()?;
                let (_, _, hash) = holder.selected_point_roles(selection)?;
                let receipt = holder
                    .direct_hamt_candidates
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if receipt.terminal() != PreparedDirectHamtPointTerminal::Leaf
                    || receipt.candidate_count() != 1
                    || receipt.source_role() != current_role
                    || receipt.hash() != hash
                    || receipt.update_generation() != request.generation.get()
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                let current_ordinal = holder
                    .current_result_semantic_ordinal
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let base_semantic_len = current_ordinal
                    .checked_add(1)
                    .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                (
                    current_role,
                    holder.current_result_word()?,
                    hash,
                    receipt,
                    base_semantic_len,
                )
            };
            let Some(candidate_role) = self.ensure_direct_hamt_candidate_root(
                request.generation.get(),
                terms,
                lease,
                current,
                current_role,
                &receipt,
                0,
                base_semantic_len,
            )?
            else {
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: true,
                });
            };
            let progress = {
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let roots =
                    PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
                let capability = holder
                    .owner
                    .activated_module()
                    .lexical_semantic_capability();
                terms.start_or_resume_map_update_rooted_hash(
                    lease,
                    request.generation.get(),
                    candidate_role,
                    roots,
                    &mut holder.candidate_semantics,
                    &capability,
                    SEMANTIC_SLICE_WORK,
                )
            };
            let step = self.advance_direct_hamt_semantic_pair(request, progress)?;
            return match step {
                MapUpdateSemanticPairStep::Continue { allocation_retry } => {
                    Ok(MapUpdateSettlementAction::Service { allocation_retry })
                }
                MapUpdateSemanticPairStep::NeedResidentSemanticRoot(admission) => {
                    Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
                }
                MapUpdateSemanticPairStep::Ready(
                    PreparedMapUpdateCandidateSemanticProgress::ReadyHash {
                        work_charged,
                        hash: existing_hash,
                    },
                ) => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let holder = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    if holder.stage != stage
                        || holder.direct_hamt_candidates != Some(receipt)
                        || !holder.direct_hamt_candidate_root_matches(
                            0,
                            holder
                                .roots
                                .len()
                                .checked_add(base_semantic_len)
                                .ok_or(MapUpdateSettlementFailure::RootInventory)?,
                        )
                    {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                    holder.candidate_semantics.clear();
                    if existing_hash == hash {
                        holder.stage = ResidentMapUpdateStage::DirectHamtCollisionOrder {
                            selection,
                            candidate: 0,
                        };
                    } else {
                        holder.clear_point_semantic_suffix()?;
                        holder.direct_hamt_candidates = None;
                        holder.stage = ResidentMapUpdateStage::PointReady {
                            selection,
                            route: PreparedMapUpdatePointRoute::DirectHamtInsert {
                                pair_count: receipt.pair_count(),
                                route: PreparedDirectHamtInsertRoute::SplitLeaf { existing_hash },
                            },
                        };
                    }
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                MapUpdateSemanticPairStep::Ready(_) => {
                    Err(MapUpdateSettlementFailure::InvalidInstruction)
                }
            };
        }

        if let ResidentMapUpdateStage::DirectHamtCollisionOrder {
            selection,
            candidate,
        } = stage
        {
            let (current_role, current, key_role, hash, receipt, base_semantic_len) = {
                let holder = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let current_role = holder.current_result_category_ordinal()?;
                let (key_role, _, hash) = holder.selected_point_roles(selection)?;
                let receipt = holder
                    .direct_hamt_candidates
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if receipt.update_generation() != request.generation.get()
                    || receipt.source_role() != current_role
                    || receipt.hash() != hash
                    || !matches!(
                        receipt.terminal(),
                        PreparedDirectHamtPointTerminal::Leaf
                            | PreparedDirectHamtPointTerminal::Collision
                    )
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                let current_ordinal = holder
                    .current_result_semantic_ordinal
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let base_semantic_len = current_ordinal
                    .checked_add(1)
                    .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                (
                    current_role,
                    holder.current_result_word()?,
                    key_role,
                    hash,
                    receipt,
                    base_semantic_len,
                )
            };
            if candidate > receipt.candidate_count() {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            if candidate == receipt.candidate_count() {
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if holder.resident_candidate_root.is_some()
                    || holder.semantic_roots.len() != base_semantic_len
                    || !holder.candidate_semantics.is_clear()
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                let route = match receipt.terminal() {
                    PreparedDirectHamtPointTerminal::Leaf => {
                        PreparedDirectHamtInsertRoute::LeafCollision {
                            existing_hash: hash,
                            insertion: candidate,
                        }
                    }
                    PreparedDirectHamtPointTerminal::Collision => {
                        PreparedDirectHamtInsertRoute::Collision {
                            insertion: candidate,
                        }
                    }
                    PreparedDirectHamtPointTerminal::EmptySlot => {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                };
                holder.direct_hamt_candidates = None;
                holder.stage = ResidentMapUpdateStage::PointReady {
                    selection,
                    route: PreparedMapUpdatePointRoute::DirectHamtInsert {
                        pair_count: receipt.pair_count(),
                        route,
                    },
                };
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                });
            }
            let Some(candidate_role) = self.ensure_direct_hamt_candidate_root(
                request.generation.get(),
                terms,
                lease,
                current,
                current_role,
                &receipt,
                candidate,
                base_semantic_len,
            )?
            else {
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: true,
                });
            };
            let step = self.start_or_resume_direct_hamt_semantic_pair(
                request,
                terms,
                lease,
                ResidentMapUpdateOperandLocus::Resident(key_role),
                candidate_role,
                PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
            )?;
            return match step {
                MapUpdateSemanticPairStep::Continue { allocation_retry } => {
                    Ok(MapUpdateSettlementAction::Service { allocation_retry })
                }
                MapUpdateSemanticPairStep::NeedResidentSemanticRoot(admission) => {
                    Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
                }
                MapUpdateSemanticPairStep::Ready(
                    PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                        work_charged,
                        order,
                    },
                ) => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let holder = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    if holder.stage != stage
                        || holder.direct_hamt_candidates != Some(receipt)
                        || !holder.direct_hamt_candidate_root_matches(
                            candidate,
                            holder
                                .roots
                                .len()
                                .checked_add(base_semantic_len)
                                .ok_or(MapUpdateSettlementFailure::RootInventory)?,
                        )
                    {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                    holder.candidate_semantics.clear();
                    holder.clear_point_semantic_suffix()?;
                    match order {
                        core::cmp::Ordering::Less => {
                            let route = match receipt.terminal() {
                                PreparedDirectHamtPointTerminal::Leaf => {
                                    PreparedDirectHamtInsertRoute::LeafCollision {
                                        existing_hash: hash,
                                        insertion: candidate,
                                    }
                                }
                                PreparedDirectHamtPointTerminal::Collision => {
                                    PreparedDirectHamtInsertRoute::Collision {
                                        insertion: candidate,
                                    }
                                }
                                PreparedDirectHamtPointTerminal::EmptySlot => {
                                    return Err(MapUpdateSettlementFailure::StaleRequest);
                                }
                            };
                            holder.direct_hamt_candidates = None;
                            holder.stage = ResidentMapUpdateStage::PointReady {
                                selection,
                                route: PreparedMapUpdatePointRoute::DirectHamtInsert {
                                    pair_count: receipt.pair_count(),
                                    route,
                                },
                            };
                        }
                        core::cmp::Ordering::Greater => {
                            holder.stage = ResidentMapUpdateStage::DirectHamtCollisionOrder {
                                selection,
                                candidate: candidate + 1,
                            };
                        }
                        core::cmp::Ordering::Equal => {
                            return Err(MapUpdateSettlementFailure::InvalidInstruction);
                        }
                    }
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                MapUpdateSemanticPairStep::Ready(_) => {
                    Err(MapUpdateSettlementFailure::InvalidInstruction)
                }
            };
        }

        if matches!(stage, ResidentMapUpdateStage::PointReady { .. }) {
            return self.start_or_resume_hamt_map_update_point(request, terms, lease);
        }
        Err(MapUpdateSettlementFailure::StaleRequest)
    }

    fn start_or_resume_hamt_map_update_point(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let stage = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?
            .stage;
        if let ResidentMapUpdateStage::PointStart { selection } = stage {
            let (current_role, current, hash) = {
                let holder = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let current_role = holder.current_result_category_ordinal()?;
                let (_, _, hash) = holder.selected_point_roles(selection)?;
                (current_role, holder.current_result_word()?, hash)
            };
            let kind = terms
                .map_update_source_kind(lease, current)
                .map_err(map_map_update_semantic_plan_failure)?;
            if kind != PreparedMapUpdateSourceKind::Hamt {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            let receipt = terms
                .prepare_map_update_semantic_plan_receipt(
                    lease,
                    current,
                    request.generation.get(),
                    current_role,
                )
                .map_err(map_map_update_semantic_plan_failure)?;
            let report = terms
                .map_update_candidate_route_report(
                    lease,
                    &receipt,
                    current,
                    request.generation.get(),
                    current_role,
                    hash,
                )
                .map_err(map_map_update_semantic_plan_failure)?;
            report
                .total_candidates()
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if holder.stage != stage || holder.semantic_plan.is_some() {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            holder.semantic_plan = Some(receipt);
            holder.stage = ResidentMapUpdateStage::PointQuery {
                selection,
                candidate: 0,
                overlay_candidates: report.overlay_candidates(),
                base_candidates: report.base_candidates(),
            };
            return Ok(MapUpdateSettlementAction::Service {
                allocation_retry: false,
            });
        }

        if let ResidentMapUpdateStage::PointQuery {
            selection,
            candidate,
            overlay_candidates,
            base_candidates,
        } = stage
        {
            let candidate_count = overlay_candidates
                .checked_add(base_candidates)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            if candidate > candidate_count {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            if candidate == candidate_count {
                let operation = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .operation;
                if operation == ResidentMapUpdateOperation::Exact {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                holder.stage = if operation == ResidentMapUpdateOperation::Remove {
                    ResidentMapUpdateStage::PointReady {
                        selection,
                        route: PreparedMapUpdatePointRoute::RemoveMissing,
                    }
                } else {
                    ResidentMapUpdateStage::PointInsertion {
                        selection,
                        candidate: 0,
                        insertion: 0,
                        overlay_candidates,
                        selected_base_candidate: None,
                    }
                };
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                });
            }
            let progress = {
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let current_role = holder.current_result_category_ordinal()?;
                let (key_role, _, hash) = holder.selected_point_roles(selection)?;
                let incoming = holder
                    .category_word(key_role)
                    .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                let resident_candidate = holder.resident_candidate(candidate);
                let resident_candidate_role = resident_candidate.map(|(role, _)| role);
                let resident_candidate = resident_candidate.map(|(_, word)| word);
                let receipt = holder
                    .semantic_plan
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let capability = holder
                    .owner
                    .activated_module()
                    .lexical_semantic_capability();
                let resident_roots =
                    PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
                terms.start_or_resume_map_update_candidate_equality(
                    lease,
                    receipt,
                    holder.current_result_word()?,
                    request.generation.get(),
                    current_role,
                    hash,
                    candidate,
                    &mut holder.candidate_semantics,
                    resident_roots,
                    &capability,
                    PreparedLexicalSemanticOperandRef::Resident(incoming),
                    Some(key_role),
                    resident_candidate,
                    resident_candidate_role,
                    SEMANTIC_SLICE_WORK,
                )
            };
            let progress = progress.map_err(|failure| {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    failure.work_charged,
                );
                MapUpdateSettlementFailure::InvalidInstruction
            })?;
            return match progress {
                PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                    work_charged,
                    ..
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reservation = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_pair_capacity();
                    match reservation {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                    work_charged,
                    ..
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reservation = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_binding_capacity();
                    match reservation {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair {
                    ..
                } => Err(MapUpdateSettlementFailure::InvalidInstruction),
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let admission =
                        self.prepare_map_update_semantic_root_admission(request, need)?;
                    Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                    work_charged,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reservation = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_resident_identity_capacity();
                    match reservation {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                    work_charged,
                    duplicate_role,
                    canonical_role,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    self.resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::Ready {
                    work_charged,
                    equal,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let holder = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    holder.candidate_semantics.clear();
                    holder.clear_point_semantic_suffix()?;
                    if equal {
                        if candidate < overlay_candidates {
                            holder.stage = ResidentMapUpdateStage::PointReady {
                                selection,
                                route: if holder.operation == ResidentMapUpdateOperation::Remove {
                                    PreparedMapUpdatePointRoute::OverlayRemove { candidate }
                                } else {
                                    PreparedMapUpdatePointRoute::Overlay { candidate }
                                },
                            };
                        } else if holder.operation == ResidentMapUpdateOperation::Remove {
                            holder.stage = ResidentMapUpdateStage::PointReady {
                                selection,
                                route: PreparedMapUpdatePointRoute::BaseRemove {
                                    candidate: candidate - overlay_candidates,
                                },
                            };
                        } else {
                            holder.stage = ResidentMapUpdateStage::PointInsertion {
                                selection,
                                candidate: 0,
                                insertion: 0,
                                overlay_candidates,
                                selected_base_candidate: Some(candidate - overlay_candidates),
                            };
                        }
                    } else {
                        let candidate = candidate
                            .checked_add(1)
                            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
                        if candidate == candidate_count
                            && holder.operation == ResidentMapUpdateOperation::Exact
                        {
                            return Err(MapUpdateSettlementFailure::StaleRequest);
                        }
                        holder.stage = if candidate == candidate_count
                            && holder.operation == ResidentMapUpdateOperation::Remove
                        {
                            ResidentMapUpdateStage::PointReady {
                                selection,
                                route: PreparedMapUpdatePointRoute::RemoveMissing,
                            }
                        } else if candidate == candidate_count {
                            ResidentMapUpdateStage::PointInsertion {
                                selection,
                                candidate: 0,
                                insertion: 0,
                                overlay_candidates,
                                selected_base_candidate: None,
                            }
                        } else {
                            ResidentMapUpdateStage::PointQuery {
                                selection,
                                candidate,
                                overlay_candidates,
                                base_candidates,
                            }
                        };
                    }
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                    work_charged,
                } => {
                    charge_lexical_semantic_work(
                        &mut self.fcalls,
                        &mut self.virtual_reduction_adjustment,
                        work_charged,
                    );
                    let reservation = self
                        .resident_map_update
                        .as_mut()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                        .candidate_semantics
                        .try_reserve_pending_hybrid_schedule_capacity();
                    match reservation {
                        Ok(()) => Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        }),
                        Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                            Ok(MapUpdateSettlementAction::Service {
                                allocation_retry: true,
                            })
                        }
                        Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                    }
                }
                PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
                | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                    Err(MapUpdateSettlementFailure::InvalidInstruction)
                }
            };
        }

        if let ResidentMapUpdateStage::PointReady { selection, route } = stage {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let current_map_role = holder.current_result_category_ordinal()?;
            let current_ordinal = holder
                .current_result_semantic_ordinal
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if current_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
                || holder.semantic_root_admission.is_some()
                || holder.resident_candidate_root.is_some()
                || !holder.candidate_semantics.is_clear()
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            let (key_role, value_role, hash) = holder.selected_point_roles(selection)?;
            if holder.operation == ResidentMapUpdateOperation::Remove {
                if key_role != value_role
                    || !matches!(
                        route,
                        PreparedMapUpdatePointRoute::FlatRemove { .. }
                            | PreparedMapUpdatePointRoute::DirectHamtRemove { .. }
                            | PreparedMapUpdatePointRoute::OverlayRemove { .. }
                            | PreparedMapUpdatePointRoute::BaseRemove { .. }
                            | PreparedMapUpdatePointRoute::RemoveMissing
                    )
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                return Ok(MapUpdateSettlementAction::NeedPointRemove {
                    selection,
                    current_map_role,
                    key_role,
                    hash,
                    route,
                });
            }
            let promotion =
                if let PreparedMapUpdatePointRoute::FlatPromote { pair_count, .. } = route {
                    if !holder.flat_promotion_roles.is_empty() {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                    let hashes = core::mem::take(&mut holder.flat_promotion_hashes);
                    let order = core::mem::take(&mut holder.flat_promotion_order);
                    match PreparedMapUpdateFlatPromotion::new(hashes, order, pair_count) {
                        Ok(promotion) => Some(promotion),
                        Err((rejection, hashes, order)) => {
                            holder.flat_promotion_hashes = hashes;
                            holder.flat_promotion_order = order;
                            return if rejection
                                == dreamvm_term::RegionSetMapUpdatePointRejection::Allocation
                            {
                                Ok(MapUpdateSettlementAction::Service {
                                    allocation_retry: true,
                                })
                            } else {
                                Err(MapUpdateSettlementFailure::StaleRequest)
                            };
                        }
                    }
                } else {
                    if !holder.flat_promotion_hashes.is_empty()
                        || !holder.flat_promotion_roles.is_empty()
                        || !holder.flat_promotion_order.is_empty()
                    {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                    None
                };
            return Ok(MapUpdateSettlementAction::NeedPointInstall {
                selection,
                current_map_role,
                key_role,
                value_role,
                hash,
                route,
                promotion,
            });
        }

        let ResidentMapUpdateStage::PointInsertion {
            selection,
            candidate,
            insertion,
            overlay_candidates,
            selected_base_candidate,
        } = stage
        else {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        };
        if candidate > overlay_candidates || insertion != candidate {
            return Err(MapUpdateSettlementFailure::InvalidInstruction);
        }
        if candidate == overlay_candidates {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            holder.stage = ResidentMapUpdateStage::PointReady {
                selection,
                route: match selected_base_candidate {
                    Some(candidate) => PreparedMapUpdatePointRoute::Base {
                        candidate,
                        insertion,
                    },
                    None => PreparedMapUpdatePointRoute::Missing { insertion },
                },
            };
            return Ok(MapUpdateSettlementAction::Service {
                allocation_retry: false,
            });
        }
        let needs_root = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?
            .resident_candidate_root
            .is_none();
        if needs_root {
            let need = {
                let holder = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let current_role = holder.current_result_category_ordinal()?;
                let (_, _, hash) = holder.selected_point_roles(selection)?;
                let receipt = holder
                    .semantic_plan
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                terms
                    .prepare_map_update_resident_semantic_root_need(
                        lease,
                        receipt,
                        holder.current_result_word()?,
                        request.generation.get(),
                        current_role,
                        hash,
                        candidate,
                    )
                    .map_err(map_map_update_semantic_plan_failure)?
            };
            let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
            return Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission });
        }
        let progress = {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let (key_role, _, _) = holder.selected_point_roles(selection)?;
            let incoming = holder
                .category_word(key_role)
                .ok_or(MapUpdateSettlementFailure::RootInventory)?;
            let (candidate_role, candidate_root) = holder
                .resident_candidate(candidate)
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            terms.start_or_resume_map_update_semantic_pair(
                lease,
                request.generation.get(),
                &mut holder.candidate_semantics,
                roots,
                &capability,
                PreparedLexicalSemanticPurpose::TotalOrder,
                PreparedLexicalSemanticOperandRef::Resident(incoming),
                Some(key_role),
                None,
                PreparedLexicalSemanticOperandRef::Resident(candidate_root),
                Some(candidate_role),
                None,
                SEMANTIC_SLICE_WORK,
            )
        };
        let progress = progress.map_err(|failure| {
            charge_lexical_semantic_work(
                &mut self.fcalls,
                &mut self.virtual_reduction_adjustment,
                failure.work_charged,
            );
            MapUpdateSettlementFailure::InvalidInstruction
        })?;
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_pair_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_binding_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
                Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_resident_identity_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hybrid_schedule_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                self.resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                work_charged,
                order,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                holder.candidate_semantics.clear();
                holder.clear_point_semantic_suffix()?;
                holder.stage = match order {
                    core::cmp::Ordering::Less => ResidentMapUpdateStage::PointReady {
                        selection,
                        route: match selected_base_candidate {
                            Some(base) => PreparedMapUpdatePointRoute::Base {
                                candidate: base,
                                insertion,
                            },
                            None => PreparedMapUpdatePointRoute::Missing { insertion },
                        },
                    },
                    core::cmp::Ordering::Greater => ResidentMapUpdateStage::PointInsertion {
                        selection,
                        candidate: candidate
                            .checked_add(1)
                            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
                        insertion: insertion
                            .checked_add(1)
                            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
                        overlay_candidates,
                        selected_base_candidate,
                    },
                    core::cmp::Ordering::Equal => {
                        return Err(MapUpdateSettlementFailure::InvalidInstruction);
                    }
                };
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    fn start_or_resume_map_update_hash(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let (pair_position, next_position, key_locus) = {
            let holder = self
                .resident_map_update
                .as_ref()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let ResidentMapUpdateStage::Hash {
                pair_position,
                next_position,
            } = holder.stage
            else {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            };
            let pair_index = holder
                .pair_order
                .get(pair_position)
                .copied()
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let key = holder
                .pairs
                .get(pair_index)
                .map(|pair| pair.0)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            (pair_position, next_position, key)
        };
        let progress = {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            match key_locus {
                ResidentMapUpdateOperandLocus::Resident(key_role) => {
                    let resident_roots = PreparedMapUpdateResidentRootSet::new(
                        &holder.roots,
                        &holder.semantic_roots,
                    );
                    terms.start_or_resume_map_update_rooted_hash(
                        lease,
                        request.generation.get(),
                        key_role,
                        resident_roots,
                        &mut holder.candidate_semantics,
                        &capability,
                        SEMANTIC_SLICE_WORK,
                    )
                }
                ResidentMapUpdateOperandLocus::Activated(activated_ordinal) => {
                    let value = holder
                        .activated_values
                        .get(activated_ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let operand = holder
                        .owner
                        .activated_module()
                        .operand(value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    operand
                        .with_term_ref(|operand| {
                            terms.start_or_resume_map_update_activated_hash(
                                lease,
                                request.generation.get(),
                                activated_ordinal,
                                &mut holder.candidate_semantics,
                                &capability,
                                &operand,
                                SEMANTIC_SLICE_WORK,
                            )
                        })
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                }
            }
        };
        let progress = progress.map_err(|failure| {
            charge_lexical_semantic_work(
                &mut self.fcalls,
                &mut self.virtual_reduction_adjustment,
                failure.work_charged,
            );
            MapUpdateSettlementFailure::InvalidInstruction
        })?;
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hash_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_binding_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
                Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_resident_identity_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hybrid_schedule_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                self.resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyHash { work_charged, hash } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if holder.stage
                    != (ResidentMapUpdateStage::Hash {
                        pair_position,
                        next_position,
                    })
                    || holder.semantic_root_admission.is_some()
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                holder.candidate_semantics.clear();
                holder.semantic_roots.truncate(holder.semantic_root_prefix);
                holder.resident_candidate_root = None;
                holder.stage = ResidentMapUpdateStage::Query {
                    pair_position,
                    next_position,
                    hash,
                    candidate: 0,
                };
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    fn start_or_resume_map_update_initial_pair(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        left_pair: usize,
        right_pair: usize,
        purpose: PreparedLexicalSemanticPurpose,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let progress = {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let stage_matches = match (purpose, holder.stage) {
                (
                    PreparedLexicalSemanticPurpose::ExactEquality,
                    ResidentMapUpdateStage::Grouping { group_start, probe },
                ) => {
                    holder.pair_order.get(group_start).copied() == Some(left_pair)
                        && holder.pair_order.get(probe).copied() == Some(right_pair)
                }
                (
                    PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
                    ResidentMapUpdateStage::Ordering(_),
                ) => true,
                _ => false,
            };
            if !stage_matches || holder.semantic_root_admission.is_some() {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            let left_locus = holder
                .pairs
                .get(left_pair)
                .map(|pair| pair.0)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let right_locus = holder
                .pairs
                .get(right_pair)
                .map(|pair| pair.0)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            match (left_locus, right_locus) {
                (
                    ResidentMapUpdateOperandLocus::Resident(left_role),
                    ResidentMapUpdateOperandLocus::Resident(right_role),
                ) => {
                    let left = holder
                        .category_word(left_role)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let right = holder
                        .category_word(right_role)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    terms.start_or_resume_map_update_semantic_pair(
                        lease,
                        request.generation.get(),
                        &mut holder.candidate_semantics,
                        roots,
                        &capability,
                        purpose,
                        PreparedLexicalSemanticOperandRef::Resident(left),
                        Some(left_role),
                        None,
                        PreparedLexicalSemanticOperandRef::Resident(right),
                        Some(right_role),
                        None,
                        SEMANTIC_SLICE_WORK,
                    )
                }
                (
                    ResidentMapUpdateOperandLocus::Resident(left_role),
                    ResidentMapUpdateOperandLocus::Activated(right_ordinal),
                ) => {
                    let left = holder
                        .category_word(left_role)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let right_value = holder
                        .activated_values
                        .get(right_ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let right = holder
                        .owner
                        .activated_module()
                        .operand(right_value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    right
                        .with_term_ref(|right| {
                            terms.start_or_resume_map_update_semantic_pair(
                                lease,
                                request.generation.get(),
                                &mut holder.candidate_semantics,
                                roots,
                                &capability,
                                purpose,
                                PreparedLexicalSemanticOperandRef::Resident(left),
                                Some(left_role),
                                None,
                                PreparedLexicalSemanticOperandRef::Activated(&right),
                                None,
                                Some(right_ordinal),
                                SEMANTIC_SLICE_WORK,
                            )
                        })
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                }
                (
                    ResidentMapUpdateOperandLocus::Activated(left_ordinal),
                    ResidentMapUpdateOperandLocus::Resident(right_role),
                ) => {
                    let right = holder
                        .category_word(right_role)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let left_value = holder
                        .activated_values
                        .get(left_ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let left = holder
                        .owner
                        .activated_module()
                        .operand(left_value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    left.with_term_ref(|left| {
                        terms.start_or_resume_map_update_semantic_pair(
                            lease,
                            request.generation.get(),
                            &mut holder.candidate_semantics,
                            roots,
                            &capability,
                            purpose,
                            PreparedLexicalSemanticOperandRef::Activated(&left),
                            None,
                            Some(left_ordinal),
                            PreparedLexicalSemanticOperandRef::Resident(right),
                            Some(right_role),
                            None,
                            SEMANTIC_SLICE_WORK,
                        )
                    })
                    .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                }
                (
                    ResidentMapUpdateOperandLocus::Activated(left_ordinal),
                    ResidentMapUpdateOperandLocus::Activated(right_ordinal),
                ) => {
                    let left_value = holder
                        .activated_values
                        .get(left_ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let right_value = holder
                        .activated_values
                        .get(right_ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let left = holder
                        .owner
                        .activated_module()
                        .operand(left_value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    let right = holder
                        .owner
                        .activated_module()
                        .operand(right_value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    left.with_term_ref(|left| {
                        right.with_term_ref(|right| {
                            terms.start_or_resume_map_update_semantic_pair(
                                lease,
                                request.generation.get(),
                                &mut holder.candidate_semantics,
                                roots,
                                &capability,
                                purpose,
                                PreparedLexicalSemanticOperandRef::Activated(&left),
                                None,
                                Some(left_ordinal),
                                PreparedLexicalSemanticOperandRef::Activated(&right),
                                None,
                                Some(right_ordinal),
                                SEMANTIC_SLICE_WORK,
                            )
                        })
                    })
                    .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                    .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                }
            }
        };
        let progress = progress.map_err(|failure| {
            charge_lexical_semantic_work(
                &mut self.fcalls,
                &mut self.virtual_reduction_adjustment,
                failure.work_charged,
            );
            MapUpdateSettlementFailure::InvalidInstruction
        })?;
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_pair_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_binding_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
                Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_resident_identity_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hybrid_schedule_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                self.resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged,
                equal,
            } if purpose == PreparedLexicalSemanticPurpose::ExactEquality => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                holder.candidate_semantics.clear();
                holder.semantic_roots.truncate(holder.semantic_root_prefix);
                holder.resident_candidate_root = None;
                holder.advance_grouping(equal)?;
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                work_charged,
                order,
            } if purpose == PreparedLexicalSemanticPurpose::LoaderMapKeyOrder => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                holder.candidate_semantics.clear();
                holder.semantic_roots.truncate(holder.semantic_root_prefix);
                holder.resident_candidate_root = None;
                holder.advance_ordering(order != core::cmp::Ordering::Greater)?;
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    /// Resume one bounded source lookup while retaining all semantic state.
    ///
    /// The interpreter owns plan, route, candidate, binding, and reduction
    /// progress. The scheduler receives only a fused semantic-root admission
    /// when an overlay candidate must join the complete running inventory.
    #[doc(hidden)]
    pub fn start_or_resume_map_update_settlement(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let (stage, activated_source) = {
            let holder = self
                .resident_map_update
                .as_ref()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if holder.generation != request.generation
                || holder.resume_ip != request.resume_ip
                || holder.live != request.live
                || holder.y_extent != request.y_extent
                || !holder.owner.same_dispatch_owner(&request.owner)
                || self.ip != request.resume_ip
                || holder.prepared_action.is_some()
                || holder.pending_point.is_some()
                || holder.semantic_root_admission.is_some()
                || matches!(
                    holder.completion,
                    ResidentMapUpdateCompletion::InitConfigFd {
                        imported: false,
                        ..
                    }
                )
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            let activated_source = match holder.source {
                ResidentMapUpdateOperandLocus::Activated(ordinal) => Some(ordinal),
                ResidentMapUpdateOperandLocus::Resident(_) => None,
            };
            (holder.stage, activated_source)
        };
        match stage {
            ResidentMapUpdateStage::Ordering(_) => {
                let action = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .ordering_action()?;
                return match action {
                    ResidentMapUpdateOrderingAction::Ready => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        })
                    }
                    ResidentMapUpdateOrderingAction::Copy { from_left } => {
                        let holder = self
                            .resident_map_update
                            .as_mut()
                            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                        if !holder.candidate_semantics.is_clear()
                            || holder.semantic_roots.len() != holder.semantic_root_prefix
                            || holder.resident_candidate_root.is_some()
                        {
                            return Err(MapUpdateSettlementFailure::StaleRequest);
                        }
                        holder.advance_ordering(from_left)?;
                        charge_lexical_semantic_work(
                            &mut self.fcalls,
                            &mut self.virtual_reduction_adjustment,
                            1,
                        );
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: false,
                        })
                    }
                    ResidentMapUpdateOrderingAction::Compare { left, right } => self
                        .start_or_resume_map_update_initial_pair(
                            request,
                            terms,
                            lease,
                            left,
                            right,
                            PreparedLexicalSemanticPurpose::LoaderMapKeyOrder,
                        ),
                };
            }
            ResidentMapUpdateStage::Grouping { group_start, probe } => {
                let (left, right) = {
                    let holder = self
                        .resident_map_update
                        .as_ref()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    (
                        holder
                            .pair_order
                            .get(group_start)
                            .copied()
                            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
                        holder
                            .pair_order
                            .get(probe)
                            .copied()
                            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
                    )
                };
                return self.start_or_resume_map_update_initial_pair(
                    request,
                    terms,
                    lease,
                    left,
                    right,
                    PreparedLexicalSemanticPurpose::ExactEquality,
                );
            }
            ResidentMapUpdateStage::ClassifySource => {
                let source_kind = if let Some(ordinal) = activated_source {
                    let holder = self
                        .resident_map_update
                        .as_ref()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    let value = holder
                        .activated_values
                        .get(ordinal)
                        .copied()
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let operand = holder
                        .owner
                        .activated_module()
                        .operand(&value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    let class = operand
                        .with_term_ref(|source| source.class())
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    matches!(class, LexicalTermClass::Map { .. }).then_some(None)
                } else {
                    let holder = self
                        .resident_map_update
                        .as_ref()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    let ResidentMapUpdateOperandLocus::Resident(source_role) = holder.source else {
                        return Err(MapUpdateSettlementFailure::InvalidInstruction);
                    };
                    let source = holder
                        .roots
                        .get(source_role)
                        .copied()
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let kind = terms
                        .map_update_source_kind(lease, source)
                        .map_err(map_map_update_semantic_plan_failure)?;
                    (kind != PreparedMapUpdateSourceKind::NonMap).then_some(Some(kind))
                };
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let Some(source_kind) = source_kind else {
                    holder.enter_failure(ResidentMapUpdateExceptionKind::BadMap)?;
                    return Ok(MapUpdateSettlementAction::BadMap);
                };
                if let Some(kind) = source_kind
                    && holder.source_kind.replace(kind).is_some()
                {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                }
                holder.begin_key_processing()?;
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                });
            }
            ResidentMapUpdateStage::Selected { .. } => {
                return self.advance_selected_map_update_group();
            }
            ResidentMapUpdateStage::Hash { .. } => {
                return self.start_or_resume_map_update_hash(request, terms, lease);
            }
            ResidentMapUpdateStage::Validated => {
                let unresolved_activated = {
                    let holder = self
                        .resident_map_update
                        .as_ref()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    holder.next_unresolved_effective_activated_ordinal()?
                };
                if let Some(activated_ordinal) = unresolved_activated {
                    let value = self
                        .resident_map_update
                        .as_ref()
                        .and_then(|holder| holder.activated_values.get(activated_ordinal))
                        .copied()
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let coordinate = [ResidentActivatedOperandCoordinate::Literal {
                        owner: ResidentActivatedOperandOwner::Execution,
                        value,
                    }];
                    let literals = {
                        let holder = self
                            .resident_map_update
                            .as_ref()
                            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                        match prepare_resident_module_literal_batch(
                            &holder.owner,
                            None,
                            coordinate.iter().copied(),
                            lease,
                        ) {
                            Ok(literals) => literals,
                            Err(ModuleLiteralValueBatchPreparationRejection::Storage) => {
                                return Ok(MapUpdateSettlementAction::Service {
                                    allocation_retry: true,
                                });
                            }
                            Err(
                                ModuleLiteralValueBatchPreparationRejection::Empty
                                | ModuleLiteralValueBatchPreparationRejection::SourceVmMismatch
                                | ModuleLiteralValueBatchPreparationRejection::InvalidRole
                                | ModuleLiteralValueBatchPreparationRejection::InvalidLineage,
                            ) => {
                                return Err(MapUpdateSettlementFailure::InvalidInstruction);
                            }
                        }
                    };
                    let admission = self.prepare_map_update_activated_operand_admission(
                        request,
                        activated_ordinal,
                    )?;
                    return Ok(MapUpdateSettlementAction::NeedActivatedOperand {
                        admission,
                        literals,
                    });
                }
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                if !holder.result_initialized {
                    if holder.current_result_semantic_ordinal.is_some()
                        || holder.result != self.nil_word
                        || holder.semantic_roots.len() != holder.semantic_root_prefix
                    {
                        return Err(MapUpdateSettlementFailure::StaleRequest);
                    }
                    let source_role = holder
                        .resolved_source_role
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    let source = if source_role < holder.roots.len() {
                        holder.roots.get(source_role).copied()
                    } else {
                        holder
                            .semantic_roots
                            .get(source_role - holder.roots.len())
                            .copied()
                    }
                    .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    if holder.semantic_roots.len() == holder.semantic_roots.capacity()
                        && holder.semantic_roots.try_reserve(1).is_err()
                    {
                        return Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        });
                    }
                    let ordinal = holder.semantic_roots.len();
                    holder.semantic_roots.push(source);
                    holder.current_result_semantic_ordinal = Some(ordinal);
                    holder.result_initialized = true;
                }
                holder.semantic_plan = None;
                holder.direct_hamt_candidates = None;
                holder.stage = ResidentMapUpdateStage::PointStart { selection: 0 };
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                });
            }
            ResidentMapUpdateStage::PointStart { .. } => {
                let (current, kind) = {
                    let holder = self
                        .resident_map_update
                        .as_ref()
                        .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                    let current = holder.current_result_word()?;
                    let kind = terms
                        .map_update_source_kind(lease, current)
                        .map_err(map_map_update_semantic_plan_failure)?;
                    (current, kind)
                };
                return match kind {
                    PreparedMapUpdateSourceKind::Flat => {
                        self.start_or_resume_flat_map_update_point(request, terms, current, lease)
                    }
                    PreparedMapUpdateSourceKind::Hamt => {
                        self.start_or_resume_hamt_map_update_point(request, terms, lease)
                    }
                    PreparedMapUpdateSourceKind::DirectHamt => {
                        self.start_or_resume_direct_hamt_map_update_point(request, terms, lease)
                    }
                    PreparedMapUpdateSourceKind::NonMap => {
                        Err(MapUpdateSettlementFailure::InvalidInstruction)
                    }
                };
            }
            ResidentMapUpdateStage::PointFlatQuery { .. }
            | ResidentMapUpdateStage::PointFlatInsertion { .. }
            | ResidentMapUpdateStage::PointFlatPromotionHash { .. }
            | ResidentMapUpdateStage::PointFlatPromotionOrder { .. } => {
                let current = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .current_result_word()?;
                return self.start_or_resume_flat_map_update_point(request, terms, current, lease);
            }
            ResidentMapUpdateStage::PointQuery { .. } => {
                let direct = self
                    .resident_map_update
                    .as_ref()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .direct_hamt_candidates
                    .is_some();
                return if direct {
                    self.start_or_resume_direct_hamt_map_update_point(request, terms, lease)
                } else {
                    self.start_or_resume_hamt_map_update_point(request, terms, lease)
                };
            }
            ResidentMapUpdateStage::PointInsertion { .. }
            | ResidentMapUpdateStage::PointReady { .. } => {
                return self.start_or_resume_hamt_map_update_point(request, terms, lease);
            }
            ResidentMapUpdateStage::DirectHamtLeafHash { .. }
            | ResidentMapUpdateStage::DirectHamtCollisionOrder { .. } => {
                return self.start_or_resume_direct_hamt_map_update_point(request, terms, lease);
            }
            ResidentMapUpdateStage::PointsComplete => {
                return Ok(
                    if matches!(
                        self.resident_map_update
                            .as_ref()
                            .map(|holder| holder.completion),
                        Some(ResidentMapUpdateCompletion::Take { wrapped: false, .. })
                    ) {
                        MapUpdateSettlementAction::TakeWrap
                    } else {
                        MapUpdateSettlementAction::QueryReady
                    },
                );
            }
            ResidentMapUpdateStage::BadKey { .. } => {
                return Ok(MapUpdateSettlementAction::BadKey);
            }
            ResidentMapUpdateStage::BadMap => {
                return Ok(MapUpdateSettlementAction::BadMap);
            }
            ResidentMapUpdateStage::Query { .. } => {}
        }
        if let Some(ordinal) = activated_source {
            return self.start_or_resume_activated_map_update_query(request, terms, ordinal, lease);
        }

        let (source_role, source, retained_source_kind) = {
            let holder = self
                .resident_map_update
                .as_ref()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if holder.generation != request.generation
                || holder.resume_ip != request.resume_ip
                || holder.live != request.live
                || holder.y_extent != request.y_extent
                || !holder.owner.same_dispatch_owner(&request.owner)
                || self.ip != request.resume_ip
                || holder.semantic_root_admission.is_some()
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            let ResidentMapUpdateOperandLocus::Resident(source_role) = holder.source else {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            };
            let source = if source_role < holder.roots.len() {
                holder.roots.get(source_role).copied()
            } else {
                holder
                    .semantic_roots
                    .get(source_role - holder.roots.len())
                    .copied()
            }
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
            (source_role, source, holder.source_kind)
        };
        let source_kind = retained_source_kind.ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if source_kind == PreparedMapUpdateSourceKind::Flat {
            return self.start_or_resume_flat_map_update_query(
                request,
                terms,
                source_role,
                source,
                lease,
            );
        }
        if source_kind == PreparedMapUpdateSourceKind::DirectHamt {
            return self.start_or_resume_direct_hamt_map_update_query(
                request,
                terms,
                source_role,
                source,
                lease,
            );
        }
        if self
            .resident_map_update
            .as_ref()
            .is_some_and(|holder| holder.semantic_plan.is_none())
        {
            let receipt = terms
                .prepare_map_update_semantic_plan_receipt(
                    lease,
                    source,
                    request.generation.get(),
                    source_role,
                )
                .map_err(map_map_update_semantic_plan_failure)?;
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if holder.semantic_plan.is_some() || holder.semantic_root_admission.is_some() {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            holder.semantic_plan = Some(receipt);
        }

        let candidate_count = {
            let holder = self
                .resident_map_update
                .as_ref()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let ResidentMapUpdateStage::Query {
                pair_position,
                next_position,
                hash,
                candidate,
            } = holder.stage
            else {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            };
            let receipt = holder
                .semantic_plan
                .as_ref()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let candidate_count = terms
                .map_update_candidate_count(
                    lease,
                    receipt,
                    source,
                    request.generation.get(),
                    source_role,
                    hash,
                )
                .map_err(map_map_update_semantic_plan_failure)?;
            if candidate > candidate_count {
                return Err(MapUpdateSettlementFailure::InvalidInstruction);
            }
            if candidate == candidate_count {
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                holder.stage = ResidentMapUpdateStage::Selected {
                    pair_position,
                    next_position,
                    hash,
                    candidate: None,
                };
                return Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                });
            }
            candidate_count
        };

        let progress = {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let ResidentMapUpdateStage::Query {
                pair_position,
                next_position: _,
                hash,
                candidate,
            } = holder.stage
            else {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            };
            let pair_index = holder
                .pair_order
                .get(pair_position)
                .copied()
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let key_locus = holder
                .pairs
                .get(pair_index)
                .map(|pair| pair.0)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let resident_candidate = holder.resident_candidate(candidate);
            let resident_candidate_role = resident_candidate.map(|(role, _)| role);
            let resident_candidate = resident_candidate.map(|(_, word)| word);
            let receipt = holder
                .semantic_plan
                .as_ref()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            let resident_roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            match key_locus {
                ResidentMapUpdateOperandLocus::Resident(ordinal) => {
                    let incoming = holder
                        .roots
                        .get(ordinal)
                        .copied()
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    terms.start_or_resume_map_update_candidate_equality(
                        lease,
                        receipt,
                        source,
                        request.generation.get(),
                        source_role,
                        hash,
                        candidate,
                        &mut holder.candidate_semantics,
                        resident_roots,
                        &capability,
                        PreparedLexicalSemanticOperandRef::Resident(incoming),
                        Some(ordinal),
                        resident_candidate,
                        resident_candidate_role,
                        SEMANTIC_SLICE_WORK,
                    )
                }
                ResidentMapUpdateOperandLocus::Activated(ordinal) => {
                    let value = holder
                        .activated_values
                        .get(ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let operand = holder
                        .owner
                        .activated_module()
                        .operand(value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    operand
                        .with_term_ref(|incoming| {
                            terms.start_or_resume_map_update_candidate_equality(
                                lease,
                                receipt,
                                source,
                                request.generation.get(),
                                source_role,
                                hash,
                                candidate,
                                &mut holder.candidate_semantics,
                                resident_roots,
                                &capability,
                                PreparedLexicalSemanticOperandRef::Activated(&incoming),
                                None,
                                resident_candidate,
                                resident_candidate_role,
                                SEMANTIC_SLICE_WORK,
                            )
                        })
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                }
            }
        };
        let progress = progress.map_err(|failure| {
            charge_lexical_semantic_work(
                &mut self.fcalls,
                &mut self.virtual_reduction_adjustment,
                failure.work_charged,
            );
            MapUpdateSettlementFailure::InvalidInstruction
        })?;
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_pair_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                family: _,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_binding_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
                Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_resident_identity_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                self.resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::Ready {
                work_charged,
                equal,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let ResidentMapUpdateStage::Query {
                    pair_position,
                    next_position,
                    hash,
                    candidate,
                } = holder.stage
                else {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                };
                if equal {
                    holder.candidate_semantics.clear();
                    holder.semantic_roots.truncate(holder.semantic_root_prefix);
                    holder.resident_candidate_root = None;
                    holder.stage = ResidentMapUpdateStage::Selected {
                        pair_position,
                        next_position,
                        hash,
                        candidate: Some(candidate),
                    };
                    return Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    });
                }
                holder.candidate_semantics.clear();
                holder.semantic_roots.truncate(holder.semantic_root_prefix);
                holder.resident_candidate_root = None;
                holder.stage = ResidentMapUpdateStage::Query {
                    pair_position,
                    next_position,
                    hash,
                    candidate: candidate
                        .checked_add(1)
                        .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?,
                };
                if candidate.checked_add(1) == Some(candidate_count) {
                    holder.stage = ResidentMapUpdateStage::Selected {
                        pair_position,
                        next_position,
                        hash,
                        candidate: None,
                    };
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                } else {
                    Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    })
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hybrid_schedule_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    fn start_or_resume_flat_map_update_query(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        source_role: usize,
        source: ExecutionWord,
        lease: &SchedulerTermLease,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;
        let progress = {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let ResidentMapUpdateStage::Query {
                pair_position,
                next_position: _,
                hash: _,
                candidate: 0,
            } = holder.stage
            else {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            };
            let pair_index = holder
                .pair_order
                .get(pair_position)
                .copied()
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let key_locus = holder
                .pairs
                .get(pair_index)
                .map(|pair| pair.0)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            let resident_roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            match key_locus {
                ResidentMapUpdateOperandLocus::Resident(ordinal) => {
                    let incoming = holder
                        .category_word(ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    terms.start_or_resume_map_update_semantic_pair(
                        lease,
                        request.generation.get(),
                        &mut holder.candidate_semantics,
                        resident_roots,
                        &capability,
                        PreparedLexicalSemanticPurpose::MapMembership,
                        PreparedLexicalSemanticOperandRef::Resident(source),
                        Some(source_role),
                        None,
                        PreparedLexicalSemanticOperandRef::Resident(incoming),
                        Some(ordinal),
                        None,
                        SEMANTIC_SLICE_WORK,
                    )
                }
                ResidentMapUpdateOperandLocus::Activated(ordinal) => {
                    let value = holder
                        .activated_values
                        .get(ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let operand = holder
                        .owner
                        .activated_module()
                        .operand(value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    operand
                        .with_term_ref(|incoming| {
                            terms.start_or_resume_map_update_semantic_pair(
                                lease,
                                request.generation.get(),
                                &mut holder.candidate_semantics,
                                resident_roots,
                                &capability,
                                PreparedLexicalSemanticPurpose::MapMembership,
                                PreparedLexicalSemanticOperandRef::Resident(source),
                                Some(source_role),
                                None,
                                PreparedLexicalSemanticOperandRef::Activated(&incoming),
                                None,
                                Some(ordinal),
                                SEMANTIC_SLICE_WORK,
                            )
                        })
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                }
            }
        };
        let progress = progress.map_err(|failure| {
            charge_lexical_semantic_work(
                &mut self.fcalls,
                &mut self.virtual_reduction_adjustment,
                failure.work_charged,
            );
            MapUpdateSettlementFailure::InvalidInstruction
        })?;
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_pair_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_binding_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
                Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reservation = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_resident_identity_capacity();
                match reservation {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                self.resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                work_charged,
                selected,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let ResidentMapUpdateStage::Query {
                    pair_position,
                    next_position,
                    hash,
                    candidate: 0,
                } = holder.stage
                else {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                };
                holder.candidate_semantics.clear();
                holder.semantic_roots.truncate(holder.semantic_root_prefix);
                holder.resident_candidate_root = None;
                holder.stage = ResidentMapUpdateStage::Selected {
                    pair_position,
                    next_position,
                    hash,
                    candidate: selected,
                };
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hybrid_schedule_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    fn start_or_resume_activated_map_update_query(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        source_ordinal: usize,
        lease: &SchedulerTermLease,
    ) -> Result<MapUpdateSettlementAction, MapUpdateSettlementFailure> {
        const SEMANTIC_SLICE_WORK: usize = 64;

        let progress = {
            let holder = self
                .resident_map_update
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let ResidentMapUpdateStage::Query {
                pair_position,
                next_position: _,
                hash: _,
                candidate: 0,
            } = holder.stage
            else {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            };
            let pair_index = holder
                .pair_order
                .get(pair_position)
                .copied()
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let key_locus = holder
                .pairs
                .get(pair_index)
                .map(|pair| pair.0)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let source_value = holder
                .activated_values
                .get(source_ordinal)
                .ok_or(MapUpdateSettlementFailure::RootInventory)?;
            let source_operand = holder
                .owner
                .activated_module()
                .operand(source_value)
                .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
            let capability = holder
                .owner
                .activated_module()
                .lexical_semantic_capability();
            let resident_roots =
                PreparedMapUpdateResidentRootSet::new(&holder.roots, &holder.semantic_roots);
            match key_locus {
                ResidentMapUpdateOperandLocus::Resident(ordinal) => {
                    let incoming = holder
                        .category_word(ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    source_operand
                        .with_term_ref(|source| {
                            terms.start_or_resume_map_update_semantic_pair(
                                lease,
                                request.generation.get(),
                                &mut holder.candidate_semantics,
                                resident_roots,
                                &capability,
                                PreparedLexicalSemanticPurpose::MapMembership,
                                PreparedLexicalSemanticOperandRef::Activated(&source),
                                None,
                                Some(source_ordinal),
                                PreparedLexicalSemanticOperandRef::Resident(incoming),
                                Some(ordinal),
                                None,
                                SEMANTIC_SLICE_WORK,
                            )
                        })
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                }
                ResidentMapUpdateOperandLocus::Activated(ordinal) => {
                    let incoming_value = holder
                        .activated_values
                        .get(ordinal)
                        .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                    let incoming_operand = holder
                        .owner
                        .activated_module()
                        .operand(incoming_value)
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?;
                    source_operand
                        .with_term_ref(|source| {
                            incoming_operand.with_term_ref(|incoming| {
                                terms.start_or_resume_map_update_semantic_pair(
                                    lease,
                                    request.generation.get(),
                                    &mut holder.candidate_semantics,
                                    resident_roots,
                                    &capability,
                                    PreparedLexicalSemanticPurpose::MapMembership,
                                    PreparedLexicalSemanticOperandRef::Activated(&source),
                                    None,
                                    Some(source_ordinal),
                                    PreparedLexicalSemanticOperandRef::Activated(&incoming),
                                    None,
                                    Some(ordinal),
                                    SEMANTIC_SLICE_WORK,
                                )
                            })
                        })
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                        .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?
                }
            }
        };
        let progress = progress.map_err(|failure| {
            charge_lexical_semantic_work(
                &mut self.fcalls,
                &mut self.virtual_reduction_adjustment,
                failure.work_charged,
            );
            MapUpdateSettlementFailure::InvalidInstruction
        })?;
        match progress {
            PreparedMapUpdateCandidateSemanticProgress::Pending { work_charged } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedPairCapacity {
                work_charged, ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_pair_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedBindingCapacity {
                work_charged,
                ..
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_binding_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRootPair { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let admission = self.prepare_map_update_semantic_root_admission(request, need)?;
                Ok(MapUpdateSettlementAction::NeedResidentSemanticRoot { admission })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_resident_identity_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHybridScheduleCapacity {
                work_charged,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let reserved = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .candidate_semantics
                    .try_reserve_pending_hybrid_schedule_capacity();
                match reserved {
                    Ok(()) => Ok(MapUpdateSettlementAction::Service {
                        allocation_retry: false,
                    }),
                    Err(PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Ok(MapUpdateSettlementAction::Service {
                            allocation_retry: true,
                        })
                    }
                    Err(rejection) => Err(map_map_update_semantic_plan_failure(rejection)),
                }
            }
            PreparedMapUpdateCandidateSemanticProgress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                self.resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?
                    .retire_duplicate_resident_root(duplicate_role, canonical_role)?;
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::ReadyMembership {
                work_charged,
                selected,
            } => {
                charge_lexical_semantic_work(
                    &mut self.fcalls,
                    &mut self.virtual_reduction_adjustment,
                    work_charged,
                );
                let holder = self
                    .resident_map_update
                    .as_mut()
                    .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
                let ResidentMapUpdateStage::Query {
                    pair_position,
                    next_position,
                    hash,
                    candidate: 0,
                } = holder.stage
                else {
                    return Err(MapUpdateSettlementFailure::StaleRequest);
                };
                holder.candidate_semantics.clear();
                holder.semantic_roots.truncate(holder.semantic_root_prefix);
                holder.resident_candidate_root = None;
                holder.stage = ResidentMapUpdateStage::Selected {
                    pair_position,
                    next_position,
                    hash,
                    candidate: selected,
                };
                Ok(MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                })
            }
            PreparedMapUpdateCandidateSemanticProgress::NeedHashCapacity { .. }
            | PreparedMapUpdateCandidateSemanticProgress::Ready { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyHash { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyRoutedMembership { .. }
            | PreparedMapUpdateCandidateSemanticProgress::ReadyOrder { .. } => {
                Err(MapUpdateSettlementFailure::InvalidInstruction)
            }
        }
    }

    /// Retire one exact unfulfilled tail placeholder without changing dst.
    #[doc(hidden)]
    pub fn cancel_map_update_semantic_root_admission(
        &mut self,
        admission: MapUpdateSemanticRootAdmission,
    ) -> Result<(), MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let stage_allows_need = matches!(
            holder.stage,
            ResidentMapUpdateStage::Hash { .. }
                | ResidentMapUpdateStage::Ordering(_)
                | ResidentMapUpdateStage::Grouping { .. }
                | ResidentMapUpdateStage::Query { .. }
                | ResidentMapUpdateStage::PointQuery { .. }
                | ResidentMapUpdateStage::PointInsertion { .. }
                | ResidentMapUpdateStage::PointFlatQuery { .. }
                | ResidentMapUpdateStage::PointFlatInsertion { .. }
                | ResidentMapUpdateStage::PointFlatPromotionHash { .. }
                | ResidentMapUpdateStage::PointFlatPromotionOrder { .. }
                | ResidentMapUpdateStage::DirectHamtLeafHash { .. }
                | ResidentMapUpdateStage::DirectHamtCollisionOrder { .. }
        );
        if holder.generation != admission.generation
            || holder.resume_ip != admission.resume_ip
            || self.ip != admission.resume_ip
            || admission.semantic_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
            || holder.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.source_role != admission.source_category_ordinal
            || admission.fulfillment != MapUpdateSemanticRootFulfillmentState::Pending
            || holder.roots.len().checked_add(admission.semantic_ordinal)
                != Some(admission.target_category_ordinal)
            || !admission.appended_placeholder
            || !stage_allows_need
            || !holder
                .candidate_semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        holder.semantic_roots.pop();
        holder.semantic_root_admission = None;
        Ok(())
    }

    /// Settle an exact failed map update without replaying its opcode work.
    ///
    /// Guard-form instructions restore the original destination, jump to the
    /// pre-resolved label, and retire the holder allocation-free. Body-form
    /// instructions keep the holder and its offender inventoried until the
    /// resident exception transaction either commits or explicitly retries.
    #[doc(hidden)]
    pub fn settle_map_update_failure(
        &mut self,
        request: &MapUpdateSettlementRequest,
    ) -> Result<MapUpdateFailureSettlement, MapUpdateSettlementFailure> {
        let (generation, failure, offender, owner, fail, fail_ip, destination, restored) = {
            let holder = self
                .resident_map_update
                .as_ref()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let failure = match holder.stage {
                ResidentMapUpdateStage::BadKey { pair_position } => {
                    ResidentMapUpdateExceptionKind::BadKey { pair_position }
                }
                ResidentMapUpdateStage::BadMap => ResidentMapUpdateExceptionKind::BadMap,
                _ => return Err(MapUpdateSettlementFailure::StaleRequest),
            };
            if holder.generation != request.generation
                || holder.resume_ip != request.resume_ip
                || holder.live != request.live
                || holder.y_extent != request.y_extent
                || !holder.owner.same_dispatch_owner(&request.owner)
                || self.ip != request.resume_ip
                || !holder.failure_is_clean()
                || !self.prepared_operand_destination_matches(holder.destination, holder.dst)
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            let offender = holder.failure_locus(failure)?;
            let restored = holder
                .roots
                .get(holder.destination_root_ordinal)
                .copied()
                .ok_or(MapUpdateSettlementFailure::RootInventory)?;
            let current = self
                .resident_process_word(holder.destination)
                .map_err(|_| MapUpdateSettlementFailure::RootInventory)?;
            if current != restored {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            (
                holder.generation,
                failure,
                offender,
                holder.owner.shared_dispatch_borrow(),
                holder.fail,
                holder.fail_ip,
                holder.dst,
                restored,
            )
        };

        if let Some(fail_ip) = fail_ip {
            if fail == Label::NO_FAIL {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            *self.prepared_operand_destination_slot(destination) = restored;
            self.ip = fail_ip;
            self.resident_map_update = None;
            return Ok(MapUpdateFailureSettlement::Branched);
        }
        if fail != Label::NO_FAIL {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }

        let roots = match offender {
            ResidentMapUpdateOperandLocus::Resident(root_ordinal) => {
                ResidentExceptionRootSelection::map_update_root(generation, failure, root_ordinal)
            }
            ResidentMapUpdateOperandLocus::Activated(activated_ordinal) => {
                let value = self
                    .resident_map_update
                    .as_ref()
                    .and_then(|holder| holder.activated_values.get(activated_ordinal))
                    .copied()
                    .ok_or(MapUpdateSettlementFailure::RootInventory)?;
                ResidentExceptionRootSelection::map_update_activated(
                    generation, failure, owner, value,
                )
            }
        };
        let tag = match failure {
            ResidentMapUpdateExceptionKind::BadKey { .. } => "badkey",
            ResidentMapUpdateExceptionKind::BadMap => "badmap",
        };
        let metadata = match failure {
            ResidentMapUpdateExceptionKind::BadKey { .. } => {
                ResidentExceptionInstallMetadata::map_badkey()
            }
            ResidentMapUpdateExceptionKind::BadMap => {
                ResidentExceptionInstallMetadata::map_badmap()
            }
        };
        let plan = match PreparedTermBuildPlan::build(1, move |builder, roots| {
            let offender = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let tag = builder.atom(Atom::known(tag))?;
            let reason = builder.tuple(&[tag, offender])?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        }) {
            Ok(plan) => plan,
            Err(RegionSetTermBuildRejection::Allocation) => {
                return Ok(MapUpdateFailureSettlement::RetryAllocation);
            }
            Err(_) => return Err(MapUpdateSettlementFailure::InvalidInstruction),
        };
        let requested = self
            .request_resident_exception_materialization(roots, plan, metadata)
            .map_err(|failure| match failure {
                ResidentExceptionMaterializationFailure::StaleRequest => {
                    MapUpdateSettlementFailure::StaleRequest
                }
                ResidentExceptionMaterializationFailure::GenerationExhausted
                | ResidentExceptionMaterializationFailure::BuildPlan
                | ResidentExceptionMaterializationFailure::RootInventory
                | ResidentExceptionMaterializationFailure::HeapInstall
                | ResidentExceptionMaterializationFailure::RoleProjection => {
                    MapUpdateSettlementFailure::InvalidInstruction
                }
            })?;
        let InterpError::ResidentExceptionMaterializationRequested { request } = requested else {
            return Err(MapUpdateSettlementFailure::InvalidInstruction);
        };
        Ok(MapUpdateFailureSettlement::Exception(request))
    }

    /// Retire one exact unpublished map update without changing its dst.
    #[doc(hidden)]
    pub fn abort_map_update_settlement(
        &mut self,
        request: MapUpdateSettlementRequest,
    ) -> Result<(), MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let destination = holder.dst;
        let restored = holder
            .roots
            .get(holder.destination_root_ordinal)
            .copied()
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        *self.prepared_operand_destination_slot(destination) = restored;
        self.resident_map_update = None;
        Ok(())
    }

    /// Retire map-local lexical work that failed before a settlement request.
    #[doc(hidden)]
    pub fn abort_active_map_update_semantic_failure(
        &mut self,
    ) -> Result<bool, MapUpdateSettlementFailure> {
        let Some(holder) = self.resident_map_update.as_ref() else {
            return Ok(false);
        };
        if holder.resume_ip != self.ip
            || !matches!(
                holder.stage,
                ResidentMapUpdateStage::Ordering(_) | ResidentMapUpdateStage::Grouping { .. }
            )
            || !self.prepared_operand_destination_matches(holder.destination, holder.dst)
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let destination = holder.dst;
        let restored = holder
            .roots
            .get(holder.destination_root_ordinal)
            .copied()
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        *self.prepared_operand_destination_slot(destination) = restored;
        self.resident_map_update = None;
        Ok(true)
    }

    /// Publish one fully installed map-update result and retire its holder.
    ///
    /// Every fallible validation precedes the destination write. The result
    /// remains a separately inventoried holder root until that point, so the
    /// final publication requires neither allocation nor another heap read.
    /// A configuration-cache completion retains this result for bounded detach
    /// and version-checked cache publication instead of advancing the opcode.
    #[doc(hidden)]
    pub fn finish_map_update_settlement(
        &mut self,
        request: &MapUpdateSettlementRequest,
    ) -> Result<(), MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || self
                .gates
                .paid_call_source()
                .as_ref()
                .is_some_and(|source| {
                    source.ip != request.resume_ip || !Arc::ptr_eq(&source.owner, &request.owner.0)
                })
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || holder.stage != ResidentMapUpdateStage::PointsComplete
            || !holder.result_initialized
            || holder.result == self.nil_word
            || holder.current_result_semantic_ordinal.is_some()
            || holder.semantic_roots.len() != holder.semantic_root_prefix
            || holder.semantic_root_admission.is_some()
            || holder.resident_candidate_root.is_some()
            || holder.semantic_plan.is_some()
            || holder.direct_hamt_candidates.is_some()
            || !holder.candidate_semantics.is_clear()
            || !holder.flat_promotion_hashes.is_empty()
            || !holder.flat_promotion_roles.is_empty()
            || !holder.flat_promotion_order.is_empty()
            || !self.prepared_operand_destination_matches(holder.destination, holder.dst)
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        if matches!(
            holder.completion,
            ResidentMapUpdateCompletion::Take { wrapped: false, .. }
        ) {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let restored = holder
            .roots
            .get(holder.destination_root_ordinal)
            .copied()
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        let current = self
            .resident_process_word(holder.destination)
            .map_err(|_| MapUpdateSettlementFailure::RootInventory)?;
        if current != restored {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let destination = holder.dst;
        let result = holder.result;
        let next_ip = holder.next_ip;
        let bif_tail = holder.bif_tail;
        if bif_tail && (self.direct_tail_return_pending || self.direct_tail_return_after_yielding) {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        if let ResidentMapUpdateCompletion::InitConfigFd {
            generation,
            imported,
        } = holder.completion
        {
            let stateless = self
                .gates
                .resident_stateless_bif_mut()
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            let stateless = &mut **stateless;
            let call = stateless
                .config_fd
                .as_mut()
                .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
            if !imported
                || generation != stateless.generation
                || !call.set
                || stateless.terminal.is_some()
            {
                return Err(MapUpdateSettlementFailure::StaleRequest);
            }
            call.map_ready = true;
            return Ok(());
        }
        *self.prepared_operand_destination_slot(destination) = result;
        self.ip = next_ip;
        // The original call is complete even when settlement bypasses the
        // dispatcher's canonical-state bridge. Retry paths retain its debit.
        self.gates.clear_paid_call_source();
        self.resident_map_update = None;
        // The next interpreter entry consumes the ordinary tail-return path.
        // Arm it only after publication, never while a point retry is pending.
        if bif_tail {
            self.direct_tail_return_pending = true;
        }
        Ok(())
    }

    /// Consume the action already produced under the original dispatcher loan.
    ///
    /// # Errors
    /// Rejects a request that no longer names the original map holder.
    #[doc(hidden)]
    pub fn take_prepared_map_update_action(
        &mut self,
        request: &MapUpdateSettlementRequest,
    ) -> Result<
        Option<Result<MapUpdateSettlementProgress, MapUpdateSettlementFailure>>,
        MapUpdateSettlementFailure,
    > {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        Ok(holder.prepared_action.take())
    }

    /// Advance the original semantic driver to its next action or stop.
    ///
    /// This is the same bounded drive for lexical fitting work and stopped
    /// settlement. Each primitive charges its own work exactly once. Already
    /// produced progress is consumed without another primitive or debit.
    ///
    /// # Errors
    /// Returns the original driver's allocation or qualification refusal.
    #[doc(hidden)]
    pub fn drive_map_update_settlement(
        &mut self,
        request: &MapUpdateSettlementRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<MapUpdateSettlementProgress, MapUpdateSettlementFailure> {
        if let Some(progress) = self.take_prepared_map_update_action(request)? {
            return progress;
        }
        for _ in 0..128 {
            let action = self.start_or_resume_map_update_settlement(request, terms, lease)?;
            match action {
                MapUpdateSettlementAction::Service {
                    allocation_retry: false,
                } if self.fcalls > 0 => {}
                action => return Ok(MapUpdateSettlementProgress::Action(action)),
            }
        }
        Ok(MapUpdateSettlementProgress::BoundReached)
    }

    /// Take the original unpublished point before its canonical install attempt.
    ///
    /// # Errors
    /// Rejects a request or point stage that no longer names the original holder.
    #[doc(hidden)]
    pub fn take_prepared_map_update_point(
        &mut self,
        request: &MapUpdateSettlementRequest,
    ) -> Result<Option<dreamvm_gc::PreparedProcessRegionMapUpdatePoint>, MapUpdateSettlementFailure>
    {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(holder.stage, ResidentMapUpdateStage::PointReady { .. })
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        Ok(holder.pending_point.take())
    }

    /// Restore one move-only Flat promotion after a stopped allocation reject.
    #[doc(hidden)]
    pub fn restore_map_update_flat_promotion(
        &mut self,
        request: &MapUpdateSettlementRequest,
        selection: usize,
        promotion: PreparedMapUpdateFlatPromotion,
    ) -> Result<(), MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let pair_count = match holder.stage {
            ResidentMapUpdateStage::PointReady {
                selection: active,
                route: PreparedMapUpdatePointRoute::FlatPromote { pair_count, .. },
            } if active == selection => pair_count,
            _ => return Err(MapUpdateSettlementFailure::StaleRequest),
        };
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !holder.flat_promotion_hashes.is_empty()
            || !holder.flat_promotion_roles.is_empty()
            || !holder.flat_promotion_order.is_empty()
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let (hashes, order) = promotion.into_parts();
        if hashes.len() != pair_count || order.len() != pair_count.saturating_add(1) {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        holder.flat_promotion_hashes = hashes;
        holder.flat_promotion_order = order;
        Ok(())
    }

    /// Lend one ready point's exact holder slots to a nonmoving installer.
    ///
    /// Only the current result slot is mutable. A fitting install publishes
    /// there under the unchanged owner; a miss leaves every holder word intact
    /// for the complete-root installer under the same owner lease.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn with_map_update_point_install_slots<Output>(
        &mut self,
        request: &MapUpdateSettlementRequest,
        selection: usize,
        current_map_role: usize,
        key_role: usize,
        value_role: usize,
        hash: u64,
        route: PreparedMapUpdatePointRoute,
        install: impl FnOnce(&mut ProcessWord, ProcessWord, ProcessWord) -> Output,
    ) -> Result<Output, MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(
                holder.stage,
                ResidentMapUpdateStage::PointReady {
                    selection: active,
                    route: active_route,
                } if active == selection && active_route == route
            )
            || holder.operation == ResidentMapUpdateOperation::Remove
            || holder.semantic_root_admission.is_some()
            || holder.resident_candidate_root.is_some()
            || !holder.candidate_semantics.is_clear()
            || !holder.flat_promotion_hashes.is_empty()
            || !holder.flat_promotion_roles.is_empty()
            || !holder.flat_promotion_order.is_empty()
            || holder.current_result_category_ordinal()? != current_map_role
            || holder.selected_point_roles(selection)? != (key_role, value_role, hash)
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let current = holder
            .current_result_semantic_ordinal
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if current != holder.semantic_root_prefix
            || current.checked_add(1) != Some(holder.semantic_roots.len())
            || current_map_role == key_role
            || current_map_role == value_role
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let key = holder
            .category_word(key_role)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        let value = holder
            .category_word(value_role)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        let current_map = holder
            .semantic_roots
            .get_mut(current)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        if *current_map == self.nil_word {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        Ok(install(current_map, key, value))
    }

    /// Lend the exact removal holder roles without moving owner storage.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn with_map_remove_point_install_slots<Output>(
        &mut self,
        request: &MapUpdateSettlementRequest,
        selection: usize,
        current_map_role: usize,
        key_role: usize,
        hash: u64,
        route: PreparedMapUpdatePointRoute,
        install: impl FnOnce(&mut ProcessWord, ProcessWord) -> Output,
    ) -> Result<Output, MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(
                holder.stage,
                ResidentMapUpdateStage::PointReady {
                    selection: active,
                    route: active_route,
                } if active == selection && active_route == route
            )
            || holder.operation != ResidentMapUpdateOperation::Remove
            || holder.semantic_root_admission.is_some()
            || holder.resident_candidate_root.is_some()
            || !holder.candidate_semantics.is_clear()
            || !holder.flat_promotion_hashes.is_empty()
            || !holder.flat_promotion_roles.is_empty()
            || !holder.flat_promotion_order.is_empty()
            || holder.current_result_category_ordinal()? != current_map_role
            || holder.selected_point_roles(selection)? != (key_role, key_role, hash)
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let current = holder
            .current_result_semantic_ordinal
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if current != holder.semantic_root_prefix
            || current.checked_add(1) != Some(holder.semantic_roots.len())
            || current_map_role == key_role
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let key = holder
            .category_word(key_role)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        let current_map = holder
            .semantic_roots
            .get_mut(current)
            .ok_or(MapUpdateSettlementFailure::RootInventory)?;
        if *current_map == self.nil_word {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        Ok(install(current_map, key))
    }

    /// Advance after one stopped holder-private point installation.
    #[doc(hidden)]
    pub fn finish_map_update_point_install(
        &mut self,
        request: &MapUpdateSettlementRequest,
        selection: usize,
    ) -> Result<bool, MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_mut()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.live != request.live
            || holder.y_extent != request.y_extent
            || !holder.owner.same_dispatch_owner(&request.owner)
            || self.ip != request.resume_ip
            || !matches!(
                holder.stage,
                ResidentMapUpdateStage::PointReady {
                    selection: active,
                    ..
                } if active == selection
            )
            || holder.semantic_root_admission.is_some()
            || holder.resident_candidate_root.is_some()
            || !holder.flat_promotion_hashes.is_empty()
            || !holder.flat_promotion_roles.is_empty()
            || !holder.flat_promotion_order.is_empty()
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        let current_ordinal = holder
            .current_result_semantic_ordinal
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        if current_ordinal != holder.semantic_root_prefix
            || current_ordinal.checked_add(1) != Some(holder.semantic_roots.len())
            || holder.semantic_roots.get(current_ordinal) == Some(&self.nil_word)
            || !holder.candidate_semantics.is_clear()
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        holder.semantic_plan = None;
        holder.direct_hamt_candidates = None;
        holder.candidate_semantics.clear();
        let next = selection
            .checked_add(1)
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        if next < holder.selections.len() {
            holder.stage = ResidentMapUpdateStage::PointStart { selection: next };
            Ok(false)
        } else if next == holder.selections.len() {
            holder.result = holder
                .semantic_roots
                .get(current_ordinal)
                .copied()
                .ok_or(MapUpdateSettlementFailure::RootInventory)?;
            holder.semantic_roots.truncate(holder.semantic_root_prefix);
            holder.current_result_semantic_ordinal = None;
            holder.stage = ResidentMapUpdateStage::PointsComplete;
            Ok(!matches!(
                holder.completion,
                ResidentMapUpdateCompletion::Take { wrapped: false, .. }
            ))
        } else {
            Err(MapUpdateSettlementFailure::InvalidInstruction)
        }
    }
}

impl ProcessImpl {
    pub(crate) fn selected_map_update_locus_matches(
        holder: &ResidentMapUpdateHolder,
        operand: &Operand,
        locus: ResidentMapUpdateOperandLocus,
    ) -> bool {
        match (operand, locus) {
            (Operand::Register(expected), ResidentMapUpdateOperandLocus::Resident(ordinal)) => {
                holder.resident_coordinates.get(ordinal) == Some(expected)
            }
            (Operand::Literal(expected), ResidentMapUpdateOperandLocus::Activated(ordinal)) => {
                holder.activated_values.get(ordinal) == Some(expected.as_ref())
            }
            _ => false,
        }
    }

    pub(crate) fn selected_get_map_elements_locus_matches(
        holder: &ResidentGetMapElementsHolder,
        operand: &Operand,
        locus: ResidentMapUpdateOperandLocus,
    ) -> bool {
        match (operand, locus) {
            (Operand::Register(expected), ResidentMapUpdateOperandLocus::Resident(ordinal)) => {
                holder.resident_coordinates.get(ordinal) == Some(expected)
            }
            (Operand::Literal(expected), ResidentMapUpdateOperandLocus::Activated(ordinal)) => {
                holder.activated_values.get(ordinal) == Some(expected.as_ref())
            }
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_selected_map_update(
        &self,
        operation: ResidentMapUpdateOperation,
        fail: Label,
        fail_ip: Option<usize>,
        next_ip: usize,
        bif_tail: bool,
        live: usize,
        source: &Operand,
        destination: Register,
        pairs: &[(Operand, Operand)],
        owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<(), MapUpdateSettlementFailure> {
        let holder = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        let point_stage = matches!(
            holder.stage,
            ResidentMapUpdateStage::PointStart { .. }
                | ResidentMapUpdateStage::PointFlatQuery { .. }
                | ResidentMapUpdateStage::PointFlatInsertion { .. }
                | ResidentMapUpdateStage::PointFlatPromotionHash { .. }
                | ResidentMapUpdateStage::PointFlatPromotionOrder { .. }
                | ResidentMapUpdateStage::DirectHamtLeafHash { .. }
                | ResidentMapUpdateStage::DirectHamtCollisionOrder { .. }
                | ResidentMapUpdateStage::PointQuery { .. }
                | ResidentMapUpdateStage::PointInsertion { .. }
                | ResidentMapUpdateStage::PointReady { .. }
        );
        let complete_stage = matches!(holder.stage, ResidentMapUpdateStage::PointsComplete);
        let prepoint_semantic_stage = matches!(
            holder.stage,
            ResidentMapUpdateStage::Ordering(_)
                | ResidentMapUpdateStage::Grouping { .. }
                | ResidentMapUpdateStage::Hash { .. }
                | ResidentMapUpdateStage::Query { .. }
        );
        let invalid_result_state = match (
            holder.result_initialized,
            point_stage,
            complete_stage,
            holder.current_result_semantic_ordinal,
        ) {
            (false, false, false, None) => {
                holder.result != self.nil_word
                    || holder.semantic_roots.len() < holder.semantic_root_prefix
                    || if prepoint_semantic_stage {
                        holder.semantic_roots.len() > holder.semantic_root_prefix
                            && holder.candidate_semantics.is_clear()
                    } else {
                        holder.semantic_roots.len() != holder.semantic_root_prefix
                            || !holder.candidate_semantics.is_clear()
                    }
            }
            (true, true, false, Some(ordinal)) => {
                holder.result != self.nil_word
                    || ordinal != holder.semantic_root_prefix
                    || holder.semantic_roots.len() <= ordinal
                    || holder.semantic_roots.get(ordinal) == Some(&self.nil_word)
            }
            (true, false, true, None) => {
                holder.result == self.nil_word
                    || holder.semantic_roots.len() != holder.semantic_root_prefix
            }
            _ => true,
        };
        if self.ip != holder.resume_ip
            || holder.operation != operation
            || holder.fail != fail
            || holder.fail_ip != fail_ip
            || holder.next_ip != next_ip
            || holder.bif_tail != bif_tail
            || holder.live != live
            || holder.y_extent != self.y_top
            || holder.destination != destination
            || !self.prepared_operand_destination_matches(destination, holder.dst)
            || !holder.owner.same_dispatch_owner(owner)
            || holder.roots.len() != holder.resident_coordinates.len()
            || invalid_result_state
            || holder.resolved_activated_roles.len() != holder.activated_values.len()
            || holder.pairs.len() != pairs.len()
            || holder.pair_order.len() != pairs.len()
            || holder.pair_scratch.len() != pairs.len()
            || holder.selections.len() > pairs.len()
            || holder.selections.capacity() != pairs.len()
            || !Self::selected_map_update_locus_matches(holder, source, holder.source)
            || holder.pairs.iter().zip(pairs).any(
                |((key, value), (expected_key, expected_value))| {
                    !Self::selected_map_update_locus_matches(holder, expected_key, *key)
                        || !Self::selected_map_update_locus_matches(holder, expected_value, *value)
                },
            )
            || holder
                .activated_values
                .iter()
                .any(|value| owner.activated_module().operand(value).is_err())
            || holder.pair_order.iter().any(|index| *index >= pairs.len())
            || holder.destination_root_ordinal >= holder.roots.len()
            || holder
                .resident_coordinates
                .get(holder.destination_root_ordinal)
                != Some(&destination)
        {
            return Err(MapUpdateSettlementFailure::StaleRequest);
        }
        Ok(())
    }

    /// Admit the original map operands under their executing module owner.
    ///
    /// The caller supplies the actual dispatch owner and preserves the original
    /// opcode debit and authoritative process IP. Register aliases are captured
    /// before publication; literal roles retain that owner's activated provider.
    ///
    /// # Errors
    ///
    /// Returns the original settlement request or original typed admission
    /// failure without invoking a second producer.
    ///
    /// # Panics
    ///
    /// Panics if an admitted original holder disappears during this exclusive
    /// process borrow.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "original admission preserves bytecode coordinates and move-only request custody"
    )]
    pub(crate) fn admit_selected_map_update(
        &mut self,
        operation: ResidentMapUpdateOperation,
        fail: Label,
        live: u32,
        source: &Operand,
        destination: Register,
        pairs: &[(Operand, Operand)],
        bif_tail: bool,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        if pairs.is_empty()
            || (bif_tail && (fail != Label::NO_FAIL || destination != Register::X(0)))
            || (pairs.len() > 1
                && pairs
                    .iter()
                    .any(|(key, _)| !matches!(key, Operand::Literal(_))))
        {
            return Err(MapUpdateSettlementFailure::InvalidInstruction.into());
        }
        let live = usize::try_from(live).map_err(|_| MapUpdateSettlementFailure::RootInventory)?;
        if live > self.x_regs.len() {
            return Err(MapUpdateSettlementFailure::RootInventory.into());
        }
        let resume_ip = self.ip;
        let next_ip = resume_ip
            .checked_add(1)
            .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
        let fail_ip = if fail == Label::NO_FAIL {
            None
        } else {
            Some(
                resolve_label(owner.module(), fail)
                    .map_err(|_| MapUpdateSettlementFailure::InvalidInstruction)?,
            )
        };
        if self.resident_map_update.is_none() {
            let destination_slot = match self.reserve_operand_destination(destination) {
                Ok(destination) => destination,
                Err(InterpError::OperandMaterializationFailed(
                    OperandMaterializationFailure::DestinationReservation,
                )) => return Err(MapUpdateSettlementFailure::Allocation.into()),
                Err(InterpError::RegisterOutOfBounds { .. }) => {
                    return Err(MapUpdateSettlementFailure::InvalidInstruction.into());
                }
                Err(_) => return Err(MapUpdateSettlementFailure::InvalidInstruction.into()),
            };
            let role_count = pairs
                .len()
                .checked_mul(2)
                .and_then(|count| count.checked_add(2))
                .ok_or(MapUpdateSettlementFailure::Allocation)?;
            let mut resident_coordinates = Vec::new();
            resident_coordinates
                .try_reserve_exact(role_count)
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            let mut activated_values = Vec::new();
            activated_values
                .try_reserve_exact(role_count)
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            // Deduplicate before assigning loci. These private boxed role lists
            // stay immutable through replay, GC and owner transfer; replay
            // requalifies their operand mapping and the holder's live state.
            let mut admit_operand = |operand: &Operand| -> Result<(), InterpError> {
                match operand {
                    Operand::Register(register) => {
                        self.resident_process_word(*register)?;
                        if !resident_coordinates.contains(register) {
                            resident_coordinates.push(*register);
                        }
                    }
                    Operand::Literal(value) => {
                        if owner.activated_module().operand(value).is_err() {
                            return Err(MapUpdateSettlementFailure::InvalidInstruction.into());
                        }
                        if !activated_values.contains(value.as_ref()) {
                            activated_values.push(**value);
                        }
                    }
                }
                Ok(())
            };
            admit_operand(source)?;
            for (key, value) in pairs {
                admit_operand(key)?;
                admit_operand(value)?;
            }
            admit_operand(&Operand::Register(destination))?;

            let mut retained_coordinates = Vec::new();
            retained_coordinates
                .try_reserve_exact(resident_coordinates.len())
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            if retained_coordinates.capacity() != resident_coordinates.len() {
                return Err(MapUpdateSettlementFailure::Allocation.into());
            }
            retained_coordinates.extend_from_slice(&resident_coordinates);
            let mut retained_values = Vec::new();
            retained_values
                .try_reserve_exact(activated_values.len())
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            if retained_values.capacity() != activated_values.len() {
                return Err(MapUpdateSettlementFailure::Allocation.into());
            }
            retained_values.extend_from_slice(&activated_values);

            let locus = |operand: &Operand| -> Result<ResidentMapUpdateOperandLocus, InterpError> {
                match operand {
                    Operand::Register(register) => resident_coordinates
                        .iter()
                        .position(|coordinate| coordinate == register)
                        .map(ResidentMapUpdateOperandLocus::Resident)
                        .ok_or_else(|| MapUpdateSettlementFailure::InvalidInstruction.into()),
                    Operand::Literal(value) => activated_values
                        .iter()
                        .position(|candidate| candidate == value.as_ref())
                        .map(ResidentMapUpdateOperandLocus::Activated)
                        .ok_or_else(|| MapUpdateSettlementFailure::InvalidInstruction.into()),
                }
            };
            let source_locus = locus(source)?;
            let mut pair_loci = Vec::new();
            pair_loci
                .try_reserve_exact(pairs.len())
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            if pair_loci.capacity() != pairs.len() {
                return Err(MapUpdateSettlementFailure::Allocation.into());
            }
            for (key, value) in pairs {
                pair_loci.push((locus(key)?, locus(value)?));
            }
            let destination_root_ordinal = resident_coordinates
                .iter()
                .position(|coordinate| *coordinate == destination)
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            let mut roots = Vec::new();
            roots
                .try_reserve_exact(resident_coordinates.len())
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            if roots.capacity() != resident_coordinates.len() {
                return Err(MapUpdateSettlementFailure::Allocation.into());
            }
            for coordinate in &resident_coordinates {
                roots.push(self.resident_process_word(*coordinate)?);
            }
            let mut pair_order = Vec::new();
            pair_order
                .try_reserve_exact(pairs.len())
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            if pair_order.capacity() != pairs.len() {
                return Err(MapUpdateSettlementFailure::Allocation.into());
            }
            pair_order.extend(0..pairs.len());
            let mut pair_scratch = Vec::new();
            pair_scratch
                .try_reserve_exact(pairs.len())
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            if pair_scratch.capacity() != pairs.len() {
                return Err(MapUpdateSettlementFailure::Allocation.into());
            }
            pair_scratch.resize(pairs.len(), 0);
            let mut selections = Vec::new();
            selections
                .try_reserve_exact(pairs.len())
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            if selections.capacity() != pairs.len() {
                return Err(MapUpdateSettlementFailure::Allocation.into());
            }
            let mut resolved_activated_roles = Vec::new();
            resolved_activated_roles
                .try_reserve_exact(activated_values.len())
                .map_err(|_| MapUpdateSettlementFailure::Allocation)?;
            if resolved_activated_roles.capacity() != activated_values.len() {
                return Err(MapUpdateSettlementFailure::Allocation.into());
            }
            resolved_activated_roles.resize(activated_values.len(), None);
            let generation = self
                .next_map_update_generation
                .ok_or(MapUpdateSettlementFailure::InvalidInstruction)?;
            self.resident_map_update = Some(ResidentMapUpdateHolder {
                completion: ResidentMapUpdateCompletion::Opcode,
                generation,
                resume_ip,
                next_ip,
                bif_tail,
                owner: owner.shared_dispatch_borrow(),
                operation,
                fail,
                fail_ip,
                destination,
                dst: destination_slot,
                live,
                y_extent: self.y_top,
                source: source_locus,
                resolved_source_role: match source_locus {
                    ResidentMapUpdateOperandLocus::Resident(role) => Some(role),
                    ResidentMapUpdateOperandLocus::Activated(_) => None,
                },
                pairs: pair_loci.into_boxed_slice(),
                resident_coordinates: retained_coordinates.into_boxed_slice(),
                activated_values: retained_values.into_boxed_slice(),
                resolved_activated_roles: resolved_activated_roles.into_boxed_slice(),
                destination_root_ordinal,
                roots: roots.into_boxed_slice(),
                semantic_roots: Vec::new(),
                semantic_root_prefix: 0,
                semantic_root_admission: None,
                result: self.nil_word,
                result_initialized: false,
                pair_order: pair_order.into_boxed_slice(),
                pair_scratch: pair_scratch.into_boxed_slice(),
                selections,
                semantic_plan: None,
                direct_hamt_candidates: None,
                source_kind: None,
                candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
                resident_candidate_root: None,
                flat_promotion_hashes: Vec::new(),
                flat_promotion_roles: Vec::new(),
                flat_promotion_order: Vec::new(),
                current_result_semantic_ordinal: None,
                pending_point: None,
                prepared_action: None,
                stage: ResidentMapUpdateStage::ClassifySource,
            });
            self.next_map_update_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
        }

        self.validate_selected_map_update(
            operation,
            fail,
            fail_ip,
            next_ip,
            bif_tail,
            live,
            source,
            destination,
            pairs,
            owner,
        )?;
        let holder = self
            .resident_map_update
            .as_ref()
            .ok_or(MapUpdateSettlementFailure::StaleRequest)?;
        Err(InterpError::MapUpdateSettlementRequested {
            request: MapUpdateSettlementRequest {
                generation: holder.generation,
                resume_ip,
                live,
                y_extent: holder.y_extent,
                owner: owner.shared_dispatch_borrow(),
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    /// Admit the original map operands under their executing module owner.
    ///
    /// The caller supplies the actual dispatch owner and preserves the original
    /// opcode debit and authoritative process IP. Register aliases are captured
    /// before publication; literal roles retain that owner's activated provider.
    ///
    /// # Errors
    ///
    /// Returns the original settlement request or original typed admission
    /// failure without invoking a second producer.
    ///
    /// # Panics
    ///
    /// Panics if an admitted original holder disappears during this exclusive
    /// process borrow.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "original admission preserves bytecode coordinates and move-only request custody"
    )]
    pub(crate) fn selected_get_map_elements(
        &mut self,
        fail: Label,
        source: &Operand,
        pairs: &[(Operand, Register)],
        owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<(), InterpError> {
        if pairs.is_empty() {
            self.ip += 1;
            return Ok(());
        }
        let ip = self.ip;
        let fail_ip = if fail == Label::NO_FAIL {
            None
        } else {
            Some(
                resolve_label(owner.module(), fail)
                    .map_err(|_| GetMapElementsSettlementFailure::StaleRequest)?,
            )
        };
        let initial_admission = self.resident_get_map_elements.is_none();
        if self.resident_get_map_elements.is_none() {
            let role_count = pairs
                .len()
                .checked_add(1)
                .ok_or(GetMapElementsSettlementFailure::Allocation)?;
            let mut resident_coordinates = Vec::new();
            resident_coordinates
                .try_reserve_exact(role_count)
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            let mut activated_values = Vec::new();
            activated_values
                .try_reserve_exact(role_count)
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            let mut admit_operand = |operand: &Operand| -> Result<(), InterpError> {
                match operand {
                    Operand::Register(register) => {
                        self.resident_process_word(*register)?;
                        if !resident_coordinates.contains(register) {
                            resident_coordinates.push(*register);
                        }
                    }
                    Operand::Literal(value) => {
                        if owner.activated_module().operand(value).is_err() {
                            return Err(GetMapElementsSettlementFailure::StaleRequest.into());
                        }
                        if !activated_values.contains(value.as_ref()) {
                            activated_values.push(**value);
                        }
                    }
                }
                Ok(())
            };
            admit_operand(source)?;
            for (key, _) in pairs {
                admit_operand(key)?;
            }
            let locus = |operand: &Operand| -> Result<ResidentMapUpdateOperandLocus, InterpError> {
                match operand {
                    Operand::Register(register) => resident_coordinates
                        .iter()
                        .position(|candidate| candidate == register)
                        .map(ResidentMapUpdateOperandLocus::Resident)
                        .ok_or_else(|| GetMapElementsSettlementFailure::StaleRequest.into()),
                    Operand::Literal(value) => activated_values
                        .iter()
                        .position(|candidate| candidate == value.as_ref())
                        .map(ResidentMapUpdateOperandLocus::Activated)
                        .ok_or_else(|| GetMapElementsSettlementFailure::StaleRequest.into()),
                }
            };
            let source_locus = locus(source)?;
            let mut keys = Vec::new();
            keys.try_reserve_exact(pairs.len())
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            for (key, _) in pairs {
                keys.push(locus(key)?);
            }
            let mut roots = Vec::new();
            roots
                .try_reserve_exact(resident_coordinates.len())
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            for coordinate in &resident_coordinates {
                roots.push(self.resident_process_word(*coordinate)?);
            }
            let mut destinations = Vec::new();
            destinations
                .try_reserve_exact(pairs.len())
                .map_err(|_| GetMapElementsSettlementFailure::Allocation)?;
            if destinations.capacity() != pairs.len() {
                return Err(GetMapElementsSettlementFailure::Allocation.into());
            }
            for (_, register) in pairs {
                destinations.push((*register, self.reserve_operand_destination(*register)?));
            }
            let generation = self
                .next_get_map_elements_generation
                .ok_or(GetMapElementsSettlementFailure::Allocation)?;
            self.resident_get_map_elements = Some(ResidentGetMapElementsHolder {
                generation,
                resume_ip: ip,
                owner: owner.shared_dispatch_borrow(),
                kind: ResidentMapQueryKind::GetMapElements,
                fail,
                fail_ip,
                source: source_locus,
                keys: keys.into_boxed_slice(),
                default: None,
                resident_coordinates: resident_coordinates.into_boxed_slice(),
                activated_values: activated_values.into_boxed_slice(),
                roots: roots.into_boxed_slice(),
                semantic_roots: Vec::new(),
                semantic_root_admission: None,
                candidate_semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
                destinations: destinations.into_boxed_slice(),
                next_pair: 0,
                selection: None,
                missing: false,
                result: self.nil_word,
                result_initialized: false,
                result_complete: false,
            });
            self.next_get_map_elements_generation = generation
                .get()
                .checked_add(1)
                .and_then(core::num::NonZeroU64::new);
        }
        let holder = self
            .resident_get_map_elements
            .as_ref()
            .ok_or(GetMapElementsSettlementFailure::StaleRequest)?;
        if holder.resume_ip != ip
            || holder.kind != ResidentMapQueryKind::GetMapElements
            || holder.fail != fail
            || holder.fail_ip != fail_ip
            || !holder.owner.same_dispatch_owner(owner)
            || holder.destinations.len() != pairs.len()
            || holder.keys.len() != pairs.len()
            || holder.next_pair >= pairs.len()
            || holder.roots.len() != holder.resident_coordinates.len()
            || !Self::selected_get_map_elements_locus_matches(holder, source, holder.source)
            || {
                if initial_admission {
                    holder.keys.iter().zip(pairs).any(|(locus, (key, _))| {
                        !Self::selected_get_map_elements_locus_matches(holder, key, *locus)
                    }) || holder.destinations.iter().zip(pairs).any(
                        |((register, prepared), (_, expected))| {
                            register != expected
                                || !self.prepared_operand_destination_matches(*register, *prepared)
                        },
                    )
                } else {
                    let key_matches = holder
                        .keys
                        .get(holder.next_pair)
                        .zip(pairs.get(holder.next_pair))
                        .is_some_and(|(locus, (key, _))| {
                            Self::selected_get_map_elements_locus_matches(holder, key, *locus)
                        });
                    let destination_matches = holder
                        .destinations
                        .get(holder.next_pair)
                        .zip(pairs.get(holder.next_pair))
                        .is_some_and(|((register, prepared), (_, expected))| {
                            register == expected
                                && self.prepared_operand_destination_matches(*register, *prepared)
                        });
                    !key_matches || !destination_matches
                }
            }
            || holder.selection.is_some()
        {
            return Err(GetMapElementsSettlementFailure::StaleRequest.into());
        }
        Err(InterpError::GetMapElementsSettlementRequested {
            request: GetMapElementsSettlementRequest {
                prepared_progress: None,
                generation: holder.generation,
                resume_ip: ip,
                owner: holder.owner.shared_dispatch_borrow(),
                _thread_bound: core::marker::PhantomData,
            },
        })
    }
}
