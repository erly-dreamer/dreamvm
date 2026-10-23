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
}

impl RegionSetOwner {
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
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetCollectionRejection::TermDomain)?;
        if release.is_published()
            || !release
                .source()
                .root
                .belongs_to_vm(&lease.vm_identity_domain())
        {
            return Err(RegionSetCollectionRejection::LiteralSourceNotReady);
        }
        let source = LiveB5Source::open(self).map_err(map_production_collection_rejection)?;
        let selected = |word| {
            source.literal_origins.iter().any(|entry| {
                entry.word == word && entry.origin.matches_persistent_source(release.source())
            })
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
