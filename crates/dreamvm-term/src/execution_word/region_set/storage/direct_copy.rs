//! Lexical graph copy into the original canonical nonmoving tail writer.
use super::*;

/// One staged copy lent only while both original graph owners remain borrowed.
/// Dropping this loan leaves the destination unchanged.
#[doc(hidden)]
pub struct RegionSetGraphCopyCommitLoan<'a> {
    destination: &'a mut RegionSetOwner,
    _source: &'a RegionSetOwner,
    lease: &'a SchedulerTermLease,
    tail: PreparedTermBuildTail<'static>,
    cohort_outputs: Box<[ExecutionWord]>,
    exported_root: ExecutionWord,
    constructed_objects: usize,
    constructed_words: usize,
    allocation_words: usize,
    replacement_young_binary_words: usize,
    binary_base: RegionSetFragmentInstallVHeapBase,
}

impl RegionSetGraphCopyCommitLoan<'_> {
    /// Consume the original staged tail inside guarded arrival admission.
    /// This operation allocates no storage.
    /// # Errors
    /// Returns a closed-domain or publication refusal before any write.
    #[doc(hidden)]
    pub fn commit(self) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        self.destination
            .validate_term_publication(self.lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        self.destination.commit_prepared_term_tail(self.tail);
        Ok(RegionSetTermBuildCommit {
            cohort_outputs: Some(self.cohort_outputs),
            rewritten_existing_roots: None,
            exported_root: self.exported_root,
            constructed_objects: self.constructed_objects,
            constructed_words: self.constructed_words,
            allocation_words: self.allocation_words,
            replacement_young_binary_words: self.replacement_young_binary_words,
            replacement_old_binary_words: self.binary_base.old_binary_words,
            retirement_incident: false,
        })
    }
}

#[derive(Clone, Copy)]
enum GraphCopyNodePlacement {
    Direct {
        offset: usize,
        kind: DirectKind,
        span: usize,
    },
    Cold {
        ordinal: usize,
        kind: DescriptorRecordKind,
    },
}

fn graph_copy_word(
    source: &LiveB5Source<'_>,
    traversal: &RegionSetDetachTraversal,
    node_words: &[ExecutionWord],
    word: ExecutionWord,
) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    match word.decode().map_err(|_| invalid())? {
        DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::Nil => Ok(word),
        DecodedExecutionWord::NonValue => return Err(invalid()),
        DecodedExecutionWord::Direct(reference) => {
            let (space, index, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?;
            let ordinal = *traversal
                .index
                .get(&RegionSetDetachCoordinate::Direct { space, index })
                .ok_or_else(invalid)?;
            node_words.get(ordinal).copied().ok_or_else(invalid)
        }
        DecodedExecutionWord::External(reference) => {
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?;
            let slot_index = usize::try_from(reference.owner_slot() - 1).map_err(|_| invalid())?;
            let (slot, _, _) = source.record_pointer(slot_index).map_err(|_| invalid())?;
            let ordinal = *traversal
                .index
                .get(&RegionSetDetachCoordinate::Descriptor {
                    slot_index,
                    slot_generation: slot.generation,
                })
                .ok_or_else(invalid)?;
            node_words.get(ordinal).copied().ok_or_else(invalid)
        }
    }
}

struct PreparedGraphCopyTail {
    tail: PreparedTermBuildTail<'static>,
    cohort_outputs: Box<[ExecutionWord]>,
    exported_root: ExecutionWord,
    constructed_objects: usize,
    constructed_words: usize,
    allocation_words: usize,
    replacement_young_binary_words: usize,
}

