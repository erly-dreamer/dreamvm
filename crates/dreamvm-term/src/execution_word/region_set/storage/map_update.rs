//! The map-update candidate workspace, hybrid schedules and receipts.

#![forbid(unsafe_code)]

use super::*;

impl PreparedMapUpdateHybridEntryCheckpoint {
    pub(super) fn is_selected_iteration(self) -> bool {
        matches!(
            self,
            Self::Base(PersistentMapSnapshotCheckpoint::SelectedHamt(_))
                | Self::Overlay(crate::otp_hamt::OtpHamtEntryCheckpoint::Selected(_))
        )
    }
}

impl<C: PinCustody> PreparedMapUpdateResidentMapScheduleIn<C> {
    pub(super) fn hybrid(&self) -> Option<&PreparedMapUpdateHybridScheduleIn<C>> {
        match self {
            Self::Hybrid(schedule) => Some(schedule),
            Self::Direct(_) => None,
        }
    }
    pub(super) fn hybrid_mut(&mut self) -> Option<&mut PreparedMapUpdateHybridScheduleIn<C>> {
        match self {
            Self::Hybrid(schedule) => Some(schedule),
            Self::Direct(_) => None,
        }
    }
    pub(super) fn order_semantic(&self) -> &PreparedLexicalSemanticWorkspaceIn<C> {
        match self {
            Self::Hybrid(schedule) => &schedule.order_semantic,
            Self::Direct(schedule) => &schedule.order_semantic,
        }
    }
    pub(super) fn order_semantic_mut(&mut self) -> &mut PreparedLexicalSemanticWorkspaceIn<C> {
        match self {
            Self::Hybrid(schedule) => &mut schedule.order_semantic,
            Self::Direct(schedule) => &mut schedule.order_semantic,
        }
    }
    pub(super) fn direct(&self) -> Option<&PreparedMapUpdateDirectHamtScheduleIn<C>> {
        match self {
            Self::Direct(schedule) => Some(schedule),
            Self::Hybrid(_) => None,
        }
    }
    pub(super) fn direct_mut(&mut self) -> Option<&mut PreparedMapUpdateDirectHamtScheduleIn<C>> {
        match self {
            Self::Direct(schedule) => Some(schedule),
            Self::Hybrid(_) => None,
        }
    }
}

impl<C: PinCustody> PreparedMapUpdateCandidateSemanticWorkspaceIn<C> {
    pub(super) fn direct_schedule(
        &self,
        role: usize,
    ) -> Option<&PreparedMapUpdateDirectHamtScheduleIn<C>> {
        self.map_schedules
            .get(*self.map_schedule_indices.get(&role)?)?
            .direct()
    }
    fn direct_schedule_mut(
        &mut self,
        role: usize,
    ) -> Option<&mut PreparedMapUpdateDirectHamtScheduleIn<C>> {
        self.map_schedules
            .get_mut(*self.map_schedule_indices.get(&role)?)?
            .direct_mut()
    }
    fn direct_snapshot(
        &self,
        role: usize,
        order: PreparedResidentMapSnapshotOrder,
    ) -> Option<&PreparedMapUpdateDirectHamtSnapshot> {
        let schedule = self.direct_schedule(role)?;
        match order {
            PreparedResidentMapSnapshotOrder::Representation => schedule.physical.as_ref(),
            PreparedResidentMapSnapshotOrder::ExactKey => schedule.canonical.as_ref(),
        }
    }
    fn direct_snapshot_mut(
        &mut self,
        role: usize,
        order: PreparedResidentMapSnapshotOrder,
    ) -> Option<&mut PreparedMapUpdateDirectHamtSnapshot> {
        let schedule = self.direct_schedule_mut(role)?;
        match order {
            PreparedResidentMapSnapshotOrder::Representation => schedule.physical.as_mut(),
            PreparedResidentMapSnapshotOrder::ExactKey => schedule.canonical.as_mut(),
        }
    }
    fn direct_snapshot_entry_mut(
        &mut self,
        parent_role: usize,
        order: PreparedResidentMapSnapshotOrder,
        pair: usize,
        pair_count: usize,
        checkpoint: DirectHamtLeafCheckpoint,
    ) -> Option<&mut PreparedMapUpdateDirectHamtSnapshotEntry> {
        let schedule = self.direct_schedule_mut(parent_role)?;
        if let Some(selected) = &mut schedule.selected {
            return (order == PreparedResidentMapSnapshotOrder::Representation
                && pair == 0
                && selected.pair_count == pair_count
                && selected.entry.checkpoint == checkpoint)
                .then_some(&mut selected.entry);
        }
        let snapshot = match order {
            PreparedResidentMapSnapshotOrder::Representation => schedule.physical.as_mut(),
            PreparedResidentMapSnapshotOrder::ExactKey => schedule.canonical.as_mut(),
        }?;
        if snapshot.pair_count != pair_count {
            return None;
        }
        let position = snapshot.representation_position;
        match order {
            PreparedResidentMapSnapshotOrder::Representation => snapshot
                .representation_entry
                .as_mut()
                .filter(|entry| position == Some(pair) && entry.checkpoint == checkpoint),
            PreparedResidentMapSnapshotOrder::ExactKey => snapshot
                .entries
                .get_mut(pair)
                .filter(|entry| entry.checkpoint == checkpoint),
        }
    }

    #[cfg(test)]
    pub(super) fn direct_snapshots_for_test(
        &self,
    ) -> impl Iterator<Item = &PreparedMapUpdateDirectHamtSnapshot> {
        self.map_schedules
            .iter()
            .filter_map(PreparedMapUpdateResidentMapScheduleIn::direct)
            .flat_map(|schedule| schedule.physical.iter().chain(schedule.canonical.iter()))
    }

    pub(super) fn has_direct_schedules(&self) -> bool {
        self.map_schedules
            .iter()
            .any(|schedule| schedule.direct().is_some())
    }
}

impl PreparedMapUpdateHybridSchedule {
    fn start_order(&mut self) {
        self.permutation.clear();
        assert!(self.permutation.capacity() >= self.entries.len());
        self.permutation.extend(0..self.entries.len());
        self.order_phase = ResidentMapSchedulePhase::Sort(ResidentMapHeapSort {
            phase: ResidentMapHeapSortPhase::Build,
            next_parent: self.entries.len() / 2,
            end: self.entries.len(),
            sift: None,
            compare: None,
        });
        self.state = PreparedMapUpdateHybridScheduleState::Order;
    }
    fn is_selected_iteration(&self) -> bool {
        self.requester == PreparedMapUpdateSemanticTaskTarget::Snapshot
            && self.entries.len() == 1
            && self.entries[0].checkpoint.is_selected_iteration()
    }
}

impl PreparedMapUpdateCandidateSemanticWorkspace {
    fn install_direct_snapshot_no_growth(
        &mut self,
        request: PreparedMapUpdateDirectHamtSnapshotRequest,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if !self.map_schedule_indices.contains_key(&request.parent_role)
            && (self.map_schedules.len() == self.map_schedules.capacity()
                || self.map_schedule_indices.len() == self.map_schedule_indices.capacity())
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        if !self.map_schedule_indices.contains_key(&request.parent_role) {
            let index = self.map_schedules.len();
            self.map_schedules
                .push(PreparedMapUpdateResidentMapScheduleIn::Direct(
                    PreparedMapUpdateDirectHamtScheduleIn {
                        parent_role: request.parent_role,
                        selected: None,
                        physical: None,
                        canonical: None,
                        order_semantic: PreparedLexicalSemanticWorkspace::new(),
                    },
                ));
            self.map_schedule_indices.insert(request.parent_role, index);
        }
        let schedule = self
            .direct_schedule_mut(request.parent_role)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        let slot = match request.order {
            PreparedResidentMapSnapshotOrder::Representation => &mut schedule.physical,
            PreparedResidentMapSnapshotOrder::ExactKey => &mut schedule.canonical,
        };
        if slot.is_some() {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        {
            let cursor = match (request.order, request.direction) {
                (
                    PreparedResidentMapSnapshotOrder::Representation,
                    RegionSetPersistentMapSnapshotDirection::Reverse,
                ) => DirectHamtPairCursor::new_reverse(request.pair_count),
                _ => DirectHamtPairCursor::new(request.pair_count),
            };
            *slot = Some(PreparedMapUpdateDirectHamtSnapshot {
                parent_role: request.parent_role,
                pair_count: request.pair_count,
                order: request.order,
                direction: request.direction,
                cursor,
                discovered: 0,
                entries: Vec::new(),
                permutation: Vec::new(),
                representation_position: None,
                representation_entry: None,
                phase: ResidentMapSchedulePhase::Discover,
            });
        }
        Ok(())
    }

    /// Configure one selected entry under the retained original map version.
    /// Capacity refusal leaves this workspace clear and the run unchanged.
    ///
    /// # Errors
    /// Rejects a nonempty workspace, an invalid member, or allocation refusal.
    #[doc(hidden)]
    pub fn configure_resident_map_iteration_entry(
        &mut self,
        generation: u64,
        source_role: usize,
        run: &PreparedResidentMapIterationRun,
        overlay: bool,
        member: usize,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if !self.is_clear() {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        if let PreparedResidentMapIterationSource::Direct {
            pair_count,
            checkpoint,
            entry_count,
        } = &run.source
        {
            if overlay || member >= *entry_count {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            let checkpoint = if *entry_count > 1 {
                checkpoint.with_member(member)
            } else {
                *checkpoint
            };
            self.map_schedules
                .try_reserve(1)
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
            self.map_schedule_indices
                .try_reserve(1)
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
            self.cancellation_bindings
                .try_reserve(1)
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
            self.map_schedules
                .push(PreparedMapUpdateResidentMapScheduleIn::Direct(
                    PreparedMapUpdateDirectHamtScheduleIn {
                        parent_role: source_role,
                        selected: Some(PreparedMapUpdateDirectHamtSelectedEntry {
                            pair_count: *pair_count,
                            entry: PreparedMapUpdateDirectHamtSnapshotEntry {
                                checkpoint,
                                key_role: None,
                                value_role: None,
                            },
                        }),
                        physical: None,
                        canonical: None,
                        order_semantic: PreparedLexicalSemanticWorkspace::new(),
                    },
                ));
            self.map_schedule_indices.insert(source_role, 0);
            self.receipt_update_generation = Some(generation);
            self.receipt_source = Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(
                source_role,
            ));
            return Ok(());
        }
        let PreparedResidentMapIterationSource::Hybrid {
            version,
            base,
            overlay: overlay_entry,
            base_len,
            overlay_len,
            ..
        } = &run.source
        else {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        };
        let (selected, len) = if overlay {
            (*overlay_entry, *overlay_len)
        } else {
            (*base, *base_len)
        };
        let checkpoint = selected
            .filter(|_| member < len)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
            .with_member(member);
        let checkpoint = if overlay {
            PreparedMapUpdateHybridEntryCheckpoint::Overlay(checkpoint.into())
        } else {
            PreparedMapUpdateHybridEntryCheckpoint::Base(
                PersistentMapSnapshotCheckpoint::SelectedHamt(checkpoint),
            )
        };
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(1)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        self.map_schedules
            .try_reserve(1)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        self.map_schedule_indices
            .try_reserve(1)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        self.cancellation_bindings
            .try_reserve(1)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        entries.push(PreparedMapUpdateHybridScheduleEntry {
            checkpoint,
            key_role: None,
            value_role: None,
        });
        self.map_schedules
            .push(PreparedMapUpdateResidentMapScheduleIn::Hybrid(
                PreparedMapUpdateHybridSchedule {
                    parent_role: source_role,
                    requester: PreparedMapUpdateSemanticTaskTarget::Snapshot,
                    version: version.clone(),
                    permutation: Vec::new(),
                    order_phase: ResidentMapSchedulePhase::Discover,
                    entries,
                    state: PreparedMapUpdateHybridScheduleState::ReadyUnordered,
                    mode: PreparedMapUpdateHybridScheduleMode::UnorderedHash,
                    bindings: PersistentSemanticPlanBindingSession::new(),
                    order_semantic: PreparedLexicalSemanticWorkspace::new(),
                },
            ));
        self.map_schedule_indices.insert(source_role, 0);
        self.receipt_update_generation = Some(generation);
        self.receipt_source = Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(
            source_role,
        ));
        Ok(())
    }
}

impl PreparedMapUpdateCandidateRouteReport {
    #[must_use]
    pub const fn overlay_candidates(self) -> usize {
        self.overlay_candidates
    }

    #[must_use]
    pub const fn base_candidates(self) -> usize {
        self.base_candidates
    }

    pub fn total_candidates(self) -> Option<usize> {
        self.overlay_candidates.checked_add(self.base_candidates)
    }
}

impl PreparedMapUpdateFlatPromotion {
    /// Bind one exact-capacity hash vector to its current Flat pair count.
    ///
    /// # Errors
    ///
    /// Returns the unchanged vectors with `InvalidPoint` if their lengths or
    /// exact-order permutation do not match the promotion, or `Allocation`
    /// if validation scratch storage cannot be reserved.
    pub fn new(
        hashes: Vec<u64>,
        exact_order: Vec<usize>,
        pair_count: usize,
    ) -> Result<Self, (RegionSetMapUpdatePointRejection, Vec<u64>, Vec<usize>)> {
        Self::new_with_scratch_reservation(hashes, exact_order, pair_count, |scratch, count| {
            scratch.try_reserve_exact(count)
        })
    }

    pub(super) fn new_with_scratch_reservation(
        hashes: Vec<u64>,
        exact_order: Vec<usize>,
        pair_count: usize,
        reserve: impl FnOnce(&mut Vec<bool>, usize) -> Result<(), std::collections::TryReserveError>,
    ) -> Result<Self, (RegionSetMapUpdatePointRejection, Vec<u64>, Vec<usize>)> {
        let Some(promoted_count) = pair_count.checked_add(1) else {
            return Err((
                RegionSetMapUpdatePointRejection::InvalidPoint,
                hashes,
                exact_order,
            ));
        };
        if hashes.len() != pair_count || promoted_count != exact_order.len() {
            return Err((
                RegionSetMapUpdatePointRejection::InvalidPoint,
                hashes,
                exact_order,
            ));
        }
        let mut seen = Vec::new();
        if reserve(&mut seen, promoted_count).is_err() {
            return Err((
                RegionSetMapUpdatePointRejection::Allocation,
                hashes,
                exact_order,
            ));
        }
        seen.resize(promoted_count, false);
        let valid_order = promoted_count == exact_order.len()
            && exact_order.iter().all(|pair| {
                let Some(slot) = seen.get_mut(*pair) else {
                    return false;
                };
                if *slot {
                    return false;
                }
                *slot = true;
                true
            });
        if hashes.len() != pair_count || !valid_order {
            return Err((
                RegionSetMapUpdatePointRejection::InvalidPoint,
                hashes,
                exact_order,
            ));
        }
        Ok(Self {
            hashes,
            exact_order,
        })
    }

    pub(super) fn hash(&self, pair: usize) -> Option<MapKeyHash64> {
        self.hashes.get(pair).copied().map(MapKeyHash64::from_raw)
    }

    /// Return the exact vector to a holder after allocation refusal.
    pub fn into_parts(self) -> (Vec<u64>, Vec<usize>) {
        (self.hashes, self.exact_order)
    }
}

impl PreparedMapUpdatePointReceipt {
    /// Rebind the exact local source roles to a complete stopped root inventory.
    ///
    /// # Errors
    /// Rejects changed source words or invalid ordinals without changing roles.
    #[doc(hidden)]
    pub fn rebind_root_roles(
        &mut self,
        local_roots: &[ExecutionWord],
        complete_roots: &[ExecutionWord],
        roles: [usize; 3],
    ) -> Result<(), RegionSetMapUpdatePointRejection> {
        for (old, new) in [self.current_map_role, self.key_role, self.value_role]
            .into_iter()
            .zip(roles)
        {
            if local_roots.get(old).is_none() || local_roots.get(old) != complete_roots.get(new) {
                return Err(RegionSetMapUpdatePointRejection::SourceChanged);
            }
        }
        [self.current_map_role, self.key_role, self.value_role] = roles;
        Ok(())
    }

    pub(super) fn bind_flat_promotion(
        &mut self,
        promotion: Option<PreparedMapUpdateFlatPromotion>,
    ) -> Result<(), Option<PreparedMapUpdateFlatPromotion>> {
        let expected = match self.route {
            PreparedMapUpdatePointRoute::FlatPromote { pair_count, .. } => Some(pair_count),
            _ => None,
        };
        if expected != promotion.as_ref().map(|value| value.hashes.len()) {
            return Err(promotion);
        }
        self.flat_promotion = promotion;
        Ok(())
    }

    /// Recover a move-only Flat promotion after stopped allocation refusal.
    pub fn take_flat_promotion(&mut self) -> Option<PreparedMapUpdateFlatPromotion> {
        self.flat_promotion.take()
    }
}

impl core::fmt::Debug for RegionSetMapUpdatePointFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("RegionSetMapUpdatePointFailure")
            .field("receipt", &self.receipt)
            .field("root_count", &self.existing_roots.len())
            .field("rejection", &self.rejection)
            .finish()
    }
}

impl From<PreparedMapUpdateSemanticPlanRejection>
    for PreparedMapUpdateCandidateSemanticRootBankFailure
{
    fn from(rejection: PreparedMapUpdateSemanticPlanRejection) -> Self {
        Self::Plan(rejection)
    }
}

pub(super) fn semantic_progress_receipt(
    progress: &PreparedMapUpdateCandidateSemanticProgress,
) -> usize {
    use PreparedMapUpdateCandidateSemanticProgress as Progress;
    match progress {
        Progress::Ready { work_charged, .. }
        | Progress::ReadyHash { work_charged, .. }
        | Progress::ReadyMembership { work_charged, .. }
        | Progress::ReadyRoutedMembership { work_charged, .. }
        | Progress::ReadyOrder { work_charged, .. } => *work_charged,
        Progress::Pending { work_charged }
        | Progress::NeedPairCapacity { work_charged, .. }
        | Progress::NeedHashCapacity { work_charged, .. }
        | Progress::NeedBindingCapacity { work_charged, .. }
        | Progress::NeedResidentSemanticRoot { work_charged, .. }
        | Progress::NeedResidentSemanticRootPair { work_charged, .. }
        | Progress::NeedResidentIdentityCapacity { work_charged }
        | Progress::NeedHybridScheduleCapacity { work_charged }
        | Progress::RetireDuplicateResidentRoot { work_charged, .. } => (*work_charged).max(1),
    }
}

pub(super) fn resident_semantic_root_word(
    seed_roots: &[ExecutionWord; 2],
    semantic_roots: &[ExecutionWord],
    source_role: usize,
) -> Result<ExecutionWord, PreparedMapUpdateSemanticPlanRejection> {
    if let Some(word) = seed_roots.get(source_role) {
        return Ok(*word);
    }
    let semantic_ordinal = source_role
        .checked_sub(seed_roots.len())
        .ok_or(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)?;
    semantic_roots
        .get(semantic_ordinal)
        .copied()
        .ok_or(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)
}

impl PreparedResidentMapSnapshotEntry {
    /// Return the immutable Store checkpoint for a base entry.
    #[must_use]
    pub const fn base_checkpoint(self) -> Option<RegionSetPersistentMapSnapshotCheckpoint> {
        match self.checkpoint {
            Some(PreparedMapUpdateHybridEntryCheckpoint::Base(inner)) => {
                Some(RegionSetPersistentMapSnapshotCheckpoint { inner })
            }
            Some(PreparedMapUpdateHybridEntryCheckpoint::Overlay(_)) | None => None,
        }
    }

    /// Return an inventoried key role when this is a resident entry.
    #[must_use]
    pub const fn key_role(self) -> Option<usize> {
        self.key_role
    }

    /// Return an inventoried value role when this is a resident entry.
    #[must_use]
    pub const fn value_role(self) -> Option<usize> {
        self.value_role
    }
}

impl PreparedResidentScalarSnapshotBatch {
    /// Number of planned scalar entries, bounded by the caller's request.
    #[must_use]
    pub fn len(&self) -> usize {
        self.limit
    }

    /// A batch always contains at least its first planned entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.limit == 0
    }
}

impl PreparedMapUpdateHybridVersion {
    pub(super) fn new(descriptor: &HamtDescriptor) -> Result<Self, PersistentMapRejection> {
        let base_len = descriptor.store.len();
        let overlay_len = descriptor.origins.len();
        let logical_len = base_len
            .checked_add(overlay_len)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        let overlay = match &descriptor.semantic {
            HamtSemanticAuthority::Detached { .. } if descriptor.origins.is_empty() => {
                PreparedMapUpdateHybridOverlayVersion::Detached
            }
            HamtSemanticAuthority::Hybrid { .. } if descriptor.origins.lineage.is_some() => {
                PreparedMapUpdateHybridOverlayVersion::Hybrid {
                    origins: Arc::downgrade(&descriptor.origins),
                    lineage: Arc::downgrade(descriptor.origins.lineage.as_ref().ok_or(
                        PersistentMapRejection::InvalidHamtInvariant {
                            message: "Hybrid origin overlay lacks a logical lineage",
                        },
                    )?),
                }
            }
            _ => {
                return Err(PersistentMapRejection::InvalidHamtInvariant {
                    message: "map schedule semantic authority does not match its overlay",
                });
            }
        };
        Ok(Self {
            store: Arc::downgrade(&descriptor.store),
            plan: Arc::downgrade(descriptor.semantic_plan()),
            overlay,
            base_len,
            overlay_len,
            logical_len,
        })
    }

    pub(super) fn matches(&self, descriptor: &HamtDescriptor) -> bool {
        let Some(logical_len) = descriptor.store.len().checked_add(descriptor.origins.len()) else {
            return false;
        };
        self.matches_logical_descriptor(descriptor, logical_len)
            && match &self.overlay {
                PreparedMapUpdateHybridOverlayVersion::Detached => descriptor.origins.is_empty(),
                PreparedMapUpdateHybridOverlayVersion::Hybrid { origins, .. } => {
                    std::ptr::eq(origins.as_ptr(), Arc::as_ptr(&descriptor.origins))
                }
            }
    }

    pub(super) fn matches_logical_after_collection(&self, descriptor: &HamtDescriptor) -> bool {
        let Some(logical_len) = descriptor.store.len().checked_add(descriptor.origins.len()) else {
            return false;
        };
        self.matches_logical_descriptor(descriptor, logical_len)
    }

    fn matches_logical_descriptor(&self, descriptor: &HamtDescriptor, logical_len: usize) -> bool {
        let overlay_matches = match (&self.overlay, &descriptor.semantic) {
            (
                PreparedMapUpdateHybridOverlayVersion::Detached,
                HamtSemanticAuthority::Detached { .. },
            ) => descriptor.origins.is_empty(),
            (
                PreparedMapUpdateHybridOverlayVersion::Hybrid { lineage, .. },
                HamtSemanticAuthority::Hybrid { .. },
            ) => descriptor
                .origins
                .lineage
                .as_ref()
                .is_some_and(|current| std::ptr::eq(lineage.as_ptr(), Arc::as_ptr(current))),
            _ => false,
        };
        std::ptr::eq(self.store.as_ptr(), Arc::as_ptr(&descriptor.store))
            && std::ptr::eq(self.plan.as_ptr(), Arc::as_ptr(descriptor.semantic_plan()))
            && overlay_matches
            && self.base_len == descriptor.store.len()
            && self.overlay_len == descriptor.origins.len()
            && self.logical_len == logical_len
    }

