//! Retired binding copies in the original unread Message fragments.

#![forbid(unsafe_code)]

use super::*;

#[derive(Clone, Copy)]
enum MessageLiteralSlot {
    Root(usize),
    Direct { space: DirectSpace, index: usize },
    Descriptor { index: usize, child: usize },
}

struct MessageLiteralGraft {
    slot: MessageLiteralSlot,
    source_root: ResolvedFragmentRoot,
    private_map_kind: Option<DirectMapAllocationKind>,
    private_reference: Option<ExternalReference>,
}

fn completed_message_reaches_budget(
    progress: RegionSetLiteralMessageProgress,
    previously_scanned: bool,
    has_more: bool,
    budget: &mut Option<RegionSetLiteralMessageBudget>,
    raw_spent: &mut u64,
) -> bool {
    let Some(budget) = budget else {
        return false;
    };
    if !previously_scanned {
        budget.scanned_messages_in_slice = budget.scanned_messages_in_slice.saturating_add(1);
        *raw_spent = (*raw_spent).saturating_add((progress.scanned_fragment_words / 128) as u64);
        if budget.scanned_messages_in_slice % 25 == 0 {
            *raw_spent = (*raw_spent).saturating_add(1);
        }
    }
    if progress.literal_semantic_words != 0 {
        *raw_spent = (*raw_spent)
            .saturating_add((progress.scanned_fragment_words / 128) as u64)
            .saturating_add((progress.literal_semantic_words / 16) as u64);
    }
    has_more && *raw_spent > budget.remaining_raw_units
}

