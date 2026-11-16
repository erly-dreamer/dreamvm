//! Fragment root batches, heap-copy transit and fragment copy preparation.

#![forbid(unsafe_code)]

use super::fragment_copy::PreparedCopiedMapGraph;
use super::*;

#[cfg(test)]
thread_local! {
    static REJECT_DETACH_CORE_ADMISSION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn reject_next_detach_core_admission() {
    REJECT_DETACH_CORE_ADMISSION.with(|reject| reject.set(true));
}

fn take_output_carrier_entries(
    output: &mut RegionSetDetachOutputPreparation,
    batch: usize,
) -> Option<DetachCarrierIntoIter> {
    let map = output.source_carrier_index_mut(batch)?;
    let empty = DetachMap::with_hasher_in(Default::default(), map.allocator().clone());
    Some(core::mem::replace(map, empty).into_iter())
}

fn start_output_refresh(
    output: &mut RegionSetDetachOutputPreparation,
    observed: RegionRootScanIdentity,
) -> Result<RegionSetDetachOutputRefresh, RegionSetFragmentDetachRejection> {
    let mut preferences = [Vec::new(), Vec::new()];
    for (batch, preference) in preferences.iter_mut().enumerate() {
        let count = output
            .source_node_batch(batch)
            .map_or(0, |nodes| nodes.len());
        preference
            .try_reserve_exact(count)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    }
    let carriers = [
        take_output_carrier_entries(output, 0),
        take_output_carrier_entries(output, 1),
    ];
    Ok(RegionSetDetachOutputRefresh {
        observed,
        phase: RegionSetDetachOutputRefreshPhase::CaptureCarriers,
        batch: 0,
        cursor: 0,
        alias_batch: 0,
        alias_cursor: 0,
        carrier_batch: 0,
        carrier_cursor: 0,
        carrier_preferences: preferences,
        carrier_entries: carriers,
    })
}

fn restart_output_refresh_after_collection(
    output: &mut RegionSetDetachOutputPreparation,
    refresh: &mut RegionSetDetachOutputRefresh,
    observed: RegionRootScanIdentity,
) {
    if refresh.observed.same_publication(&observed) {
        return;
    }
    refresh.observed = observed;
    if refresh.phase != RegionSetDetachOutputRefreshPhase::CaptureCarriers {
        refresh.phase = RegionSetDetachOutputRefreshPhase::Nodes;
        refresh.batch = 0;
        refresh.cursor = 0;
        refresh.alias_batch = 0;
        refresh.alias_cursor = 0;
        refresh.carrier_batch = 0;
        refresh.carrier_cursor = 0;
        for batch in 0..2 {
            if let Some(index) = output.source_index_mut(batch) {
                index.clear();
            }
            if let Some(carriers) = output.source_carrier_index_mut(batch) {
                carriers.clear();
            }
        }
    }
}

fn advance_output_refresh_one(
    owner: &RegionSetOwner,
    roots: &[ExecutionWord],
    output: &mut RegionSetDetachOutputPreparation,
    refresh: &mut RegionSetDetachOutputRefresh,
) -> Result<bool, RegionSetFragmentDetachRejection> {
    loop {
        match refresh.phase {
            RegionSetDetachOutputRefreshPhase::CaptureCarriers => {
                if refresh.batch == 2 {
                    refresh.phase = RegionSetDetachOutputRefreshPhase::Nodes;
                    refresh.batch = 0;
                    for batch in 0..2 {
                        if let Some(index) = output.source_index_mut(batch) {
                            index.clear();
                        }
                    }
                    continue;
                }
                let entries = &mut refresh.carrier_entries[refresh.batch];
                if let Some((_, ordinal)) = entries.as_mut().and_then(Iterator::next) {
                    refresh.carrier_preferences[refresh.batch].push(ordinal);
                    return Ok(false);
                }
                refresh.carrier_entries[refresh.batch] = None;
                refresh.batch += 1;
            }
            RegionSetDetachOutputRefreshPhase::Nodes => {
                if refresh.batch == 2 {
                    refresh.phase = RegionSetDetachOutputRefreshPhase::Carriers;
                    refresh.batch = 0;
                    refresh.carrier_batch = 0;
                    refresh.carrier_cursor = 0;
                    continue;
                }
                let Some(nodes) = output.source_node_batch(refresh.batch) else {
                    refresh.batch += 1;
                    refresh.cursor = 0;
                    continue;
                };
                if refresh.cursor == nodes.len() {
                    refresh.batch += 1;
                    refresh.cursor = 0;
                    continue;
                }
                let source = LiveB5Source::open_region_set_detach(owner)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let batch = refresh.batch;
                let ordinal = refresh.cursor;
                let nodes = output
                    .source_node_batch_mut(batch)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let before = nodes[ordinal].selection.resident_word().is_ok();
                let coordinate =
                    refresh_detach_node_after_collection(&source, roots, nodes, ordinal)?;
                let after = nodes[ordinal].selection.resident_word().is_ok();
                output.adjust_resident_roots(batch, before, after);
                let index = output
                    .source_index_mut(batch)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                if index.insert(coordinate, ordinal).is_some() {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                refresh.cursor += 1;
                return Ok(false);
            }
            RegionSetDetachOutputRefreshPhase::Carriers => {
                if refresh.carrier_batch == 2 {
                    refresh.phase = RegionSetDetachOutputRefreshPhase::Aliases;
                    refresh.alias_batch = 0;
                    refresh.alias_cursor = 0;
                    continue;
                }
                let batch = refresh.carrier_batch;
                if refresh.carrier_cursor == refresh.carrier_preferences[batch].len() {
                    refresh.carrier_batch += 1;
                    refresh.carrier_cursor = 0;
                    continue;
                }
                let ordinal = refresh.carrier_preferences[batch][refresh.carrier_cursor];
                let node = output
                    .source_node_batch(batch)
                    .and_then(|nodes| nodes.get(ordinal))
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let Some(RegionSetDetachBinaryMode::Carrier { key, .. }) = node.binary else {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                };
                let carriers = output
                    .source_carrier_index_mut(batch)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                if carriers.insert(key, ordinal).is_some() {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                refresh.carrier_cursor += 1;
                return Ok(false);
            }
            RegionSetDetachOutputRefreshPhase::Aliases => {
                if refresh.alias_batch == 2 {
                    return Ok(true);
                }
                let batch = refresh.alias_batch;
                let Some(nodes) = output.source_node_batch(batch) else {
                    refresh.alias_batch += 1;
                    refresh.alias_cursor = 0;
                    continue;
                };
                if refresh.alias_cursor == nodes.len() {
                    refresh.alias_batch += 1;
                    refresh.alias_cursor = 0;
                    continue;
                }
                if let Some(RegionSetDetachBinaryMode::Alias {
                    key,
                    carrier_ordinal,
                }) = nodes[refresh.alias_cursor].binary
                    && output
                        .source_carrier_index_mut(batch)
                        .and_then(|carriers| carriers.get(&key).copied())
                        != Some(carrier_ordinal)
                {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                refresh.alias_cursor += 1;
                return Ok(false);
            }
        }
    }
}

fn region_set_detach_report(
    accounting: RegionSetDetachOutputAccounting,
    structural: StructuralFragmentSealReport,
    retained_structural: (u64, u64),
    retained_manifest: (u64, u64, u64),
) -> RegionSetFragmentDetachReport {
    let RegionSetDetachOutputAccounting {
        literal_origin_metadata_requested_bytes,
        literal_origin_metadata_requested_allocations,
        exported_roots,
        copied_objects,
        segment_live_words,
        manifest_leases,
        traversal_work_peak_len,
        traversal_work_capacity,
        reachable_node_capacity,
        reachable_index_capacity,
        binary_carrier_index_capacity,
        binary_manifest_plan_capacity,
        planner_vec_payload_requested_bytes_peak,
    } = accounting;
    RegionSetFragmentDetachReport {
        literal_origin_metadata_requested_bytes,
        literal_origin_metadata_requested_allocations,
        source_projection_plan_capacity: 0,
        source_projection_requested_bytes: 0,
        exported_roots,
        copied_objects,
        segment_live_words,
        manifest_leases,
        traversal_work_peak_len,
        traversal_work_capacity,
        reachable_node_capacity,
        reachable_index_capacity,
        binary_carrier_index_capacity,
        binary_manifest_plan_capacity,
        planner_vec_payload_requested_bytes_peak,
        structural,
        retained_structural_requested_bytes: retained_structural.0,
        retained_structural_requested_allocations: retained_structural.1,
        retained_manifest_requested_bytes: retained_manifest.0,
        retained_manifest_requested_allocations: retained_manifest.1,
        retained_manifest_binary_bytes: retained_manifest.2,
    }
}

fn refresh_detach_session_one(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetFragmentDetachCore,
    observed: RegionRootScanIdentity,
    work_performed: &mut usize,
) -> Result<bool, RegionSetFragmentDetachRejection> {
    if session.original.is_some() {
        session.identity = observed.clone();
        if let Some(publication) = &mut session.publication {
            publication.identity = observed;
            publication.refresh_identity = None;
            publication.refresh_cursor = publication.traversal.nodes.len();
        }
        return Ok(true);
    }
    if let Some(traversal) = &mut session.traversal {
        if session.identity.same_publication(&observed) && traversal.refresh.is_none() {
            return Ok(true);
        }
        *work_performed = work_performed.saturating_add(1);
        let refreshed = refresh_detach_traversal_after_collection(
            owner,
            observed.clone(),
            &session.roots,
            traversal,
            true,
        )?;
        if refreshed {
            session.identity = observed;
        }
        return Ok(refreshed);
    }

    if session.output.is_some() {
        if session.identity.same_publication(&observed) && session.output_refresh.is_none() {
            return Ok(true);
        }
        if session.output_refresh.is_none() {
            let refresh = start_output_refresh(
                session
                    .output
                    .as_mut()
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                observed.clone(),
            )?;
            session.output_refresh = Some(refresh);
        }
        let refresh = session
            .output_refresh
            .as_mut()
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let output = session
            .output
            .as_mut()
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        restart_output_refresh_after_collection(output, refresh, observed.clone());
        *work_performed = work_performed.saturating_add(1);
        let refreshed = advance_output_refresh_one(owner, &session.roots, output, refresh)?;
        if refreshed {
            session.output_refresh = None;
            session.identity = observed;
        }
        return Ok(refreshed);
    }

    if let Some(prepared) = &mut session.prepared_output {
        if session.identity.same_publication(&observed) && prepared.traversal.refresh.is_none() {
            return Ok(true);
        }
        *work_performed = work_performed.saturating_add(1);
        let refreshed = refresh_detach_traversal_after_collection(
            owner,
            observed.clone(),
            &session.roots,
            &mut prepared.traversal,
            true,
        )?;
        if refreshed {
            session.identity = observed;
        }
        return Ok(refreshed);
    }

    if let Some(publication) = &mut session.publication {
        let step = publication.refresh_one_after_collection(owner, lease);
        *work_performed = work_performed.saturating_add(step.work_performed);
        let refreshed = matches!(step.result?, RegionSetFragmentDetachProgress::Ready);
        if refreshed {
            session.identity = observed;
        }
        return Ok(refreshed);
    }

    session.identity = observed;
    Ok(true)
}

fn copied_map_field_word(
    plans: &[FragmentCopyPlan],
    field: PreparedCopiedMapField,
    destination: &RegionSetCore,
) -> Result<ExecutionWord, FragmentHeapCopyRejection> {
    match field {
        PreparedCopiedMapField::Inline(word) => Ok(word),
        PreparedCopiedMapField::Source { source, root } => plans
            .get(source)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)?
            .execution_word_for_root(root, destination),
    }
}

fn push_copied_map_word(
    words: &mut BuildVec<ObjectStorageWord>,
    word: ObjectStorageWord,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    words.push(word);
    copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))
}

fn append_copied_map_graph(
    destination: &RegionSetCore,
    plans: &[FragmentCopyPlan],
    graph: &PreparedCopiedMapGraph,
    words: &mut BuildVec<ObjectStorageWord>,
    copy_faults: &FragmentHeapCopyFaultSelector,
) -> Result<(), FragmentHeapCopyRejection> {
    let initial_len = words.len();
    if let Some(route) = graph.route.as_ref() {
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(graph.rows.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for (hash, key, value) in &graph.rows {
            entries.push(DirectHamtBuildEntry {
                hash: *hash,
                key: copied_map_field_word(plans, *key, destination)?,
                value: copied_map_field_word(plans, *value, destination)?,
            });
        }
        let build =
            map_allocation::build_direct_hamt_layout(destination, graph.base, &entries, route)
                .map_err(map_fragment_relocation_rejection)?;
        let expected_root = ExecutionWord::direct(
            destination_direct_pointer(destination, DirectSpace::Young, graph.root_index)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?,
            DirectKind::Boxed,
        )
        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
        if build.words.len() != graph.physical_words
            || build.semantic_words != graph.semantic_words
            || build.root != expected_root
        {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        for word in build.words {
            push_copied_map_word(words, word, copy_faults)?;
        }
    } else if graph.rows.is_empty() {
        push_copied_map_word(
            words,
            ObjectStorageWord::header(ObjectKind::FlatMap, 2)
                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
            copy_faults,
        )?;
        push_copied_map_word(words, ObjectStorageWord::from_raw(0), copy_faults)?;
        push_copied_map_word(
            words,
            ObjectStorageWord::execution(ExecutionWord::empty_tuple()),
            copy_faults,
        )?;
    } else {
        let pair_count = graph.rows.len();
        let pair_count_word =
            u64::try_from(pair_count).map_err(|_| FragmentHeapCopyRejection::Capacity)?;
        let key_tuple = ExecutionWord::direct(
            destination_direct_pointer(destination, DirectSpace::Young, graph.base)
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?,
            DirectKind::Boxed,
        )
        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
        let tuple_words = pair_count
            .checked_add(1)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let expected_head = graph
            .base
            .checked_add(tuple_words)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        if expected_head != graph.root_index
            || graph.physical_words
                != tuple_words
                    .checked_add(3)
                    .and_then(|words| words.checked_add(pair_count))
                    .ok_or(FragmentHeapCopyRejection::Capacity)?
        {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        push_copied_map_word(
            words,
            ObjectStorageWord::header(
                ObjectKind::Tuple,
                u64::try_from(pair_count).map_err(|_| FragmentHeapCopyRejection::Capacity)?,
            )
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
            copy_faults,
        )?;
        for (_, key, _) in &graph.rows {
            push_copied_map_word(
                words,
                ObjectStorageWord::execution(copied_map_field_word(plans, *key, destination)?),
                copy_faults,
            )?;
        }
        push_copied_map_word(
            words,
            ObjectStorageWord::header(
                ObjectKind::FlatMap,
                u64::try_from(
                    pair_count
                        .checked_add(2)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                )
                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
            )
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
            copy_faults,
        )?;
        push_copied_map_word(
            words,
            ObjectStorageWord::from_raw(pair_count_word),
            copy_faults,
        )?;
        push_copied_map_word(words, ObjectStorageWord::execution(key_tuple), copy_faults)?;
        for (_, _, value) in &graph.rows {
            push_copied_map_word(
                words,
                ObjectStorageWord::execution(copied_map_field_word(plans, *value, destination)?),
                copy_faults,
            )?;
        }
    }
    if words.len().checked_sub(initial_len) != Some(graph.physical_words) {
        return Err(FragmentHeapCopyRejection::InvalidReference);
    }
    Ok(())
}

/// Resolve Store-map fields while every source plan is still borrowed. The
/// replacement writer later consumes descriptor inputs from one plan at a
/// time, so cross-source field words must be fixed before that mutation.
fn prepare_copied_map_graph_words(
    destination: &RegionSetCore,
    plans: &[FragmentCopyPlan],
    plan_index: usize,
) -> Result<Vec<(usize, BuildVec<ObjectStorageWord>)>, FragmentHeapCopyRejection> {
    let plan = plans
        .get(plan_index)
        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
    let mut prepared = Vec::new();
    for (object_index, object) in plan.objects().iter().enumerate() {
        if object.reused.is_some() {
            continue;
        }
        let Some(graph) = plan.copied_map_graph(object_index, object.root) else {
            continue;
        };
        prepared
            .try_reserve(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut words = BuildVec::new_in(capture_allocator());
        words
            .try_reserve_exact(graph.physical_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        append_copied_map_graph(
            destination,
            plans,
            graph,
            &mut words,
            &FragmentHeapCopyFaultSelector::default(),
        )?;
        prepared.push((object_index, words));
    }
    Ok(prepared)
}

fn new_fragment_detach_core(
    identity: RegionRootScanIdentity,
    roots: Vec<ExecutionWord>,
    completion: RegionSetFragmentDetachCompletion,
    traversal: Option<RegionSetDetachTraversal>,
    original: Option<SelectedOwnedSendState>,
) -> RegionSetFragmentDetachCore {
    RegionSetFragmentDetachCore {
        original,

        identity,
        roots,
        completion,
        traversal,
        output: None,
        prepared_output: None,
        seal_storage: None,
        backing_preparation: None,
        proof_parts: None,
        manifest_preparation: None,
        manifest: None,
        local_preparation: None,
        pending_building_retirement: None,
        origin_install_storage: None,
        pending_unique_fragment: None,
        structural_report: None,
        retained_structural: None,
        publication_report: None,
        publication: None,
        output_refresh: None,
    }
}

impl RegionSetOwner {
    /// Start detaching one complete same-owner root cohort into a VM-local Fragment.
    ///
    /// The session retains the caller's original root vector. Lease and root
    /// qualification precede traversal or session publication. This read-only
    /// source operation leaves the resident values and source owner unchanged;
    /// rejection drops only the supplied coordinate storage.
    ///
    /// # Errors
    ///
    /// Returns the first term-domain, root, storage, allocation, structural,
    /// or Fragment lifecycle rejection before a detach session is published.
    #[doc(hidden)]
    pub fn start_fragment_root_batch_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
    ) -> Result<RegionSetFragmentDetachSession, RegionSetFragmentDetachRejection> {
        self.start_fragment_root_batch_detach_for_purpose(
            lease,
            roots,
            false,
            RegionSetFragmentDetachCompletion::UniqueFragment,
        )
    }

    /// Start a cohort detach that prepares every shared root before pinning.
    #[doc(hidden)]
    pub fn start_owned_root_group_fragment_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
    ) -> Result<RegionSetFragmentDetachSession, RegionSetFragmentDetachRejection> {
        self.start_fragment_root_batch_detach_for_purpose(
            lease,
            roots,
            false,
            RegionSetFragmentDetachCompletion::OwnedRootGroup,
        )
    }

    /// Start selected-send discovery with occurrence-expanded fee purposes.
    /// Literal eligibility is provisional and no Area admission is acquired.
    ///
    /// # Errors
    /// Returns role-cardinality mismatch or the original detach admission error.
    #[doc(hidden)]
    pub fn start_selected_send_root_group_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
        roles: Vec<SelectedSendCopyRole>,
    ) -> Result<RegionSetFragmentDetachSession, RegionSetFragmentDetachRejection> {
        if roots.len() != roles.len() {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        let observation = SelectedSendCopyObservation::new(roles)?;
        let mut session = self.start_owned_root_group_fragment_detach(lease, roots)?;
        session.core[0]
            .traversal
            .as_mut()
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
            .copy = Some(observation);
        Ok(session)
    }

    /// Start bounded pricing and conditional owning replacement of paid owned
    /// send roles: payload zero and an optional ordinary label at one.
    /// No input owner moves until every initial allocation has been admitted.
    ///
    /// # Errors
    /// Returns role mismatch, lease refusal or allocation failure. On refusal
    /// the original input vector remains unchanged.
    #[doc(hidden)]
    pub fn start_selected_owned_send_preparation(
        &self,
        lease: &SchedulerTermLease,
        roots: &mut Vec<OwnedTerm>,
        purposes: Vec<SelectedSendCopyRole>,
    ) -> Result<RegionSetFragmentDetachSession, RegionSetFragmentDetachRejection> {
        lease
            .validate_region_set_detach_open()
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        let original = SelectedOwnedSendState::new(roots.len(), purposes)?;
        #[cfg(test)]
        if REJECT_DETACH_CORE_ADMISSION.with(|reject| reject.replace(false)) {
            return Err(RegionSetFragmentDetachRejection::AllocationFailure);
        }
        let core = ControlBox::try_new_in(
            [new_fragment_detach_core(
                identity,
                Vec::new(),
                RegionSetFragmentDetachCompletion::SelectedOwned,
                None,
                Some(original),
            )],
            capture_allocator(),
        )
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        let mut session = RegionSetFragmentDetachSession {
            core,
            _custody: PhantomData,
        };
        let original = session.core[0]
            .original
            .as_mut()
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        original.inputs = core::mem::take(roots);
        Ok(session)
    }

    fn start_fragment_root_batch_detach_for_purpose(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
        copy_literals: bool,
        completion: RegionSetFragmentDetachCompletion,
    ) -> Result<RegionSetFragmentDetachSession, RegionSetFragmentDetachRejection> {
        if roots.is_empty() {
            return Err(RegionSetFragmentDetachRejection::ZeroRoots);
        }
        lease
            .validate_region_set_detach_open()
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        #[cfg(test)]
        if REJECT_DETACH_CORE_ADMISSION.with(|reject| reject.replace(false)) {
            return Err(RegionSetFragmentDetachRejection::AllocationFailure);
        }
        let traversal =
            new_region_set_detach_traversal(capture_allocator(), roots.len(), copy_literals);
        let core = ControlBox::try_new_in(
            [new_fragment_detach_core(
                identity,
                roots,
                completion,
                Some(traversal),
                None,
            )],
            capture_allocator(),
        )
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        Ok(RegionSetFragmentDetachSession {
            core,
            _custody: PhantomData,
        })
    }

    /// Detach a new persistent-term key/value area without inherited origins.
    ///
    /// This chooses OTP's `copy_literals` purpose before any bounded child
    /// materialization or final sealing. Ordinary detach keeps its origins.
    ///
    /// # Errors
    /// Returns the original detach admission rejection before publication.
    #[doc(hidden)]
    pub fn start_persistent_term_root_batch_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
    ) -> Result<RegionSetFragmentDetachSession, RegionSetFragmentDetachRejection> {
        self.start_fragment_root_batch_detach_for_purpose(
            lease,
            roots,
            true,
            RegionSetFragmentDetachCompletion::UniqueFragment,
        )
    }

    /// Start a persistent-term cohort detach with pre-pin owned-root admission.
    #[doc(hidden)]
    pub fn start_owned_persistent_term_root_batch_detach(
        &self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
    ) -> Result<RegionSetFragmentDetachSession, RegionSetFragmentDetachRejection> {
        self.start_fragment_root_batch_detach_for_purpose(
            lease,
            roots,
            true,
            RegionSetFragmentDetachCompletion::OwnedRootGroup,
        )
    }

    /// Advance one bounded source, output, validation, or publication step.
    #[doc(hidden)]
    pub fn advance_fragment_root_batch_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetFragmentDetachSession,
    ) -> RegionSetFragmentDetachStep {
        self.advance_fragment_root_batch_detach_with_faults(
            lease,
            session,
            RegionSetFragmentDetachFaultSelector::default(),
        )
    }

    pub(super) fn advance_fragment_root_batch_detach_with_faults(
        &self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetFragmentDetachSession,
        faults: RegionSetFragmentDetachFaultSelector,
    ) -> RegionSetFragmentDetachStep {
        let mut work_performed = 0usize;
        let result = (|| {
            lease
                .validate_region_set_detach_open()
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            let observed = self
                .root_scan_identity(lease)
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            let refreshed = refresh_detach_session_one(
                self,
                lease,
                &mut session.core[0],
                observed,
                &mut work_performed,
            )?;
            if !refreshed || work_performed != 0 {
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }
            let session = &mut session.core[0];

            if let Some(original) = &mut session.original
                && !original.is_copying()
            {
                work_performed = work_performed.saturating_add(1);
                match original.advance_one(
                    &lease.vm_identity_domain(),
                    &mut session.traversal,
                    faults,
                )? {
                    SelectedOwnedAdvance::Pending => {
                        return Ok(RegionSetFragmentDetachProgress::Pending);
                    }
                    SelectedOwnedAdvance::Ready => {
                        return Ok(RegionSetFragmentDetachProgress::Ready);
                    }
                    SelectedOwnedAdvance::StartOutput => {
                        let traversal = session
                            .traversal
                            .take()
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        session.output = Some(RegionSetDetachOutputPreparation::new(
                            traversal,
                            original.output_roots().len(),
                            faults,
                        ));
                        return Ok(RegionSetFragmentDetachProgress::Pending);
                    }
                }
            }

            if let Some(publication) = &mut session.publication {
                if publication.active_slots.capacity() != publication.active_carriers.len() {
                    publication
                        .active_slots
                        .try_reserve_exact(publication.active_carriers.len())
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                    if publication.active_slots.capacity() != publication.active_carriers.len() {
                        return Err(RegionSetFragmentDetachRejection::AllocationFailure);
                    }
                    return Ok(RegionSetFragmentDetachProgress::Pending);
                }
                if publication.active_carrier_cursor < publication.active_carriers.len() {
                    work_performed = work_performed.saturating_add(1);
                    publication.advance_writable_carrier_preparation(self)?;
                    return Ok(RegionSetFragmentDetachProgress::Pending);
                }
                if session.completion != RegionSetFragmentDetachCompletion::UniqueFragment
                    && !publication.root_group_prepared
                {
                    work_performed = work_performed.saturating_add(1);
                    publication
                        .advance_owned_root_publication()
                        .map_err(RegionSetFragmentDetachRejection::Publication)?;
                    return Ok(RegionSetFragmentDetachProgress::Pending);
                }
                if publication.unique_fragment.is_none() && !publication.root_group_prepared {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                if let Some(original) = &mut session.original {
                    work_performed = work_performed.saturating_add(1);
                    original.start_assembly(publication)?;
                    return Ok(RegionSetFragmentDetachProgress::Pending);
                }
                return Ok(RegionSetFragmentDetachProgress::Ready);
            }

            if let Some(storage) = session.origin_install_storage.take() {
                let mut origins = FragmentDetachedOriginsPreparationSession::from_storage(storage);
                let step = origins.advance(1);
                work_performed = work_performed.saturating_add(step.work_performed);
                let progress = match step.result {
                    Ok(progress) => progress,
                    Err(error) => {
                        session.origin_install_storage = Some(origins.into_storage());
                        return Err(RegionSetFragmentDetachRejection::Fragment(error));
                    }
                };
                match progress {
                    FragmentDetachedOriginsPreparationProgress::Pending => {
                        session.origin_install_storage = Some(origins.into_storage());
                    }
                    FragmentDetachedOriginsPreparationProgress::Ready => {
                        session.pending_unique_fragment = Some(origins.take_ready());
                        let retained_manifest = session
                            .pending_unique_fragment
                            .as_ref()
                            .expect("completed origin installation retains unique backing")
                            .region_set_detach_retained_manifest_accounting();
                        let accounting = session
                            .prepared_output
                            .as_ref()
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                            .accounting;
                        let structural = session
                            .structural_report
                            .take()
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        let retained_structural = session
                            .retained_structural
                            .take()
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        let report = region_set_detach_report(
                            accounting,
                            structural,
                            retained_structural,
                            retained_manifest,
                        );
                        session.publication_report = Some(report);
                    }
                }
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }

            if session.pending_unique_fragment.is_some() {
                let prepared = session
                    .prepared_output
                    .take()
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let mut active_slots = Vec::new();
                if active_slots
                    .try_reserve_exact(prepared.active_writable_carriers.len())
                    .is_err()
                    || active_slots.capacity() != prepared.active_writable_carriers.len()
                {
                    session.prepared_output = Some(prepared);
                    return Err(RegionSetFragmentDetachRejection::AllocationFailure);
                }
                let report = session
                    .publication_report
                    .take()
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let unique_fragment = session
                    .pending_unique_fragment
                    .take()
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let root_group_prepared =
                    session.completion == RegionSetFragmentDetachCompletion::UniqueFragment;
                session.publication = Some(RegionSetFragmentDetachPublication {
                    identity: session.identity.clone(),
                    refresh_identity: None,
                    refresh_cursor: prepared.traversal.nodes.len(),
                    roots: core::mem::take(&mut session.roots),
                    traversal: prepared.traversal,
                    active_carriers: prepared.active_writable_carriers,
                    active_slots,
                    active_carrier_cursor: 0,
                    root_preparation: None,
                    root_group: None,
                    root_group_prepared,
                    unique_fragment: Some(unique_fragment),
                    report,
                });
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }

            if let Some(local) = &mut session.local_preparation {
                let step = local.advance(1);
                work_performed = work_performed.saturating_add(step.work_performed);
                match step
                    .result
                    .map_err(RegionSetFragmentDetachRejection::Fragment)?
                {
                    None => {}
                    Some(building) => {
                        session.local_preparation = None;
                        let origins = session
                            .prepared_output
                            .as_mut()
                            .and_then(|prepared| prepared.literal_origins.take());
                        let Some(origins) = origins else {
                            session.pending_building_retirement = Some(building.into_retirement());
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        };
                        let unique = match building.seal_recoverable() {
                            Ok(unique) => unique,
                            Err((building, rejection)) => {
                                session
                                    .prepared_output
                                    .as_mut()
                                    .expect("the building still owns its prepared output")
                                    .literal_origins = Some(origins);
                                session.pending_building_retirement =
                                    Some(building.into_retirement());
                                return Err(RegionSetFragmentDetachRejection::Fragment(rejection));
                            }
                        };
                        session.origin_install_storage = Some(
                            unique
                                .start_detached_module_literal_origins(origins)
                                .into_storage(),
                        );
                    }
                }
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }

            if session.local_preparation.is_none()
                && session.proof_parts.is_some()
                && session.manifest.is_some()
            {
                let parts = session
                    .proof_parts
                    .take()
                    .expect("proof parts were checked before the move");
                let manifest = session
                    .manifest
                    .take()
                    .expect("manifest was checked before the move");
                session.local_preparation = Some(
                    lease
                        .fragment_publication_domain()
                        .start_local_from_parts(parts, manifest),
                );
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }

            if let Some(backing) = &mut session.backing_preparation {
                let step = backing.advance(1);
                work_performed = work_performed.saturating_add(step.work_performed);
                match step
                    .result
                    .map_err(RegionSetFragmentDetachRejection::StructuralBacking)?
                {
                    FragmentBackingPreparationProgress::Pending => {}
                    FragmentBackingPreparationProgress::Ready(parts) => {
                        let retained = parts
                            .retained_backing_report()
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                        session.retained_structural =
                            Some((retained.requested_bytes(), retained.requested_allocations()));
                        session.backing_preparation = None;
                        session.proof_parts = Some(parts);
                        if session.proof_parts.is_some() && session.manifest.is_some() {
                            let parts = session
                                .proof_parts
                                .take()
                                .expect("proof parts were checked before the move");
                            let manifest = session
                                .manifest
                                .take()
                                .expect("manifest was checked before the move");
                            session.local_preparation = Some(
                                lease
                                    .fragment_publication_domain()
                                    .start_local_from_parts(parts, manifest),
                            );
                        }
                    }
                }
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }

            if let Some(manifest) = &mut session.manifest_preparation {
                let step = manifest.advance(1);
                work_performed = work_performed.saturating_add(step.work_performed);
                match step
                    .result
                    .map_err(RegionSetFragmentDetachRejection::Fragment)?
                {
                    FragmentDetachManifestProgress::Pending => {}
                    FragmentDetachManifestProgress::Ready(manifest) => {
                        session.manifest_preparation = None;
                        session.manifest = Some(manifest);
                        if session.proof_parts.is_some() && session.manifest.is_some() {
                            let parts = session
                                .proof_parts
                                .take()
                                .expect("proof parts were checked before the move");
                            let manifest = session
                                .manifest
                                .take()
                                .expect("manifest was checked before the move");
                            session.local_preparation = Some(
                                lease
                                    .fragment_publication_domain()
                                    .start_local_from_parts(parts, manifest),
                            );
                        }
                    }
                }
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }

            if let Some(storage) = session.seal_storage.take() {
                let mut seal = FragmentStorageSealSession::from_storage(storage);
                let step = seal.advance(1);
                work_performed = work_performed.saturating_add(step.work_performed);
                let progress = match step.result {
                    Ok(progress) => progress,
                    Err(error) => {
                        session.seal_storage = Some(seal.into_storage());
                        return Err(RegionSetFragmentDetachRejection::Structural(error.reason()));
                    }
                };
                match progress {
                    FragmentStorageSealProgress::Pending => {
                        session.seal_storage = Some(seal.into_storage());
                    }
                    FragmentStorageSealProgress::Ready => {
                        let (proof, report) = seal.take_ready().into_parts();
                        session.structural_report = Some(report);
                        session.backing_preparation = Some(proof.start_fragment_backing());
                        let entries = session
                            .prepared_output
                            .as_mut()
                            .and_then(|prepared| prepared.manifest_entries.take())
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        session.manifest_preparation = Some(
                            lease
                                .fragment_publication_domain()
                                .start_region_set_detach_manifest(entries),
                        );
                    }
                }
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }

            if let Some(output) = &mut session.output {
                let source = LiveB5Source::open_region_set_detach(self)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let output_step = if let Some(original) = &session.original {
                    output.advance(
                        original.source(),
                        |index| original.output_roots()[index],
                        &lease.vm_identity_domain(),
                        1,
                    )
                } else {
                    output.advance(
                        RegionSetDetachSource::Resident(&source),
                        |index| RegionSetDetachSelection::Resident(session.roots[index]),
                        &lease.vm_identity_domain(),
                        1,
                    )
                };
                work_performed = work_performed.saturating_add(output_step.work_performed);
                match output_step.result? {
                    RegionSetDetachOutputProgress::Pending => {}
                    RegionSetDetachOutputProgress::Ready => {
                        let RegionSetDetachPreparedPayload {
                            traversal,
                            segments,
                            fragment_roots,
                            manifest_entries,
                            literal_origins,
                            active_writable_carriers,
                            accounting,
                        } = output.take_ready();
                        let candidate = FragmentStorageSealCandidate::from_region_set_detach(
                            segments,
                            fragment_roots,
                        );
                        let seal = start_region_set_detach_seal(candidate, faults);
                        session.prepared_output = Some(RegionSetDetachPreparedSource {
                            traversal,
                            manifest_entries: Some(manifest_entries),
                            literal_origins: Some(literal_origins),
                            active_writable_carriers,
                            accounting,
                        });
                        session.seal_storage = Some(seal.into_storage());
                        session.output = None;
                    }
                }
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }

            let Some(traversal) = session.traversal.as_ref() else {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            };
            if region_set_detach_traversal_complete(traversal) {
                let traversal = session
                    .traversal
                    .take()
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                session.output = Some(RegionSetDetachOutputPreparation::new(
                    traversal,
                    session.roots.len(),
                    faults,
                ));
                return Ok(RegionSetFragmentDetachProgress::Pending);
            }

            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let traversal = session
                .traversal
                .as_mut()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            if traversal.work.is_empty()
                && let Some(root) = session.roots.get(traversal.root_cursor).copied()
            {
                work_performed = work_performed.saturating_add(1);
                self.shallow_validate_root_word(&session.identity, root)
                    .map_err(|rejection| RegionSetFragmentDetachRejection::Root {
                        index: traversal.root_cursor,
                        rejection,
                    })?;
            } else {
                work_performed = work_performed.saturating_add(1);
            }
            advance_region_set_detach_traversal(
                RegionSetDetachSource::Resident(&source),
                RegionSetDetachRootSet::Resident(&session.roots),
                traversal,
                faults,
            )?;
            Ok(RegionSetFragmentDetachProgress::Pending)
        })();
        if matches!(
            result,
            Err(RegionSetFragmentDetachRejection::AllocationFailure)
        ) && let Some(original) = &mut session.core[0].original
        {
            // Common detach failures retain cancellation custody, not an
            // allocation-transactional frontier. Recover the actual paid
            // sources and restart instead of resuming a partial observation.
            original.fail_allocation();
        }
        RegionSetFragmentDetachStep {
            work_performed,
            result,
        }
    }

    /// Rebind source-relative checkpoints after collection, one node at a time.
    #[doc(hidden)]
    pub fn refresh_fragment_root_batch_detach_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetFragmentDetachSession,
    ) -> RegionSetFragmentDetachStep {
        let mut work_performed = 0usize;
        let result = (|| {
            let observed = self
                .root_scan_identity(lease)
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            refresh_detach_session_one(
                self,
                lease,
                &mut session.core[0],
                observed,
                &mut work_performed,
            )
        })();
        match result {
            Ok(refreshed) => RegionSetFragmentDetachStep {
                work_performed,
                result: Ok(if refreshed {
                    RegionSetFragmentDetachProgress::Ready
                } else {
                    RegionSetFragmentDetachProgress::Pending
                }),
            },
            Err(error) => RegionSetFragmentDetachStep {
                work_performed,
                result: Err(error),
            },
        }
    }

    /// Extract complete paid owners and their observation without retiring the
    /// original sources. Retire the same session through `into_cancellation`
    /// outside the resident lease after successful extraction or cancellation.
    ///
    /// # Errors
    /// Returns lease/publication refusal or an incomplete operation, preserving
    /// both the source seat and any prepared output for the caller.
    #[doc(hidden)]
    pub fn finish_selected_owned_send_preparation(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetFragmentDetachSession,
    ) -> RegionSetFragmentDetachStep<(Vec<OwnedTerm>, SelectedSendCopyObservation)> {
        let mut work_performed = 1usize;
        let result = (|| {
            lease
                .validate_region_set_detach_open()
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            let observed = self
                .root_scan_identity(lease)
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            let core = &mut session.core[0];
            if core.completion != RegionSetFragmentDetachCompletion::SelectedOwned {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            refresh_detach_session_one(self, lease, core, observed, &mut work_performed)?;
            if let Some(publication) = &core.publication {
                let pin = self.pin_fragment_root_batch_detach_publication(lease, publication);
                work_performed = work_performed.saturating_add(pin.work_performed);
                pin.result?;
            }
            core.original
                .as_mut()
                .and_then(SelectedOwnedSendState::take_ready)
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
        })();
        RegionSetFragmentDetachStep {
            work_performed,
            result,
        }
    }

    /// Consume a ready unique-fragment session and pin its source carriers.
    #[doc(hidden)]
    pub fn finish_fragment_root_batch_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetFragmentDetachSession,
    ) -> RegionSetFragmentDetachStep<RegionSetFragmentDetachCommit> {
        let session = &mut session.core[0];
        let mut work_performed = 0usize;
        let result = (|| {
            if session.completion != RegionSetFragmentDetachCompletion::UniqueFragment {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            let publication = session
                .publication
                .as_ref()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            if publication.root_preparation.is_some()
                || publication.root_group.is_some()
                || !publication.root_group_prepared
                || publication.unique_fragment.is_none()
                || publication.refresh_identity.is_some()
                || publication.refresh_cursor != publication.traversal.nodes.len()
                || publication.active_carrier_cursor != publication.active_carriers.len()
            {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            work_performed = work_performed.saturating_add(1);
            let observed = self
                .root_scan_identity(lease)
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            if !publication.identity.same_publication(&observed) {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            let pin = self.try_pin_active_writable_slots(&publication.active_slots);
            work_performed = work_performed.saturating_add(pin.work_performed);
            pin.result?;
            let publication = session
                .publication
                .take()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let RegionSetFragmentDetachPublication {
                unique_fragment,
                report,
                #[cfg(test)]
                active_slots,
                ..
            } = publication;
            let fragment =
                unique_fragment.ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            #[cfg(test)]
            let active_writable_slots = active_slots.into_boxed_slice();
            Ok(RegionSetFragmentDetachCommit {
                fragment,
                report,
                #[cfg(test)]
                active_writable_slots,
            })
        })();
        RegionSetFragmentDetachStep {
            work_performed,
            result,
        }
    }

    /// Move the completed owned-root publication relation to the cohort phase.
    ///
    /// This is called only after [`advance_fragment_root_batch_detach`] reports
    /// `Ready`; that state already contains the prepared publication relation.
    /// The checks below reject a broken phase transition before any source
    /// mutation or pin.
    #[doc(hidden)]
    pub fn prepare_fragment_root_batch_detach_publication(
        &self,
        _lease: &SchedulerTermLease,
        mut session: RegionSetFragmentDetachSession,
    ) -> Result<RegionSetFragmentDetachPublication, RegionSetFragmentDetachPreparationFailure> {
        let session = &mut session.core[0];
        if session.completion != RegionSetFragmentDetachCompletion::OwnedRootGroup {
            return Err(RegionSetFragmentDetachPreparationFailure::Detach(
                RegionSetFragmentDetachRejection::OwnerStorageInvariant,
            ));
        }
        session
            .publication
            .take()
            .ok_or(RegionSetFragmentDetachPreparationFailure::Detach(
                RegionSetFragmentDetachRejection::OwnerStorageInvariant,
            ))
    }

    /// Pin the already prepared carrier relation after downstream admission.
    #[doc(hidden)]
    pub fn pin_fragment_root_batch_detach_publication(
        &mut self,
        lease: &SchedulerTermLease,
        publication: &RegionSetFragmentDetachPublication,
    ) -> RegionSetFragmentDetachStep<()> {
        let mut work_performed = 0usize;
        let result = (|| {
            if publication.root_preparation.is_some()
                || publication.root_group.is_some()
                || !publication.root_group_prepared
                || publication.unique_fragment.is_some()
                || publication.active_carrier_cursor != publication.active_carriers.len()
                || publication.refresh_identity.is_some()
                || publication.refresh_cursor != publication.traversal.nodes.len()
            {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            work_performed = work_performed.saturating_add(1);
            let observed = self
                .root_scan_identity(lease)
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            if !publication.identity.same_publication(&observed) {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            let pin = self.try_pin_active_writable_slots(&publication.active_slots);
            work_performed = work_performed.saturating_add(pin.work_performed);
            pin.result?;
            Ok(())
        })();
        RegionSetFragmentDetachStep {
            work_performed,
            result,
        }
    }

    #[doc(hidden)]
    pub fn detach_fragment_root_batch(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        retirement: &mut Option<RegionSetFragmentDetachCancellation>,
    ) -> RegionSetFragmentDetachStep<RegionSetFragmentDetachCommit> {
        assert!(
            retirement.is_none(),
            "one synchronous detach owns one cancellation slot"
        );
        let mut owned_roots = Vec::new();
        if owned_roots.try_reserve_exact(roots.len()).is_err()
            || owned_roots.capacity() != roots.len()
        {
            return RegionSetFragmentDetachStep {
                work_performed: 0,
                result: Err(RegionSetFragmentDetachRejection::AllocationFailure),
            };
        }
        owned_roots.extend_from_slice(roots);
        let mut work_performed = roots.len();
        let mut session = match self.start_fragment_root_batch_detach(lease, owned_roots) {
            Ok(session) => session,
            Err(error) => {
                return RegionSetFragmentDetachStep {
                    work_performed,
                    result: Err(error),
                };
            }
        };
        loop {
            let step = self.advance_fragment_root_batch_detach(lease, &mut session);
            work_performed = work_performed.saturating_add(step.work_performed);
            match step.result {
                Err(error) => {
                    *retirement = Some(session.into_cancellation());
                    return RegionSetFragmentDetachStep {
                        work_performed,
                        result: Err(error),
                    };
                }
                Ok(RegionSetFragmentDetachProgress::Pending) => {}
                Ok(RegionSetFragmentDetachProgress::Ready) => {
                    let finish = self.finish_fragment_root_batch_detach(lease, &mut session);
                    work_performed = work_performed.saturating_add(finish.work_performed);
                    if finish.result.is_err() {
                        *retirement = Some(session.into_cancellation());
                    }
                    return RegionSetFragmentDetachStep {
                        work_performed,
                        result: finish.result,
                    };
                }
            }
        }
    }

    /// Pin an active writable backing when bit-syntax matching starts.
    ///
    /// OTP pins at match-context admission, not when a read-only subbinary is
    /// created. The source window itself stays readable after this operation;
    /// only its writer epoch loses authority. `Ok(false)` means the admitted
    /// root is not a binary or bitstring and no state changed.
    #[doc(hidden)]
    pub fn pin_writable_binary_for_match_context(
        &mut self,
        word: ExecutionWord,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        self.validate_owner_term_word(word)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let source = LiveB5Source::open(self)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let DecodedExecutionWord::Direct(reference) = word
            .decode()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        else {
            return Ok(false);
        };
        let (space, index, kind) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        if kind != DirectKind::Boxed {
            return Ok(false);
        }
        let header = match source
            .word(space, index)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
            .decode_control()
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?
        {
            ObjectStorageControl::Header(header) => header,
            _ => return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed),
        };
        if !matches!(header.kind(), ObjectKind::Binary | ObjectKind::BitBinary) {
            return Ok(false);
        }
        let window = source
            .validate_binary_window(space, index, header)
            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
        let Some(lease) = window.lease else {
            return Ok(true);
        };
        self.pin_active_writable_slots(&[lease.slot_index]);
        Ok(true)
    }

    /// Detach one exact owner-joined value into move-only ownership.
    ///
    /// Immediates are classified and minted inside the RegionSet. Compound
    /// values use the one-root inverse copier and retain that exact selected
    /// root without publishing a shared owner or exposing its coordinate.
    #[doc(hidden)]
    pub fn detach_term(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
        retirement: &mut Option<RegionSetFragmentDetachCancellation>,
    ) -> RegionSetDetachedTermDetachStep {
        let role = self
            .with_owner_term_ref(root, |term| term.detached_message_role())
            .map_err(RegionSetDetachedTermDetachRejection::Source)
            .and_then(|role| role.map_err(RegionSetDetachedTermDetachRejection::Projection));
        let role = match role {
            Ok(role) => role,
            Err(error) => {
                return RegionSetDetachedTermDetachStep {
                    work_performed: 0,
                    result: Err(error),
                };
            }
        };
        match role {
            RegionSetDetachedMessageRolePlan::Inline(value) => RegionSetDetachedTermDetachStep {
                work_performed: 0,
                result: Ok(DetachedTerm::from_inline(value)),
            },
            RegionSetDetachedMessageRolePlan::Compound(root) => {
                let detached = self.detach_fragment_root_batch(lease, &[root], retirement);
                let work_performed = detached.work_performed.saturating_add(1);
                let result = detached
                    .result
                    .map_err(RegionSetDetachedTermDetachRejection::Fragment)
                    .and_then(|detached| {
                        detached
                            .fragment
                            .into_detached_root(0)
                            .map_err(|_| RegionSetDetachedTermDetachRejection::RootCardinality)
                    });
                RegionSetDetachedTermDetachStep {
                    work_performed,
                    result,
                }
            }
        }
    }

    /// Classify and detach one payload plus optional live trace label.
    ///
    /// Exact `{io_reply, ReplyAs, Reply}` payloads with the supplied canonical
    /// tag and an ordinary same-VM Internal reference export `Reply` as one
    /// additional declared root. Classification and child extraction happen
    /// inside this unchanged source-owner borrow. No child word, address, or
    /// Fragment coordinate escapes. External, foreign, MagicRef, malformed,
    /// and nonmatching payloads detach only their ordinary message roots.
    #[doc(hidden)]
    pub fn detach_process_message_root_batch(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        live_label: Option<ExecutionWord>,
        io_reply_tag: &AtomIndex,
        retirement: &mut Option<RegionSetFragmentDetachCancellation>,
    ) -> RegionSetFragmentDetachStep<RegionSetDetachedMessageCommit> {
        let mut work_performed = 0usize;
        let result = (|| {
            lease
                .validate_region_set_detach_open()
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            let identity = self
                .root_scan_identity(lease)
                .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
            self.shallow_validate_root_word(&identity, payload)
                .map_err(|rejection| RegionSetFragmentDetachRejection::Root {
                    index: 0,
                    rejection,
                })?;
            if let Some(label) = live_label {
                self.shallow_validate_root_word(&identity, label)
                    .map_err(|rejection| RegionSetFragmentDetachRejection::Root {
                        index: 1,
                        rejection,
                    })?;
            }
            let marker = self
                .publication_marker()
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let (payload, io_reply) =
                self
                    .with_owner_term_ref(
                        payload,
                        |message| -> Result<
                            RegionSetDetachedMessagePlan,
                            RegionSetTermProjectionRejection,
                        > {
                            let payload = message.detached_message_role()?;
                            let Some(3) = message.tuple_arity()? else {
                                return Ok((payload, None));
                            };
                            let tag_matches = message
                                .with_tuple_element(0, |tag| {
                                    tag.atom_registry_index().is_some_and(|index| {
                                        crate::atom_registry::resolve(index)
                                            .is_some_and(|entry| entry.atom_index() == io_reply_tag)
                                    })
                                })?
                                .unwrap_or(false);
                            if !tag_matches {
                                return Ok((payload, None));
                            }
                            let reply_as = match message.with_tuple_element(1, |candidate| {
                                candidate.with_ordinary_ref(|reference| {
                                    reference
                                        .internal_domain()
                                        .filter(|vm| marker.belongs_to_vm(vm))
                                        .map(|_| reference.clone())
                                })
                            })? {
                                Some(projected) => projected?.flatten(),
                                None => None,
                            };
                            let Some(reply_as) = reply_as else {
                                return Ok((payload, None));
                            };
                            let (reply, positive_integer) =
                                match message.with_tuple_element(2, |reply| {
                                    Ok((
                                        reply.detached_message_role()?,
                                        reply.is_positive_integer()?,
                                    ))
                                })? {
                                    Some(projected) => projected?,
                                    None => {
                                        return Err(
                                            RegionSetTermProjectionRejection::OwnerStorageMalformed,
                                        );
                                    }
                                };
                            Ok((payload, Some((reply_as, reply, positive_integer))))
                        },
                    )
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;

            let live_label = live_label
                .map(|label| {
                    self.with_owner_term_ref(label, |label| label.detached_message_role())
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)
                })
                .transpose()?;
            let mut compound_roots = [ExecutionWord::nil(); 3];
            let mut compound_root_count = 0_usize;
            let mut bind_role = |role| match role {
                RegionSetDetachedMessageRolePlan::Inline(inline) => {
                    RegionSetDetachedMessageRole::Inline(inline)
                }
                RegionSetDetachedMessageRolePlan::Compound(word) => {
                    let ordinal = compound_root_count;
                    compound_roots[ordinal] = word;
                    compound_root_count += 1;
                    RegionSetDetachedMessageRole::FragmentRoot(ordinal)
                }
            };
            let payload = bind_role(payload);
            let live_label = live_label.map(&mut bind_role);
            let io_reply =
                io_reply.map(
                    |(reply_as, reply, positive_integer)| RegionSetDetachedIoReply {
                        reply_as,
                        body: bind_role(reply),
                        positive_integer,
                    },
                );
            let (fragment, report) = if compound_root_count == 0 {
                (None, None)
            } else {
                let detached = self.detach_fragment_root_batch(
                    lease,
                    &compound_roots[..compound_root_count],
                    retirement,
                );
                work_performed = detached.work_performed;
                let detached = detached.result?;
                (Some(detached.fragment), Some(detached.report))
            };
            Ok(RegionSetDetachedMessageCommit {
                fragment,
                report,
                payload,
                live_label,
                io_reply,
            })
        })();
        RegionSetFragmentDetachStep {
            work_performed,
            result,
        }
    }

    #[cfg(test)]
    pub(super) fn detach_fragment_root_batch_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        fault: RegionSetFragmentDetachFaultPoint,
    ) -> Result<RegionSetFragmentDetachCommit, RegionSetFragmentDetachRejection> {
        if roots.is_empty() {
            return Err(RegionSetFragmentDetachRejection::ZeroRoots);
        }
        lease
            .validate_region_set_detach_open()
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?;
        for (index, root) in roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|rejection| RegionSetFragmentDetachRejection::Root { index, rejection })?;
        }
        let faults = RegionSetFragmentDetachFaultSelector::selected(fault);
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let traversal = trace_region_set_detach_cohort(&source, roots, faults, false)?;
        let commit = seal_region_set_detach_source(&source, lease, roots, traversal, faults)?;
        self.pin_active_writable_slots(&commit.active_writable_slots);
        Ok(commit)
    }

    #[cfg(test)]
    pub(super) fn install_fragment_root_batch_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        fragment: SealedUniqueFragment,
        expected_exported_roots: usize,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        fault: FragmentHeapCopyFaultPoint,
    ) -> Result<RegionSetFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        self.install_fragment_root_batch_inner(
            lease,
            existing_roots,
            fragment,
            expected_exported_roots,
            binary_vheap_base,
            FragmentHeapCopyFaultSelector::selected(fault),
        )
    }

    pub(super) fn install_fragment_root_batch_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        fragment: SealedUniqueFragment,
        expected_exported_roots: usize,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        copy_faults: FragmentHeapCopyFaultSelector,
    ) -> Result<RegionSetFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let transit = self
            .prepare_fragment_heap_copy_transit(lease, fragment)
            .map_err(|failure| RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(failure.rejection),
                retirement_incident: failure.retirement_incident.is_some(),
            })?;
        self.install_fragment_transit_inner(
            lease,
            existing_roots,
            transit,
            expected_exported_roots,
            binary_vheap_base,
            None,
            None,
            copy_faults,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the atomic install boundary keeps its checked root, source, policy, and fault inputs explicit"
    )]
    pub(super) fn install_fragment_transit_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
        expected_exported_roots: usize,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        module_literal_hamt_state: Option<Option<usize>>,
        incoming_message_allocation: Option<RegionSetIncomingMessageAllocation>,
        copy_faults: FragmentHeapCopyFaultSelector,
    ) -> Result<RegionSetFragmentInstallCommit, RegionSetFragmentInstallFailure> {
        let identity = match self.root_scan_identity(lease) {
            Ok(identity) => identity,
            Err(rejection) => {
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::TermDomain(rejection),
                    retirement_incident: transit.retire_contained(),
                });
            }
        };
        for (index, root) in existing_roots.iter().copied().enumerate() {
            if let Err(rejection) = self.shallow_validate_root_word(&identity, root) {
                return Err(RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::Root { index, rejection },
                    retirement_incident: transit.retire_contained(),
                });
            }
        }
        self.with_owned(|owner| {
            match owner.install_fragment_copy_inner(
                lease,
                existing_roots,
                transit,
                binary_vheap_base,
                Some(expected_exported_roots),
                module_literal_hamt_state,
                incoming_message_allocation,
                copy_faults,
            ) {
                Ok(success) => {
                    let result = Ok(RegionSetFragmentInstallCommit {
                        rewritten_existing_roots: success.existing_roots,
                        report: RegionSetFragmentInstallReport {
                            imported_allocation_words: success.imported_allocation_words,
                            exported_roots: success.exported_roots.len(),
                            replacement_young_binary_words: success.replacement_young_binary_words,
                            replacement_old_binary_words: success.replacement_old_binary_words,
                            imported_young_binary_words: success.imported_binary_vheap.young_words,
                            imported_young_binary_leases: success
                                .imported_binary_vheap
                                .young_leases,
                            placed_in_fragment: success.placed_in_fragment,
                        },
                        exported_roots: success.exported_roots,
                        retirement_incident: success.retirement_incident.is_some(),
                    });
                    (success.owner, result)
                }
                Err(failure) => {
                    let result = Err(RegionSetFragmentInstallFailure {
                        rejection: map_fragment_install_rejection(failure.rejection),
                        retirement_incident: failure.retirement_incident.is_some(),
                    });
                    (failure.owner, result)
                }
            }
        })
    }

    pub(super) fn begin_fragment_heap_copy(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<
        (
            FragmentHeapCopyDestination,
            crate::execution_word::term_domain::FragmentHeapCopyBinding,
        ),
        TermDomainClockRejection,
    > {
        let marker = self
            .publication_marker()
            .map_err(|_| TermDomainClockRejection::DomainMismatch)?;
        Ok((
            marker.fragment_heap_copy_destination(lease)?,
            marker.fragment_heap_copy_binding(lease)?,
        ))
    }

    pub(super) fn prepare_fragment_heap_copy_transit(
        &self,
        lease: &SchedulerTermLease,
        fragment: SealedUniqueFragment,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransitFailure> {
        let (_, binding) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = fragment.reject_heap_copy_destination(rejection);
                return Err(FragmentHeapCopyTransitFailure {
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        fragment.into_heap_copy_transit(binding).map_err(
            |FragmentHeapCopyTransferFailure {
                 rejection,
                 retirement_panicked,
             }| FragmentHeapCopyTransitFailure {
                rejection: match rejection {
                    FragmentHeapCopyTransferRejection::Transfer(rejection) => {
                        FragmentHeapCopyRejection::Transfer(rejection)
                    }
                    FragmentHeapCopyTransferRejection::AccountingPanicked => {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    }
                },
                retirement_incident: retirement_panicked
                    .then_some(B5RetirementIncident::FragmentSource),
            },
        )
    }

    pub(super) fn prepare_selected_fragment_heap_copy_transit(
        &self,
        lease: &SchedulerTermLease,
        selected: SelectedUniqueFragmentRoot,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransitFailure> {
        let (_, binding) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = selected.reject_heap_copy_destination(rejection);
                return Err(FragmentHeapCopyTransitFailure {
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        selected.into_heap_copy_transit(binding).map_err(
            |FragmentHeapCopyTransferFailure {
                 rejection,
                 retirement_panicked,
             }| FragmentHeapCopyTransitFailure {
                rejection: match rejection {
                    FragmentHeapCopyTransferRejection::Transfer(rejection) => {
                        FragmentHeapCopyRejection::Transfer(rejection)
                    }
                    FragmentHeapCopyTransferRejection::AccountingPanicked => {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    }
                },
                retirement_incident: retirement_panicked
                    .then_some(B5RetirementIncident::FragmentSource),
            },
        )
    }

    pub(super) fn prepare_shared_fragment_heap_copy_transit(
        &self,
        lease: &SchedulerTermLease,
        selected: SharedFragmentRoot,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransitFailure> {
        let (_, binding) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = selected.reject_heap_copy_destination(rejection);
                return Err(FragmentHeapCopyTransitFailure {
                    rejection: FragmentHeapCopyRejection::TermDomain(rejection),
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        Ok(selected.into_heap_copy_transit(binding))
    }

    pub(super) fn prepare_selected_fragment_batch_heap_copy_transit(
        &self,
        lease: &SchedulerTermLease,
        selected: SelectedUniqueFragmentRootBatch,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransitFailure> {
        let (_, binding) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = selected.reject_heap_copy_destination(rejection);
                return Err(FragmentHeapCopyTransitFailure {
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        selected.into_heap_copy_transit(binding).map_err(
            |FragmentHeapCopyTransferFailure {
                 rejection,
                 retirement_panicked,
             }| FragmentHeapCopyTransitFailure {
                rejection: match rejection {
                    FragmentHeapCopyTransferRejection::Transfer(rejection) => {
                        FragmentHeapCopyRejection::Transfer(rejection)
                    }
                    FragmentHeapCopyTransferRejection::AccountingPanicked => {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    }
                },
                retirement_incident: retirement_panicked
                    .then_some(B5RetirementIncident::FragmentSource),
            },
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "typed failure returns the exact B5 owner and root cohort without boxing"
    )]
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "exercised only by the dreamvm-term tests")
    )]
    pub(super) fn install_fragment_copy(
        self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
    ) -> Result<FragmentHeapCopySuccess, FragmentHeapCopyFailure> {
        self.install_fragment_copy_inner(
            lease,
            existing_roots,
            transit,
            RegionSetFragmentInstallVHeapBase::default(),
            None,
            None,
            None,
            FragmentHeapCopyFaultSelector::default(),
        )
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "fault injection preserves the exact owner-return transaction shape"
    )]
    pub(super) fn install_fragment_copy_with_fault(
        self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
        fault: FragmentHeapCopyFaultPoint,
    ) -> Result<FragmentHeapCopySuccess, FragmentHeapCopyFailure> {
        self.install_fragment_copy_inner(
            lease,
            existing_roots,
            transit,
            RegionSetFragmentInstallVHeapBase::default(),
            None,
            None,
            None,
            FragmentHeapCopyFaultSelector::selected(fault),
        )
    }

    fn retire_fragment_copy_sources(sources: Vec<FragmentHeapCopySource>) -> bool {
        #[allow(
            clippy::unnecessary_fold,
            reason = "every original source must retire after an earlier incident"
        )]
        sources.into_iter().fold(false, |incident, source| {
            source.retire_contained() || incident
        })
    }

    pub(super) fn reserve_literal_area_admissions(
        sources: &[FragmentHeapCopySource],
    ) -> Result<Vec<ResidentLiteralAreaAdmission>, FragmentHeapCopyRejection> {
        let Some(count) = sources.iter().try_fold(0_usize, |total, source| {
            total.checked_add(source.literal_area_admission_count())
        }) else {
            return Err(FragmentHeapCopyRejection::Capacity);
        };
        let mut admissions = Vec::new();
        admissions
            .try_reserve_exact(count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&admissions, count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        Ok(admissions)
    }

    pub(super) fn take_literal_area_admissions(
        sources: &mut [FragmentHeapCopySource],
        admissions: &mut Vec<ResidentLiteralAreaAdmission>,
    ) {
        for source in sources {
            source.take_literal_area_admissions(admissions);
        }
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "the atomic install boundary keeps checked inputs explicit and returns exact owner authority"
    )]
    pub(super) fn install_fragment_copy_inner(
        mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transit: FragmentHeapCopyTransit,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        expected_exported_roots: Option<usize>,
        module_literal_hamt_state: Option<Option<usize>>,
        incoming_message_allocation: Option<RegionSetIncomingMessageAllocation>,
        copy_faults: FragmentHeapCopyFaultSelector,
    ) -> Result<FragmentHeapCopySuccess, FragmentHeapCopyFailure> {
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.fragment_copy_attempts += 1);
        let (destination, _) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let terminal = transit.reject_destination_clock(rejection);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: if terminal.accounting_panicked {
                        FragmentHeapCopyRejection::Admission(
                            FragmentHeapCopyAdmissionRejection::AccountingPanicked,
                        )
                    } else {
                        FragmentHeapCopyRejection::TermDomain(rejection)
                    },
                    retirement_incident: terminal
                        .retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        let source = match transit.into_heap_copy_source(&destination) {
            Ok(source) => source,
            Err(FragmentHeapCopyAdmissionFailure {
                rejection,
                retirement_panicked,
            }) => {
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: FragmentHeapCopyRejection::Admission(rejection),
                    retirement_incident: retirement_panicked
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };

        let expected = expected_exported_roots.unwrap_or_else(|| source.root_count());
        let mut sources = Vec::new();
        if sources.try_reserve_exact(1).is_err() {
            let retirement_incident = source
                .retire_contained()
                .then_some(B5RetirementIncident::FragmentSource);
            return Err(FragmentHeapCopyFailure {
                owner: self,
                existing_roots,
                rejection: FragmentHeapCopyRejection::Allocation,
                retirement_incident,
            });
        }
        sources.push(source);
        let mut output_plan = MultiFragmentOutputPlan::ExportSelectedRoots {
            expected,
            // A detached mailbox cohort supplies physical placement while
            // retaining its original cross-role sharing contract. It is not
            // the independently expanded Message-copy purpose.
            incoming_message_copy: None,
        };
        let prepared = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.prepare_multi_fragment_heap_copy(
                lease,
                &destination,
                &existing_roots,
                &mut sources,
                binary_vheap_base,
                &mut output_plan,
                incoming_message_allocation,
                module_literal_hamt_state,
                &copy_faults,
                &OwnedTermImportBatchFaultSelector::default(),
                None,
            )
        })) {
            Ok(Ok((prepared, _source_root_counts))) => prepared,
            Ok(Err(rejection)) => {
                let retirement_incident = Self::retire_fragment_copy_sources(sources)
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection,
                    retirement_incident,
                });
            }
            Err(payload) => {
                core::mem::forget(payload);
                let retirement_incident = Self::retire_fragment_copy_sources(sources)
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: FragmentHeapCopyRejection::PreparationPanicked,
                    retirement_incident,
                });
            }
        };
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch) {
            drop(prepared);
            let retirement_incident = Self::retire_fragment_copy_sources(sources)
                .then_some(B5RetirementIncident::FragmentSource);
            return Err(FragmentHeapCopyFailure {
                owner: self,
                existing_roots,
                rejection,
                retirement_incident,
            });
        }
        let marker = self
            .publication_marker()
            .expect("a stopped copy retains one live B5 allocation");
        match marker.validate_fragment_heap_copy_destination(&destination, lease) {
            Ok(()) => {}
            Err(rejection) => {
                drop(prepared);
                let retirement_incident = Self::retire_fragment_copy_sources(sources)
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection: FragmentHeapCopyRejection::Admission(
                        FragmentHeapCopyAdmissionRejection::Binding(rejection),
                    ),
                    retirement_incident,
                });
            }
        }
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap) {
            drop(prepared);
            let retirement_incident = Self::retire_fragment_copy_sources(sources)
                .then_some(B5RetirementIncident::FragmentSource);
            return Err(FragmentHeapCopyFailure {
                owner: self,
                existing_roots,
                rejection,
                retirement_incident,
            });
        }
        let mut literal_area_admissions = match Self::reserve_literal_area_admissions(&sources) {
            Ok(admissions) => admissions,
            Err(rejection) => {
                drop(prepared);
                let retirement_incident = Self::retire_fragment_copy_sources(sources)
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection,
                    retirement_incident,
                });
            }
        };
        #[cfg(test)]
        if copy_faults.panics_on_source_retirement() {
            arm_fragment_heap_copy_retire_panic_for_test();
        }

        let (
            existing_roots,
            exported_roots,
            imported_binary_vheap,
            imported_allocation_words,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident,
            placed_in_fragment,
        ) = match self.commit_prepared_fragment_copy(prepared, existing_roots) {
            Ok(commit) => commit,
            Err((existing_roots, rejection, staged_incident)) => {
                let source_incident = Self::retire_fragment_copy_sources(sources)
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(FragmentHeapCopyFailure {
                    owner: self,
                    existing_roots,
                    rejection,
                    retirement_incident: staged_incident.or(source_incident),
                });
            }
        };
        #[cfg(test)]
        update_test_lifecycle(|snapshot| {
            snapshot.fragment_copy_commits += 1;
        });
        Self::take_literal_area_admissions(&mut sources, &mut literal_area_admissions);
        let source_incident = Self::retire_fragment_copy_sources(sources)
            .then_some(B5RetirementIncident::FragmentSource);
        Ok(FragmentHeapCopySuccess {
            imported_allocation_words,
            owner: self,
            existing_roots,
            exported_roots,
            imported_binary_vheap,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident: retirement_incident.or(source_incident),
            placed_in_fragment,
            _literal_area_admissions: literal_area_admissions,
        })
    }

    #[allow(
        clippy::unnecessary_fold,
        clippy::result_large_err,
        reason = "all sources must retire on rejection and the typed failure returns exact owner authority"
    )]
    pub(super) fn install_multi_fragment_copy_with_output(
        self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transits: Vec<FragmentHeapCopyTransit>,
        output_plan: MultiFragmentOutputPlan,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        import_faults: &OwnedTermImportBatchFaultSelector,
    ) -> Result<MultiFragmentHeapCopySuccess, MultiFragmentHeapCopyFailure> {
        self.install_multi_fragment_copy_with_output_with_fragment_slot_and_ref_events(
            lease,
            existing_roots,
            transits,
            output_plan,
            binary_vheap_base,
            import_faults,
            None,
            None,
            None,
            false,
        )
    }

    #[allow(
        clippy::unnecessary_fold,
        clippy::result_large_err,
        clippy::too_many_arguments,
        reason = "source retirement, fragment custody, and optional reference events share one import transaction"
    )]
    pub(super) fn install_multi_fragment_copy_with_output_with_fragment_slot_and_ref_events(
        mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        transits: Vec<FragmentHeapCopyTransit>,
        mut output_plan: MultiFragmentOutputPlan,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        import_faults: &OwnedTermImportBatchFaultSelector,
        reserve_fragment_slot: Option<&mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>>,
        prepare_fragment_span: Option<&mut RegionSetFragmentSpanPreparer<'_>>,
        mut ref_events: Option<&mut dyn FnMut([u32; 3])>,
        first_tuple_child: bool,
    ) -> Result<MultiFragmentHeapCopySuccess, MultiFragmentHeapCopyFailure> {
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.fragment_copy_attempts += 1);
        let (destination, _) = match self.begin_fragment_heap_copy(lease) {
            Ok(pair) => pair,
            Err(rejection) => {
                let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                    let terminal = transit.reject_destination_clock(rejection);
                    terminal.retirement_panicked || incident
                });
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection: FragmentHeapCopyRejection::TermDomain(rejection),
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        let source_count = transits.len();
        let mut sources = Vec::new();
        if sources.try_reserve_exact(source_count).is_err()
            || !has_exact_capacity(&sources, source_count)
        {
            let retirement_incident = transits.into_iter().fold(false, |incident, transit| {
                transit.retire_contained() || incident
            });
            return Err(MultiFragmentHeapCopyFailure {
                owner: self,
                rejection: FragmentHeapCopyRejection::Allocation,
                retirement_incident: retirement_incident
                    .then_some(B5RetirementIncident::FragmentSource),
            });
        }
        let mut remaining = transits.into_iter();
        while let Some(transit) = remaining.next() {
            match transit.into_heap_copy_source(&destination) {
                Ok(source) => sources.push(source),
                Err(FragmentHeapCopyAdmissionFailure {
                    rejection,
                    retirement_panicked,
                }) => {
                    let retirement_incident = Self::retire_fragment_copy_sources(sources)
                        || remaining.fold(false, |incident, transit| {
                            transit.retire_contained() || incident
                        })
                        || retirement_panicked;
                    return Err(MultiFragmentHeapCopyFailure {
                        owner: self,
                        rejection: FragmentHeapCopyRejection::Admission(rejection),
                        retirement_incident: retirement_incident
                            .then_some(B5RetirementIncident::FragmentSource),
                    });
                }
            }
        }

        let copy_faults = import_faults.copy_selector();
        let payload_ref_events = if matches!(
            &output_plan,
            MultiFragmentOutputPlan::ImportedTermBuild { .. }
        ) {
            ref_events.take()
        } else {
            None
        };
        let ref_events_for_prepare = ref_events.take();
        let prepared = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.prepare_multi_fragment_heap_copy(
                lease,
                &destination,
                &existing_roots,
                &mut sources,
                binary_vheap_base,
                &mut output_plan,
                None,
                None,
                &copy_faults,
                import_faults,
                ref_events_for_prepare,
            )
        })) {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(rejection)) => {
                let retirement_incident = Self::retire_fragment_copy_sources(sources);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection,
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
            Err(payload) => {
                core::mem::forget(payload);
                let retirement_incident = Self::retire_fragment_copy_sources(sources);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection: FragmentHeapCopyRejection::PreparationPanicked,
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        let (prepared, source_root_counts) = prepared;
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeFinalMatch) {
            drop(prepared);
            let retirement_incident = Self::retire_fragment_copy_sources(sources);
            return Err(MultiFragmentHeapCopyFailure {
                owner: self,
                rejection,
                retirement_incident: retirement_incident
                    .then_some(B5RetirementIncident::FragmentSource),
            });
        }
        let marker = self
            .publication_marker()
            .expect("a stopped multi-source copy retains one live B5 allocation");
        if let Err(rejection) = marker.validate_fragment_heap_copy_destination(&destination, lease)
        {
            drop(prepared);
            let retirement_incident = Self::retire_fragment_copy_sources(sources);
            return Err(MultiFragmentHeapCopyFailure {
                owner: self,
                rejection: FragmentHeapCopyRejection::Admission(
                    FragmentHeapCopyAdmissionRejection::Binding(rejection),
                ),
                retirement_incident: retirement_incident
                    .then_some(B5RetirementIncident::FragmentSource),
            });
        }
        if let Err(rejection) = copy_faults.check(FragmentHeapCopyFaultPoint::BeforeSwap) {
            drop(prepared);
            let retirement_incident = Self::retire_fragment_copy_sources(sources);
            return Err(MultiFragmentHeapCopyFailure {
                owner: self,
                rejection,
                retirement_incident: retirement_incident
                    .then_some(B5RetirementIncident::FragmentSource),
            });
        }
        let mut literal_area_admissions = match Self::reserve_literal_area_admissions(&sources) {
            Ok(admissions) => admissions,
            Err(rejection) => {
                drop(prepared);
                let retirement_incident = Self::retire_fragment_copy_sources(sources);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection,
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        let fragment_span = match self
            .prepare_import_fragment_span(&prepared)
            .and_then(|span| {
                if let Some(fragment_span) = span.as_ref() {
                    if let Some(prepare) = prepare_fragment_span {
                        let imported_words = match &prepared {
                            PreparedFragmentCopy::Replacement(copy) => {
                                copy.imported_allocation_words
                            }
                            PreparedFragmentCopy::DirectGraphAppend(copy) => {
                                copy.imported_allocation_words
                            }
                        };
                        prepare(fragment_span, imported_words)
                            .map_err(map_term_build_fragment_rejection)?;
                    }
                    if let Some(reserve) = reserve_fragment_slot {
                        reserve().map_err(map_term_build_fragment_rejection)?;
                    }
                }
                Ok(span)
            }) {
            Ok(span) => span,
            Err(rejection) => {
                drop(prepared);
                let retirement_incident = Self::retire_fragment_copy_sources(sources);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection,
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        };
        if let Some(visit) = payload_ref_events {
            let PreparedFragmentCopy::Replacement(candidate) = &prepared else {
                drop(prepared);
                let retirement_incident = Self::retire_fragment_copy_sources(sources);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection: FragmentHeapCopyRejection::Destination,
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            };
            let [payload] = candidate.exported_roots.as_ref() else {
                drop(prepared);
                let retirement_incident = Self::retire_fragment_copy_sources(sources);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection: FragmentHeapCopyRejection::InvalidReference,
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            };
            if let Err(rejection) =
                candidate
                    .candidate
                    .visit_prepared_payload_refs(*payload, first_tuple_child, visit)
            {
                drop(prepared);
                let retirement_incident = Self::retire_fragment_copy_sources(sources);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection: map_term_build_fragment_rejection(rejection),
                    retirement_incident: retirement_incident
                        .then_some(B5RetirementIncident::FragmentSource),
                });
            }
        }
        #[cfg(test)]
        if copy_faults.panics_on_source_retirement() {
            arm_fragment_heap_copy_retire_panic_for_test();
        }

        let (
            existing_roots,
            exported_roots,
            imported_binary_vheap,
            imported_allocation_words,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident,
            placed_in_fragment,
        ) = match self.commit_prepared_fragment_copy(prepared, existing_roots) {
            Ok(commit) => commit,
            Err((_, rejection, staged_incident)) => {
                let source_incident = Self::retire_fragment_copy_sources(sources)
                    .then_some(B5RetirementIncident::FragmentSource);
                return Err(MultiFragmentHeapCopyFailure {
                    owner: self,
                    rejection,
                    retirement_incident: staged_incident.or(source_incident),
                });
            }
        };
        let cohort_outputs = match &mut output_plan {
            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } => plan
                .cohort_outputs
                .take()
                .and_then(|outputs| outputs.words)
                .map(|words| RegionSetTermBuildOutputs::from_vec(words.into_vec())),
            _ => None,
        };
        #[cfg(test)]
        update_test_lifecycle(|snapshot| snapshot.fragment_copy_commits += 1);
        Self::take_literal_area_admissions(&mut sources, &mut literal_area_admissions);
        let source_incident = Self::retire_fragment_copy_sources(sources)
            .then_some(B5RetirementIncident::FragmentSource);
        Ok(MultiFragmentHeapCopySuccess {
            imported_allocation_words,
            owner: self,
            existing_roots,
            exported_roots,
            cohort_outputs,
            source_root_counts,
            imported_binary_vheap,
            replacement_young_binary_words,
            replacement_old_binary_words,
            retirement_incident: retirement_incident.or(source_incident),
            placed_in_fragment,
            fragment_span,
            literal_area_admissions,
        })
    }

    fn prepare_import_fragment_span(
        &self,
        prepared: &PreparedFragmentCopy,
    ) -> Result<Option<RegionSetLiteralAreaFragmentSpan>, FragmentHeapCopyRejection> {
        let mut cold_loci = BuildVec::new_in(capture_allocator());
        let (generation, layout_generation, direct_start, direct_end) = match prepared {
            PreparedFragmentCopy::Replacement(prepared) => {
                if prepared.placement != HeapObjectPlacement::Fragment {
                    return Ok(None);
                }
                let source = LiveB5Source::open(self).map_err(map_fragment_relocation_rejection)?;
                let candidate = LiveB5Source::open(&prepared.candidate)
                    .map_err(map_fragment_relocation_rejection)?;
                let count = candidate
                    .descriptor
                    .cold_len
                    .checked_sub(source.descriptor.cold_len)
                    .ok_or(FragmentHeapCopyRejection::Destination)?;
                if candidate.descriptor.young_len == source.descriptor.young_len && count == 0 {
                    return Ok(None);
                }
                cold_loci
                    .try_reserve_exact(count)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                for index in source.descriptor.cold_len..candidate.descriptor.cold_len {
                    let (slot, _, _) = candidate
                        .record_pointer(index)
                        .map_err(map_fragment_relocation_rejection)?;
                    cold_loci.push((index, slot.generation));
                }
                (
                    candidate.marker().generation(),
                    candidate.core.layout_generation,
                    source.descriptor.young_len,
                    candidate.descriptor.young_len,
                )
            }
            PreparedFragmentCopy::DirectGraphAppend(prepared) => {
                if prepared.tail.placement != HeapObjectPlacement::Fragment
                    || (prepared.tail.young_end == prepared.tail.descriptor.young_len
                        && prepared.tail.records.is_empty())
                {
                    return Ok(None);
                }
                let source = LiveB5Source::open(self).map_err(map_fragment_relocation_rejection)?;
                cold_loci
                    .try_reserve_exact(prepared.tail.records.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                cold_loci.extend(
                    prepared
                        .tail
                        .records
                        .iter()
                        .map(|(record, _, slot)| (record.index, slot.generation)),
                );
                (
                    source.marker().generation(),
                    source.core.layout_generation,
                    prepared.tail.descriptor.young_len,
                    prepared.tail.young_end,
                )
            }
        };
        let count = cold_loci.len();
        let cold_loci = finish_exact_build_box(cold_loci, count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        RegionSetLiteralAreaFragmentSpan::from_committed_tail(
            generation,
            layout_generation,
            direct_start,
            direct_end,
            cold_loci,
        )
        .map(Some)
        .map_err(|_| FragmentHeapCopyRejection::Allocation)
    }

    #[allow(
        clippy::type_complexity,
        reason = "the prepared transaction returns the exact root cohort and accounting without another owner"
    )]
    fn commit_prepared_fragment_copy(
        &mut self,
        prepared: PreparedFragmentCopy,
        original_roots: Box<[ExecutionWord]>,
    ) -> Result<
        (
            Box<[ExecutionWord]>,
            Box<[ExecutionWord]>,
            B5BinaryVHeapScan,
            usize,
            usize,
            usize,
            Option<B5RetirementIncident>,
            bool,
        ),
        (
            Box<[ExecutionWord]>,
            FragmentHeapCopyRejection,
            Option<B5RetirementIncident>,
        ),
    > {
        match prepared {
            PreparedFragmentCopy::Replacement(prepared) => {
                let mut candidate = prepared.candidate;
                candidate.pin_active_writable_slots(&prepared.match_lease_pins);
                let placed_in_fragment =
                    matches!(prepared.placement, HeapObjectPlacement::Fragment)
                        && prepared.imported_allocation_words > 0;
                let incident = self.commit_stopped_replacement(
                    &mut candidate,
                    prepared.retirement,
                    "a validated Fragment copy publishes one handle",
                );
                Ok((
                    prepared.existing_roots,
                    prepared.exported_roots,
                    prepared.imported_binary_vheap,
                    prepared.imported_allocation_words,
                    prepared.replacement_young_binary_words,
                    prepared.replacement_old_binary_words,
                    incident,
                    placed_in_fragment,
                ))
            }
            PreparedFragmentCopy::DirectGraphAppend(prepared) => {
                let tail = PreparedTermBuildTail {
                    starts: PreparedTermTailStarts::Fragment {
                        shapes: &prepared.starts,
                        private_map_starts: &prepared.private_map_starts,
                    },
                    ..prepared.tail
                };
                if let Err((rejection, retirement_incident)) =
                    self.try_commit_prepared_term_tail(tail)
                {
                    return Err((
                        original_roots,
                        map_fragment_relocation_rejection(rejection),
                        retirement_incident.then_some(B5RetirementIncident::StagedDestination),
                    ));
                }
                self.pin_active_writable_slots(&prepared.match_lease_pins);
                let placed_in_fragment =
                    matches!(prepared.tail.placement, HeapObjectPlacement::Fragment)
                        && prepared.imported_allocation_words > 0;
                Ok((
                    original_roots,
                    prepared.exported_roots,
                    prepared.imported_binary_vheap,
                    prepared.imported_allocation_words,
                    prepared.replacement_young_binary_words,
                    prepared.binary_vheap_base.old_binary_words,
                    None,
                    placed_in_fragment,
                ))
            }
        }
    }

    fn is_direct_fragment_graph(plan: &FragmentCopyPlan) -> bool {
        plan.descriptor_inputs.is_empty()
            && plan.binary_inputs.iter().all(Option::is_none)
            && plan.direct_starts.len() == plan.direct_words
            && plan.objects().iter().all(|object| {
                object.reused.is_some()
                    || (object.binary_lease_slot.is_none()
                        && matches!(
                            (object.root.shape(), object.placement),
                            (
                                FragmentObjectShape::Pid,
                                FragmentCopyPlacement::LocalPid { .. }
                            ) | (
                                FragmentObjectShape::Float | FragmentObjectShape::Ref,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Tuple,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::FlatMap,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::HamtMap,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Cons,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Cons,
                                    ..
                                }
                            )
                        ))
            })
    }

    fn is_identity_fragment_graph(plan: &FragmentCopyPlan) -> bool {
        plan.descriptor_inputs.iter().all(|input| {
            matches!(
                input,
                Some(PreparedFragmentDescriptor::Resident(
                    ResidentDescriptorInput::Pid(_)
                        | ResidentDescriptorInput::Ref(_)
                        | ResidentDescriptorInput::LiteralArea(_)
                ))
            )
        }) && plan.binary_inputs.iter().all(Option::is_none)
            && plan.direct_starts.len() == plan.direct_words
            && plan.objects().iter().all(|object| {
                object.reused.is_some()
                    || (object.binary_lease_slot.is_none()
                        && matches!(
                            (object.root.shape(), object.placement),
                            (
                                FragmentObjectShape::Pid,
                                FragmentCopyPlacement::LocalPid { .. }
                            ) | (
                                FragmentObjectShape::Float | FragmentObjectShape::Ref,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Tuple,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::FlatMap,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::HamtMap,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Cons,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Cons,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Pid | FragmentObjectShape::Ref,
                                FragmentCopyPlacement::Cold { .. }
                            ) | (_, FragmentCopyPlacement::LiteralArea { .. })
                        ))
            })
    }

    fn are_export_selected_roots_fragment_graphs(
        fragments: &[FragmentHeapCopySource],
        plans: &[FragmentCopyPlan],
    ) -> Result<bool, FragmentHeapCopyRejection> {
        if fragments.len() != plans.len() {
            return Ok(false);
        }
        for (fragment, plan) in fragments.iter().zip(plans) {
            if !Self::is_export_selected_roots_fragment_graph(fragment, plan)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn is_export_selected_roots_fragment_graph(
        fragment: &FragmentHeapCopySource,
        plan: &FragmentCopyPlan,
    ) -> Result<bool, FragmentHeapCopyRejection> {
        let mut has_binary_lease_descriptor = false;
        if !plan.descriptor_inputs.iter().all(|input| match input {
            Some(PreparedFragmentDescriptor::Resident(
                ResidentDescriptorInput::Pid(_)
                | ResidentDescriptorInput::Ref(_)
                | ResidentDescriptorInput::LiteralArea(_),
            )) => true,
            Some(PreparedFragmentDescriptor::Resident(ResidentDescriptorInput::BinaryLease(
                record,
            ))) => {
                has_binary_lease_descriptor = true;
                !record.writable_active
            }
            _ => false,
        }) {
            return Ok(false);
        }
        if plan.direct_starts.len() != plan.direct_words {
            return Ok(false);
        }
        let mut has_reused_or_area = false;
        for (object_index, object) in plan.objects().iter().enumerate() {
            if object.reused.is_some() {
                has_reused_or_area = true;
                continue;
            }
            if matches!(object.placement, FragmentCopyPlacement::LiteralArea { .. }) {
                has_reused_or_area = true;
                if object.binary_lease_slot.is_some() || object.initializes_binary_lease {
                    return Ok(false);
                }
                continue;
            }
            if matches!(
                object.root.shape(),
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
            ) {
                if !matches!(
                    object.placement,
                    FragmentCopyPlacement::Direct {
                        kind: DirectKind::Boxed,
                        ..
                    }
                ) {
                    return Ok(false);
                }
                let valid_binary = match plan.binary_inputs.get(object_index) {
                    Some(Some(fragment_copy::PreparedFragmentBinary::Inline { .. })) => {
                        object.binary_lease_slot.is_none() && !object.initializes_binary_lease
                    }
                    Some(Some(fragment_copy::PreparedFragmentBinary::Leased { .. })) => {
                        object.binary_lease_slot.is_some()
                    }
                    _ => false,
                };
                if !valid_binary {
                    return Ok(false);
                }
                continue;
            }
            if plan
                .binary_inputs
                .get(object_index)
                .is_none_or(Option::is_some)
                || object.binary_lease_slot.is_some()
                || object.initializes_binary_lease
                || !matches!(
                    (object.root.shape(), object.placement),
                    (
                        FragmentObjectShape::Pid,
                        FragmentCopyPlacement::LocalPid { .. }
                    ) | (
                        FragmentObjectShape::BigInt
                            | FragmentObjectShape::Float
                            | FragmentObjectShape::Ref,
                        FragmentCopyPlacement::Direct {
                            kind: DirectKind::Boxed,
                            ..
                        }
                    ) | (
                        FragmentObjectShape::Tuple,
                        FragmentCopyPlacement::Direct {
                            kind: DirectKind::Boxed,
                            ..
                        }
                    ) | (
                        FragmentObjectShape::FlatMap,
                        FragmentCopyPlacement::Direct {
                            kind: DirectKind::Boxed,
                            ..
                        }
                    ) | (
                        FragmentObjectShape::HamtMap,
                        FragmentCopyPlacement::Direct {
                            kind: DirectKind::Boxed,
                            ..
                        }
                    ) | (
                        FragmentObjectShape::Cons,
                        FragmentCopyPlacement::Direct {
                            kind: DirectKind::Cons,
                            ..
                        }
                    ) | (
                        FragmentObjectShape::Pid | FragmentObjectShape::Ref,
                        FragmentCopyPlacement::Cold { .. }
                    )
                )
            {
                return Ok(false);
            }
        }
        if has_binary_lease_descriptor && has_reused_or_area {
            for (object_index, object) in plan.objects().iter().enumerate() {
                if object.reused.is_none()
                    && object.binary_lease_slot.is_some()
                    && plan.is_pruned_by_reuse(fragment, object_index)?
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn is_fused_term_build_fragment_graph(plan: &FragmentCopyPlan) -> bool {
        plan.descriptor_inputs.iter().all(|input| {
            matches!(
                input,
                Some(PreparedFragmentDescriptor::Resident(
                    ResidentDescriptorInput::Pid(_) | ResidentDescriptorInput::Ref(_)
                ))
            )
        }) && plan.binary_inputs.iter().all(Option::is_none)
            && plan.direct_starts.len() == plan.direct_words
            && plan.objects().iter().all(|object| {
                object.reused.is_some()
                    || (object.binary_lease_slot.is_none()
                        && (matches!(
                            (object.root.shape(), object.placement),
                            (
                                FragmentObjectShape::Pid,
                                FragmentCopyPlacement::LocalPid { .. }
                            ) | (
                                FragmentObjectShape::BigInt
                                    | FragmentObjectShape::Float
                                    | FragmentObjectShape::Ref,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Tuple,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Cons,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Cons,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::FlatMap,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::HamtMap,
                                FragmentCopyPlacement::Direct {
                                    kind: DirectKind::Boxed,
                                    ..
                                }
                            ) | (
                                FragmentObjectShape::Pid | FragmentObjectShape::Ref,
                                FragmentCopyPlacement::Cold { .. }
                            )
                        )))
            })
    }

    #[allow(
        clippy::type_complexity,
        clippy::too_many_arguments,
        reason = "one checked tail retains packed starts and exported words until the sole writer commits"
    )]
    pub(super) fn prepare_direct_fragment_tail(
        source: &LiveB5Source<'_>,
        fragments: &[FragmentHeapCopySource],
        plans: &[FragmentCopyPlan],
        record_plans: &[DescriptorRecordPlan],
        next_direct: usize,
        output_root_count: usize,
        copy_faults: &FragmentHeapCopyFaultSelector,
    ) -> Result<
        (
            PreparedTermBuildTail<'static>,
            Box<[DirectStartShape]>,
            Box<[usize]>,
            Box<[ExecutionWord]>,
        ),
        FragmentHeapCopyRejection,
    > {
        if !collection::direct_tail_fits(source.descriptor, next_direct) {
            return Err(FragmentHeapCopyRejection::Capacity);
        }
        if !source
            .young_range_is_vacant(source.descriptor.young_len, next_direct)
            .map_err(map_fragment_relocation_rejection)?
        {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        let mut exported_roots = Vec::new();
        exported_roots
            .try_reserve_exact(output_root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let added_words = next_direct
            .checked_sub(source.descriptor.young_len)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let mut words = BuildVec::new_in(capture_allocator());
        words
            .try_reserve_exact(added_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut starts = Vec::new();
        starts
            .try_reserve_exact(added_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let private_start_count = plans
            .iter()
            .try_fold(0_usize, |count, plan| {
                count.checked_add(plan.private_map_starts.len())
            })
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let mut private_map_starts = Vec::new();
        private_map_starts
            .try_reserve_exact(private_start_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let mut initialized_binary_leases = BuildVec::new_in(capture_allocator());
        initialized_binary_leases
            .try_reserve_exact(record_plans.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        initialized_binary_leases.resize(record_plans.len(), false);
        for (fragment, plan) in fragments.iter().zip(plans) {
            let plan_start = words.len();
            for (object_ordinal, object) in plan.objects().iter().enumerate() {
                if object.reused.is_some() {
                    continue;
                }
                // An admitted public root needs its checked cold area binding,
                // but contributes no words to this process's direct tail.
                if matches!(object.placement, FragmentCopyPlacement::LiteralArea { .. }) {
                    continue;
                }
                if let FragmentCopyPlacement::LocalPid { id, serial } = object.placement {
                    if object.root.shape() != FragmentObjectShape::Pid {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    ExecutionWord::local_pid(id, serial)
                        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
                    continue;
                }
                if matches!(object.placement, FragmentCopyPlacement::Cold { .. }) {
                    if !matches!(
                        object.root.shape(),
                        FragmentObjectShape::FlatMap
                            | FragmentObjectShape::HamtMap
                            | FragmentObjectShape::Fun
                            | FragmentObjectShape::Pid
                            | FragmentObjectShape::Ref
                            | FragmentObjectShape::Float
                            | FragmentObjectShape::BigInt
                    ) {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    continue;
                }
                let FragmentCopyPlacement::Direct { index, kind } = object.placement else {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                };
                let expected_index = source
                    .descriptor
                    .young_len
                    .checked_add(words.len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                if let Some(graph) = plan.copied_map_graph(object_ordinal, object.root) {
                    if kind != DirectKind::Boxed
                        || graph.base != expected_index
                        || graph.root_index != index
                    {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    append_copied_map_graph(source.core, plans, graph, &mut words, copy_faults)?;
                    continue;
                }
                if index != expected_index {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                if matches!(
                    object.root.shape(),
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                ) {
                    let first_plan_word = source
                        .descriptor
                        .young_len
                        .checked_add(plan_start)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let local_start = index
                        .checked_sub(first_plan_word)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    match plan.binary_inputs.get(object_ordinal) {
                        Some(Some(fragment_copy::PreparedFragmentBinary::Inline {
                            kind: binary_kind,
                            bit_len,
                            data,
                        })) => {
                            if kind != DirectKind::Boxed
                                || object.binary_lease_slot.is_some()
                                || object.initializes_binary_lease
                                || !matches!(
                                    (object.root.shape(), *binary_kind),
                                    (FragmentObjectShape::Binary, ObjectKind::Binary)
                                        | (FragmentObjectShape::BitBinary, ObjectKind::BitBinary)
                                )
                            {
                                return Err(FragmentHeapCopyRejection::InvalidBinary);
                            }
                            let width = 3usize
                                .checked_add(data.len())
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            let local_end = local_start
                                .checked_add(width)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            let object_starts = plan
                                .direct_starts
                                .get(local_start..local_end)
                                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                            if object_starts.first() != Some(&DirectStartShape::Boxed)
                                || object_starts[1..]
                                    .iter()
                                    .any(|shape| *shape != DirectStartShape::Interior)
                            {
                                return Err(FragmentHeapCopyRejection::InvalidReference);
                            }
                            let payload_words = width
                                .checked_sub(1)
                                .and_then(|n| u64::try_from(n).ok())
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            let metadata = [
                                ObjectStorageWord::header(*binary_kind, payload_words)
                                    .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                                ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE),
                                ObjectStorageWord::from_raw(*bit_len),
                            ];
                            for word in metadata
                                .into_iter()
                                .chain(data.iter().copied().map(ObjectStorageWord::from_raw))
                            {
                                words.push(word);
                                copy_faults.check(
                                    FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()),
                                )?;
                            }
                        }
                        Some(Some(fragment_copy::PreparedFragmentBinary::Leased {
                            kind: binary_kind,
                            bit_len,
                            bit_start,
                        })) => {
                            let zero_based_slot = object
                                .binary_lease_slot
                                .ok_or(FragmentHeapCopyRejection::InvalidBinary)?;
                            if kind != DirectKind::Boxed
                                || !matches!(
                                    (object.root.shape(), *binary_kind),
                                    (FragmentObjectShape::Binary, ObjectKind::Binary)
                                        | (FragmentObjectShape::BitBinary, ObjectKind::BitBinary)
                                )
                            {
                                return Err(FragmentHeapCopyRejection::InvalidBinary);
                            }
                            let record_ordinal = record_plans
                                .iter()
                                .position(|plan| {
                                    plan.index == zero_based_slot
                                        && plan.kind == DescriptorRecordKind::ResidentBinaryLease
                                })
                                .ok_or(FragmentHeapCopyRejection::InvalidBinary)?;
                            if object.initializes_binary_lease {
                                if core::mem::replace(
                                    &mut initialized_binary_leases[record_ordinal],
                                    true,
                                ) {
                                    return Err(FragmentHeapCopyRejection::InvalidBinary);
                                }
                            } else if !initialized_binary_leases[record_ordinal] {
                                return Err(FragmentHeapCopyRejection::InvalidBinary);
                            }
                            let local_end = local_start
                                .checked_add(6)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?;
                            let object_starts = plan
                                .direct_starts
                                .get(local_start..local_end)
                                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                            if object_starts.first() != Some(&DirectStartShape::Boxed)
                                || object_starts[1..]
                                    .iter()
                                    .any(|shape| *shape != DirectStartShape::Interior)
                            {
                                return Err(FragmentHeapCopyRejection::InvalidReference);
                            }
                            let slot_generation = source
                                .core
                                .cold
                                .get(zero_based_slot)
                                .map_or(DescriptorSlotGeneration::INITIAL, |slot| slot.generation);
                            let window_words = leased_binary_window_words(
                                *binary_kind,
                                *bit_len,
                                *bit_start,
                                zero_based_slot,
                                slot_generation,
                            )?;
                            for word in window_words {
                                words.push(word);
                                copy_faults.check(
                                    FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()),
                                )?;
                            }
                        }
                        _ => return Err(FragmentHeapCopyRejection::InvalidBinary),
                    }
                    continue;
                }
                if object.root.shape() == FragmentObjectShape::Ref {
                    let payload = fragment_copy::fragment_local_ref(fragment, object.root)?
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    if kind != DirectKind::Boxed {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    for word in payload
                        .object_words()
                        .map_err(|_| FragmentHeapCopyRejection::Capacity)?
                        [..payload.physical_words()]
                        .iter()
                        .copied()
                    {
                        words.push(word);
                        copy_faults
                            .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                    }
                    continue;
                }
                if object.root.shape() == FragmentObjectShape::BigInt {
                    if kind != DirectKind::Boxed {
                        return Err(FragmentHeapCopyRejection::InvalidNumeric);
                    }
                    let (sign, limbs) = fragment_bigint_projection(fragment, object.root)?;
                    let payload_words = limbs
                        .len()
                        .checked_add(1)
                        .and_then(|words| u64::try_from(words).ok())
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let header = ObjectStorageWord::header(ObjectKind::BigInt, payload_words)
                        .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                    for word in [header, ObjectStorageWord::from_raw(sign as u64)]
                        .into_iter()
                        .chain(limbs.iter().map(ObjectStorageWord::from_raw))
                    {
                        words.push(word);
                        copy_faults
                            .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                    }
                    continue;
                }
                if object.root.shape() == FragmentObjectShape::Float {
                    if kind != DirectKind::Boxed {
                        return Err(FragmentHeapCopyRejection::InvalidNumeric);
                    }
                    let bits = fragment_copy::fragment_float_bits(fragment, object.root)?;
                    let header = ObjectStorageWord::header(ObjectKind::Float, 1)
                        .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                    for word in [header, ObjectStorageWord::from_raw(bits)] {
                        words.push(word);
                        copy_faults
                            .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                    }
                    continue;
                }
                let fields = fragment
                    .storage()
                    .object_fields(object.root)
                    .map_err(FragmentHeapCopyRejection::Projection)?;
                let first_plan_word = source
                    .descriptor
                    .young_len
                    .checked_add(plan_start)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let local_start = index
                    .checked_sub(first_plan_word)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                if object.root.shape() == FragmentObjectShape::HamtMap {
                    if kind != DirectKind::Boxed {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    let links = fragment
                        .storage()
                        .hamt_node_children(object.root)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    let raw = fragment
                        .storage()
                        .detach_object_words(object.root)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    let private = fragment
                        .storage()
                        .is_private_map_allocation(object.root)
                        .map_err(FragmentHeapCopyRejection::Projection)?;
                    let control_words = if private { 1 } else { 2 };
                    let width = links
                        .len()
                        .checked_add(control_words)
                        .and_then(|width| width.checked_add(1))
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    if raw.len() != width {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    if raw.get(1 + control_words..) != Some(links) {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    let local_end = local_start
                        .checked_add(width)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                    let object_starts = plan
                        .direct_starts
                        .get(local_start..local_end)
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    if object_starts.first() != Some(&DirectStartShape::Boxed)
                        || object_starts[1..]
                            .iter()
                            .any(|shape| *shape != DirectStartShape::Interior)
                    {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    match raw[0].decode().map_err(FragmentHeapCopyRejection::Word)? {
                        DecodedFragmentStorageWord::Header(header)
                            if header.kind() == ObjectKind::HamtMap
                                && usize::try_from(header.payload_words()).ok()
                                    == Some(raw.len() - 1) => {}
                        _ => return Err(FragmentHeapCopyRejection::InvalidReference),
                    }
                    for word in raw.iter().take(1 + control_words).copied() {
                        words.push(ObjectStorageWord::from_raw(word.raw()));
                        copy_faults
                            .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                    }
                    for (field_index, field) in links.iter().copied().enumerate() {
                        // Message occurrences number term links only. Raw HAMT
                        // controls are written separately above.
                        words.push(ObjectStorageWord::execution(fragment_message_field_word(
                            fragment,
                            plan,
                            object_ordinal,
                            field_index,
                            field,
                            source.core,
                        )?));
                        copy_faults
                            .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                    }
                    continue;
                }
                let flat_map_pair_count = if object.root.shape() == FragmentObjectShape::FlatMap {
                    let pair_count = fragment
                        .storage()
                        .structural_map_projection(object.root)
                        .map_err(FragmentHeapCopyRejection::Projection)?
                        .pair_count();
                    if fields.len() != pair_count.saturating_add(1) {
                        return Err(FragmentHeapCopyRejection::InvalidReference);
                    }
                    Some(pair_count)
                } else {
                    None
                };
                let start = match kind {
                    DirectKind::Boxed => {
                        let (object_kind, payload_words) = if flat_map_pair_count.is_some() {
                            (
                                ObjectKind::FlatMap,
                                fields
                                    .len()
                                    .checked_add(1)
                                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
                            )
                        } else if object.root.shape() == FragmentObjectShape::Tuple {
                            (ObjectKind::Tuple, fields.len())
                        } else {
                            return Err(FragmentHeapCopyRejection::InvalidReference);
                        };
                        let payload_words = u64::try_from(payload_words)
                            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                        words.push(
                            ObjectStorageWord::header(object_kind, payload_words)
                                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                        );
                        copy_faults
                            .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                        if let Some(pair_count) = flat_map_pair_count {
                            words.push(ObjectStorageWord::from_raw(
                                u64::try_from(pair_count)
                                    .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                            ));
                            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedWord(
                                words.len(),
                            ))?;
                        }
                        DirectStartShape::Boxed
                    }
                    DirectKind::Cons if fields.len() == 2 => DirectStartShape::Cons,
                    _ => return Err(FragmentHeapCopyRejection::InvalidReference),
                };
                let width = fields
                    .len()
                    .checked_add(usize::from(kind == DirectKind::Boxed))
                    .and_then(|width| width.checked_add(usize::from(flat_map_pair_count.is_some())))
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let local_end = local_start
                    .checked_add(width)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let object_starts = plan
                    .direct_starts
                    .get(local_start..local_end)
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                if object_starts.first() != Some(&start)
                    || object_starts[1..]
                        .iter()
                        .any(|shape| *shape != DirectStartShape::Interior)
                {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                let flat_order = flat_map_pair_count.and_then(|_| {
                    fragment
                        .module_literal_map_lineage()
                        .and_then(|lineage| lineage.flat_order(object.root))
                });
                for field_index in 0..fields.len() {
                    let selected = if let Some(order) = flat_order
                        && field_index != 0
                    {
                        order
                            .get(field_index - 1)
                            .and_then(|index| index.checked_add(1))
                            .ok_or(FragmentHeapCopyRejection::InvalidReference)?
                    } else {
                        field_index
                    };
                    let field = *fields
                        .get(selected)
                        .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                    words.push(ObjectStorageWord::execution(fragment_message_field_word(
                        fragment,
                        plan,
                        object_ordinal,
                        selected,
                        field,
                        source.core,
                    )?));
                    copy_faults
                        .check(FragmentHeapCopyFaultPoint::AfterImportedWord(words.len()))?;
                }
            }
            if words.len().checked_sub(plan_start) != Some(plan.direct_words) {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
            let private_start_base = starts.len();
            for &private_start in &plan.private_map_starts {
                private_map_starts.push(
                    private_start_base
                        .checked_add(private_start)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                );
            }
            starts.extend_from_slice(&plan.direct_starts);
            for index in plan.exported() {
                let object = plan
                    .objects()
                    .get(*index)
                    .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                exported_roots.push(fragment_object_word(object, source.core)?);
                copy_faults.check(FragmentHeapCopyFaultPoint::AfterExportedRoot(
                    exported_roots.len(),
                ))?;
            }
        }
        if record_plans
            .iter()
            .zip(initialized_binary_leases.iter().copied())
            .any(|(plan, initialized)| {
                plan.kind == DescriptorRecordKind::ResidentBinaryLease && !initialized
            })
        {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        if words.len() != added_words || starts.len() != added_words {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        // The exact appended range was verified before staging. Check all
        // initialized start-byte fault ordinals before the live writer,
        // matching replacement preparation chronology.
        let first_imported_byte = source.descriptor.young_len / STARTS_PER_BYTE;
        let imported_end_byte =
            packed_start_bytes(next_direct).map_err(map_fragment_build_rejection)?;
        for byte in first_imported_byte..imported_end_byte {
            copy_faults.check(FragmentHeapCopyFaultPoint::AfterImportedStartByte(
                byte - first_imported_byte + 1,
            ))?;
        }
        let starts = finish_exact_box(starts, added_words)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let private_map_starts = finish_exact_box(private_map_starts, private_start_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let exported_roots = finish_exact_box(exported_roots, output_root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
        Ok((
            PreparedTermBuildTail {
                placement: HeapObjectPlacement::Heap,
                publication: source.marker().pin_receipt(),
                descriptor: source.descriptor,
                young_end: next_direct,
                cold_end: source.descriptor.cold_len,
                words,
                starts: PreparedTermTailStarts::Borrowed(&[]),
                records: BuildVec::new_in(capture_allocator()),
                literal_area_slot_reservation: None,
            },
            starts,
            private_map_starts,
            exported_roots,
        ))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the atomic multi-source plan keeps destination, roots, policy, output, and fault evidence explicit"
    )]
    fn prepare_multi_fragment_heap_copy(
        &self,
        lease: &SchedulerTermLease,
        destination_stamp: &FragmentHeapCopyDestination,
        existing_roots: &[ExecutionWord],
        fragments: &mut Vec<FragmentHeapCopySource>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        output_plan: &mut MultiFragmentOutputPlan,
        incoming_message_allocation: Option<RegionSetIncomingMessageAllocation>,
        selected_literal_state: Option<Option<usize>>,
        copy_faults: &FragmentHeapCopyFaultSelector,
        import_faults: &OwnedTermImportBatchFaultSelector,
        mut ref_events: Option<&mut dyn FnMut([u32; 3])>,
    ) -> Result<(PreparedFragmentCopy, Box<[usize]>), FragmentHeapCopyRejection> {
        copy_faults.check(FragmentHeapCopyFaultPoint::BeforePlanning)?;
        if fragments.is_empty()
            && matches!(
                output_plan,
                MultiFragmentOutputPlan::ExportSelectedRoots { .. }
            )
        {
            return Err(FragmentHeapCopyRejection::InvalidRoot);
        }
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_fragment_relocation_rejection)?;
        if let MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } = output_plan {
            retain_term_build_identities(&source, lease, &mut plan.nodes)
                .map_err(map_term_build_fragment_rejection)?;
        }
        let match_lease_pins = match &*output_plan {
            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } => {
                prepare_match_lease_pins(&source, plan, existing_roots, None)
                    .map_err(map_term_build_fragment_rejection)?
            }
            _ => smallvec::SmallVec::new(),
        };
        for word in existing_roots.iter().copied() {
            match word
                .decode()
                .map_err(|_| FragmentHeapCopyRejection::Destination)?
            {
                DecodedExecutionWord::Direct(reference) => {
                    source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| FragmentHeapCopyRejection::Destination)?;
                }
                DecodedExecutionWord::External(reference) => source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| FragmentHeapCopyRejection::Destination)?,
                DecodedExecutionWord::Small(_)
                | DecodedExecutionWord::LocalPid { .. }
                | DecodedExecutionWord::Atom(_)
                | DecodedExecutionWord::EmptyTuple
                | DecodedExecutionWord::Nil
                | DecodedExecutionWord::NonValue => {}
            }
        }
        let original_source_count = fragments.len();
        let source_count = original_source_count;
        let mut imported_allocation_words = 0usize;
        let mut plans = Vec::new();
        let mut root_counts = Vec::new();
        root_counts
            .try_reserve_exact(source_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&root_counts, source_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut next_direct = source.descriptor.young_len;
        let mut next_descriptor = source.descriptor.cold_len;
        let mut exported_root_count = 0usize;
        let incoming_message_copy = match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots {
                incoming_message_copy,
                ..
            } => *incoming_message_copy,
            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. }
                if plan.message_purpose.is_message() =>
            {
                Some(IncomingOwnedMessageCopy {
                    allocation: plan.message_purpose.allocation(),
                    payload: None,
                    retiring_fragment: None,
                })
            }
            _ => None,
        };
        let mut message_copy_complete = true;
        if incoming_message_copy.is_none() {
            if selected_literal_state.is_some()
                && fragments
                    .first()
                    .is_some_and(|fragment| fragment.module_literal_hamt_states().is_none())
            {
                return Err(FragmentHeapCopyRejection::InvalidRoot);
            }
            plans = self.prepare_alias_preserving_fragment_plans(
                lease,
                destination_stamp,
                fragments,
                &source,
                next_direct,
                next_descriptor,
                copy_faults,
                import_faults,
            )?;
            for (index, plan) in plans.iter().enumerate() {
                let count = if index < original_source_count {
                    plan.exported().len()
                } else {
                    0
                };
                root_counts
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                root_counts.push(count);
                exported_root_count = exported_root_count
                    .checked_add(count)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                imported_allocation_words = imported_allocation_words
                    .checked_add(plan.imported_allocation_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                next_direct = next_direct
                    .checked_add(plan.direct_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                next_descriptor = next_descriptor
                    .checked_add(plan.descriptor_inputs.len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
            }
        } else {
            plans
                .try_reserve_exact(source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let mut payload_field_sources = Vec::new();
            payload_field_sources
                .try_reserve_exact(source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            payload_field_sources.resize(source_count, false);
            let mut source_index = 0;
            while source_index < fragments.len() {
                plans
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                root_counts
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let fragment = &fragments[source_index];
                if source_index == 0
                    && selected_literal_state.is_some()
                    && fragment.module_literal_hamt_states().is_none()
                {
                    return Err(FragmentHeapCopyRejection::InvalidRoot);
                }

                let payload_ordinal = incoming_message_copy.and_then(|message| {
                    message
                        .payload
                        .and_then(|(source, root)| (source == source_index).then_some(root))
                });
                let event_root_ordinal =
                    payload_ordinal.or_else(|| payload_field_sources[source_index].then_some(0));
                let payload_root = event_root_ordinal
                    .map(|root| {
                        fragment
                            .resolve_root(root)
                            .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)
                    })
                    .transpose()?;
                let mut plan = FragmentCopyPlan::prepare_qualified_with_ref_events(
                    fragment,
                    next_direct,
                    next_descriptor,
                    copy_faults,
                    &source,
                    &lease.vm_identity_domain(),
                    fragment.module_literal_hamt_states().is_some(),
                    Some((&fragments[..source_index], &plans)),
                    payload_root,
                    if payload_root.is_some() {
                        ref_events
                            .as_mut()
                            .map(|visit| &mut **visit as &mut dyn FnMut([u32; 3]))
                    } else {
                        None
                    },
                    incoming_message_copy.and_then(|message| message.retiring_fragment),
                )?;
                if incoming_message_copy.is_some() {
                    let expanded = plan.expand_direct_message_occurrences(
                        fragment,
                        next_direct,
                        next_descriptor,
                        payload_ordinal,
                        matches!(
                            output_plan,
                            MultiFragmentOutputPlan::ImportedTermBuild { .. }
                        ),
                    )?;
                    message_copy_complete &= expanded;
                    plan.materialize_message_map_graphs(
                        next_direct,
                        next_descriptor,
                        |store, payload_map| {
                            let first_field_source = fragments.len();
                            let rows = store
                                .materialize_resident_copy_rows()
                                .map_err(FragmentHeapCopyRejection::MapSemantics)?;
                            let mut prepared = Vec::new();
                            prepared
                                .try_reserve_exact(rows.len())
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            for (hash, key, value) in rows {
                                let key = self.prepare_copied_map_field(
                                    lease,
                                    destination_stamp,
                                    key,
                                    fragments,
                                    None,
                                )?;
                                let value = self.prepare_copied_map_field(
                                    lease,
                                    destination_stamp,
                                    value,
                                    fragments,
                                    None,
                                )?;
                                prepared.push((hash, key, value));
                            }
                            payload_field_sources
                                .try_reserve(fragments.len() - first_field_source)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            payload_field_sources.resize(fragments.len(), payload_map);
                            Ok(prepared)
                        },
                    )?;
                }
                imported_allocation_words = imported_allocation_words
                    .checked_add(plan.imported_allocation_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let root_count = if source_index < original_source_count {
                    plan.exported().len()
                } else {
                    0
                };
                exported_root_count = exported_root_count
                    .checked_add(root_count)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                next_direct = next_direct
                    .checked_add(plan.direct_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                next_descriptor = next_descriptor
                    .checked_add(plan.descriptor_inputs.len())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                root_counts.push(root_count);
                plans.push(plan);
                import_faults.check(OwnedTermImportBatchFaultPoint::AfterSourcePlan(
                    source_index
                        .checked_add(1)
                        .ok_or(FragmentHeapCopyRejection::Capacity)?,
                ))?;
                source_index += 1;
            }
        }
        for plan in &mut plans[original_source_count..] {
            plan.retain_only_auxiliary_objects();
        }
        FragmentCopyPlan::coalesce_literal_area_descriptors(
            &mut plans,
            source.descriptor.cold_len,
        )?;
        next_descriptor = plans
            .iter()
            .try_fold(source.descriptor.cold_len, |slot, plan| {
                slot.checked_add(plan.descriptor_inputs.len())
            })
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let source_count = fragments.len();
        if root_counts.capacity() != source_count {
            let mut exact = Vec::new();
            exact
                .try_reserve_exact(source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            exact.extend(root_counts);
            root_counts = exact;
        }
        if let MultiFragmentOutputPlan::ExportSelectedRoots { expected, .. } = output_plan
            && exported_root_count != *expected
        {
            return Err(FragmentHeapCopyRejection::ExportedRootCountMismatch {
                expected: *expected,
                observed: exported_root_count,
            });
        }
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterPlanning)?;
        let (additional_direct_words, additional_descriptors) = match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => (0, 0),
            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } => {
                (plan.direct_words, plan.cold_descriptors)
            }
            MultiFragmentOutputPlan::GetMapElements(_) => (0, 0),
        };
        next_direct = next_direct
            .checked_add(additional_direct_words)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        next_descriptor = next_descriptor
            .checked_add(additional_descriptors)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        if next_descriptor > MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize {
            return Err(FragmentHeapCopyRejection::Capacity);
        }
        let young_capacity = if next_direct > source.descriptor.young_capacity {
            Self::term_build_growth_capacity(
                source.descriptor,
                next_direct - source.descriptor.young_len,
            )
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?
        } else {
            source.descriptor.young_capacity
        };
        // An absent on-heap fit belongs to the original off-heap Message.
        // Ordinary copies have no Message purpose at all.
        let new_placement = match incoming_message_copy {
            None => incoming_message_allocation.map_or(HeapObjectPlacement::Heap, |allocation| {
                let copied = plans.iter().try_fold(0_usize, |words, plan| {
                    words.checked_add(plan.direct_message_copy_words()?)
                });
                allocation.placement(copied)
            }),
            Some(message) => {
                message
                    .allocation
                    .map_or(HeapObjectPlacement::Fragment, |allocation| {
                        let imported = message_copy_complete
                            .then(|| {
                                plans.iter().try_fold(0_usize, |words, plan| {
                                    words.checked_add(plan.direct_message_copy_words()?)
                                })
                            })
                            .flatten();
                        let complete = match output_plan {
                            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } => imported
                                .and_then(|words| {
                                    words.checked_add(plan.direct_message_copy_words()?)
                                }),
                            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => imported,
                            _ => None,
                        };
                        allocation.placement(complete)
                    })
            }
        };
        let descriptor = CanonicalDescriptor {
            young_len: next_direct,
            young_fragment_words: source
                .descriptor
                .young_fragment_words
                .checked_add(if new_placement == HeapObjectPlacement::Fragment {
                    next_direct - source.descriptor.young_len
                } else {
                    0
                })
                .ok_or(FragmentHeapCopyRejection::Capacity)?,
            young_survivor_words: source.descriptor.young_survivor_words,
            young_capacity,
            old_len: source.descriptor.old_len,
            old_capacity: collection::physical_old_capacity(
                source.descriptor.old_capacity,
                source.descriptor.old_len,
                young_capacity,
            )
            .map_err(map_fragment_relocation_rejection)?,
            cold_len: next_descriptor,
            cold_capacity: Self::term_build_cold_capacity(source.descriptor, next_descriptor)
                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
        };
        validate_canonical_descriptor_for_build(descriptor)
            .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
        // Imported roles stay unpublished until this single canonical tail
        // commit. Supported generated nodes use staged coordinates and do not
        // semantically project an uninstalled imported object.
        let imported_append_allowed = incoming_message_copy.is_none() && {
            #[cfg(test)]
            {
                import_faults.selected.is_none()
            }
            #[cfg(not(test))]
            {
                true
            }
        };
        let imported_build = match output_plan {
            MultiFragmentOutputPlan::ImportedTermBuild { roles, plan } => Some((&roles[..], plan)),
            _ => None,
        };
        if imported_append_allowed
            && let Some((roles, plan)) = imported_build
            && plan.cohort_outputs.is_none()
            && plan.active_writable_alias.is_none()
            && plan.nodes.iter().all(|node| {
                matches!(
                    node,
                    TermBuildNode::Tuple { .. }
                        | TermBuildNode::Cons { .. }
                        | TermBuildNode::FlatMap { .. }
                        | TermBuildNode::Pid { .. }
                        | TermBuildNode::Float { .. }
                        | TermBuildNode::Ref { .. }
                        | TermBuildNode::Resource { .. }
                )
            })
            && next_direct <= source.descriptor.young_capacity
            && collection::direct_tail_fits(source.descriptor, next_direct)
            && plans.iter().all(Self::is_fused_term_build_fragment_graph)
            && let Some(cold_slots) = prepare_cold_slot_append(
                &source,
                next_descriptor
                    .checked_sub(source.descriptor.cold_len)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?,
            )
            .map_err(map_fragment_build_rejection)?
        {
            let fragment_record_count = cold_slots.indices.len() - plan.cold_descriptors;
            let (fragment_slots, generated_slots) =
                cold_slots.indices.split_at(fragment_record_count);
            let record_plans =
                Self::prepare_fragment_tail_record_layout_at_slots(&plans, fragment_slots)?;
            import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let fragment_direct_end = next_direct
                .checked_sub(plan.direct_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let fragment_descriptor_end = next_descriptor
                .checked_sub(plan.cold_descriptors)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let mut imported_roots = Vec::new();
            imported_roots
                .try_reserve_exact(roles.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            for role in roles.iter() {
                let word = match role {
                    PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Small(value)) => {
                        ExecutionWord::small(*value)
                            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                    }
                    PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Atom(atom)) => {
                        ExecutionWord::atom(atom.index())
                            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                    }
                    PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::EmptyTuple) => {
                        ExecutionWord::empty_tuple()
                    }
                    PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Nil) => {
                        ExecutionWord::nil()
                    }
                    PreparedImportedTermBuildRole::SharedRoot {
                        source: ordinal,
                        root,
                    } => {
                        let imported = plans
                            .get(*ordinal)
                            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                        let object = imported
                            .exported()
                            .get(*root)
                            .and_then(|index| imported.objects().get(*index))
                            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                        let word = fragment_object_word(object, source.core)?;
                        remap_cold_append_word(
                            &source,
                            source.descriptor.cold_len,
                            fragment_slots,
                            word,
                        )
                        .map_err(map_fragment_relocation_rejection)?
                        .0
                    }
                };
                imported_roots.push(word);
            }
            if let Some(stage) = Self::prepare_term_tail_in_source(
                lease,
                existing_roots,
                plan,
                binary_vheap_base,
                &source,
                None,
                Some(ImportedTermTail {
                    roots: &imported_roots,
                    direct_end: fragment_direct_end,
                    logical_cold_end: fragment_descriptor_end,
                    fragment_records: record_plans.as_slice(),
                    generated_slots,
                }),
            )
            .map_err(map_term_build_fragment_rejection)?
            {
                Self::assign_fragment_tail_record_layout(&source, &mut plans, &record_plans)?;
                let generated_records = stage.records;
                let records = Self::prepare_fragment_tail_records(
                    &source,
                    &mut plans,
                    &record_plans,
                    stage.placement,
                    copy_faults,
                )?;
                let mut records = records;
                records
                    .try_reserve_exact(generated_records.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                records.extend(generated_records);
                let (mut tail, starts, private_map_starts, _imported_exports) =
                    Self::prepare_direct_fragment_tail(
                        &source,
                        fragments,
                        &plans,
                        &record_plans,
                        fragment_direct_end,
                        exported_root_count,
                        copy_faults,
                    )?;
                tail.words
                    .try_reserve_exact(stage.words.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                tail.words.extend(stage.words);
                let mut starts = starts.into_vec();
                starts
                    .try_reserve_exact(plan.direct_starts.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let additional_base = starts.len();
                starts.extend(plan.direct_starts.iter().map(|start| start.shape()));
                let mut private_map_starts = private_map_starts.into_vec();
                private_map_starts
                    .try_reserve_exact(
                        plan.direct_starts
                            .iter()
                            .filter(|start| start.is_private())
                            .count(),
                    )
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                for (offset, start) in plan.direct_starts.iter().enumerate() {
                    if start.is_private() {
                        private_map_starts.push(
                            additional_base
                                .checked_add(offset)
                                .ok_or(FragmentHeapCopyRejection::Capacity)?,
                        );
                    }
                }
                let private_count = private_map_starts.len();
                let private_map_starts = finish_exact_box(private_map_starts, private_count)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let starts = finish_exact_box(starts, next_direct - source.descriptor.young_len)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                tail.young_end = next_direct;
                tail.cold_end = cold_slots.cold_len;
                tail.records = records;
                tail.prepare_literal_area_slots(&source)?;
                let mut outputs = Vec::new();
                outputs
                    .try_reserve_exact(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                outputs.push(stage.exported_root);
                let outputs = finish_exact_box(outputs, 1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                let source_root_counts = finish_exact_box(root_counts, source_count)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                return Ok((
                    PreparedFragmentCopy::DirectGraphAppend(PreparedDirectFragmentAppend {
                        tail,
                        starts,
                        private_map_starts,
                        exported_roots: outputs,
                        binary_vheap_base,
                        imported_binary_vheap: B5BinaryVHeapScan::default(),
                        replacement_young_binary_words: stage.replacement_young_binary_words,
                        imported_allocation_words,
                        match_lease_pins,
                    }),
                    source_root_counts,
                ));
            }
        }
        // The same admitted descriptor-free graph uses the sole nonmoving
        // writer. Its original placement is published with starts and extent;
        // semantic Fragment placement does not require physical relocation.
        if matches!(
            output_plan,
            MultiFragmentOutputPlan::ExportSelectedRoots { .. }
        ) && next_direct <= source.descriptor.young_capacity
            && collection::direct_tail_fits(source.descriptor, next_direct)
            && next_descriptor == source.descriptor.cold_len
            && plans.iter().all(Self::is_direct_fragment_graph)
        {
            import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let (mut tail, starts, private_map_starts, exported_roots) =
                Self::prepare_direct_fragment_tail(
                    &source,
                    fragments,
                    &plans,
                    &[],
                    next_direct,
                    exported_root_count,
                    copy_faults,
                )?;
            tail.placement = new_placement;
            let source_root_counts = finish_exact_box(root_counts, source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            return Ok((
                PreparedFragmentCopy::DirectGraphAppend(PreparedDirectFragmentAppend {
                    imported_allocation_words,
                    tail,
                    starts,
                    private_map_starts,
                    exported_roots,
                    binary_vheap_base,
                    imported_binary_vheap: B5BinaryVHeapScan::default(),
                    replacement_young_binary_words: binary_vheap_base.young_binary_words,
                    match_lease_pins,
                }),
                source_root_counts,
            ));
        }

        if message_copy_complete
            && matches!(
                output_plan,
                MultiFragmentOutputPlan::ExportSelectedRoots { .. }
            )
            && next_direct <= source.descriptor.young_capacity
            && collection::direct_tail_fits(source.descriptor, next_direct)
            && Self::are_export_selected_roots_fragment_graphs(fragments, &plans)?
            && let Some(record_plans) = Self::prepare_fragment_tail_record_layout(
                &source,
                &mut plans,
                next_descriptor - source.descriptor.cold_len,
            )?
        {
            Self::assign_fragment_tail_record_layout(&source, &mut plans, &record_plans)?;
            let cold_end = Self::prepared_fragment_cold_len(&source, &record_plans)?;
            import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let records = Self::prepare_fragment_tail_records(
                &source,
                &mut plans,
                &record_plans,
                new_placement,
                copy_faults,
            )?;
            let (imported_binary_vheap, replacement_young_binary_words) =
                Self::precompute_fragment_tail_binary_vheap(&records, binary_vheap_base)?;
            let (mut tail, starts, private_map_starts, exported_roots) =
                Self::prepare_direct_fragment_tail(
                    &source,
                    fragments,
                    &plans,
                    &record_plans,
                    next_direct,
                    exported_root_count,
                    copy_faults,
                )?;
            tail.records = records;
            tail.prepare_literal_area_slots(&source)?;
            tail.cold_end = cold_end;
            tail.placement = new_placement;
            let source_root_counts = finish_exact_box(root_counts, source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            return Ok((
                PreparedFragmentCopy::DirectGraphAppend(PreparedDirectFragmentAppend {
                    imported_allocation_words,
                    tail,
                    starts,
                    private_map_starts,
                    exported_roots,
                    binary_vheap_base,
                    imported_binary_vheap,
                    replacement_young_binary_words,
                    match_lease_pins,
                }),
                source_root_counts,
            ));
        }

        // A selected map-value cohort may interleave retained resident roots
        // with newly imported roots. Append a fitting identity graph through
        // the same checked tail, then project outputs in selection order.
        if imported_append_allowed
            && let MultiFragmentOutputPlan::GetMapElements(selected) = &*output_plan
            && next_direct <= source.descriptor.young_capacity
            && collection::direct_tail_fits(source.descriptor, next_direct)
            && plans.iter().all(Self::is_identity_fragment_graph)
            && let Some(record_plans) = Self::prepare_fragment_tail_record_layout(
                &source,
                &mut plans,
                next_descriptor - source.descriptor.cold_len,
            )?
        {
            Self::assign_fragment_tail_record_layout(&source, &mut plans, &record_plans)?;
            let cold_end = Self::prepared_fragment_cold_len(&source, &record_plans)?;
            import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
            let mut exported_roots = Vec::new();
            exported_roots
                .try_reserve_exact(selected.roots.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            if !has_exact_capacity(&exported_roots, selected.roots.len()) {
                return Err(FragmentHeapCopyRejection::Allocation);
            }
            for root in selected.roots.iter() {
                let word = match root {
                    GetMapElementsBuildRoot::Resident { root_ordinal } => existing_roots
                        .get(*root_ordinal)
                        .copied()
                        .ok_or(FragmentHeapCopyRejection::InvalidRoot)?,
                    GetMapElementsBuildRoot::Imported(PersistentMapPairBuildRoot::Inline(word)) => {
                        *word
                    }
                    GetMapElementsBuildRoot::Imported(PersistentMapPairBuildRoot::Fragment {
                        source: ordinal,
                        root,
                    }) => {
                        let plan = plans
                            .get(*ordinal)
                            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                        let object = plan
                            .exported()
                            .get(*root)
                            .and_then(|index| plan.objects().get(*index))
                            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                        fragment_object_word(object, source.core)?
                    }
                };
                exported_roots.push(word);
            }
            let exported_roots = finish_exact_box(exported_roots, selected.roots.len())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            let records = Self::prepare_fragment_tail_records(
                &source,
                &mut plans,
                &record_plans,
                new_placement,
                copy_faults,
            )?;
            let (mut tail, starts, private_map_starts, _) = Self::prepare_direct_fragment_tail(
                &source,
                fragments,
                &plans,
                &record_plans,
                next_direct,
                exported_root_count,
                copy_faults,
            )?;
            tail.records = records;
            tail.prepare_literal_area_slots(&source)?;
            tail.cold_end = cold_end;
            tail.placement = new_placement;
            let source_root_counts = finish_exact_box(root_counts, source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            return Ok((
                PreparedFragmentCopy::DirectGraphAppend(PreparedDirectFragmentAppend {
                    imported_allocation_words,
                    tail,
                    starts,
                    private_map_starts,
                    exported_roots,
                    binary_vheap_base,
                    imported_binary_vheap: B5BinaryVHeapScan::default(),
                    replacement_young_binary_words: binary_vheap_base.young_binary_words,
                    match_lease_pins,
                }),
                source_root_counts,
            ));
        }

        let source = LiveB5Source::open(self).map_err(map_fragment_relocation_rejection)?;
        if !source
            .young_range_is_vacant(
                source.descriptor.young_len,
                source.descriptor.young_capacity,
            )
            .map_err(map_fragment_relocation_rejection)?
        {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(descriptor.cold_len)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&record_kinds, descriptor.cold_len) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        record_kinds.extend(source.record_kinds());
        for plan in &plans {
            for input in plan.descriptor_inputs.iter() {
                let kind = input
                    .as_ref()
                    .expect("planned descriptor is present")
                    .kind()
                    .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                record_kinds.push(kind);
            }
        }
        match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => {}
            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } => {
                for node in &plan.nodes {
                    match node {
                        TermBuildNode::Ref { identity } if !identity.is_internal() => {
                            record_kinds.push(DescriptorRecordKind::ResidentRef);
                        }
                        TermBuildNode::Ref { .. } => {}
                        TermBuildNode::MagicRef { descriptor } => {
                            if descriptor.is_none() {
                                return Err(FragmentHeapCopyRejection::Destination);
                            }
                            record_kinds.push(DescriptorRecordKind::ResidentMagicRef);
                        }
                        TermBuildNode::Port { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentPort);
                        }
                        TermBuildNode::Resource { descriptor } => {
                            if descriptor.is_none() {
                                return Err(FragmentHeapCopyRejection::Destination);
                            }
                            record_kinds.push(DescriptorRecordKind::ResidentResource);
                        }
                        TermBuildNode::Pid { identity } if !identity.is_internal() => {
                            record_kinds.push(DescriptorRecordKind::ResidentPid);
                        }
                        TermBuildNode::Pid { .. } => {}
                        TermBuildNode::Fun { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentFun);
                        }
                        TermBuildNode::BigInt { .. } | TermBuildNode::Float { .. } => {}
                        TermBuildNode::NativeRecord { .. }
                        | TermBuildNode::NativeRecordUpdate { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentNativeRecord);
                        }
                        TermBuildNode::MatchContext { .. } => {
                            record_kinds.push(DescriptorRecordKind::ResidentMatchContext);
                        }
                        TermBuildNode::Binary { payload, .. } => {
                            let payload = payload
                                .as_ref()
                                .ok_or(FragmentHeapCopyRejection::Destination)?;
                            if payload.is_leased() {
                                record_kinds.push(DescriptorRecordKind::ResidentBinaryLease);
                            }
                        }
                        TermBuildNode::Cons { .. }
                        | TermBuildNode::Tuple { .. }
                        | TermBuildNode::TupleUpdate { .. }
                        | TermBuildNode::FlatMap { .. }
                        | TermBuildNode::HamtMap { .. }
                        | TermBuildNode::BinaryView { .. } => {}
                    }
                }
            }
            MultiFragmentOutputPlan::GetMapElements(_) => {}
        }
        if record_kinds.len() != descriptor.cold_len {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        let layout = B5LayoutPlan::prepare_descriptor(Some(descriptor), &record_kinds)
            .map_err(map_fragment_build_rejection)?;
        import_faults.check(OwnedTermImportBatchFaultPoint::AfterCumulativeLayout)?;
        let output_root_count = match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => exported_root_count,
            MultiFragmentOutputPlan::ImportedTermBuild { .. } => 1,
            MultiFragmentOutputPlan::GetMapElements(plan) => plan.roots.len(),
        };
        let mut exported_roots = Vec::new();
        exported_roots
            .try_reserve_exact(output_root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&exported_roots, output_root_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let faults = copy_faults.relocation();
        let mut draft = begin_stopped_replacement(
            Some(lease),
            &source,
            Some(descriptor),
            layout,
            &faults,
            None,
            Some((fragments, &plans)),
        )
        .map_err(map_fragment_relocation_rejection)?;
        draft.new_object_placement = new_placement;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            DirectSpace::Young,
            descriptor.young_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::AppendAtLiveEnd,
        )
        .map_err(map_fragment_relocation_rejection)?;
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            DirectSpace::Old,
            descriptor.old_capacity,
            &faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_fragment_relocation_rejection)?;
        let rewritten_existing_roots =
            rewrite_stopped_roots(existing_roots, &source, draft.core(), &faults, &mut work)
                .map_err(map_fragment_relocation_rejection)?;
        initialize_relocated_descriptors(&mut draft, &source, None, &faults, &mut work)
            .map_err(map_fragment_relocation_rejection)?;

        let mut first_direct = source.descriptor.young_len;
        let mut first_descriptor = source.descriptor.cold_len;
        for plan_index in 0..plans.len() {
            let graph_words = prepare_copied_map_graph_words(draft.core(), &plans, plan_index)?;
            let fragment = fragments
                .get(plan_index)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            let plan = &mut plans[plan_index];
            let root_count = *root_counts
                .get(plan_index)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            debug_assert_eq!(root_count, plan.exported().len());
            initialize_fragment_copy_objects(
                &mut draft,
                &source,
                fragment,
                plan,
                source.descriptor.young_len,
                first_descriptor,
                source.descriptor.cold_len,
                copy_faults,
                &graph_words,
            )?;
            first_direct = first_direct
                .checked_add(plan.direct_words)
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            first_descriptor = first_descriptor
                .checked_add(plan.descriptor_inputs.len())
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
        }
        let fragment_direct_end = first_direct;
        let fragment_descriptor_end = first_descriptor;
        let mut imported_source_roots = None;
        let additional_starts: &[PlannedDirectStart] = match output_plan {
            MultiFragmentOutputPlan::ExportSelectedRoots { .. } => &[],
            MultiFragmentOutputPlan::ImportedTermBuild { roles, plan } => {
                let mut literal_roots = Vec::new();
                literal_roots
                    .try_reserve_exact(roles.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if !has_exact_capacity(&literal_roots, roles.len()) {
                    return Err(FragmentHeapCopyRejection::Allocation);
                }
                for role in roles.iter() {
                    let word = match role {
                        PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Small(value)) => {
                            ExecutionWord::small(*value)
                                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
                        }
                        PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Atom(atom)) => {
                            ExecutionWord::atom(atom.index())
                                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
                        }
                        PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::EmptyTuple) => {
                            Ok(ExecutionWord::empty_tuple())
                        }
                        PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Nil) => {
                            Ok(ExecutionWord::nil())
                        }
                        PreparedImportedTermBuildRole::SharedRoot { source, root } => {
                            let plan = plans
                                .get(*source)
                                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                            let object = plan
                                .exported()
                                .get(*root)
                                .and_then(|object| plan.objects().get(*object))
                                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
                            fragment_object_word(object, draft.core())
                        }
                    }?;
                    literal_roots.push(word);
                }
                let exported_root = initialize_term_build_nodes(
                    &mut draft,
                    &source,
                    plan,
                    existing_roots,
                    &literal_roots,
                    fragment_direct_end,
                    fragment_descriptor_end,
                    &faults,
                    &mut work,
                )
                .map_err(map_term_build_fragment_rejection)?;
                first_direct = first_direct
                    .checked_add(plan.direct_words)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                first_descriptor = first_descriptor
                    .checked_add(plan.cold_descriptors)
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                exported_roots.push(exported_root);
                imported_source_roots = Some(literal_roots);
                &plan.direct_starts
            }
            MultiFragmentOutputPlan::GetMapElements(plan) => {
                let imported_count = plan
                    .roots
                    .iter()
                    .filter(|root| matches!(root, GetMapElementsBuildRoot::Imported(_)))
                    .count();
                let mut imported_roots = Vec::new();
                imported_roots
                    .try_reserve_exact(imported_count)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                if !has_exact_capacity(&imported_roots, imported_count) {
                    return Err(FragmentHeapCopyRejection::Allocation);
                }

                for root in plan.roots.iter() {
                    let word = match root {
                        GetMapElementsBuildRoot::Resident { root_ordinal } => {
                            rewritten_existing_roots
                                .get(*root_ordinal)
                                .copied()
                                .ok_or(FragmentHeapCopyRejection::InvalidRoot)?
                        }
                        GetMapElementsBuildRoot::Imported(root) => {
                            persistent_map_pair_build_root_word(root, &plans, &draft)?
                        }
                    };
                    if matches!(root, GetMapElementsBuildRoot::Imported(_)) {
                        imported_roots.push(word);
                    }
                    exported_roots.push(word);
                }
                // Resident selections already belong to the retained base.
                // Only newly imported roots contribute binary heap charges.
                imported_source_roots = Some(imported_roots);
                &[]
            }
        };
        debug_assert_eq!(first_direct, descriptor.young_len);
        debug_assert_eq!(first_descriptor, descriptor.cold_len);
        if copy_faults.has_any_fault() {
            for index in descriptor.young_len..descriptor.young_capacity {
                write_relocated_direct_word(
                    &mut draft,
                    DirectSpace::Young,
                    index,
                    ObjectStorageWord::uninitialized(),
                    &RelocationFaultSelector::default(),
                )
                .map_err(map_fragment_relocation_rejection)?;
            }
        }
        initialize_multi_fragment_starts(
            &mut draft,
            &source,
            &plans,
            additional_starts,
            descriptor.young_capacity,
            descriptor.young_len,
            copy_faults,
        )?;

        if matches!(
            output_plan,
            MultiFragmentOutputPlan::ExportSelectedRoots { .. }
        ) {
            for plan in &plans {
                append_fragment_copy_roots(plan, &draft, &mut exported_roots, copy_faults)?;
            }
        }
        let exported_roots = finish_exact_box(exported_roots, output_root_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        draft
            .validate_before_publication(Some(descriptor))
            .map_err(|_| FragmentHeapCopyRejection::Destination)?;
        let candidate = draft.publish().map_err(map_fragment_relocation_rejection)?;
        let candidate_source =
            LiveB5Source::open(&candidate).map_err(map_fragment_relocation_rejection)?;
        candidate
            .publication_marker()
            .map_err(|_| FragmentHeapCopyRejection::Destination)?
            .validate_stopped_replacement_destination(destination_stamp, lease)
            .map_err(|rejection| {
                FragmentHeapCopyRejection::Admission(FragmentHeapCopyAdmissionRejection::Binding(
                    rejection,
                ))
            })?;
        // Existing descriptor edges keep their already-settled binary charge,
        // including literal objects whose coordinates were physically reused.
        let first_charged_descriptor = source.descriptor.cold_len;
        let selected_roots = match output_plan {
            MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } => plan
                .cohort_outputs
                .as_ref()
                .and_then(|outputs| outputs.words.as_deref())
                .unwrap_or(&exported_roots),
            _ => &exported_roots,
        };
        let reachability = trace_b5_reachability_charging_descriptor_suffix(
            &candidate_source,
            selected_roots,
            first_charged_descriptor,
        )
        .map_err(map_fragment_import_scan_rejection)?;
        for (plan_index, plan) in plans.iter().enumerate() {
            for (object_index, object) in plan.objects().iter().enumerate() {
                if object.reused.is_some() {
                    continue;
                }
                let unreferenced = match object.placement {
                    FragmentCopyPlacement::LocalPid { .. } | FragmentCopyPlacement::EmptyTuple => {
                        false
                    }
                    FragmentCopyPlacement::Direct { index, .. } => {
                        reachability.object_marks(DirectSpace::Young)[index] == 0
                    }
                    FragmentCopyPlacement::Cold { zero_based_slot } => {
                        reachability.descriptors[zero_based_slot] == 0
                    }
                    FragmentCopyPlacement::LiteralArea {
                        zero_based_slot, ..
                    } => reachability.descriptors[zero_based_slot] == 0,
                };
                if unreferenced && !plan.is_pruned_by_reuse(&fragments[plan_index], object_index)? {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                if let Some(slot) = object.binary_lease_slot
                    && reachability.descriptors.get(slot).copied() != Some(1)
                {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
            }
        }
        if let MultiFragmentOutputPlan::ImportedTermBuild { plan, .. } = output_plan {
            for placement in plan.node_placements.iter().copied() {
                let reachable = match placement {
                    TermBuildNodePlacement::EmptyTuple
                    | TermBuildNodePlacement::LocalPid { .. } => true,
                    TermBuildNodePlacement::Direct { offset, .. }
                    | TermBuildNodePlacement::Binary { offset, .. } => {
                        let index = fragment_direct_end
                            .checked_add(offset)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        reachability.object_marks(DirectSpace::Young).get(index) == Some(&1)
                    }
                    TermBuildNodePlacement::Cold { ordinal } => {
                        let index = fragment_descriptor_end
                            .checked_add(ordinal)
                            .ok_or(FragmentHeapCopyRejection::Capacity)?;
                        reachability.descriptors.get(index) == Some(&1)
                    }
                };
                if !reachable {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
            }
        }
        // Selected source roots can reuse destination coordinates, including
        // an old binary lease promoted by an earlier collection. Trace their
        // entire graph, but charge only the new descriptor suffix, as the
        // enclosing-result scan above does. The retained prefix is already
        // included in binary_vheap_base and must not be charged or rejected
        // again as a newly imported old-generation lease.
        let imported_binary_vheap = match imported_source_roots.as_deref() {
            Some(roots) if !roots.is_empty() => {
                trace_b5_reachability_charging_descriptor_suffix(
                    &candidate_source,
                    roots,
                    first_charged_descriptor,
                )
                .map_err(map_fragment_import_scan_rejection)?
                .binary_vheap
            }
            Some(_) => B5BinaryVHeapScan::default(),
            None => reachability.binary_vheap,
        };
        if imported_binary_vheap.old_words != 0 || imported_binary_vheap.old_leases != 0 {
            return Err(FragmentHeapCopyRejection::Destination);
        }
        let additional_binary_vheap = if matches!(
            output_plan,
            MultiFragmentOutputPlan::ImportedTermBuild { .. }
        ) {
            reachability.binary_vheap
        } else {
            imported_binary_vheap
        };
        let replacement_young_binary_words = binary_vheap_base
            .young_binary_words
            .checked_add(additional_binary_vheap.young_words)
            .ok_or(FragmentHeapCopyRejection::YoungBinaryVHeapAccountingOverflow)?;
        let replacement_old_binary_words = binary_vheap_base.old_binary_words;
        copy_faults.check(FragmentHeapCopyFaultPoint::AfterCandidateValidation)?;
        Ok((
            PreparedFragmentCopy::Replacement(PreparedFragmentHeapCopy {
                imported_allocation_words,
                candidate,
                existing_roots: rewritten_existing_roots,
                exported_roots,
                imported_binary_vheap,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement: source.retirement_plan(),
                placement: new_placement,
                match_lease_pins,
            }),
            finish_exact_box(root_counts, source_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
        ))
    }
}