    fn same_action_receipt(&self, other: &Self) -> bool {
        let overlay_matches = match (&self.overlay, &other.overlay) {
            (
                PreparedMapUpdateHybridOverlayVersion::Detached,
                PreparedMapUpdateHybridOverlayVersion::Detached,
            ) => true,
            (
                PreparedMapUpdateHybridOverlayVersion::Hybrid { lineage: left, .. },
                PreparedMapUpdateHybridOverlayVersion::Hybrid { lineage: right, .. },
            ) => left.ptr_eq(right),
            _ => false,
        };
        self.store.ptr_eq(&other.store)
            && self.plan.ptr_eq(&other.plan)
            && overlay_matches
            && self.base_len == other.base_len
            && self.overlay_len == other.overlay_len
            && self.logical_len == other.logical_len
    }

    fn rebind_after_collection(
        &mut self,
        descriptor: &HamtDescriptor,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if !self.matches_logical_after_collection(descriptor) {
            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
        }
        match &mut self.overlay {
            PreparedMapUpdateHybridOverlayVersion::Detached => {}
            PreparedMapUpdateHybridOverlayVersion::Hybrid { origins, .. } => {
                *origins = Arc::downgrade(&descriptor.origins);
            }
        }
        Ok(())
    }
}

impl PreparedMapUpdateFlatSnapshotEntry {
    fn role_mut(&mut self, side: PreparedMapUpdateHybridEntrySide) -> &mut Option<usize> {
        match side {
            PreparedMapUpdateHybridEntrySide::Key => &mut self.key_role,
            PreparedMapUpdateHybridEntrySide::Value => &mut self.value_role,
        }
    }

    const fn is_ready(self, role: RegionSetPersistentMapSnapshotRole) -> bool {
        match role {
            RegionSetPersistentMapSnapshotRole::Association => {
                self.key_role.is_some() && self.value_role.is_some()
            }
            RegionSetPersistentMapSnapshotRole::Key => self.key_role.is_some(),
            RegionSetPersistentMapSnapshotRole::Value => self.value_role.is_some(),
        }
    }
}

struct ResidentMapCanonicalSort;
impl ResidentMapCanonicalSort {
    fn next_heap_compare(
        phase: &mut ResidentMapSchedulePhase,
        permutation: &mut [usize],
    ) -> Result<Option<ResidentMapHeapCompare>, PreparedMapUpdateSemanticPlanRejection> {
        loop {
            let mut sort = match core::mem::replace(phase, ResidentMapSchedulePhase::Ready) {
                ResidentMapSchedulePhase::Sort(sort) => sort,
                previous => {
                    *phase = previous;
                    return Ok(None);
                }
            };
            if let Some(compare) = sort.compare {
                *phase = ResidentMapSchedulePhase::Sort(sort);
                return Ok(Some(compare));
            }
            if let Some(mut sift) = sort.sift {
                let left = sift
                    .root
                    .checked_mul(2)
                    .and_then(|index| index.checked_add(1))
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                if left >= sift.end {
                    sort.sift = None;
                    *phase = ResidentMapSchedulePhase::Sort(sort);
                    continue;
                }
                if let Some(child) = sift.selected_child {
                    sort.compare = Some(ResidentMapHeapCompare::CompareParent {
                        child,
                        root: sift.root,
                        end: sift.end,
                    });
                } else {
                    let right = left
                        .checked_add(1)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                    if right < sift.end {
                        sort.compare = Some(ResidentMapHeapCompare::ChooseChild {
                            left,
                            right,
                            root: sift.root,
                            end: sift.end,
                        });
                    } else {
                        sift.selected_child = Some(left);
                        sort.sift = Some(sift);
                    }
                }
                let compare = sort.compare;
                *phase = ResidentMapSchedulePhase::Sort(sort);
                if compare.is_some() {
                    return Ok(compare);
                }
                continue;
            }
            match sort.phase {
                ResidentMapHeapSortPhase::Build => {
                    if sort.next_parent != 0 {
                        sort.next_parent -= 1;
                        sort.sift = Some(ResidentMapHeapSift {
                            root: sort.next_parent,
                            end: sort.end,
                            selected_child: None,
                        });
                    } else {
                        sort.phase = ResidentMapHeapSortPhase::Extract;
                        sort.end = permutation.len();
                    }
                }
                ResidentMapHeapSortPhase::Extract => {
                    if sort.end <= 1 {
                        return Ok(None);
                    }
                    sort.end -= 1;
                    permutation.swap(0, sort.end);
                    sort.sift = Some(ResidentMapHeapSift {
                        root: 0,
                        end: sort.end,
                        selected_child: None,
                    });
                }
            }
            *phase = ResidentMapSchedulePhase::Sort(sort);
        }
    }

    fn finish_heap_compare(
        phase: &mut ResidentMapSchedulePhase,
        permutation: &mut [usize],
        order: Ordering,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        let mut sort = match core::mem::replace(phase, ResidentMapSchedulePhase::Ready) {
            ResidentMapSchedulePhase::Sort(sort) => sort,
            previous => {
                *phase = previous;
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
        };
        let compare = sort
            .compare
            .take()
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        match compare {
            ResidentMapHeapCompare::ChooseChild {
                left,
                right,
                root,
                end,
            } => {
                let sift = sort
                    .sift
                    .as_mut()
                    .filter(|sift| sift.root == root && sift.end == end)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                sift.selected_child = Some(if order == Ordering::Greater {
                    left
                } else {
                    right
                });
            }
            ResidentMapHeapCompare::CompareParent { child, root, end } => {
                let sift = sort
                    .sift
                    .as_mut()
                    .filter(|sift| {
                        sift.root == root && sift.end == end && sift.selected_child == Some(child)
                    })
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                if order == Ordering::Greater {
                    permutation.swap(root, child);
                    sift.root = child;
                    sift.selected_child = None;
                } else {
                    sort.sift = None;
                }
            }
        }
        *phase = ResidentMapSchedulePhase::Sort(sort);
        Ok(())
    }
}

impl PreparedMapUpdateDirectHamtSnapshot {
    fn next_heap_compare(
        &mut self,
    ) -> Result<Option<ResidentMapHeapCompare>, PreparedMapUpdateSemanticPlanRejection> {
        ResidentMapCanonicalSort::next_heap_compare(&mut self.phase, &mut self.permutation)
    }
    fn finish_heap_compare(
        &mut self,
        order: Ordering,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        ResidentMapCanonicalSort::finish_heap_compare(&mut self.phase, &mut self.permutation, order)
    }
    fn ordered_entry(&self, index: usize) -> Option<&PreparedMapUpdateDirectHamtSnapshotEntry> {
        self.entries.get(*self.permutation.get(index)?)
    }
}

impl PreparedMapUpdateHybridScheduleState {
    pub(super) const fn entries_are_projectable(self) -> bool {
        matches!(
            self,
            Self::Order | Self::ReadyOrdered | Self::ReadyUnordered
        )
    }
}

impl core::fmt::Debug for PreparedMapUpdateResidentSemanticRootNeed {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PreparedMapUpdateResidentSemanticRootNeed")
            .field("update_generation", &self.update_generation)
            .field("source_role", &self.source_role)
            .field(
                "locus",
                &match self.locus {
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate {
                        candidate,
                        ..
                    } => ("direct-hamt-candidate", candidate),
                    PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate {
                        candidate,
                        ..
                    } => ("overlay", candidate),
                    PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                        parent_role,
                        field,
                        ..
                    } => ("object-field", parent_role.saturating_add(field)),
                    PreparedMapUpdateResidentSemanticRootLocus::HybridEntry {
                        parent_role,
                        pair,
                        ..
                    } => ("hybrid-entry", parent_role.saturating_add(pair)),
                    PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry {
                        parent_role,
                        pair,
                        ..
                    } => ("snapshot-entry", parent_role.saturating_add(pair)),
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                        parent_role,
                        pair,
                        ..
                    } => (
                        "direct-hamt-snapshot-entry",
                        parent_role.saturating_add(pair),
                    ),
                    PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry {
                        parent_role,
                        pair,
                        ..
                    } => ("flat-snapshot-entry", parent_role.saturating_add(pair)),
                    PreparedMapUpdateResidentSemanticRootLocus::FlatEntry {
                        parent_role,
                        pair,
                        ..
                    } => ("flat-entry", parent_role.saturating_add(pair)),
                },
            )
            .finish_non_exhaustive()
    }
}

impl PreparedMapUpdateResidentSemanticRootNeed {
    /// Return the category-local role whose current word owns this child.
    #[must_use]
    pub const fn source_role(&self) -> usize {
        self.source_role
    }

    /// Report whether this need initializes the retained overlay candidate.
    #[must_use]
    pub const fn is_overlay_candidate(&self) -> bool {
        matches!(
            self.locus,
            PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate { .. }
        )
    }

    /// Return the physical Flat key ordinal for a point-order candidate.
    #[must_use]
    pub const fn flat_point_candidate(&self) -> Option<usize> {
        match self.locus {
            PreparedMapUpdateResidentSemanticRootLocus::FlatEntry { pair, .. } => Some(pair),
            _ => None,
        }
    }

    pub(super) fn matches(&self, other: &Self) -> bool {
        self.update_generation == other.update_generation
            && self.source_role == other.source_role
            && match (&self.locus, &other.locus) {
                (
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate {
                        receipt: left_receipt,
                        candidate: left_candidate,
                    },
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate {
                        receipt: right_receipt,
                        candidate: right_candidate,
                    },
                ) => left_receipt == right_receipt && left_candidate == right_candidate,
                (
                    PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate {
                        hash: left_hash,
                        candidate: left_candidate,
                        base_candidate_count: left_base_count,
                        base_depth: left_base_depth,
                        overlay_candidate_count: left_overlay_count,
                        overlay_depth: left_overlay_depth,
                        plan: left_plan,
                        store: left_store,
                    },
                    PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate {
                        hash: right_hash,
                        candidate: right_candidate,
                        base_candidate_count: right_base_count,
                        base_depth: right_base_depth,
                        overlay_candidate_count: right_overlay_count,
                        overlay_depth: right_overlay_depth,
                        plan: right_plan,
                        store: right_store,
                    },
                ) => {
                    left_hash == right_hash
                        && left_candidate == right_candidate
                        && left_base_count == right_base_count
                        && left_base_depth == right_base_depth
                        && left_overlay_count == right_overlay_count
                        && left_overlay_depth == right_overlay_depth
                        && left_plan.ptr_eq(right_plan)
                        && left_store.ptr_eq(right_store)
                }
                (
                    PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                        parent_role: left_parent,
                        field: left_field,
                        loader_order: left_loader_order,
                        map_checkpoint: left_checkpoint,
                        task: left_task,
                        target: left_target,
                    },
                    PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                        parent_role: right_parent,
                        field: right_field,
                        loader_order: right_loader_order,
                        map_checkpoint: right_checkpoint,
                        task: right_task,
                        target: right_target,
                    },
                ) => {
                    left_parent == right_parent
                        && left_field == right_field
                        && left_loader_order == right_loader_order
                        && left_checkpoint == right_checkpoint
                        && left_task == right_task
                        && left_target == right_target
                }
                (
                    PreparedMapUpdateResidentSemanticRootLocus::HybridEntry {
                        field: left_field,
                        parent_role: left_parent,
                        pair: left_pair,
                        pair_count: left_count,
                        side: left_side,
                        checkpoint: left_checkpoint,
                        version: left_version,
                        task: left_task,
                        target: left_target,
                    },
                    PreparedMapUpdateResidentSemanticRootLocus::HybridEntry {
                        field: right_field,
                        parent_role: right_parent,
                        pair: right_pair,
                        pair_count: right_count,
                        side: right_side,
                        checkpoint: right_checkpoint,
                        version: right_version,
                        task: right_task,
                        target: right_target,
                    },
                ) => {
                    left_field == right_field
                        && left_parent == right_parent
                        && left_pair == right_pair
                        && left_count == right_count
                        && left_side == right_side
                        && left_checkpoint == right_checkpoint
                        && left_version.store.ptr_eq(&right_version.store)
                        && left_version.plan.ptr_eq(&right_version.plan)
                        && left_version.same_action_receipt(right_version)
                        && left_task == right_task
                        && left_target == right_target
                }
                (
                    PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry {
                        parent_role: left_parent,
                        pair: left_pair,
                        pair_count: left_count,
                        side: left_side,
                        checkpoint: left_checkpoint,
                        version: left_version,
                    },
                    PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry {
                        parent_role: right_parent,
                        pair: right_pair,
                        pair_count: right_count,
                        side: right_side,
                        checkpoint: right_checkpoint,
                        version: right_version,
                    },
                ) => {
                    left_parent == right_parent
                        && left_pair == right_pair
                        && left_count == right_count
                        && left_side == right_side
                        && left_checkpoint == right_checkpoint
                        && left_version.same_action_receipt(right_version)
                }
                (
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                        parent_role: left_parent,
                        pair: left_pair,
                        pair_count: left_count,
                        order: left_order,
                        checkpoint: left_checkpoint,
                        side: left_side,
                    },
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                        parent_role: right_parent,
                        pair: right_pair,
                        pair_count: right_count,
                        order: right_order,
                        checkpoint: right_checkpoint,
                        side: right_side,
                    },
                ) => {
                    left_parent == right_parent
                        && left_pair == right_pair
                        && left_count == right_count
                        && left_order == right_order
                        && left_checkpoint == right_checkpoint
                        && left_side == right_side
                }
                (
                    PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry {
                        parent_role: left_parent,
                        pair: left_pair,
                        pair_count: left_count,
                        order: left_order,
                        side: left_side,
                    },
                    PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry {
                        parent_role: right_parent,
                        pair: right_pair,
                        pair_count: right_count,
                        order: right_order,
                        side: right_side,
                    },
                ) => {
                    left_parent == right_parent
                        && left_pair == right_pair
                        && left_count == right_count
                        && left_order == right_order
                        && left_side == right_side
                }
                (
                    PreparedMapUpdateResidentSemanticRootLocus::FlatEntry {
                        parent_role: left_parent,
                        pair: left_pair,
                        pair_count: left_count,
                    },
                    PreparedMapUpdateResidentSemanticRootLocus::FlatEntry {
                        parent_role: right_parent,
                        pair: right_pair,
                        pair_count: right_count,
                    },
                ) => {
                    left_parent == right_parent
                        && left_pair == right_pair
                        && left_count == right_count
                }
                _ => false,
            }
    }
}

impl PreparedMapUpdateCandidateSemanticWorkspace {
    /// Create empty candidate semantic authority without allocating.
    pub fn new() -> Self {
        Self {
            receipt_update_generation: None,
            routed_lookup: None,
            receipt_source: None,
            receipt_pair: None,
            receipt_plan: Weak::new(),
            receipt_store: Weak::new(),
            route_hash: None,
            route_base_candidate_count: None,
            route_base_depth: None,
            route_overlay_candidate_count: None,
            route_overlay_depth: None,
            candidate: None,
            pending_resident_root: None,
            pending_resident_role: None,
            pending_resident_root_after_pair: None,
            pending_resident_role_after_pair: None,
            resident_publication: None,
            resident_identities: HashMap::new(),
            resident_roles: Vec::new(),
            pending_resident_identity_capacity: false,
            flat_snapshot_entry: None,
            pending_direct_hamt_snapshot: None,
            map_schedules: Vec::new(),
            cancellation_bindings: Vec::new(),
            map_schedule_indices: HashMap::new(),
            pending_hybrid_schedule: None,
            pending_binding_parent_role: None,
            pending_binding_task_target: None,
            pending_root_binding: None,
            pending_binding_need: None,
            bindings: PersistentSemanticPlanBindingSession::new(),
            semantic: PreparedLexicalSemanticWorkspace::new(),
        }
    }

    /// Return the input-role prefix retained after a routed phase completes.
    ///
    /// Hash and rejected-candidate completion clear every comparison task,
    /// identity and schedule before exposing this prefix. The upper holder
    /// must truncate only its appended semantic suffix before advancing again.
    /// Original input roles, including candidate aliases, remain in the prefix.
    #[doc(hidden)]
    #[must_use]
    pub fn routed_lookup_retained_root_prefix(&self) -> Option<usize> {
        let query = self.routed_lookup.as_ref()?;
        match (&query.source, query.stage) {
            (
                PreparedRoutedMapLookupSource::Direct { root_prefix, .. },
                PreparedRoutedMapLookupStage::RetireRoots { .. },
            ) => Some(*root_prefix),
            _ => None,
        }
    }

    /// Drop every logical route receipt and strong semantic owner.
    pub fn clear(&mut self) {
        self.routed_lookup = None;
        self.receipt_update_generation = None;
        self.receipt_source = None;
        self.receipt_pair = None;
        self.receipt_plan = Weak::new();
        self.receipt_store = Weak::new();
        self.route_hash = None;
        self.route_base_candidate_count = None;
        self.route_base_depth = None;
        self.route_overlay_candidate_count = None;
        self.route_overlay_depth = None;
        self.candidate = None;
        self.pending_resident_root = None;
        self.pending_resident_role = None;
        self.pending_resident_root_after_pair = None;
        self.pending_resident_role_after_pair = None;
        self.resident_publication = None;
        self.resident_identities.clear();
        self.resident_roles.clear();
        self.pending_resident_identity_capacity = false;
        self.flat_snapshot_entry = None;
        self.pending_direct_hamt_snapshot = None;
        self.map_schedules.clear();
        self.map_schedule_indices.clear();
        self.pending_hybrid_schedule = None;
        self.pending_binding_parent_role = None;
        self.pending_binding_task_target = None;
        self.pending_root_binding = None;
        self.pending_binding_need = None;
        self.bindings.clear();
        self.semantic.finish_instruction_barrier();
    }

    /// Report whether no candidate route, binding, or semantic task remains.
    #[must_use]
    pub fn is_clear(&self) -> bool {
        self.routed_lookup.is_none()
            && self.receipt_update_generation.is_none()
            && self.receipt_source.is_none()
            && self.receipt_pair.is_none()
            && self.receipt_plan.strong_count() == 0
            && self.receipt_store.strong_count() == 0
            && self.route_hash.is_none()
            && self.route_base_candidate_count.is_none()
            && self.route_base_depth.is_none()
            && self.route_overlay_candidate_count.is_none()
            && self.route_overlay_depth.is_none()
            && self.candidate.is_none()
            && self.pending_resident_root.is_none()
            && self.pending_resident_role.is_none()
            && self.pending_resident_root_after_pair.is_none()
            && self.pending_resident_role_after_pair.is_none()
            && self.resident_publication.is_none()
            && self.resident_identities.is_empty()
            && self.resident_roles.is_empty()
            && !self.pending_resident_identity_capacity
            && self.flat_snapshot_entry.is_none()
            && self.pending_direct_hamt_snapshot.is_none()
            && self.map_schedules.is_empty()
            && self.map_schedule_indices.is_empty()
            && self.pending_hybrid_schedule.is_none()
            && self.pending_binding_parent_role.is_none()
            && self.pending_binding_task_target.is_none()
            && self.pending_root_binding.is_none()
            && self.pending_binding_need.is_none()
            && self.bindings.is_empty()
            && self.semantic.is_clear()
    }

    pub(super) fn clear_candidate_state(&mut self) {
        self.candidate = None;
        self.pending_resident_root = None;
        self.pending_resident_role = None;
        self.pending_resident_root_after_pair = None;
        self.pending_resident_role_after_pair = None;
        self.resident_publication = None;
        self.resident_identities.clear();
        self.resident_roles.clear();
        self.pending_resident_identity_capacity = false;
        self.flat_snapshot_entry = None;
        self.pending_direct_hamt_snapshot = None;
        self.map_schedules.clear();
        self.map_schedule_indices.clear();
        self.pending_hybrid_schedule = None;
        self.pending_binding_parent_role = None;
        self.pending_binding_task_target = None;
        self.pending_root_binding = None;
        self.pending_binding_need = None;
        self.bindings.clear();
        self.semantic.clear();
    }

    fn semantic_for_target(
        &self,
        target: PreparedMapUpdateSemanticTaskTarget,
    ) -> Option<&PreparedLexicalSemanticWorkspace> {
        match target {
            PreparedMapUpdateSemanticTaskTarget::Main => Some(&self.semantic),
            PreparedMapUpdateSemanticTaskTarget::Snapshot => None,
            PreparedMapUpdateSemanticTaskTarget::DirectHamtOrder(parent_role) => self
                .direct_schedule(parent_role)
                .map(|schedule| &schedule.order_semantic),
            PreparedMapUpdateSemanticTaskTarget::HybridOrder(parent_role) => self
                .map_schedule_indices
                .get(&parent_role)
                .and_then(|index| self.map_schedules.get(*index))
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
                .filter(|schedule| {
                    schedule.parent_role == parent_role
                        && schedule.mode == PreparedMapUpdateHybridScheduleMode::Ordered
                })
                .map(|schedule| &schedule.order_semantic),
        }
    }

    fn semantic_for_target_mut(
        &mut self,
        target: PreparedMapUpdateSemanticTaskTarget,
    ) -> Option<&mut PreparedLexicalSemanticWorkspace> {
        match target {
            PreparedMapUpdateSemanticTaskTarget::Main => Some(&mut self.semantic),
            PreparedMapUpdateSemanticTaskTarget::Snapshot => None,
            PreparedMapUpdateSemanticTaskTarget::DirectHamtOrder(parent_role) => self
                .direct_schedule_mut(parent_role)
                .map(|schedule| &mut schedule.order_semantic),
            PreparedMapUpdateSemanticTaskTarget::HybridOrder(parent_role) => {
                let index = self.map_schedule_indices.get(&parent_role).copied()?;
                self.map_schedules
                    .get_mut(index)
                    .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                    .filter(|schedule| {
                        schedule.parent_role == parent_role
                            && schedule.mode == PreparedMapUpdateHybridScheduleMode::Ordered
                    })
                    .map(|schedule| &mut schedule.order_semantic)
            }
        }
    }

