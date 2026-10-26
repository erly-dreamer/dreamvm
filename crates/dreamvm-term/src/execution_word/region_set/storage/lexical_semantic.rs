//! The resumable lexical semantic engine and its owner entry points.

#![forbid(unsafe_code)]

use super::*;

impl<'roots> PreparedMapUpdateResidentRootSet<'roots> {
    #[must_use]
    pub const fn new(
        roots: &'roots [ExecutionWord],
        semantic_roots: &'roots [ExecutionWord],
    ) -> Self {
        Self {
            roots,
            semantic_roots,
        }
    }

    pub(super) fn word(&self, role: usize) -> Option<ExecutionWord> {
        if let Some(word) = self.roots.get(role) {
            return Some(*word);
        }
        let semantic = role.checked_sub(self.roots.len())?;
        self.semantic_roots.get(semantic).copied()
    }
}

impl PreparedLexicalSemanticRelation {
    const fn equality(self) -> Option<SemanticEquality> {
        match self {
            Self::ExactEquality => Some(SemanticEquality::Exact),
            Self::EquivalentEquality => Some(SemanticEquality::Equivalent),
            Self::TotalOrder | Self::ArithmeticOrder | Self::LoaderMapKeyOrder => None,
        }
    }

    const fn orders(self) -> bool {
        matches!(
            self,
            Self::TotalOrder | Self::ArithmeticOrder | Self::LoaderMapKeyOrder
        )
    }

    const fn exact_child(self) -> Self {
        match self {
            Self::ExactEquality | Self::EquivalentEquality => Self::ExactEquality,
            Self::TotalOrder | Self::ArithmeticOrder => Self::TotalOrder,
            Self::LoaderMapKeyOrder => Self::LoaderMapKeyOrder,
        }
    }
}

impl PreparedLexicalSemanticWorkspace {
    /// Create empty reusable scratch without allocating.
    pub fn new() -> Self {
        Self {
            instruction_barrier: None,
            operand_sequence: None,
            operation: None,
            map_membership: None,
            pair_tasks: Vec::new(),
            pair_seen: HashMap::new(),
            hash_tasks: Vec::new(),
            hash_seen: HashMap::new(),
            hash_returned: None,
            scalar_cursor: None,
            pending_pair_capacity: None,
            pending_hash_capacity: None,
            get_map_elements: None,
        }
    }

    /// Discard derived coordinates while retaining host-only high-water memory.
    pub fn clear(&mut self) {
        self.operation = None;
        self.map_membership = None;
        self.pair_tasks.clear();
        self.pair_seen.clear();
        self.hash_tasks.clear();
        self.hash_seen.clear();
        self.hash_returned = None;
        self.scalar_cursor = None;
        self.pending_pair_capacity = None;
        self.pending_hash_capacity = None;
    }

    /// Report whether no operation-local semantic work remains.
    #[must_use]
    pub fn is_clear(&self) -> bool {
        self.operation.is_none()
            && self.map_membership.is_none()
            && self.pair_tasks.is_empty()
            && self.pair_seen.is_empty()
            && self.hash_tasks.is_empty()
            && self.hash_seen.is_empty()
            && self.hash_returned.is_none()
            && self.scalar_cursor.is_none()
            && self.pending_pair_capacity.is_none()
            && self.pending_hash_capacity.is_none()
            && self.get_map_elements.is_none()
    }

    pub(super) fn pending_candidate_child(&self) -> Option<(PreparedSemanticObject, usize)> {
        let locus = match self.scalar_cursor {
            Some(PreparedLexicalSemanticScalarCursor::Pair { right, .. }) => Some(right),
            _ => match self.pair_tasks.last().copied() {
                Some(PreparedLexicalSemanticPairTask::Values { right, .. }) => Some(right),
                _ => None,
            },
        }?;
        let PreparedLexicalSemanticValueLocus::Child {
            object: PreparedLexicalSemanticObjectLocus::Candidate(object),
            index,
        } = locus
        else {
            return None;
        };
        Some((object, index))
    }

    // Membership's outer candidate has physical order. A nested map with
    // the same role still compares canonically once that candidate expands.
    pub(super) fn is_physical_map_child(
        &self,
        task: PreparedMapUpdateResidentSemanticTaskSide,
        role: usize,
        field: usize,
    ) -> bool {
        if task == PreparedMapUpdateResidentSemanticTaskSide::HashValue {
            return self.operation.as_ref().is_some_and(|operation| {
                operation.purpose == PreparedLexicalSemanticPurpose::ExactHash
            });
        }
        if task != PreparedMapUpdateResidentSemanticTaskSide::PairLeft {
            return false;
        }
        let Some(membership) = self.map_membership else {
            return false;
        };
        membership.map == PreparedLexicalSemanticObjectLocus::RootedResident(role)
            && membership.next_candidate == field
            && matches!(self.pair_tasks.last(), Some(PreparedLexicalSemanticPairTask::Values {
                left: PreparedLexicalSemanticValueLocus::Child { object, index },
                right: PreparedLexicalSemanticValueLocus::Root,
                relation: PreparedLexicalSemanticRelation::ExactEquality,
            }) if *object == membership.map && *index == membership.next_candidate)
    }

    pub(super) fn pending_rooted_resident_children(
        &self,
    ) -> [Option<(PreparedMapUpdateResidentSemanticTaskSide, usize, usize)>; 3] {
        let pair = match self.pair_tasks.last() {
            Some(PreparedLexicalSemanticPairTask::Values { left, right, .. }) => [
                Some((PreparedMapUpdateResidentSemanticTaskSide::PairLeft, left)),
                Some((PreparedMapUpdateResidentSemanticTaskSide::PairRight, right)),
            ],
            _ => [None, None],
        };
        let hash = match self.hash_tasks.last() {
            Some(PreparedLexicalSemanticHashTask::Value(locus)) => {
                Some((PreparedMapUpdateResidentSemanticTaskSide::HashValue, locus))
            }
            _ => None,
        };
        [pair[0], pair[1], hash].map(|candidate| {
            let (task, locus) = candidate?;
            let PreparedLexicalSemanticValueLocus::Child {
                object: PreparedLexicalSemanticObjectLocus::RootedResident(parent_role),
                index,
            } = locus
            else {
                return None;
            };
            Some((task, *parent_role, *index))
        })
    }

    pub(super) fn pending_hybrid_base_child(
        &self,
        side: PreparedMapUpdateResidentSemanticTaskSide,
    ) -> Option<PreparedHybridBaseChild> {
        let locus = match side {
            PreparedMapUpdateResidentSemanticTaskSide::PairLeft => match self.pair_tasks.last()? {
                PreparedLexicalSemanticPairTask::Values { left, .. } => left,
                _ => return None,
            },
            PreparedMapUpdateResidentSemanticTaskSide::PairRight => match self.pair_tasks.last()? {
                PreparedLexicalSemanticPairTask::Values { right, .. } => right,
                _ => return None,
            },
            PreparedMapUpdateResidentSemanticTaskSide::HashValue => match self.hash_tasks.last()? {
                PreparedLexicalSemanticHashTask::Value(locus) => locus,
                _ => return None,
            },
        };
        let PreparedLexicalSemanticValueLocus::Child {
            object:
                PreparedLexicalSemanticObjectLocus::HybridBase {
                    role,
                    pair,
                    side,
                    object,
                },
            index,
        } = locus
        else {
            return None;
        };
        Some((*role, *pair, *side, *object, *index))
    }

    pub(super) fn bind_rooted_resident_child(
        &mut self,
        task: PreparedMapUpdateResidentSemanticTaskSide,
        parent_role: usize,
        field: usize,
        child_role: usize,
    ) -> bool {
        self.bind_rooted_resident_child_value(
            task,
            parent_role,
            field,
            PreparedLexicalSemanticValueLocus::RootedRole(child_role),
        )
    }

    pub(super) fn bind_rooted_resident_child_value(
        &mut self,
        task: PreparedMapUpdateResidentSemanticTaskSide,
        parent_role: usize,
        field: usize,
        replacement: PreparedLexicalSemanticValueLocus,
    ) -> bool {
        let target = match task {
            PreparedMapUpdateResidentSemanticTaskSide::PairLeft
            | PreparedMapUpdateResidentSemanticTaskSide::PairRight => {
                let Some(PreparedLexicalSemanticPairTask::Values { left, right, .. }) =
                    self.pair_tasks.last_mut()
                else {
                    return false;
                };
                match task {
                    PreparedMapUpdateResidentSemanticTaskSide::PairLeft => left,
                    PreparedMapUpdateResidentSemanticTaskSide::PairRight => right,
                    PreparedMapUpdateResidentSemanticTaskSide::HashValue => unreachable!(),
                }
            }
            PreparedMapUpdateResidentSemanticTaskSide::HashValue => {
                let Some(PreparedLexicalSemanticHashTask::Value(locus)) =
                    self.hash_tasks.last_mut()
                else {
                    return false;
                };
                locus
            }
        };
        if *target
            != (PreparedLexicalSemanticValueLocus::Child {
                object: PreparedLexicalSemanticObjectLocus::RootedResident(parent_role),
                index: field,
            })
        {
            return false;
        }
        *target = replacement;
        true
    }

    pub(super) fn replace_rooted_role(&mut self, from: usize, to: usize) -> bool {
        if let Some(PreparedLexicalSemanticPairTask::Values { left, right, .. }) =
            self.pair_tasks.last_mut()
        {
            for locus in [left, right] {
                if *locus == PreparedLexicalSemanticValueLocus::RootedRole(from) {
                    *locus = PreparedLexicalSemanticValueLocus::RootedRole(to);
                    return true;
                }
            }
        }
        if let Some(PreparedLexicalSemanticHashTask::Value(locus)) = self.hash_tasks.last_mut()
            && *locus == PreparedLexicalSemanticValueLocus::RootedRole(from)
        {
            *locus = PreparedLexicalSemanticValueLocus::RootedRole(to);
            return true;
        }
        false
    }

    /// Grow pair scratch after the lexical source read has ended.
    ///
    /// This method retains no owner-relative borrow and changes no semantic
    /// traversal state. Allocation refusal therefore leaves the current task
    /// and every admitted holder coordinate available for an exact retry.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if either requested scratch collection cannot grow.
    pub fn try_reserve_pair_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        if self.pair_tasks.capacity() < required_tasks {
            self.pair_tasks
                .try_reserve(required_tasks.saturating_sub(self.pair_tasks.len()))
                .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
        }
        if self.pair_seen.capacity() < required_seen {
            self.pair_seen
                .try_reserve(required_seen.saturating_sub(self.pair_seen.len()))
                .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
        }
        Ok(())
    }

    /// Exact pair high-water request retained across a Service retry.
    #[must_use]
    pub fn pending_pair_capacity(&self) -> Option<(usize, usize)> {
        self.pending_pair_capacity
    }

    /// Retry the retained source-free pair reservation.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if the retained pair-task reservation fails. An
    /// absent pending request succeeds without changing traversal state.
    pub fn try_reserve_pending_pair_capacity(
        &mut self,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        let Some((required_tasks, required_seen)) = self.pending_pair_capacity else {
            return Ok(());
        };
        self.try_reserve_pair_capacity(required_tasks, required_seen)?;
        self.pending_pair_capacity = None;
        Ok(())
    }

    /// Grow exact-hash scratch after the lexical source read has ended.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` if either requested scratch collection cannot grow.
    pub fn try_reserve_hash_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        if self.hash_tasks.capacity() < required_tasks {
            self.hash_tasks
                .try_reserve(required_tasks.saturating_sub(self.hash_tasks.len()))
                .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
        }
        if self.hash_seen.capacity() < required_seen {
            self.hash_seen
                .try_reserve(required_seen.saturating_sub(self.hash_seen.len()))
                .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
        }
        Ok(())
    }

    /// Exact hash high-water request retained across a Service retry.
    #[must_use]
    pub fn pending_hash_capacity(&self) -> Option<(usize, usize)> {
        self.pending_hash_capacity
    }

    /// Retry the exact source-free hash reservation requested by one task.
    ///
    /// # Errors
    ///
    /// Returns `PurposeMismatch` if no hash reservation is pending, or
    /// `Allocation` if its exact scratch reservation fails.
    pub fn try_reserve_pending_hash_capacity(
        &mut self,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        let Some((tasks, seen)) = self.pending_hash_capacity else {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        };
        self.try_reserve_hash_capacity(tasks, seen)?;
        self.pending_hash_capacity = None;
        Ok(())
    }

    /// Whether a same-IP semantic continuation owns this workspace.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.operation.is_some()
    }

    /// Arm or revalidate one same-IP scheduler Service barrier.
    ///
    /// # Errors
    ///
    /// Returns `PurposeMismatch` if a different instruction or purpose already
    /// owns the active barrier.
    pub fn begin_instruction_barrier(
        &mut self,
        ip: usize,
        purpose: PreparedLexicalSemanticPurpose,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        match self.instruction_barrier {
            Some((active_ip, active_purpose)) if active_ip == ip && active_purpose == purpose => {
                Ok(())
            }
            Some(_) => Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch),
            None => {
                self.instruction_barrier = Some((ip, purpose));
                Ok(())
            }
        }
    }

    /// Whether this instruction already paid its opcode reduction charge.
    #[must_use]
    pub fn instruction_barrier_matches(
        &self,
        ip: usize,
        purpose: PreparedLexicalSemanticPurpose,
    ) -> bool {
        self.instruction_barrier == Some((ip, purpose))
    }

    /// Return the next operand in one same-instruction semantic sequence.
    ///
    /// The cursor is host-only scalar state. Every operand is re-resolved from
    /// the instruction and current owners when its bounded semantic operation
    /// begins, so this retains no term or module coordinate across leases.
    ///
    /// # Errors
    ///
    /// Returns `PurposeMismatch` if no barrier is active, the sequence is empty,
    /// or an existing sequence has a different length or is exhausted.
    pub fn begin_operand_sequence(
        &mut self,
        total: usize,
    ) -> Result<usize, PreparedLexicalSemanticWorkspaceRejection> {
        if self.instruction_barrier.is_none() || total == 0 {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        match self.operand_sequence {
            Some(sequence) if sequence.total == total && sequence.next < total => Ok(sequence.next),
            Some(_) => Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch),
            None => {
                self.operand_sequence =
                    Some(PreparedLexicalSemanticOperandSequence { total, next: 0 });
                Ok(0)
            }
        }
    }

    /// Reserve the current GetMapElements pair before its lexical read.
    ///
    /// # Errors
    ///
    /// Returns `PurposeMismatch` unless the current barrier and operand count
    /// describe the exact selection, or `Allocation` if its value
    /// storage cannot be reserved with the required capacity.
    pub fn begin_get_map_elements_selection(
        &mut self,
        total: usize,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        if !matches!(
            self.instruction_barrier,
            Some((_, PreparedLexicalSemanticPurpose::GetMapElements))
        ) || total != 1
        {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        match self.get_map_elements.as_mut() {
            Some(state) if state.expected == total => Ok(()),
            Some(_) => Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch),
            None => {
                let mut values = Vec::new();
                values
                    .try_reserve_exact(total)
                    .map_err(|_| PreparedLexicalSemanticWorkspaceRejection::Allocation)?;
                let matches = None;
                if values.capacity() != total {
                    return Err(PreparedLexicalSemanticWorkspaceRejection::Allocation);
                }
                self.get_map_elements = Some(PreparedGetMapElementsSelectionState {
                    expected: total,
                    identity: None,
                    qualification: None,
                    matches,
                    values,
                });
                Ok(())
            }
        }
    }

    pub(super) fn revalidate_get_map_elements_selection(
        &mut self,
        identity: &RegionRootScanIdentity,
        qualification: &Arc<ModuleLiteralSourceQualification>,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        let state = self
            .get_map_elements
            .as_mut()
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
        match (&state.identity, &state.qualification) {
            (None, None) => {
                state.identity = Some(identity.clone());
                state.qualification = Some(Arc::clone(qualification));
                Ok(())
            }
            (Some(observed), Some(activated))
                if observed.same_publication(identity) && Arc::ptr_eq(activated, qualification) =>
            {
                Ok(())
            }
            (Some(observed), Some(_)) if !observed.same_publication(identity) => {
                state.values.clear();
                state.matches = None;
                state.identity = Some(identity.clone());
                state.qualification = Some(Arc::clone(qualification));
                if let Some(sequence) = self.operand_sequence.as_mut() {
                    sequence.next = 0;
                }
                Err(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged)
            }
            (Some(_), Some(_)) => {
                state.values.clear();
                state.matches = None;
                state.identity = Some(identity.clone());
                state.qualification = Some(Arc::clone(qualification));
                if let Some(sequence) = self.operand_sequence.as_mut() {
                    sequence.next = 0;
                }
                Err(PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged)
            }
            _ => Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch),
        }
    }

    fn push_get_map_elements_match(
        &mut self,
        value: PreparedGetMapElementsMatchedValue,
    ) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
        let state = self
            .get_map_elements
            .as_mut()
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
        if state.matches.as_slice().len() >= state.expected {
            return Err(PreparedLexicalSemanticWorkspaceRejection::WorkspaceCapacityMismatch);
        }
        if state.matches.is_some() {
            return Err(PreparedLexicalSemanticWorkspaceRejection::WorkspaceCapacityMismatch);
        }
        state.matches = Some(value);
        Ok(())
    }

    pub(super) fn take_get_map_elements_selection(
        &mut self,
    ) -> Result<PreparedGetMapElementsSelectionBatch, PreparedLexicalSemanticWorkspaceRejection>
    {
        let state = self
            .get_map_elements
            .take()
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
        if state.matches.as_slice().len() != state.expected || state.values.len() != state.expected
        {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        let identity = state
            .identity
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
        let qualification = state
            .qualification
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
        Ok(PreparedGetMapElementsSelectionBatch {
            identity,
            qualification,
            values: state.values,
        })
    }

    /// Commit one successful operand and report whether the sequence ended.
    ///
    /// # Errors
    ///
    /// Returns `PurposeMismatch` if no sequence is active or its end is passed,
    /// or `Capacity` if the next ordinal overflows.
    pub fn advance_operand_sequence(
        &mut self,
    ) -> Result<bool, PreparedLexicalSemanticWorkspaceRejection> {
        let sequence = self
            .operand_sequence
            .as_mut()
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
        sequence.next = sequence
            .next
            .checked_add(1)
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::Capacity)?;
        if sequence.next > sequence.total {
            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
        }
        Ok(sequence.next == sequence.total)
    }

    /// Retire the same-IP barrier after its sole body terminal or fatal exit.
    pub fn finish_instruction_barrier(&mut self) {
        self.instruction_barrier = None;
        self.operand_sequence = None;
        self.get_map_elements = None;
        self.clear();
    }

    /// Whether this Task must resume semantic Service before ordinary work.
    #[must_use]
    pub fn has_instruction_barrier(&self) -> bool {
        self.instruction_barrier.is_some()
    }
}