fn prepare_graph_copy_tail(
    source_owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    roots: &[ExecutionWord],
    traversal: &RegionSetDetachTraversal,
    source: &LiveB5Source<'_>,
    target: &LiveB5Source<'_>,
    binary_base: RegionSetFragmentInstallVHeapBase,
) -> Result<Option<PreparedGraphCopyTail>, RegionSetTermBuildRejection> {
    let mut placements = BuildVec::new_in(capture_allocator());
    placements
        .try_reserve_exact(traversal.nodes.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let mut direct_words = 0usize;
    let mut cold_descriptors = 0usize;
    let mut allocation_words = 0usize;
    for node in &traversal.nodes {
        let placement = match node.shape {
            FragmentObjectShape::Cons => {
                let offset = direct_words;
                direct_words = direct_words
                    .checked_add(2)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                allocation_words = allocation_words
                    .checked_add(2)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                GraphCopyNodePlacement::Direct {
                    offset,
                    kind: DirectKind::Cons,
                    span: 2,
                }
            }
            FragmentObjectShape::Tuple => {
                let span = node.source_span;
                if span == 0 {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let offset = direct_words;
                direct_words = direct_words
                    .checked_add(span)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                allocation_words = allocation_words
                    .checked_add(span)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                GraphCopyNodePlacement::Direct {
                    offset,
                    kind: DirectKind::Boxed,
                    span,
                }
            }
            FragmentObjectShape::Pid | FragmentObjectShape::Ref => {
                let ordinal = cold_descriptors;
                cold_descriptors = cold_descriptors
                    .checked_add(1)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                GraphCopyNodePlacement::Cold {
                    ordinal,
                    kind: if node.shape == FragmentObjectShape::Pid {
                        DescriptorRecordKind::ResidentPid
                    } else {
                        DescriptorRecordKind::ResidentRef
                    },
                }
            }
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        placements.push(placement);
    }

    let descriptor = target.descriptor;
    let young_end = descriptor
        .young_len
        .checked_add(direct_words)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let cold_end = descriptor
        .cold_len
        .checked_add(cold_descriptors)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    if young_end > descriptor.young_capacity || cold_end > descriptor.cold_capacity {
        return Ok(None);
    }

    let record_end = if cold_descriptors == 0 {
        target.allocation.size()
    } else if descriptor.cold_len == 0 {
        target.direct.through_cold_slots.size()
    } else {
        let (_, last, _) = target
            .record_pointer(descriptor.cold_len - 1)
            .map_err(map_term_build_relocation_rejection)?;
        last.offset
            .checked_add(last.kind.layout().size())
            .ok_or(RegionSetTermBuildRejection::Capacity)?
            .max(target.direct.through_cold_slots.size())
    };
    let mut layout = Layout::from_size_align(record_end, target.allocation.align())
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
    let mut record_plans = BuildVec::new_in(capture_allocator());
    record_plans
        .try_reserve_exact(cold_descriptors)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for placement in &placements {
        let GraphCopyNodePlacement::Cold { kind, .. } = placement else {
            continue;
        };
        if target.allocation.align() < kind.layout().align() {
            return Ok(None);
        }
        let (next, offset) = layout
            .extend(kind.layout())
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        layout = next;
        record_plans.push(DescriptorRecordPlan {
            kind: *kind,
            offset,
        });
    }
    if layout.pad_to_align().size() > target.allocation.size() {
        return Ok(None);
    }
    if record_plans.len() != cold_descriptors {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    // The traversal is still an immutable current-source loan. Every target
    // word and start byte is checked before the canonical writer can publish.
    for index in descriptor.young_len..young_end {
        if target
            .start(DirectSpace::Young, index)
            .map_err(map_term_build_relocation_rejection)?
            != DirectStartShape::Vacant
            || !matches!(
                target
                    .word(DirectSpace::Young, index)
                    .map_err(map_term_build_relocation_rejection)?
                    .decode_control(),
                Ok(ObjectStorageControl::Uninitialized)
            )
        {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
    }

    // Match the generic plan's identity ordering: qualify every internal
    // identity first, then retain external identities only after the complete
    // cohort has passed this validation pass.
    for node in &traversal.nodes {
        match node.shape {
            FragmentObjectShape::Pid => {
                let foreign_internal_identity = source_owner
                    .with_owner_term_ref(node.word, |term| {
                        term.with_pid(|identity| {
                            identity
                                .internal_domain()
                                .is_some_and(|domain| !target.marker().belongs_to_vm(domain))
                        })
                    })
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                if foreign_internal_identity {
                    return Err(RegionSetTermBuildRejection::PidIdentity);
                }
            }
            FragmentObjectShape::Ref => {
                let foreign_internal_identity = source_owner
                    .with_owner_term_ref(node.word, |term| {
                        term.with_ordinary_ref(|identity| {
                            identity
                                .internal_domain()
                                .is_some_and(|domain| !target.marker().belongs_to_vm(domain))
                        })
                    })
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                if foreign_internal_identity {
                    return Err(RegionSetTermBuildRejection::RefIdentity);
                }
            }
            FragmentObjectShape::Cons | FragmentObjectShape::Tuple => {}
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        }
    }
    let vm = lease.vm_identity_domain();
    if !target.marker().belongs_to_vm(&vm) {
        return Err(RegionSetTermBuildRejection::TermDomain(
            TermDomainClockRejection::DomainMismatch,
        ));
    }

    let mut node_words = BuildVec::new_in(capture_allocator());
    node_words
        .try_reserve_exact(placements.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for placement in &placements {
        let word = match placement {
            GraphCopyNodePlacement::Direct { offset, kind, .. } => {
                let index = descriptor
                    .young_len
                    .checked_add(*offset)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let pointer = destination_direct_pointer(
                    target.base,
                    &target.direct,
                    DirectSpace::Young,
                    index,
                )
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                ExecutionWord::direct(pointer, *kind)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            }
            GraphCopyNodePlacement::Cold { ordinal, .. } => {
                let one_based_slot = descriptor
                    .cold_len
                    .checked_add(*ordinal)
                    .and_then(|slot| slot.checked_add(1))
                    .and_then(|slot| u32::try_from(slot).ok())
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            }
        };
        node_words.push(word);
    }

    let mut words = BuildVec::new_in(capture_allocator());
    words
        .try_reserve_exact(direct_words)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let mut starts = BuildVec::new_in(capture_allocator());
    starts
        .try_reserve_exact(direct_words)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let mut records = BuildVec::new_in(capture_allocator());
    records
        .try_reserve_exact(cold_descriptors)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;

    for (node_index, node) in traversal.nodes.iter().enumerate() {
        match placements[node_index] {
            GraphCopyNodePlacement::Direct {
                offset,
                kind: DirectKind::Cons,
                span: 2,
            } => {
                let (space, source_index) = node
                    .direct_coordinate()
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                if words.len() != offset {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                for field in 0..2 {
                    let source_word = source
                        .word(space, source_index + field)
                        .map_err(map_term_build_relocation_rejection)?
                        .decode_execution()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let copied = graph_copy_word(source, traversal, &node_words, source_word)?;
                    words.push(ObjectStorageWord::execution(copied));
                }
                starts.extend([DirectStartShape::Cons, DirectStartShape::Interior]);
            }
            GraphCopyNodePlacement::Direct {
                offset,
                kind: DirectKind::Boxed,
                span,
            } => {
                let (space, source_index) = node
                    .direct_coordinate()
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                if span != node.source_span || span == 0 || words.len() != offset {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let payload_words = span - 1;
                words.push(
                    ObjectStorageWord::header(
                        ObjectKind::Tuple,
                        u64::try_from(payload_words)
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    )
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                );
                for field in 0..payload_words {
                    let source_word = source
                        .word(space, source_index + field + 1)
                        .map_err(map_term_build_relocation_rejection)?
                        .decode_execution()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let copied = graph_copy_word(source, traversal, &node_words, source_word)?;
                    words.push(ObjectStorageWord::execution(copied));
                }
                starts.push(DirectStartShape::Boxed);
                starts.extend(core::iter::repeat_n(
                    DirectStartShape::Interior,
                    payload_words,
                ));
            }
            GraphCopyNodePlacement::Cold { ordinal, kind } => {
                let record_plan = *record_plans
                    .get(ordinal)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                if record_plan.kind != kind || records.len() != ordinal {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let record = match node.shape {
                    FragmentObjectShape::Pid if kind == DescriptorRecordKind::ResidentPid => {
                        let identity = source_owner
                            .with_owner_term_ref(node.word, |term| term.with_pid(Clone::clone))
                            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let identity = identity
                            .retained_in(&vm)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        allocation_words = allocation_words
                            .checked_add(
                                usize::try_from(identity.beam_heap_words())
                                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                            )
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        ResidentDescriptorInput::Pid(ResidentPidDescriptor { identity })
                    }
                    FragmentObjectShape::Ref if kind == DescriptorRecordKind::ResidentRef => {
                        let identity = source_owner
                            .with_owner_term_ref(node.word, |term| {
                                term.with_ordinary_ref(Clone::clone)
                            })
                            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let identity = identity
                            .retained_in(&vm)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        allocation_words = allocation_words
                            .checked_add(
                                usize::try_from(identity.beam_heap_words())
                                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                            )
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        ResidentDescriptorInput::Ref(ResidentRefDescriptor { identity })
                    }
                    _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
                };
                validate_record_extent(
                    record_plan.offset,
                    record_plan.kind.layout(),
                    target.allocation.size(),
                )
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                let slot = ColdDescriptorSlot {
                    generation: DescriptorSlotGeneration::INITIAL,
                    locator: PackedDescriptorRecordLocator::new(kind, record_plan.offset)
                        .map_err(map_term_build_build_rejection)?,
                };
                records.push((
                    record_plan,
                    Some(PreparedTermBuildTailRecord::Resident(record)),
                    slot,
                ));
            }
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        }
    }
    if words.len() != direct_words
        || starts.len() != direct_words
        || records.len() != cold_descriptors
    {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    }

    let mut cohort_outputs = Vec::new();
    cohort_outputs
        .try_reserve_exact(roots.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for root in roots {
        cohort_outputs.push(graph_copy_word(source, traversal, &node_words, *root)?);
    }
    let cohort_outputs = cohort_outputs.into_boxed_slice();
    let exported_root = *cohort_outputs
        .first()
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    let replacement_young_binary_words = binary_base.young_binary_words;
    Ok(Some(PreparedGraphCopyTail {
        tail: PreparedTermBuildTail {
            base: target.base,
            allocation: target.allocation,
            direct: target.direct,
            descriptor,
            young_end,
            cold_end,
            words,
            starts: PreparedTermTailStarts::Owned(starts),
            records,
        },
        cohort_outputs,
        exported_root,
        constructed_objects: traversal.nodes.len(),
        constructed_words: direct_words,
        allocation_words,
        replacement_young_binary_words,
    }))
}

impl RegionSetOwner {
    /// Copy one complete lexical source cohort into this owner's vacant tail.
    /// Unsupported graphs and capacity misses leave both owners unchanged.
    /// The caller must retain each output in its original receiver root holder
    /// before the enclosing distinct-body loan ends.
    ///
    /// # Errors
    /// Returns original domain, graph, allocation or tail qualification refusal
    /// before the first destination write.
    /// # Panics
    /// Panics only if a graph admitted by the canonical source trace violates
    /// its internal object extent or family invariants.
    #[doc(hidden)]
    pub fn with_prepared_resident_graph_copy<R>(
        &mut self,
        source_owner: &Self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        binary_base: RegionSetFragmentInstallVHeapBase,
        callback: impl for<'loan> FnOnce(Option<RegionSetGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        let source_identity = source_owner
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        self.validate_term_publication(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        if roots.is_empty() {
            return Ok(callback(None));
        }
        for root in roots {
            source_owner
                .shallow_validate_root_word(&source_identity, *root)
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        }
        let source = LiveB5Source::open_region_set_detach(source_owner)
            .map_err(map_term_build_relocation_rejection)?;
        let traversal = match trace_region_set_detach_cohort(
            &source,
            roots,
            RegionSetFragmentDetachFaultSelector::default(),
        ) {
            Ok(traversal) => traversal,
            Err(RegionSetFragmentDetachRejection::UnsupportedFamily(_)) => {
                return Ok(callback(None));
            }
            Err(error) => {
                return Err(match error {
                    RegionSetFragmentDetachRejection::AllocationFailure => {
                        RegionSetTermBuildRejection::Allocation
                    }
                    RegionSetFragmentDetachRejection::Capacity => {
                        RegionSetTermBuildRejection::Capacity
                    }
                    RegionSetFragmentDetachRejection::TermDomain(error) => {
                        RegionSetTermBuildRejection::TermDomain(error)
                    }
                    _ => RegionSetTermBuildRejection::InvalidBuiltTerm,
                });
            }
        };
        // The live graph trace is authoritative. Family eligibility only chooses
        // a nonmoving attempt; every other graph retains detached delivery.
        // These families have no hybrid materialization. Their original detach
        // discovery and seal are synchronous; advance charges zero, and refresh
        // charges zero without a collection. Extending this set must preserve
        // that cost contract or carry the original charged work protocol.
        if traversal.nodes.iter().any(|node| {
            !matches!(
                node.shape,
                FragmentObjectShape::Cons
                    | FragmentObjectShape::Tuple
                    | FragmentObjectShape::Pid
                    | FragmentObjectShape::Ref
            ) || source
                .literal_origins
                .iter()
                .any(|origin| origin.word == node.word)
        }) {
            return Ok(callback(None));
        }
        // Both immutable owners stay borrowed through complete staging. Only
        // the original tail writer mutates the target after all checks pass.
        let target = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?;
        let prepared = prepare_graph_copy_tail(
            source_owner,
            lease,
            roots,
            &traversal,
            &source,
            &target,
            binary_base,
        )?;
        drop(target);
        drop(source);
        Ok(callback(prepared.map(|prepared| {
            RegionSetGraphCopyCommitLoan {
                destination: self,
                _source: source_owner,
                lease,
                tail: prepared.tail,
                cohort_outputs: prepared.cohort_outputs,
                exported_root: prepared.exported_root,
                constructed_objects: prepared.constructed_objects,
                constructed_words: prepared.constructed_words,
                allocation_words: prepared.allocation_words,
                replacement_young_binary_words: prepared.replacement_young_binary_words,
                binary_base,
            }
        })))
    }

    /// Copy a lexical cohort immediately using the same staged commit.
    /// # Errors
    /// Returns original qualification, allocation or publication refusal.
    #[doc(hidden)]
    #[cfg(test)]
    pub fn try_copy_resident_graph_from(
        &mut self,
        source_owner: &Self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<Option<RegionSetTermBuildCommit>, RegionSetTermBuildRejection> {
        self.with_prepared_resident_graph_copy(source_owner, lease, roots, binary_base, |loan| {
            loan.map(RegionSetGraphCopyCommitLoan::commit).transpose()
        })?
    }
}