    /// Reserve only the exact owner family named by the unchanged need.
    ///
    /// # Errors
    ///
    /// Returns a rejection if the pending binding family or need is invalid,
    /// or its exact owner storage cannot be reserved.
    pub fn try_reserve_pending_binding_capacity(
        &mut self,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        let session = match self.pending_binding_parent_role {
            Some(role) => {
                let index = self
                    .map_schedule_indices
                    .get(&role)
                    .copied()
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                &mut self
                    .map_schedules
                    .get_mut(index)
                    .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                    .filter(|schedule| schedule.parent_role == role)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                    .bindings
            }
            None => &mut self.bindings,
        };
        match (self.pending_root_binding, self.pending_binding_need) {
            (Some(family), None) => session
                .try_reserve_family(family)
                .map_err(map_map_update_plan_rejection),
            (None, Some(need)) => session
                .try_reserve_for_need(need)
                .map_err(map_map_update_plan_rejection),
            (None, None) | (Some(_), Some(_)) => {
                Err(PreparedMapUpdateSemanticPlanRejection::Candidate)
            }
        }
    }

    /// Reserve the exact pair-task high water requested by the unchanged task.
    ///
    /// # Errors
    ///
    /// Returns `Candidate` unless exactly one pair task is pending, or
    /// `Allocation` if that task's storage cannot be reserved.
    pub fn try_reserve_pending_pair_capacity(
        &mut self,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        let main_pending = self.semantic.pending_pair_capacity().is_some();
        let mut ordered_pending = None;
        for (index, schedule) in self.map_schedules.iter().enumerate() {
            if schedule.order_semantic().pending_pair_capacity().is_some()
                && ordered_pending.replace(index).is_some()
            {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
        }
        match (main_pending, ordered_pending) {
            (true, None) => self
                .semantic
                .try_reserve_pending_pair_capacity()
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation),
            (false, Some(index)) => self
                .map_schedules
                .get_mut(index)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                .order_semantic_mut()
                .try_reserve_pending_pair_capacity()
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation),
            _ => Err(PreparedMapUpdateSemanticPlanRejection::Candidate),
        }
    }

    /// Reserve the exact hash-task high water requested by the unchanged task.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if the pending hash task's storage cannot be
    /// reserved.
    pub fn try_reserve_pending_hash_capacity(
        &mut self,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        self.semantic
            .try_reserve_pending_hash_capacity()
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)
    }

    /// Reserve one canonical resident identity without retaining an owner.
    ///
    /// # Errors
    ///
    /// Returns `Candidate` if no identity reservation is pending, or
    /// `Allocation` if identity or role storage cannot be reserved.
    pub fn try_reserve_pending_resident_identity_capacity(
        &mut self,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if !self.pending_resident_identity_capacity {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        self.resident_identities
            .try_reserve(1)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        self.resident_roles
            .try_reserve(1)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        self.pending_resident_identity_capacity = false;
        Ok(())
    }

    /// Reserve pending source-free storage for a map snapshot or Hybrid.
    ///
    /// # Errors
    ///
    /// Returns `Candidate` if no capacity request is pending or its storage is
    /// already bound, or `Allocation` if the requested storage cannot grow.
    pub fn try_reserve_pending_hybrid_schedule_capacity(
        &mut self,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if let Some(request) = self.pending_direct_hamt_snapshot {
            if self.pending_hybrid_schedule.is_some() {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            if self.direct_schedule(request.parent_role).is_none() {
                self.map_schedules
                    .try_reserve(1)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
                self.map_schedule_indices
                    .try_reserve(1)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
            }
            if self
                .direct_snapshot(request.parent_role, request.order)
                .is_none()
            {
                self.install_direct_snapshot_no_growth(request)?;
            } else if request.order == PreparedResidentMapSnapshotOrder::Representation
                || self
                    .direct_snapshot(request.parent_role, request.order)
                    .is_some_and(|snapshot| {
                        snapshot.entries.capacity() >= request.pair_count
                            && snapshot.permutation.capacity() >= request.pair_count
                    })
            {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            let snapshot = self
                .direct_snapshot_mut(request.parent_role, request.order)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            if request.order == PreparedResidentMapSnapshotOrder::ExactKey {
                snapshot
                    .permutation
                    .try_reserve_exact(
                        request
                            .pair_count
                            .saturating_sub(snapshot.permutation.len()),
                    )
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
                snapshot
                    .entries
                    .try_reserve_exact(request.pair_count.saturating_sub(snapshot.entries.len()))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
            }
            return Ok(());
        }
        let pending = self
            .pending_hybrid_schedule
            .as_ref()
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        if self.map_schedule_indices.contains_key(&pending.parent_role) {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        if self.map_schedules.len() == self.map_schedules.capacity() {
            self.map_schedules
                .try_reserve(1)
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        }
        if self.map_schedule_indices.len() == self.map_schedule_indices.capacity() {
            self.map_schedule_indices
                .try_reserve(1)
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        }
        // Pair source-only retirement capacity before publishing a schedule.
        self.cancellation_bindings
            .try_reserve(self.map_schedules.len() + 1)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(pending.version.logical_len)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        let mut permutation = Vec::new();
        permutation
            .try_reserve_exact(pending.version.logical_len)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        let pending = self
            .pending_hybrid_schedule
            .take()
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        let index = self.map_schedules.len();
        self.map_schedules
            .push(PreparedMapUpdateResidentMapScheduleIn::Hybrid(
                PreparedMapUpdateHybridSchedule {
                    parent_role: pending.parent_role,
                    requester: pending.requester,
                    version: pending.version,
                    permutation,
                    order_phase: ResidentMapSchedulePhase::Discover,
                    entries,
                    state: PreparedMapUpdateHybridScheduleState::DiscoverBase(
                        PersistentMapSnapshotCheckpoint::Initial,
                    ),
                    mode: pending.mode,
                    bindings: PersistentSemanticPlanBindingSession::new(),
                    order_semantic: PreparedLexicalSemanticWorkspace::new(),
                },
            ));
        if self
            .map_schedule_indices
            .insert(pending.parent_role, index)
            .is_some()
        {
            unreachable!("a preflighted Hybrid schedule role is unique");
        }
        Ok(())
    }

    fn resident_identity_has_spare(&mut self) -> bool {
        let has_spare = self.resident_identities.len() < self.resident_identities.capacity()
            && self.resident_roles.len() < self.resident_roles.capacity();
        self.pending_resident_identity_capacity = !has_spare;
        has_spare
    }

    fn resident_identity_has_spare_for(&self, additional: usize) -> bool {
        self.resident_identities
            .len()
            .checked_add(additional)
            .is_some_and(|required| required <= self.resident_identities.capacity())
            && self
                .resident_roles
                .len()
                .checked_add(additional)
                .is_some_and(|required| required <= self.resident_roles.capacity())
    }

    pub(super) fn advance_pending_resident_role_after_pair(&mut self) {
        self.pending_resident_root = self.pending_resident_root_after_pair.take();
        self.pending_resident_role = self.pending_resident_role_after_pair.take();
    }

    pub(super) fn live_object_for_role(
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        role: usize,
    ) -> Result<Option<LiveSemanticObject>, PreparedMapUpdateSemanticPlanRejection> {
        Self::live_object_for_role_with_open_source(owner, roots, role, &mut None)
    }

    fn live_object_for_role_with_open_source<'owner>(
        owner: &'owner RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        role: usize,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Result<Option<LiveSemanticObject>, PreparedMapUpdateSemanticPlanRejection> {
        let word = roots
            .word(role)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)?;
        // A Hybrid map is already an exact published descriptor object.
        // Qualify its targeted authority directly rather than projecting the
        // same object again through the generic semantic view.
        if let Some((reference, descriptor)) =
            owner.map_update_hamt_descriptor_with_open_source(word, open_source)
            && matches!(&descriptor.semantic, HamtSemanticAuthority::Hybrid { .. })
        {
            return Ok(Some(LiveSemanticObject::Resident(
                LiveResidentSemanticObject::Descriptor(reference),
            )));
        }
        if qualified_immediate_term_class(owner, word, open_source.as_ref())
            .map_err(map_map_update_plan_rejection)?
            .is_some()
        {
            return Ok(None);
        }
        if let Some((reference, map)) =
            owner.map_update_flat_descriptor_with_open_source(word, open_source)
        {
            // The targeted projection qualifies this owner's live header and
            // exact descriptor. Its marker is the same semantic source marker.
            owner
                .live_header()
                .map_err(|_| {
                    map_map_update_plan_rejection(PersistentMapRejection::InvalidFragmentProjection)
                })?
                .marker
                .validate_domain_liveness()
                .map_err(|_| {
                    map_map_update_plan_rejection(PersistentMapRejection::InvalidFragmentProjection)
                })?;
            if map.order != FlatMapPhysicalOrder::CanonicalAtBuild {
                return Err(map_map_update_plan_rejection(
                    PersistentMapRejection::SemanticContract {
                        message: "live resident flat map is not canonical at build",
                    },
                ));
            }
            return Ok(Some(LiveSemanticObject::Resident(
                LiveResidentSemanticObject::Descriptor(reference),
            )));
        }
        if let Ok(DecodedExecutionWord::Direct(reference)) = word.decode() {
            if open_source.is_none() {
                *open_source = Some(LiveB5Source::open_region_set_detach(owner).map_err(|_| {
                    map_map_update_plan_rejection(PersistentMapRejection::InvalidFragmentProjection)
                })?);
            }
            let source = open_source
                .as_ref()
                .expect("the Direct role opened its reader");
            source.ensure_domain_live().map_err(|_| {
                map_map_update_plan_rejection(PersistentMapRejection::InvalidFragmentProjection)
            })?;
            let (space, start, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| {
                    map_map_update_plan_rejection(PersistentMapRejection::InvalidFragmentProjection)
                })?;
            let is_object = match kind {
                DirectKind::Cons => true,
                DirectKind::Boxed => {
                    LiveRegionSemanticSource::direct_header(source, space, start)
                        .map_err(map_map_update_plan_rejection)?
                        .kind()
                        == ObjectKind::Tuple
                }
            };
            if is_object {
                return Ok(Some(LiveSemanticObject::Resident(
                    LiveResidentSemanticObject::Direct { space, start },
                )));
            }
        }
        let source = match open_source.as_ref() {
            Some(source) => LiveRegionSemanticSource::from_open_source(owner, source, word),
            None => LiveRegionSemanticSource::new(owner, word),
        }
        .map_err(map_map_update_plan_rejection)?;
        source
            .root_value()
            .map(|value| match value {
                SemanticValue::Scalar(_) => None,
                SemanticValue::Object(object) => Some(object),
            })
            .map_err(map_map_update_plan_rejection)
    }

    fn refresh_hybrid_schedule_after_collection(
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        schedule: &mut PreparedMapUpdateHybridSchedule,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        let descriptor = roots
            .word(schedule.parent_role)
            .and_then(|word| owner.map_update_hamt_descriptor(word))
            .filter(|descriptor| {
                schedule
                    .version
                    .matches_logical_after_collection(descriptor)
            })
            .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
        match schedule.state {
            PreparedMapUpdateHybridScheduleState::DiscoverBase(_) => {
                if schedule.entries.len() > schedule.version.base_len {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                }
            }
            PreparedMapUpdateHybridScheduleState::DiscoverOverlay { next, visited } => {
                let expected_entries = schedule
                    .version
                    .base_len
                    .checked_add(visited)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                if schedule.entries.len() != expected_entries
                    || visited > schedule.version.overlay_len
                    || visited == schedule.version.overlay_len && next.is_some()
                    || visited > 0 && visited < schedule.version.overlay_len && next.is_none()
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                }
            }
            PreparedMapUpdateHybridScheduleState::Order => {
                if schedule.entries.len() != schedule.version.logical_len
                    || schedule.permutation.len() != schedule.entries.len()
                    || schedule
                        .permutation
                        .iter()
                        .any(|pair| *pair >= schedule.entries.len())
                    || !matches!(schedule.order_phase, ResidentMapSchedulePhase::Sort(_))
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                }
            }
            PreparedMapUpdateHybridScheduleState::ReadyOrdered
            | PreparedMapUpdateHybridScheduleState::ReadyUnordered => {
                if schedule.entries.len() != schedule.version.logical_len
                    && !schedule.is_selected_iteration()
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                }
            }
        }
        schedule.version.rebind_after_collection(descriptor)
    }

    pub(super) fn refresh_resident_identities_after_collection(
        &mut self,
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        observed: &RegionRootScanIdentity,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if self.resident_identities.capacity() < self.resident_roles.len() {
            return Err(PreparedMapUpdateSemanticPlanRejection::Allocation);
        }
        self.resident_identities.clear();
        for role in self.resident_roles.iter().copied() {
            let object = Self::live_object_for_role(owner, roots, role)?
                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
            if self.resident_identities.insert(object, role).is_some() {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
        }
        if let Some(entry) = self.flat_snapshot_entry {
            let valid = roots
                .word(entry.parent_role)
                .and_then(|word| LiveRegionSemanticSource::new(owner, word).ok())
                .and_then(|source| source.flat_map_root_pair_count().ok().flatten())
                .is_some_and(|pair_count| {
                    pair_count == entry.pair_count && entry.pair < pair_count
                });
            if !valid {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
            for role in [entry.key_role, entry.value_role].into_iter().flatten() {
                if roots.word(role).is_none() {
                    return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
                }
            }
        }
        if let Some(request) = self.pending_direct_hamt_snapshot {
            let valid = roots
                .word(request.parent_role)
                .and_then(|word| LiveRegionSemanticSource::new(owner, word).ok())
                .and_then(|source| {
                    let SemanticValue::Object(object) = source.root_value().ok()? else {
                        return None;
                    };
                    source.direct_hamt_root(object).ok().flatten()
                })
                .is_some_and(|(_, pair_count)| pair_count == request.pair_count);
            if !valid {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
        }
        for schedule in self
            .map_schedules
            .iter()
            .filter_map(PreparedMapUpdateResidentMapScheduleIn::direct)
        {
            if let Some(selected) = &schedule.selected {
                let valid = roots
                    .word(schedule.parent_role)
                    .and_then(|word| LiveRegionSemanticSource::new(owner, word).ok())
                    .and_then(|source| {
                        let SemanticValue::Object(object) = source.root_value().ok()? else {
                            return None;
                        };
                        let (root, pair_count) = source.direct_hamt_root(object).ok().flatten()?;
                        if pair_count != selected.pair_count {
                            return None;
                        }
                        selected
                            .entry
                            .checkpoint
                            .pair(&source.source, root, pair_count)
                            .ok()
                    })
                    .is_some();
                if !valid {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                }
                if let Some(PreparedMapUpdateResidentSemanticRootNeed {
                    locus:
                        PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                            parent_role,
                            pair,
                            pair_count,
                            order,
                            checkpoint,
                            ..
                        },
                    ..
                }) = self.pending_resident_root.as_ref()
                    && *parent_role == schedule.parent_role
                    && (*pair != 0
                        || *pair_count != selected.pair_count
                        || *order != PreparedResidentMapSnapshotOrder::Representation
                        || *checkpoint != selected.entry.checkpoint)
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                }
                for role in [selected.entry.key_role, selected.entry.value_role]
                    .into_iter()
                    .flatten()
                {
                    if roots.word(role).is_none() {
                        return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
                    }
                }
            }
        }
        for snapshot in self
            .map_schedules
            .iter()
            .filter_map(PreparedMapUpdateResidentMapScheduleIn::direct)
            .flat_map(|schedule| schedule.physical.iter().chain(schedule.canonical.iter()))
        {
            let valid = roots
                .word(snapshot.parent_role)
                .and_then(|word| LiveRegionSemanticSource::new(owner, word).ok())
                .and_then(|source| {
                    let SemanticValue::Object(object) = source.root_value().ok()? else {
                        return None;
                    };
                    source.direct_hamt_root(object).ok().flatten()
                })
                .is_some_and(|(_, pair_count)| pair_count == snapshot.pair_count);
            if !valid {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
            match snapshot.order {
                PreparedResidentMapSnapshotOrder::Representation => {
                    if !snapshot.entries.is_empty()
                        || snapshot.discovered > snapshot.pair_count
                        || snapshot.representation_position.is_some_and(|position| {
                            position >= snapshot.pair_count || position >= snapshot.discovered
                        })
                        || snapshot.representation_position.is_some()
                            != snapshot.representation_entry.is_some()
                    {
                        return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                    }
                    if let Some(entry) = snapshot.representation_entry {
                        for role in [entry.key_role, entry.value_role].into_iter().flatten() {
                            if roots.word(role).is_none() {
                                return Err(PreparedMapUpdateSemanticPlanRejection::RoleMismatch);
                            }
                        }
                    }
                }
                PreparedResidentMapSnapshotOrder::ExactKey => {
                    let pending_key = self.pending_resident_root.as_ref().and_then(|need| {
                        match &need.locus {
                            PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                                parent_role,
                                pair,
                                pair_count,
                                order,
                                checkpoint,
                                side: PreparedMapUpdateHybridEntrySide::Key,
                            } if *parent_role == snapshot.parent_role
                                && *pair_count == snapshot.pair_count
                                && *order == snapshot.order
                                && snapshot
                                    .entries
                                    .get(*pair)
                                    .is_some_and(|entry| entry.checkpoint == *checkpoint) =>
                            {
                                Some(*pair)
                            }
                            _ => None,
                        }
                    });
                    let discovering = matches!(&snapshot.phase, ResidentMapSchedulePhase::Discover);
                    if snapshot.entries.len() != snapshot.discovered
                        || snapshot.discovered > snapshot.pair_count
                        || snapshot.entries.iter().enumerate().any(|(index, entry)| {
                            entry.key_role.map_or_else(
                                || !discovering || pending_key != Some(index),
                                |role| roots.word(role).is_none(),
                            ) || entry
                                .value_role
                                .is_some_and(|role| roots.word(role).is_none())
                        })
                        || matches!(&snapshot.phase, ResidentMapSchedulePhase::Ready)
                            && snapshot.entries.len() != snapshot.pair_count
                    {
                        return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                    }
                }
            }
            if let Some(PreparedMapUpdateResidentSemanticRootNeed {
                locus:
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                        parent_role,
                        pair,
                        pair_count,
                        order,
                        checkpoint,
                        ..
                    },
                ..
            }) = self.pending_resident_root.as_ref()
            {
                let selected = match order {
                    PreparedResidentMapSnapshotOrder::Representation => (*parent_role
                        == snapshot.parent_role
                        && *pair_count == snapshot.pair_count
                        && *order == snapshot.order)
                        .then_some(snapshot.representation_entry)
                        .flatten()
                        .filter(|entry| entry.checkpoint == *checkpoint),
                    PreparedResidentMapSnapshotOrder::ExactKey => snapshot
                        .entries
                        .get(*pair)
                        .filter(|entry| {
                            *parent_role == snapshot.parent_role
                                && *pair_count == snapshot.pair_count
                                && *order == snapshot.order
                                && entry.checkpoint == *checkpoint
                        })
                        .copied(),
                };
                if *parent_role == snapshot.parent_role
                    && *order == snapshot.order
                    && selected.is_none()
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                }
            }
        }
        for schedule in &mut self.map_schedules {
            if let Some(hybrid) = schedule.hybrid_mut() {
                Self::refresh_hybrid_schedule_after_collection(owner, roots, hybrid)?;
            }
            if let Some(operation) = schedule.order_semantic_mut().operation.as_mut() {
                operation.identity = observed.clone();
            }
        }
        if let Some(pending) = self.pending_hybrid_schedule.as_mut() {
            let descriptor = roots
                .word(pending.parent_role)
                .and_then(|word| owner.map_update_hamt_descriptor(word))
                .filter(|descriptor| pending.version.matches_logical_after_collection(descriptor))
                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
            pending.version.rebind_after_collection(descriptor)?;
        }
        if let Some(PreparedMapUpdateResidentSemanticRootNeed {
            locus:
                PreparedMapUpdateResidentSemanticRootLocus::HybridEntry {
                    parent_role,
                    pair,
                    checkpoint,
                    version,
                    ..
                }
                | PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry {
                    parent_role,
                    pair,
                    checkpoint,
                    version,
                    ..
                },
            ..
        }) = self.pending_resident_root.as_mut()
        {
            let schedule = self
                .map_schedule_indices
                .get(parent_role)
                .and_then(|index| self.map_schedules.get(*index))
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
                .filter(|schedule| {
                    schedule.parent_role == *parent_role
                        && schedule.state.entries_are_projectable()
                        && schedule.entries.get(*pair).map(|entry| entry.checkpoint)
                            == Some(*checkpoint)
                })
                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
            *version = schedule.version.clone();
        }
        self.resident_publication = Some(observed.clone());
        if let Some(operation) = self.semantic.operation.as_mut() {
            operation.identity = observed.clone();
        } else if self.resident_roles.is_empty()
            && self.routed_lookup.is_none()
            && self.flat_snapshot_entry.is_none()
            && self.pending_direct_hamt_snapshot.is_none()
            && self.map_schedules.is_empty()
            && self.pending_hybrid_schedule.is_none()
        {
            self.resident_publication = None;
        }
        if let Some(selection) = self.semantic.get_map_elements.as_mut() {
            match (&selection.identity, &selection.qualification) {
                (None, None) => {}
                (Some(_), Some(qualification)) => {
                    if self.semantic.operation.as_ref().is_some_and(|operation| {
                        !operation.qualification.matches_activated_key(qualification)
                    }) {
                        return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                    }
                    selection.identity = Some(observed.clone());
                }
                _ => return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged),
            }
        }
        Ok(())
    }

    pub(super) fn canonicalize_resident_role(
        &mut self,
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        role: usize,
    ) -> Result<PreparedResidentRoleCanonicalization, PreparedMapUpdateSemanticPlanRejection> {
        self.canonicalize_resident_role_with_open_source(owner, roots, role, &mut None)
    }

    pub(super) fn canonicalize_resident_role_with_open_source<'owner>(
        &mut self,
        owner: &'owner RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        role: usize,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Result<PreparedResidentRoleCanonicalization, PreparedMapUpdateSemanticPlanRejection> {
        // Sequential schedules are admitted after identity registration.
        // A selected entry is configured before its first source admission;
        // once registered it retains the same role and identity guard.
        let direct_source = self.direct_schedule(role).is_some_and(|schedule| {
            schedule.selected.is_none() || self.resident_roles.contains(&role)
        });
        let Some(object) =
            Self::live_object_for_role_with_open_source(owner, roots, role, open_source)?
        else {
            if direct_source {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
            return Ok(PreparedResidentRoleCanonicalization::Scalar);
        };
        if let Some(canonical) = self.resident_identities.get(&object).copied() {
            if canonical != role && direct_source {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
            return Ok(PreparedResidentRoleCanonicalization::Canonical(canonical));
        }
        // Direct cursors are admitted only after this canonical role is
        // registered. A different graph cannot reuse their checkpoints.
        // Hybrid schedules retain their separate exact version receipt and
        // can be configured before the first canonical role registration.
        if direct_source {
            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
        }
        if !self.resident_identity_has_spare() {
            return Ok(PreparedResidentRoleCanonicalization::NeedCapacity);
        }
        self.resident_roles.push(role);
        self.resident_identities.insert(object, role);
        Ok(PreparedResidentRoleCanonicalization::Canonical(role))
    }

    fn preflight_rooted_hash_entry<'owner>(
        &mut self,
        owner: &'owner RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        target: PreparedMapUpdateSemanticTaskTarget,
        source: &mut Option<LiveB5Source<'owner>>,
        wire_identity: &mut Option<(Atom, u32)>,
    ) -> Result<Option<PreparedRootedSemanticChildPreflight>, PreparedMapUpdateSemanticPlanRejection>
    {
        let Some((node, index, role)) = self
            .semantic_for_target(target)
            .and_then(PreparedLexicalSemanticWorkspace::pending_hash_resident_entry)
        else {
            return Ok(None);
        };
        let PreparedLexicalSemanticObjectLocus::RootedResident(parent_role) = node.object() else {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        };
        if source.is_none() {
            *source = Some(
                LiveB5Source::open_region_set_detach(owner)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?,
            );
        }
        let opened = source.as_ref().expect("opened resident source");
        if wire_identity.is_none() {
            *wire_identity = Some(
                opened
                    .marker()
                    .current_vm_wire_identity()
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?,
            );
        }
        let parent_word = roots
            .word(parent_role)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)?;
        let reader = LiveRegionSemanticSource {
            owner,
            source: LiveRegionSemanticStorage::Borrowed(opened),
            root: parent_word,
            wire_identity: std::cell::OnceCell::from(Ok(wire_identity
                .as_ref()
                .expect("captured wire identity")
                .clone())),
        };
        let (parent_value, _) = reader
            .root_value_with_hybrid_descriptor()
            .map_err(map_map_update_plan_rejection)?;
        let SemanticValue::Object(parent) = parent_value else {
            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
        };
        let (root, pair_count) = reader
            .direct_hamt_root(parent)
            .map_err(map_map_update_plan_rejection)?
            .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
        if !matches!(
            reader
                .direct_hamt_hash_child(node.map_object(|_| parent), index)
                .map_err(map_map_update_plan_rejection)?,
            ResidentMapHashChild::Entry { .. }
        ) {
            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
        }
        let order = PreparedResidentMapSnapshotOrder::Representation;
        if self.direct_snapshot(parent_role, order).is_none() {
            let request = PreparedMapUpdateDirectHamtSnapshotRequest {
                parent_role,
                pair_count,
                position: 0,
                order,
                direction: RegionSetPersistentMapSnapshotDirection::Reverse,
            };
            if self
                .pending_direct_hamt_snapshot
                .is_some_and(|pending| pending != request)
            {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
            self.pending_direct_hamt_snapshot = Some(request);
            return Ok(Some(
                PreparedRootedSemanticChildPreflight::NeedHybridScheduleCapacity,
            ));
        }
        self.pending_direct_hamt_snapshot = None;
        let snapshot = self
            .direct_snapshot_mut(parent_role, order)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
        if snapshot.pair_count != pair_count {
            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
        }
        let matches_entry = |entry: &PreparedMapUpdateDirectHamtSnapshotEntry| {
            entry
                .checkpoint
                .matches_hash_entry(node.path(), node.depth(), index)
        };
        if !snapshot
            .representation_entry
            .as_ref()
            .is_some_and(matches_entry)
        {
            let selected = snapshot
                .cursor
                .next_pair_with_checkpoint(&reader.source, root)
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
            let Some((_, checkpoint)) = selected else {
                snapshot.cursor = DirectHamtPairCursor::new_reverse(pair_count);
                snapshot.discovered = 0;
                snapshot.representation_position = None;
                snapshot.representation_entry = None;
                return Ok(Some(
                    PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule,
                ));
            };
            snapshot.representation_position = Some(snapshot.discovered);
            snapshot.discovered += 1;
            snapshot.representation_entry = Some(PreparedMapUpdateDirectHamtSnapshotEntry {
                checkpoint,
                key_role: None,
                value_role: None,
            });
        }
        if let (Some(ordinal), Some(entry)) = (
            snapshot.representation_position,
            snapshot.representation_entry.as_ref(),
        ) && matches_entry(entry)
            && !self
                .semantic_for_target_mut(target)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                .admit_hash_resident_entry(node, index, role, ordinal, pair_count)
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        Ok(Some(
            PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule,
        ))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "snapshot generation, parent role, pair metadata, order, and projection stay separately qualified"
    )]
    pub(super) fn step_flat_snapshot(
        &mut self,
        update_generation: u64,
        parent_role: usize,
        pair: usize,
        pair_count: usize,
        role: RegionSetPersistentMapSnapshotRole,
        order: PreparedResidentMapSnapshotOrder,
        has_more: bool,
    ) -> Result<PreparedResidentMapSnapshotProgress, PreparedMapUpdateSemanticPlanRejection> {
        if pair >= pair_count
            || self.has_direct_schedules()
            || self.pending_direct_hamt_snapshot.is_some()
            || !self.map_schedules.is_empty()
            || !self.map_schedule_indices.is_empty()
            || self.pending_hybrid_schedule.is_some()
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
        }
        let same_entry = self.flat_snapshot_entry.is_some_and(|entry| {
            entry.parent_role == parent_role
                && entry.pair == pair
                && entry.pair_count == pair_count
                && entry.order == order
        });
        if !same_entry {
            if self.pending_resident_root.is_some() || self.pending_resident_role.is_some() {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            self.flat_snapshot_entry = Some(PreparedMapUpdateFlatSnapshotEntry {
                parent_role,
                pair,
                pair_count,
                order,
                key_role: None,
                value_role: None,
            });
        }
        let entry = self
            .flat_snapshot_entry
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        let needed_side = match role {
            RegionSetPersistentMapSnapshotRole::Association if entry.key_role.is_none() => {
                Some(PreparedMapUpdateHybridEntrySide::Key)
            }
            RegionSetPersistentMapSnapshotRole::Association if entry.value_role.is_none() => {
                Some(PreparedMapUpdateHybridEntrySide::Value)
            }
            RegionSetPersistentMapSnapshotRole::Key if entry.key_role.is_none() => {
                Some(PreparedMapUpdateHybridEntrySide::Key)
            }
            RegionSetPersistentMapSnapshotRole::Value if entry.value_role.is_none() => {
                Some(PreparedMapUpdateHybridEntrySide::Value)
            }
            _ => None,
        };
        if let Some(side) = needed_side {
            let need = PreparedMapUpdateResidentSemanticRootNeed {
                update_generation,
                source_role: parent_role,
                locus: PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry {
                    parent_role,
                    pair,
                    pair_count,
                    order,
                    side,
                },
            };
            match self.pending_resident_root.as_ref() {
                None => self.pending_resident_root = Some(need.clone()),
                Some(pending) if pending.matches(&need) => {}
                Some(_) => return Err(PreparedMapUpdateSemanticPlanRejection::Candidate),
            }
            return Ok(
                PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                    work_charged: 0,
                    need,
                },
            );
        }
        if !entry.is_ready(role) {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        Ok(PreparedResidentMapSnapshotProgress::Ready {
            work_charged: 0,
            entry: PreparedResidentMapSnapshotEntry {
                checkpoint: None,
                key_role: entry.key_role,
                value_role: entry.value_role,
            },
            has_more,
        })
    }

    pub(super) fn step_direct_hamt_iteration_entry(
        &mut self,
        generation: u64,
        parent_role: usize,
        pair_count: usize,
        position: usize,
    ) -> Result<PreparedResidentMapSnapshotProgress, PreparedMapUpdateSemanticPlanRejection> {
        let selected = self
            .direct_schedule(parent_role)
            .and_then(|schedule| schedule.selected.as_ref())
            .filter(|selected| selected.pair_count == pair_count)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
        if position == 1 {
            if selected.entry.key_role.is_none() || selected.entry.value_role.is_none() {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            return Ok(PreparedResidentMapSnapshotProgress::End { work_charged: 0 });
        }
        if position != 0 {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        let entry = selected.entry;
        let side = if entry.key_role.is_none() {
            Some(PreparedMapUpdateHybridEntrySide::Key)
        } else if entry.value_role.is_none() {
            Some(PreparedMapUpdateHybridEntrySide::Value)
        } else {
            None
        };
        if let Some(side) = side {
            let need = PreparedMapUpdateResidentSemanticRootNeed {
                update_generation: generation,
                source_role: parent_role,
                locus: PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                    parent_role,
                    pair: 0,
                    pair_count,
                    order: PreparedResidentMapSnapshotOrder::Representation,
                    checkpoint: entry.checkpoint,
                    side,
                },
            };
            match self.pending_resident_root.as_ref() {
                None => self.pending_resident_root = Some(need.clone()),
                Some(pending) if pending.matches(&need) => {}
                Some(_) => return Err(PreparedMapUpdateSemanticPlanRejection::Candidate),
            }
            return Ok(
                PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                    work_charged: 0,
                    need,
                },
            );
        }
        Ok(PreparedResidentMapSnapshotProgress::Ready {
            work_charged: 0,
            entry: PreparedResidentMapSnapshotEntry {
                checkpoint: None,
                key_role: entry.key_role,
                value_role: entry.value_role,
            },
            has_more: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_direct_hamt_snapshot<'owner>(
        &mut self,
        owner: &'owner RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        update_generation: u64,
        authority: PreparedLexicalSemanticAuthority<'_, '_>,
        parent_role: usize,
        root: DirectHamtNodeRef,
        pair_count: usize,
        position: usize,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        order: PreparedResidentMapSnapshotOrder,
        work_budget: usize,
        open_source: &mut Option<LiveB5Source<'owner>>,
        wire_identity: &mut Option<(Atom, u32)>,
    ) -> Result<PreparedResidentMapSnapshotProgress, PreparedMapUpdateSemanticPlanRejection> {
        if pair_count == 0 || position > pair_count || work_budget == 0 {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        if position == pair_count {
            let snapshot = self
                .direct_snapshot_mut(parent_role, order)
                .filter(|snapshot| {
                    snapshot.parent_role == parent_role
                        && snapshot.pair_count == pair_count
                        && snapshot.order == order
                        && snapshot.direction == direction
                        && snapshot.discovered == pair_count
                })
                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
            let entry_complete = match order {
                PreparedResidentMapSnapshotOrder::Representation => {
                    if snapshot.representation_position != Some(pair_count - 1) {
                        false
                    } else {
                        snapshot
                            .representation_entry
                            .is_some_and(|entry| match role {
                                RegionSetPersistentMapSnapshotRole::Association => {
                                    entry.key_role.is_some() && entry.value_role.is_some()
                                }
                                RegionSetPersistentMapSnapshotRole::Key => entry.key_role.is_some(),
                                RegionSetPersistentMapSnapshotRole::Value => {
                                    entry.value_role.is_some()
                                }
                            })
                    }
                }
                PreparedResidentMapSnapshotOrder::ExactKey => {
                    snapshot.entries.len() == pair_count
                        && matches!(&snapshot.phase, ResidentMapSchedulePhase::Ready)
                }
            };
            if !entry_complete {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
            let source = open_source
                .as_ref()
                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
            if snapshot
                .cursor
                .next_pair_with_checkpoint(source, root)
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?
                .is_some()
            {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
            let work_charged = snapshot.cursor.take_internal_bitmap_work().max(1);
            return Ok(PreparedResidentMapSnapshotProgress::End { work_charged });
        }
        if self.direct_snapshot(parent_role, order).is_none() {
            let request = PreparedMapUpdateDirectHamtSnapshotRequest {
                parent_role,
                pair_count,
                position,
                order,
                direction,
            };
            if self
                .pending_direct_hamt_snapshot
                .is_some_and(|pending| pending != request)
            {
                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
            }
            let has_seat = self.map_schedule_indices.contains_key(&parent_role)
                || self.map_schedules.len() < self.map_schedules.capacity()
                    && self.map_schedule_indices.len() < self.map_schedule_indices.capacity();
            if has_seat {
                self.install_direct_snapshot_no_growth(request)?;
            } else {
                self.pending_direct_hamt_snapshot = Some(request);
                return Ok(PreparedResidentMapSnapshotProgress::NeedScheduleCapacity {
                    work_charged: 0,
                });
            }
        }
        self.pending_direct_hamt_snapshot = None;
        {
            let snapshot = self
                .direct_snapshot(parent_role, order)
                .filter(|snapshot| {
                    snapshot.parent_role == parent_role
                        && snapshot.pair_count == pair_count
                        && snapshot.order == order
                        && snapshot.direction == direction
                })
                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
            if order == PreparedResidentMapSnapshotOrder::ExactKey
                && !matches!(&snapshot.phase, ResidentMapSchedulePhase::Ready)
                && position != 0
            {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            if order == PreparedResidentMapSnapshotOrder::ExactKey
                && matches!(&snapshot.phase, ResidentMapSchedulePhase::Discover)
                && snapshot.entries.capacity() < pair_count
            {
                self.pending_direct_hamt_snapshot =
                    Some(PreparedMapUpdateDirectHamtSnapshotRequest {
                        parent_role,
                        pair_count,
                        position,
                        order,
                        direction,
                    });
                return Ok(PreparedResidentMapSnapshotProgress::NeedScheduleCapacity {
                    work_charged: 0,
                });
            }
        }

        let mut work_charged = 0_usize;
        loop {
            let phase = match &self
                .direct_snapshot(parent_role, order)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                .phase
            {
                ResidentMapSchedulePhase::Discover => ResidentMapSchedulePhaseTag::Discover,
                ResidentMapSchedulePhase::Sort(_) => ResidentMapSchedulePhaseTag::Sort,
                ResidentMapSchedulePhase::Ready => ResidentMapSchedulePhaseTag::Ready,
            };
            match phase {
                ResidentMapSchedulePhaseTag::Discover => {
                    if order == PreparedResidentMapSnapshotOrder::Representation {
                        let existing = self
                            .direct_snapshot(parent_role, order)
                            .and_then(|snapshot| snapshot.representation_position);
                        match existing {
                            Some(current) if current == position => {}
                            Some(current) if current.checked_add(1) == Some(position) => {
                                let snapshot = self
                                    .direct_snapshot_mut(parent_role, order)
                                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                                snapshot.representation_position = None;
                                snapshot.representation_entry = None;
                                continue;
                            }
                            Some(_) => {
                                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                            }
                            None => {
                                if self
                                    .direct_snapshot(parent_role, order)
                                    .is_none_or(|snapshot| snapshot.discovered != position)
                                {
                                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                                }
                                let (pair, checkpoint) = self
                                    .direct_snapshot_mut(parent_role, order)
                                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                                    .cursor
                                    .next_pair_with_checkpoint(
                                        open_source.as_ref().ok_or(
                                            PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                                        )?,
                                        root,
                                    )
                                    .map_err(|_| {
                                        PreparedMapUpdateSemanticPlanRejection::SourceChanged
                                    })?
                                    .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                                let snapshot = self
                                    .direct_snapshot_mut(parent_role, order)
                                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                                snapshot.discovered = snapshot
                                    .discovered
                                    .checked_add(1)
                                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                                snapshot.representation_position = Some(position);
                                snapshot.representation_entry =
                                    Some(PreparedMapUpdateDirectHamtSnapshotEntry {
                                        checkpoint,
                                        key_role: None,
                                        value_role: None,
                                    });
                                let _ = pair;
                                let route_work = snapshot.cursor.take_internal_bitmap_work();
                                work_charged = work_charged
                                    .checked_add(route_work.max(1))
                                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                            }
                        }
                        let snapshot = self
                            .direct_snapshot(parent_role, order)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        let entry = snapshot
                            .representation_entry
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        let needed_side = match role {
                            RegionSetPersistentMapSnapshotRole::Association
                                if entry.key_role.is_none() =>
                            {
                                Some(PreparedMapUpdateHybridEntrySide::Key)
                            }
                            RegionSetPersistentMapSnapshotRole::Association
                                if entry.value_role.is_none() =>
                            {
                                Some(PreparedMapUpdateHybridEntrySide::Value)
                            }
                            RegionSetPersistentMapSnapshotRole::Key if entry.key_role.is_none() => {
                                Some(PreparedMapUpdateHybridEntrySide::Key)
                            }
                            RegionSetPersistentMapSnapshotRole::Value
                                if entry.value_role.is_none() =>
                            {
                                Some(PreparedMapUpdateHybridEntrySide::Value)
                            }
                            _ => None,
                        };
                        if let Some(side) = needed_side {
                            let need = PreparedMapUpdateResidentSemanticRootNeed {
                                update_generation,
                                source_role: parent_role,
                                locus: PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                                    parent_role,
                                    pair: position,
                                    pair_count,
                                    order,
                                    checkpoint: entry.checkpoint,
                                    side,
                                },
                            };
                            match self.pending_resident_root.as_ref() {
                                None => self.pending_resident_root = Some(need.clone()),
                                Some(pending) if pending.matches(&need) => {}
                                Some(_) => {
                                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                                }
                            }
                            return Ok(
                                PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                                    work_charged,
                                    need,
                                },
                            );
                        }
                        return Ok(PreparedResidentMapSnapshotProgress::Ready {
                            work_charged,
                            entry: PreparedResidentMapSnapshotEntry {
                                checkpoint: None,
                                key_role: entry.key_role,
                                value_role: entry.value_role,
                            },
                            has_more: position + 1 < pair_count,
                        });
                    }

                    let discovered = self
                        .direct_snapshot(parent_role, order)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                        .discovered;
                    if discovered < pair_count {
                        if self
                            .direct_snapshot(parent_role, order)
                            .is_none_or(|snapshot| snapshot.entries.capacity() < pair_count)
                        {
                            return Ok(PreparedResidentMapSnapshotProgress::NeedScheduleCapacity {
                                work_charged,
                            });
                        }
                        let last_entry = self
                            .direct_snapshot(parent_role, order)
                            .and_then(|snapshot| snapshot.entries.last())
                            .copied();
                        if let Some(entry) = last_entry.filter(|_| discovered != 0)
                            && entry.key_role.is_none()
                        {
                            let pair = discovered - 1;
                            let need = PreparedMapUpdateResidentSemanticRootNeed {
                                update_generation,
                                source_role: parent_role,
                                locus: PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                                    parent_role,
                                    pair,
                                    pair_count,
                                    order,
                                    checkpoint: entry.checkpoint,
                                    side: PreparedMapUpdateHybridEntrySide::Key,
                                },
                            };
                            match self.pending_resident_root.as_ref() {
                                None => self.pending_resident_root = Some(need.clone()),
                                Some(pending) if pending.matches(&need) => {}
                                Some(_) => {
                                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                                }
                            }
                            return Ok(
                                PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                                    work_charged,
                                    need,
                                },
                            );
                        }
                        let (pair, checkpoint) = self
                            .direct_snapshot_mut(parent_role, order)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                            .cursor
                            .next_pair_with_checkpoint(
                                open_source
                                    .as_ref()
                                    .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?,
                                root,
                            )
                            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                        let _ = pair;
                        let snapshot = self
                            .direct_snapshot_mut(parent_role, order)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        if snapshot.entries.len() != discovered {
                            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                        }
                        snapshot
                            .entries
                            .push(PreparedMapUpdateDirectHamtSnapshotEntry {
                                checkpoint,
                                key_role: None,
                                value_role: None,
                            });
                        snapshot.permutation.push(discovered);
                        snapshot.discovered = snapshot
                            .discovered
                            .checked_add(1)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        work_charged = work_charged
                            .checked_add(snapshot.cursor.take_internal_bitmap_work().max(1))
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        let need = PreparedMapUpdateResidentSemanticRootNeed {
                            update_generation,
                            source_role: parent_role,
                            locus: PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                                parent_role,
                                pair: discovered,
                                pair_count,
                                order,
                                checkpoint,
                                side: PreparedMapUpdateHybridEntrySide::Key,
                            },
                        };
                        match self.pending_resident_root.as_ref() {
                            None => self.pending_resident_root = Some(need.clone()),
                            Some(pending) if pending.matches(&need) => {}
                            Some(_) => {
                                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                            }
                        }
                        return Ok(
                            PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                                work_charged,
                                need,
                            },
                        );
                    }

                    let extra = self
                        .direct_snapshot_mut(parent_role, order)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                        .cursor
                        .next_pair_with_checkpoint(
                            open_source
                                .as_ref()
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?,
                            root,
                        )
                        .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                    if extra.is_some() {
                        return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                    }
                    let snapshot = self
                        .direct_snapshot_mut(parent_role, order)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                    work_charged = work_charged
                        .checked_add(snapshot.cursor.take_internal_bitmap_work().max(1))
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                    snapshot.phase = ResidentMapSchedulePhase::Sort(ResidentMapHeapSort {
                        phase: ResidentMapHeapSortPhase::Build,
                        next_parent: pair_count / 2,
                        end: pair_count,
                        sift: None,
                        compare: None,
                    });
                    continue;
                }
                ResidentMapSchedulePhaseTag::Sort => {
                    if let Some((required_tasks, required_seen)) = self
                        .direct_schedule(parent_role)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                        .order_semantic
                        .pending_pair_capacity()
                    {
                        return Ok(PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                            work_charged,
                            required_tasks,
                            required_seen,
                        });
                    }
                    let compare = self
                        .direct_snapshot_mut(parent_role, order)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                        .next_heap_compare()?;
                    let Some(compare) = compare else {
                        if matches!(
                            self.direct_snapshot(parent_role, order)
                                .map(|snapshot| &snapshot.phase),
                            Some(ResidentMapSchedulePhase::Ready)
                        ) {
                            continue;
                        }
                        return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                    };
                    let (left, right) = match compare {
                        ResidentMapHeapCompare::ChooseChild { left, right, .. } => (left, right),
                        ResidentMapHeapCompare::CompareParent { child, root, .. } => (child, root),
                    };
                    let (left_role, right_role) = {
                        let snapshot = self
                            .direct_snapshot(parent_role, order)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        let left_role = snapshot
                            .ordered_entry(left)
                            .and_then(|entry| entry.key_role)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        let right_role = snapshot
                            .ordered_entry(right)
                            .and_then(|entry| entry.key_role)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        (left_role, right_role)
                    };
                    if self
                        .direct_schedule(parent_role)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                        .order_semantic
                        .is_clear()
                    {
                        if self
                            .direct_schedule(parent_role)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                            .order_semantic
                            .pair_tasks
                            .capacity()
                            == 0
                        {
                            self.direct_schedule_mut(parent_role)
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                                .order_semantic
                                .pending_pair_capacity = Some((1, 0));
                            return Ok(PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                                work_charged,
                                required_tasks: 1,
                                required_seen: 0,
                            });
                        }
                        let identity = match authority {
                            PreparedLexicalSemanticAuthority::Activated(capability) => {
                                owner.lexical_root_scan_identity(capability.vm())
                            }
                            PreparedLexicalSemanticAuthority::Resident(lease) => {
                                owner.root_scan_identity(lease)
                            }
                        }
                        .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                        self.direct_schedule_mut(parent_role)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                            .order_semantic
                            .operation = Some(PreparedLexicalSemanticOperation {
                            identity,
                            qualification: authority.retain_qualification(),
                            purpose: PreparedLexicalSemanticPurpose::TotalOrder,
                        });
                        self.direct_schedule_mut(parent_role)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                            .order_semantic
                            .pair_tasks
                            .push(PreparedLexicalSemanticPairTask::Values {
                                left: PreparedLexicalSemanticValueLocus::RootedRole(left_role),
                                right: PreparedLexicalSemanticValueLocus::RootedRole(right_role),
                                relation: PreparedLexicalSemanticRelation::TotalOrder,
                            });
                    } else if !self
                        .direct_schedule(parent_role)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                        .order_semantic
                        .operation
                        .as_ref()
                        .is_some_and(|operation| {
                            operation.purpose == PreparedLexicalSemanticPurpose::TotalOrder
                                && operation.qualification.matches_authority(authority)
                        })
                    {
                        return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                    }
                    let target = PreparedMapUpdateSemanticTaskTarget::DirectHamtOrder(parent_role);
                    match self.preflight_rooted_pair_child_in_source(
                        owner,
                        roots,
                        update_generation,
                        authority,
                        target,
                        false,
                        open_source,
                        wire_identity,
                        None,
                    )? {
                        PreparedRootedSemanticChildPreflight::Ready => {}
                        PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule => {
                            work_charged = work_charged
                                .checked_add(1)
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                            if work_charged >= work_budget {
                                return Ok(PreparedResidentMapSnapshotProgress::Pending {
                                    work_charged,
                                });
                            }
                            continue;
                        }
                        PreparedRootedSemanticChildPreflight::NeedPairCapacity {
                            required_tasks,
                            required_seen,
                        } => {
                            return Ok(PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                                work_charged,
                                required_tasks,
                                required_seen,
                            });
                        }
                        PreparedRootedSemanticChildPreflight::NeedHybridScheduleCapacity => {
                            return Ok(PreparedResidentMapSnapshotProgress::NeedScheduleCapacity {
                                work_charged,
                            });
                        }
                        PreparedRootedSemanticChildPreflight::NeedBindingCapacity(family) => {
                            return Ok(PreparedResidentMapSnapshotProgress::NeedBindingCapacity {
                                work_charged,
                                family,
                            });
                        }
                        PreparedRootedSemanticChildPreflight::NeedResidentRoot(need) => {
                            return Ok(
                                PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                                    work_charged,
                                    need,
                                },
                            );
                        }
                        PreparedRootedSemanticChildPreflight::NeedResidentRootPair(_) => {
                            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                        }
                    }
                    if open_source.is_none() {
                        *open_source =
                            Some(LiveB5Source::open_region_set_detach(owner).map_err(|_| {
                                PreparedMapUpdateSemanticPlanRejection::SourceChanged
                            })?);
                    }
                    let source = open_source
                        .as_ref()
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                    if wire_identity.is_none() {
                        *wire_identity =
                            Some(source.marker().current_vm_wire_identity().map_err(|_| {
                                PreparedMapUpdateSemanticPlanRejection::SourceChanged
                            })?);
                    }
                    let opened = (
                        source,
                        wire_identity
                            .as_ref()
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?,
                    );
                    let mut semantic = core::mem::take(
                        &mut self
                            .direct_schedule_mut(parent_role)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                            .order_semantic,
                    );
                    let mut failure_work_charged = 0_usize;
                    let progress = (|| {
                        let left_source = RootedLiveRegionSemanticSource::from_open_source(
                            owner,
                            opened,
                            roots,
                            parent_role,
                            &self.resident_identities,
                            &self.map_schedules,
                            &self.map_schedule_indices,
                        )
                        .map_err(map_map_update_plan_rejection)?;
                        let right_source = RootedLiveRegionSemanticSource::from_open_source(
                            owner,
                            opened,
                            roots,
                            parent_role,
                            &self.resident_identities,
                            &self.map_schedules,
                            &self.map_schedule_indices,
                        )
                        .map_err(map_map_update_plan_rejection)?;
                        owner
                            .start_or_resume_lexical_semantic_sources_inner(
                                &mut semantic,
                                authority,
                                PreparedLexicalSemanticPurpose::TotalOrder,
                                PreparedLexicalSemanticSource::RootedResident(left_source),
                                PreparedLexicalSemanticSource::RootedResident(right_source),
                                1,
                                &mut failure_work_charged,
                                None,
                            )
                            .map_err(|rejection| match rejection {
                                PreparedLexicalSemanticWorkspaceRejection::PublicationChanged => {
                                    PreparedMapUpdateSemanticPlanRejection::SourceChanged
                                }
                                PreparedLexicalSemanticWorkspaceRejection::Allocation => {
                                    PreparedMapUpdateSemanticPlanRejection::Allocation
                                }
                                PreparedLexicalSemanticWorkspaceRejection::WorkspaceCapacityMismatch => {
                                    PreparedMapUpdateSemanticPlanRejection::Candidate
                                }
                                _ => PreparedMapUpdateSemanticPlanRejection::Candidate,
                            })
                    })();
                    self.direct_schedule_mut(parent_role)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                        .order_semantic = semantic;
                    match progress? {
                        PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {
                            work_charged = work_charged
                                .checked_add(1)
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        }
                        PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                            required_tasks,
                            required_seen,
                            ..
                        } => {
                            return Ok(PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                                work_charged,
                                required_tasks,
                                required_seen,
                            });
                        }
                        PreparedLexicalSemanticWorkspaceProgress::Ready {
                            result: PreparedLexicalSemanticResult::Ordering(order),
                            ..
                        } => {
                            work_charged = work_charged
                                .checked_add(1)
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                            if order == Ordering::Equal {
                                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                            }
                            self.direct_snapshot_mut(
                                parent_role,
                                PreparedResidentMapSnapshotOrder::ExactKey,
                            )
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                            .finish_heap_compare(order)?;
                        }
                        PreparedLexicalSemanticWorkspaceProgress::Ready { .. } => {
                            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                        }
                    }
                    if work_charged >= work_budget {
                        return Ok(PreparedResidentMapSnapshotProgress::Pending { work_charged });
                    }
                }
                ResidentMapSchedulePhaseTag::Ready => {
                    let selected = match direction {
                        RegionSetPersistentMapSnapshotDirection::Forward => position,
                        RegionSetPersistentMapSnapshotDirection::Reverse => {
                            pair_count - position - 1
                        }
                    };
                    let selected = self
                        .direct_snapshot(parent_role, order)
                        .and_then(|snapshot| snapshot.permutation.get(selected))
                        .copied()
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                    let entry = self
                        .direct_snapshot(parent_role, order)
                        .and_then(|snapshot| snapshot.entries.get(selected))
                        .copied()
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                    let needed_side = match role {
                        RegionSetPersistentMapSnapshotRole::Association
                            if entry.value_role.is_none() =>
                        {
                            Some(PreparedMapUpdateHybridEntrySide::Value)
                        }
                        RegionSetPersistentMapSnapshotRole::Value if entry.value_role.is_none() => {
                            Some(PreparedMapUpdateHybridEntrySide::Value)
                        }
                        _ => None,
                    };
                    if let Some(side) = needed_side {
                        let need = PreparedMapUpdateResidentSemanticRootNeed {
                            update_generation,
                            source_role: parent_role,
                            locus: PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
                                parent_role,
                                pair: selected,
                                pair_count,
                                order,
                                checkpoint: entry.checkpoint,
                                side,
                            },
                        };
                        match self.pending_resident_root.as_ref() {
                            None => self.pending_resident_root = Some(need.clone()),
                            Some(pending) if pending.matches(&need) => {}
                            Some(_) => {
                                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                            }
                        }
                        return Ok(
                            PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                                work_charged,
                                need,
                            },
                        );
                    }
                    if role != RegionSetPersistentMapSnapshotRole::Value && entry.key_role.is_none()
                    {
                        return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                    }
                    return Ok(PreparedResidentMapSnapshotProgress::Ready {
                        work_charged,
                        entry: PreparedResidentMapSnapshotEntry {
                            checkpoint: None,
                            key_role: if role == RegionSetPersistentMapSnapshotRole::Value {
                                None
                            } else {
                                entry.key_role
                            },
                            value_role: entry.value_role,
                        },
                        has_more: position + 1 < pair_count,
                    });
                }
            }
        }
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    pub(super) fn step_hybrid_schedule(
        &mut self,
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        parent_role: usize,
        mode: PreparedMapUpdateHybridScheduleMode,
        requester: PreparedMapUpdateSemanticTaskTarget,
    ) -> Result<PreparedHybridScheduleStep, PreparedMapUpdateSemanticPlanRejection> {
        let (step, _) = self.step_hybrid_schedule_with_open_source(
            owner,
            roots,
            parent_role,
            mode,
            requester,
            1,
            &mut None,
        )?;
        Ok(step)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_hybrid_schedule_with_open_source<'owner>(
        &mut self,
        owner: &'owner RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        parent_role: usize,
        mode: PreparedMapUpdateHybridScheduleMode,
        requester: PreparedMapUpdateSemanticTaskTarget,
        budget: usize,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Result<(PreparedHybridScheduleStep, usize), PreparedMapUpdateSemanticPlanRejection> {
        let parent_word = roots
            .word(parent_role)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)?;
        let (_, descriptor) = owner
            .map_update_hamt_descriptor_with_open_source(parent_word, open_source)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
        self.step_qualified_hybrid_schedule_with_budget(
            descriptor,
            parent_role,
            mode,
            requester,
            budget,
        )
    }

    // Only schedule coordinates survive this original immutable source loan.
    fn step_qualified_hybrid_schedule(
        &mut self,
        descriptor: &HamtDescriptor,
        parent_role: usize,
        mode: PreparedMapUpdateHybridScheduleMode,
        requester: PreparedMapUpdateSemanticTaskTarget,
    ) -> Result<PreparedHybridScheduleStep, PreparedMapUpdateSemanticPlanRejection> {
        let (step, _) = self.step_qualified_hybrid_schedule_with_budget(
            descriptor,
            parent_role,
            mode,
            requester,
            1,
        )?;
        Ok(step)
    }

    fn step_qualified_hybrid_schedule_with_budget(
        &mut self,
        descriptor: &HamtDescriptor,
        parent_role: usize,
        mode: PreparedMapUpdateHybridScheduleMode,
        requester: PreparedMapUpdateSemanticTaskTarget,
        budget: usize,
    ) -> Result<(PreparedHybridScheduleStep, usize), PreparedMapUpdateSemanticPlanRejection> {
        let schedule_index = if let Some(index) =
            self.map_schedule_indices.get(&parent_role).copied()
        {
            if self.pending_hybrid_schedule.is_some() {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            let schedule = self
                .map_schedules
                .get_mut(index)
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            if mode == PreparedMapUpdateHybridScheduleMode::Ordered && schedule.mode != mode {
                schedule.mode = mode;
                if schedule.state == PreparedMapUpdateHybridScheduleState::ReadyUnordered {
                    schedule.start_order();
                }
            }
            index
        } else {
            let version = PreparedMapUpdateHybridVersion::new(descriptor)
                .map_err(map_map_update_plan_rejection)?;
            match self.pending_hybrid_schedule.as_ref() {
                None => {
                    self.pending_hybrid_schedule = Some(PreparedMapUpdatePendingHybridSchedule {
                        parent_role,
                        requester,
                        version,
                        mode,
                    });
                }
                Some(pending)
                    if pending.parent_role == parent_role
                        && pending.version.matches(descriptor)
                        && pending.mode == mode
                        && pending.requester == requester => {}
                Some(_) => return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged),
            }
            return Ok((PreparedHybridScheduleStep::NeedCapacity, 0));
        };
        let schedule = self
            .map_schedules
            .get_mut(schedule_index)
            .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
            .filter(|schedule| schedule.parent_role == parent_role)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        if schedule.is_selected_iteration() {
            schedule.version.rebind_after_collection(descriptor)?;
        }
        if !schedule.version.matches(descriptor) {
            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
        }
        loop {
            match schedule.state {
                PreparedMapUpdateHybridScheduleState::DiscoverBase(mut checkpoint) => {
                    let mut batch_count = 0_usize;
                    loop {
                        match descriptor
                            .store
                            .representation_snapshot_borrowed_entry(
                                checkpoint,
                                PersistentMapSnapshotDirection::Forward,
                            )
                            .map_err(map_map_update_plan_rejection)?
                        {
                            PersistentMapSnapshotBorrowedSelection::End { end } => {
                                if end != schedule.version.base_len
                                    || schedule.entries.len() != schedule.version.base_len
                                {
                                    return Err(
                                        PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                                    );
                                }
                                schedule.state =
                                    PreparedMapUpdateHybridScheduleState::DiscoverOverlay {
                                        next: None,
                                        visited: 0,
                                    };
                                break;
                            }
                            PersistentMapSnapshotBorrowedSelection::Selected {
                                checkpoint: selected_cp,
                                next_checkpoint,
                                has_more,
                                ..
                            } => {
                                if schedule.entries.len() == schedule.entries.capacity() {
                                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                                }
                                schedule.entries.push(PreparedMapUpdateHybridScheduleEntry {
                                    checkpoint: PreparedMapUpdateHybridEntryCheckpoint::Base(
                                        selected_cp,
                                    ),
                                    key_role: None,
                                    value_role: None,
                                });
                                schedule.state = PreparedMapUpdateHybridScheduleState::DiscoverBase(
                                    next_checkpoint,
                                );
                                batch_count = batch_count.saturating_add(1);
                                if !has_more || batch_count >= budget {
                                    return Ok((PreparedHybridScheduleStep::Advanced, batch_count));
                                }
                                checkpoint = next_checkpoint;
                            }
                        }
                    }
                    continue;
                }
                PreparedMapUpdateHybridScheduleState::DiscoverOverlay { next, visited } => {
                    if visited == schedule.version.overlay_len {
                        if schedule.entries.len() != schedule.version.logical_len {
                            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                        }
                        schedule.state = PreparedMapUpdateHybridScheduleState::ReadyUnordered;
                        if schedule.mode == PreparedMapUpdateHybridScheduleMode::Ordered {
                            schedule.start_order();
                        }
                        return Ok((PreparedHybridScheduleStep::Ready, 0));
                    }
                    let (checkpoint, next, has_more) = match next {
                        Some(checkpoint) => {
                            let mut cursor = descriptor
                                .origins
                                .map
                                .cursor_from_checkpoint(checkpoint)
                                .map_err(|_| {
                                    PreparedMapUpdateSemanticPlanRejection::SourceChanged
                                })?;
                            if cursor.current().is_none() {
                                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                            }
                            let current = cursor
                                .checkpoint()
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                            let has_more = cursor.advance().map_err(|_| {
                                PreparedMapUpdateSemanticPlanRejection::SourceChanged
                            })?;
                            let next =
                                if has_more {
                                    Some(cursor.checkpoint().ok_or(
                                        PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                                    )?)
                                } else {
                                    None
                                };
                            (current, next, has_more)
                        }
                        None => {
                            let mut cursor =
                                descriptor.origins.map.cursor().map_err(|rejection| {
                                    map_map_update_plan_rejection(map_overlay_query_rejection(
                                        rejection,
                                    ))
                                })?;
                            if cursor.current().is_none() {
                                return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                            }
                            let current = cursor
                                .checkpoint()
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                            let has_more = cursor.advance().map_err(|rejection| {
                                map_map_update_plan_rejection(map_overlay_query_rejection(
                                    rejection,
                                ))
                            })?;
                            let next =
                                if has_more {
                                    Some(cursor.checkpoint().ok_or(
                                        PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                                    )?)
                                } else {
                                    None
                                };
                            (current, next, has_more)
                        }
                    };
                    if schedule.entries.len() == schedule.entries.capacity() {
                        return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                    }
                    schedule.entries.push(PreparedMapUpdateHybridScheduleEntry {
                        checkpoint: PreparedMapUpdateHybridEntryCheckpoint::Overlay(
                            checkpoint.into(),
                        ),
                        key_role: None,
                        value_role: None,
                    });
                    let visited = visited
                        .checked_add(1)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                    if visited == schedule.version.overlay_len && has_more
                        || visited < schedule.version.overlay_len && !has_more
                    {
                        return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                    }
                    schedule.state =
                        PreparedMapUpdateHybridScheduleState::DiscoverOverlay { next, visited };
                    return Ok((PreparedHybridScheduleStep::Advanced, 1));
                }
                PreparedMapUpdateHybridScheduleState::Order
                | PreparedMapUpdateHybridScheduleState::ReadyOrdered
                | PreparedMapUpdateHybridScheduleState::ReadyUnordered => {
                    return Ok((PreparedHybridScheduleStep::Ready, 0));
                }
            }
        }
    }

    pub(super) fn step_hybrid_schedule_order(
        &mut self,
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        update_generation: u64,
        authority: PreparedLexicalSemanticAuthority<'_, '_>,
        parent_role: usize,
    ) -> Result<PreparedRootedSemanticChildPreflight, PreparedMapUpdateSemanticPlanRejection> {
        let (preflight, _) = self.step_hybrid_schedule_order_with_budget(
            owner,
            roots,
            update_generation,
            authority,
            parent_role,
            1,
            &mut None,
        )?;
        Ok(preflight)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_hybrid_schedule_order_with_budget<'owner>(
        &mut self,
        owner: &'owner RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        update_generation: u64,
        authority: PreparedLexicalSemanticAuthority<'_, '_>,
        parent_role: usize,
        budget: usize,
        open_source: &mut Option<LiveB5Source<'owner>>,
    ) -> Result<(PreparedRootedSemanticChildPreflight, usize), PreparedMapUpdateSemanticPlanRejection>
    {
        let schedule_index = self
            .map_schedule_indices
            .get(&parent_role)
            .copied()
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        let mut work_charged = 0_usize;
        let mut wire_identity = None;
        while work_charged < budget {
            let (left_pair, right_pair, semantic_clear, pending_pair_capacity, pair_capacity) = {
                let schedule = self
                    .map_schedules
                    .get_mut(schedule_index)
                    .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                if schedule.state != PreparedMapUpdateHybridScheduleState::Order {
                    return Ok((PreparedRootedSemanticChildPreflight::Ready, work_charged));
                }
                let Some(compare) = ResidentMapCanonicalSort::next_heap_compare(
                    &mut schedule.order_phase,
                    &mut schedule.permutation,
                )?
                else {
                    schedule.state = PreparedMapUpdateHybridScheduleState::ReadyOrdered;
                    // The waiting caller still names its original Child.
                    // Re-enter its preflight to select the ordered checkpoint
                    // before the semantic engine can read that child.
                    return Ok((
                        PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule,
                        work_charged.max(1),
                    ));
                };
                let (left, right) = match compare {
                    ResidentMapHeapCompare::ChooseChild { left, right, .. } => (left, right),
                    ResidentMapHeapCompare::CompareParent { child, root, .. } => (child, root),
                };
                (
                    schedule.permutation[left],
                    schedule.permutation[right],
                    schedule.order_semantic.is_clear(),
                    schedule.order_semantic.pending_pair_capacity(),
                    schedule.order_semantic.pair_tasks.capacity(),
                )
            };
            if let Some((required_tasks, required_seen)) = pending_pair_capacity {
                return Ok((
                    PreparedRootedSemanticChildPreflight::NeedPairCapacity {
                        required_tasks,
                        required_seen,
                    },
                    work_charged,
                ));
            }
            if semantic_clear && pair_capacity == 0 {
                let semantic = &mut self
                    .map_schedules
                    .get_mut(schedule_index)
                    .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                    .order_semantic;
                semantic.pending_pair_capacity = Some((1, 0));
                return Ok((
                    PreparedRootedSemanticChildPreflight::NeedPairCapacity {
                        required_tasks: 1,
                        required_seen: 0,
                    },
                    work_charged,
                ));
            }
            if semantic_clear {
                let observed = owner
                    .lexical_root_scan_identity(&authority.vm())
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                let semantic = self.map_schedules[schedule_index].order_semantic_mut();
                semantic.operation = Some(PreparedLexicalSemanticOperation {
                    identity: observed,
                    qualification: authority.retain_qualification(),
                    purpose: PreparedLexicalSemanticPurpose::TotalOrder,
                });
                semantic
                    .pair_tasks
                    .push(PreparedLexicalSemanticPairTask::Values {
                        left: PreparedLexicalSemanticValueLocus::Child {
                            object: PreparedLexicalSemanticObjectLocus::RootedResident(parent_role),
                            index: left_pair,
                        },
                        right: PreparedLexicalSemanticValueLocus::Child {
                            object: PreparedLexicalSemanticObjectLocus::RootedResident(parent_role),
                            index: right_pair,
                        },
                        relation: PreparedLexicalSemanticRelation::TotalOrder,
                    });
            }

            let target = PreparedMapUpdateSemanticTaskTarget::HybridOrder(parent_role);
            match self.preflight_rooted_pair_child_in_source(
                owner,
                roots,
                update_generation,
                authority,
                target,
                false,
                open_source,
                &mut wire_identity,
                None,
            )? {
                PreparedRootedSemanticChildPreflight::Ready => {}
                progress => return Ok((progress, work_charged)),
            }

            let mut semantic = core::mem::take(
                &mut self
                    .map_schedules
                    .get_mut(schedule_index)
                    .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                    .order_semantic,
            );
            let mut failure_work_charged = 0_usize;
            let progress = (|| {
                roots
                    .word(parent_role)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)
                    .map_err(map_map_update_plan_rejection)?;
                if open_source.is_none() {
                    *open_source = Some(
                        LiveB5Source::open_region_set_detach(owner)
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
                            .map_err(map_map_update_plan_rejection)?,
                    );
                }
                let source = open_source.as_ref().expect("opened resident source");
                if wire_identity.is_none() {
                    wire_identity = Some(
                        source
                            .marker()
                            .current_vm_wire_identity()
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
                            .map_err(map_map_update_plan_rejection)?,
                    );
                }
                let wire_identity = wire_identity.as_ref().expect("captured wire identity");
                let left_source = RootedLiveRegionSemanticSource::from_open_source(
                    owner,
                    (source, wire_identity),
                    roots,
                    parent_role,
                    &self.resident_identities,
                    &self.map_schedules,
                    &self.map_schedule_indices,
                )
                .map_err(map_map_update_plan_rejection)?;
                let right_source = RootedLiveRegionSemanticSource::from_open_source(
                    owner,
                    (source, wire_identity),
                    roots,
                    parent_role,
                    &self.resident_identities,
                    &self.map_schedules,
                    &self.map_schedule_indices,
                )
                .map_err(map_map_update_plan_rejection)?;
                owner
                    .start_or_resume_lexical_semantic_sources_inner(
                        &mut semantic,
                        authority,
                        PreparedLexicalSemanticPurpose::TotalOrder,
                        PreparedLexicalSemanticSource::RootedResident(left_source),
                        PreparedLexicalSemanticSource::RootedResident(right_source),
                        1,
                        &mut failure_work_charged,
                        None,
                    )
                    .map_err(|rejection| match rejection {
                        PreparedLexicalSemanticWorkspaceRejection::PublicationChanged => {
                            PreparedMapUpdateSemanticPlanRejection::SourceChanged
                        }
                        PreparedLexicalSemanticWorkspaceRejection::Allocation => {
                            PreparedMapUpdateSemanticPlanRejection::Allocation
                        }
                        PreparedLexicalSemanticWorkspaceRejection::WorkspaceCapacityMismatch => {
                            PreparedMapUpdateSemanticPlanRejection::Candidate
                        }
                        _ => PreparedMapUpdateSemanticPlanRejection::Candidate,
                    })
            })();
            self.map_schedules
                .get_mut(schedule_index)
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                .order_semantic = semantic;
            let progress = progress?;
            match progress {
                PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged: _ } => {
                    work_charged = work_charged.saturating_add(1);
                    return Ok((
                        PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule,
                        work_charged,
                    ));
                }
                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                    work_charged: _,
                    required_tasks,
                    required_seen,
                } => {
                    return Ok((
                        PreparedRootedSemanticChildPreflight::NeedPairCapacity {
                            required_tasks,
                            required_seen,
                        },
                        work_charged,
                    ));
                }
                PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged: _,
                    result: PreparedLexicalSemanticResult::Ordering(order),
                } => {
                    work_charged = work_charged.saturating_add(1);
                    let schedule = self
                        .map_schedules
                        .get_mut(schedule_index)
                        .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                    if !schedule.order_semantic.is_clear() || order == Ordering::Equal {
                        return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                    }
                    ResidentMapCanonicalSort::finish_heap_compare(
                        &mut schedule.order_phase,
                        &mut schedule.permutation,
                        order,
                    )?;
                }
                _ => return Err(PreparedMapUpdateSemanticPlanRejection::Candidate),
            }
        }
        Ok((
            PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule,
            work_charged,
        ))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "owner, root inventory, entry checkpoint, child role and field stay separately qualified"
    )]
    fn hybrid_base_binding_need(
        &self,
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        parent_role: usize,
        pair: usize,
        side: PreparedMapUpdateHybridEntrySide,
        object: PreparedSemanticObject,
        field: usize,
    ) -> Result<Option<ReachableSemanticBindingNeed>, PreparedMapUpdateSemanticPlanRejection> {
        let parent_word = roots
            .word(parent_role)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)?;
        let descriptor = owner
            .map_update_hamt_descriptor(parent_word)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
        let schedule = self
            .map_schedule_indices
            .get(&parent_role)
            .and_then(|index| self.map_schedules.get(*index))
            .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
            .filter(|schedule| {
                schedule.parent_role == parent_role
                    && schedule.version.matches(descriptor)
                    && schedule.state.entries_are_projectable()
            })
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        let PreparedMapUpdateHybridEntryCheckpoint::Base(checkpoint) = schedule
            .entries
            .get(pair)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
            .checkpoint
        else {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        };
        if schedule.entries.len() != schedule.version.logical_len {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        let selected = descriptor
            .store
            .representation_snapshot_borrowed_entry(
                checkpoint,
                PersistentMapSnapshotDirection::Forward,
            )
            .map_err(map_map_update_plan_rejection)?;
        let PersistentMapSnapshotBorrowedSelection::Selected {
            key,
            value,
            checkpoint: observed,
            ..
        } = selected
        else {
            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
        };
        if observed != checkpoint {
            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
        }
        let root = match side {
            PreparedMapUpdateHybridEntrySide::Key => key,
            PreparedMapUpdateHybridEntrySide::Value => value,
        };
        let _ = schedule
            .bindings
            .prepared_source(descriptor.semantic_plan(), root)
            .map_err(map_map_update_plan_rejection)?;
        schedule
            .bindings
            .binding_need_for_child(descriptor.semantic_plan(), object, field)
            .map_err(map_map_update_plan_rejection)
    }

    fn preflight_hybrid_base_bindings(
        &mut self,
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        target: PreparedMapUpdateSemanticTaskTarget,
    ) -> Result<
        Option<PreparedMapUpdateSemanticBindingCapacity>,
        PreparedMapUpdateSemanticPlanRejection,
    > {
        self.semantic_for_target(target)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        if let (Some(pending), Some(expected_parent_role), Some(expected_target)) = (
            self.pending_binding_need,
            self.pending_binding_parent_role,
            self.pending_binding_task_target,
        ) && expected_target == target
        {
            let mut rederived = None;
            let mut pending_parent_role = None;
            for task_side in [
                PreparedMapUpdateResidentSemanticTaskSide::PairLeft,
                PreparedMapUpdateResidentSemanticTaskSide::PairRight,
                PreparedMapUpdateResidentSemanticTaskSide::HashValue,
            ] {
                let Some((parent_role, pair, side, object, field)) = self
                    .semantic_for_target(target)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                    .pending_hybrid_base_child(task_side)
                else {
                    continue;
                };
                let need = self.hybrid_base_binding_need(
                    owner,
                    roots,
                    parent_role,
                    pair,
                    side,
                    object,
                    field,
                )?;
                if parent_role == expected_parent_role && need == Some(pending) {
                    rederived = need;
                    pending_parent_role = Some(parent_role);
                    break;
                }
            }
            if rederived != Some(pending) {
                return Err(PreparedMapUpdateSemanticPlanRejection::PlanIdentityMismatch);
            }
            let schedule_index = self
                .map_schedule_indices
                .get(&expected_parent_role)
                .copied()
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            let schedule = self
                .map_schedules
                .get_mut(schedule_index)
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                .filter(|schedule| schedule.parent_role == expected_parent_role)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            if schedule.bindings.need_still_requires_capacity(pending) {
                return Ok(Some(match pending.family() {
                    ReachableSemanticBindingFamily::Fragment => {
                        PreparedMapUpdateSemanticBindingCapacity::Fragment
                    }
                    ReachableSemanticBindingFamily::NestedStore => {
                        PreparedMapUpdateSemanticBindingCapacity::NestedStore
                    }
                }));
            }
            let descriptor = pending_parent_role
                .and_then(|role| roots.word(role))
                .and_then(|word| owner.map_update_hamt_descriptor(word))
                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
            schedule
                .bindings
                .bind_need_no_growth(descriptor.semantic_plan(), pending)
                .map_err(map_map_update_plan_rejection)?;
            self.pending_binding_need = None;
            self.pending_binding_parent_role = None;
            self.pending_binding_task_target = None;
        } else if self.pending_binding_need.is_some() {
            return Ok(None);
        }
        for task_side in [
            PreparedMapUpdateResidentSemanticTaskSide::PairLeft,
            PreparedMapUpdateResidentSemanticTaskSide::PairRight,
            PreparedMapUpdateResidentSemanticTaskSide::HashValue,
        ] {
            let Some((parent_role, pair, side, object, field)) = self
                .semantic_for_target(target)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                .pending_hybrid_base_child(task_side)
            else {
                continue;
            };
            let Some(need) = self.hybrid_base_binding_need(
                owner,
                roots,
                parent_role,
                pair,
                side,
                object,
                field,
            )?
            else {
                continue;
            };
            let schedule_index = self
                .map_schedule_indices
                .get(&parent_role)
                .copied()
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            let schedule = self
                .map_schedules
                .get_mut(schedule_index)
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                .filter(|schedule| schedule.parent_role == parent_role)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            if schedule.bindings.need_still_requires_capacity(need) {
                self.pending_binding_need = Some(need);
                self.pending_binding_parent_role = Some(parent_role);
                self.pending_binding_task_target = Some(target);
                return Ok(Some(match need.family() {
                    ReachableSemanticBindingFamily::Fragment => {
                        PreparedMapUpdateSemanticBindingCapacity::Fragment
                    }
                    ReachableSemanticBindingFamily::NestedStore => {
                        PreparedMapUpdateSemanticBindingCapacity::NestedStore
                    }
                }));
            }
            let descriptor = roots
                .word(parent_role)
                .and_then(|word| owner.map_update_hamt_descriptor(word))
                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
            schedule
                .bindings
                .bind_need_no_growth(descriptor.semantic_plan(), need)
                .map_err(map_map_update_plan_rejection)?;
        }
        Ok(None)
    }

    pub(super) fn preflight_rooted_pair_child(
        &mut self,
        owner: &RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        update_generation: u64,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        target: PreparedMapUpdateSemanticTaskTarget,
        allow_root_pair: bool,
    ) -> Result<PreparedRootedSemanticChildPreflight, PreparedMapUpdateSemanticPlanRejection> {
        let mut source = None;
        let mut wire_identity = None;
        self.preflight_rooted_pair_child_in_source(
            owner,
            roots,
            update_generation,
            PreparedLexicalSemanticAuthority::Activated(capability),
            target,
            allow_root_pair,
            &mut source,
            &mut wire_identity,
            None,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the invocation lends its original reader and wire snapshot explicitly"
    )]
    pub(super) fn preflight_rooted_pair_child_in_source<'owner>(
        &mut self,
        owner: &'owner RegionSetOwner,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        update_generation: u64,
        authority: PreparedLexicalSemanticAuthority<'_, '_>,
        target: PreparedMapUpdateSemanticTaskTarget,
        allow_root_pair: bool,
        source: &mut Option<LiveB5Source<'owner>>,
        wire_identity: &mut Option<(Atom, u32)>,
        mut parent_projection_cache: Option<&mut RootedSemanticParentProjectionCache>,
    ) -> Result<PreparedRootedSemanticChildPreflight, PreparedMapUpdateSemanticPlanRejection> {
        // Acquire the reader and wire snapshot after the first child's root
        // role validation, never on a capacity-only return. Both remain local
        // to this immutable invocation and are dropped before any yield.
        if let Some(family) = self.preflight_hybrid_base_bindings(owner, roots, target)? {
            return Ok(PreparedRootedSemanticChildPreflight::NeedBindingCapacity(
                family,
            ));
        }
        let mut children = self
            .semantic_for_target(target)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
            .pending_rooted_resident_children();
        if children.iter().all(Option::is_none) {
            if let Some(progress) =
                self.preflight_rooted_hash_entry(owner, roots, target, source, wire_identity)?
            {
                return Ok(progress);
            }
            return Ok(PreparedRootedSemanticChildPreflight::Ready);
        }
        if source.is_none() {
            *source = Some(
                LiveB5Source::open_region_set_detach(owner)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
                    .map_err(map_map_update_plan_rejection)?,
            );
        }
        let opened = source.as_ref().expect("opened resident source");
        if wire_identity.is_none() {
            *wire_identity = Some(
                opened
                    .marker()
                    .current_vm_wire_identity()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
                    .map_err(map_map_update_plan_rejection)?,
            );
        }
        let identity = wire_identity.as_ref().expect("captured wire identity");
        loop {
            let mut rebound = false;
            for (task, parent_role, field) in children.iter().flatten().copied() {
                let parent_word = roots
                    .word(parent_role)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::RoleMismatch)?;
                let source = LiveRegionSemanticSource {
                    owner,
                    source: LiveRegionSemanticStorage::Borrowed(opened),
                    root: parent_word,

                    wire_identity: std::cell::OnceCell::from(Ok(identity.clone())),
                };
                let project_parent = || {
                    let (parent_value, hybrid_descriptor) = source
                        .root_value_with_hybrid_descriptor()
                        .map_err(map_map_update_plan_rejection)?;
                    let SemanticValue::Object(parent) = parent_value else {
                        return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                    };
                    Ok((parent, hybrid_descriptor))
                };
                let (parent, hybrid_descriptor) = if let Some(cache) =
                    parent_projection_cache.as_deref_mut()
                {
                    cache.get_or_project(parent_role, parent_word, project_parent, |reference| {
                        owner
                            .project_hamt_descriptor_in_source(reference, Some(opened))
                            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
                            .map_err(map_map_update_plan_rejection)
                    })?
                } else {
                    project_parent()?
                };
                let loader_order = matches!(
                    self.semantic_for_target(target)
                        .and_then(|semantic| semantic.operation.as_ref())
                        .map(|operation| operation.purpose),
                    Some(
                        PreparedLexicalSemanticPurpose::LoaderMapKeyOrder
                            | PreparedLexicalSemanticPurpose::FlatMapKeyOrder,
                    )
                );
                let mut map_checkpoint = None;
                let word = if let Some((root, pair_count)) = source
                    .direct_hamt_root(parent)
                    .map_err(map_map_update_plan_rejection)?
                {
                    let physical = self.semantic_for_target(target).is_some_and(|semantic| {
                        semantic.is_physical_map_child(task, parent_role, field)
                    });
                    let order = if physical {
                        PreparedResidentMapSnapshotOrder::Representation
                    } else {
                        PreparedResidentMapSnapshotOrder::ExactKey
                    };
                    let pair = field % pair_count;
                    let side = if field < pair_count {
                        PreparedMapUpdateHybridEntrySide::Key
                    } else {
                        PreparedMapUpdateHybridEntrySide::Value
                    };
                    if field >= pair_count.saturating_mul(2) {
                        return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                    }
                    if physical {
                        let request = PreparedMapUpdateDirectHamtSnapshotRequest {
                            parent_role,
                            pair_count,
                            position: pair,
                            order,
                            direction: RegionSetPersistentMapSnapshotDirection::Forward,
                        };
                        if self
                            .pending_direct_hamt_snapshot
                            .is_some_and(|pending| pending != request)
                        {
                            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                        }
                        if self.direct_snapshot(parent_role, order).is_none() {
                            self.pending_direct_hamt_snapshot = Some(request);
                            return Ok(
                                PreparedRootedSemanticChildPreflight::NeedHybridScheduleCapacity,
                            );
                        }
                        // Admission reserves the cursor seat but retains its
                        // receipt. Consume it only after this checked source
                        // re-enters physical traversal, before nested maps can
                        // request their own canonical facet.
                        self.pending_direct_hamt_snapshot = None;
                        let snapshot = self
                            .direct_snapshot_mut(parent_role, order)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                        if snapshot.pair_count != pair_count {
                            return Err(PreparedMapUpdateSemanticPlanRejection::SourceChanged);
                        }
                        if snapshot.representation_position != Some(pair) {
                            if snapshot
                                .representation_position
                                .is_some_and(|position| pair < position)
                            {
                                snapshot.cursor = DirectHamtPairCursor::new(pair_count);
                                snapshot.discovered = 0;
                                snapshot.representation_position = None;
                                snapshot.representation_entry = None;
                            }
                            let (_, checkpoint) = snapshot
                                .cursor
                                .next_pair_with_checkpoint(&source.source, root)
                                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                            snapshot.representation_position = Some(snapshot.discovered);
                            snapshot.discovered += 1;
                            snapshot.representation_entry =
                                Some(PreparedMapUpdateDirectHamtSnapshotEntry {
                                    checkpoint,
                                    key_role: None,
                                    value_role: None,
                                });
                            if snapshot.representation_position != Some(pair) {
                                return Ok(
                                    PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule,
                                );
                            }
                        }
                    } else {
                        let mut direct_source =
                            Some(LiveB5Source::open_region_set_detach(owner).map_err(|_| {
                                PreparedMapUpdateSemanticPlanRejection::SourceChanged
                            })?);
                        let mut direct_wire_identity = None;
                        let progress = self.step_direct_hamt_snapshot(
                            owner,
                            roots,
                            update_generation,
                            authority,
                            parent_role,
                            root,
                            pair_count,
                            0,
                            RegionSetPersistentMapSnapshotDirection::Forward,
                            RegionSetPersistentMapSnapshotRole::Key,
                            order,
                            1,
                            &mut direct_source,
                            &mut direct_wire_identity,
                        )?;
                        match progress {
                            PreparedResidentMapSnapshotProgress::Ready { .. } => {}
                            PreparedResidentMapSnapshotProgress::Pending { .. } => {
                                return Ok(
                                    PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule,
                                );
                            }
                            PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                                required_tasks,
                                required_seen,
                                ..
                            } => {
                                return Ok(
                                    PreparedRootedSemanticChildPreflight::NeedPairCapacity {
                                        required_tasks,
                                        required_seen,
                                    },
                                );
                            }
                            PreparedResidentMapSnapshotProgress::NeedBindingCapacity {
                                family,
                                ..
                            } => {
                                return Ok(
                                    PreparedRootedSemanticChildPreflight::NeedBindingCapacity(
                                        family,
                                    ),
                                );
                            }
                            PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                                need,
                                ..
                            } => {
                                return Ok(PreparedRootedSemanticChildPreflight::NeedResidentRoot(
                                    need,
                                ));
                            }
                            PreparedResidentMapSnapshotProgress::NeedScheduleCapacity {
                                ..
                            } => return Ok(
                                PreparedRootedSemanticChildPreflight::NeedHybridScheduleCapacity,
                            ),
                            _ => return Err(PreparedMapUpdateSemanticPlanRejection::Candidate),
                        }
                    }
                    let snapshot = self
                        .direct_snapshot(parent_role, order)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                    let entry = match order {
                        PreparedResidentMapSnapshotOrder::Representation => {
                            snapshot.representation_entry.as_ref()
                        }
                        PreparedResidentMapSnapshotOrder::ExactKey => snapshot.ordered_entry(pair),
                    }
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                    map_checkpoint = Some((pair_count, entry.checkpoint));
                    let words = entry
                        .checkpoint
                        .pair(&source.source, root, pair_count)
                        .map_err(|_| PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                    words[match side {
                        PreparedMapUpdateHybridEntrySide::Key => 0,
                        PreparedMapUpdateHybridEntrySide::Value => 1,
                    }]
                } else {
                    match parent {
                        LiveSemanticObject::Resident(LiveResidentSemanticObject::Descriptor(
                            reference,
                        )) if reference.kind == DescriptorRecordKind::HamtMap => {
                            let purpose = self
                                .semantic_for_target(target)
                                .and_then(|semantic| semantic.operation.as_ref())
                                .map(|operation| operation.purpose)
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                            // Lookup visits the outer map in checkpoint order. A
                            // composite key's own maps still need canonical order
                            // for exact structural comparison.
                            let outer_lookup_map =
                                self.semantic_for_target(target).is_some_and(|semantic| {
                                    semantic.is_physical_map_child(task, parent_role, field)
                                });
                            let mode = match purpose {
                                PreparedLexicalSemanticPurpose::ExactHash => {
                                    PreparedMapUpdateHybridScheduleMode::UnorderedHash
                                }
                                PreparedLexicalSemanticPurpose::MapMembership
                                | PreparedLexicalSemanticPurpose::GetMapElements
                                    if outer_lookup_map =>
                                {
                                    PreparedMapUpdateHybridScheduleMode::UnorderedHash
                                }
                                PreparedLexicalSemanticPurpose::ExactEquality
                                | PreparedLexicalSemanticPurpose::MapMembership
                                | PreparedLexicalSemanticPurpose::GetMapElements
                                | PreparedLexicalSemanticPurpose::TotalOrder
                                | PreparedLexicalSemanticPurpose::EquivalentEquality
                                | PreparedLexicalSemanticPurpose::ArithmeticOrder
                                | PreparedLexicalSemanticPurpose::FlatMapKeyOrder
                                | PreparedLexicalSemanticPurpose::LoaderMapKeyOrder => {
                                    PreparedMapUpdateHybridScheduleMode::Ordered
                                }
                            };
                            let descriptor = hybrid_descriptor
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?;
                            let pair_count = descriptor
                                .logical_len()
                                .map_err(map_map_update_plan_rejection)?;
                            let (pair, side) = if field < pair_count {
                                (field, PreparedMapUpdateHybridEntrySide::Key)
                            } else {
                                (
                                    field
                                        .checked_sub(pair_count)
                                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?,
                                    PreparedMapUpdateHybridEntrySide::Value,
                                )
                            };
                            match self.step_qualified_hybrid_schedule(
                                descriptor,
                                parent_role,
                                mode,
                                target,
                            )? {
                                PreparedHybridScheduleStep::NeedCapacity => {
                                    return Ok(
                                PreparedRootedSemanticChildPreflight::NeedHybridScheduleCapacity,
                            );
                                }
                                PreparedHybridScheduleStep::Advanced => {
                                    return Ok(
                                    PreparedRootedSemanticChildPreflight::AdvancedHybridSchedule,
                                );
                                }
                                PreparedHybridScheduleStep::Ready => {}
                            }
                            // Only the task that requested this ordering
                            // drives its comparator. A nested comparator may
                            // read an active ancestor's stable entries; the
                            // lexical seen set detects cyclic source graphs.
                            if mode == PreparedMapUpdateHybridScheduleMode::Ordered
                                && self
                                    .map_schedule_indices
                                    .get(&parent_role)
                                    .and_then(|index| self.map_schedules.get(*index))
                                    .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
                                    .is_some_and(|schedule| {
                                        matches!(
                                            schedule.state,
                                            PreparedMapUpdateHybridScheduleState::Order
                                        ) && schedule.requester == target
                                    })
                            {
                                return self.step_hybrid_schedule_order(
                                    owner,
                                    roots,
                                    update_generation,
                                    authority,
                                    parent_role,
                                );
                            }
                            let schedule_index = self
                                .map_schedule_indices
                                .get(&parent_role)
                                .copied()
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                            let (entry, version, pair) = self
                                .map_schedules
                                .get(schedule_index)
                                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
                                .filter(|schedule| {
                                    schedule.parent_role == parent_role
                                && schedule.version.matches(descriptor)
                                && match mode {
                                    PreparedMapUpdateHybridScheduleMode::Ordered => {
                                        schedule.state
                                            == PreparedMapUpdateHybridScheduleState::ReadyOrdered
                                            || matches!(
                                                schedule.state,
                                                PreparedMapUpdateHybridScheduleState::Order
                                            ) && schedule.requester != target
                                                && schedule.order_semantic.is_active()
                                    }
                                    PreparedMapUpdateHybridScheduleMode::UnorderedHash => {
                                        schedule.state.entries_are_projectable()
                                    }
                                }
                                })
                                .and_then(|schedule| {
                                    let pair = if mode
                                        == PreparedMapUpdateHybridScheduleMode::Ordered
                                        && target
                                            != PreparedMapUpdateSemanticTaskTarget::HybridOrder(
                                                parent_role,
                                            ) {
                                        *schedule.permutation.get(pair)?
                                    } else {
                                        pair
                                    };
                                    schedule
                                        .entries
                                        .get(pair)
                                        .copied()
                                        .map(|entry| (entry, schedule.version.clone(), pair))
                                })
                                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                            match entry.checkpoint {
                                PreparedMapUpdateHybridEntryCheckpoint::Base(checkpoint) => {
                                    let borrowed = descriptor
                                        .store
                                        .representation_snapshot_borrowed_entry(
                                            checkpoint,
                                            PersistentMapSnapshotDirection::Forward,
                                        )
                                        .map_err(map_map_update_plan_rejection)?;
                                    let PersistentMapSnapshotBorrowedSelection::Selected {
                                        key,
                                        value,
                                        checkpoint: observed,
                                        ..
                                    } = borrowed
                                    else {
                                        return Err(
                                            PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                                        );
                                    };
                                    if observed != checkpoint {
                                        return Err(
                                            PreparedMapUpdateSemanticPlanRejection::SourceChanged,
                                        );
                                    }
                                    let root = match side {
                                        PreparedMapUpdateHybridEntrySide::Key => key,
                                        PreparedMapUpdateHybridEntrySide::Value => value,
                                    };
                                    let bindings = &mut self
                                        .map_schedules
                                        .get_mut(schedule_index)
                                        .and_then(
                                            PreparedMapUpdateResidentMapScheduleIn::hybrid_mut,
                                        )
                                        .filter(|schedule| schedule.parent_role == parent_role)
                                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                                        .bindings;
                                    if let Some(family) = bindings
                                        .missing_capacity_for_root(descriptor.semantic_plan(), root)
                                        .map_err(map_map_update_plan_rejection)?
                                    {
                                        self.pending_root_binding = Some(family);
                                        self.pending_binding_parent_role = Some(parent_role);
                                        return Ok(
                                    PreparedRootedSemanticChildPreflight::NeedBindingCapacity(
                                        match family {
                                            ReachableSemanticBindingFamily::Fragment => {
                                                PreparedMapUpdateSemanticBindingCapacity::Fragment
                                            }
                                            ReachableSemanticBindingFamily::NestedStore => {
                                                PreparedMapUpdateSemanticBindingCapacity::NestedStore
                                            }
                                        },
                                    ),
                                );
                                    }
                                    bindings
                                        .bind_root_no_growth(descriptor.semantic_plan(), root)
                                        .map_err(map_map_update_plan_rejection)?;
                                    self.pending_root_binding = None;
                                    self.pending_binding_parent_role = None;
                                    if !self
                                        .semantic_for_target_mut(target)
                                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                                        .bind_rooted_resident_child_value(
                                            task,
                                            parent_role,
                                            field,
                                            PreparedLexicalSemanticValueLocus::HybridBaseRoot {
                                                parent_role,
                                                pair,
                                                side,
                                            },
                                        )
                                    {
                                        return Err(
                                            PreparedMapUpdateSemanticPlanRejection::Candidate,
                                        );
                                    }
                                    rebound = true;
                                    break;
                                }
                                PreparedMapUpdateHybridEntryCheckpoint::Overlay(checkpoint) => {
                                    let role = match side {
                                        PreparedMapUpdateHybridEntrySide::Key => entry.key_role,
                                        PreparedMapUpdateHybridEntrySide::Value => entry.value_role,
                                    };
                                    if let Some(role) = role {
                                        if !self
                                            .semantic_for_target_mut(target)
                                            .ok_or(
                                                PreparedMapUpdateSemanticPlanRejection::Candidate,
                                            )?
                                            .bind_rooted_resident_child(
                                                task,
                                                parent_role,
                                                field,
                                                role,
                                            )
                                        {
                                            return Err(
                                                PreparedMapUpdateSemanticPlanRejection::Candidate,
                                            );
                                        }
                                        rebound = true;
                                        break;
                                    }
                                    let need = PreparedMapUpdateResidentSemanticRootNeed {
                                    update_generation,
                                    source_role: parent_role,
                                    locus:
                                        PreparedMapUpdateResidentSemanticRootLocus::HybridEntry {
                                            parent_role,
                                            field,
                                            pair,
                                            pair_count,
                                            side,
                                            checkpoint:
                                                PreparedMapUpdateHybridEntryCheckpoint::Overlay(
                                                    checkpoint,
                                                ),
                                            version,
                                            task,
                                            target,
                                        },
                                };
                                    self.pending_resident_root = Some(need.clone());
                                    return Ok(
                                        PreparedRootedSemanticChildPreflight::NeedResidentRoot(
                                            need,
                                        ),
                                    );
                                }
                            };
                        }
                        LiveSemanticObject::Resident(resident) => if loader_order {
                            source.resident_loader_field_word(resident, field)
                        } else {
                            source.resident_field_word(resident, field)
                        }
                        .map_err(map_map_update_plan_rejection)?,
                        LiveSemanticObject::Store { .. } => continue,
                    }
                };
                let child = source
                    .word_value(word)
                    .map_err(map_map_update_plan_rejection)?;
                let SemanticValue::Object(object) = child else {
                    if let Some((pair_count, checkpoint)) = map_checkpoint {
                        let side = if field < pair_count {
                            PreparedMapUpdateHybridEntrySide::Key
                        } else {
                            PreparedMapUpdateHybridEntrySide::Value
                        };
                        if !self
                            .semantic_for_target_mut(target)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                            .bind_rooted_resident_child_value(
                                task,
                                parent_role,
                                field,
                                PreparedLexicalSemanticValueLocus::DirectHamtScalar {
                                    parent_role,
                                    pair_count,
                                    checkpoint,
                                    side,
                                },
                            )
                        {
                            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                        }
                        rebound = true;
                        break;
                    }
                    continue;
                };
                if let Some(canonical) = self.resident_identities.get(&object).copied() {
                    if !self
                        .semantic_for_target_mut(target)
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                        .bind_rooted_resident_child(task, parent_role, field, canonical)
                    {
                        return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                    }
                    rebound = true;
                    break;
                }
                if map_checkpoint.is_none()
                    && allow_root_pair
                    && target == PreparedMapUpdateSemanticTaskTarget::Main
                    && task == PreparedMapUpdateResidentSemanticTaskSide::PairLeft
                    && matches!(object, LiveSemanticObject::Resident(_))
                    && self.resident_identity_has_spare_for(2)
                    && children[2].is_none()
                    && children[3].is_none()
                    && let Some((
                        PreparedMapUpdateResidentSemanticTaskSide::PairRight,
                        sibling_parent_role,
                        sibling_field,
                    )) = children
                        .iter()
                        .flatten()
                        .copied()
                        .find(|(sibling_task, _, _)| {
                            *sibling_task == PreparedMapUpdateResidentSemanticTaskSide::PairRight
                        })
                    && let Some(sibling_object) =
                        roots
                            .word(sibling_parent_role)
                            .and_then(|sibling_parent_word| {
                                let sibling_source = LiveRegionSemanticSource {
                                    owner,
                                    source: LiveRegionSemanticStorage::Borrowed(opened),
                                    root: sibling_parent_word,

                                    wire_identity: std::cell::OnceCell::from(Ok(identity.clone())),
                                };
                                let (parent, _) =
                                    sibling_source.root_value_with_hybrid_descriptor().ok()?;
                                let SemanticValue::Object(LiveSemanticObject::Resident(
                                    sibling_resident,
                                )) = parent
                                else {
                                    return None;
                                };
                                let sibling_word = if loader_order {
                                    sibling_source
                                        .resident_loader_field_word(sibling_resident, sibling_field)
                                } else {
                                    sibling_source
                                        .resident_field_word(sibling_resident, sibling_field)
                                }
                                .ok()?;
                                match sibling_source.word_value(sibling_word).ok()? {
                                    SemanticValue::Object(object) => Some(object),
                                    _ => None,
                                }
                            })
                    && matches!(sibling_object, LiveSemanticObject::Resident(_))
                    && sibling_object != object
                    && !self.resident_identities.contains_key(&sibling_object)
                {
                    let left_need = PreparedMapUpdateResidentSemanticRootNeed {
                        update_generation,
                        source_role: parent_role,
                        locus: PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                            parent_role,
                            field,
                            map_checkpoint,
                            loader_order,
                            task,
                            target,
                        },
                    };
                    let right_need = PreparedMapUpdateResidentSemanticRootNeed {
                        update_generation,
                        source_role: sibling_parent_role,
                        locus: PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                            parent_role: sibling_parent_role,
                            field: sibling_field,
                            map_checkpoint: None,
                            loader_order,
                            task: PreparedMapUpdateResidentSemanticTaskSide::PairRight,
                            target,
                        },
                    };
                    return Ok(PreparedRootedSemanticChildPreflight::NeedResidentRootPair(
                        [left_need, right_need],
                    ));
                }
                if !self.resident_identity_has_spare() {
                    return Err(PreparedMapUpdateSemanticPlanRejection::Allocation);
                }
                let need = PreparedMapUpdateResidentSemanticRootNeed {
                    update_generation,
                    source_role: parent_role,
                    locus: PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                        parent_role,
                        field,
                        map_checkpoint,
                        loader_order,
                        task,
                        target,
                    },
                };
                self.pending_resident_root = Some(need.clone());
                return Ok(PreparedRootedSemanticChildPreflight::NeedResidentRoot(need));
            }
            if !rebound {
                return Ok(PreparedRootedSemanticChildPreflight::Ready);
            }
            if let Some(family) = self.preflight_hybrid_base_bindings(owner, roots, target)? {
                return Ok(PreparedRootedSemanticChildPreflight::NeedBindingCapacity(
                    family,
                ));
            }
            children = self
                .semantic_for_target(target)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
                .pending_rooted_resident_children();
            if children.iter().all(Option::is_none) {
                if let Some(progress) =
                    self.preflight_rooted_hash_entry(owner, roots, target, source, wire_identity)?
                {
                    return Ok(progress);
                }
                return Ok(PreparedRootedSemanticChildPreflight::Ready);
            }
        }
    }

    /// Bind one fulfilled descendant root to the exact unchanged semantic task.
    #[must_use]
    pub fn expects_resident_semantic_root(
        &self,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> bool {
        self.pending_resident_root
            .as_ref()
            .is_some_and(|pending| pending.matches(need))
            && self.pending_resident_role.is_none()
            && self.pending_resident_root_after_pair.is_none()
            && self.pending_resident_role_after_pair.is_none()
    }

    /// Report whether these two exact immediate children are the pending
    /// left and right values of the same resident comparison task.
    #[must_use]
    pub fn expects_resident_semantic_root_pair(
        &self,
        needs: &[PreparedMapUpdateResidentSemanticRootNeed; 2],
    ) -> bool {
        if self.pending_resident_root.is_some()
            || self.pending_resident_role.is_some()
            || self.pending_resident_root_after_pair.is_some()
            || self.pending_resident_role_after_pair.is_some()
            || self.pending_resident_identity_capacity
            || self.receipt_update_generation != Some(needs[0].update_generation)
        {
            return false;
        }
        let children = self.semantic.pending_rooted_resident_children();
        let [
            Some((PreparedMapUpdateResidentSemanticTaskSide::PairLeft, left_parent, left_field)),
            Some((PreparedMapUpdateResidentSemanticTaskSide::PairRight, right_parent, right_field)),
            None,
            None,
        ] = children
        else {
            return false;
        };
        let matches_need =
            |need: &PreparedMapUpdateResidentSemanticRootNeed,
             parent_role: usize,
             field: usize,
             task: PreparedMapUpdateResidentSemanticTaskSide| {
                need.source_role == parent_role
                    && matches!(
                        &need.locus,
                        PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                            parent_role: need_parent,
                            field: need_field,
                            task: need_task,
                            target: PreparedMapUpdateSemanticTaskTarget::Main,
                            ..
                        } if *need_parent == parent_role
                            && *need_field == field
                            && *need_task == task
                    )
            };
        needs[0].update_generation == needs[1].update_generation
            && matches_need(
                &needs[0],
                left_parent,
                left_field,
                PreparedMapUpdateResidentSemanticTaskSide::PairLeft,
            )
            && matches_need(
                &needs[1],
                right_parent,
                right_field,
                PreparedMapUpdateResidentSemanticTaskSide::PairRight,
            )
    }

    /// Downgrade one exact, unadvanced root pair to its left root need.
    ///
    /// The semantic Values task is unchanged. This lets the existing singular
    /// admission make progress when the root holder can reserve one slot but
    /// cannot reserve both slots atomically. The right child is rediscovered
    /// after the left root is bound.
    ///
    /// # Errors
    ///
    /// Returns `Candidate` when `needs` does not name the exact unadvanced
    /// left and right root pair pending in this plan.
    pub fn downgrade_resident_semantic_root_pair_to_single(
        &mut self,
        needs: &[PreparedMapUpdateResidentSemanticRootNeed; 2],
    ) -> Result<PreparedMapUpdateResidentSemanticRootNeed, PreparedMapUpdateSemanticPlanRejection>
    {
        if !self.expects_resident_semantic_root_pair(needs) {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        let need = needs[0].clone();
        self.pending_resident_root = Some(need.clone());
        Ok(need)
    }

    /// Bind both children of one exact Values task after paired root admission.
    ///
    /// The needs must be the source-ordered left and right `ObjectField`
    /// children returned by one pending comparison, and the child roles must
    /// be the two contiguous semantic-root slots admitted for them.
    ///
    /// # Errors
    ///
    /// Returns `Candidate` when the pair is not the exact pending main-task
    /// left and right values, when the child roles are not contiguous slots
    /// starting at two or later, or when either binding no longer matches the
    /// active task. The plan is cleared if only one child binding succeeds.
    pub fn bind_resident_semantic_root_pair(
        &mut self,
        needs: &[PreparedMapUpdateResidentSemanticRootNeed; 2],
        child_roles: [usize; 2],
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if !self.expects_resident_semantic_root_pair(needs)
            || child_roles[0] < 2
            || child_roles[0].checked_add(1) != Some(child_roles[1])
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        let [
            PreparedMapUpdateResidentSemanticRootNeed {
                locus:
                    PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                        parent_role: left_parent,
                        field: left_field,
                        task: PreparedMapUpdateResidentSemanticTaskSide::PairLeft,
                        target: PreparedMapUpdateSemanticTaskTarget::Main,
                        ..
                    },
                ..
            },
            PreparedMapUpdateResidentSemanticRootNeed {
                locus:
                    PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                        parent_role: right_parent,
                        field: right_field,
                        task: PreparedMapUpdateResidentSemanticTaskSide::PairRight,
                        target: PreparedMapUpdateSemanticTaskTarget::Main,
                        ..
                    },
                ..
            },
        ] = needs
        else {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        };
        let left_bound = self.semantic.bind_rooted_resident_child(
            PreparedMapUpdateResidentSemanticTaskSide::PairLeft,
            *left_parent,
            *left_field,
            child_roles[0],
        );
        let right_bound = self.semantic.bind_rooted_resident_child(
            PreparedMapUpdateResidentSemanticTaskSide::PairRight,
            *right_parent,
            *right_field,
            child_roles[1],
        );
        if !left_bound || !right_bound {
            self.clear();
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        self.pending_resident_root = Some(needs[0].clone());
        self.pending_resident_role = Some(child_roles[0]);
        self.pending_resident_root_after_pair = Some(needs[1].clone());
        self.pending_resident_role_after_pair = Some(child_roles[1]);
        Ok(())
    }

    /// Bind one fulfilled descendant root to the exact unchanged semantic task.
    ///
    /// # Errors
    ///
    /// Returns a rejection if the pending need or child role cannot be joined
    /// to the exact snapshot, Hybrid entry, or active semantic task.
    ///
    /// # Panics
    ///
    /// Panics if a prevalidated Hybrid binding loses its retained schedule
    /// entry before the final binding update.
    pub fn bind_resident_semantic_root(
        &mut self,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
        child_role: usize,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if self.pending_resident_role.is_some()
            || self.pending_resident_root_after_pair.is_some()
            || self.pending_resident_role_after_pair.is_some()
            || self
                .pending_resident_root
                .as_ref()
                .is_none_or(|pending| !pending.matches(need))
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        if let PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate {
            receipt,
            candidate,
        } = &need.locus
        {
            let query = self
                .routed_lookup
                .as_mut()
                .filter(|query| {
                    query.generation == need.update_generation
                        && query.map_role == need.source_role
                        && matches!(query.source, PreparedRoutedMapLookupSource::Direct {
                        candidates: Some(saved), ..
                    } if saved == *receipt)
                        && matches!(query.stage, PreparedRoutedMapLookupStage::Collision {
                        hash, candidate: saved_candidate,
                    } if hash == receipt.hash && saved_candidate == *candidate)
                        && query.candidate_role.is_none()
                })
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            query.candidate_role = Some(child_role);
            self.pending_resident_role = Some(child_role);
            return Ok(());
        }
        if let PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate {
            hash,
            candidate,
            ..
        } = &need.locus
        {
            let query = self.routed_lookup.as_mut().filter(|query| {
                query.generation == need.update_generation && query.map_role == need.source_role
                    && matches!(query.stage, PreparedRoutedMapLookupStage::Collision { hash: saved_hash, candidate: saved_candidate }
                        if saved_hash == hash.get() && saved_candidate == *candidate)
                    && query.candidate_role.is_none()
            }).ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            query.candidate_role = Some(child_role);
            self.pending_resident_role = Some(child_role);
            return Ok(());
        }
        if let PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry {
            parent_role,
            pair,
            pair_count,
            order,
            side,
        } = &need.locus
        {
            let entry = self
                .flat_snapshot_entry
                .as_mut()
                .filter(|entry| {
                    entry.parent_role == *parent_role
                        && entry.pair == *pair
                        && entry.pair_count == *pair_count
                        && entry.order == *order
                })
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            let role = entry.role_mut(*side);
            if role.is_some() {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            *role = Some(child_role);
            self.pending_resident_role = Some(child_role);
            return Ok(());
        }
        if let PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
            parent_role,
            pair,
            pair_count,
            order,
            checkpoint,
            side,
        } = &need.locus
        {
            let entry = self
                .direct_snapshot_entry_mut(*parent_role, *order, *pair, *pair_count, *checkpoint)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            let role = match side {
                PreparedMapUpdateHybridEntrySide::Key => &mut entry.key_role,
                PreparedMapUpdateHybridEntrySide::Value => &mut entry.value_role,
            };
            if role.is_some() {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            *role = Some(child_role);
            self.pending_resident_role = Some(child_role);
            return Ok(());
        }
        if let PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry {
            parent_role,
            pair,
            pair_count,
            side,
            checkpoint,
            version,
        } = &need.locus
        {
            let PreparedMapUpdateHybridEntryCheckpoint::Overlay(_) = checkpoint else {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            };
            if (*pair_count != version.logical_len
                && !(*pair_count == 1 && checkpoint.is_selected_iteration()))
                || *pair >= *pair_count
            {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            let entry = self
                .map_schedule_indices
                .get(parent_role)
                .and_then(|index| self.map_schedules.get_mut(*index))
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                .filter(|schedule| {
                    schedule.parent_role == *parent_role
                        && schedule.requester == PreparedMapUpdateSemanticTaskTarget::Snapshot
                        && schedule.version.same_action_receipt(version)
                        && schedule.state.entries_are_projectable()
                        && schedule.entries.len() == *pair_count
                })
                .and_then(|schedule| schedule.entries.get_mut(*pair))
                .filter(|entry| entry.checkpoint == *checkpoint)
                .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
            let role = match side {
                PreparedMapUpdateHybridEntrySide::Key => &mut entry.key_role,
                PreparedMapUpdateHybridEntrySide::Value => &mut entry.value_role,
            };
            if role.is_some() {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
            *role = Some(child_role);
            self.pending_resident_role = Some(child_role);
            return Ok(());
        }
        let (parent_role, field, task, target, hybrid_entry) = match &need.locus {
            PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                parent_role,
                field,
                task,
                target,
                ..
            } => (*parent_role, *field, *task, *target, None),
            PreparedMapUpdateResidentSemanticRootLocus::HybridEntry {
                parent_role,
                field,
                pair,
                pair_count,
                side,
                checkpoint,
                version,
                task,
                target,
            } => {
                let PreparedMapUpdateHybridEntryCheckpoint::Overlay(_) = checkpoint else {
                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                };
                if (*pair_count != version.logical_len
                    && !(*pair_count == 1 && checkpoint.is_selected_iteration()))
                    || *pair >= *pair_count
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                }
                let field = *field;
                let schedule_index = self
                    .map_schedule_indices
                    .get(parent_role)
                    .copied()
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                let schedule = self
                    .map_schedules
                    .get(schedule_index)
                    .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
                    .filter(|schedule| {
                        schedule.parent_role == *parent_role
                            && schedule.version.same_action_receipt(version)
                            && schedule.state.entries_are_projectable()
                            && schedule.entries.len() == *pair_count
                    })
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                let entry = schedule
                    .entries
                    .get(*pair)
                    .filter(|entry| entry.checkpoint == *checkpoint)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
                let retained = match side {
                    PreparedMapUpdateHybridEntrySide::Key => entry.key_role,
                    PreparedMapUpdateHybridEntrySide::Value => entry.value_role,
                };
                if retained.is_some() {
                    return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
                }
                (
                    *parent_role,
                    field,
                    *task,
                    *target,
                    Some((schedule_index, *pair, *side)),
                )
            }
            PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate { .. }
            | PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate { .. }
            | PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry { .. }
            | PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry { .. }
            | PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry { .. }
            | PreparedMapUpdateResidentSemanticRootLocus::FlatEntry { .. } => {
                return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
            }
        };
        if !self
            .semantic_for_target_mut(target)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?
            .bind_rooted_resident_child(task, parent_role, field, child_role)
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        if let Some((schedule_index, pair, side)) = hybrid_entry {
            let entry = self
                .map_schedules
                .get_mut(schedule_index)
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                .and_then(|schedule| schedule.entries.get_mut(pair))
                .expect("a validated Hybrid semantic binding remains in place");
            let role = match side {
                PreparedMapUpdateHybridEntrySide::Key => &mut entry.key_role,
                PreparedMapUpdateHybridEntrySide::Value => &mut entry.value_role,
            };
            assert!(role.replace(child_role).is_none());
        }
        self.pending_resident_role = Some(child_role);
        Ok(())
    }

    /// Prove that a published representation snapshot can release its
    /// selected tail child after the result cons commits.
    ///
    /// Scalar children need no identity cleanup. An isolated Direct
    /// representation snapshot can also retire its final compound identity:
    /// its original map and committed output cons retain the graph.
    #[must_use]
    pub fn can_retire_snapshot_root(
        &self,
        parent_role: usize,
        position: usize,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        entry: PreparedResidentMapSnapshotEntry,
        semantic_root_count: usize,
    ) -> bool {
        let child_role = match role {
            RegionSetPersistentMapSnapshotRole::Key => entry.key_role,
            RegionSetPersistentMapSnapshotRole::Value => entry.value_role,
            RegionSetPersistentMapSnapshotRole::Association => return false,
        };
        if semantic_root_count == 0
            || self.pending_resident_role.is_some()
            || self.pending_resident_root.is_some()
        {
            return false;
        }
        let has_identity = self.resident_roles.contains(&semantic_root_count);
        if let Some(schedule) = self
            .map_schedule_indices
            .get(&parent_role)
            .and_then(|index| self.map_schedules.get(*index))
            .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
            .filter(|schedule| {
                schedule.parent_role == parent_role
                    && schedule.requester == PreparedMapUpdateSemanticTaskTarget::Snapshot
                    && schedule.mode == PreparedMapUpdateHybridScheduleMode::UnorderedHash
                    && schedule.state == PreparedMapUpdateHybridScheduleState::ReadyUnordered
            })
        {
            let pair = match direction {
                RegionSetPersistentMapSnapshotDirection::Forward => position,
                RegionSetPersistentMapSnapshotDirection::Reverse => {
                    let Some(pair) = position
                        .checked_add(1)
                        .and_then(|visited| schedule.entries.len().checked_sub(visited))
                    else {
                        return false;
                    };
                    pair
                }
            };
            return !has_identity
                && schedule.entries.get(pair).is_some_and(|selected| {
                    matches!(
                        selected.checkpoint,
                        PreparedMapUpdateHybridEntryCheckpoint::Overlay(_)
                    ) && entry.checkpoint == Some(selected.checkpoint)
                        && child_role == Some(semantic_root_count)
                        && selected.key_role == entry.key_role
                        && selected.value_role == entry.value_role
                });
        }
        if has_identity {
            // Representation-only field publication leaves no comparator,
            // lookup, binding, or earlier role depending on this final child.
            // The original map and committed cons retain the actual graph.
            if self.resident_roles.as_slice() != [parent_role, semantic_root_count]
                || self.resident_identities.len() != 2
                || !self
                    .resident_identities
                    .values()
                    .any(|role| *role == parent_role)
                || !self
                    .resident_identities
                    .values()
                    .any(|role| *role == semantic_root_count)
                || self.receipt_source
                    != Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(
                        parent_role,
                    ))
                || self.receipt_pair.is_some()
                || self.routed_lookup.is_some()
                || self.candidate.is_some()
                || !self.semantic.is_clear()
                || !self.bindings.is_empty()
                || !self.cancellation_bindings.is_empty()
                || self.pending_resident_root_after_pair.is_some()
                || self.pending_resident_role_after_pair.is_some()
                || self.pending_resident_identity_capacity
                || self.pending_direct_hamt_snapshot.is_some()
                || self.pending_hybrid_schedule.is_some()
                || self.pending_binding_parent_role.is_some()
                || self.pending_binding_task_target.is_some()
                || self.pending_root_binding.is_some()
                || self.pending_binding_need.is_some()
                || self.map_schedules.len() != 1
                || self.map_schedule_indices.len() != 1
                || self.direct_schedule(parent_role).is_none_or(|schedule| {
                    schedule.selected.is_some()
                        || schedule.canonical.is_some()
                        || !schedule.order_semantic.is_clear()
                })
                || match role {
                    RegionSetPersistentMapSnapshotRole::Key => entry.value_role.is_some(),
                    RegionSetPersistentMapSnapshotRole::Value => entry.key_role.is_some(),
                    RegionSetPersistentMapSnapshotRole::Association => true,
                }
            {
                return false;
            }
        }
        self.direct_snapshot(
            parent_role,
            PreparedResidentMapSnapshotOrder::Representation,
        )
        .filter(|snapshot| {
            snapshot.parent_role == parent_role
                && snapshot.order == PreparedResidentMapSnapshotOrder::Representation
                && snapshot.direction == direction
                && (!has_identity
                    || matches!(snapshot.phase, ResidentMapSchedulePhase::Discover)
                        && snapshot.entries.is_empty()
                        && snapshot.permutation.is_empty())
        })
        .and_then(|snapshot| {
            snapshot
                .representation_entry
                .filter(|_| snapshot.representation_position == Some(position))
        })
        .is_some_and(|selected| {
            entry.checkpoint.is_none()
                && child_role == Some(semantic_root_count)
                && selected.key_role == entry.key_role
                && selected.value_role == entry.value_role
        })
    }

    /// Complete the prevalidated snapshot-root retirement after result publication.
    /// The caller's move-only snapshot step carries the precommit proof.
    ///
    /// # Panics
    ///
    /// Panics if the supplied retirement proof does not match the retained
    /// schedule, selected entry, direction, and semantic-root count.
    pub fn retire_published_snapshot_root(
        &mut self,
        parent_role: usize,
        position: usize,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        entry: PreparedResidentMapSnapshotEntry,
        semantic_root_count: usize,
    ) {
        assert!(self.can_retire_snapshot_root(
            parent_role,
            position,
            direction,
            role,
            entry,
            semantic_root_count,
        ));
        if self.resident_roles.last() == Some(&semantic_root_count) {
            self.resident_identities
                .retain(|_, role| *role != semantic_root_count);
            self.resident_roles.pop();
        }
        if let Some(schedule_index) = self
            .map_schedule_indices
            .get(&parent_role)
            .copied()
            .filter(|index| self.map_schedules[*index].hybrid().is_some())
        {
            let schedule = self.map_schedules[schedule_index]
                .hybrid_mut()
                .expect("the selected Hybrid schedule remains in place");
            let pair = match direction {
                RegionSetPersistentMapSnapshotDirection::Forward => position,
                RegionSetPersistentMapSnapshotDirection::Reverse => {
                    schedule.entries.len() - position - 1
                }
            };
            match role {
                RegionSetPersistentMapSnapshotRole::Key => schedule.entries[pair].key_role = None,
                RegionSetPersistentMapSnapshotRole::Value => {
                    schedule.entries[pair].value_role = None
                }
                RegionSetPersistentMapSnapshotRole::Association => {
                    unreachable!("retirement proof rejects associations")
                }
            }
        } else {
            let snapshot = self
                .direct_snapshot_mut(
                    parent_role,
                    PreparedResidentMapSnapshotOrder::Representation,
                )
                .filter(|snapshot| {
                    snapshot.parent_role == parent_role
                        && snapshot.order == PreparedResidentMapSnapshotOrder::Representation
                        && snapshot.direction == direction
                        && snapshot.representation_position == Some(position)
                })
                .expect("the validated Direct HAMT field remains selected");
            let selected = snapshot
                .representation_entry
                .as_mut()
                .expect("the validated Direct HAMT entry remains selected");
            let retired = match role {
                RegionSetPersistentMapSnapshotRole::Key => selected.key_role.take(),
                RegionSetPersistentMapSnapshotRole::Value => selected.value_role.take(),
                RegionSetPersistentMapSnapshotRole::Association => {
                    unreachable!("retirement proof rejects associations")
                }
            };
            assert_eq!(retired, Some(semantic_root_count));
        }
    }

    /// Select a bounded source-free scalar snapshot prefix. Physical qualification
    /// and scalar admission remain with the stopped RegionSet owner.
    ///
    /// # Errors
    ///
    /// Returns `Candidate` for an invalid batch limit, or `Allocation` if
    /// storage for the selected needs cannot be reserved.
    pub fn prepare_scalar_snapshot_batch(
        &self,
        snapshot_generation: u64,
        parent_role: usize,
        position: usize,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        limit: usize,
    ) -> Result<Option<PreparedResidentScalarSnapshotBatch>, PreparedMapUpdateSemanticPlanRejection>
    {
        if limit == 0 || limit > 64 {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        if self.receipt_update_generation != Some(snapshot_generation)
            || self.receipt_source
                != Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(
                    parent_role,
                ))
            || self.pending_resident_role.is_some()
            || self.pending_resident_root.is_some()
        {
            return Ok(None);
        }
        if let Some(snapshot) = self.direct_snapshot(
            parent_role,
            PreparedResidentMapSnapshotOrder::Representation,
        ) {
            if snapshot.direction != direction
                || snapshot.discovered != position
                || snapshot
                    .representation_position
                    .is_some_and(|selected| selected + 1 != position)
                || position >= snapshot.pair_count
                || role == RegionSetPersistentMapSnapshotRole::Association
            {
                return Ok(None);
            }
            return Ok(Some(PreparedResidentScalarSnapshotBatch {
                source_role: parent_role,
                position,
                pair_count: snapshot.pair_count,
                source: PreparedResidentScalarSnapshotSource::Direct {
                    cursor: snapshot.cursor.clone(),
                    role,
                    publication: self
                        .resident_publication
                        .as_ref()
                        .ok_or(PreparedMapUpdateSemanticPlanRejection::SourceChanged)?
                        .clone(),
                },
                limit: limit.min(snapshot.pair_count - position),
            }));
        }
        if role != RegionSetPersistentMapSnapshotRole::Key {
            return Ok(None);
        }
        let Some(schedule) = self
            .map_schedule_indices
            .get(&parent_role)
            .and_then(|index| self.map_schedules.get(*index))
            .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
            .filter(|schedule| {
                schedule.parent_role == parent_role
                    && schedule.requester == PreparedMapUpdateSemanticTaskTarget::Snapshot
                    && schedule.mode == PreparedMapUpdateHybridScheduleMode::UnorderedHash
                    && schedule.state == PreparedMapUpdateHybridScheduleState::ReadyUnordered
                    && schedule.entries.len() == schedule.version.logical_len
            })
        else {
            return Ok(None);
        };
        if position >= schedule.entries.len() {
            return Ok(None);
        }
        let available = schedule.entries.len() - position;
        let mut needs = Vec::new();
        needs
            .try_reserve_exact(limit.min(available))
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        for offset in 0..limit.min(available) {
            let visited = position + offset;
            let pair = match direction {
                RegionSetPersistentMapSnapshotDirection::Forward => visited,
                RegionSetPersistentMapSnapshotDirection::Reverse => {
                    schedule.entries.len() - visited - 1
                }
            };
            let entry = &schedule.entries[pair];
            if !matches!(
                entry.checkpoint,
                PreparedMapUpdateHybridEntryCheckpoint::Overlay(_)
            ) || entry.key_role.is_some()
            {
                break;
            }
            needs.push(PreparedMapUpdateResidentSemanticRootNeed {
                update_generation: snapshot_generation,
                source_role: parent_role,
                locus: PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry {
                    parent_role,
                    pair,
                    pair_count: schedule.entries.len(),
                    side: PreparedMapUpdateHybridEntrySide::Key,
                    checkpoint: entry.checkpoint,
                    version: schedule.version.clone(),
                },
            });
        }
        if needs.is_empty() {
            return Ok(None);
        }
        Ok(Some(PreparedResidentScalarSnapshotBatch {
            source_role: parent_role,
            position,
            pair_count: schedule.entries.len(),
            limit: needs.len(),
            source: PreparedResidentScalarSnapshotSource::Overlay(needs.into_boxed_slice()),
        }))
    }

    /// Publish a committed scalar prefix through its original snapshot owner.
    /// The caller has already committed the matching accumulator.
    pub fn commit_scalar_snapshot_batch(
        &mut self,
        batch: PreparedResidentScalarSnapshotBatch,
        associations: usize,
    ) {
        assert!(associations > 0 && associations <= batch.limit);
        if let PreparedResidentScalarSnapshotSource::Direct { cursor, .. } = batch.source {
            let snapshot = self
                .direct_snapshot_mut(
                    batch.source_role,
                    PreparedResidentMapSnapshotOrder::Representation,
                )
                .expect("a committed scalar batch retains its Direct snapshot");
            assert_eq!(snapshot.discovered, batch.position);
            assert_eq!(snapshot.pair_count, batch.pair_count);
            snapshot.cursor = cursor;
            snapshot.discovered = batch.position + associations;
            snapshot.representation_position = None;
            snapshot.representation_entry = None;
        }
    }

    /// Retire the pending receipt for one fulfilled Flat point candidate.
    ///
    /// The upper holder retains the filled category role separately until its
    /// exact ordering comparison completes. No semantic task is rewritten by
    /// this admission because the comparison has not started yet.
    ///
    /// # Errors
    ///
    /// Returns `Candidate` if this need is not the exact unfulfilled pending
    /// Flat point candidate.
    pub fn accept_flat_point_candidate_root(
        &mut self,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), PreparedMapUpdateSemanticPlanRejection> {
        if need.flat_point_candidate().is_none()
            || self.pending_resident_role.is_some()
            || self
                .pending_resident_root
                .as_ref()
                .is_none_or(|pending| !pending.matches(need))
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        self.pending_resident_root = None;
        Ok(())
    }

    pub(super) fn replace_pending_resident_role(&mut self, from: usize, to: usize) -> bool {
        if self.pending_resident_role == Some(from)
            && matches!(
                self.pending_resident_root.as_ref().map(|need| &need.locus),
                Some(PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate { .. })
            )
        {
            return true;
        }
        if let Some(PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry {
            parent_role,
            pair,
            pair_count,
            order,
            side,
        }) = self.pending_resident_root.as_ref().map(|need| &need.locus)
        {
            let Some(entry) = self.flat_snapshot_entry.as_mut().filter(|entry| {
                entry.parent_role == *parent_role
                    && entry.pair == *pair
                    && entry.pair_count == *pair_count
                    && entry.order == *order
            }) else {
                return false;
            };
            let role = entry.role_mut(*side);
            if *role != Some(from) {
                return false;
            }
            *role = Some(to);
            return true;
        }
        if let Some(PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry {
            parent_role,
            pair,
            side,
            checkpoint,
            version,
            ..
        }) = self.pending_resident_root.as_ref().map(|need| &need.locus)
        {
            let Some(entry) = self
                .map_schedule_indices
                .get(parent_role)
                .and_then(|index| self.map_schedules.get_mut(*index))
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                .filter(|schedule| {
                    schedule.parent_role == *parent_role
                        && schedule.requester == PreparedMapUpdateSemanticTaskTarget::Snapshot
                        && schedule.version.same_action_receipt(version)
                        && schedule.state.entries_are_projectable()
                })
                .and_then(|schedule| schedule.entries.get_mut(*pair))
                .filter(|entry| entry.checkpoint == *checkpoint)
            else {
                return false;
            };
            let role = match side {
                PreparedMapUpdateHybridEntrySide::Key => &mut entry.key_role,
                PreparedMapUpdateHybridEntrySide::Value => &mut entry.value_role,
            };
            if *role != Some(from) {
                return false;
            }
            *role = Some(to);
            return true;
        }
        if let Some(PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry {
            parent_role,
            pair,
            pair_count,
            order,
            checkpoint,
            side,
        }) = self
            .pending_resident_root
            .clone()
            .as_ref()
            .map(|need| &need.locus)
        {
            let Some(entry) = self.direct_snapshot_entry_mut(
                *parent_role,
                *order,
                *pair,
                *pair_count,
                *checkpoint,
            ) else {
                return false;
            };
            let role = match side {
                PreparedMapUpdateHybridEntrySide::Key => &mut entry.key_role,
                PreparedMapUpdateHybridEntrySide::Value => &mut entry.value_role,
            };
            if *role != Some(from) {
                return false;
            }
            *role = Some(to);
            return true;
        }
        let (target, hybrid_entry) =
            match self.pending_resident_root.as_ref().map(|need| &need.locus) {
                Some(PreparedMapUpdateResidentSemanticRootLocus::HybridEntry {
                    parent_role,
                    pair,
                    side,
                    checkpoint,
                    version,
                    target,
                    ..
                }) => {
                    let Some(schedule_index) = self.map_schedule_indices.get(parent_role).copied()
                    else {
                        return false;
                    };
                    let Some(entry) = self
                        .map_schedules
                        .get(schedule_index)
                        .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid)
                        .and_then(|schedule| {
                            (schedule.parent_role == *parent_role
                                && schedule.version.same_action_receipt(version)
                                && schedule.state.entries_are_projectable())
                            .then(|| schedule.entries.get(*pair))
                            .flatten()
                        })
                    else {
                        return false;
                    };
                    if entry.checkpoint != *checkpoint
                        || match side {
                            PreparedMapUpdateHybridEntrySide::Key => entry.key_role,
                            PreparedMapUpdateHybridEntrySide::Value => entry.value_role,
                        } != Some(from)
                    {
                        return false;
                    }
                    (*target, Some((schedule_index, *pair, *side)))
                }
                Some(PreparedMapUpdateResidentSemanticRootLocus::ObjectField {
                    target, ..
                }) => (*target, None),
                Some(
                    PreparedMapUpdateResidentSemanticRootLocus::DirectHamtCandidate { .. }
                    | PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate { .. }
                    | PreparedMapUpdateResidentSemanticRootLocus::SnapshotEntry { .. }
                    | PreparedMapUpdateResidentSemanticRootLocus::DirectHamtSnapshotEntry { .. }
                    | PreparedMapUpdateResidentSemanticRootLocus::FlatSnapshotEntry { .. }
                    | PreparedMapUpdateResidentSemanticRootLocus::FlatEntry { .. },
                ) => (PreparedMapUpdateSemanticTaskTarget::Main, None),
                None => return false,
            };
        if !self
            .semantic_for_target_mut(target)
            .is_some_and(|semantic| semantic.replace_rooted_role(from, to))
        {
            return false;
        }
        if let Some((schedule_index, pair, side)) = hybrid_entry {
            let entry = self
                .map_schedules
                .get_mut(schedule_index)
                .and_then(PreparedMapUpdateResidentMapScheduleIn::hybrid_mut)
                .and_then(|schedule| schedule.entries.get_mut(pair))
                .expect("a validated Hybrid semantic role remains in place");
            let role = match side {
                PreparedMapUpdateHybridEntrySide::Key => &mut entry.key_role,
                PreparedMapUpdateHybridEntrySide::Value => &mut entry.value_role,
            };
            assert_eq!(role.replace(to), Some(from));
        }
        true
    }

    #[cfg(test)]
    pub(super) fn retained_state_for_test(&self) -> (bool, Option<usize>, usize) {
        (
            self.route_base_candidate_count.is_some()
                || self.route_overlay_candidate_count.is_some(),
            self.candidate,
            self.bindings.bound_owner_count(),
        )
    }
}