impl Default for PreparedLexicalSemanticWorkspace {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) fn finish_lexical_semantic_pair(
    workspace: &mut PreparedLexicalSemanticWorkspace,
    purpose: PreparedLexicalSemanticPurpose,
    relation: PreparedLexicalSemanticRelation,
) -> Result<PreparedLexicalSemanticResult, PreparedLexicalSemanticWorkspaceRejection> {
    let membership = workspace.map_membership;
    if purpose == PreparedLexicalSemanticPurpose::GetMapElements {
        let selected =
            membership.ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
        workspace.push_get_map_elements_match(PreparedGetMapElementsMatchedValue {
            map: selected.map,
            pair: selected.next_candidate,
            pair_count: selected.pair_count,
        })?;
    }
    workspace.clear();
    Ok(if let Some(membership) = membership {
        PreparedLexicalSemanticResult::Membership(Some(membership.next_candidate))
    } else if relation.orders() {
        PreparedLexicalSemanticResult::Ordering(Ordering::Equal)
    } else {
        PreparedLexicalSemanticResult::Equality(true)
    })
}

pub(super) fn reject_lexical_semantic_pair(
    workspace: &mut PreparedLexicalSemanticWorkspace,
    work_charged: usize,
) -> Result<
    Option<PreparedLexicalSemanticWorkspaceProgress>,
    PreparedLexicalSemanticWorkspaceRejection,
> {
    let Some(membership) = workspace.map_membership else {
        workspace.clear();
        return Ok(Some(PreparedLexicalSemanticWorkspaceProgress::Ready {
            work_charged,
            result: PreparedLexicalSemanticResult::Equality(false),
        }));
    };
    let next_candidate = membership
        .next_candidate
        .checked_add(1)
        .ok_or(PreparedLexicalSemanticWorkspaceRejection::Capacity)?;
    if next_candidate >= membership.pair_count {
        workspace.clear();
        return Ok(Some(PreparedLexicalSemanticWorkspaceProgress::Ready {
            work_charged,
            result: PreparedLexicalSemanticResult::Membership(None),
        }));
    }
    workspace.pair_tasks.clear();
    workspace.pair_seen.clear();
    workspace.scalar_cursor = None;
    workspace.pending_pair_capacity = None;
    workspace
        .map_membership
        .as_mut()
        .expect("map membership remains active")
        .next_candidate = next_candidate;
    workspace
        .pair_tasks
        .push(PreparedLexicalSemanticPairTask::Values {
            left: PreparedLexicalSemanticValueLocus::Child {
                object: membership.map,
                index: next_candidate,
            },
            right: PreparedLexicalSemanticValueLocus::Root,
            relation: PreparedLexicalSemanticRelation::ExactEquality,
        });
    Ok(None)
}

// OTP's Flat-map immediate lookup compares the stored key word directly.
// Qualify each selected resident key before taking that same-VM shortcut;
// boxed and other scalar families keep the ordinary semantic comparison.
// Non-atom immediate keys keep the same ordinal in physical and canonical
// Flat order. Atoms retain the existing lexical-ordinal query path. Probe
// only cheap scalar midpoints; refusal leaves the original query unchanged.
pub(super) fn find_flat_lookup_immediate_key(
    owner: &RegionSetOwner,
    source: &LiveB5Source<'_>,
    map_word: ExecutionWord,
    query: ExecutionWord,
    remaining: usize,
    work: &mut usize,
) -> Result<Option<usize>, PersistentMapRejection> {
    if !matches!(
        query.decode(),
        Ok(DecodedExecutionWord::Small(_) | DecodedExecutionWord::Nil)
    ) {
        return Ok(None);
    }
    let Ok(DecodedExecutionWord::External(reference)) = map_word.decode() else {
        return Ok(None);
    };
    let qualified = LiveRegionSemanticSource::qualified_descriptor(owner, source, reference)?;
    if qualified.kind != DescriptorRecordKind::ResidentFlatMap {
        return Ok(None);
    }
    let ResidentDescriptorView::FlatMap(map) = owner
        .project_descriptor_in_source(qualified, Some(source))
        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
    else {
        return Ok(None);
    };
    if map.order != FlatMapPhysicalOrder::CanonicalAtBuild {
        return Ok(None);
    }
    let live = LiveRegionSemanticSource::from_open_source(owner, source, map_word)?;
    let SemanticValue::Scalar(query_scalar) = live.word_value(query)? else {
        return Ok(None);
    };
    let initial_work = *work;
    let mut lower = 0;
    let mut upper = map.pair_count;
    while lower < upper {
        if *work - initial_work == remaining {
            return Ok(None);
        }
        *work += 1;
        let middle = lower + (upper - lower) / 2;
        let candidate = map
            .children
            .slots
            .get(middle * 2)
            .copied()
            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if !is_immediate_execution_word(candidate) {
            return Ok(None);
        }
        let SemanticValue::Scalar(candidate_scalar) = live.word_value(candidate)? else {
            return Ok(None);
        };
        match compare_scalars(&candidate_scalar, &query_scalar) {
            Ordering::Less => lower = middle + 1,
            Ordering::Greater => upper = middle,
            Ordering::Equal => return Ok(Some(middle)),
        }
    }
    // A miss takes the original query path too, preserving its absent receipt.
    Ok(None)
}

pub(super) fn compare_flat_lookup_immediate_word(
    owner: &RegionSetOwner,
    source: &LiveB5Source<'_>,
    wire_identity: &(Atom, u32),
    map_word: ExecutionWord,
    candidate: usize,
    query: ExecutionWord,
) -> Result<Option<bool>, PersistentMapRejection> {
    if !is_immediate_execution_word(query) {
        return Ok(None);
    }
    let live = LiveRegionSemanticSource {
        owner,
        source: LiveRegionSemanticStorage::Borrowed(source),
        root: map_word,

        wire_identity: std::cell::OnceCell::from(Ok(wire_identity.clone())),
    };
    let Ok(DecodedExecutionWord::External(reference)) = map_word.decode() else {
        return Ok(None);
    };
    let qualified = LiveRegionSemanticSource::qualified_descriptor(owner, source, reference)?;
    if qualified.kind != DescriptorRecordKind::ResidentFlatMap {
        return Ok(None);
    }
    let SemanticValue::Object(LiveSemanticObject::Resident(map)) = live.root_value()? else {
        return Ok(None);
    };
    if !matches!(map, LiveResidentSemanticObject::Descriptor(reference)
        if reference.kind == DescriptorRecordKind::ResidentFlatMap)
    {
        return Ok(None);
    }
    let candidate_word = live.resident_field_word(map, candidate)?;
    if !is_immediate_execution_word(candidate_word) {
        return Ok(None);
    }
    let SemanticValue::Scalar(_) = live.word_value(candidate_word)? else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    Ok(Some(candidate_word.raw() == query.raw()))
}

// Discharge only fully qualified immediate tuple fields in the current
// immutable lookup loan. Unsupported fields leave the retained task intact.
pub(super) fn compare_flat_lookup_immediate_tuple(
    owner: &RegionSetOwner,
    source: &LiveB5Source<'_>,
    map_word: ExecutionWord,
    candidate: usize,
    query: ExecutionWord,
    remaining: usize,
    work: &mut usize,
) -> Result<Option<bool>, PersistentMapRejection> {
    if !matches!(query.decode(), Ok(DecodedExecutionWord::Direct(reference))
        if reference.kind() == DirectKind::Boxed)
    {
        return Ok(None);
    }
    // Use the ordinary pair task units: Values and HeaderPair, then
    // Expand and Values per field, and Install/Expand/Finish on success.
    const HEADER_WORK: usize = 2;
    const FIELD_WORK: usize = 2;
    const FINISH_WORK: usize = 3;
    if remaining < HEADER_WORK {
        return Ok(None);
    }
    *work += HEADER_WORK;
    let live = LiveRegionSemanticSource::from_open_source(owner, source, map_word)?;
    let Ok(DecodedExecutionWord::External(reference)) = map_word.decode() else {
        return Ok(None);
    };
    let qualified = LiveRegionSemanticSource::qualified_descriptor(owner, source, reference)?;
    if qualified.kind != DescriptorRecordKind::ResidentFlatMap {
        return Ok(None);
    }
    let SemanticValue::Object(LiveSemanticObject::Resident(map)) = live.root_value()? else {
        return Ok(None);
    };
    if !matches!(map, LiveResidentSemanticObject::Descriptor(reference)
        if reference.kind == DescriptorRecordKind::ResidentFlatMap)
    {
        return Ok(None);
    }
    let candidate_word = live.resident_field_word(map, candidate)?;
    if !matches!(candidate_word.decode(), Ok(DecodedExecutionWord::Direct(reference))
        if reference.kind() == DirectKind::Boxed)
    {
        return Ok(None);
    }
    let SemanticValue::Object(LiveSemanticObject::Resident(left)) =
        live.word_value(candidate_word)?
    else {
        return Ok(None);
    };
    let SemanticValue::Object(LiveSemanticObject::Resident(right)) = live.word_value(query)? else {
        return Ok(None);
    };
    let SemanticObjectHeader::Tuple { arity: left_len } =
        live.object_header(LiveSemanticObject::Resident(left))?
    else {
        return Ok(None);
    };
    let SemanticObjectHeader::Tuple { arity: right_len } =
        live.object_header(LiveSemanticObject::Resident(right))?
    else {
        return Ok(None);
    };
    if left_len != right_len {
        return Ok(Some(false));
    }
    if remaining < HEADER_WORK + FINISH_WORK
        || left_len > remaining.saturating_sub(HEADER_WORK + FINISH_WORK) / FIELD_WORK
    {
        return Ok(None);
    }
    for field in (0..left_len).rev() {
        *work += FIELD_WORK;
        let left = live.resident_field_word(left, field)?;
        let right = live.resident_field_word(right, field)?;
        // Decode and validate each visited scalar through the canonical reader;
        // a mismatch never inspects later fields.
        if !is_immediate_execution_word(left) || !is_immediate_execution_word(right) {
            return Ok(None);
        }
        let SemanticValue::Scalar(_) = live.word_value(left)? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let SemanticValue::Scalar(_) = live.word_value(right)? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        // Same-VM canonical Atom indexes identify the validated atom exactly.
        if left.raw() != right.raw() {
            return Ok(Some(false));
        }
    }
    *work += FINISH_WORK;
    Ok(Some(true))
}