impl RegionSetOwner {
    /// Copy a frozen set of unread messages from one retired literal area.
    ///
    /// Every message is scanned and imported as one atomic owner transaction.
    /// Successful messages publish a stable lane-local prefix; refusal keeps
    /// that prefix and reports the current message's completed scan separately
    /// from its uncommitted copy. Semantic sizes come from the immutable area,
    /// never from destination physical extents.
    #[doc(hidden)]
    pub fn copy_retired_literal_area_messages(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        messages: &[RegionSetLiteralMessageRoots],
        carriers: &mut impl RegionSetLiteralMessageCarrierSource,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), RegionSetTermBuildRejection>,
        already_scanned: Option<RegionSetLiteralMessageProgress>,
        budget: Option<RegionSetLiteralMessageBudget>,
        vheap: &mut RegionSetFragmentInstallVHeapBase,
        area: &ResidentLiteralArea,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetLiteralMessageCopyFailure> {
        let mut message_progress = Vec::new();
        if message_progress.try_reserve_exact(messages.len()).is_err()
            || message_progress.capacity() != messages.len()
        {
            return Err(RegionSetLiteralMessageCopyFailure {
                failure: RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::AllocationFailure,
                    retirement_incident: false,
                },
                message_progress: Box::new([]),
            });
        }
        if let Some(progress) = already_scanned {
            let Some(message) = messages.first() else {
                return Err(RegionSetLiteralMessageCopyFailure {
                    failure: RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::InvalidSource,
                        retirement_incident: false,
                    },
                    message_progress: Box::new([]),
                });
            };
            if !progress.scan_committed
                || progress.copy_committed
                || progress.lane != message.lane
                || progress.lane_ordinal != message.lane_ordinal
                || progress.scanned_fragment_words != message.scanned_fragment_words
            {
                return Err(RegionSetLiteralMessageCopyFailure {
                    failure: RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::InvalidSource,
                        retirement_incident: false,
                    },
                    message_progress: Box::new([]),
                });
            }
        }
        let identity = self.root_scan_identity(lease).map_err(|rejection| {
            RegionSetLiteralMessageCopyFailure {
                failure: RegionSetFragmentInstallFailure {
                    rejection: map_fragment_install_rejection(
                        FragmentHeapCopyRejection::TermDomain(rejection),
                    ),
                    retirement_incident: false,
                },
                message_progress: Box::new([]),
            }
        })?;
        if !area.is_retiring()
            || area.outstanding_admissions() != 0
            || !area.belongs_to_vm(&lease.vm_identity_domain())
        {
            return Err(RegionSetLiteralMessageCopyFailure {
                failure: RegionSetFragmentInstallFailure {
                    rejection: RegionSetFragmentInstallRejection::SourceVmMismatch,
                    retirement_incident: false,
                },
                message_progress: Box::new([]),
            });
        }
        for (index, root) in roots.iter().copied().enumerate() {
            if let Err(rejection) = self.shallow_validate_root_word(&identity, root) {
                return Err(RegionSetLiteralMessageCopyFailure {
                    failure: RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::Root { index, rejection },
                        retirement_incident: false,
                    },
                    message_progress: Box::new([]),
                });
            }
        }

        let mut retirement_incident = false;
        let mut budget = budget;
        let mut raw_spent = 0;
        for (message_index, message) in messages.iter().copied().enumerate() {
            let Some((original_span, original_words)) = carriers.carrier(message.payload_root)
            else {
                return Err(RegionSetLiteralMessageCopyFailure {
                    failure: RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::InvalidSource,
                        retirement_incident,
                    },
                    message_progress: message_progress.into_boxed_slice(),
                });
            };
            if original_words != message.scanned_fragment_words
                || (original_span.is_none() && original_words != 0)
            {
                return Err(RegionSetLiteralMessageCopyFailure {
                    failure: RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::InvalidSource,
                        retirement_incident,
                    },
                    message_progress: message_progress.into_boxed_slice(),
                });
            }
            let (grafts, literal_semantic_words) = match self.prepare_unread_literal_area_grafts(
                roots,
                message,
                original_span,
                area,
            ) {
                Ok(prepared) => prepared,
                Err(rejection) => {
                    if message_index == 0 {
                        if let Some(progress) = already_scanned {
                            message_progress.push(progress);
                        }
                    }
                    return Err(RegionSetLiteralMessageCopyFailure {
                        failure: RegionSetFragmentInstallFailure {
                            rejection: map_fragment_install_rejection(rejection),
                            retirement_incident,
                        },
                        message_progress: message_progress.into_boxed_slice(),
                    });
                }
            };
            let mut progress = if message_index == 0 {
                if let Some(progress) = already_scanned {
                    if progress.literal_semantic_words != literal_semantic_words {
                        message_progress.push(progress);
                        return Err(RegionSetLiteralMessageCopyFailure {
                            failure: RegionSetFragmentInstallFailure {
                                rejection: RegionSetFragmentInstallRejection::InvalidSource,
                                retirement_incident,
                            },
                            message_progress: message_progress.into_boxed_slice(),
                        });
                    }
                    progress
                } else {
                    RegionSetLiteralMessageProgress {
                        lane: message.lane,
                        lane_ordinal: message.lane_ordinal,
                        scanned_fragment_words: message.scanned_fragment_words,
                        literal_semantic_words,
                        scan_committed: true,
                        copy_committed: false,
                    }
                }
            } else {
                RegionSetLiteralMessageProgress {
                    lane: message.lane,
                    lane_ordinal: message.lane_ordinal,
                    scanned_fragment_words: message.scanned_fragment_words,
                    literal_semantic_words,
                    scan_committed: true,
                    copy_committed: false,
                }
            };
            progress.copy_committed = grafts.is_empty();
            if grafts.is_empty() {
                message_progress.push(progress);
                if completed_message_reaches_budget(
                    progress,
                    message_index == 0 && already_scanned.is_some(),
                    message_index + 1 < messages.len(),
                    &mut budget,
                    &mut raw_spent,
                ) {
                    return Ok(RegionSetLiteralReleaseCommit {
                        retirement_incident,
                        message_progress: message_progress.into_boxed_slice(),
                        budget_yield: true,
                    });
                }
                continue;
            }

            let mut existing = Vec::new();
            if existing.try_reserve_exact(roots.len()).is_err()
                || existing.capacity() != roots.len()
            {
                message_progress.push(progress);
                return Err(RegionSetLiteralMessageCopyFailure {
                    failure: RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::AllocationFailure,
                        retirement_incident,
                    },
                    message_progress: message_progress.into_boxed_slice(),
                });
            }
            existing.extend_from_slice(roots);
            let mut selected = Vec::new();
            if selected.try_reserve_exact(grafts.len()).is_err()
                || selected.capacity() != grafts.len()
            {
                message_progress.push(progress);
                return Err(RegionSetLiteralMessageCopyFailure {
                    failure: RegionSetFragmentInstallFailure {
                        rejection: RegionSetFragmentInstallRejection::AllocationFailure,
                        retirement_incident,
                    },
                    message_progress: message_progress.into_boxed_slice(),
                });
            }
            for graft in &grafts {
                selected.push(if graft.private_map_kind.is_some() {
                    LiteralAreaCopySelection::PrivateMapNode(graft.source_root)
                } else {
                    LiteralAreaCopySelection::Public(graft.source_root)
                });
            }
            let prepared = match area.prepare_retired_message_copy(&selected) {
                Ok(prepared) => prepared,
                Err(_) => {
                    message_progress.push(progress);
                    return Err(RegionSetLiteralMessageCopyFailure {
                        failure: RegionSetFragmentInstallFailure {
                            rejection: RegionSetFragmentInstallRejection::InvalidSource,
                            retirement_incident,
                        },
                        message_progress: message_progress.into_boxed_slice(),
                    });
                }
            };
            let prepared = if grafts.iter().any(|graft| {
                matches!(
                    graft.slot,
                    MessageLiteralSlot::Descriptor { .. } | MessageLiteralSlot::Direct { .. }
                )
            }) {
                prepared.with_post_import_heap_observation()
            } else {
                prepared
            };
            let had_original_span = original_span.is_some();
            let mut combined_span = None;
            let mut total_fragment_words = None;
            let commit = match self
                .install_prepared_same_vm_owned_term_import_batch_with_fragment_span_preparation(
                    lease,
                    existing.into_boxed_slice(),
                    prepared,
                    *vheap,
                    |new_span, added_words| {
                        combined_span = carriers
                            .carrier(message.payload_root)
                            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?
                            .0
                            .map(|original_span| original_span.prepare_append(new_span))
                            .transpose()?;
                        let total =
                            carriers.prepare_copy_words(message.payload_root, added_words)?;
                        if !had_original_span {
                            reserve_fragment_slot()?;
                        }
                        total_fragment_words = Some(total);
                        Ok(())
                    },
                ) {
                Ok(commit) => commit,
                Err(mut failure) => {
                    message_progress.push(progress);
                    failure.retirement_incident |= retirement_incident;
                    return Err(RegionSetLiteralMessageCopyFailure {
                        failure,
                        message_progress: message_progress.into_boxed_slice(),
                    });
                }
            };
            let committed_span = combined_span.or(commit.fragment_span);
            let (Some(committed_span), Some(total_fragment_words)) =
                (committed_span, total_fragment_words)
            else {
                unreachable!("a copied CLA payload prepares its carrier receipt before swap")
            };
            carriers.publish_copy(message.payload_root, committed_span, total_fragment_words);
            vheap.young_binary_words = commit.report.replacement_young_binary_words;
            vheap.old_binary_words = commit.report.replacement_old_binary_words;
            retirement_incident |= commit.retirement_incident;
            if let Some(rewritten) = &commit.rewritten_existing_roots {
                roots.copy_from_slice(rewritten);
            }
            let mut heap_observation_workspace = commit.heap_observation_workspace;
            assert_eq!(
                commit.exported_roots.len(),
                grafts.len(),
                "a prepared CLA cohort retains one output for each graft"
            );
            for (graft, copied) in grafts.iter().zip(commit.exported_roots.iter().copied()) {
                match graft.slot {
                    MessageLiteralSlot::Root(index) => roots[index] = copied,
                    MessageLiteralSlot::Descriptor { index, child } => {
                        self.graft_unread_descriptor_field(index, child, copied);
                    }
                    MessageLiteralSlot::Direct { space, index } => {
                        self.graft_unread_literal_field(space, index, copied);
                    }
                }
            }
            if grafts.iter().any(|graft| {
                matches!(
                    graft.slot,
                    MessageLiteralSlot::Descriptor { .. } | MessageLiteralSlot::Direct { .. }
                )
            }) {
                self.refresh_heap_word_stock_with_workspace(
                    heap_observation_workspace
                        .as_mut()
                        .expect("unread field grafts pre-admit their exact census workspace"),
                );
            }
            progress.copy_committed = true;
            message_progress.push(progress);
            if completed_message_reaches_budget(
                progress,
                message_index == 0 && already_scanned.is_some(),
                message_index + 1 < messages.len(),
                &mut budget,
                &mut raw_spent,
            ) {
                return Ok(RegionSetLiteralReleaseCommit {
                    retirement_incident,
                    message_progress: message_progress.into_boxed_slice(),
                    budget_yield: true,
                });
            }
        }

        Ok(RegionSetLiteralReleaseCommit {
            retirement_incident,
            message_progress: message_progress.into_boxed_slice(),
            budget_yield: false,
        })
    }

    /// Inspect real resident references after the original unread edge copies.
    ///
    /// Complete root values and every allocated ordinary object's fields count,
    /// including unreachable resident garbage. Immutable-origin object bodies
    /// belong to their original global backing and are not process references.
    ///
    /// # Errors
    /// Returns an unready source, foreign root, or malformed owner storage.
    #[doc(hidden)]
    pub fn contains_retired_persistent_literal_references(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        release: &super::super::super::persistent_term_store::ResidentPersistentTermRelease,
    ) -> Result<bool, RegionSetCollectionRejection> {
        let Some(area) = release.area() else {
            return Ok(false);
        };
        self.contains_retired_literal_area_references(lease, roots, area)
    }

    /// Inspect real resident references to one exact retired literal area.
    #[doc(hidden)]
    pub fn contains_retired_literal_area_references(
        &self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        area: &ResidentLiteralArea,
    ) -> Result<bool, RegionSetCollectionRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetCollectionRejection::TermDomain)?;
        if !area.is_retiring()
            || area.outstanding_admissions() != 0
            || !area.belongs_to_vm(&lease.vm_identity_domain())
        {
            return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
        }
        let source = LiveB5Source::open(self).map_err(map_production_collection_rejection)?;
        let selected = |word| {
            source
                .literal_origins
                .iter()
                .any(|entry| entry.word == word && entry.origin.matches_literal_area(area))
        };
        for (index, root) in roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|rejection| RegionSetCollectionRejection::Root { index, rejection })?;
            if selected(root) {
                return Ok(true);
            }
        }
        for (space, len) in [
            (DirectSpace::Young, source.descriptor.young_len),
            (DirectSpace::Old, source.descriptor.old_len),
        ] {
            let mut index = 0;
            while index < len {
                let word = source
                    .direct_root_word(space, index)
                    .map_err(map_production_collection_rejection)?;
                let end = direct_object_end(&source, space, index)
                    .map_err(map_production_collection_rejection)?;
                if !source
                    .literal_origins
                    .iter()
                    .any(|entry| entry.word == word)
                {
                    let first = match source
                        .start(space, index)
                        .map_err(map_production_collection_rejection)?
                    {
                        DirectStartShape::Cons => Some(index),
                        DirectStartShape::Boxed => {
                            let header = source
                                .word(space, index)
                                .map_err(map_production_collection_rejection)?
                                .decode_control()
                                .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?;
                            match header {
                                ObjectStorageControl::Header(header)
                                    if header.kind() == ObjectKind::Tuple =>
                                {
                                    Some(index + 1)
                                }
                                ObjectStorageControl::Header(header)
                                    if header.kind() == ObjectKind::FlatMap =>
                                {
                                    super::detach::direct_flat_map_shape(&source, space, index)
                                        .map_err(|_| {
                                            RegionSetCollectionRejection::OwnerStorageInvariant
                                        })?;
                                    Some(index + 2)
                                }
                                _ => None,
                            }
                        }
                        _ => return Err(RegionSetCollectionRejection::OwnerStorageInvariant),
                    };
                    if let Some(first) = first {
                        for child in first..end {
                            let child = source
                                .word(space, child)
                                .map_err(map_production_collection_rejection)?
                                .decode_execution()
                                .map_err(|_| RegionSetCollectionRejection::OwnerStorageInvariant)?;
                            if selected(child) {
                                return Ok(true);
                            }
                        }
                    }
                }
                index = end;
            }
        }
        for index in 0..source.descriptor.cold_len {
            let borrowed = source.literal_origins.iter().any(|entry| {
                matches!(entry.word.decode(), Ok(DecodedExecutionWord::External(reference))
                    if reference.owner_slot() as usize == index + 1)
            });
            if borrowed {
                continue;
            }
            let mut found = false;
            Self::visit_unread_descriptor_fields(&source, index, |_, fields| {
                found |= fields.iter().copied().any(selected);
                Ok(())
            })
            .map_err(|rejection| match rejection {
                FragmentHeapCopyRejection::Allocation => {
                    RegionSetCollectionRejection::AllocationFailure
                }
                _ => RegionSetCollectionRejection::OwnerStorageInvariant,
            })?;
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Retire the target's source bindings after its actual values are gone.
    ///
    /// The scan includes roots, every initialized direct allocation, and
    /// term-bearing cold fields. If none refer to this area, this operation
    /// drops its remaining origin metadata without allocating or collecting.
    /// The returned boolean is true only while an actual resident value still
    /// refers to the area; area ownership held by origin metadata alone is
    /// removed before returning false.
    ///
    /// # Errors
    /// Returns source, root, storage, or allocation refusal without removing
    /// any source binding.
    #[doc(hidden)]
    pub fn retire_unreferenced_literal_area_bindings(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        area: &ResidentLiteralArea,
    ) -> Result<bool, RegionSetCollectionRejection> {
        if self.contains_retired_literal_area_references(lease, roots, area)? {
            return Ok(true);
        }
        let core = self
            .core
            .as_deref_mut()
            .ok_or(RegionSetCollectionRejection::OwnerStorageInvariant)?;
        core.literal_origins
            .retain(|entry| !entry.origin.matches_literal_area(area));
        Ok(false)
    }

    /// Copy only this retired binding's edges in actual unread messages.
    ///
    /// Each index pair is one original payload and its optional live trace label.
    /// Resident Heap shells remain for the ordinary literal-release Major.
    /// A successful append immediately rewrites the complete roots and grafts
    /// its prevalidated edge. Later refusal retains that safe completed prefix.
    /// The caller must publish the supplied roots and settle the supplied
    /// original virtual-heap base even when this returns an error. Each
    /// successful append advances that base through its actual install report.
    /// No process collection or policy limit is settled here.
    ///
    /// # Errors
    /// Returns source, root, graph, or allocation refusal with the owner installed.
    #[doc(hidden)]
    pub fn copy_retired_message_literals(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        messages: &[(usize, Option<usize>)],
        vheap: &mut RegionSetFragmentInstallVHeapBase,
        release: &super::super::super::persistent_term_store::ResidentPersistentTermRelease,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetFragmentInstallFailure> {
        self.copy_retired_message_literals_inner(
            lease,
            roots,
            messages,
            vheap,
            release,
            #[cfg(test)]
            None,
        )
    }

    #[cfg(test)]
    pub(super) fn copy_retired_message_literals_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        messages: &[(usize, Option<usize>)],
        vheap: &mut RegionSetFragmentInstallVHeapBase,
        release: &super::super::super::persistent_term_store::ResidentPersistentTermRelease,
        after: usize,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetFragmentInstallFailure> {
        self.copy_retired_message_literals_inner(
            lease,
            roots,
            messages,
            vheap,
            release,
            Some(after),
        )
    }

    fn copy_retired_message_literals_inner(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut [ExecutionWord],
        messages: &[(usize, Option<usize>)],
        vheap: &mut RegionSetFragmentInstallVHeapBase,
        release: &super::super::super::persistent_term_store::ResidentPersistentTermRelease,
        #[cfg(test)] fail_after: Option<usize>,
    ) -> Result<RegionSetLiteralReleaseCommit, RegionSetFragmentInstallFailure> {
        let mut retirement_incident = false;
        let result = (|| {
            let identity = self
                .root_scan_identity(lease)
                .map_err(FragmentHeapCopyRejection::TermDomain)?;
            if release.is_published()
                || !release
                    .source()
                    .root
                    .belongs_to_vm(&lease.vm_identity_domain())
            {
                return Err(FragmentHeapCopyRejection::InvalidRoot);
            }
            for root in roots.iter().copied() {
                self.shallow_validate_root_word(&identity, root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?;
            }
            let grafts = self.prepare_unread_literal_grafts(roots, messages, release)?;
            #[cfg(test)]
            let grafts = grafts.into_iter().enumerate();
            for graft in grafts {
                #[cfg(test)]
                let (copied_prefix, graft) = graft;
                let mut existing = Vec::new();
                existing
                    .try_reserve_exact(roots.len())
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                existing.extend_from_slice(roots);
                let selected = release
                    .source()
                    .root
                    .select_internal_root(graft.source_root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?;
                let selected = crate::OwnedTerm {
                    storage:
                        super::super::super::fragment_lifecycle::OwnedTermStorage::FragmentRoot(
                            selected,
                        ),
                };
                let prepared = crate::OwnedTerm::prepare_same_vm_process_import_batch(
                    {
                        let mut roles = Vec::new();
                        roles
                            .try_reserve_exact(1)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        roles.push(selected);
                        roles
                    },
                    |_| -> Result<AtomIndex, core::convert::Infallible> {
                        unreachable!("a selected boxed root has no portable atom role")
                    },
                )
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?
                .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(0)));
                let prepared = if matches!(
                    graft.slot,
                    MessageLiteralSlot::Descriptor { .. } | MessageLiteralSlot::Direct { .. }
                ) {
                    prepared.with_post_import_heap_observation()
                } else {
                    prepared
                };
                #[cfg(test)]
                let fault = (fail_after == Some(copied_prefix)).then_some(
                    OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
                );
                #[cfg(test)]
                let commit = match fault {
                    Some(fault) => self
                        .install_prepared_same_vm_owned_term_import_batch_with_fault(
                            lease,
                            existing.into_boxed_slice(),
                            prepared,
                            *vheap,
                            fault,
                        ),
                    None => self.install_prepared_same_vm_owned_term_import_batch(
                        lease,
                        existing.into_boxed_slice(),
                        prepared,
                        *vheap,
                    ),
                };
                #[cfg(not(test))]
                let commit = self.install_prepared_same_vm_owned_term_import_batch(
                    lease,
                    existing.into_boxed_slice(),
                    prepared,
                    *vheap,
                );
                let commit = match commit {
                    Ok(commit) => commit,
                    Err(failure) => return Ok(Err(failure)),
                };
                // Settle the same original import receipt before another edge
                // can refuse. The GC owner publishes this base even on Err.
                vheap.young_binary_words = commit.report.replacement_young_binary_words;
                vheap.old_binary_words = commit.report.replacement_old_binary_words;
                retirement_incident |= commit.retirement_incident;
                if let Some(rewritten) = &commit.rewritten_existing_roots {
                    roots.copy_from_slice(rewritten);
                }
                let copied = commit.exported_roots[0];
                let mut heap_observation_workspace = commit.heap_observation_workspace;
                match graft.slot {
                    MessageLiteralSlot::Root(index) => roots[index] = copied,
                    MessageLiteralSlot::Descriptor { index, child } => {
                        self.graft_unread_descriptor_field(index, child, copied);
                        self.refresh_heap_word_stock_with_workspace(
                            heap_observation_workspace.as_mut().expect(
                                "unread field grafts pre-admit their exact census workspace",
                            ),
                        );
                    }
                    MessageLiteralSlot::Direct { space, index } => {
                        self.graft_unread_literal_field(space, index, copied);
                        self.refresh_heap_word_stock_with_workspace(
                            heap_observation_workspace.as_mut().expect(
                                "unread field grafts pre-admit their exact census workspace",
                            ),
                        );
                    }
                }
            }
            Ok(Ok(()))
        })();
        match result {
            Ok(Ok(())) => Ok(RegionSetLiteralReleaseCommit {
                retirement_incident,
                message_progress: Box::new([]),
                budget_yield: false,
            }),
            Ok(Err(mut failure)) => {
                failure.retirement_incident |= retirement_incident;
                Err(failure)
            }
            Err(rejection) => Err(RegionSetFragmentInstallFailure {
                rejection: map_fragment_install_rejection(rejection),
                retirement_incident,
            }),
        }
    }

    fn prepare_unread_literal_area_grafts(
        &self,
        roots: &[ExecutionWord],
        message: RegionSetLiteralMessageRoots,
        original_span: Option<&RegionSetLiteralAreaFragmentSpan>,
        area: &ResidentLiteralArea,
    ) -> Result<(Vec<MessageLiteralGraft>, usize), FragmentHeapCopyRejection> {
        if message.payload_root >= roots.len()
            || message
                .label_root
                .is_some_and(|label_root| label_root >= roots.len())
        {
            return Err(FragmentHeapCopyRejection::InvalidRoot);
        }
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_fragment_relocation_rejection)?;
        let mut grafts = Vec::new();
        for index in core::iter::once(message.payload_root).chain(message.label_root) {
            Self::push_unread_area_graft(
                &source,
                area,
                roots[index],
                MessageLiteralSlot::Root(index),
                RelocationWordLocation::Root(index),
                None,
                &mut grafts,
            )?;
        }
        if let Some(span) = original_span {
            super::literal_area_scan::visit_fragment_allocations(
                &source,
                span,
                map_fragment_relocation_rejection,
                |allocation| {
                    match allocation {
                        super::literal_area_scan::FragmentAllocation::Direct {
                            start, end, ..
                        } => {
                            let mut fields = Vec::new();
                            fields
                                .try_reserve_exact(end - start)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            super::literal_area_scan::visit_direct_allocation_fields(
                                &source,
                                DirectSpace::Young,
                                start,
                                end,
                                |field| {
                                    fields.push(field);
                                    Ok(())
                                },
                            )
                            .map_err(map_fragment_relocation_rejection)?;
                            for field in fields {
                                match field {
                                    DirectMapAllocationField::PublicValue { location, value } => {
                                        let RelocationWordLocation::Direct { space, index } =
                                            location
                                        else {
                                            return Err(
                                                FragmentHeapCopyRejection::InvalidReference,
                                            );
                                        };
                                        Self::push_unread_area_graft(
                                            &source,
                                            area,
                                            value,
                                            MessageLiteralSlot::Direct { space, index },
                                            location,
                                            None,
                                            &mut grafts,
                                        )?;
                                    }
                                    DirectMapAllocationField::PrivateMapLink {
                                        location,
                                        target,
                                    } => {
                                        if let DirectMapAllocationLink::LiteralArea {
                                            reference,
                                            generation,
                                            kind,
                                        } = target
                                        {
                                            let RelocationWordLocation::Direct { space, index } =
                                                location
                                            else {
                                                return Err(
                                                    FragmentHeapCopyRejection::InvalidReference,
                                                );
                                            };
                                            let word = ExecutionWord::external(
                                                reference.kind(),
                                                reference.owner_slot(),
                                                reference.word_offset(),
                                            )
                                            .map_err(|_| {
                                                FragmentHeapCopyRejection::InvalidReference
                                            })?;
                                            Self::push_unread_area_graft(
                                                &source,
                                                area,
                                                word,
                                                MessageLiteralSlot::Direct { space, index },
                                                location,
                                                Some((generation, kind)),
                                                &mut grafts,
                                            )?;
                                        }
                                    }
                                }
                            }
                        }
                        super::literal_area_scan::FragmentAllocation::Cold { index, .. } => {
                            Self::visit_unread_descriptor_fields(
                                &source,
                                index,
                                |block, children| {
                                    if block != index {
                                        return Err(FragmentHeapCopyRejection::InvalidReference);
                                    }
                                    for (child, word) in children.iter().copied().enumerate() {
                                        let one_based_slot = NonZeroU32::new(
                                            u32::try_from(index + 1)
                                                .map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                                        )
                                        .ok_or(FragmentHeapCopyRejection::Capacity)?;
                                        Self::push_unread_area_graft(
                                            &source,
                                            area,
                                            word,
                                            MessageLiteralSlot::Descriptor { index, child },
                                            RelocationWordLocation::DescriptorChild {
                                                one_based_slot,
                                                index: child,
                                            },
                                            None,
                                            &mut grafts,
                                        )?;
                                    }
                                    Ok(())
                                },
                            )?;
                        }
                    }
                    Ok(())
                },
            )?;
        }
        let mut literal_semantic_words = 0usize;
        for graft in &grafts {
            let words = Self::unread_area_graft_semantic_words(&source, area, graft)?;
            literal_semantic_words = literal_semantic_words
                .checked_add(
                    usize::try_from(words).map_err(|_| FragmentHeapCopyRejection::Capacity)?,
                )
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
        }
        Ok((grafts, literal_semantic_words))
    }

    fn push_unread_area_graft(
        source: &LiveB5Source<'_>,
        selected_area: &ResidentLiteralArea,
        word: ExecutionWord,
        slot: MessageLiteralSlot,
        location: RelocationWordLocation,
        private_link: Option<(DescriptorSlotGeneration, DirectMapAllocationKind)>,
        grafts: &mut Vec<MessageLiteralGraft>,
    ) -> Result<(), FragmentHeapCopyRejection> {
        if private_link.is_none()
            && let Some(origin) = source.literal_origins.iter().find(|entry| {
                entry.word == word && entry.origin.matches_literal_area(selected_area)
            })
        {
            let root = origin.source_root;
            if selected_area.select_internal_root(root).is_none()
                || selected_area
                    .fragment_storage()
                    .is_private_map_allocation(root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
            {
                return Err(FragmentHeapCopyRejection::InvalidRoot);
            }
            grafts
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            grafts.push(MessageLiteralGraft {
                slot,
                source_root: root,
                private_map_kind: None,
                private_reference: None,
            });
            return Ok(());
        }
        let DecodedExecutionWord::External(reference) = word
            .decode()
            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
        else {
            return Ok(());
        };
        let index = usize::try_from(
            reference
                .owner_slot()
                .checked_sub(1)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?,
        )
        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
        let (_, plan, _) = source
            .record_pointer(index)
            .map_err(map_fragment_relocation_rejection)?;
        if plan.kind != DescriptorRecordKind::ResidentLiteralArea {
            return Ok(());
        }
        let (binding, area) = source
            .literal_area_binding(reference, location)
            .map_err(map_fragment_relocation_rejection)?;
        if !area.same_source(selected_area) {
            return Ok(());
        }
        let root = area
            .resolve_external_root(reference)
            .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
        if let Some((generation, kind)) = private_link {
            if generation != binding.generation
                || !area
                    .fragment_storage()
                    .is_private_map_allocation(root)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
            {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
            LiteralAreaMapAllocationView::at(source, reference, kind, location)
                .map_err(map_fragment_relocation_rejection)?;
        } else if let Some(kind) =
            LiteralAreaMapAllocationView::public_value_kind(source, reference, location)
                .map_err(map_fragment_relocation_rejection)?
        {
            LiteralAreaMapAllocationView::at(source, reference, kind, location)
                .map_err(map_fragment_relocation_rejection)?;
        } else {
            LiteralAreaObjectView::at(source, reference, location)
                .map_err(map_fragment_relocation_rejection)?;
        }
        grafts
            .try_reserve(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        grafts.push(MessageLiteralGraft {
            slot,
            source_root: root,
            private_map_kind: private_link.map(|(_, kind)| kind),
            private_reference: private_link.map(|_| reference),
        });
        Ok(())
    }

    fn unread_area_graft_semantic_words(
        source: &LiveB5Source<'_>,
        area: &ResidentLiteralArea,
        graft: &MessageLiteralGraft,
    ) -> Result<u64, FragmentHeapCopyRejection> {
        let Some(kind) = graft.private_map_kind else {
            return area
                .internal_public_semantic_words(&[graft.source_root])
                .map_err(FragmentHeapCopyRejection::MapSemantics)?
                .ok_or(FragmentHeapCopyRejection::InvalidRoot);
        };
        let reference = graft
            .private_reference
            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
        let mut pending = Vec::new();
        pending
            .try_reserve_exact(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        pending.push((reference, kind));
        let mut visited = Vec::new();
        let mut public_roots = Vec::new();
        let mut words = 0_u64;
        while let Some((reference, kind)) = pending.pop() {
            let root = area
                .resolve_external_root(reference)
                .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
            if visited.contains(&root) {
                continue;
            }
            visited
                .try_reserve(1)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            visited.push(root);
            let location = RelocationWordLocation::Root(0);
            let view = LiteralAreaMapAllocationView::at(source, reference, kind, location)
                .map_err(map_fragment_relocation_rejection)?;
            words = words
                .checked_add(
                    view.semantic_words()
                        .map_err(map_fragment_relocation_rejection)?,
                )
                .ok_or(FragmentHeapCopyRejection::Capacity)?;
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(view.physical_words())
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            view.visit_fields(
                |field| {
                    fields.push(field);
                    Ok(())
                },
                location,
            )
            .map_err(map_fragment_relocation_rejection)?;
            for field in fields {
                match field {
                    LiteralAreaMapAllocationField::PrivateMapLink { reference, kind } => {
                        pending
                            .try_reserve(1)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        pending.push((reference, kind));
                    }
                    LiteralAreaMapAllocationField::PublicValue { value } => {
                        let DecodedExecutionWord::External(reference) = value
                            .decode()
                            .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?
                        else {
                            continue;
                        };
                        let (_, bound_area) = source
                            .literal_area_binding(reference, location)
                            .map_err(map_fragment_relocation_rejection)?;
                        if !bound_area.same_source(area) {
                            return Err(FragmentHeapCopyRejection::InvalidReference);
                        }
                        let root = area
                            .resolve_external_root(reference)
                            .ok_or(FragmentHeapCopyRejection::InvalidReference)?;
                        public_roots
                            .try_reserve(1)
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        public_roots.push(root);
                    }
                }
            }
        }
        let public_words = area
            .internal_public_semantic_words(&public_roots)
            .map_err(FragmentHeapCopyRejection::MapSemantics)?
            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
        words
            .checked_add(public_words)
            .ok_or(FragmentHeapCopyRejection::Capacity)
    }

    fn prepare_unread_literal_grafts(
        &self,
        roots: &[ExecutionWord],
        messages: &[(usize, Option<usize>)],
        release: &super::super::super::persistent_term_store::ResidentPersistentTermRelease,
    ) -> Result<Vec<MessageLiteralGraft>, FragmentHeapCopyRejection> {
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_fragment_relocation_rejection)?;
        let mut grafts = Vec::new();
        for message in messages {
            let (payload, label) = *message;
            if payload >= roots.len() || label.is_some_and(|label| label >= roots.len()) {
                return Err(FragmentHeapCopyRejection::InvalidRoot);
            }
            let mut pending = Vec::new();
            let mut visited = Vec::new();
            let mut visited_cold = Vec::new();
            pending
                .try_reserve_exact(1 + usize::from(label.is_some()))
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            for index in core::iter::once(payload).chain(label) {
                pending.push((roots[index], MessageLiteralSlot::Root(index)));
            }
            while let Some((word, slot)) = pending.pop() {
                if let Some(origin) = source.literal_origins.iter().find(|origin| {
                    origin.word == word && origin.origin.matches_persistent_source(release.source())
                }) {
                    grafts
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    grafts.push(MessageLiteralGraft {
                        slot,
                        source_root: origin.source_root,
                        private_map_kind: None,
                        private_reference: None,
                    });
                    continue;
                }
                let decoded = word
                    .decode()
                    .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
                if let DecodedExecutionWord::External(reference) = decoded {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(map_fragment_relocation_rejection)?;
                    let index = (reference.owner_slot() - 1) as usize;
                    let (slot, _, _) = source
                        .record_pointer(index)
                        .map_err(map_fragment_relocation_rejection)?;
                    if slot.placement != HeapObjectPlacement::Fragment
                        || visited_cold.contains(&index)
                    {
                        continue;
                    }
                    visited_cold
                        .try_reserve(1)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                    visited_cold.push(index);
                    Self::visit_unread_descriptor_fields(&source, index, |block, children| {
                        if block != index {
                            if visited_cold.contains(&block) {
                                return Ok(());
                            }
                            visited_cold
                                .try_reserve(1)
                                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                            visited_cold.push(block);
                        }
                        pending
                            .try_reserve(children.len())
                            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                        for (child, word) in children.iter().copied().enumerate() {
                            pending.push((
                                word,
                                MessageLiteralSlot::Descriptor {
                                    index: block,
                                    child,
                                },
                            ));
                        }
                        Ok(())
                    })?;
                    continue;
                }
                let DecodedExecutionWord::Direct(reference) = decoded else {
                    continue;
                };
                let (space, index, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(map_fragment_relocation_rejection)?;
                if source
                    .start_metadata(space, index)
                    .map_err(map_fragment_relocation_rejection)?
                    .placement
                    != HeapObjectPlacement::Fragment
                    || visited.contains(&(space, index))
                {
                    continue;
                }
                visited
                    .try_reserve(1)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                visited.push((space, index));
                let first = match kind {
                    DirectKind::Cons => index,
                    DirectKind::Boxed => {
                        let header = match source
                            .word(space, index)
                            .map_err(map_fragment_relocation_rejection)?
                            .decode_control()
                        {
                            Ok(ObjectStorageControl::Header(header)) => header,
                            _ => return Err(FragmentHeapCopyRejection::InvalidReference),
                        };
                        if header.kind() != ObjectKind::Tuple {
                            continue;
                        }
                        index + 1
                    }
                };
                let end = direct_object_end(&source, space, index)
                    .map_err(map_fragment_relocation_rejection)?;
                pending
                    .try_reserve(end - first)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                for index in first..end {
                    let child = source
                        .word(space, index)
                        .map_err(map_fragment_relocation_rejection)?
                        .decode_execution()
                        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
                    pending.push((child, MessageLiteralSlot::Direct { space, index }));
                }
            }
        }
        Ok(grafts)
    }
}