impl Default for PreparedMapUpdateCandidateSemanticWorkspace {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) fn map_map_update_plan_rejection(
    rejection: PersistentMapRejection,
) -> PreparedMapUpdateSemanticPlanRejection {
    match rejection {
        PersistentMapRejection::SemanticPlanSourceChanged => {
            PreparedMapUpdateSemanticPlanRejection::SourceChanged
        }
        PersistentMapRejection::SemanticPlanRoleMismatch => {
            PreparedMapUpdateSemanticPlanRejection::RoleMismatch
        }
        PersistentMapRejection::SemanticPlanIdentityMismatch => {
            PreparedMapUpdateSemanticPlanRejection::PlanIdentityMismatch
        }
        PersistentMapRejection::SemanticPlanBindingExpired => {
            PreparedMapUpdateSemanticPlanRejection::BindingExpired
        }
        PersistentMapRejection::Storage { .. }
        | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
            PreparedMapUpdateSemanticPlanRejection::Allocation
        }
        _ => PreparedMapUpdateSemanticPlanRejection::Candidate,
    }
}

pub(super) fn map_overlay_query_rejection(
    rejection: OtpHamtError<core::convert::Infallible>,
) -> PersistentMapRejection {
    match rejection {
        OtpHamtError::Semantic(never) => match never {},
        OtpHamtError::Storage(stage) => PersistentMapRejection::Storage { stage },
        OtpHamtError::SemanticContract(message) | OtpHamtError::Invariant(message) => {
            PersistentMapRejection::InvalidHamtInvariant { message }
        }
        OtpHamtError::DuplicateKey => PersistentMapRejection::DuplicateKey,
        OtpHamtError::MissingKey => PersistentMapRejection::MissingKey,
    }
}