// Tuple descendants use ordinary exact order, including lexical atom names.
// Reserve the caller's generic progress unit when an unsupported field or a
// longer name cannot finish in this immutable loan.
pub(super) fn compare_flat_point_immediate_tuple_order(
    owner: &RegionSetOwner,
    source: &LiveB5Source<'_>,
    left_word: ExecutionWord,
    right_word: ExecutionWord,
    remaining: usize,
    work: &mut usize,
) -> Result<Option<Ordering>, PersistentMapRejection> {
    if ![left_word, right_word].into_iter().all(|word| {
        matches!(word.decode(), Ok(DecodedExecutionWord::Direct(reference))
            if reference.kind() == DirectKind::Boxed)
    }) || remaining < 2
    {
        return Ok(None);
    }
    let initial_work = *work;
    // Values and the tuple HeaderPair cursor.
    *work += 2;
    let live = LiveRegionSemanticSource::from_open_source(owner, source, left_word)?;
    let SemanticValue::Object(LiveSemanticObject::Resident(left)) = live.root_value()? else {
        return Ok(None);
    };
    let SemanticValue::Object(LiveSemanticObject::Resident(right)) = live.word_value(right_word)?
    else {
        return Ok(None);
    };
    let SemanticObjectHeader::Tuple { arity: left_len } =
        live.object_header(LiveSemanticObject::Resident(left))?
    else {
        return Ok(None);
    };
    let SemanticObjectHeader::Tuple { arity: right_len } =
        live.object_header(LiveSemanticObject::Resident(right))?
    else {
        return Ok(None);
    };
    let arity_order = left_len.cmp(&right_len);
    if arity_order != Ordering::Equal {
        return Ok(Some(arity_order));
    }
    if remaining.saturating_sub(*work - initial_work) < 3 {
        return Ok(None);
    }
    // Install precedes the forward expansion; final Expand and Finish need
    // two units if every field compares equal.
    *work += 1;
    for field in 0..left_len {
        if remaining.saturating_sub(*work - initial_work) < 3 {
            return Ok(None);
        }
        // Expand and Values; equal scalar ranks additionally use a cursor.
        *work += 2;
        let left_word = live.resident_field_word(left, field)?;
        let right_word = live.resident_field_word(right, field)?;
        if !is_immediate_execution_word(left_word) || !is_immediate_execution_word(right_word) {
            return Ok(None);
        }
        let SemanticValue::Scalar(left_scalar) = live.word_value(left_word)? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let SemanticValue::Scalar(right_scalar) = live.word_value(right_word)? else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let rank_order = scalar_rank(&left_scalar).cmp(&scalar_rank(&right_scalar));
        if rank_order != Ordering::Equal {
            return Ok(Some(rank_order));
        }
        let order = match (&left_scalar, &right_scalar) {
            (SemanticScalar::Atom(left), SemanticScalar::Atom(right)) => {
                let mut offset = 0;
                loop {
                    if *work - initial_work == remaining {
                        return Ok(None);
                    }
                    *work += 1;
                    match resume_lexical_name_order(left, right, offset)? {
                        PreparedLexicalNameOrderStep::Pending { next_offset } => {
                            offset = next_offset
                        }
                        PreparedLexicalNameOrderStep::Done(order) => break order,
                    }
                }
            }
            _ => {
                *work += 1;
                compare_scalars(&left_scalar, &right_scalar)
            }
        };
        if order != Ordering::Equal {
            return Ok(Some(order));
        }
    }
    if remaining.saturating_sub(*work - initial_work) < 2 {
        return Ok(None);
    }
    *work += 2;
    Ok(Some(Ordering::Equal))
}

