//! Term builds, term tails, writable appends and cons and tuple loans.

#![forbid(unsafe_code)]

use super::*;

impl RegionSetOwner {
    /// Install one destination-resolved direct term graph against this exact
    /// stopped owner.
    ///
    /// Semantic building and destination atom resolution have already
    /// completed. Every resident child now names a checked complete-inventory
    /// ordinal. Bounded cons construction first uses the audited nonmoving
    /// writer when vacant capacity suffices. Sealed tuple, immutable binary,
    /// match-context, fun, flat-map, pid and ordinary or magic reference graphs also append when their checked word and
    /// record tails fit. Other construction rewrites the complete root cohort
    /// and result into one replacement candidate,
    /// visible after its single stopped swap. A young capacity miss uses the
    /// same checked geometric reserve as bounded cons growth; fitting
    /// candidates retain their existing capacity. Immediate-only builds retain
    /// the owner.
    ///
    /// # Errors
    ///
    /// Returns the first domain, root, construction, capacity, allocation, or
    /// owner-storage rejection. No error publishes a replacement owner.
    #[doc(hidden)]
    pub fn install_prepared_term_build(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        mut plan: PreparedTermBuild,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        for (index, word) in existing_roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, word)
                .map_err(|rejection| RegionSetTermBuildRejection::Root { index, rejection })?;
        }

        let replacement_young_binary_words = binary_vheap_base
            .young_binary_words
            .checked_add(plan.young_binary_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let replacement_old_binary_words = binary_vheap_base.old_binary_words;

        if plan.direct_words == 0 && plan.cold_descriptors == 0 {
            let exported_root =
                resolve_immediate_term_build_value(&plan, plan.root, &existing_roots)?;
            let cohort_outputs = if let Some(mut outputs) = plan.cohort_outputs.take() {
                let mut words = outputs
                    .words
                    .take()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                for (slot, value) in words.iter_mut().zip(outputs.values.iter().copied()) {
                    *slot = resolve_immediate_term_build_value(&plan, value, &existing_roots)?;
                }
                Some(words)
            } else {
                None
            };
            return Ok(RegionSetTermBuildCommit {
                cohort_outputs,
                rewritten_existing_roots: None,
                exported_root,
                constructed_objects: 0,
                constructed_words: 0,
                allocation_words: 0,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement_incident: false,
            });
        }

        if plan.incoming_message_allocation.is_none() {
            if let Some(commit) =
                self.try_install_prepared_single_tuple(&existing_roots, &plan, binary_vheap_base)?
            {
                return Ok(commit);
            }

            if let Some(commit) = self.try_install_prepared_term_tail(
                lease,
                &existing_roots,
                &mut plan,
                binary_vheap_base,
            )? {
                return Ok(commit);
            }
        }

        // Ordinary result builders use the selected audited cons writer when
        // its complete plan fits vacant capacity. Capacity misses reuse the
        // existing complete-root growth transaction.
        if plan.incoming_message_allocation.is_none()
            && plan.cohort_outputs.is_none()
            && plan.nodes.len() <= 64
            && plan.cold_descriptors == 0
            && plan.young_binary_words == 0
            && plan
                .nodes
                .iter()
                .all(|node| matches!(node, TermBuildNode::Cons { .. }))
        {
            if let Some(commit) = self.try_install_prepared_cons_build(
                lease,
                &existing_roots,
                &plan,
                binary_vheap_base,
            )? {
                return Ok(commit);
            }
            // The complete admitted cohort also serves the existing moving
            // cons writer. Its growth leaves spare capacity for later builds.
            return self
                .install_prepared_cons_build_growing(
                    lease,
                    existing_roots,
                    &plan,
                    binary_vheap_base,
                )
                .map(|(commit, _work)| commit);
        }

        let prepared = self.prepare_term_build_candidate(
            lease,
            &existing_roots,
            plan,
            replacement_young_binary_words,
            replacement_old_binary_words,
        )?;
        let mut candidate = prepared.candidate;
        let retirement_incident = self.commit_stopped_replacement(
            &mut candidate,
            prepared.retirement,
            "a validated direct term build publishes one handle",
        );
        Ok(RegionSetTermBuildCommit {
            cohort_outputs: prepared.cohort_outputs,
            rewritten_existing_roots: Some(prepared.existing_roots),
            exported_root: prepared.exported_root,
            constructed_objects: prepared.constructed_objects,
            constructed_words: prepared.constructed_words,
            allocation_words: prepared.allocation_words,
            replacement_young_binary_words: prepared.replacement_young_binary_words,
            replacement_old_binary_words: prepared.replacement_old_binary_words,
            retirement_incident: retirement_incident.is_some(),
        })
    }

    /// Append one exact bit payload through the active-writable descriptor.
    ///
    /// The complete root inventory remains caller-owned on every rejection.
    /// Checked zero append returns the exact source without relocating or
    /// touching its epoch. A current writer prepares every fallible growth and
    /// replacement allocation first. A current backing publishes its new
    /// epoch-qualified window in a fitting vacant tail when it is unique or its
    /// copy-on-write replacement is prepared; otherwise the complete owner
    /// relocates before descriptor mutation. Existing windows retain their
    /// prior epoch and extent. Stale and pinned sources copy.
    #[doc(hidden)]
    pub fn install_active_writable_append(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        source_root_ordinal: usize,
        tail: OwnedBitstringBytes,
        mode: RegionSetWritableAppendMode,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetWritableAppendCommit, RegionSetWritableAppendFailure> {
        match self.install_active_writable_append_inner(
            lease,
            existing_roots,
            source_root_ordinal,
            tail,
            mode,
            binary_vheap_base,
            false,
        )? {
            Ok(commit) => Ok(commit),
            Err(_) => unreachable!("complete writable append never requests another inventory"),
        }
    }

    /// Try only the exact current writer's nonmoving B5 append transaction.
    /// Shared binary backing may use a prepared copy-on-write replacement
    /// without relocating the B5 roots. A capacity or qualification miss
    /// returns the unchanged local roots and tail.
    ///
    /// # Errors
    ///
    /// Returns a source, extent, allocation or publication rejection while
    /// retaining the original roots and payload.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "a miss retains exact roots and payload"
    )]
    pub fn try_install_nonmoving_active_writable_append(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        source_root_ordinal: usize,
        tail: OwnedBitstringBytes,
        mode: RegionSetWritableAppendMode,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        Result<RegionSetWritableAppendCommit, (Box<[ExecutionWord]>, OwnedBitstringBytes)>,
        RegionSetWritableAppendFailure,
    > {
        self.install_active_writable_append_inner(
            lease,
            existing_roots,
            source_root_ordinal,
            tail,
            mode,
            binary_vheap_base,
            true,
        )
    }

    /// Fill the suffix of one unpublished current active-writer result.
    ///
    /// The preceding append transaction already committed capacity, logical
    /// extent, and the new writer epoch. This method validates that exact
    /// result again, then performs only the allocation-free suffix copy while
    /// the process remains stopped. No other window is published before this
    /// finish returns.
    #[doc(hidden)]
    pub fn finish_active_writable_tail(
        &mut self,
        writer: ExecutionWord,
        tail_start: u64,
        tail: OwnedBitstringBytes,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        let (bit_len, descriptor) = self.active_writable_descriptor(writer)?;
        if tail_start.checked_add(tail.bit_len) != Some(bit_len) {
            return Err(RegionSetWritableTailFinishRejection::TailExtent);
        }
        descriptor
            .owner
            .finish_active_writable_tail(tail_start, &tail.bytes, tail.bit_len)
            .map_err(|_| RegionSetWritableTailFinishRejection::OwnerStorageInvariant)?;
        descriptor
            .validate()
            .map_err(|_| RegionSetWritableTailFinishRejection::OwnerStorageInvariant)
    }

    /// Retire one exact-capacity temporary writer as an ordinary binary.
    ///
    /// Fresh `bs_create_bin` uses active storage only while its unpublished
    /// suffix is filled. This terminal removes writer authority without
    /// retaining append growth slack, so the published result has the same
    /// lifecycle as an ordinary OTP bitstring.
    #[doc(hidden)]
    pub fn finalize_fresh_writable_binary(
        &mut self,
        writer: ExecutionWord,
    ) -> Result<(), RegionSetWritableTailFinishRejection> {
        let (_, descriptor) = self.active_writable_descriptor(writer)?;
        descriptor
            .finalize_fresh_ordinary()
            .map_err(|_| RegionSetWritableTailFinishRejection::OwnerStorageInvariant)
    }

    /// Import one Store-selected snapshot role and cons it onto an accumulator
    /// in one stopped RegionSet replacement.
    ///
    /// The map and accumulator ordinals name entries in the supplied complete
    /// root inventory. Ordering remains solely with the immutable Store. End
    /// and `has_more` are derived from that same borrowed Store before any
    /// owner edge is cloned or destination state changes. No Store, persistent
    /// root, execution word, or descriptor capability is returned.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the purpose transaction keeps inventory, roles, policy, and atom authority explicit"
    )]
    pub fn install_persistent_map_snapshot_step<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        checkpoint: RegionSetPersistentMapSnapshotCheckpoint,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetPersistentMapSnapshotStep, RegionSetPersistentMapPairFailure<ResolveError>>
    {
        self.install_persistent_map_snapshot_step_inner(
            lease,
            existing_roots,
            map_root_ordinal,
            accumulator_root_ordinal,
            checkpoint,
            direction,
            role,
            resolve_atom,
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::default(),
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn install_persistent_map_snapshot_step_with_fault<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        checkpoint: RegionSetPersistentMapSnapshotCheckpoint,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        fault: FragmentHeapCopyFaultPoint,
    ) -> Result<RegionSetPersistentMapSnapshotStep, RegionSetPersistentMapPairFailure<ResolveError>>
    {
        self.install_persistent_map_snapshot_step_inner(
            lease,
            existing_roots,
            map_root_ordinal,
            accumulator_root_ordinal,
            checkpoint,
            direction,
            role,
            resolve_atom,
            binary_vheap_base,
            OwnedTermImportBatchFaultSelector::selected(OwnedTermImportBatchFaultPoint::Copy(
                fault,
            )),
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(
        clippy::unnecessary_fold,
        reason = "every source must retire even after an earlier retirement incident"
    )]
    fn install_persistent_map_snapshot_step_inner<ResolveError>(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        checkpoint: RegionSetPersistentMapSnapshotCheckpoint,
        direction: RegionSetPersistentMapSnapshotDirection,
        role: RegionSetPersistentMapSnapshotRole,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        import_faults: OwnedTermImportBatchFaultSelector,
    ) -> Result<RegionSetPersistentMapSnapshotStep, RegionSetPersistentMapPairFailure<ResolveError>>
    {
        fn fail<ResolveError>(
            rejection: RegionSetPersistentMapPairRejection<ResolveError>,
        ) -> RegionSetPersistentMapPairFailure<ResolveError> {
            RegionSetPersistentMapPairFailure {
                rejection,
                retirement_incident: false,
            }
        }

        fn map_fragment_rejection<ResolveError>(
            rejection: RegionSetFragmentInstallRejection,
        ) -> RegionSetPersistentMapPairRejection<ResolveError> {
            match rejection {
                RegionSetFragmentInstallRejection::TermDomain(rejection) => {
                    RegionSetPersistentMapPairRejection::TermDomain(rejection)
                }
                RegionSetFragmentInstallRejection::Root { .. } => {
                    RegionSetPersistentMapPairRejection::OwnerStorageInvariant
                }
                RegionSetFragmentInstallRejection::AllocationFailure => {
                    RegionSetPersistentMapPairRejection::Allocation
                }
                RegionSetFragmentInstallRejection::Capacity
                | RegionSetFragmentInstallRejection::YoungBinaryVHeapAccountingOverflow => {
                    RegionSetPersistentMapPairRejection::Capacity
                }
                RegionSetFragmentInstallRejection::OwnerStorageInvariant => {
                    RegionSetPersistentMapPairRejection::OwnerStorageInvariant
                }
                RegionSetFragmentInstallRejection::DestinationVmMismatch
                | RegionSetFragmentInstallRejection::SourceVmMismatch
                | RegionSetFragmentInstallRejection::InvalidSource
                | RegionSetFragmentInstallRejection::PreparationPanicked
                | RegionSetFragmentInstallRejection::ExportedRootCountMismatch { .. } => {
                    RegionSetPersistentMapPairRejection::InvalidSource
                }
            }
        }

        let identity = self.root_scan_identity(lease).map_err(|rejection| {
            fail(RegionSetPersistentMapPairRejection::TermDomain(rejection))
        })?;
        for (index, word) in existing_roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, word)
                .map_err(|rejection| {
                    fail(RegionSetPersistentMapPairRejection::Root { index, rejection })
                })?;
        }
        if accumulator_root_ordinal >= existing_roots.len() {
            return Err(fail(RegionSetPersistentMapPairRejection::MapRoot));
        }
        let map_word = existing_roots
            .get(map_root_ordinal)
            .copied()
            .ok_or_else(|| fail(RegionSetPersistentMapPairRejection::MapRoot))?;
        let DecodedExecutionWord::External(map_reference) = map_word
            .decode()
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::MapRoot))?
        else {
            return Err(fail(RegionSetPersistentMapPairRejection::MapRoot));
        };
        if map_reference.kind() != ExternalKind::Boxed || map_reference.word_offset() != 0 {
            return Err(fail(RegionSetPersistentMapPairRejection::MapRoot));
        }
        let one_based_slot = NonZeroU32::new(map_reference.owner_slot())
            .ok_or_else(|| fail(RegionSetPersistentMapPairRejection::MapRoot))?;
        let descriptor_reference = self
            .descriptor_reference(one_based_slot)
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::MapRoot))?;
        let direction = match direction {
            RegionSetPersistentMapSnapshotDirection::Forward => {
                PersistentMapSnapshotDirection::Forward
            }
            RegionSetPersistentMapSnapshotDirection::Reverse => {
                PersistentMapSnapshotDirection::Reverse
            }
        };
        let role = match role {
            RegionSetPersistentMapSnapshotRole::Association => {
                PersistentMapSnapshotRole::Association
            }
            RegionSetPersistentMapSnapshotRole::Key => PersistentMapSnapshotRole::Key,
            RegionSetPersistentMapSnapshotRole::Value => PersistentMapSnapshotRole::Value,
        };
        let selection = self
            .project_hamt_descriptor(descriptor_reference)
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::MapRoot))?
            .store
            .prepare_representation_snapshot_import(checkpoint.inner, direction, role)
            .map_err(|rejection| {
                fail(match rejection {
                    PersistentMapRejection::Storage { .. } => {
                        RegionSetPersistentMapPairRejection::Allocation
                    }
                    PersistentMapRejection::CounterOverflow => {
                        RegionSetPersistentMapPairRejection::Capacity
                    }
                    _ => RegionSetPersistentMapPairRejection::InvalidSource,
                })
            })?;
        let (import, next_checkpoint, has_more) = match selection {
            PersistentMapSnapshotSelection::End { .. } => {
                return Ok(RegionSetPersistentMapSnapshotStep::End);
            }
            PersistentMapSnapshotSelection::Selected {
                import,
                next_checkpoint,
                has_more,
            } => (import, next_checkpoint, has_more),
        };
        let selected_root_count = match &import {
            PersistentMapSnapshotImport::Association { .. } => 2,
            PersistentMapSnapshotImport::Key(_) | PersistentMapSnapshotImport::Value(_) => 1,
        };

        let mut fragment_terms = Vec::new();
        fragment_terms
            .try_reserve_exact(selected_root_count)
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        if !has_exact_capacity(&fragment_terms, selected_root_count) {
            return Err(fail(RegionSetPersistentMapPairRejection::Allocation));
        }
        let mut nested_edges = Vec::<PersistentNestedStoreEdge>::new();
        nested_edges
            .try_reserve_exact(selected_root_count)
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        if !has_exact_capacity(&nested_edges, selected_root_count) {
            return Err(fail(RegionSetPersistentMapPairRejection::Allocation));
        }
        let prepare_root = |root: PersistentMapPairRoot,
                            fragment_terms: &mut Vec<OwnedTerm>,
                            nested_edges: &mut Vec<PersistentNestedStoreEdge>,
                            resolve_atom: &mut dyn AtomResolver<Error = ResolveError>|
         -> Result<
            PendingPersistentMapPairRoot,
            RegionSetPersistentMapPairFailure<ResolveError>,
        > {
            match root {
                PersistentMapPairRoot::Inline(immediate) => {
                    let word = if let Some(value) = immediate.as_small() {
                        ExecutionWord::small(value)
                            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Capacity))?
                    } else if let Some(atom) = immediate.as_atom() {
                        let resolved = resolve_atom.resolve(atom.clone()).map_err(|rejection| {
                            fail(RegionSetPersistentMapPairRejection::AtomResolution(
                                rejection,
                            ))
                        })?;
                        if resolved.atom() != atom
                            || resolved.generation() != 0
                            || resolved.reserved() != 0
                        {
                            return Err(fail(RegionSetPersistentMapPairRejection::AtomIdentity));
                        }
                        ExecutionWord::atom(resolved.index())
                            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Capacity))?
                    } else if immediate.is_nil() {
                        ExecutionWord::nil()
                    } else {
                        return Err(fail(RegionSetPersistentMapPairRejection::InvalidSource));
                    };
                    Ok(PendingPersistentMapPairRoot::Inline(word))
                }
                PersistentMapPairRoot::Fragment(root) => {
                    let ordinal = fragment_terms.len();
                    fragment_terms.push(OwnedTerm::from_persistent_map_pair_fragment(root));
                    Ok(PendingPersistentMapPairRoot::Fragment(ordinal))
                }
                PersistentMapPairRoot::NestedMap(edge) => {
                    let ordinal = nested_edges
                        .iter()
                        .position(|candidate| candidate.same_store(&edge))
                        .unwrap_or_else(|| {
                            let ordinal = nested_edges.len();
                            nested_edges.push(edge);
                            ordinal
                        });
                    Ok(PendingPersistentMapPairRoot::NestedStore(ordinal))
                }
            }
        };
        let pending_role = match import {
            PersistentMapSnapshotImport::Association { key, value } => {
                PendingPersistentMapSnapshotRole::Association {
                    key: prepare_root(
                        key,
                        &mut fragment_terms,
                        &mut nested_edges,
                        &mut resolve_atom,
                    )?,
                    value: prepare_root(
                        value,
                        &mut fragment_terms,
                        &mut nested_edges,
                        &mut resolve_atom,
                    )?,
                }
            }
            PersistentMapSnapshotImport::Key(root) | PersistentMapSnapshotImport::Value(root) => {
                PendingPersistentMapSnapshotRole::Root(prepare_root(
                    root,
                    &mut fragment_terms,
                    &mut nested_edges,
                    &mut resolve_atom,
                )?)
            }
        };

        let (fragment_roles, shared_sources) = if fragment_terms.is_empty() {
            (
                Vec::<PreparedOwnedTermImportRole>::new().into_boxed_slice(),
                Vec::<PreparedSharedOwnedTermImport>::new().into_boxed_slice(),
            )
        } else {
            OwnedTerm::prepare_same_vm_process_import_batch(
                fragment_terms,
                |_| -> Result<AtomIndex, core::convert::Infallible> {
                    unreachable!("persistent pair Fragment roles contain no portable atoms")
                },
            )
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::InvalidSource))?
            .into_import_parts()
        };
        let finish_root = |root: PendingPersistentMapPairRoot| -> Result<
            PersistentMapPairBuildRoot,
            RegionSetPersistentMapPairFailure<ResolveError>,
        > {
            match root {
                PendingPersistentMapPairRoot::Inline(word) => {
                    Ok(PersistentMapPairBuildRoot::Inline(word))
                }
                PendingPersistentMapPairRoot::Fragment(ordinal) => {
                    match fragment_roles.get(ordinal) {
                        Some(PreparedOwnedTermImportRole::SharedRoot { source, root }) => {
                            Ok(PersistentMapPairBuildRoot::Fragment {
                                source: *source,
                                root: *root,
                            })
                        }
                        _ => Err(fail(RegionSetPersistentMapPairRejection::InvalidSource)),
                    }
                }
                PendingPersistentMapPairRoot::NestedStore(descriptor) => {
                    Ok(PersistentMapPairBuildRoot::NestedStore { descriptor })
                }
            }
        };
        let build_role = match pending_role {
            PendingPersistentMapSnapshotRole::Association { key, value } => {
                PersistentMapSnapshotBuildRole::Association {
                    key: finish_root(key)?,
                    value: finish_root(value)?,
                }
            }
            PendingPersistentMapSnapshotRole::Root(root) => {
                PersistentMapSnapshotBuildRole::Root(finish_root(root)?)
            }
        };
        // An inline key or value and the existing accumulator need only one
        // direct cons. The published owner already contains every input root;
        // a reserved young tail lets this step publish without relocating the
        // complete B5 and rewriting unrelated roots for every association.
        // Fault tests retain the full replacement route so their selected
        // precommit and retirement points stay observable.
        let append_allowed = {
            #[cfg(test)]
            {
                import_faults.selected.is_none()
            }
            #[cfg(not(test))]
            {
                true
            }
        };
        if append_allowed
            && let PersistentMapSnapshotBuildRole::Root(PersistentMapPairBuildRoot::Inline(item)) =
                &build_role
            && let Some(commit) = self.try_append_rooted_snapshot_cons(
                &existing_roots,
                accumulator_root_ordinal,
                *item,
                binary_vheap_base,
            )
        {
            return Ok(RegionSetPersistentMapSnapshotStep::Advanced {
                commit,
                next_checkpoint: RegionSetPersistentMapSnapshotCheckpoint {
                    inner: next_checkpoint,
                },
                has_more,
            });
        }
        let nested_count = nested_edges.len();
        let mut nested_stores = Vec::new();
        nested_stores
            .try_reserve_exact(nested_count)
            .map_err(|_| fail(RegionSetPersistentMapPairRejection::Allocation))?;
        if !has_exact_capacity(&nested_stores, nested_count) {
            return Err(fail(RegionSetPersistentMapPairRejection::Allocation));
        }
        for edge in nested_edges {
            nested_stores.push(Some(
                HamtDescriptor::fresh(edge.into_map_pair_store())
                    .map_err(|_| fail(RegionSetPersistentMapPairRejection::InvalidSource))?,
            ));
        }

        let mut transits = Vec::new();
        if transits.try_reserve_exact(shared_sources.len()).is_err()
            || !has_exact_capacity(&transits, shared_sources.len())
        {
            let retirement_incident = shared_sources
                .into_vec()
                .into_iter()
                .fold(false, |incident, source| {
                    source.retire_contained() || incident
                });
            return Err(RegionSetPersistentMapPairFailure {
                rejection: RegionSetPersistentMapPairRejection::Allocation,
                retirement_incident,
            });
        }
        let mut remaining = shared_sources.into_vec().into_iter();
        while let Some(source) = remaining.next() {
            let (_, binding) = match self.begin_fragment_heap_copy(lease) {
                Ok(pair) => pair,
                Err(rejection) => {
                    let terminal = source.reject_heap_copy_destination(rejection);
                    #[allow(
                        clippy::unnecessary_fold,
                        reason = "every rejected source must retire even after an earlier retirement panic"
                    )]
                    let retirement_incident = remaining.fold(false, |incident, source| {
                        source
                            .reject_heap_copy_destination(rejection)
                            .retirement_panicked
                            || incident
                    });
                    return Err(RegionSetPersistentMapPairFailure {
                        rejection: RegionSetPersistentMapPairRejection::TermDomain(rejection),
                        retirement_incident: terminal.retirement_panicked || retirement_incident,
                    });
                }
            };
            transits.push(source.into_import_heap_copy_transit(binding));
        }

        let handle = self
            .handle
            .take()
            .expect("a stopped ProcessHeap retains its sole RegionSet owner");
        let owner = Self {
            handle: Some(handle),
        };
        let (constructed_objects, constructed_words) = match &build_role {
            PersistentMapSnapshotBuildRole::Association { .. } => (2, 5),
            PersistentMapSnapshotBuildRole::Root(_) => (1, 2),
        };
        let output_plan =
            MultiFragmentOutputPlan::PersistentMapSnapshot(PersistentMapSnapshotBuildPlan {
                role: build_role,
                nested_stores,
                accumulator_root_ordinal,
            });
        match owner.install_multi_fragment_copy_with_output(
            lease,
            existing_roots,
            transits,
            output_plan,
            binary_vheap_base,
            &import_faults,
        ) {
            Ok(mut success) => {
                self.handle = success.owner.handle.take();
                let exported_root = *success
                    .exported_roots
                    .first()
                    .expect("one snapshot step publishes one result");
                Ok(RegionSetPersistentMapSnapshotStep::Advanced {
                    commit: RegionSetTermBuildCommit {
                        cohort_outputs: None,
                        rewritten_existing_roots: Some(success.existing_roots),
                        exported_root,
                        constructed_objects,
                        constructed_words,
                        allocation_words: constructed_words,
                        replacement_young_binary_words: success.replacement_young_binary_words,
                        replacement_old_binary_words: success.replacement_old_binary_words,
                        retirement_incident: success.retirement_incident.is_some(),
                    },
                    next_checkpoint: RegionSetPersistentMapSnapshotCheckpoint {
                        inner: next_checkpoint,
                    },
                    has_more,
                })
            }
            Err(mut failure) => {
                self.handle = failure.owner.handle.take();
                Err(RegionSetPersistentMapPairFailure {
                    rejection: map_fragment_rejection(map_fragment_install_rejection(
                        failure.rejection,
                    )),
                    retirement_incident: failure.retirement_incident.is_some(),
                })
            }
        }
    }

    /// Append one original cons under a nonmoving lexical source loan.
    ///
    /// # Errors
    /// Rejects malformed register sources, callback refusal, stale publication,
    /// or invalid final roots before any write. A capacity miss changes nothing.
    ///
    /// # Panics
    /// Panics if the exclusively borrowed owner changes after its complete
    /// nonmoving append extent was qualified.
    #[doc(hidden)]
    pub fn try_rooted_cons_build<E>(
        &mut self,
        lease: &SchedulerTermLease,
        base: RegionSetFragmentInstallVHeapBase,
        prepare: impl FnOnce(&mut RegionSetConsBuildLoan<'_>) -> Result<[ExecutionWord; 2], E>,
    ) -> Result<Result<Option<RegionSetTermBuildCommit>, E>, RegionSetTermBuildRejection> {
        let words = {
            let mut loan = RegionSetConsBuildLoan {
                owner: self,
                lease,
                source: None,
            };
            let words = match prepare(&mut loan) {
                Ok(words) => words,
                Err(error) => return Ok(Err(error)),
            };
            let identity = self
                .root_scan_identity(lease)
                .map_err(RegionSetTermBuildRejection::TermDomain)?;
            let mut admission = RegionSetRootAdmissionView {
                owner: self,
                source: loan.source,
            };
            for (index, word) in words.iter().copied().enumerate() {
                if word == ExecutionWord::non_value() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                admission
                    .admit(&identity, word)
                    .map_err(|rejection| RegionSetTermBuildRejection::Root { index, rejection })?;
            }
            if admission.source.is_none() {
                admission.source = Some(
                    LiveB5Source::open_region_set_detach(self)
                        .map_err(map_term_build_relocation_rejection)?,
                );
            }
            if !Self::has_cons_build_capacity(
                admission.source.as_ref().expect("capacity source is open"),
                2,
            )? {
                return Ok(Ok(None));
            }
            words
        };
        Ok(Ok(Some(
            self.try_append_rooted_snapshot_cons(&[words[1]], 0, words[0], base)
                .expect("the original cons extent was qualified before publication"),
        )))
    }

    /// Append one validated scalar overlay prefix under a single complete
    /// inventory admission. Every key and destination slot is checked before
    /// the first cons; the audited single-cons writer then has no retry edge.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn install_scalar_overlay_snapshot_batch(
        &mut self,
        lease: &SchedulerTermLease,
        mut existing_roots: Box<[ExecutionWord]>,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        batch: PreparedResidentScalarOverlaySnapshotBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<Option<RegionSetScalarOverlaySnapshotBatchCommit>, RegionSetTermBuildRejection>
    {
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        for (index, word) in existing_roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, word)
                .map_err(|rejection| RegionSetTermBuildRejection::Root { index, rejection })?;
        }
        let map = *existing_roots
            .get(map_root_ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let accumulator = *existing_roots
            .get(accumulator_root_ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        if map_root_ordinal == accumulator_root_ordinal
            || batch.source_role != 0
            || batch.needs.is_empty()
            || batch.position >= batch.pair_count
            || batch.needs.len() > 64
            || batch.needs.len() > batch.pair_count - batch.position
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        self.with_term_ref(lease, accumulator, |_| ())
            .map_err(RegionSetTermBuildRejection::ExistingValue)?;
        let mut heads = Vec::new();
        heads
            .try_reserve_exact(batch.needs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let mut open_source = None;
        for need in &batch.needs {
            if need.source_role() != batch.source_role {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let mut head = ExecutionWord::nil();
            self.fulfill_map_update_resident_semantic_root_with_identity(
                &identity,
                map,
                batch.source_role,
                need,
                &mut head,
                &mut open_source,
            )
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            match head.decode_public() {
                Ok(
                    DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::Nil,
                ) => heads.push(head),
                Ok(DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_)) => break,
                Ok(DecodedExecutionWord::NonValue) | Err(_) => {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
            }
        }
        if heads.is_empty() {
            return Ok(None);
        }
        let count = heads.len();
        let words = count
            .checked_mul(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let descriptor = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?
            .descriptor;
        let needed = descriptor
            .young_len
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let mut grew = false;
        let mut retirement_incident = false;
        if needed > descriptor.young_capacity {
            let minimum = needed
                .max(descriptor.young_capacity.saturating_add(1))
                .max(64);
            let capacity = minimum
                .checked_next_power_of_two()
                .filter(|capacity| {
                    u64::try_from(*capacity).is_ok_and(|n| n <= MAX_PROCESS_HEAP_WORDS)
                })
                .unwrap_or(needed);
            if capacity <= descriptor.young_capacity {
                return Err(RegionSetTermBuildRejection::Capacity);
            }
            let owner = Self {
                handle: self.handle.take(),
            };
            let mut grown = match owner.grow_stopped_inner(
                Some(lease),
                existing_roots,
                B5Growth {
                    young_capacity: capacity,
                    old_capacity: descriptor.old_capacity,
                    cold_capacity: descriptor.cold_capacity,
                },
                RelocationFaultSelector::default(),
            ) {
                Ok(grown) => grown,
                Err(mut failure) => {
                    self.handle = failure.owner.handle.take();
                    return Err(map_term_build_relocation_rejection(failure.rejection));
                }
            };
            self.handle = grown.owner.handle.take();
            retirement_incident = grown.retirement_incident.is_some();
            existing_roots = grown.roots;
            grew = true;
        }
        // The growth has already committed, so all remaining checks are
        // representation invariants. Prove every planned cell before writing.
        let source = LiveB5Source::open_region_set_detach(self)
            .expect("a published snapshot owner remains projectable after growth");
        let descriptor = source.descriptor;
        assert!(descriptor.young_capacity >= descriptor.young_len + words);
        for offset in 0..count {
            let index = descriptor.young_len + offset * 2;
            assert_eq!(
                source.start(DirectSpace::Young, index).unwrap(),
                DirectStartShape::Vacant
            );
            assert_eq!(
                source.start(DirectSpace::Young, index + 1).unwrap(),
                DirectStartShape::Vacant
            );
            let pointer =
                destination_direct_pointer(source.base, &source.direct, DirectSpace::Young, index)
                    .expect("reserved snapshot cons pointer belongs to the live owner");
            ExecutionWord::direct(pointer, DirectKind::Cons)
                .expect("reserved snapshot cons pointer remains encodable");
        }
        drop(source);
        let mut last = None;
        for head in heads {
            let commit = self
                .try_append_rooted_snapshot_cons(
                    &existing_roots,
                    accumulator_root_ordinal,
                    head,
                    binary_vheap_base,
                )
                .expect("prevalidated batch cells cannot refuse a scalar cons");
            existing_roots[accumulator_root_ordinal] = commit.exported_root;
            last = Some(commit);
        }
        let mut commit = last.expect("a selected snapshot prefix contains a cons");
        commit.constructed_objects = count;
        commit.constructed_words = words;
        commit.allocation_words = words;
        commit.retirement_incident = retirement_incident;
        if grew {
            commit.rewritten_existing_roots = Some(existing_roots);
        }
        Ok(Some(RegionSetScalarOverlaySnapshotBatchCommit {
            commit,
            associations: count,
            has_more: batch.position + count < batch.pair_count,
        }))
    }

    /// Append fitting cons, tuple, flat-map, native-record, binary, context,
    /// fun and identity graphs.
    pub(super) fn try_install_prepared_term_tail(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        plan: &mut PreparedTermBuild,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<Option<RegionSetTermBuildCommit>, RegionSetTermBuildRejection> {
        if !Self::term_tail_plan_supported(roots, plan) {
            return Ok(None);
        }
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?;
        let stage = Self::prepare_term_tail_in_source(
            lease,
            roots,
            plan,
            binary_base,
            &source,
            None,
            None,
        )?;
        drop(source);
        Ok(stage.map(|stage| self.finish_prepared_term_tail_stage(plan, binary_base, stage)))
    }

    pub(super) fn finish_prepared_term_tail_stage(
        &mut self,
        plan: &mut PreparedTermBuild,
        binary_base: RegionSetFragmentInstallVHeapBase,
        stage: PreparedTermBuildTailStage,
    ) -> RegionSetTermBuildCommit {
        let PreparedTermBuildTailStage {
            placement,
            base,
            allocation,
            direct,
            descriptor,
            young_end,
            cold_end,
            words,
            mut records,
            pending_magic,
            exported_root,
            replacement_young_binary_words,
        } = stage;
        // Each hole was checked against one distinct Magic node and its exact
        // ordinal above. All allocations, projections and arithmetic are done.
        // This move-only fill and the audited commit cannot refuse or replay.
        for (ordinal, node_index) in pending_magic {
            let record = records
                .get_mut(ordinal)
                .expect("every pending magic record has its checked ordinal");
            assert!(
                record.1.is_none(),
                "only a checked magic record remains unfilled"
            );
            let TermBuildNode::MagicRef { descriptor } = &mut plan.nodes[node_index] else {
                unreachable!("a prepared magic node retains its sealed kind");
            };
            record.1 =
                Some(PreparedTermBuildTailRecord::Resident(
                    ResidentDescriptorInput::MagicRef(descriptor.take().expect(
                        "a checked magic node retains its payload until the final handoff",
                    )),
                ));
        }
        self.commit_prepared_term_tail(PreparedTermBuildTail {
            placement,
            base,
            allocation,
            direct,
            descriptor,
            young_end,
            cold_end,
            words,
            starts: PreparedTermTailStarts::Borrowed(&plan.direct_starts),
            records,
        });
        let cohort_outputs = plan.cohort_outputs.take().and_then(|outputs| outputs.words);
        RegionSetTermBuildCommit {
            cohort_outputs,
            rewritten_existing_roots: None,
            exported_root,
            constructed_objects: plan.nodes.len(),
            constructed_words: plan.direct_words,
            allocation_words: plan.allocation_words,
            replacement_young_binary_words,
            replacement_old_binary_words: binary_base.old_binary_words,
            retirement_incident: false,
        }
    }

    fn term_tail_plan_supported(roots: &[ExecutionWord], plan: &PreparedTermBuild) -> bool {
        !(plan.active_writable_alias.is_some()
            || !plan.nodes.iter().all(|node| {
                matches!(
                    node,
                    TermBuildNode::Cons { .. }
                        | TermBuildNode::Binary { .. }
                        | TermBuildNode::BinaryView { .. }
                        | TermBuildNode::MatchContext { .. }
                        | TermBuildNode::Tuple { .. }
                        | TermBuildNode::Fun { .. }
                        | TermBuildNode::FlatMap { .. }
                        | TermBuildNode::NativeRecord { .. }
                        | TermBuildNode::Pid { .. }
                        | TermBuildNode::Ref { .. }
                        | TermBuildNode::Resource { .. }
                        | TermBuildNode::MagicRef { .. }
                        | TermBuildNode::BigInt { .. }
                        | TermBuildNode::Float { .. }
                )
            })
            || plan.nodes.iter().any(|node| {
                matches!(
                    node, TermBuildNode::Binary {
                        payload: Some(TermBuildBinaryPayload::Leased(descriptor)), ..
                    } if descriptor.writable_active
                        && !(roots.is_empty() && plan.nodes.len() == 1
                            && descriptor.writable_epoch == 1
                            && matches!(node, TermBuildNode::Binary {
                                kind, bit_start: 0, bit_len, ..
                            } if descriptor.owner.accessible_bit_len() == Some(*bit_len)
                                && *kind == if bit_len.is_multiple_of(8) {
                                    ObjectKind::Binary
                                } else {
                                    ObjectKind::BitBinary
                                }))
                )
            }))
    }

    pub(super) fn prepare_term_tail_in_source(
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        plan: &mut PreparedTermBuild,
        binary_base: RegionSetFragmentInstallVHeapBase,
        source: &LiveB5Source<'_>,
        qualified: Option<&QualifiedBinaryMatchSource<'_, '_>>,
        imported: Option<(&[ExecutionWord], usize, usize, &[DescriptorRecordPlan])>,
    ) -> Result<Option<PreparedTermBuildTailStage>, RegionSetTermBuildRejection> {
        let mut descriptor = source.descriptor;
        let imported_roots = if let Some((roots, first_direct, first_descriptor, _)) = imported {
            // These coordinates name staged inputs, not published current roots.
            descriptor.young_len = first_direct;
            descriptor.cold_len = first_descriptor;
            roots
        } else {
            &[]
        };
        let young_end = descriptor
            .young_len
            .checked_add(plan.direct_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let cold_end = descriptor
            .cold_len
            .checked_add(plan.cold_descriptors)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if young_end > descriptor.young_capacity || cold_end > descriptor.cold_capacity {
            return Ok(None);
        }
        let has_imported_records = imported.is_some_and(|(_, _, _, records)| !records.is_empty());
        let record_end = if plan.cold_descriptors == 0 && !has_imported_records {
            // Preserve the exact extent when neither side appends typed
            // records. A header-only owner's virtual direct layout is larger
            // than its allocation; no record pointer is needed for this tail.
            source.allocation.size()
        } else {
            let source_record_end = if source.descriptor.cold_len == 0 {
                source.direct.through_cold_slots.size()
            } else {
                let last = source
                    .record_pointer(source.descriptor.cold_len - 1)
                    .map_err(map_term_build_relocation_rejection)?
                    .1;
                last.offset
                    .checked_add(last.kind.layout().size())
                    .ok_or(RegionSetTermBuildRejection::Capacity)?
                    .max(source.direct.through_cold_slots.size())
            };
            if let Some((_, _, _, imported_records)) = imported {
                imported_records
                    .last()
                    .map(|record| {
                        record
                            .offset
                            .checked_add(record.kind.layout().size())
                            .ok_or(RegionSetTermBuildRejection::Capacity)
                    })
                    .transpose()?
                    .unwrap_or(source_record_end)
            } else {
                source_record_end
            }
        };
        let mut layout = Layout::from_size_align(record_end, source.allocation.align())
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let initial_layout = layout;
        let mut record_count = 0;
        for node in &plan.nodes {
            let kind = match node {
                TermBuildNode::Binary {
                    payload: Some(TermBuildBinaryPayload::Leased(_)),
                    ..
                } => Some(DescriptorRecordKind::ResidentBinaryLease),
                TermBuildNode::MatchContext { .. } => {
                    Some(DescriptorRecordKind::ResidentMatchContext)
                }
                TermBuildNode::Fun { .. } => Some(DescriptorRecordKind::ResidentFun),
                TermBuildNode::FlatMap { .. } => Some(DescriptorRecordKind::ResidentFlatMap),
                TermBuildNode::NativeRecord { .. } => {
                    Some(DescriptorRecordKind::ResidentNativeRecord)
                }
                TermBuildNode::Pid { .. } => Some(DescriptorRecordKind::ResidentPid),
                TermBuildNode::Ref { .. } => Some(DescriptorRecordKind::ResidentRef),
                TermBuildNode::Resource { .. } => Some(DescriptorRecordKind::ResidentResource),
                TermBuildNode::MagicRef { .. } => Some(DescriptorRecordKind::ResidentMagicRef),
                TermBuildNode::BigInt { .. } => Some(DescriptorRecordKind::ResidentBigInt),
                TermBuildNode::Float { .. } => Some(DescriptorRecordKind::ResidentFloat),
                TermBuildNode::Cons { .. }
                | TermBuildNode::Tuple { .. }
                | TermBuildNode::BinaryView { .. }
                | TermBuildNode::Binary {
                    payload: Some(TermBuildBinaryPayload::Inline(_)),
                    ..
                } => None,
                _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
            };
            if let Some(kind) = kind {
                if source.allocation.align() < kind.layout().align() {
                    return Ok(None);
                }
                let (next, _) = layout
                    .extend(kind.layout())
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                layout = next;
                record_count += 1;
            }
        }
        if layout.pad_to_align().size() > source.allocation.size() {
            return Ok(None);
        }
        if record_count != plan.cold_descriptors || plan.direct_starts.len() != plan.direct_words {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        // PreparedTermBuild seals the complete reachable node graph, binary
        // extents, placements and packed start shapes before root admission.
        // Restricting this append to the admitted nodes keeps that
        // proof intact. The exact starts length checked above and the vacant
        // source extent checked below bound every physical word/start write;
        // each typed record and locator is separately checked before commit.
        for index in descriptor.young_len..young_end {
            if source
                .start(DirectSpace::Young, index)
                .map_err(map_term_build_relocation_rejection)?
                != DirectStartShape::Vacant
                || !matches!(
                    source
                        .word(DirectSpace::Young, index)
                        .map_err(map_term_build_relocation_rejection)?
                        .decode_control(),
                    Ok(ObjectStorageControl::Uninitialized)
                )
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        // No capacity miss can occur after this point. Reuse the candidate's
        // exact VM admission before cloning scalar identity records or moving
        // a magic descriptor into its final resident record.
        retain_term_build_identities(source, lease, &mut plan.nodes)?;
        let mut words = BuildVec::new_in(capture_allocator());
        words
            .try_reserve_exact(plan.direct_words)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let mut records = BuildVec::new_in(capture_allocator());
        records
            .try_reserve_exact(plan.cold_descriptors)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let magic_count = plan
            .nodes
            .iter()
            .filter(|node| matches!(node, TermBuildNode::MagicRef { .. }))
            .count();
        let mut pending_magic = BuildVec::new_in(capture_allocator());
        pending_magic
            .try_reserve_exact(magic_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        // The complete layout fits before payload preparation starts. Rebuild
        // each checked coordinate directly in the final staged record instead
        // of allocating a second vector for the same kinds and offsets.
        let mut record_layout = initial_layout;
        let mut work = B5RelocationWork::default();
        for (node_index, node) in plan.nodes.iter().enumerate() {
            let placement = plan
                .node_placements
                .get(node_index)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let record = match node {
                TermBuildNode::Float { bits } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    Some(ResidentDescriptorInput::Float(
                        ResidentFloatDescriptor::new(f64::from_bits(*bits))
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    ))
                }
                TermBuildNode::BigInt { sign, limbs } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let mut copied_limbs = Vec::new();
                    copied_limbs
                        .try_reserve_exact(limbs.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    if !has_exact_capacity(&copied_limbs, limbs.len()) {
                        return Err(RegionSetTermBuildRejection::Allocation);
                    }
                    copied_limbs.extend_from_slice(limbs);
                    Some(ResidentDescriptorInput::BigInt(
                        ResidentBigIntDescriptor::new(
                            *sign,
                            finish_exact_box(copied_limbs, limbs.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                        )
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    ))
                }
                TermBuildNode::BinaryView {
                    expected,
                    source: value,
                    kind,
                    bit_start,
                    bit_len,
                } => {
                    let TermBuildNodePlacement::Direct { offset, .. } = *placement else {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    };
                    if offset != words.len() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    words.extend(term_build_binary_view_words_with_loan(
                        source, plan, roots, *value, expected, *kind, *bit_start, *bit_len,
                        &mut work, qualified,
                    )?);
                    None
                }
                TermBuildNode::Binary {
                    kind,
                    bit_start,
                    bit_len,
                    payload,
                } => {
                    let TermBuildNodePlacement::Binary {
                        offset,
                        lease_ordinal,
                    } = *placement
                    else {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    };
                    if offset != words.len() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    match payload
                        .as_ref()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    {
                        TermBuildBinaryPayload::Leased(binary) => {
                            if lease_ordinal != Some(records.len()) {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                            }
                            binary
                                .validate()
                                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                            let slot = descriptor
                                .cold_len
                                .checked_add(records.len())
                                .and_then(|index| index.checked_add(1))
                                .and_then(|index| u32::try_from(index).ok())
                                .ok_or(RegionSetTermBuildRejection::Capacity)?;
                            let reference = ExecutionWord::external(ExternalKind::Boxed, slot, 0)
                                .map_err(|_| {
                                RegionSetTermBuildRejection::OwnerStorageInvariant
                            })?;
                            let active_epoch = if binary.writable_active {
                                binary.writable_epoch
                            } else {
                                0
                            };
                            words.push(
                                ObjectStorageWord::header(
                                    *kind,
                                    if active_epoch == 0 { 5 } else { 6 },
                                )
                                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                            );
                            words.push(ObjectStorageWord::from_raw(if active_epoch == 0 {
                                BINARY_WINDOW_LEASED
                            } else {
                                BINARY_WINDOW_ACTIVE_WRITABLE
                            }));
                            words.push(ObjectStorageWord::from_raw(*bit_len));
                            words.push(ObjectStorageWord::from_raw(*bit_start));
                            if active_epoch != 0 {
                                words.push(ObjectStorageWord::from_raw(active_epoch));
                            }
                            words.push(ObjectStorageWord::execution(reference));
                            words.push(ObjectStorageWord::from_raw(
                                DescriptorSlotGeneration::INITIAL.get(),
                            ));
                            Some(ResidentDescriptorInput::BinaryLease(
                                ResidentBinaryLeaseDescriptor {
                                    owner: binary.owner.clone_exact(),
                                    writable_epoch: binary.writable_epoch,
                                    generation: binary.generation,
                                    writable_active: binary.writable_active,
                                },
                            ))
                        }
                        TermBuildBinaryPayload::Inline(binary) => {
                            if lease_ordinal.is_some() || *bit_start != 0 {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                            }
                            let count = binary.bytes.len().div_ceil(BEAM_WORD_BYTES);
                            words.extend([
                                ObjectStorageWord::header(
                                    *kind,
                                    u64::try_from(count + 2)
                                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                                )
                                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                                ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE),
                                ObjectStorageWord::from_raw(*bit_len),
                            ]);
                            for chunk in binary.bytes.chunks(BEAM_WORD_BYTES) {
                                let mut bytes = [0; BEAM_WORD_BYTES];
                                bytes[..chunk.len()].copy_from_slice(chunk);
                                words.push(ObjectStorageWord::from_raw(u64::from_be_bytes(bytes)));
                            }
                            None
                        }
                    }
                }
                TermBuildNode::MagicRef { descriptor: magic } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let magic = magic
                        .as_ref()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    magic
                        .get()
                        .validate_marker(source.marker())
                        .map_err(|_| RegionSetTermBuildRejection::RefIdentity)?;
                    pending_magic.push((records.len(), node_index));
                    None
                }
                TermBuildNode::Pid { identity } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    Some(ResidentDescriptorInput::Pid(ResidentPidDescriptor {
                        identity: identity.clone(),
                    }))
                }
                TermBuildNode::Ref { identity } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    Some(ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                        identity: identity.clone(),
                    }))
                }
                TermBuildNode::Resource {
                    descriptor: resource,
                } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let resource = resource
                        .as_ref()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    // Keep the plan's guarded original for any later refusal.
                    // The staged clone carries the same ResourceRef allocation
                    // and is itself contained until the canonical writer owns it.
                    Some(ResidentDescriptorInput::Resource(
                        ContainedResourceDescriptor::new(resource.get().resource.clone()),
                    ))
                }
                TermBuildNode::Cons { head, tail } => {
                    if !matches!(*placement, TermBuildNodePlacement::Direct {
                        offset, kind: DirectKind::Cons
                    } if offset == words.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    for value in [head, tail] {
                        let index = descriptor
                            .young_len
                            .checked_add(words.len())
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let word = resolve_term_build_value(
                            plan,
                            roots,
                            imported_roots,
                            *value,
                            source,
                            source.base,
                            &source.direct,
                            descriptor.young_len,
                            descriptor.cold_len,
                            RelocationWordLocation::Direct {
                                space: DirectSpace::Young,
                                index,
                            },
                            &mut work,
                        )?;
                        words.push(ObjectStorageWord::execution(word));
                    }
                    None
                }
                TermBuildNode::Tuple { fields } => {
                    if !matches!(*placement, TermBuildNodePlacement::Direct {
                        offset, kind: DirectKind::Boxed
                    } if offset == words.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    words.push(
                        ObjectStorageWord::header(
                            ObjectKind::Tuple,
                            u64::try_from(fields.len())
                                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                        )
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    );
                    for value in fields.iter() {
                        let index = descriptor
                            .young_len
                            .checked_add(words.len())
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let word = resolve_term_build_value(
                            plan,
                            roots,
                            imported_roots,
                            *value,
                            source,
                            source.base,
                            &source.direct,
                            descriptor.young_len,
                            descriptor.cold_len,
                            RelocationWordLocation::Direct {
                                space: DirectSpace::Young,
                                index,
                            },
                            &mut work,
                        )?;
                        words.push(ObjectStorageWord::execution(word));
                    }
                    None
                }
                TermBuildNode::FlatMap {
                    pair_count,
                    children: staged_children,
                } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let child_count = pair_count
                        .checked_mul(2)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    if staged_children.len() != child_count {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let slot = descriptor
                        .cold_len
                        .checked_add(records.len())
                        .and_then(|n| n.checked_add(1))
                        .and_then(|n| u32::try_from(n).ok())
                        .and_then(NonZeroU32::new)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let mut children = Vec::new();
                    children
                        .try_reserve_exact(child_count)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    if !has_exact_capacity(&children, child_count) {
                        return Err(RegionSetTermBuildRejection::Allocation);
                    }
                    for (index, value) in staged_children.iter().copied().enumerate() {
                        children.push(resolve_term_build_value(
                            plan,
                            roots,
                            imported_roots,
                            value,
                            source,
                            source.base,
                            &source.direct,
                            descriptor.young_len,
                            descriptor.cold_len,
                            RelocationWordLocation::DescriptorChild {
                                one_based_slot: slot,
                                index,
                            },
                            &mut work,
                        )?);
                    }
                    let children = finish_exact_box(children, child_count)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    Some(ResidentDescriptorInput::FlatMap(
                        ResidentFlatMapDescriptor::new(
                            *pair_count,
                            FlatMapPhysicalOrder::CanonicalAtBuild,
                            children,
                        )
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    ))
                }
                TermBuildNode::NativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                    fields,
                } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                        || field_names.len() != fields.len()
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let slot = descriptor
                        .cold_len
                        .checked_add(records.len())
                        .and_then(|n| n.checked_add(1))
                        .and_then(|n| u32::try_from(n).ok())
                        .and_then(NonZeroU32::new)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let mut names = Vec::new();
                    let mut children = Vec::new();
                    names
                        .try_reserve_exact(field_names.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    children
                        .try_reserve_exact(fields.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    if !has_exact_capacity(&names, field_names.len())
                        || !has_exact_capacity(&children, fields.len())
                    {
                        return Err(RegionSetTermBuildRejection::Allocation);
                    }
                    for field_name in field_names.iter().copied() {
                        names.push(resolve_term_build_atom(plan, field_name)?);
                    }
                    for (index, field) in fields.iter().copied().enumerate() {
                        children.push(resolve_term_build_value(
                            plan,
                            roots,
                            imported_roots,
                            field,
                            source,
                            source.base,
                            &source.direct,
                            descriptor.young_len,
                            descriptor.cold_len,
                            RelocationWordLocation::DescriptorChild {
                                one_based_slot: slot,
                                index,
                            },
                            &mut work,
                        )?);
                    }
                    let names = finish_exact_box(names, field_names.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    let children = finish_exact_box(children, fields.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    Some(ResidentDescriptorInput::NativeRecord(
                        ResidentNativeRecordDescriptor::new(
                            resolve_term_build_atom(plan, *module)?,
                            resolve_term_build_atom(plan, *name)?,
                            *is_exported,
                            names,
                            children,
                        )
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
                    ))
                }
                TermBuildNode::Fun {
                    module,
                    function,
                    creator,
                    env,
                    new_uniq,
                    arity,
                    fun_label,
                    index,
                    old_index,
                    old_uniq,
                    kind,
                } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let slot = descriptor
                        .cold_len
                        .checked_add(records.len())
                        .and_then(|n| n.checked_add(1))
                        .and_then(|n| u32::try_from(n).ok())
                        .and_then(NonZeroU32::new)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let mut children = Vec::new();
                    children
                        .try_reserve_exact(env.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    for (child_index, value) in env.iter().copied().enumerate() {
                        children.push(resolve_term_build_value(
                            plan,
                            roots,
                            imported_roots,
                            value,
                            source,
                            source.base,
                            &source.direct,
                            descriptor.young_len,
                            descriptor.cold_len,
                            RelocationWordLocation::DescriptorChild {
                                one_based_slot: slot,
                                index: child_index,
                            },
                            &mut work,
                        )?);
                    }
                    let children = finish_exact_box(children, env.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    let fun = ResidentFunDescriptor {
                        module: resolve_term_build_atom(plan, *module)?,
                        function: resolve_term_build_atom(plan, *function)?,
                        creator: creator.clone(),
                        children: ResidentChildren::new(children),
                        new_uniq: *new_uniq,
                        arity: *arity,
                        fun_label: *fun_label,
                        index: *index,
                        old_index: *old_index,
                        old_uniq: *old_uniq,
                        kind: *kind,
                    };
                    fun.validate_marker(source.marker())
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    Some(ResidentDescriptorInput::Fun(fun))
                }
                TermBuildNode::MatchContext {
                    source: value,
                    expected,
                    bit_position,
                    bit_end,
                } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal } if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let source_word = resolve_term_build_match_context_source_with_loan(
                        plan,
                        roots,
                        imported_roots,
                        *value,
                        expected.as_ref(),
                        source,
                        source.base,
                        &source.direct,
                        descriptor.young_len,
                        descriptor.cold_len,
                        RelocationWordLocation::Root(roots.len()),
                        &mut work,
                        qualified,
                    )?;
                    Some(ResidentDescriptorInput::MatchContext(
                        ResidentMatchContextDescriptor::new(source_word, *bit_position, *bit_end)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
                    ))
                }
                _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
            };
            let kind = match &record {
                Some(record) => Some(record.kind()),
                None if matches!(node, TermBuildNode::MagicRef { .. }) => {
                    Some(DescriptorRecordKind::ResidentMagicRef)
                }
                None => None,
            };
            if let Some(kind) = kind {
                let (next, offset) = record_layout
                    .extend(kind.layout())
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                record_layout = next;
                let typed_plan = DescriptorRecordPlan { kind, offset };
                validate_record_extent(
                    typed_plan.offset,
                    typed_plan.kind.layout(),
                    source.allocation.size(),
                )
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                let slot = ColdDescriptorSlot {
                    generation: DescriptorSlotGeneration::INITIAL,
                    locator: PackedDescriptorRecordLocator::new(typed_plan.kind, typed_plan.offset)
                        .map_err(map_term_build_build_rejection)?,
                    age: HeapObjectAge::Fresh,
                    placement: HeapObjectPlacement::Heap,
                };
                records.push((
                    typed_plan,
                    record.map(PreparedTermBuildTailRecord::Resident),
                    slot,
                ));
            }
        }
        if words.len() != plan.direct_words
            || records.len() != plan.cold_descriptors
            || record_layout != layout
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let exported_root = resolve_term_build_value(
            plan,
            roots,
            imported_roots,
            plan.root,
            source,
            source.base,
            &source.direct,
            descriptor.young_len,
            descriptor.cold_len,
            RelocationWordLocation::Root(roots.len()),
            &mut work,
        )?;
        resolve_term_build_cohort_outputs(
            plan,
            roots,
            source,
            source.base,
            &source.direct,
            descriptor.young_len,
            descriptor.cold_len,
            &mut work,
        )?;
        let replacement_young_binary_words = binary_base
            .young_binary_words
            .checked_add(plan.young_binary_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        Ok(Some(PreparedTermBuildTailStage {
            placement: HeapObjectPlacement::Heap,
            base: source.base,
            allocation: source.allocation,
            direct: source.direct,
            descriptor,
            young_end,
            cold_end,
            words,
            records,
            pending_magic,
            exported_root,
            replacement_young_binary_words,
        }))
    }

    /// Append one sealed tuple into vacant capacity without moving roots.
    fn try_install_prepared_single_tuple(
        &mut self,
        roots: &[ExecutionWord],
        plan: &PreparedTermBuild,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<Option<RegionSetTermBuildCommit>, RegionSetTermBuildRejection> {
        if plan.cohort_outputs.is_some() {
            return Ok(None);
        }
        let [TermBuildNode::Tuple { fields }] = plan.nodes.as_slice() else {
            return Ok(None);
        };
        if plan.cold_descriptors != 0
            || plan.young_binary_words != 0
            || plan.active_writable_alias.is_some()
            || !matches!(
                plan.values.get(plan.root),
                Some(PreparedTermBuildValue::Node(0))
            )
        {
            return Ok(None);
        }
        let words = fields
            .len()
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if plan.direct_words != words
            || !matches!(
                plan.node_placements.as_ref(),
                [TermBuildNodePlacement::Direct {
                    offset: 0,
                    kind: DirectKind::Boxed
                }]
            )
            || plan.direct_starts.len() != words
            || plan.direct_starts.first() != Some(&DirectStartShape::Boxed)
            || plan.direct_starts[1..]
                .iter()
                .any(|shape| *shape != DirectStartShape::Interior)
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let mut initialized = BuildVec::new_in(capture_allocator());
        initialized
            .try_reserve_exact(words)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        // Field resolution retains its original precedence over header geometry.
        initialized
            .push(ObjectStorageWord::header(ObjectKind::Tuple, 0).expect("zero tuple header"));
        for value in fields.iter() {
            let word = match plan.values.get(*value) {
                Some(PreparedTermBuildValue::Inline(word)) => *word,
                Some(PreparedTermBuildValue::ExistingRoot(index)) => *roots
                    .get(*index)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
            };
            initialized.push(ObjectStorageWord::execution(word));
        }
        initialized[0] = ObjectStorageWord::header(
            ObjectKind::Tuple,
            u64::try_from(fields.len()).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let stage = {
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_term_build_relocation_rejection)?;
            Self::prepare_single_tuple_tail_in_source(&source, words)?
        };
        Ok(stage.map(|stage| self.commit_single_tuple_tail(stage, initialized, binary_base)))
    }

    pub(super) fn prepare_single_tuple_tail_in_source(
        source: &LiveB5Source<'_>,
        words: usize,
    ) -> Result<Option<PreparedSingleTupleTail>, RegionSetTermBuildRejection> {
        let descriptor = source.descriptor;
        let end = descriptor
            .young_len
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > descriptor.young_capacity {
            return Ok(None);
        }
        for index in descriptor.young_len..end {
            if source
                .start(DirectSpace::Young, index)
                .map_err(map_term_build_relocation_rejection)?
                != DirectStartShape::Vacant
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        let pointer = destination_direct_pointer(
            source.base,
            &source.direct,
            DirectSpace::Young,
            descriptor.young_len,
        )
        .map_err(|rejection| map_term_build_relocation_rejection(rejection.into()))?;
        let result = ExecutionWord::direct(pointer, DirectKind::Boxed)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        Ok(Some(PreparedSingleTupleTail {
            placement: HeapObjectPlacement::Heap,
            base: source.base,
            allocation: source.allocation,
            direct: source.direct,
            descriptor,
            end,
            result,
        }))
    }

    pub(super) fn commit_single_tuple_tail<Words: AsRef<[ObjectStorageWord]>>(
        &mut self,
        stage: PreparedSingleTupleTail,
        initialized: Words,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> RegionSetTermBuildCommit {
        let words = initialized.as_ref().len();
        self.commit_prepared_term_tail(PreparedTermBuildTail {
            placement: stage.placement,
            base: stage.base,
            allocation: stage.allocation,
            direct: stage.direct,
            descriptor: stage.descriptor,
            young_end: stage.end,
            cold_end: stage.descriptor.cold_len,
            words: initialized,
            starts: PreparedTermTailStarts::Tuple(words),
            records: BuildVec::new_in(capture_allocator()),
        });
        RegionSetTermBuildCommit {
            cohort_outputs: None,
            rewritten_existing_roots: None,
            exported_root: stage.result,
            constructed_objects: 1,
            constructed_words: words,
            allocation_words: words,
            replacement_young_binary_words: binary_base.young_binary_words,
            replacement_old_binary_words: binary_base.old_binary_words,
            retirement_incident: false,
        }
    }

    /// Prepare one ordinary tuple under its exact nonmoving source loan.
    /// # Errors
    /// Source, callback, publication, field or extent refusal precedes writes.
    #[doc(hidden)]
    pub fn try_rooted_tuple_build<E>(
        &mut self,
        lease: &SchedulerTermLease,
        base: RegionSetFragmentInstallVHeapBase,
        prepare: impl FnOnce(&mut RegionSetTupleBuildLoan<'_>) -> Result<(), E>,
    ) -> Result<Result<Option<RegionSetTermBuildCommit>, E>, RegionSetTermBuildRejection> {
        let (words, inline_words, inline_len, stage) = {
            let mut loan = RegionSetTupleBuildLoan {
                inputs: RegionSetConsBuildLoan {
                    owner: self,
                    lease,
                    source: None,
                },
                words: BuildVec::new_in(capture_allocator()),
                inline_words: [ObjectStorageWord::from_raw(0); 5],
                inline_len: 0,
                arity: None,
            };
            if let Err(error) = prepare(&mut loan) {
                return Ok(Err(error));
            }
            let count = loan
                .arity
                .and_then(|arity| arity.checked_add(1))
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            if loan.prepared_words().len() != count {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let identity = self
                .root_scan_identity(lease)
                .map_err(RegionSetTermBuildRejection::TermDomain)?;
            let mut admission = RegionSetRootAdmissionView {
                owner: self,
                source: loan.inputs.source.take(),
            };
            for (index, field) in loan.prepared_words().iter().skip(1).copied().enumerate() {
                let word = field
                    .decode_execution()
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                if word == ExecutionWord::non_value() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                admission
                    .admit(&identity, word)
                    .map_err(|rejection| RegionSetTermBuildRejection::Root { index, rejection })?;
            }
            if admission.source.is_none() {
                admission.source = Some(
                    LiveB5Source::open_region_set_detach(self)
                        .map_err(map_term_build_relocation_rejection)?,
                );
            }
            let stage = Self::prepare_single_tuple_tail_in_source(
                admission
                    .source
                    .as_ref()
                    .expect("tuple capacity source is open"),
                count,
            )?;
            (loan.words, loan.inline_words, loan.inline_len, stage)
        };
        Ok(Ok(stage.map(|stage| {
            if inline_len != 0 {
                self.commit_single_tuple_tail(stage, &inline_words[..inline_len], base)
            } else {
                self.commit_single_tuple_tail(stage, words, base)
            }
        })))
    }

    /// Publish an already checked tail with no allocation or refusal afterward.
    pub(super) fn commit_prepared_term_tail<Words: AsRef<[ObjectStorageWord]>>(
        &mut self,
        tail: PreparedTermBuildTail<'_, Words>,
    ) {
        self.commit_prepared_term_tail_with_literal_origins(tail, None);
    }

    pub(super) fn commit_prepared_term_tail_with_literal_origins<
        Words: AsRef<[ObjectStorageWord]>,
    >(
        &mut self,
        tail: PreparedTermBuildTail<'_, Words>,
        literal_origins: Option<Vec<ResidentLiteralOrigin>>,
    ) {
        self.commit_prepared_term_tail_with_origin_append(tail, literal_origins, Vec::new());
    }

    // Prototype a direct physical discharge of an already sealed cursor-only
    // recipe. The evaluator and portable plan remain the original authorities;
    // unsupported values or capacity misses use their ordinary graph installer.
    fn prepare_single_match_context_tail(
        &self,
        lease: &SchedulerTermLease,
        plan: &PreparedTermBuildPlan,
        qualified: &QualifiedBinaryMatchSource<'_, '_>,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        Option<(PreparedTermBuildTail<'static>, RegionSetTermBuildCommit)>,
        RegionSetTermBuildRejection,
    > {
        let [
            TermBuildNode::MatchContext {
                source: value,
                expected: Some(expected),
                bit_position,
                bit_end,
            },
        ] = plan.nodes.as_slice()
        else {
            return Ok(None);
        };
        let Some(cohort) = plan.cohort_outputs.as_ref() else {
            return Ok(None);
        };
        if plan.local_root_count != 1
            || plan.direct_words != 0
            || plan.cold_descriptors != 1
            || plan.young_binary_words != 0
            || !matches!(
                plan.node_placements.as_ref(),
                [TermBuildNodePlacement::Cold { ordinal: 0 }]
            )
            || !plan.direct_starts.is_empty()
            || !matches!(
                plan.values.get(*value),
                Some(TermBuildValue::ExistingRoot(0))
            )
            || plan.values.iter().any(|value| {
                !matches!(
                    value,
                    TermBuildValue::ExistingRoot(0)
                        | TermBuildValue::Small(_)
                        | TermBuildValue::Nil
                        | TermBuildValue::Node(0)
                )
            })
        {
            return Ok(None);
        }
        let source = qualified.source;
        let window = qualified.window;
        let Some(binary_lease) = window.lease else {
            return Ok(None);
        };
        if qualified.cursor != expected.context_cursor
            || window.bit_start != Some(expected.bit_start)
            || window.bit_len != expected.bit_len
            || window.active_writable_epoch.is_some()
            || binary_lease.writable_active
            || binary_lease.root_identity != expected.owner.root_identity()
            || *bit_end > window.bit_len
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        self.root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        let descriptor = source.descriptor;
        let cold_end = descriptor
            .cold_len
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let kind = DescriptorRecordKind::ResidentMatchContext;
        if cold_end > descriptor.cold_capacity || source.allocation.align() < kind.layout().align()
        {
            return Ok(None);
        }
        let record_end = if descriptor.cold_len == 0 {
            source.direct.through_cold_slots.size()
        } else {
            let last = source
                .record_pointer(descriptor.cold_len - 1)
                .map_err(map_term_build_relocation_rejection)?
                .1;
            last.offset
                .checked_add(last.kind.layout().size())
                .ok_or(RegionSetTermBuildRejection::Capacity)?
                .max(source.direct.through_cold_slots.size())
        };
        let layout = Layout::from_size_align(record_end, source.allocation.align())
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (layout, offset) = layout
            .extend(kind.layout())
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        if layout.pad_to_align().size() > source.allocation.size() {
            return Ok(None);
        }
        let record_plan = DescriptorRecordPlan { kind, offset };
        validate_record_extent(offset, kind.layout(), source.allocation.size())
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let slot = ColdDescriptorSlot {
            generation: DescriptorSlotGeneration::INITIAL,
            locator: PackedDescriptorRecordLocator::new(kind, offset)
                .map_err(map_term_build_build_rejection)?,
            age: HeapObjectAge::Fresh,
            placement: HeapObjectPlacement::Heap,
        };
        let context_word = ExecutionWord::external(
            ExternalKind::Boxed,
            u32::try_from(cold_end).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
            0,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let mut outputs = Vec::new();
        outputs
            .try_reserve_exact(cohort.values.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for ordinal in cohort.values.iter().copied() {
            outputs.push(match plan.values.get(ordinal) {
                Some(TermBuildValue::ExistingRoot(0)) => qualified.root,
                Some(TermBuildValue::Small(value)) => self
                    .small_word(*value)
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                Some(TermBuildValue::Nil) => ExecutionWord::nil(),
                Some(TermBuildValue::Node(0)) => context_word,
                _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
            });
        }
        let exported_root = outputs
            .first()
            .copied()
            .filter(|_| cohort.values.first() == Some(&plan.root))
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let record =
            ResidentMatchContextDescriptor::new(qualified.binary_word, *bit_position, *bit_end)
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let allocator = capture_allocator();
        let mut records = BuildVec::new_in(allocator.clone());
        records
            .try_reserve_exact(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        records.push((
            record_plan,
            Some(PreparedTermBuildTailRecord::Resident(
                ResidentDescriptorInput::MatchContext(record),
            )),
            slot,
        ));
        Ok(Some((
            PreparedTermBuildTail {
                placement: HeapObjectPlacement::Heap,
                base: source.base,
                allocation: source.allocation,
                direct: source.direct,
                descriptor,
                young_end: descriptor.young_len,
                cold_end,
                words: BuildVec::new_in(allocator),
                starts: PreparedTermTailStarts::Borrowed(&[]),
                records,
            },
            RegionSetTermBuildCommit {
                cohort_outputs: Some(outputs.into_boxed_slice()),
                rewritten_existing_roots: None,
                exported_root,
                constructed_objects: 1,
                constructed_words: 0,
                allocation_words: plan.allocation_words,
                replacement_young_binary_words: binary_base.young_binary_words,
                replacement_old_binary_words: binary_base.old_binary_words,
                retirement_incident: false,
            },
        )))
    }

    /// Prepare and append one binary-match cohort under the original source loan.
    /// The closure retains no heap access; a miss returns only owned preparation.
    ///
    /// # Errors
    /// Rejects source, plan, domain, storage or tail validation before mutation.
    /// The inner error is the original command preparation refusal.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        clippy::result_large_err,
        reason = "the exact prepared miss remains inline without an additional allocation"
    )]
    pub fn try_binary_match_source_tail_build<E>(
        &mut self,
        lease: &SchedulerTermLease,
        word: ExecutionWord,
        base: RegionSetFragmentInstallVHeapBase,
        prepare: impl for<'source> FnOnce(
            Result<Option<ResidentBinaryMatchSource<'source>>, RegionSetTermBuildRejection>,
        ) -> Result<PreparedResidentBinaryMatchCompletion, E>,
    ) -> Result<
        Result<
            Option<
                Result<
                    RegionSetTermBuildCommit,
                    (
                        RegionRootScanIdentity,
                        PreparedTermBuild,
                        RegionSetPinnedRootScratch,
                    ),
                >,
            >,
            E,
        >,
        RegionSetTermBuildRejection,
    > {
        let projection = (|| {
            let decoded = word
                .decode()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            if matches!(decoded, DecodedExecutionWord::NonValue) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_term_build_relocation_rejection)?;
            // Match preparation below checks this same direct coordinate or
            // external reference before projecting any payload. Keep one
            // qualification under the unchanged source borrow.
            Ok(source)
        })();
        let source = match projection {
            Ok(source) => source,
            Err(rejection) => {
                return match prepare(Err(rejection)) {
                    Err(error) => Ok(Err(error)),
                    Ok(_) => Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
                };
            }
        };
        let term = RegionSetTermRef {
            owner: self,
            word,
            source: Some(&source),
            _thread_bound: PhantomData,
        };
        let mut qualification = None;
        let prepared_source = term
            .prepare_binary_match_source_with_window(&source, &mut qualification)
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm);
        let portable = match prepare(prepared_source) {
            Ok(PreparedResidentBinaryMatchCompletion::Build(plan)) => plan.into_transaction_plan(),
            Ok(PreparedResidentBinaryMatchCompletion::NoBuild) => return Ok(Ok(None)),
            Ok(PreparedResidentBinaryMatchCompletion::ScalarCursor(position)) => {
                let (_, _, Some((_, end))) =
                    qualification.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                else {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                };
                if position > end {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let DecodedExecutionWord::External(reference) = word
                    .decode()
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                else {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                };
                // The same source borrow already qualifies this exact context,
                // backing window and cursor. No graph edge changes here.
                let context = source
                    .project_match_context((reference.owner_slot() - 1) as usize)
                    .map_err(map_term_build_relocation_rejection)?;
                context.bit_position.set(position);
                return Ok(Ok(None));
            }
            Err(error) => return Ok(Err(error)),
        };
        let qualified =
            qualification.map(|(binary_word, window, cursor)| QualifiedBinaryMatchSource {
                source: &source,
                root: word,
                binary_word,
                window,
                cursor,
            });
        if let Some(qualified) = qualified.as_ref()
            && let Some((tail, commit)) =
                self.prepare_single_match_context_tail(lease, &portable, qualified, base)?
        {
            drop(source);
            self.commit_prepared_term_tail(tail);
            return Ok(Ok(Some(Ok(commit))));
        }
        // BsMatch creates no atoms. Reject a foreign recipe rather than run an
        // atom resolver callback while the original source loan is retained.
        let mut plan = portable
            .prepare_same_vm_process_term_build_with_transient_pins(
                |_| Err::<AtomIndex, _>(()),
                0,
                1,
            )
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        let mut roots = BuildVec::new_in(capture_allocator());
        roots
            .try_reserve_exact(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        roots.push(word);
        let roots = RegionSetPinnedRootScratch(roots.into_boxed_slice());
        let stage = if Self::term_tail_plan_supported(&roots, &plan) {
            Self::prepare_term_tail_in_source(
                lease,
                &roots,
                &mut plan,
                base,
                &source,
                qualified.as_ref(),
                None,
            )?
        } else {
            None
        };
        drop(source);
        match stage {
            Some(stage) => Ok(Ok(Some(Ok(
                self.finish_prepared_term_tail_stage(&mut plan, base, stage)
            )))),
            None => {
                if let Some(words) = plan
                    .cohort_outputs
                    .as_mut()
                    .and_then(|outputs| outputs.words.as_mut())
                {
                    words.fill(ExecutionWord::nil());
                }
                Ok(Ok(Some(Err((identity, plan, roots)))))
            }
        }
    }

    /// Try the existing nonmoving tuple, cons, or term-tail writer over qualified
    /// transaction-local inputs. A miss or refusal returns the prepared plan.
    /// Complete moving roots are required only by the fallback installer.
    ///
    /// # Errors
    /// Returns the unchanged owner and prepared plan on qualification or build refusal.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the move-only prepared plan"
    )]
    pub fn try_install_prepared_term_tail_build(
        &mut self,
        lease: &SchedulerTermLease,
        local_roots: &[ExecutionWord],
        mut plan: PreparedTermBuild,
        base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        Result<RegionSetTermBuildCommit, PreparedTermBuild>,
        (PreparedTermBuild, RegionSetTermBuildRejection),
    > {
        let attempt = (|| {
            let identity = self
                .root_scan_identity(lease)
                .map_err(RegionSetTermBuildRejection::TermDomain)?;
            {
                let mut admission = self.root_admission_view();
                for (index, word) in local_roots.iter().copied().enumerate() {
                    admission.admit(&identity, word).map_err(|rejection| {
                        RegionSetTermBuildRejection::Root { index, rejection }
                    })?;
                }
            }
            if plan.active_writable_alias.is_some() {
                return Ok(None);
            }
            if let Some(commit) =
                self.try_install_prepared_single_tuple(local_roots, &plan, base)?
            {
                return Ok(Some(commit));
            }
            if plan.cohort_outputs.is_none()
                && !plan.nodes.is_empty()
                && plan.nodes.len() <= 64
                && plan.cold_descriptors == 0
                && plan.young_binary_words == 0
                && plan
                    .nodes
                    .iter()
                    .all(|node| matches!(node, TermBuildNode::Cons { .. }))
                && let Some(commit) =
                    self.try_install_prepared_cons_build(lease, local_roots, &plan, base)?
            {
                return Ok(Some(commit));
            }
            self.try_install_prepared_term_tail(lease, local_roots, &mut plan, base)
        })();
        if !matches!(&attempt, Ok(Some(_)))
            && let Some(words) = plan
                .cohort_outputs
                .as_mut()
                .and_then(|outputs| outputs.words.as_mut())
        {
            words.fill(ExecutionWord::nil());
        }
        match attempt {
            Ok(Some(commit)) => Ok(Ok(commit)),
            Ok(None) => Ok(Err(plan)),
            Err(rejection) => Err((plan, rejection)),
        }
    }

    /// Try one rootless PID through the existing nonmoving tail installer.
    ///
    /// A capacity miss returns the exact prepared plan without changing any
    /// owner or root. Only a complete-root installer may consume that fallback.
    ///
    /// # Errors
    /// Returns the plan beside a lease, identity, or construction rejection.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact prepared plan without allocating a failure carrier"
    )]
    pub fn try_install_prepared_rootless_pid_build(
        &mut self,
        lease: &SchedulerTermLease,
        mut plan: PreparedTermBuild,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        Result<RegionSetTermBuildCommit, PreparedTermBuild>,
        (PreparedTermBuild, RegionSetTermBuildRejection),
    > {
        let qualification = (|| {
            self.root_scan_identity(lease)
                .map_err(RegionSetTermBuildRejection::TermDomain)?;
            if plan.young_binary_words != 0
                || plan.direct_words != 0
                || plan.cold_descriptors != 1
                || !matches!(plan.nodes.as_slice(), [TermBuildNode::Pid { .. }])
                || !matches!(
                    plan.values.get(plan.root),
                    Some(PreparedTermBuildValue::Node(0))
                )
                || plan.values.iter().any(|value| {
                    matches!(
                        value,
                        PreparedTermBuildValue::ExistingRoot(_)
                            | PreparedTermBuildValue::ImportedRole(_)
                    )
                })
                || plan.active_writable_alias.is_some()
            {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_term_build_relocation_rejection)?;
            validate_term_build_identities(&source, &plan.nodes)
        })();
        if let Err(rejection) = qualification {
            return Err((plan, rejection));
        }
        match self.try_install_prepared_term_tail(lease, &[], &mut plan, binary_base) {
            Ok(Some(commit)) => Ok(Ok(commit)),
            Ok(None) => Ok(Err(plan)),
            Err(rejection) => Err((plan, rejection)),
        }
    }

    /// Append a bounded sealed cons plan without moving this exact owner.
    ///
    /// The supplied roots are the validated transaction-local source cohort.
    /// `None` requests complete roots for geometric growth and changes nothing.
    /// Every allocation, dependency, pointer, and vacant start is checked before
    /// the existing audited cons writer publishes its first word.
    #[doc(hidden)]
    pub fn try_install_prepared_cons_build(
        &mut self,
        lease: &SchedulerTermLease,
        local_roots: &[ExecutionWord],
        plan: &PreparedTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<Option<RegionSetTermBuildCommit>, RegionSetTermBuildRejection> {
        if plan.cohort_outputs.is_some() {
            return Ok(None);
        }
        let (pairs, result) = {
            let mut admission = self.validate_bounded_cons_plan(lease, local_roots, plan)?;
            // Root admission stays lazy for immediate-only inputs. Open at
            // the original capacity boundary and reuse this immutable loan.
            if admission.source.is_none() {
                admission.source = Some(
                    LiveB5Source::open_region_set_detach(self)
                        .map_err(map_term_build_relocation_rejection)?,
                );
            }
            let source = admission.source.as_ref().expect("capacity reader is open");
            if !Self::has_cons_build_capacity(source, plan.direct_words)? {
                return Ok(None);
            }
            let mut pairs = Vec::new();
            pairs
                .try_reserve_exact(plan.nodes.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            let result =
                Self::resolve_cons_append_pairs_in_source(source, local_roots, plan, &mut pairs)?;
            (pairs, result)
        };
        Ok(Some(self.commit_cons_append_pairs(
            pairs,
            result,
            binary_vheap_base,
        )))
    }

    /// Charge a conservative bound before any moving cons-growth attempt.
    ///
    /// The fixed source and selected destination extents are charged before
    /// visiting the descriptor directory. Borrow-only descriptor metadata then
    /// adds every deep-copy limb, child, and native field-name extent. All
    /// charges precede owner withdrawal, including attempts that later refuse.
    ///
    /// # Errors
    ///
    /// Rejects an unavailable source, invalid cold metadata, or impossible growth.
    #[doc(hidden)]
    pub fn charge_prepared_cons_growth_attempt(
        &self,
        lease: &SchedulerTermLease,
        existing_root_count: usize,
        plan: &PreparedTermBuild,
        mut charge: impl FnMut(usize),
    ) -> Result<(), RegionSetTermBuildRejection> {
        self.root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?;
        let descriptor = source.descriptor;
        let capacity = Self::term_build_growth_capacity(descriptor, plan.direct_words)?;
        // Repeated validation, start initialization, copied words, root
        // rewrite, publication, and retirement share this conservative bound.
        let fixed = descriptor
            .young_capacity
            .saturating_add(descriptor.old_capacity)
            .saturating_add(descriptor.cold_capacity)
            .saturating_add(capacity)
            .saturating_add(descriptor.old_capacity)
            .saturating_add(descriptor.cold_capacity)
            .saturating_add(existing_root_count)
            .saturating_add(plan.nodes.len());
        let reserve = B5LayoutPlan::resident_record_reserve(descriptor, 0)
            .map_err(map_term_build_build_rejection)?;
        // The fixed count bounds repeated word/slot work. The uninitialized
        // record reserve adds physical bytes without a copy or record walk.
        // Moving growth also prepares the weak origin ledger before swap.
        // Its physical storage is separate from logical heap and binary words.
        let origin_bytes = self
            .literal_origin_metadata_bytes()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        charge(
            fixed
                .saturating_mul(8)
                .saturating_add(reserve)
                .saturating_add(origin_bytes.saturating_mul(8)),
        );
        Self::charge_term_build_source_payload(&source, &mut charge)
    }

    /// Charge the complete stopped build before admitting its root inventory.
    ///
    /// Source and destination physical extents and deep descriptor payloads
    /// are charged even when later scratch or candidate allocation refuses.
    /// The semantic plan remains borrowed and no owner is withdrawn.
    ///
    /// # Errors
    ///
    /// Rejects an unavailable source or malformed descriptor metadata.
    #[doc(hidden)]
    pub fn charge_term_build_attempt(
        &self,
        lease: &SchedulerTermLease,
        existing_root_count: usize,
        plan: &PreparedTermBuildPlan,
        charge: impl FnMut(usize),
    ) -> Result<(), RegionSetTermBuildRejection> {
        self.charge_term_build_view(
            lease,
            existing_root_count,
            TermBuildChargeView {
                nodes: &plan.nodes,
                values_len: plan.values.len(),
                outputs_len: plan
                    .cohort_outputs
                    .as_ref()
                    .map_or(0, |outputs| outputs.values.len()),
                direct_words: plan.direct_words,
                cold_descriptors: plan.cold_descriptors,
            },
            charge,
        )
    }

    /// Charge a bounded local tail, including immutable binaries and rooted views.
    ///
    /// Active writable binaries retain complete source precharge.
    ///
    /// An ineligible plan returns `false` without charging; it still requires
    /// the ordinary complete build precharge. A tail miss likewise requires
    /// complete moving precharge before inventory admission.
    ///
    /// # Errors
    /// Returns a term-domain rejection for an unavailable exact owner lease,
    /// or a capacity/build rejection for inconsistent source roles or extents.
    #[doc(hidden)]
    pub fn charge_bounded_term_tail_attempt(
        &self,
        lease: &SchedulerTermLease,
        pin_count: usize,
        plan: &PreparedTermBuildPlan,
        mut charge: impl FnMut(usize),
    ) -> Result<bool, RegionSetTermBuildRejection> {
        self.root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        // The existing rootless scalar writer creates no placement, root,
        // vacant-start or destination scratch. Its fixed qualification and
        // publication are bounded dispatch, like OTP make_small, rather than
        // proportional graph work. Preserve the atom path's resolution charge.
        // The sealed plan remains the sole result source.
        if pin_count == 0
            && plan.has_rootless_scalar_shape()
            && matches!(
                plan.values[0],
                TermBuildValue::Small(_) | TermBuildValue::Nil
            )
        {
            return Ok(true);
        }
        // A single sealed FlatMap only resolves its ordered local children.
        // Its actual immutable extents bound the work without a fixed cohort cap.
        let single_flat_map = matches!(plan.nodes.as_slice(), [TermBuildNode::FlatMap { .. }])
            && plan.direct_words == 0
            && plan.cold_descriptors == 1
            && plan.young_binary_words == 0;
        if plan.local_root_count != pin_count
            || (!single_flat_map
                && (pin_count > 64
                    || plan.nodes.len() > 64
                    || plan.values.len() > 256
                    || plan.direct_words > 256))
            || !plan.nodes.iter().all(|node| {
                matches!(
                    node,
                    TermBuildNode::Tuple { .. }
                        | TermBuildNode::Cons { .. }
                        | TermBuildNode::FlatMap { .. }
                        | TermBuildNode::Binary { .. }
                        | TermBuildNode::BinaryView { .. }
                        | TermBuildNode::MatchContext { .. }
                        | TermBuildNode::BigInt { .. }
                )
            })
        {
            return Ok(false);
        }
        let mut children = 0_usize;
        let mut map_records = 0_usize;
        let mut context_records = 0_usize;
        let mut binary_records = 0_usize;
        let mut bigint_records = 0_usize;
        let mut bigint_limbs = 0_usize;
        let mut binary_words = 0_usize;
        let mut inline_bytes = 0_usize;
        for node in &plan.nodes {
            if let TermBuildNode::FlatMap {
                pair_count,
                children,
            } = node
            {
                if pair_count
                    .checked_mul(2)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?
                    != children.len()
                {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                map_records += 1;
            }
            match node {
                TermBuildNode::BigInt { limbs, .. } => {
                    bigint_records += 1;
                    bigint_limbs = bigint_limbs.saturating_add(limbs.len());
                }
                TermBuildNode::Binary { payload, .. } => match payload {
                    Some(TermBuildBinaryPayload::Inline(bytes)) => {
                        inline_bytes = inline_bytes
                            .checked_add(bytes.bytes.len())
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    }
                    Some(TermBuildBinaryPayload::Leased(descriptor)) => {
                        if descriptor.writable_active {
                            return Ok(false);
                        }
                        binary_records += 1;
                        binary_words = binary_words
                            .checked_add(descriptor.retained_words())
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    }
                    None => return Err(RegionSetTermBuildRejection::OwnerStorageInvariant),
                },
                // The writer requalifies the retained immutable expectation
                // against this exact source role before any publication.
                TermBuildNode::BinaryView { source, .. }
                    if !matches!(plan.values.get(*source),
                        Some(TermBuildValue::ExistingRoot(ordinal)) if *ordinal < pin_count) =>
                {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                TermBuildNode::MatchContext {
                    source, expected, ..
                } => {
                    if expected.is_some() {
                        if !matches!(plan.values.get(*source),
                            Some(TermBuildValue::ExistingRoot(ordinal)) if *ordinal < pin_count)
                        {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                    } else {
                        // A fresh context retains a locally selected immutable
                        // binary or source-rooted view.
                        let Some(TermBuildValue::Node(index)) = plan.values.get(*source) else {
                            return Ok(false);
                        };
                        if !matches!(
                            plan.nodes.get(*index),
                            Some(TermBuildNode::BinaryView { .. } | TermBuildNode::Binary { .. })
                        ) {
                            return Ok(false);
                        }
                    }
                    context_records += 1;
                }
                _ => {}
            }
            children = children.saturating_add(node.selected_census_child_count()?);
        }
        if map_records
            .saturating_add(context_records)
            .saturating_add(binary_records)
            .saturating_add(bigint_records)
            != plan.cold_descriptors
            || binary_words != plan.young_binary_words
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        if !single_flat_map && children > 256 {
            return Ok(false);
        }
        // Local root/ordinal scratch, sealed values/placements, vacant starts,
        // repeated shallow validation, output construction and final writes
        // are bounded by these exact local extents. No old payload is copied.
        let slots = pin_count
            .saturating_add(plan.values.len())
            .saturating_add(plan.nodes.len())
            .saturating_add(plan.direct_words)
            .saturating_add(children)
            // Ordered outputs need index, word scratch and publication work
            // even when they repeat one value or contain only immediates.
            .saturating_add(
                plan.cohort_outputs
                    .as_ref()
                    .map_or(0, |outputs| outputs.values.len().saturating_mul(3)),
            )
            .saturating_add(1);
        // Atom resolution hashes and validates the exact name before install.
        // Charge those bytes conservatively without walking old owner payloads.
        let atom_bytes = plan.values.iter().fold(0_usize, |bytes, value| {
            bytes.saturating_add(match value {
                TermBuildValue::Atom(atom) => atom.as_str().len(),
                _ => 0,
            })
        });
        // FlatMap tails resolve already ordered children and create only
        // their typed descriptor, slot and scratch. No Store walk is required.
        let map_bytes = map_records.saturating_mul(
            size_of::<ResidentFlatMapDescriptor>()
                .saturating_add(size_of::<ColdDescriptorSlot>())
                .saturating_add(size_of::<DescriptorRecordPlan>())
                .saturating_add(size_of::<Option<PreparedTermBuildTailRecord>>()),
        );
        let context_bytes = context_records.saturating_mul(
            DescriptorRecordKind::ResidentMatchContext
                .layout()
                .size()
                .saturating_add(size_of::<ColdDescriptorSlot>())
                .saturating_add(size_of::<DescriptorRecordPlan>())
                .saturating_add(size_of::<Option<PreparedTermBuildTailRecord>>()),
        );
        let binary_bytes = binary_records
            .saturating_mul(
                DescriptorRecordKind::ResidentBinaryLease
                    .layout()
                    .size()
                    .saturating_add(size_of::<ColdDescriptorSlot>())
                    .saturating_add(size_of::<DescriptorRecordPlan>())
                    .saturating_add(size_of::<Option<PreparedTermBuildTailRecord>>()),
            )
            .saturating_add(inline_bytes);
        let bigint_work = bigint_records
            .saturating_mul(
                size_of::<ResidentBigIntDescriptor>()
                    .saturating_add(size_of::<ColdDescriptorSlot>())
                    .saturating_add(size_of::<DescriptorRecordPlan>())
                    .saturating_add(size_of::<Option<PreparedTermBuildTailRecord>>()),
            )
            .saturating_add(bigint_limbs.saturating_mul(size_of::<u64>().saturating_add(8)));
        charge(
            slots
                .saturating_add(atom_bytes)
                .saturating_mul(128)
                .saturating_add(
                    map_bytes
                        .saturating_add(context_bytes)
                        .saturating_add(binary_bytes)
                        .saturating_mul(128),
                )
                .saturating_add(bigint_work)
                .saturating_add(
                    plan.nodes
                        .len()
                        .saturating_mul(size_of::<TermBuildNode>())
                        .saturating_mul(8),
                ),
        );
        Ok(true)
    }

    /// Charge a destination-resolved plan before complete moving admission.
    ///
    /// # Errors
    /// Rejects an unavailable source or malformed retained descriptor metadata.
    #[doc(hidden)]
    pub fn charge_prepared_term_build_attempt(
        &self,
        lease: &SchedulerTermLease,
        existing_root_count: usize,
        plan: &PreparedTermBuild,
        charge: impl FnMut(usize),
    ) -> Result<(), RegionSetTermBuildRejection> {
        self.charge_term_build_view(
            lease,
            existing_root_count,
            TermBuildChargeView {
                nodes: &plan.nodes,
                values_len: plan.values.len(),
                outputs_len: plan
                    .cohort_outputs
                    .as_ref()
                    .map_or(0, |outputs| outputs.values.len()),
                direct_words: plan.direct_words,
                cold_descriptors: plan.cold_descriptors,
            },
            charge,
        )
    }

    fn charge_term_build_view(
        &self,
        lease: &SchedulerTermLease,
        existing_root_count: usize,
        plan: TermBuildChargeView<'_>,
        mut charge: impl FnMut(usize),
    ) -> Result<(), RegionSetTermBuildRejection> {
        self.root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?;
        // Include descriptor records and compact starts, not just term words.
        // The candidate preserves the source geometry and adds this plan's
        // selected extents. Multiple validation/copy/publication walks share
        // one conservative precharge rather than postcommit accounting.
        let record_bytes = DescriptorRecordKind::ALL
            .iter()
            .map(|kind| kind.layout().size().saturating_add(kind.layout().align()))
            .max()
            .unwrap_or(0);
        // Every capacity-missed term candidate uses the same checked growth
        // extent. Charge its vacant destination words before moving admission.
        let growth_words = if source
            .descriptor
            .young_len
            .checked_add(plan.direct_words)
            .is_some_and(|needed| needed > source.descriptor.young_capacity)
        {
            Self::term_build_growth_capacity(source.descriptor, plan.direct_words)?
                .saturating_sub(source.descriptor.young_capacity)
        } else {
            0
        };
        let cold_len = source
            .descriptor
            .cold_len
            .checked_add(plan.cold_descriptors)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let cold_capacity = Self::term_build_cold_capacity(source.descriptor, cold_len)?;
        let destination_descriptor = CanonicalDescriptor {
            cold_len,
            cold_capacity,
            ..source.descriptor
        };
        // Source allocation already covers its directory. Precharge newly
        // selected slots and the complete destination typed-record reserve.
        let added_slot_bytes = cold_capacity
            .saturating_sub(source.descriptor.cold_capacity)
            .saturating_mul(size_of::<ColdDescriptorSlot>());
        let reserve_bytes = B5LayoutPlan::resident_record_reserve(destination_descriptor, 0)
            .map_err(map_term_build_build_rejection)?
            .saturating_add(added_slot_bytes);
        // Magic descriptors stay borrowed until the final handoff. Their
        // preallocated (record ordinal, node index) scratch is charged here.
        let magic_scratch = plan
            .nodes
            .iter()
            .filter(|node| matches!(node, TermBuildNode::MagicRef { .. }))
            .count()
            .saturating_mul(size_of::<(usize, usize)>());
        let added =
            reserve_bytes.saturating_add(magic_scratch).saturating_add(
                growth_words
                    .saturating_mul(16)
                    .saturating_add(plan.direct_words.saturating_mul(16))
                    .saturating_add(plan.cold_descriptors.saturating_mul(
                        record_bytes.saturating_add(size_of::<ColdDescriptorSlot>()),
                    ))
                    .saturating_add(existing_root_count.saturating_mul(8))
                    .saturating_add(plan.nodes.len().saturating_mul(8))
                    .saturating_add(plan.values_len.saturating_mul(8))
                    .saturating_add(
                        plan.outputs_len.saturating_mul(
                            size_of::<usize>()
                                .saturating_add(size_of::<ExecutionWord>())
                                .saturating_mul(16),
                        ),
                    ),
            );
        charge(
            source
                .allocation
                .size()
                .saturating_add(
                    self.literal_origin_metadata_bytes()
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
                )
                .saturating_add(added)
                .saturating_mul(8),
        );
        let mut plan_children = 0_usize;
        for node in plan.nodes {
            plan_children = plan_children.saturating_add(node.selected_census_child_count()?);
        }
        charge(plan_children.saturating_mul(8));
        Self::charge_term_build_source_payload(&source, &mut charge)
    }

    fn charge_term_build_source_payload(
        source: &LiveB5Source<'_>,
        mut charge: impl FnMut(usize),
    ) -> Result<(), RegionSetTermBuildRejection> {
        let descriptor = source.descriptor;
        let mut payload = 0_usize;
        let mut manifest_count = 0;
        for index in 0..descriptor.cold_len {
            let (slot, record, _) = source
                .record_pointer(index)
                .map_err(map_term_build_relocation_rejection)?;
            if matches!(
                record.kind,
                DescriptorRecordKind::ResidentBigInt
                    | DescriptorRecordKind::ResidentFun
                    | DescriptorRecordKind::ResidentFlatMap
                    | DescriptorRecordKind::ResidentNativeRecord
            ) {
                // The existing borrow-only shape projection reads lengths in
                // constant work without copying or visiting payload elements.
                let shape =
                    detach_descriptor_plan(source, index, slot.generation, &mut manifest_count)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                payload = payload.saturating_add(shape.fragment_span);
            } else if record.kind == DescriptorRecordKind::ResidentMapOrigin {
                payload = payload.saturating_add(ResidentMapOriginDescriptor::CHILD_COUNT);
            } else if record.kind == DescriptorRecordKind::ResidentMatchContext {
                payload = payload.saturating_add(1);
            }
        }
        charge(payload.saturating_mul(8));
        Ok(())
    }

    pub(super) fn term_build_growth_capacity(
        descriptor: CanonicalDescriptor,
        direct_words: usize,
    ) -> Result<usize, RegionSetTermBuildRejection> {
        let needed = descriptor
            .young_len
            .checked_add(direct_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let capacity = needed
            .max(descriptor.young_capacity.saturating_add(1))
            .max(64)
            .checked_next_power_of_two()
            .filter(|capacity| u64::try_from(*capacity).is_ok_and(|n| n <= MAX_PROCESS_HEAP_WORDS))
            .unwrap_or(needed);
        if capacity <= descriptor.young_capacity {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        Ok(capacity)
    }

    /// Grow the sole owner geometrically under complete roots, then append.
    ///
    /// The complete prefix and bounded transient suffix are rewritten together.
    /// Scratch and validation precede growth; its successful publication is
    /// followed only by the infallible existing cons writer. Rejected growth
    /// restores the original owner and reports no rewritten roots.
    #[doc(hidden)]
    pub fn install_prepared_cons_build_growing(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        plan: &PreparedTermBuild,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<(RegionSetTermBuildCommit, usize), RegionSetTermBuildRejection> {
        if plan.cohort_outputs.is_some() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        self.validate_bounded_cons_plan(lease, &existing_roots, plan)?;
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(plan.nodes.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let descriptor = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?
            .descriptor;
        let capacity = Self::term_build_growth_capacity(descriptor, plan.direct_words)?;
        let work = existing_roots
            .len()
            .saturating_add(descriptor.young_len)
            .saturating_add(descriptor.old_len)
            .saturating_add(descriptor.cold_len);
        let owner = Self {
            handle: self.handle.take(),
        };
        let mut grown = match owner.grow_stopped_inner(
            Some(lease),
            existing_roots,
            B5Growth {
                young_capacity: capacity,
                old_capacity: descriptor.old_capacity,
                cold_capacity: descriptor.cold_capacity,
            },
            RelocationFaultSelector::default(),
        ) {
            Ok(grown) => grown,
            Err(mut failure) => {
                self.handle = failure.owner.handle.take();
                return Err(map_term_build_relocation_rejection(failure.rejection));
            }
        };
        self.handle = grown.owner.handle.take();
        let result = self
            .resolve_cons_append_pairs(&grown.roots, plan, &mut pairs)
            .expect("validated geometric growth reserves every bounded cons dependency");
        let mut commit = self.commit_cons_append_pairs(pairs, result, binary_vheap_base);
        commit.rewritten_existing_roots = Some(grown.roots);
        commit.retirement_incident = grown.retirement_incident.is_some();
        Ok((commit, work))
    }

    fn validate_bounded_cons_plan<'owner>(
        &'owner self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        plan: &PreparedTermBuild,
    ) -> Result<RegionSetRootAdmissionView<'owner>, RegionSetTermBuildRejection> {
        if plan.nodes.len() > 64
            || plan.cold_descriptors != 0
            || plan.young_binary_words != 0
            || plan.direct_words != plan.nodes.len() * 2
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        let mut admission = self.root_admission_view();
        for (index, word) in roots.iter().copied().enumerate() {
            admission
                .admit(&identity, word)
                .map_err(|rejection| RegionSetTermBuildRejection::Root { index, rejection })?;
        }
        let validate_value = |value: usize, node_limit: usize| match plan.values.get(value) {
            Some(PreparedTermBuildValue::ExistingRoot(index)) if *index < roots.len() => Ok(()),
            Some(PreparedTermBuildValue::Inline(_)) => Ok(()),
            Some(PreparedTermBuildValue::Node(index)) if *index < node_limit => Ok(()),
            _ => Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        for (index, node) in plan.nodes.iter().enumerate() {
            let TermBuildNode::Cons { head, tail } = node else {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            };
            validate_value(*head, index)?;
            validate_value(*tail, index)?;
            if !matches!(plan.node_placements.get(index), Some(TermBuildNodePlacement::Direct { offset, kind: DirectKind::Cons }) if *offset == index * 2)
            {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
        }
        validate_value(plan.root, plan.nodes.len())?;
        Ok(admission)
    }

    fn has_cons_build_capacity(
        source: &LiveB5Source<'_>,
        words: usize,
    ) -> Result<bool, RegionSetTermBuildRejection> {
        let end = source
            .descriptor
            .young_len
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > source.descriptor.young_capacity {
            return Ok(false);
        }
        for index in source.descriptor.young_len..end {
            if source
                .start(DirectSpace::Young, index)
                .map_err(map_term_build_relocation_rejection)?
                != DirectStartShape::Vacant
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        Ok(true)
    }

    fn resolve_cons_append_pairs(
        &self,
        roots: &[ExecutionWord],
        plan: &PreparedTermBuild,
        pairs: &mut Vec<(ExecutionWord, ExecutionWord)>,
    ) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?;
        Self::resolve_cons_append_pairs_in_source(&source, roots, plan, pairs)
    }

    fn resolve_cons_append_pairs_in_source(
        source: &LiveB5Source<'_>,
        roots: &[ExecutionWord],
        plan: &PreparedTermBuild,
        pairs: &mut Vec<(ExecutionWord, ExecutionWord)>,
    ) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
        let resolve = |value: usize| match plan.values[value] {
            PreparedTermBuildValue::ExistingRoot(index) => Ok(roots[index]),
            PreparedTermBuildValue::Inline(word) => Ok(word),
            PreparedTermBuildValue::Node(index) => {
                let pointer = destination_direct_pointer(
                    source.base,
                    &source.direct,
                    DirectSpace::Young,
                    source.descriptor.young_len + index * 2,
                )
                .map_err(|rejection| {
                    map_term_build_relocation_rejection(B5RelocationRejection::from(rejection))
                })?;
                ExecutionWord::direct(pointer, DirectKind::Cons)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)
            }
            PreparedTermBuildValue::ImportedRole(_) => {
                Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
            }
        };
        assert!(
            pairs.capacity() >= plan.nodes.len(),
            "bounded cons scratch precedes publication"
        );
        for node in &plan.nodes {
            let TermBuildNode::Cons { head, tail } = node else {
                unreachable!("cons plan validated")
            };
            pairs.push((resolve(*head)?, resolve(*tail)?));
        }
        resolve(plan.root)
    }

    fn commit_cons_append_pairs(
        &mut self,
        pairs: Vec<(ExecutionWord, ExecutionWord)>,
        result: ExecutionWord,
        base: RegionSetFragmentInstallVHeapBase,
    ) -> RegionSetTermBuildCommit {
        let count = pairs.len();
        for (head, tail) in pairs {
            self.try_append_rooted_snapshot_cons(&[tail], 0, head, base)
                .expect("the complete bounded cons extent was reserved before publication");
        }
        RegionSetTermBuildCommit {
            cohort_outputs: None,
            rewritten_existing_roots: None,
            exported_root: result,
            constructed_objects: count,
            constructed_words: count * 2,
            allocation_words: count * 2,
            replacement_young_binary_words: base.young_binary_words,
            replacement_old_binary_words: base.old_binary_words,
            retirement_incident: false,
        }
    }

    pub(super) fn term_build_cold_capacity(
        descriptor: CanonicalDescriptor,
        cold_len: usize,
    ) -> Result<usize, RegionSetTermBuildRejection> {
        if cold_len <= descriptor.cold_capacity {
            return Ok(descriptor.cold_capacity);
        }
        let rounded = cold_len
            .checked_next_power_of_two()
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        Ok(if rounded > MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize {
            cold_len
        } else {
            rounded
        })
    }
}