pub(super) fn map_map_update_point_persistent_rejection(
    rejection: PersistentMapRejection,
) -> RegionSetMapUpdatePointRejection {
    match rejection {
        PersistentMapRejection::Storage { .. }
        | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
            RegionSetMapUpdatePointRejection::Allocation
        }
        PersistentMapRejection::CounterOverflow => {
            RegionSetMapUpdatePointRejection::CounterOverflow
        }
        PersistentMapRejection::MissingKey | PersistentMapRejection::DuplicateKey => {
            RegionSetMapUpdatePointRejection::InvalidPoint
        }
        _ => RegionSetMapUpdatePointRejection::OwnerStorage,
    }
}

pub(super) fn map_map_update_point_build_rejection(
    rejection: B5BuildRejection,
) -> RegionSetMapUpdatePointRejection {
    match rejection {
        B5BuildRejection::AllocationFailure => RegionSetMapUpdatePointRejection::Allocation,
        B5BuildRejection::TermDomain(_) => RegionSetMapUpdatePointRejection::TermDomain,
        B5BuildRejection::PersistentMapStore { error, .. } => {
            map_map_update_point_persistent_rejection(error)
        }
        _ => RegionSetMapUpdatePointRejection::OwnerStorage,
    }
}

pub(super) fn map_map_update_point_relocation_rejection(
    rejection: B5RelocationRejection,
) -> RegionSetMapUpdatePointRejection {
    match rejection {
        B5RelocationRejection::Build(rejection) => map_map_update_point_build_rejection(rejection),
        #[cfg(test)]
        B5RelocationRejection::Injected(RelocationFaultPoint::BeforeAllocation) => {
            RegionSetMapUpdatePointRejection::Allocation
        }
        B5RelocationRejection::TraversalAllocationFailure
        | B5RelocationRejection::RootAllocationFailure
        | B5RelocationRejection::DescriptorAllocationFailure { .. } => {
            RegionSetMapUpdatePointRejection::Allocation
        }
        B5RelocationRejection::BinaryVHeapAccountingOverflow { .. } => {
            RegionSetMapUpdatePointRejection::CounterOverflow
        }
        B5RelocationRejection::PersistentMap(rejection) => {
            map_map_update_point_persistent_rejection(rejection)
        }
        B5RelocationRejection::Source(_)
        | B5RelocationRejection::InvalidExecutionWord { .. }
        | B5RelocationRejection::DirectOutsideOwner { .. }
        | B5RelocationRejection::DirectNotExactStart { .. }
        | B5RelocationRejection::DirectShapeMismatch { .. }
        | B5RelocationRejection::ExternalSlotOutOfBounds { .. }
        | B5RelocationRejection::ExternalOffsetNotRoot { .. }
        | B5RelocationRejection::ExternalShapeMismatch { .. } => {
            RegionSetMapUpdatePointRejection::SourceChanged
        }
        _ => RegionSetMapUpdatePointRejection::OwnerStorage,
    }
}