impl PreparedLexicalSemanticSource<'_> {
    fn loader_root_atom_registry_index(&self) -> Option<u32> {
        match self {
            Self::Resident(_) => None,
            Self::RootedResident(_) => None,
            Self::Activated(source) => source.loader_root_atom_registry_index(),
            Self::Candidate(_) => None,
        }
    }

    fn wrap_resident_value(
        value: SemanticValue<'_, LiveSemanticObject>,
    ) -> SemanticValue<'_, PreparedLexicalSemanticObjectLocus> {
        match value {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => {
                SemanticValue::Object(PreparedLexicalSemanticObjectLocus::Resident(object))
            }
        }
    }

    fn wrap_activated_value(
        value: SemanticValue<'_, PreparedSemanticObject>,
    ) -> SemanticValue<'_, PreparedLexicalSemanticObjectLocus> {
        match value {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => {
                SemanticValue::Object(PreparedLexicalSemanticObjectLocus::Activated(object))
            }
        }
    }

    fn wrap_candidate_value(
        value: SemanticValue<'_, PreparedSemanticObject>,
    ) -> SemanticValue<'_, PreparedLexicalSemanticObjectLocus> {
        match value {
            SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
            SemanticValue::Object(object) => {
                SemanticValue::Object(PreparedLexicalSemanticObjectLocus::Candidate(object))
            }
        }
    }

    pub(super) fn value(
        &self,
        locus: PreparedLexicalSemanticValueLocus,
    ) -> Result<SemanticValue<'_, PreparedLexicalSemanticObjectLocus>, PersistentMapRejection> {
        match (self, locus) {
            (Self::Resident(source), PreparedLexicalSemanticValueLocus::Root) => {
                source.root_value().map(Self::wrap_resident_value)
            }
            (Self::RootedResident(source), locus) => source.value(locus),
            (
                Self::Resident(source),
                PreparedLexicalSemanticValueLocus::Child {
                    object: PreparedLexicalSemanticObjectLocus::Resident(object),
                    index,
                },
            ) => source
                .object_field_value(object, index)
                .map(Self::wrap_resident_value),
            (Self::Activated(source), PreparedLexicalSemanticValueLocus::Root) => {
                source.root_value().map(Self::wrap_activated_value)
            }
            (
                Self::Activated(source),
                PreparedLexicalSemanticValueLocus::Child {
                    object: PreparedLexicalSemanticObjectLocus::Activated(object),
                    index,
                },
            ) => source
                .object_field_value(object, index)
                .map(Self::wrap_activated_value),
            (Self::Candidate(source), PreparedLexicalSemanticValueLocus::Root) => {
                source.root_value().map(Self::wrap_candidate_value)
            }
            (
                Self::Candidate(source),
                PreparedLexicalSemanticValueLocus::Child {
                    object: PreparedLexicalSemanticObjectLocus::Candidate(object),
                    index,
                },
            ) => source
                .object_field_value(object, index)
                .map(Self::wrap_candidate_value),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn value_for_relation(
        &self,
        locus: PreparedLexicalSemanticValueLocus,
        relation: PreparedLexicalSemanticRelation,
    ) -> Result<SemanticValue<'_, PreparedLexicalSemanticObjectLocus>, PersistentMapRejection> {
        if relation != PreparedLexicalSemanticRelation::LoaderMapKeyOrder {
            return self.value(locus);
        }
        match (self, locus) {
            (Self::RootedResident(source), locus) => source.loader_value(locus),
            (Self::Activated(source), PreparedLexicalSemanticValueLocus::Root) => {
                source.root_value().map(Self::wrap_activated_value)
            }
            (
                Self::Activated(source),
                PreparedLexicalSemanticValueLocus::Child {
                    object: PreparedLexicalSemanticObjectLocus::Activated(object),
                    index,
                },
            ) => source
                .loader_object_field_value(object, index)
                .map(Self::wrap_activated_value),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    pub(super) fn prepare_get_map_elements_value_selection(
        &self,
        map: PreparedLexicalSemanticObjectLocus,
        pair: usize,
        pair_count: usize,
    ) -> Result<PreparedGetMapElementsValueSelection, PersistentMapRejection> {
        let value_index = pair_count
            .checked_add(pair)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        match (self, map) {
            (
                Self::Resident(source),
                PreparedLexicalSemanticObjectLocus::Resident(LiveSemanticObject::Resident(map)),
            ) => {
                let word = source.resident_field_word(map, value_index)?;
                let pin = source
                    .owner
                    .with_owner_term_ref(word, |term| term.pin())
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(PreparedGetMapElementsValueSelection::Resident(pin))
            }
            (
                Self::Resident(source),
                PreparedLexicalSemanticObjectLocus::Resident(LiveSemanticObject::Store {
                    descriptor,
                    object,
                }),
            ) => {
                let descriptor = source
                    .owner
                    .project_hamt_descriptor(descriptor)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let (semantic, semantic_root) = descriptor.detached_semantic()?;
                semantic
                    .map_value_import_at(semantic_root, object, pair)
                    .map(PreparedGetMapElementsValueSelection::Imported)
            }
            (Self::Activated(source), PreparedLexicalSemanticObjectLocus::Activated(object)) => {
                source
                    .prepare_get_map_elements_value_import(object, pair)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
                    .map(PreparedGetMapElementsValueSelection::Imported)
            }
            (Self::RootedResident(source), object) => {
                source.prepare_get_map_elements_value_selection(object, pair, pair_count)
            }
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }
}

impl ExactMapKeySemanticSource for PreparedLexicalSemanticSource<'_> {
    type Object = PreparedLexicalSemanticObjectLocus;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.value(PreparedLexicalSemanticValueLocus::Root)
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        match (self, object) {
            (Self::Resident(source), PreparedLexicalSemanticObjectLocus::Resident(object)) => {
                source.object_header(object)
            }
            (Self::RootedResident(source), object) => source.object_header(object),
            (Self::Activated(source), PreparedLexicalSemanticObjectLocus::Activated(object)) => {
                source.object_header(object)
            }
            (Self::Candidate(source), PreparedLexicalSemanticObjectLocus::Candidate(object)) => {
                source.object_header(object)
            }
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        match (self, object) {
            (Self::Resident(source), PreparedLexicalSemanticObjectLocus::Resident(object)) => {
                source.native_record_field_name(object, index)
            }
            (Self::RootedResident(source), object) => {
                source.native_record_field_name(object, index)
            }
            (Self::Activated(source), PreparedLexicalSemanticObjectLocus::Activated(object)) => {
                source.native_record_field_name(object, index)
            }
            (Self::Candidate(source), PreparedLexicalSemanticObjectLocus::Candidate(object)) => {
                source.native_record_field_name(object, index)
            }
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.value(PreparedLexicalSemanticValueLocus::Child { object, index })
    }
}

fn resume_lexical_hash_name(
    name: &str,
    offset: u64,
    state: (u64, u64),
) -> Result<PreparedLexicalHashStep<(u64, u64)>, PersistentMapRejection> {
    let offset = usize::try_from(offset).map_err(|_| PersistentMapRejection::CounterOverflow)?;
    if offset > name.len() {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    let mut hasher = MapKeyHasher64::from_checkpoint(state);
    let end = offset
        .checked_add(64)
        .ok_or(PersistentMapRejection::CounterOverflow)?
        .min(name.len());
    hasher.write(&name.as_bytes()[offset..end]);
    if end == name.len() {
        hasher.write_u8(0xff);
        Ok(PreparedLexicalHashStep::Done(hasher.checkpoint()))
    } else {
        Ok(PreparedLexicalHashStep::Pending {
            field: 0,
            next_offset: u64::try_from(end).map_err(|_| PersistentMapRejection::CounterOverflow)?,
            state: hasher.checkpoint(),
        })
    }
}

fn resume_lexical_scalar_hash(
    source: &PreparedLexicalSemanticSource<'_>,
    value: PreparedLexicalSemanticValueLocus,
    offset: u64,
    state: (u64, u64),
) -> Result<PreparedLexicalHashStep<u64>, PersistentMapRejection> {
    let SemanticValue::Scalar(scalar) = source.value(value)? else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    let mut hasher = MapKeyHasher64::from_checkpoint(state);
    match scalar {
        SemanticScalar::Atom(name) => match resume_lexical_hash_name(name, offset, state)? {
            PreparedLexicalHashStep::Pending {
                next_offset, state, ..
            } => Ok(PreparedLexicalHashStep::Pending {
                field: 0,
                next_offset,
                state,
            }),
            PreparedLexicalHashStep::Done(state) => Ok(PreparedLexicalHashStep::Done(
                MapKeyHasher64::from_checkpoint(state).finish(),
            )),
        },
        SemanticScalar::BigInt(value) => {
            let index =
                usize::try_from(offset).map_err(|_| PersistentMapRejection::CounterOverflow)?;
            let limb = value
                .limb(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            limb.hash(&mut hasher);
            let next = index
                .checked_add(1)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if next == value.limb_count() {
                Ok(PreparedLexicalHashStep::Done(hasher.finish()))
            } else {
                Ok(PreparedLexicalHashStep::Pending {
                    field: 0,
                    next_offset: u64::try_from(next)
                        .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                    state: hasher.checkpoint(),
                })
            }
        }
        SemanticScalar::Binary(binary) => {
            let (chunk, width) = binary
                .chunk_bits(offset)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            chunk.hash(&mut hasher);
            width.hash(&mut hasher);
            let next = offset
                .checked_add(u64::from(width))
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if next == binary.bit_len() {
                Ok(PreparedLexicalHashStep::Done(hasher.finish()))
            } else {
                Ok(PreparedLexicalHashStep::Pending {
                    field: 0,
                    next_offset: next,
                    state: hasher.checkpoint(),
                })
            }
        }
        _ => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

fn resume_lexical_header_hash(
    source: &PreparedLexicalSemanticSource<'_>,
    object: PreparedLexicalSemanticObjectLocus,
    field: usize,
    offset: u64,
    state: (u64, u64),
) -> Result<PreparedLexicalHashStep<PreparedLexicalSemanticHashHeader>, PersistentMapRejection> {
    let header = source.object_header(object)?;
    let resume_name = |name: &str, next_field: usize| {
        Ok(match resume_lexical_hash_name(name, offset, state)? {
            PreparedLexicalHashStep::Pending {
                next_offset, state, ..
            } => PreparedLexicalHashStep::Pending {
                field,
                next_offset,
                state,
            },
            PreparedLexicalHashStep::Done(state) => PreparedLexicalHashStep::Pending {
                field: next_field,
                next_offset: 0,
                state,
            },
        })
    };
    match header {
        SemanticObjectHeader::FunLocal {
            module,
            index,
            old_uniq,
            env_count,
            ..
        } => match field {
            0 => resume_name(module, 1),
            _ => {
                let mut hasher = MapKeyHasher64::from_checkpoint(state);
                index.hash(&mut hasher);
                old_uniq.hash(&mut hasher);
                env_count.hash(&mut hasher);
                Ok(PreparedLexicalHashStep::Done(
                    PreparedLexicalSemanticHashHeader::Fun(hasher.finish()),
                ))
            }
        },
        SemanticObjectHeader::FunExternal {
            module,
            function,
            arity,
        } => match field {
            0 => resume_name(module, 1),
            1 => resume_name(function, 2),
            _ => {
                let mut hasher = MapKeyHasher64::from_checkpoint(state);
                arity.hash(&mut hasher);
                Ok(PreparedLexicalHashStep::Done(
                    PreparedLexicalSemanticHashHeader::Fun(hasher.finish()),
                ))
            }
        },
        SemanticObjectHeader::Tuple { .. } => Ok(PreparedLexicalHashStep::Done(
            PreparedLexicalSemanticHashHeader::Tuple,
        )),
        SemanticObjectHeader::Cons => Ok(PreparedLexicalHashStep::Done(
            PreparedLexicalSemanticHashHeader::Cons,
        )),
        SemanticObjectHeader::Map { pair_count, .. } => Ok(PreparedLexicalHashStep::Done(
            PreparedLexicalSemanticHashHeader::Map(pair_count),
        )),
        SemanticObjectHeader::NativeRecord {
            module,
            name,
            is_exported,
            field_count,
        } => match field {
            0 => resume_name(module, 1),
            1 => resume_name(name, 2),
            2 => {
                let mut hasher = MapKeyHasher64::from_checkpoint(state);
                is_exported.hash(&mut hasher);
                field_count.hash(&mut hasher);
                Ok(PreparedLexicalHashStep::Pending {
                    field: 3,
                    next_offset: 0,
                    state: hasher.checkpoint(),
                })
            }
            field if field < field_count.saturating_add(3) => resume_name(
                source.native_record_field_name(object, field - 3)?,
                field
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?,
            ),
            _ => Ok(PreparedLexicalHashStep::Done(
                PreparedLexicalSemanticHashHeader::NativeRecord(
                    MapKeyHasher64::from_checkpoint(state).finish(),
                ),
            )),
        },
    }
}

fn lexical_header_hash_initial_state(header: SemanticObjectHeader<'_>) -> (u64, u64) {
    let mut hasher = MapKeyHasher64::new();
    match header {
        SemanticObjectHeader::FunLocal { .. } => 0_u8.hash(&mut hasher),
        SemanticObjectHeader::FunExternal { .. } => 1_u8.hash(&mut hasher),
        SemanticObjectHeader::Tuple { .. }
        | SemanticObjectHeader::Cons
        | SemanticObjectHeader::Map { .. }
        | SemanticObjectHeader::NativeRecord { .. } => {}
    }
    hasher.checkpoint()
}

fn lexical_object_hash_state(
    header: PreparedLexicalSemanticHashHeader,
    arity: usize,
) -> PreparedLexicalSemanticObjectHashState {
    match header {
        PreparedLexicalSemanticHashHeader::Map(_) => PreparedLexicalSemanticObjectHashState::Map {
            unordered: 0,
            pending_key: None,
        },
        PreparedLexicalSemanticHashHeader::Tuple => {
            PreparedLexicalSemanticObjectHashState::Linear(lexical_tuple_hasher(arity).checkpoint())
        }
        _ => {
            let mut hasher = MapKeyHasher64::new();
            match header {
                PreparedLexicalSemanticHashHeader::Fun(metadata) => {
                    8_u8.hash(&mut hasher);
                    metadata.hash(&mut hasher);
                }
                PreparedLexicalSemanticHashHeader::NativeRecord(metadata) => {
                    7_u8.hash(&mut hasher);
                    metadata.hash(&mut hasher);
                    arity.hash(&mut hasher);
                }
                PreparedLexicalSemanticHashHeader::Cons => {
                    6_u8.hash(&mut hasher);
                    arity.hash(&mut hasher);
                }
                PreparedLexicalSemanticHashHeader::Map(_)
                | PreparedLexicalSemanticHashHeader::Tuple => unreachable!(),
            }
            PreparedLexicalSemanticObjectHashState::Linear(hasher.checkpoint())
        }
    }
}

pub(super) fn validate_lexical_hash_object_arity(
    header: PreparedLexicalSemanticHashHeader,
    arity: usize,
) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
    if let PreparedLexicalSemanticHashHeader::Map(pair_count) = header
        && pair_count.checked_mul(2) != Some(arity)
    {
        return Err(PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed);
    }
    Ok(())
}

fn feed_lexical_object_hash(state: &mut PreparedLexicalSemanticObjectHashState, digest: u64) {
    match state {
        PreparedLexicalSemanticObjectHashState::Linear(checkpoint) => {
            let mut hasher = MapKeyHasher64::from_checkpoint(*checkpoint);
            digest.hash(&mut hasher);
            *checkpoint = hasher.checkpoint();
        }
        PreparedLexicalSemanticObjectHashState::Map {
            unordered,
            pending_key,
        } => {
            if let Some(key) = pending_key.take() {
                let mut pair = MapKeyHasher64::new();
                11_u8.hash(&mut pair);
                key.hash(&mut pair);
                digest.hash(&mut pair);
                *unordered ^= pair.finish();
            } else {
                *pending_key = Some(digest);
            }
        }
    }
}

fn finish_lexical_object_hash(
    header: PreparedLexicalSemanticHashHeader,
    state: PreparedLexicalSemanticObjectHashState,
) -> Result<u64, PersistentMapRejection> {
    match (header, state) {
        (
            PreparedLexicalSemanticHashHeader::Map(pair_count),
            PreparedLexicalSemanticObjectHashState::Map {
                unordered,
                pending_key: None,
            },
        ) => {
            let mut hasher = MapKeyHasher64::new();
            10_u8.hash(&mut hasher);
            pair_count.hash(&mut hasher);
            unordered.hash(&mut hasher);
            Ok(hasher.finish())
        }
        (
            PreparedLexicalSemanticHashHeader::Fun(_)
            | PreparedLexicalSemanticHashHeader::Tuple
            | PreparedLexicalSemanticHashHeader::NativeRecord(_)
            | PreparedLexicalSemanticHashHeader::Cons,
            PreparedLexicalSemanticObjectHashState::Linear(checkpoint),
        ) => Ok(MapKeyHasher64::from_checkpoint(checkpoint).finish()),
        _ => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

fn resume_lexical_name_pair(
    left: &str,
    right: &str,
    offset: u64,
) -> Result<PreparedLexicalNamePairStep, PersistentMapRejection> {
    if left.len() != right.len() {
        return Ok(PreparedLexicalNamePairStep::Done(false));
    }
    let offset = usize::try_from(offset).map_err(|_| PersistentMapRejection::CounterOverflow)?;
    if offset >= left.len() {
        return Ok(PreparedLexicalNamePairStep::Done(true));
    }
    let end = offset
        .checked_add(64)
        .ok_or(PersistentMapRejection::CounterOverflow)?
        .min(left.len());
    if left.as_bytes()[offset..end] != right.as_bytes()[offset..end] {
        return Ok(PreparedLexicalNamePairStep::Done(false));
    }
    Ok(if end == left.len() {
        PreparedLexicalNamePairStep::Done(true)
    } else {
        PreparedLexicalNamePairStep::Pending {
            next_offset: u64::try_from(end).map_err(|_| PersistentMapRejection::CounterOverflow)?,
        }
    })
}

fn resume_lexical_name_order(
    left: &str,
    right: &str,
    offset: u64,
) -> Result<PreparedLexicalNameOrderStep, PersistentMapRejection> {
    let offset = usize::try_from(offset).map_err(|_| PersistentMapRejection::CounterOverflow)?;
    let shared = left.len().min(right.len());
    if offset >= shared {
        return Ok(PreparedLexicalNameOrderStep::Done(
            left.len().cmp(&right.len()),
        ));
    }
    let end = offset
        .checked_add(64)
        .ok_or(PersistentMapRejection::CounterOverflow)?
        .min(shared);
    let order = left.as_bytes()[offset..end].cmp(&right.as_bytes()[offset..end]);
    if order != Ordering::Equal {
        return Ok(PreparedLexicalNameOrderStep::Done(order));
    }
    Ok(if end == shared {
        PreparedLexicalNameOrderStep::Done(left.len().cmp(&right.len()))
    } else {
        PreparedLexicalNameOrderStep::Pending {
            next_offset: u64::try_from(end).map_err(|_| PersistentMapRejection::CounterOverflow)?,
        }
    })
}

fn resume_exact_header_pair(
    left_source: &PreparedLexicalSemanticSource<'_>,
    right_source: &PreparedLexicalSemanticSource<'_>,
    left_object: PreparedLexicalSemanticObjectLocus,
    right_object: PreparedLexicalSemanticObjectLocus,
    field: usize,
    offset: u64,
) -> Result<PreparedLexicalHeaderPairStep, PersistentMapRejection> {
    let left = left_source.object_header(left_object)?;
    let right = right_source.object_header(right_object)?;
    if left.rank() != right.rank() {
        return Ok(PreparedLexicalHeaderPairStep::Equality(false));
    }
    let name = |left: &str, right: &str, next_field: usize| {
        Ok(match resume_lexical_name_pair(left, right, offset)? {
            PreparedLexicalNamePairStep::Pending { next_offset } => {
                PreparedLexicalHeaderPairStep::Pending { field, next_offset }
            }
            PreparedLexicalNamePairStep::Done(false) => {
                PreparedLexicalHeaderPairStep::Equality(false)
            }
            PreparedLexicalNamePairStep::Done(true) => PreparedLexicalHeaderPairStep::Pending {
                field: next_field,
                next_offset: 0,
            },
        })
    };
    match (left, right) {
        (
            SemanticObjectHeader::FunLocal {
                module: left_module,
                index: left_index,
                old_uniq: left_uniq,
                arity: _,
                env_count: left_env,
            },
            SemanticObjectHeader::FunLocal {
                module: right_module,
                index: right_index,
                old_uniq: right_uniq,
                arity: _,
                env_count: right_env,
            },
        ) => match field {
            0 => name(left_module, right_module, 1),
            _ => Ok(PreparedLexicalHeaderPairStep::Equality(
                left_index == right_index && left_uniq == right_uniq && left_env == right_env,
            )),
        },
        (
            SemanticObjectHeader::FunExternal {
                module: left_module,
                function: left_function,
                arity: left_arity,
            },
            SemanticObjectHeader::FunExternal {
                module: right_module,
                function: right_function,
                arity: right_arity,
            },
        ) => match field {
            0 => name(left_module, right_module, 1),
            1 => name(left_function, right_function, 2),
            _ => Ok(PreparedLexicalHeaderPairStep::Equality(
                left_arity == right_arity,
            )),
        },
        (SemanticObjectHeader::FunLocal { .. }, SemanticObjectHeader::FunExternal { .. })
        | (SemanticObjectHeader::FunExternal { .. }, SemanticObjectHeader::FunLocal { .. }) => {
            Ok(PreparedLexicalHeaderPairStep::Equality(false))
        }
        (
            SemanticObjectHeader::Tuple { arity: left },
            SemanticObjectHeader::Tuple { arity: right },
        ) => Ok(PreparedLexicalHeaderPairStep::Equality(left == right)),
        (SemanticObjectHeader::Cons, SemanticObjectHeader::Cons) => {
            Ok(PreparedLexicalHeaderPairStep::Equality(true))
        }
        (
            SemanticObjectHeader::NativeRecord {
                module: left_module,
                name: left_name,
                is_exported: left_exported,
                field_count: left_count,
            },
            SemanticObjectHeader::NativeRecord {
                module: right_module,
                name: right_name,
                is_exported: right_exported,
                field_count: right_count,
            },
        ) => {
            if left_exported != right_exported || left_count != right_count {
                return Ok(PreparedLexicalHeaderPairStep::Equality(false));
            }
            match field {
                0 => name(left_module, right_module, 1),
                1 => name(left_name, right_name, 2),
                field if field < left_count.saturating_add(2) => {
                    let index = field - 2;
                    name(
                        left_source.native_record_field_name(left_object, index)?,
                        right_source.native_record_field_name(right_object, index)?,
                        field
                            .checked_add(1)
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                    )
                }
                _ => Ok(PreparedLexicalHeaderPairStep::Equality(true)),
            }
        }
        (
            SemanticObjectHeader::Map {
                pair_count: left_pairs,
                field_count: left_fields,
            },
            SemanticObjectHeader::Map {
                pair_count: right_pairs,
                field_count: right_fields,
            },
        ) => Ok(PreparedLexicalHeaderPairStep::Equality(
            left_pairs == right_pairs && left_fields == right_fields,
        )),
        _ => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

fn resume_ordered_header_pair(
    left_source: &PreparedLexicalSemanticSource<'_>,
    right_source: &PreparedLexicalSemanticSource<'_>,
    left_object: PreparedLexicalSemanticObjectLocus,
    right_object: PreparedLexicalSemanticObjectLocus,
    field: usize,
    offset: u64,
) -> Result<PreparedLexicalHeaderPairStep, PersistentMapRejection> {
    let left = left_source.object_header(left_object)?;
    let right = right_source.object_header(right_object)?;
    let rank = left.rank().cmp(&right.rank());
    if rank != Ordering::Equal {
        return Ok(PreparedLexicalHeaderPairStep::Ordering(rank));
    }
    let name = |left: &str, right: &str, next_field: usize| {
        Ok(match resume_lexical_name_order(left, right, offset)? {
            PreparedLexicalNameOrderStep::Pending { next_offset } => {
                PreparedLexicalHeaderPairStep::Pending { field, next_offset }
            }
            PreparedLexicalNameOrderStep::Done(Ordering::Equal) => {
                PreparedLexicalHeaderPairStep::Pending {
                    field: next_field,
                    next_offset: 0,
                }
            }
            PreparedLexicalNameOrderStep::Done(order) => {
                PreparedLexicalHeaderPairStep::Ordering(order)
            }
        })
    };
    match (left, right) {
        (
            SemanticObjectHeader::FunLocal {
                module: left_module,
                index: left_index,
                old_uniq: left_uniq,
                arity: _,
                env_count: left_env,
            },
            SemanticObjectHeader::FunLocal {
                module: right_module,
                index: right_index,
                old_uniq: right_uniq,
                arity: _,
                env_count: right_env,
            },
        ) => match field {
            0 => name(left_module, right_module, 1),
            _ => Ok(PreparedLexicalHeaderPairStep::Ordering(
                left_index
                    .cmp(&right_index)
                    .then_with(|| left_uniq.cmp(&right_uniq))
                    .then_with(|| left_env.cmp(&right_env)),
            )),
        },
        (
            SemanticObjectHeader::FunExternal {
                module: left_module,
                function: left_function,
                arity: left_arity,
            },
            SemanticObjectHeader::FunExternal {
                module: right_module,
                function: right_function,
                arity: right_arity,
            },
        ) => match field {
            0 => name(left_module, right_module, 1),
            1 => name(left_function, right_function, 2),
            _ => Ok(PreparedLexicalHeaderPairStep::Ordering(
                left_arity.cmp(&right_arity),
            )),
        },
        (SemanticObjectHeader::FunLocal { .. }, SemanticObjectHeader::FunExternal { .. }) => {
            Ok(PreparedLexicalHeaderPairStep::Ordering(Ordering::Less))
        }
        (SemanticObjectHeader::FunExternal { .. }, SemanticObjectHeader::FunLocal { .. }) => {
            Ok(PreparedLexicalHeaderPairStep::Ordering(Ordering::Greater))
        }
        (
            SemanticObjectHeader::Tuple { arity: left },
            SemanticObjectHeader::Tuple { arity: right },
        ) => Ok(PreparedLexicalHeaderPairStep::Ordering(left.cmp(&right))),
        (SemanticObjectHeader::Cons, SemanticObjectHeader::Cons) => {
            Ok(PreparedLexicalHeaderPairStep::Ordering(Ordering::Equal))
        }
        (
            SemanticObjectHeader::NativeRecord {
                module: left_module,
                name: left_name,
                is_exported: left_exported,
                field_count: left_count,
            },
            SemanticObjectHeader::NativeRecord {
                module: right_module,
                name: right_name,
                is_exported: right_exported,
                field_count: right_count,
            },
        ) => match field {
            0 => name(left_module, right_module, 1),
            1 => name(left_name, right_name, 2),
            2 => {
                let metadata = left_exported
                    .cmp(&right_exported)
                    .then_with(|| left_count.cmp(&right_count));
                if metadata == Ordering::Equal {
                    Ok(PreparedLexicalHeaderPairStep::Pending {
                        field: 3,
                        next_offset: 0,
                    })
                } else {
                    Ok(PreparedLexicalHeaderPairStep::Ordering(metadata))
                }
            }
            field if field < left_count.saturating_add(3) => {
                let index = field - 3;
                name(
                    left_source.native_record_field_name(left_object, index)?,
                    right_source.native_record_field_name(right_object, index)?,
                    field
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
            }
            _ => Ok(PreparedLexicalHeaderPairStep::Ordering(Ordering::Equal)),
        },
        (
            SemanticObjectHeader::Map {
                pair_count: left, ..
            },
            SemanticObjectHeader::Map {
                pair_count: right, ..
            },
        ) => Ok(PreparedLexicalHeaderPairStep::Ordering(left.cmp(&right))),
        _ => Err(PersistentMapRejection::InvalidFragmentProjection),
    }
}

fn compare_small_magnitude_to_float(magnitude: u64, float: ExactFiniteFloat) -> Ordering {
    let bits = float.0;
    let raw_exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & 0x000f_ffff_ffff_ffff;
    let significand = if raw_exponent == 0 {
        fraction
    } else {
        fraction | 0x0010_0000_0000_0000
    };
    let exponent = if raw_exponent == 0 {
        -1074
    } else {
        raw_exponent - 1075
    };
    if exponent < 0 {
        let right_shift = u32::try_from(-exponent).expect("finite f64 exponent fits u32");
        if right_shift >= 64 {
            return if magnitude == 0 {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let integer = significand >> right_shift;
        let remainder = significand & ((1_u64 << right_shift) - 1);
        return magnitude.cmp(&integer).then_with(|| {
            if remainder == 0 {
                Ordering::Equal
            } else {
                Ordering::Less
            }
        });
    }
    let shift = exponent as u32;
    if shift >= 64 || significand > (u64::MAX >> shift) {
        Ordering::Less
    } else {
        magnitude.cmp(&(significand << shift))
    }
}

fn shifted_significand_shape(float: ExactFiniteFloat) -> Option<(u64, u32, usize)> {
    let bits = float.0;
    let raw_exponent = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & 0x000f_ffff_ffff_ffff;
    let significand = if raw_exponent == 0 {
        fraction
    } else {
        fraction | 0x0010_0000_0000_0000
    };
    let exponent = if raw_exponent == 0 {
        -1074
    } else {
        raw_exponent - 1075
    };
    let shift = u32::try_from(exponent).ok()?;
    let low_zeros = usize::try_from(shift / 64).ok()?;
    let intra = shift % 64;
    let significant_limbs = usize::from(intra != 0 && significand > (u64::MAX >> intra)) + 1;
    let limb_count = low_zeros.checked_add(significant_limbs)?;
    Some((significand, shift, limb_count))
}

fn shifted_significand_limb(significand: u64, shift: u32, index: usize) -> u64 {
    let low_zeros = (shift / 64) as usize;
    let intra = shift % 64;
    if index < low_zeros {
        0
    } else if index == low_zeros {
        significand << intra
    } else if index == low_zeros + 1 && intra != 0 {
        significand >> (64 - intra)
    } else {
        0
    }
}

fn compare_integer_float_step(
    small: Option<i64>,
    big: Option<CanonicalBigInt<'_>>,
    float: ExactFiniteFloat,
    offset: u64,
) -> Result<PreparedLexicalScalarPairStep, PersistentMapRejection> {
    let float_value = f64::from_bits(float.0);
    if float_value == 0.0 {
        let order = match (small, big) {
            (Some(value), None) => value.cmp(&0),
            (None, Some(value)) if value.negative() => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
        };
        return Ok(PreparedLexicalScalarPairStep::Ordering(order));
    }
    let integer_negative = small
        .map(i64::is_negative)
        .or_else(|| big.map(CanonicalBigInt::negative));
    let integer_negative =
        integer_negative.ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
    let float_negative = float.0 >> 63 != 0;
    if integer_negative != float_negative {
        return Ok(PreparedLexicalScalarPairStep::Ordering(
            if integer_negative {
                Ordering::Less
            } else {
                Ordering::Greater
            },
        ));
    }
    let magnitude = if let Some(value) = small {
        compare_small_magnitude_to_float(value.unsigned_abs(), float)
    } else {
        let big = big.ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
        if let Some((significand, shift, expected_len)) = shifted_significand_shape(float) {
            let len_order = big.limb_count().cmp(&expected_len);
            if len_order != Ordering::Equal {
                len_order
            } else {
                let offset =
                    usize::try_from(offset).map_err(|_| PersistentMapRejection::CounterOverflow)?;
                if offset >= expected_len {
                    Ordering::Equal
                } else {
                    let index = expected_len - 1 - offset;
                    let order = big
                        .limb(index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                        .cmp(&shifted_significand_limb(significand, shift, index));
                    if order != Ordering::Equal {
                        order
                    } else if offset + 1 < expected_len {
                        return Ok(PreparedLexicalScalarPairStep::Pending {
                            next_offset: offset
                                .checked_add(1)
                                .and_then(|next| u64::try_from(next).ok())
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                        });
                    } else {
                        Ordering::Equal
                    }
                }
            }
        } else {
            Ordering::Greater
        }
    };
    Ok(PreparedLexicalScalarPairStep::Ordering(
        if integer_negative {
            magnitude.reverse()
        } else {
            magnitude
        },
    ))
}

/// Compare arithmetic leaves without exposing a source cursor or charging work.
/// The yielding reader below retains its per-limb cursor and calls the same
/// integer/float arithmetic.
pub(super) fn compare_arithmetic_scalars(
    left: &SemanticScalar<'_>,
    right: &SemanticScalar<'_>,
) -> Result<Ordering, PersistentMapRejection> {
    let (small, big, float, reverse) = match (left, right) {
        (SemanticScalar::Small(integer), SemanticScalar::Float(float)) => {
            (Some(integer.value()), None, *float, false)
        }
        (SemanticScalar::BigInt(integer), SemanticScalar::Float(float)) => {
            (None, Some(*integer), *float, false)
        }
        (SemanticScalar::Float(float), SemanticScalar::Small(integer)) => {
            (Some(integer.value()), None, *float, true)
        }
        (SemanticScalar::Float(float), SemanticScalar::BigInt(integer)) => {
            (None, Some(*integer), *float, true)
        }
        (SemanticScalar::Float(left), SemanticScalar::Float(right)) => {
            return Ok(f64::from_bits(left.0)
                .partial_cmp(&f64::from_bits(right.0))
                .expect("admitted arithmetic floats are finite"));
        }
        _ => return Ok(compare_scalars(left, right)),
    };
    let mut offset = 0;
    loop {
        match compare_integer_float_step(small, big, float, offset)? {
            PreparedLexicalScalarPairStep::Pending { next_offset } => offset = next_offset,
            PreparedLexicalScalarPairStep::Ordering(order) => {
                return Ok(if reverse { order.reverse() } else { order });
            }
            PreparedLexicalScalarPairStep::Equality(_) => {
                unreachable!("numeric order returns order")
            }
        }
    }
}

fn resume_lexical_scalar_order(
    left_source: &PreparedLexicalSemanticSource<'_>,
    right_source: &PreparedLexicalSemanticSource<'_>,
    left_locus: PreparedLexicalSemanticValueLocus,
    right_locus: PreparedLexicalSemanticValueLocus,
    offset: u64,
    relation: PreparedLexicalSemanticRelation,
) -> Result<PreparedLexicalScalarPairStep, PersistentMapRejection> {
    let (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) = (
        left_source.value_for_relation(left_locus, relation)?,
        right_source.value_for_relation(right_locus, relation)?,
    ) else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    let arithmetic = relation == PreparedLexicalSemanticRelation::ArithmeticOrder;
    match (left, right) {
        (SemanticScalar::Binary(left), SemanticScalar::Binary(right)) => {
            let shared = left.bit_len().min(right.bit_len());
            if offset >= shared {
                return Ok(PreparedLexicalScalarPairStep::Ordering(
                    left.bit_len().cmp(&right.bit_len()),
                ));
            }
            let (left_chunk, left_width) = left
                .chunk_bits(offset)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let (right_chunk, right_width) = right
                .chunk_bits(offset)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let width = left_width
                .min(right_width)
                .min(u8::try_from(shared - offset).unwrap_or(64));
            let mask = u64::MAX << (64 - u32::from(width));
            let order = (left_chunk & mask).cmp(&(right_chunk & mask));
            if order != Ordering::Equal {
                return Ok(PreparedLexicalScalarPairStep::Ordering(order));
            }
            let next_offset = offset
                .checked_add(u64::from(width))
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            Ok(if next_offset == shared {
                PreparedLexicalScalarPairStep::Ordering(left.bit_len().cmp(&right.bit_len()))
            } else {
                PreparedLexicalScalarPairStep::Pending { next_offset }
            })
        }
        (SemanticScalar::BigInt(left), SemanticScalar::BigInt(right)) => {
            let sign_order = left.negative().cmp(&right.negative()).reverse();
            if sign_order != Ordering::Equal {
                return Ok(PreparedLexicalScalarPairStep::Ordering(sign_order));
            }
            let len_order = left.limb_count().cmp(&right.limb_count());
            if len_order != Ordering::Equal {
                return Ok(PreparedLexicalScalarPairStep::Ordering(
                    if left.negative() {
                        len_order.reverse()
                    } else {
                        len_order
                    },
                ));
            }
            let offset =
                usize::try_from(offset).map_err(|_| PersistentMapRejection::CounterOverflow)?;
            if offset >= left.limb_count() {
                return Ok(PreparedLexicalScalarPairStep::Ordering(Ordering::Equal));
            }
            let index = left.limb_count() - 1 - offset;
            let order = left
                .limb(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                .cmp(
                    &right
                        .limb(index)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                );
            if order != Ordering::Equal {
                return Ok(PreparedLexicalScalarPairStep::Ordering(
                    if left.negative() {
                        order.reverse()
                    } else {
                        order
                    },
                ));
            }
            Ok(if offset + 1 == left.limb_count() {
                PreparedLexicalScalarPairStep::Ordering(Ordering::Equal)
            } else {
                PreparedLexicalScalarPairStep::Pending {
                    next_offset: u64::try_from(offset + 1)
                        .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                }
            })
        }
        (SemanticScalar::Atom(left), SemanticScalar::Atom(right)) => {
            Ok(match resume_lexical_name_order(left, right, offset)? {
                PreparedLexicalNameOrderStep::Pending { next_offset } => {
                    PreparedLexicalScalarPairStep::Pending { next_offset }
                }
                PreparedLexicalNameOrderStep::Done(order) => {
                    PreparedLexicalScalarPairStep::Ordering(order)
                }
            })
        }
        (SemanticScalar::Small(left), SemanticScalar::Float(right)) if arithmetic => {
            compare_integer_float_step(Some(left.value()), None, right, offset)
        }
        (SemanticScalar::BigInt(left), SemanticScalar::Float(right)) if arithmetic => {
            compare_integer_float_step(None, Some(left), right, offset)
        }
        (SemanticScalar::Float(left), SemanticScalar::Small(right)) if arithmetic => Ok(
            match compare_integer_float_step(Some(right.value()), None, left, offset)? {
                PreparedLexicalScalarPairStep::Pending { next_offset } => {
                    PreparedLexicalScalarPairStep::Pending { next_offset }
                }
                PreparedLexicalScalarPairStep::Ordering(order) => {
                    PreparedLexicalScalarPairStep::Ordering(order.reverse())
                }
                PreparedLexicalScalarPairStep::Equality(_) => unreachable!(),
            },
        ),
        (SemanticScalar::Float(left), SemanticScalar::BigInt(right)) if arithmetic => Ok(
            match compare_integer_float_step(None, Some(right), left, offset)? {
                PreparedLexicalScalarPairStep::Pending { next_offset } => {
                    PreparedLexicalScalarPairStep::Pending { next_offset }
                }
                PreparedLexicalScalarPairStep::Ordering(order) => {
                    PreparedLexicalScalarPairStep::Ordering(order.reverse())
                }
                PreparedLexicalScalarPairStep::Equality(_) => unreachable!(),
            },
        ),
        (SemanticScalar::Float(left), SemanticScalar::Float(right)) if arithmetic => {
            Ok(PreparedLexicalScalarPairStep::Ordering(
                f64::from_bits(left.0)
                    .partial_cmp(&f64::from_bits(right.0))
                    .expect("selected finite floats have a total arithmetic order"),
            ))
        }
        (left, right) => Ok(PreparedLexicalScalarPairStep::Ordering(compare_scalars(
            &left, &right,
        ))),
    }
}

fn resume_lexical_scalar_pair(
    left_source: &PreparedLexicalSemanticSource<'_>,
    right_source: &PreparedLexicalSemanticSource<'_>,
    left_locus: PreparedLexicalSemanticValueLocus,
    right_locus: PreparedLexicalSemanticValueLocus,
    offset: u64,
    relation: PreparedLexicalSemanticRelation,
) -> Result<PreparedLexicalScalarPairStep, PersistentMapRejection> {
    let equality = relation
        .equality()
        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
    let (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) = (
        left_source.value(left_locus)?,
        right_source.value(right_locus)?,
    ) else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    match (left, right) {
        (SemanticScalar::Binary(left), SemanticScalar::Binary(right)) => {
            if left.bit_len() != right.bit_len() {
                return Ok(PreparedLexicalScalarPairStep::Equality(false));
            }
            if offset >= left.bit_len() {
                return Ok(PreparedLexicalScalarPairStep::Equality(true));
            }
            let (left_chunk, left_width) = left
                .chunk_bits(offset)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let (right_chunk, right_width) = right
                .chunk_bits(offset)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if left_width != right_width || left_chunk != right_chunk {
                return Ok(PreparedLexicalScalarPairStep::Equality(false));
            }
            Ok(
                if offset
                    .checked_add(u64::from(left_width))
                    .ok_or(PersistentMapRejection::CounterOverflow)?
                    >= left.bit_len()
                {
                    PreparedLexicalScalarPairStep::Equality(true)
                } else {
                    PreparedLexicalScalarPairStep::Pending {
                        next_offset: offset
                            .checked_add(u64::from(left_width))
                            .ok_or(PersistentMapRejection::CounterOverflow)?,
                    }
                },
            )
        }
        (SemanticScalar::BigInt(left), SemanticScalar::BigInt(right)) => {
            if left.negative() != right.negative() || left.limb_count() != right.limb_count() {
                return Ok(PreparedLexicalScalarPairStep::Equality(false));
            }
            let index =
                usize::try_from(offset).map_err(|_| PersistentMapRejection::CounterOverflow)?;
            if index >= left.limb_count() {
                return Ok(PreparedLexicalScalarPairStep::Equality(true));
            }
            if left.limb(index) != right.limb(index) {
                return Ok(PreparedLexicalScalarPairStep::Equality(false));
            }
            Ok(if index + 1 == left.limb_count() {
                PreparedLexicalScalarPairStep::Equality(true)
            } else {
                PreparedLexicalScalarPairStep::Pending {
                    next_offset: offset
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                }
            })
        }
        (SemanticScalar::Atom(left), SemanticScalar::Atom(right)) => {
            Ok(match resume_lexical_name_pair(left, right, offset)? {
                PreparedLexicalNamePairStep::Pending { next_offset } => {
                    PreparedLexicalScalarPairStep::Pending { next_offset }
                }
                PreparedLexicalNamePairStep::Done(equal) => {
                    PreparedLexicalScalarPairStep::Equality(equal)
                }
            })
        }
        (left, right) => Ok(PreparedLexicalScalarPairStep::Equality(scalar_equal_with(
            &left, &right, equality,
        ))),
    }
}

pub(super) fn map_lexical_semantic_rejection(
    rejection: PersistentMapRejection,
) -> PreparedLexicalSemanticWorkspaceRejection {
    match rejection {
        PersistentMapRejection::CounterOverflow => {
            PreparedLexicalSemanticWorkspaceRejection::Capacity
        }
        PersistentMapRejection::Storage { .. }
        | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
            PreparedLexicalSemanticWorkspaceRejection::Allocation
        }
        PersistentMapRejection::CyclicFragmentGraph => {
            PreparedLexicalSemanticWorkspaceRejection::CyclicSemanticSource
        }
        _ => PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed,
    }
}

fn install_no_growth_lexical_pair_object(
    workspace: &mut PreparedLexicalSemanticWorkspace,
    left: PreparedLexicalSemanticObjectLocus,
    right: PreparedLexicalSemanticObjectLocus,
    arity: usize,
    exact_prefix: usize,
    relation: PreparedLexicalSemanticRelation,
) -> Result<(), PreparedLexicalSemanticWorkspaceRejection> {
    match workspace.pair_seen.get(&(left, right, relation)).copied() {
        Some(PreparedLexicalSemanticPairVisit::Active) => {
            return Err(PreparedLexicalSemanticWorkspaceRejection::CyclicSemanticSource);
        }
        Some(PreparedLexicalSemanticPairVisit::Done) => {
            workspace.pair_tasks.pop();
        }
        None => {
            let additional = if arity == 0 { 1 } else { 2 };
            let required_tasks = workspace
                .pair_tasks
                .len()
                .checked_sub(1)
                .and_then(|len| len.checked_add(additional))
                .ok_or(PreparedLexicalSemanticWorkspaceRejection::Capacity)?;
            if workspace.pair_seen.len() == workspace.pair_seen.capacity()
                || required_tasks > workspace.pair_tasks.capacity()
            {
                return Err(PreparedLexicalSemanticWorkspaceRejection::WorkspaceCapacityMismatch);
            }
            workspace.pair_seen.insert(
                (left, right, relation),
                PreparedLexicalSemanticPairVisit::Active,
            );
            #[cfg(feature = "test-observability")]
            crate::storage_access_observation::note_semantic_seen_insertion();
            workspace.pair_tasks.pop();
            workspace
                .pair_tasks
                .push(PreparedLexicalSemanticPairTask::Finish(
                    left, right, relation,
                ));
            if arity != 0 {
                workspace
                    .pair_tasks
                    .push(PreparedLexicalSemanticPairTask::Expand {
                        left,
                        right,
                        next_child: if relation.orders() { 0 } else { arity },
                        arity,
                        exact_prefix,
                        relation,
                    });
            }
        }
    }
    Ok(())
}

impl RegionSetOwner {
    pub(super) fn lexical_semantic_source<'source>(
        &'source self,
        operand: PreparedLexicalSemanticOperandRef<'source>,
    ) -> Result<PreparedLexicalSemanticSource<'source>, PersistentMapRejection> {
        match operand {
            PreparedLexicalSemanticOperandRef::Resident(word) => {
                LiveRegionSemanticSource::new(self, word)
                    .map(PreparedLexicalSemanticSource::Resident)
            }
            PreparedLexicalSemanticOperandRef::Activated(term) => {
                Ok(PreparedLexicalSemanticSource::Activated(term))
            }
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the optional invocation-local reader shares the existing exact role and workspace projections"
    )]
    pub(super) fn map_update_semantic_operand_source<'source>(
        &'source self,
        roots: PreparedMapUpdateResidentRootSet<'source>,
        operand: PreparedLexicalSemanticOperandRef<'source>,
        canonical_role: Option<usize>,
        identities: &'source HashMap<LiveSemanticObject, usize>,
        map_schedules: &'source [PreparedMapUpdateResidentMapSchedule],
        map_schedule_indices: &'source HashMap<usize, usize>,
        open_source: Option<&'source LiveB5Source<'source>>,
        wire_identity: &mut Option<(erly_symbols::Atom, u32)>,
    ) -> Result<PreparedLexicalSemanticSource<'source>, PersistentMapRejection> {
        match operand {
            PreparedLexicalSemanticOperandRef::Resident(_) => {
                let role =
                    canonical_role.ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                match open_source {
                    Some(source) => {
                        if wire_identity.is_none() {
                            *wire_identity =
                                Some(source.marker().current_vm_wire_identity().map_err(|_| {
                                    PersistentMapRejection::InvalidFragmentProjection
                                })?);
                        }
                        RootedLiveRegionSemanticSource::from_open_source(
                            self,
                            (
                                source,
                                wire_identity
                                    .as_ref()
                                    .expect("the lexical wire identity is initialized"),
                            ),
                            roots,
                            role,
                            identities,
                            map_schedules,
                            map_schedule_indices,
                        )
                    }
                    None => RootedLiveRegionSemanticSource::new(
                        self,
                        roots,
                        role,
                        identities,
                        map_schedules,
                        map_schedule_indices,
                    ),
                }
                .map(PreparedLexicalSemanticSource::RootedResident)
            }
            PreparedLexicalSemanticOperandRef::Activated(term) => {
                Ok(PreparedLexicalSemanticSource::Activated(term))
            }
        }
    }

    /// Lower owner-only backend for one exact-equality lexical read.
    ///
    /// This method grants no scheduler RunLease or continuation authority.
    /// Production live process owners are reachable only through
    /// `dreamvm-gc`'s `ProcessTermScope`, whose wrapper re-resolves the upper
    /// holder coordinates for each bounded invocation. Direct term-crate calls
    /// are confined to owner-local evidence.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_pair(
        &self,
        workspace: &mut PreparedLexicalSemanticWorkspace,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<PreparedLexicalSemanticWorkspaceProgress, PreparedLexicalSemanticWorkspaceFailure>
    {
        let mut failure_work_charged = 0;
        let result = self.start_or_resume_lexical_semantic_pair_inner(
            workspace,
            capability,
            purpose,
            left,
            right,
            work_budget,
            &mut failure_work_charged,
        );
        match result {
            Ok(progress) => Ok(progress),
            Err(rejection) => {
                workspace.clear();
                Err(PreparedLexicalSemanticWorkspaceFailure {
                    rejection,
                    work_charged: failure_work_charged,
                })
            }
        }
    }

    /// Lower owner-only backend for one reduction-bounded exact hash.
    #[doc(hidden)]
    pub fn start_or_resume_lexical_semantic_hash(
        &self,
        workspace: &mut PreparedLexicalSemanticWorkspace,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        operand: PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
    ) -> Result<PreparedLexicalSemanticWorkspaceProgress, PreparedLexicalSemanticWorkspaceFailure>
    {
        let source = self.lexical_semantic_source(operand).map_err(|rejection| {
            workspace.clear();
            PreparedLexicalSemanticWorkspaceFailure {
                rejection: map_lexical_semantic_rejection(rejection),
                work_charged: 0,
            }
        })?;
        self.start_or_resume_lexical_semantic_hash_source(
            workspace,
            capability,
            source,
            work_budget,
        )
    }

    pub(super) fn start_or_resume_lexical_semantic_hash_source(
        &self,
        workspace: &mut PreparedLexicalSemanticWorkspace,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        source: PreparedLexicalSemanticSource<'_>,
        work_budget: usize,
    ) -> Result<PreparedLexicalSemanticWorkspaceProgress, PreparedLexicalSemanticWorkspaceFailure>
    {
        let mut failure_work_charged = 0;
        let result = (|| {
            if work_budget == 0 {
                return Err(PreparedLexicalSemanticWorkspaceRejection::EmptyWorkBudget);
            }
            let observed = self
                .lexical_root_scan_identity(capability.vm())
                .map_err(PreparedLexicalSemanticWorkspaceRejection::TermDomain)?;
            if let Some(operation) = workspace.operation.as_ref() {
                if !operation.identity.same_publication(&observed) {
                    workspace.clear();
                    return Err(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged);
                }
                if operation.purpose != PreparedLexicalSemanticPurpose::ExactHash {
                    workspace.clear();
                    return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
                }
                if !operation.qualification.matches_activated(capability) {
                    workspace.clear();
                    return Err(PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged);
                }
                if let Some((required_tasks, required_seen)) = workspace.pending_hash_capacity {
                    return Ok(PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                        work_charged: 0,
                        required_tasks,
                        required_seen,
                    });
                }
            } else {
                if let Some((required_tasks, required_seen)) = workspace.pending_hash_capacity {
                    return Ok(PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                        work_charged: 0,
                        required_tasks,
                        required_seen,
                    });
                }
                workspace.clear();
                if workspace.hash_tasks.capacity() == 0 {
                    workspace.pending_hash_capacity = Some((1, 0));
                    return Ok(PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                        work_charged: 0,
                        required_tasks: 1,
                        required_seen: 0,
                    });
                }
                workspace.operation = Some(PreparedLexicalSemanticOperation {
                    identity: observed,
                    qualification: PreparedLexicalSemanticQualification::Activated(Arc::clone(
                        capability.qualification(),
                    )),
                    purpose: PreparedLexicalSemanticPurpose::ExactHash,
                });
                workspace
                    .hash_tasks
                    .push(PreparedLexicalSemanticHashTask::Value(
                        PreparedLexicalSemanticValueLocus::Root,
                    ));
            }

            let mut work_charged = 0;
            while work_charged < work_budget {
                if let Some(cursor) = workspace.scalar_cursor {
                    match cursor {
                        PreparedLexicalSemanticScalarCursor::Hash {
                            value,
                            offset,
                            state,
                        } => {
                            failure_work_charged = work_charged + 1;
                            match resume_lexical_scalar_hash(&source, value, offset, state)
                                .map_err(map_lexical_semantic_rejection)?
                            {
                                PreparedLexicalHashStep::Pending {
                                    next_offset, state, ..
                                } => {
                                    workspace.scalar_cursor =
                                        Some(PreparedLexicalSemanticScalarCursor::Hash {
                                            value,
                                            offset: next_offset,
                                            state,
                                        });
                                }
                                PreparedLexicalHashStep::Done(digest) => {
                                    workspace.scalar_cursor = None;
                                    workspace.hash_tasks.pop();
                                    workspace.hash_returned = Some(digest);
                                }
                            }
                        }
                        PreparedLexicalSemanticScalarCursor::HeaderHash {
                            object,
                            field,
                            offset,
                            state,
                        } => {
                            failure_work_charged = work_charged + 1;
                            match resume_lexical_header_hash(&source, object, field, offset, state)
                                .map_err(map_lexical_semantic_rejection)?
                            {
                                PreparedLexicalHashStep::Pending {
                                    field,
                                    next_offset,
                                    state,
                                } => {
                                    workspace.scalar_cursor =
                                        Some(PreparedLexicalSemanticScalarCursor::HeaderHash {
                                            object,
                                            field,
                                            offset: next_offset,
                                            state,
                                        });
                                }
                                PreparedLexicalHashStep::Done(header) => {
                                    let arity = source
                                        .object_header(object)
                                        .map_err(map_lexical_semantic_rejection)?
                                        .value_count();
                                    validate_lexical_hash_object_arity(header, arity)?;
                                    workspace
                                        .hash_seen
                                        .insert(object, PreparedLexicalSemanticHashVisit::Active);
                                    let task = workspace.hash_tasks.last_mut().ok_or(
                                        PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                                    )?;
                                    *task = PreparedLexicalSemanticHashTask::Object {
                                        object,
                                        header,
                                        arity,
                                        next: 0,
                                        state: lexical_object_hash_state(header, arity),
                                    };
                                    workspace.scalar_cursor = None;
                                }
                            }
                        }
                        _ => {
                            workspace.clear();
                            return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
                        }
                    }
                    work_charged += 1;
                    failure_work_charged = work_charged;
                    continue;
                }

                let Some(task) = workspace.hash_tasks.last().copied() else {
                    let digest = workspace
                        .hash_returned
                        .take()
                        .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
                    workspace.clear();
                    return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                        work_charged,
                        result: PreparedLexicalSemanticResult::Hash(digest),
                    });
                };
                match task {
                    PreparedLexicalSemanticHashTask::Value(value) => {
                        failure_work_charged = work_charged + 1;
                        match source
                            .value(value)
                            .map_err(map_lexical_semantic_rejection)?
                        {
                            SemanticValue::Scalar(scalar) => match scalar {
                                SemanticScalar::Atom(_) => {
                                    let hasher = lexical_atom_hasher();
                                    workspace.scalar_cursor =
                                        Some(PreparedLexicalSemanticScalarCursor::Hash {
                                            value,
                                            offset: 0,
                                            state: hasher.checkpoint(),
                                        });
                                }
                                SemanticScalar::BigInt(big) => {
                                    let mut hasher = MapKeyHasher64::new();
                                    1_u8.hash(&mut hasher);
                                    big.negative().hash(&mut hasher);
                                    big.limb_count().hash(&mut hasher);
                                    if big.limb_count() == 0 {
                                        workspace.hash_tasks.pop();
                                        workspace.hash_returned = Some(hasher.finish());
                                    } else {
                                        workspace.scalar_cursor =
                                            Some(PreparedLexicalSemanticScalarCursor::Hash {
                                                value,
                                                offset: 0,
                                                state: hasher.checkpoint(),
                                            });
                                    }
                                }
                                SemanticScalar::Binary(binary) => {
                                    let mut hasher = MapKeyHasher64::new();
                                    9_u8.hash(&mut hasher);
                                    binary.bit_len().hash(&mut hasher);
                                    if binary.bit_len() == 0 {
                                        workspace.hash_tasks.pop();
                                        workspace.hash_returned = Some(hasher.finish());
                                    } else {
                                        workspace.scalar_cursor =
                                            Some(PreparedLexicalSemanticScalarCursor::Hash {
                                                value,
                                                offset: 0,
                                                state: hasher.checkpoint(),
                                            });
                                    }
                                }
                                scalar => {
                                    let digest = hash_scalar(
                                        &FixedMapKeyState,
                                        &scalar,
                                        &mut SemanticWork::default(),
                                    )
                                    .map_err(map_lexical_semantic_rejection)?;
                                    workspace.hash_tasks.pop();
                                    workspace.hash_returned = Some(digest);
                                }
                            },
                            SemanticValue::Object(object) => {
                                match workspace.hash_seen.get(&object).copied() {
                                    Some(PreparedLexicalSemanticHashVisit::Active) => {
                                        workspace.clear();
                                        return Err(
                                            PreparedLexicalSemanticWorkspaceRejection::CyclicSemanticSource,
                                        );
                                    }
                                    Some(PreparedLexicalSemanticHashVisit::Done(digest)) => {
                                        workspace.hash_tasks.pop();
                                        workspace.hash_returned = Some(digest);
                                    }
                                    None => {
                                        let required_seen =
                                            workspace.hash_seen.len().checked_add(1).ok_or(
                                                PreparedLexicalSemanticWorkspaceRejection::Capacity,
                                            )?;
                                        if required_seen > workspace.hash_seen.capacity() {
                                            workspace.pending_hash_capacity =
                                                Some((workspace.hash_tasks.len(), required_seen));
                                            return Ok(
                                                PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                                                    work_charged,
                                                    required_tasks: workspace.hash_tasks.len(),
                                                    required_seen,
                                                },
                                            );
                                        }
                                        let header = source
                                            .object_header(object)
                                            .map_err(map_lexical_semantic_rejection)?;
                                        workspace.scalar_cursor =
                                            Some(PreparedLexicalSemanticScalarCursor::HeaderHash {
                                                object,
                                                field: 0,
                                                offset: 0,
                                                state: lexical_header_hash_initial_state(header),
                                            });
                                    }
                                }
                            }
                        }
                    }
                    PreparedLexicalSemanticHashTask::Object {
                        object,
                        header,
                        arity,
                        next,
                        mut state,
                    } => {
                        if let Some(digest) = workspace.hash_returned.take() {
                            failure_work_charged = work_charged + 1;
                            feed_lexical_object_hash(&mut state, digest);
                            let task = workspace.hash_tasks.last_mut().expect("task is present");
                            *task = PreparedLexicalSemanticHashTask::Object {
                                object,
                                header,
                                arity,
                                next,
                                state,
                            };
                        } else if next < arity {
                            let required_tasks = workspace
                                .hash_tasks
                                .len()
                                .checked_add(1)
                                .ok_or(PreparedLexicalSemanticWorkspaceRejection::Capacity)?;
                            if required_tasks > workspace.hash_tasks.capacity() {
                                workspace.pending_hash_capacity =
                                    Some((required_tasks, workspace.hash_seen.len()));
                                return Ok(
                                    PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                                        work_charged,
                                        required_tasks,
                                        required_seen: workspace.hash_seen.len(),
                                    },
                                );
                            }
                            failure_work_charged = work_charged + 1;
                            let field = match header {
                                PreparedLexicalSemanticHashHeader::Map(pair_count) => {
                                    if next % 2 == 0 {
                                        next / 2
                                    } else {
                                        pair_count.checked_add(next / 2).ok_or(
                                            PreparedLexicalSemanticWorkspaceRejection::Capacity,
                                        )?
                                    }
                                }
                                _ => next,
                            };
                            let task = workspace.hash_tasks.last_mut().expect("task is present");
                            *task = PreparedLexicalSemanticHashTask::Object {
                                object,
                                header,
                                arity,
                                next: next
                                    .checked_add(1)
                                    .ok_or(PreparedLexicalSemanticWorkspaceRejection::Capacity)?,
                                state,
                            };
                            workspace
                                .hash_tasks
                                .push(PreparedLexicalSemanticHashTask::Value(
                                    PreparedLexicalSemanticValueLocus::Child {
                                        object,
                                        index: field,
                                    },
                                ));
                        } else {
                            failure_work_charged = work_charged + 1;
                            let digest = finish_lexical_object_hash(header, state)
                                .map_err(map_lexical_semantic_rejection)?;
                            workspace.hash_tasks.pop();
                            let Some(visit) = workspace.hash_seen.get_mut(&object) else {
                                workspace.clear();
                                return Err(
                                    PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                                );
                            };
                            *visit = PreparedLexicalSemanticHashVisit::Done(digest);
                            workspace.hash_returned = Some(digest);
                        }
                    }
                }
                work_charged += 1;
                failure_work_charged = work_charged;
            }
            Ok(PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged })
        })();
        match result {
            Ok(progress) => Ok(progress),
            Err(rejection) => {
                workspace.clear();
                Err(PreparedLexicalSemanticWorkspaceFailure {
                    rejection,
                    work_charged: failure_work_charged,
                })
            }
        }
    }

    /// Project every matched GetMapElements value in one final lexical read.
    ///
    /// The yielding workspace retains only owner-relative map coordinates.
    /// Resident pins and persistent import roots are created here after the
    /// complete match sequence, so neither may cross a Service boundary.
    #[doc(hidden)]
    pub fn finish_get_map_elements_selection(
        &self,
        workspace: &mut PreparedLexicalSemanticWorkspace,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        map: PreparedLexicalSemanticOperandRef<'_>,
    ) -> Result<PreparedGetMapElementsSelectionBatch, PreparedLexicalSemanticWorkspaceRejection>
    {
        let observed = self
            .lexical_root_scan_identity(capability.vm())
            .map_err(PreparedLexicalSemanticWorkspaceRejection::TermDomain)?;
        workspace.revalidate_get_map_elements_selection(&observed, capability.qualification())?;
        let source = self
            .lexical_semantic_source(map)
            .map_err(map_lexical_semantic_rejection)?;
        let count = workspace
            .get_map_elements
            .as_ref()
            .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?
            .matches
            .as_slice()
            .len();
        for index in 0..count {
            let matched = workspace
                .get_map_elements
                .as_ref()
                .and_then(|state| state.matches.as_slice().get(index))
                .copied()
                .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
            let value = source
                .prepare_get_map_elements_value_selection(
                    matched.map,
                    matched.pair,
                    matched.pair_count,
                )
                .map_err(map_lexical_semantic_rejection)?;
            let state = workspace
                .get_map_elements
                .as_mut()
                .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?;
            if state.values.len() == state.values.capacity() {
                return Err(PreparedLexicalSemanticWorkspaceRejection::WorkspaceCapacityMismatch);
            }
            state.values.push(value);
        }
        workspace.take_get_map_elements_selection()
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "left and right operands remain independently borrowed, with a separate charged-work output"
    )]
    fn start_or_resume_lexical_semantic_pair_inner(
        &self,
        workspace: &mut PreparedLexicalSemanticWorkspace,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        purpose: PreparedLexicalSemanticPurpose,
        left: PreparedLexicalSemanticOperandRef<'_>,
        right: PreparedLexicalSemanticOperandRef<'_>,
        work_budget: usize,
        failure_work_charged: &mut usize,
    ) -> Result<PreparedLexicalSemanticWorkspaceProgress, PreparedLexicalSemanticWorkspaceRejection>
    {
        let left_source = self
            .lexical_semantic_source(left)
            .map_err(map_lexical_semantic_rejection)?;
        let right_source = self
            .lexical_semantic_source(right)
            .map_err(map_lexical_semantic_rejection)?;
        self.start_or_resume_lexical_semantic_sources_inner(
            workspace,
            PreparedLexicalSemanticAuthority::Activated(capability),
            purpose,
            left_source,
            right_source,
            work_budget,
            failure_work_charged,
            None,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "left and right sources remain independently borrowed, with a separate charged-work output"
    )]
    pub(super) fn start_or_resume_lexical_semantic_sources_inner(
        &self,
        workspace: &mut PreparedLexicalSemanticWorkspace,
        authority: PreparedLexicalSemanticAuthority<'_, '_>,
        purpose: PreparedLexicalSemanticPurpose,
        left_source: PreparedLexicalSemanticSource<'_>,
        right_source: PreparedLexicalSemanticSource<'_>,
        work_budget: usize,
        failure_work_charged: &mut usize,
        lease_observation: Option<(&SchedulerTermLease, &RegionRootScanIdentity)>,
    ) -> Result<PreparedLexicalSemanticWorkspaceProgress, PreparedLexicalSemanticWorkspaceRejection>
    {
        if matches!(authority, PreparedLexicalSemanticAuthority::Resident(_))
            && (lease_observation.is_none()
                || matches!(left_source, PreparedLexicalSemanticSource::Activated(_))
                || matches!(right_source, PreparedLexicalSemanticSource::Activated(_)))
        {
            return Err(PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged);
        }

        if work_budget == 0 {
            return Err(PreparedLexicalSemanticWorkspaceRejection::EmptyWorkBudget);
        }
        let relation = match purpose {
            PreparedLexicalSemanticPurpose::ExactEquality => {
                PreparedLexicalSemanticRelation::ExactEquality
            }
            PreparedLexicalSemanticPurpose::EquivalentEquality => {
                PreparedLexicalSemanticRelation::EquivalentEquality
            }
            PreparedLexicalSemanticPurpose::ArithmeticOrder => {
                PreparedLexicalSemanticRelation::ArithmeticOrder
            }
            PreparedLexicalSemanticPurpose::LoaderMapKeyOrder => {
                PreparedLexicalSemanticRelation::LoaderMapKeyOrder
            }
            PreparedLexicalSemanticPurpose::FlatMapKeyOrder => {
                PreparedLexicalSemanticRelation::LoaderMapKeyOrder
            }
            PreparedLexicalSemanticPurpose::TotalOrder => {
                PreparedLexicalSemanticRelation::TotalOrder
            }
            PreparedLexicalSemanticPurpose::MapMembership
            | PreparedLexicalSemanticPurpose::GetMapElements => {
                PreparedLexicalSemanticRelation::ExactEquality
            }
            PreparedLexicalSemanticPurpose::ExactHash => {
                workspace.clear();
                return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
            }
        };
        if let Some((required_tasks, required_seen)) = workspace.pending_pair_capacity {
            return Ok(PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                work_charged: 0,
                required_tasks,
                required_seen,
            });
        }
        let captured;
        let observed = match lease_observation {
            Some((lease, observed)) => {
                // The caller just matched this marker's domain to the lease.
                // The held lease keeps that domain alive, so this comparison
                // is equivalent to the marker's Weak upgrade and VM check.
                // Its generation and epoch cannot change in this owner loan.
                if !lease.belongs_to_vm(&authority.vm()) {
                    return Err(PreparedLexicalSemanticWorkspaceRejection::TermDomain(
                        TermDomainClockRejection::DomainMismatch,
                    ));
                }
                if let PreparedLexicalSemanticAuthority::Resident(original_lease) = authority {
                    let original = self
                        .root_scan_identity(original_lease)
                        .map_err(PreparedLexicalSemanticWorkspaceRejection::TermDomain)?;
                    if !original.same_publication(observed) {
                        return Err(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged);
                    }
                }
                observed
            }
            None => {
                captured = self
                    .lexical_root_scan_identity(&authority.vm())
                    .map_err(PreparedLexicalSemanticWorkspaceRejection::TermDomain)?;
                &captured
            }
        };
        if purpose == PreparedLexicalSemanticPurpose::GetMapElements {
            workspace.revalidate_get_map_elements_selection(
                observed,
                authority
                    .activated()
                    .ok_or(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch)?
                    .qualification(),
            )?;
        }
        let starting = if let Some(operation) = workspace.operation.as_ref() {
            if !operation.identity.same_publication(observed) {
                workspace.clear();
                return Err(PreparedLexicalSemanticWorkspaceRejection::PublicationChanged);
            }
            if operation.purpose != purpose {
                workspace.clear();
                return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
            }
            if !operation.qualification.matches_authority(authority) {
                workspace.clear();
                return Err(PreparedLexicalSemanticWorkspaceRejection::ActivatedOwnerChanged);
            }
            false
        } else {
            if workspace.pair_tasks.capacity() == 0 {
                return Err(PreparedLexicalSemanticWorkspaceRejection::WorkspaceCapacityMismatch);
            }
            workspace.clear();
            workspace.operation = Some(PreparedLexicalSemanticOperation {
                identity: observed.clone(),
                qualification: authority.retain_qualification(),
                purpose,
            });
            if !matches!(
                purpose,
                PreparedLexicalSemanticPurpose::MapMembership
                    | PreparedLexicalSemanticPurpose::GetMapElements
            ) {
                workspace
                    .pair_tasks
                    .push(PreparedLexicalSemanticPairTask::Values {
                        left: PreparedLexicalSemanticValueLocus::Root,
                        right: PreparedLexicalSemanticValueLocus::Root,
                        relation,
                    });
            }
            true
        };
        if purpose == PreparedLexicalSemanticPurpose::LoaderMapKeyOrder {
            if !matches!(left_source, PreparedLexicalSemanticSource::Activated(_))
                || !matches!(right_source, PreparedLexicalSemanticSource::Activated(_))
            {
                workspace.clear();
                return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
            }
            if starting
                && let (Some(left), Some(right)) = (
                    left_source.loader_root_atom_registry_index(),
                    right_source.loader_root_atom_registry_index(),
                )
            {
                workspace.clear();
                return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged: 1,
                    result: PreparedLexicalSemanticResult::Ordering(left.cmp(&right)),
                });
            }
        }
        if starting
            && matches!(
                purpose,
                PreparedLexicalSemanticPurpose::MapMembership
                    | PreparedLexicalSemanticPurpose::GetMapElements
            )
        {
            let SemanticValue::Object(map) = left_source
                .value(PreparedLexicalSemanticValueLocus::Root)
                .map_err(map_lexical_semantic_rejection)?
            else {
                workspace.clear();
                return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged: 1,
                    result: PreparedLexicalSemanticResult::Membership(None),
                });
            };
            let SemanticObjectHeader::Map { pair_count, .. } = left_source
                .object_header(map)
                .map_err(map_lexical_semantic_rejection)?
            else {
                workspace.clear();
                return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged: 1,
                    result: PreparedLexicalSemanticResult::Membership(None),
                });
            };
            if pair_count == 0 {
                workspace.clear();
                return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged: 1,
                    result: PreparedLexicalSemanticResult::Membership(None),
                });
            }
            workspace.map_membership = Some(PreparedLexicalSemanticMapMembership {
                map,
                next_candidate: 0,
                pair_count,
            });
            workspace
                .pair_tasks
                .push(PreparedLexicalSemanticPairTask::Values {
                    left: PreparedLexicalSemanticValueLocus::Child {
                        object: map,
                        index: 0,
                    },
                    right: PreparedLexicalSemanticValueLocus::Root,
                    relation,
                });
        }
        let preflighted_children = workspace.pending_rooted_resident_children();
        let preflighted_hybrid_children = [
            workspace
                .pending_hybrid_base_child(PreparedMapUpdateResidentSemanticTaskSide::PairLeft),
            workspace
                .pending_hybrid_base_child(PreparedMapUpdateResidentSemanticTaskSide::PairRight),
        ];
        let mut work_charged = 0usize;

        while work_charged < work_budget {
            if work_charged != 0 {
                let children = workspace.pending_rooted_resident_children();
                let hybrid_children = [
                    workspace.pending_hybrid_base_child(
                        PreparedMapUpdateResidentSemanticTaskSide::PairLeft,
                    ),
                    workspace.pending_hybrid_base_child(
                        PreparedMapUpdateResidentSemanticTaskSide::PairRight,
                    ),
                ];
                // The pair loan can cover bookkeeping and the already
                // preflighted scalar. A new descendant must return to the
                // outer admission loop before borrowing or binding its owner.
                if children != preflighted_children && children.iter().any(Option::is_some)
                    || hybrid_children != preflighted_hybrid_children
                        && hybrid_children.iter().any(Option::is_some)
                {
                    return Ok(PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged });
                }
            }

            match workspace.scalar_cursor {
                Some(PreparedLexicalSemanticScalarCursor::Pair {
                    left,
                    right,
                    offset,
                    relation,
                }) => {
                    *failure_work_charged = work_charged + 1;
                    let step = if relation.orders() {
                        resume_lexical_scalar_order(
                            &left_source,
                            &right_source,
                            left,
                            right,
                            offset,
                            relation,
                        )
                    } else {
                        resume_lexical_scalar_pair(
                            &left_source,
                            &right_source,
                            left,
                            right,
                            offset,
                            relation,
                        )
                    }
                    .map_err(map_lexical_semantic_rejection)?;
                    work_charged += 1;
                    *failure_work_charged = work_charged;
                    match step {
                        PreparedLexicalScalarPairStep::Pending { next_offset } => {
                            workspace.scalar_cursor =
                                Some(PreparedLexicalSemanticScalarCursor::Pair {
                                    left,
                                    right,
                                    offset: next_offset,
                                    relation,
                                });
                            continue;
                        }
                        PreparedLexicalScalarPairStep::Equality(true)
                        | PreparedLexicalScalarPairStep::Ordering(Ordering::Equal) => {
                            workspace.scalar_cursor = None;
                            workspace.pair_tasks.pop();
                        }
                        PreparedLexicalScalarPairStep::Equality(false) => {
                            if let Some(progress) =
                                reject_lexical_semantic_pair(workspace, work_charged)?
                            {
                                return Ok(progress);
                            }
                            continue;
                        }
                        PreparedLexicalScalarPairStep::Ordering(order) => {
                            workspace.clear();
                            return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                                work_charged,
                                result: PreparedLexicalSemanticResult::Ordering(order),
                            });
                        }
                    }
                }
                Some(PreparedLexicalSemanticScalarCursor::HeaderPair {
                    left,
                    right,
                    field,
                    offset,
                    relation,
                }) => {
                    *failure_work_charged = work_charged + 1;
                    let step = if relation.orders() {
                        resume_ordered_header_pair(
                            &left_source,
                            &right_source,
                            left,
                            right,
                            field,
                            offset,
                        )
                    } else {
                        resume_exact_header_pair(
                            &left_source,
                            &right_source,
                            left,
                            right,
                            field,
                            offset,
                        )
                    }
                    .map_err(map_lexical_semantic_rejection)?;
                    work_charged += 1;
                    *failure_work_charged = work_charged;
                    match step {
                        PreparedLexicalHeaderPairStep::Pending { field, next_offset } => {
                            workspace.scalar_cursor =
                                Some(PreparedLexicalSemanticScalarCursor::HeaderPair {
                                    left,
                                    right,
                                    field,
                                    offset: next_offset,
                                    relation,
                                });
                            continue;
                        }
                        PreparedLexicalHeaderPairStep::Equality(false) => {
                            if let Some(progress) =
                                reject_lexical_semantic_pair(workspace, work_charged)?
                            {
                                return Ok(progress);
                            }
                            continue;
                        }
                        PreparedLexicalHeaderPairStep::Ordering(
                            order @ (Ordering::Less | Ordering::Greater),
                        ) => {
                            workspace.clear();
                            return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                                work_charged,
                                result: PreparedLexicalSemanticResult::Ordering(order),
                            });
                        }
                        PreparedLexicalHeaderPairStep::Equality(true)
                        | PreparedLexicalHeaderPairStep::Ordering(Ordering::Equal) => {
                            workspace.scalar_cursor = None;
                            let left_header = left_source
                                .object_header(left)
                                .map_err(map_lexical_semantic_rejection)?;
                            let right_header = right_source
                                .object_header(right)
                                .map_err(map_lexical_semantic_rejection)?;
                            let arity = left_header.value_count();
                            if arity != right_header.value_count() {
                                workspace.clear();
                                return Err(PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed);
                            }
                            *workspace
                                .pair_tasks
                                .last_mut()
                                .expect("the header cursor retains its current pair task") =
                                PreparedLexicalSemanticPairTask::Install {
                                    left,
                                    right,
                                    arity,
                                    exact_prefix: match left_header {
                                        SemanticObjectHeader::Map { pair_count, .. } => pair_count,
                                        _ => 0,
                                    },
                                    relation,
                                };
                            continue;
                        }
                    }
                }
                Some(
                    PreparedLexicalSemanticScalarCursor::Hash { .. }
                    | PreparedLexicalSemanticScalarCursor::HeaderHash { .. },
                ) => {
                    workspace.clear();
                    return Err(PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch);
                }
                None => {
                    let Some(task) = workspace.pair_tasks.last().copied() else {
                        let result = finish_lexical_semantic_pair(workspace, purpose, relation)?;
                        return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                            work_charged,
                            result,
                        });
                    };
                    *failure_work_charged = work_charged + 1;
                    match task {
                        PreparedLexicalSemanticPairTask::Finish(left, right, relation) => {
                            workspace.pair_tasks.pop();
                            workspace.pair_seen.insert(
                                (left, right, relation),
                                PreparedLexicalSemanticPairVisit::Done,
                            );
                            work_charged += 1;
                            *failure_work_charged = work_charged;
                        }
                        PreparedLexicalSemanticPairTask::Install {
                            left,
                            right,
                            arity,
                            exact_prefix,
                            relation,
                        } => {
                            if !workspace.pair_seen.contains_key(&(left, right, relation)) {
                                let required_tasks = workspace
                                    .pair_tasks
                                    .len()
                                    .checked_add(usize::from(arity != 0))
                                    .ok_or(PreparedLexicalSemanticWorkspaceRejection::Capacity)?;
                                let required_seen =
                                    workspace.pair_seen.len().checked_add(1).ok_or(
                                        PreparedLexicalSemanticWorkspaceRejection::Capacity,
                                    )?;
                                if required_tasks > workspace.pair_tasks.capacity()
                                    || required_seen > workspace.pair_seen.capacity()
                                {
                                    workspace.pending_pair_capacity =
                                        Some((required_tasks, required_seen));
                                    return Ok(
                                        PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                                            work_charged,
                                            required_tasks,
                                            required_seen,
                                        },
                                    );
                                }
                            }
                            if let Err(rejection) = install_no_growth_lexical_pair_object(
                                workspace,
                                left,
                                right,
                                arity,
                                exact_prefix,
                                relation,
                            ) {
                                workspace.clear();
                                return Err(rejection);
                            }
                            work_charged += 1;
                            *failure_work_charged = work_charged;
                        }
                        PreparedLexicalSemanticPairTask::Expand {
                            left,
                            right,
                            next_child,
                            arity,
                            exact_prefix,
                            relation,
                        } => {
                            let complete = if relation.orders() {
                                next_child == arity
                            } else {
                                next_child == 0
                            };
                            if complete {
                                workspace.pair_tasks.pop();
                            } else {
                                let required =
                                    workspace.pair_tasks.len().checked_add(1).ok_or(
                                        PreparedLexicalSemanticWorkspaceRejection::Capacity,
                                    )?;
                                if required > workspace.pair_tasks.capacity() {
                                    workspace.pending_pair_capacity =
                                        Some((required, workspace.pair_seen.len()));
                                    return Ok(
                                        PreparedLexicalSemanticWorkspaceProgress::NeedCapacity {
                                            work_charged,
                                            required_tasks: required,
                                            required_seen: workspace.pair_seen.len(),
                                        },
                                    );
                                }
                                let index = if relation.orders() {
                                    next_child
                                } else {
                                    next_child - 1
                                };
                                let following = if relation.orders() {
                                    next_child.checked_add(1).ok_or(
                                        PreparedLexicalSemanticWorkspaceRejection::Capacity,
                                    )?
                                } else {
                                    index
                                };
                                *workspace
                                    .pair_tasks
                                    .last_mut()
                                    .expect("the current expansion task remains present") =
                                    PreparedLexicalSemanticPairTask::Expand {
                                        left,
                                        right,
                                        next_child: following,
                                        arity,
                                        exact_prefix,
                                        relation,
                                    };
                                let child_relation = if index < exact_prefix {
                                    relation.exact_child()
                                } else {
                                    relation
                                };
                                workspace.pair_tasks.push(
                                    PreparedLexicalSemanticPairTask::Values {
                                        left: PreparedLexicalSemanticValueLocus::Child {
                                            object: left,
                                            index,
                                        },
                                        right: PreparedLexicalSemanticValueLocus::Child {
                                            object: right,
                                            index,
                                        },
                                        relation: child_relation,
                                    },
                                );
                            }
                            work_charged += 1;
                            *failure_work_charged = work_charged;
                        }
                        PreparedLexicalSemanticPairTask::Values {
                            left: left_locus,
                            right: right_locus,
                            relation,
                        } => {
                            let left_value = left_source
                                .value_for_relation(left_locus, relation)
                                .map_err(map_lexical_semantic_rejection)?;
                            let right_value = right_source
                                .value_for_relation(right_locus, relation)
                                .map_err(map_lexical_semantic_rejection)?;
                            if relation.orders() {
                                let arithmetic =
                                    relation == PreparedLexicalSemanticRelation::ArithmeticOrder;
                                let left_rank = match left_value {
                                    SemanticValue::Scalar(ref scalar)
                                        if arithmetic
                                            && matches!(
                                                scalar,
                                                SemanticScalar::Small(_)
                                                    | SemanticScalar::BigInt(_)
                                                    | SemanticScalar::Float(_)
                                            ) =>
                                    {
                                        0
                                    }
                                    SemanticValue::Scalar(ref scalar) => scalar_rank(scalar),
                                    SemanticValue::Object(object) => left_source
                                        .object_header(object)
                                        .map_err(map_lexical_semantic_rejection)?
                                        .rank(),
                                };
                                let right_rank = match right_value {
                                    SemanticValue::Scalar(ref scalar)
                                        if arithmetic
                                            && matches!(
                                                scalar,
                                                SemanticScalar::Small(_)
                                                    | SemanticScalar::BigInt(_)
                                                    | SemanticScalar::Float(_)
                                            ) =>
                                    {
                                        0
                                    }
                                    SemanticValue::Scalar(ref scalar) => scalar_rank(scalar),
                                    SemanticValue::Object(object) => right_source
                                        .object_header(object)
                                        .map_err(map_lexical_semantic_rejection)?
                                        .rank(),
                                };
                                let rank = left_rank.cmp(&right_rank);
                                if rank != Ordering::Equal {
                                    workspace.clear();
                                    return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                                        work_charged: work_charged + 1,
                                        result: PreparedLexicalSemanticResult::Ordering(rank),
                                    });
                                }
                            }
                            let empty_tuple_order = match (&left_value, &right_value) {
                                (
                                    SemanticValue::Scalar(SemanticScalar::EmptyTuple),
                                    SemanticValue::Object(object),
                                ) => {
                                    let header = right_source
                                        .object_header(*object)
                                        .map_err(map_lexical_semantic_rejection)?;
                                    Some(match header {
                                        SemanticObjectHeader::Tuple { arity } => {
                                            0_usize.cmp(&arity)
                                        }
                                        _ => Ordering::Less,
                                    })
                                }
                                (
                                    SemanticValue::Object(object),
                                    SemanticValue::Scalar(SemanticScalar::EmptyTuple),
                                ) => {
                                    let header = left_source
                                        .object_header(*object)
                                        .map_err(map_lexical_semantic_rejection)?;
                                    Some(match header {
                                        SemanticObjectHeader::Tuple { arity } => arity.cmp(&0),
                                        _ => Ordering::Greater,
                                    })
                                }
                                _ => None,
                            };
                            if let Some(order) = empty_tuple_order {
                                workspace.pair_tasks.pop();
                                work_charged += 1;
                                *failure_work_charged = work_charged;
                                if order != Ordering::Equal {
                                    if relation.orders() {
                                        workspace.clear();
                                        return Ok(
                                            PreparedLexicalSemanticWorkspaceProgress::Ready {
                                                work_charged,
                                                result: PreparedLexicalSemanticResult::Ordering(
                                                    order,
                                                ),
                                            },
                                        );
                                    }
                                    if let Some(progress) =
                                        reject_lexical_semantic_pair(workspace, work_charged)?
                                    {
                                        return Ok(progress);
                                    }
                                }
                                continue;
                            }
                            match (left_value, right_value) {
                                (SemanticValue::Scalar(left), SemanticValue::Scalar(right)) => {
                                    let chunked = relation.orders()
                                        || matches!(
                                            left,
                                            SemanticScalar::Binary(_)
                                                | SemanticScalar::BigInt(_)
                                                | SemanticScalar::Atom(_)
                                        ) && matches!(
                                            right,
                                            SemanticScalar::Binary(_)
                                                | SemanticScalar::BigInt(_)
                                                | SemanticScalar::Atom(_)
                                        );
                                    if chunked {
                                        workspace.scalar_cursor =
                                            Some(PreparedLexicalSemanticScalarCursor::Pair {
                                                left: left_locus,
                                                right: right_locus,
                                                offset: 0,
                                                relation,
                                            });
                                        continue;
                                    }
                                    workspace.pair_tasks.pop();
                                    work_charged += 1;
                                    *failure_work_charged = work_charged;
                                    let equality = relation.equality().ok_or(
                                        PreparedLexicalSemanticWorkspaceRejection::PurposeMismatch,
                                    )?;
                                    if !scalar_equal_with(&left, &right, equality) {
                                        if let Some(progress) =
                                            reject_lexical_semantic_pair(workspace, work_charged)?
                                        {
                                            return Ok(progress);
                                        }
                                        continue;
                                    }
                                }
                                (SemanticValue::Object(left), SemanticValue::Object(right)) => {
                                    // OTP utils.c::eq and erts_cmp_compound skip
                                    // identical terms at every nested visit.
                                    // A rooted role alone is not identity:
                                    // both sources must name this same resident owner
                                    // and resolve their roles to the same live word.
                                    if matches!(
                                        relation,
                                        PreparedLexicalSemanticRelation::ExactEquality
                                            | PreparedLexicalSemanticRelation::EquivalentEquality
                                            | PreparedLexicalSemanticRelation::TotalOrder
                                            | PreparedLexicalSemanticRelation::ArithmeticOrder
                                    ) && let (
                                        PreparedLexicalSemanticSource::RootedResident(left_source),
                                        PreparedLexicalSemanticSource::RootedResident(right_source),
                                        PreparedLexicalSemanticObjectLocus::RootedResident(
                                            left_role,
                                        ),
                                        PreparedLexicalSemanticObjectLocus::RootedResident(
                                            right_role,
                                        ),
                                    ) = (&left_source, &right_source, left, right)
                                        && core::ptr::eq(
                                            left_source.source.owner,
                                            right_source.source.owner,
                                        )
                                        && let (Some(left_word), Some(right_word)) = (
                                            left_source.roots.word(left_role),
                                            right_source.roots.word(right_role),
                                        )
                                        && left_word.raw() == right_word.raw()
                                    {
                                        workspace.pair_tasks.pop();
                                        work_charged += 1;
                                        *failure_work_charged = work_charged;
                                        continue;
                                    }
                                    workspace.scalar_cursor =
                                        Some(PreparedLexicalSemanticScalarCursor::HeaderPair {
                                            left,
                                            right,
                                            field: 0,
                                            offset: 0,
                                            relation,
                                        });
                                    continue;
                                }
                                _ if relation.orders() => {
                                    workspace.clear();
                                    return Err(
                                        PreparedLexicalSemanticWorkspaceRejection::OwnerStorageMalformed,
                                    );
                                }
                                _ => {
                                    work_charged += 1;
                                    *failure_work_charged = work_charged;
                                    if let Some(progress) =
                                        reject_lexical_semantic_pair(workspace, work_charged)?
                                    {
                                        return Ok(progress);
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                }
            }

            if workspace.pair_tasks.is_empty() {
                let result = finish_lexical_semantic_pair(workspace, purpose, relation)?;
                return Ok(PreparedLexicalSemanticWorkspaceProgress::Ready {
                    work_charged,
                    result,
                });
            }
        }
        Ok(PreparedLexicalSemanticWorkspaceProgress::Pending { work_charged })
    }
}