pub(super) fn map_update_same_portable_word(word: ExecutionWord, root: &PersistentRoot) -> bool {
    let Some(stored) = root.as_inline() else {
        return false;
    };
    match word.decode() {
        Ok(DecodedExecutionWord::Small(value)) => stored.as_small() == Some(value),
        Ok(DecodedExecutionWord::Atom(index)) => stored.as_atom().is_some_and(|atom| {
            crate::atom_registry::resolve(index)
                .is_some_and(|entry| entry.atom_index().atom().as_str() == atom.as_str())
        }),
        Ok(DecodedExecutionWord::EmptyTuple) => stored.is_empty_tuple(),
        Ok(DecodedExecutionWord::Nil) => stored.is_nil(),
        Ok(
            DecodedExecutionWord::Direct(_)
            | DecodedExecutionWord::External(_)
            | DecodedExecutionWord::NonValue,
        )
        | Err(_) => false,
    }
}

// OTP immediate equality cannot include the intrinsic tuple: legacy Tuple0
// remains an equal boxed key and must use semantic comparison.
pub(super) fn is_immediate_execution_word(word: ExecutionWord) -> bool {
    matches!(
        word.decode(),
        Ok(DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil)
    )
}

impl PreparedGetMapElementsSelectionBatch {
    /// Number of values retained in original operand order.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether no values are retained in this batch.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Whether this batch still belongs to the exact activated-code epoch.
    #[must_use]
    pub fn matches_activated_qualification(
        &self,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
    ) -> bool {
        Arc::ptr_eq(&self.qualification, capability.qualification())
    }
}
