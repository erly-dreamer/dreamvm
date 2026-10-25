//! Lexical graph copy into the original canonical nonmoving tail writer.
use super::*;

/// One staged copy lent only while both original graph owners remain borrowed.
/// Dropping this loan leaves the destination unchanged.
#[doc(hidden)]
pub struct RegionSetGraphCopyCommitLoan<'a> {
    destination: &'a mut RegionSetOwner,
    _source: &'a RegionSetOwner,
    lease: &'a SchedulerTermLease,
    prepared: PreparedResidentGraphCopy,
    binary_base: RegionSetFragmentInstallVHeapBase,
}

#[expect(
    clippy::large_enum_variant,
    reason = "prepared tail stages stay inline within the lexical copy loan to avoid another fallible allocation"
)]
enum PreparedResidentGraphCopy {
    Graph {
        plan: PreparedTermBuild,
        stage: PreparedTermBuildTailStage,
    },
    ScalarTuple {
        stage: PreparedSingleTupleTail,
        words: BuildVec<ObjectStorageWord>,
        outputs: Box<[ExecutionWord]>,
        fragment_span: Option<RegionSetLiteralAreaFragmentSpan>,
    },
}

enum ScalarTupleCopyPreparation {
    OtherGraph,
    Miss,
    Ready {
        stage: PreparedSingleTupleTail,
        words: BuildVec<ObjectStorageWord>,
        outputs: Box<[ExecutionWord]>,
    },
}

#[derive(Clone, Copy)]
enum ResidentGraphCopyPurpose {
    Ordinary,
    Message(Option<RegionSetIncomingMessageAllocation>),
}

impl RegionSetGraphCopyCommitLoan<'_> {
    /// Whether this prepared copy retains an exact attached Fragment span.
    #[doc(hidden)]
    pub fn requires_fragment_slot(&self) -> bool {
        match &self.prepared {
            PreparedResidentGraphCopy::Graph { stage, .. } => stage.fragment_span.is_some(),
            PreparedResidentGraphCopy::ScalarTuple { fragment_span, .. } => {
                fragment_span.is_some()
            }
        }
    }

    /// Reserve matched-fragment custody before committing the prepared tail.
    /// Heap placement skips the callback; refusal leaves the destination
    /// unchanged and drops the unpublished stage.
    #[doc(hidden)]
    pub fn commit_with_fragment_slot(
        self,
        reserve_fragment_slot: impl FnOnce() -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        if self.requires_fragment_slot() {
            reserve_fragment_slot()?;
        }
        self.commit()
    }

    /// Consume the original staged tail inside guarded arrival admission.
    /// This operation allocates no storage.
    /// # Errors
    /// Returns a closed-domain or publication refusal before any write.
    #[doc(hidden)]
    pub fn commit(self) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        self.destination
            .validate_term_publication(self.lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        Ok(match self.prepared {
            PreparedResidentGraphCopy::Graph { mut plan, stage } => self
                .destination
                .finish_prepared_term_tail_stage(&mut plan, self.binary_base, stage),
            PreparedResidentGraphCopy::ScalarTuple {
                stage,
                words,
                outputs,
                fragment_span,
            } => {
                let mut commit =
                    self.destination
                        .commit_single_tuple_tail(stage, words, self.binary_base);
                commit.cohort_outputs = Some(outputs);
                commit.fragment_span = fragment_span;
                commit
            }
        })
    }
}

fn graph_value(
    source: &LiveB5Source<'_>,
    traversal: &RegionSetDetachTraversal,
    values: &mut BuildVec<PreparedTermBuildValue>,
    word: ExecutionWord,
) -> Result<usize, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let value = match word.decode().map_err(|_| invalid())? {
        DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Nil => PreparedTermBuildValue::Inline(word),
        DecodedExecutionWord::NonValue => return Err(invalid()),
        DecodedExecutionWord::Direct(reference) => {
            let (space, index, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?;
            PreparedTermBuildValue::Node(
                *traversal
                    .index
                    .get(&RegionSetDetachCoordinate::Direct { space, index })
                    .ok_or_else(invalid)?,
            )
        }
        DecodedExecutionWord::External(reference) => {
            source
                .validate_external(reference, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?;
            let slot_index = usize::try_from(reference.owner_slot() - 1).map_err(|_| invalid())?;
            let (slot, _, _) = source.record_pointer(slot_index).map_err(|_| invalid())?;
            PreparedTermBuildValue::Node(
                *traversal
                    .index
                    .get(&RegionSetDetachCoordinate::descriptor(
                        slot_index,
                        slot.generation,
                        reference,
                    ))
                    .ok_or_else(invalid)?,
            )
        }
    };
    values
        .try_reserve(1)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let index = values.len();
    values.push(value);
    Ok(index)
}

#[expect(
    clippy::large_enum_variant,
    reason = "the ready plan is consumed at once; boxing it would add an allocation per message"
)]
enum MessageExpansion {
    /// A family or object this walk does not write directly.
    Unsupported,
    /// The expanded message does not fit the receiver's vacant tail.
    Overflow,
    Ready(PreparedTermBuild),
}

// Reserve room for one more element so the following push cannot allocate.
fn reserve_one<T>(vector: &mut BuildVec<T>) -> Result<(), RegionSetTermBuildRejection> {
    vector
        .try_reserve(1)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)
}

fn finish_message_array<T: Copy>(
    values: BuildVec<T>,
) -> Result<BuildBox<T>, RegionSetTermBuildRejection> {
    let count = values.len();
    if values.capacity() == count {
        return finish_exact_build_box(values, count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation);
    }
    // Expansion uses ordinary geometric scratch growth. Seal once through
    // the original allocator instead of permitting an infallible box shrink.
    let mut exact = BuildVec::new_in(values.allocator().clone());
    exact
        .try_reserve_exact(count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_build_capacity(&exact, count) {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    exact.extend_from_slice(&values);
    finish_exact_build_box(exact, count).map_err(|_| RegionSetTermBuildRejection::Allocation)
}

// Expand a message graph into the destination plan in one walk. Each reachable
// occurrence becomes its own node, in work-stack order, with its placement,
// packed start shapes and allocation words accumulated as it is created. The
// walk validates every object it reads with the same coordinate and extent
// checks the detach trace makes, and refuses before any destination write.
fn expand_message_graph(
    source: &LiveB5Source<'_>,
    reader: &RegionSetTermReadLoan<'_>,
    roots: &[ExecutionWord],
    direct_capacity: usize,
    cold_capacity: usize,
) -> Result<MessageExpansion, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let allocator = capture_allocator();
    let mut values: BuildVec<PreparedTermBuildValue> = BuildVec::new_in(allocator.clone());
    let mut nodes: BuildVec<TermBuildNode> = BuildVec::new_in(allocator.clone());
    let mut placements = BuildVec::new_in(allocator.clone());
    let mut starts = BuildVec::new_in(allocator.clone());
    let mut outputs = BuildVec::new_in(allocator.clone());
    let mut work: BuildVec<(ExecutionWord, usize)> = BuildVec::new_in(allocator.clone());
    // A literal-origin graph keeps its shared literal aliasing on the detached
    // path. Origins are rare, so the sorted words are built only when present.
    let mut literal_words: Vec<u64> = source
        .literal_origins
        .iter()
        .map(|origin| origin.word.raw())
        .collect();
    literal_words.sort_unstable();
    let is_literal = |word: ExecutionWord| literal_words.binary_search(&word.raw()).is_ok();
    outputs
        .try_reserve_exact(roots.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for root in roots {
        reserve_one(&mut values)?;
        reserve_one(&mut work)?;
        let slot = values.len();
        values.push(PreparedTermBuildValue::Inline(ExecutionWord::non_value()));
        work.push((*root, slot));
        outputs.push(slot);
    }
    let mut direct_words = 0usize;
    let mut cold_descriptors = 0usize;
    let mut young_binary_words = 0usize;
    let mut allocation_words = 0usize;
    let mut carriers: Vec<(usize, DescriptorSlotGeneration)> = Vec::new();
    while let Some((word, slot)) = work.pop() {
        let node = match word.decode().map_err(|_| invalid())? {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil => {
                values[slot] = PreparedTermBuildValue::Inline(word);
                continue;
            }
            DecodedExecutionWord::NonValue => return Err(invalid()),
            DecodedExecutionWord::Direct(reference) => {
                let (space, index, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                if is_literal(word) {
                    return Ok(MessageExpansion::Unsupported);
                }
                let live_len = match space {
                    DirectSpace::Young => source.descriptor.young_len,
                    DirectSpace::Old => source.descriptor.old_len,
                };
                let plan = match detach_direct_plan(source, space, index) {
                    Ok(plan) => plan,
                    Err(RegionSetFragmentDetachRejection::UnsupportedFamily(_)) => {
                        return Ok(MessageExpansion::Unsupported);
                    }
                    Err(_) => return Err(invalid()),
                };
                let end = index.checked_add(plan.source_span).ok_or(invalid())?;
                if end > live_len {
                    return Err(invalid());
                }
                for field in index + 1..end {
                    if source.start(space, field).map_err(|_| invalid())?
                        != DirectStartShape::Interior
                    {
                        return Err(invalid());
                    }
                }
                debug_assert_eq!(
                    kind == DirectKind::Cons,
                    plan.shape == FragmentObjectShape::Cons
                );
                match plan.shape {
                    FragmentObjectShape::Cons => {
                        let child = |offset: usize, values: &mut BuildVec<_>, work: &mut BuildVec<_>| -> Result<usize, RegionSetTermBuildRejection> {
                            let field = source
                                .word(space, index + offset)
                                .map_err(|_| invalid())?
                                .decode_execution()
                                .map_err(|_| invalid())?;
                            reserve_one(values)?;
                            reserve_one(work)?;
                            let destination = values.len();
                            values.push(PreparedTermBuildValue::Inline(ExecutionWord::non_value()));
                            work.push((field, destination));
                            Ok(destination)
                        };
                        let head = child(0, &mut values, &mut work)?;
                        let tail = child(1, &mut values, &mut work)?;
                        TermBuildNode::Cons { head, tail }
                    }
                    FragmentObjectShape::Tuple => {
                        let count = plan.source_span - 1;
                        let mut fields = BuildVec::new_in(allocator.clone());
                        fields
                            .try_reserve_exact(count)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        values
                            .try_reserve(count)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        work.try_reserve(count)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        for field_index in index + 1..end {
                            let field = source
                                .word(space, field_index)
                                .map_err(|_| invalid())?
                                .decode_execution()
                                .map_err(|_| invalid())?;
                            let destination = values.len();
                            values.push(PreparedTermBuildValue::Inline(ExecutionWord::non_value()));
                            work.push((field, destination));
                            fields.push(destination);
                        }
                        TermBuildNode::Tuple {
                            fields: finish_exact_build_box(fields, count)
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                        }
                    }
                    FragmentObjectShape::Binary => {
                        match super::message_binary::expand_binary(
                            source,
                            space,
                            index,
                            end,
                            &plan,
                            &mut carriers,
                        )? {
                            Some(node) => node,
                            None => return Ok(MessageExpansion::Unsupported),
                        }
                    }
                    _ => return Ok(MessageExpansion::Unsupported),
                }
            }
            DecodedExecutionWord::External(reference) => {
                source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                let slot_index =
                    usize::try_from(reference.owner_slot() - 1).map_err(|_| invalid())?;
                let (_, record, _) = source.record_pointer(slot_index).map_err(|_| invalid())?;
                if is_literal(word) {
                    return Ok(MessageExpansion::Unsupported);
                }
                match record.kind {
                    DescriptorRecordKind::ResidentPid => TermBuildNode::Pid {
                        identity: reader
                            .with_term_ref(word, |term| term.with_pid(Clone::clone))
                            .map_err(|_| invalid())?
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?,
                    },
                    DescriptorRecordKind::ResidentRef => TermBuildNode::Ref {
                        identity: reader
                            .with_term_ref(word, |term| term.with_ordinary_ref(Clone::clone))
                            .map_err(|_| invalid())?
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?,
                    },
                    DescriptorRecordKind::ResidentFloat => TermBuildNode::Float {
                        bits: reader
                            .with_term_ref(word, |term| match term.external_descriptor() {
                                Ok(Some(ResidentDescriptorView::Float(value))) => Some(value.bits),
                                _ => None,
                            })
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?,
                    },
                    DescriptorRecordKind::ResidentBigInt => {
                        let (sign, limbs) = reader
                            .with_term_ref(word, |term| match term.external_descriptor() {
                                Ok(Some(ResidentDescriptorView::BigInt(value))) => {
                                    Some((value.sign, Box::<[u64]>::from(&value.limbs[..])))
                                }
                                _ => None,
                            })
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?;
                        TermBuildNode::BigInt { sign, limbs }
                    }
                    DescriptorRecordKind::ResidentFlatMap => {
                        match super::message_flat_map::expand_flat_map(
                            reader,
                            word,
                            &allocator,
                            &mut values,
                            &mut work,
                        )? {
                            Some(node) => node,
                            None => return Ok(MessageExpansion::Unsupported),
                        }
                    }
                    _ => return Ok(MessageExpansion::Unsupported),
                }
            }
        };
        let placement = node.selected_seal_placement(
            &mut direct_words,
            &mut cold_descriptors,
            &mut young_binary_words,
        )?;
        if direct_words > direct_capacity || cold_descriptors > cold_capacity {
            return Ok(MessageExpansion::Overflow);
        }
        allocation_words = allocation_words
            .checked_add(node.allocation_words()?)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        for (shape, words) in node.selected_seal_direct_shapes()? {
            if words == 0 {
                continue;
            }
            starts
                .try_reserve(words)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            starts.push(shape);
            starts.extend(core::iter::repeat_n(DirectStartShape::Interior, words - 1));
        }
        reserve_one(&mut nodes)?;
        reserve_one(&mut placements)?;
        values[slot] = PreparedTermBuildValue::Node(nodes.len());
        placements.push(placement);
        nodes.push(node);
    }
    let output_count = outputs.len();
    let root = outputs[0];
    let mut output_words = Vec::new();
    output_words
        .try_reserve_exact(roots.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    output_words.resize(roots.len(), ExecutionWord::non_value());
    Ok(MessageExpansion::Ready(PreparedTermBuild {
        cohort_outputs: Some(PreparedTermBuildCohortOutputScratch {
            values: finish_exact_build_box(outputs, output_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
            words: Some(output_words.into_boxed_slice()),
        }),
        values: finish_message_array(values)?,
        nodes,
        root,
        node_placements: finish_message_array(placements)?,
        direct_starts: finish_message_array(starts)?,
        direct_words,
        allocation_words,
        cold_descriptors,
        young_binary_words,
        message_purpose: TermBuildMessagePurpose::Ordinary,
        active_writable_alias: None,
        _thread_bound: PhantomData,
    }))
}

impl RegionSetOwner {
    // Immediate tuples have no graph edges or identity records to schedule.
    // Keep this preparation independent of the caller callback so every send
    // site shares one implementation and the original shallow tuple writer.
    fn prepare_scalar_tuple_copy(
        &self,
        source: &LiveB5Source<'_>,
        roots: &[ExecutionWord],
    ) -> Result<ScalarTupleCopyPreparation, RegionSetTermBuildRejection> {
        if let [root] = roots
            && let DecodedExecutionWord::Direct(reference) = root
                .decode()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
            && reference.kind() == DirectKind::Boxed
        {
            let (space, start, _) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .map_err(map_term_build_relocation_rejection)?;
            let header = source
                .word(space, start)
                .map_err(map_term_build_relocation_rejection)?
                .decode_control()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            if matches!(header, ObjectStorageControl::Header(header) if header.kind() == ObjectKind::Tuple)
            {
                let direct = detach_direct_plan(source, space, start)
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                if direct.source_span == 1 {
                    return Ok(ScalarTupleCopyPreparation::OtherGraph);
                }
                let end = start
                    .checked_add(direct.source_span)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let live_len = match space {
                    DirectSpace::Young => source.descriptor.young_len,
                    DirectSpace::Old => source.descriptor.old_len,
                };
                if end > live_len {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let mut scalar = true;
                for index in start + 1..end {
                    if source
                        .start(space, index)
                        .map_err(map_term_build_relocation_rejection)?
                        != DirectStartShape::Interior
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let field = source
                        .word(space, index)
                        .map_err(map_term_build_relocation_rejection)?
                        .decode_execution()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    if !matches!(
                        field.decode(),
                        Ok(DecodedExecutionWord::Small(_)
                            | DecodedExecutionWord::Atom(_)
                            | DecodedExecutionWord::EmptyTuple
                            | DecodedExecutionWord::Nil)
                    ) {
                        scalar = false;
                        break;
                    }
                }
                if scalar {
                    if source
                        .literal_origins
                        .iter()
                        .any(|origin| origin.word == *root)
                    {
                        return Ok(ScalarTupleCopyPreparation::Miss);
                    }
                    let target = LiveB5Source::open_region_set_detach(self)
                        .map_err(map_term_build_relocation_rejection)?;
                    let Some(stage) =
                        Self::prepare_single_tuple_tail_in_source(&target, direct.source_span)?
                    else {
                        return Ok(ScalarTupleCopyPreparation::Miss);
                    };
                    let mut words = BuildVec::new_in(capture_allocator());
                    words
                        .try_reserve_exact(direct.source_span)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    for index in start..end {
                        words.push(
                            source
                                .word(space, index)
                                .map_err(map_term_build_relocation_rejection)?,
                        );
                    }
                    let mut outputs = Vec::new();
                    outputs
                        .try_reserve_exact(1)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    outputs.push(stage.result);
                    let outputs = finish_exact_box(outputs, 1)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    return Ok(ScalarTupleCopyPreparation::Ready {
                        stage,
                        words,
                        outputs,
                    });
                }
            }
        }
        Ok(ScalarTupleCopyPreparation::OtherGraph)
    }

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
        self.with_prepared_resident_copy(
            source_owner,
            lease,
            roots,
            binary_base,
            ResidentGraphCopyPurpose::Ordinary,
            callback,
        )
    }

    /// Copy each nonliteral incoming message edge into its own destination object.
    /// An off-heap message still copies every edge without an on-heap fit receipt.
    /// Literal and unsupported graphs retain the original detached delivery path.
    /// # Errors
    /// Returns source, domain, allocation or checked extent refusal before writing.
    /// # Panics
    /// Panics only if an admitted graph violates its internal object invariants.
    #[doc(hidden)]
    pub fn with_prepared_resident_message_copy<R>(
        &mut self,
        source_owner: &Self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        binary_base: RegionSetFragmentInstallVHeapBase,
        incoming_message_allocation: Option<RegionSetIncomingMessageAllocation>,
        callback: impl for<'loan> FnOnce(Option<RegionSetGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        self.with_prepared_resident_copy(
            source_owner,
            lease,
            roots,
            binary_base,
            ResidentGraphCopyPurpose::Message(incoming_message_allocation),
            callback,
        )
    }

    fn with_prepared_resident_copy<R>(
        &mut self,
        source_owner: &Self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        binary_base: RegionSetFragmentInstallVHeapBase,
        purpose: ResidentGraphCopyPurpose,
        callback: impl for<'loan> FnOnce(Option<RegionSetGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        let incoming_message_allocation = match purpose {
            ResidentGraphCopyPurpose::Ordinary => None,
            ResidentGraphCopyPurpose::Message(allocation) => allocation,
        };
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
        match self.prepare_scalar_tuple_copy(&source, roots)? {
            ScalarTupleCopyPreparation::OtherGraph => {}
            ScalarTupleCopyPreparation::Miss => return Ok(callback(None)),
            ScalarTupleCopyPreparation::Ready {
                mut stage,
                words,
                outputs,
            } => {
                let placement = match purpose {
                    ResidentGraphCopyPurpose::Ordinary => HeapObjectPlacement::Heap,
                    ResidentGraphCopyPurpose::Message(allocation) => {
                        allocation.map_or(HeapObjectPlacement::Fragment, |allocation| {
                            allocation.placement(Some(words.len()))
                        })
                    }
                };
                stage.placement = placement;
                let fragment_span = if placement == HeapObjectPlacement::Fragment {
                    let target = LiveB5Source::open_region_set_detach(self)
                        .map_err(map_term_build_relocation_rejection)?;
                    let cold_loci = finish_exact_build_box(
                        BuildVec::new_in(capture_allocator()),
                        0,
                    )
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    Some(RegionSetLiteralAreaFragmentSpan::from_committed_tail(
                        target.marker().generation(),
                        target.core.layout_generation,
                        stage.descriptor.young_len,
                        stage.end,
                        cold_loci,
                    )?)
                } else {
                    None
                };
                return Ok(callback(Some(RegionSetGraphCopyCommitLoan {
                    destination: self,
                    _source: source_owner,
                    lease,
                    prepared: PreparedResidentGraphCopy::ScalarTuple {
                        stage,
                        words,
                        outputs,
                        fragment_span,
                    },
                    binary_base,
                })));
            }
        }
        if let ResidentGraphCopyPurpose::Message(allocation) = purpose {
            return self.with_prepared_message_copy(
                source,
                source_owner,
                lease,
                roots,
                binary_base,
                allocation,
                callback,
            );
        }
        let traversal = match trace_region_set_detach_cohort(
            &source,
            roots,
            RegionSetFragmentDetachFaultSelector::default(),
            false,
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
            )
        }) {
            return Ok(callback(None));
        }
        // Coordinate qualification and hashing cost more than a short word
        // scan. Keep that bounded scan for small graphs; above it, probe the
        // existing trace index once per origin rather than once per node.
        let has_literal = if traversal.nodes.len() < 128 {
            traversal.nodes.iter().any(|node| {
                source
                    .literal_origins
                    .iter()
                    .any(|origin| node.selection.resident_word().ok() == Some(origin.word))
            })
        } else {
            source.literal_origins.iter().any(|origin| {
                (|| {
                    let coordinate = match origin.word.decode().ok()? {
                        DecodedExecutionWord::Direct(reference) => {
                            let (space, index, _) = source
                                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                                .ok()?;
                            RegionSetDetachCoordinate::Direct { space, index }
                        }
                        DecodedExecutionWord::External(reference) => {
                            source
                                .validate_external(reference, RelocationWordLocation::Root(0))
                                .ok()?;
                            let slot_index = usize::try_from(reference.owner_slot() - 1).ok()?;
                            let (slot, _, _) = source.record_pointer(slot_index).ok()?;
                            RegionSetDetachCoordinate::descriptor(
                                slot_index,
                                slot.generation,
                                reference,
                            )
                        }
                        _ => return None,
                    };
                    let index = traversal.index.get(&coordinate)?;
                    Some(
                        traversal.nodes[*index].selection.resident_word().ok() == Some(origin.word),
                    )
                })()
                .unwrap_or(false)
            })
        };
        if has_literal {
            return Ok(callback(None));
        }
        let placement = HeapObjectPlacement::Heap;
        let reader = RegionSetTermReadLoan {
            owner: source_owner,
            geometry: None,
            source: std::cell::OnceCell::from(source),
            _thread_bound: PhantomData,
        };
        let source = reader
            .source
            .get()
            .expect("the graph source is already open");
        let allocator = capture_allocator();
        let mut values = BuildVec::new_in(allocator.clone());
        let mut nodes = BuildVec::new_in(allocator.clone());
        let mut placements = BuildVec::new_in(allocator.clone());
        let mut starts = BuildVec::new_in(allocator.clone());
        let (value_capacity, start_capacity) = traversal.nodes.iter().try_fold(
            (roots.len(), 0usize),
            |(values, starts), node| -> Result<_, RegionSetTermBuildRejection> {
                if matches!(
                    node.shape,
                    FragmentObjectShape::Cons | FragmentObjectShape::Tuple
                ) {
                    let fields =
                        node.source_span - usize::from(node.shape == FragmentObjectShape::Tuple);
                    Ok((
                        values
                            .checked_add(fields)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                        starts
                            .checked_add(
                                if node.shape == FragmentObjectShape::Tuple && fields == 0 {
                                    0
                                } else {
                                    node.source_span
                                },
                            )
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    ))
                } else {
                    Ok((values, starts))
                }
            },
        )?;
        values
            .try_reserve_exact(value_capacity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        starts
            .try_reserve_exact(start_capacity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        nodes
            .try_reserve_exact(traversal.nodes.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        placements
            .try_reserve_exact(traversal.nodes.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let mut direct_words = 0;
        let mut cold_descriptors = 0;
        let mut young_binary_words = 0;
        let mut allocation_words = 0usize;
        for node in &traversal.nodes {
            let prepared = match node.shape {
                FragmentObjectShape::Cons => {
                    let (space, start) = node
                        .direct_coordinate()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let head = source
                        .word(space, start)
                        .map_err(map_term_build_relocation_rejection)?
                        .decode_execution()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let head = graph_value(source, &traversal, &mut values, head)?;
                    let tail = source
                        .word(space, start + 1)
                        .map_err(map_term_build_relocation_rejection)?
                        .decode_execution()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let tail = graph_value(source, &traversal, &mut values, tail)?;
                    TermBuildNode::Cons { head, tail }
                }
                FragmentObjectShape::Tuple => {
                    let (space, start) = node
                        .direct_coordinate()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let first = start + 1;
                    let mut fields = BuildVec::new_in(allocator.clone());
                    let count = node.source_span - 1;
                    fields
                        .try_reserve_exact(count)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    for index in first..start + node.source_span {
                        let word = source
                            .word(space, index)
                            .map_err(map_term_build_relocation_rejection)?
                            .decode_execution()
                            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        fields.push(graph_value(source, &traversal, &mut values, word)?);
                    }
                    TermBuildNode::Tuple {
                        fields: finish_exact_build_box(fields, count)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                    }
                }
                FragmentObjectShape::Pid => TermBuildNode::Pid {
                    identity: reader
                        .with_term_ref(
                            node.selection
                                .resident_word()
                                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            |term| term.with_pid(Clone::clone),
                        )
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                },
                FragmentObjectShape::Ref => TermBuildNode::Ref {
                    identity: reader
                        .with_term_ref(
                            node.selection
                                .resident_word()
                                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            |term| term.with_ordinary_ref(Clone::clone),
                        )
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                },
                _ => unreachable!("unsupported families miss before staging"),
            };
            allocation_words = allocation_words
                .checked_add(prepared.allocation_words()?)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            placements.push(prepared.selected_seal_placement(
                &mut direct_words,
                &mut cold_descriptors,
                &mut young_binary_words,
            )?);
            for (shape, words) in prepared.selected_seal_direct_shapes()? {
                if words == 0 {
                    continue;
                }
                starts
                    .try_reserve(words)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                starts.push(shape);
                starts.extend(core::iter::repeat_n(DirectStartShape::Interior, words - 1));
            }
            nodes.push(prepared);
        }
        let mut output_values = BuildVec::new_in(allocator);
        output_values
            .try_reserve_exact(roots.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for root in roots {
            output_values.push(graph_value(source, &traversal, &mut values, *root)?);
        }
        let root = output_values[0];
        let mut output_words = Vec::new();
        output_words
            .try_reserve_exact(roots.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        output_words.resize(roots.len(), ExecutionWord::non_value());
        let value_count = values.len();
        let placement_count = placements.len();
        let start_count = starts.len();
        let mut plan = PreparedTermBuild {
            cohort_outputs: Some(PreparedTermBuildCohortOutputScratch {
                values: finish_exact_build_box(output_values, roots.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                words: Some(output_words.into_boxed_slice()),
            }),
            values: finish_exact_build_box(values, value_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
            nodes,
            root,
            node_placements: finish_exact_build_box(placements, placement_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
            direct_starts: finish_exact_build_box(starts, start_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
            direct_words,
            allocation_words,
            cold_descriptors,
            young_binary_words,
            message_purpose: TermBuildMessagePurpose::Ordinary,
            active_writable_alias: None,
            _thread_bound: PhantomData,
        };
        // Both immutable owners stay borrowed through complete staging. Only
        // the original tail writer mutates the target after all checks pass.
        let target = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?;
        let mut stage = Self::prepare_term_tail_in_source(
            lease,
            &[],
            &mut plan,
            binary_base,
            &target,
            None,
            None,
        )?;
        if let Some(stage) = &mut stage {
            stage.placement = placement;
        }
        Ok(callback(stage.map(|stage| RegionSetGraphCopyCommitLoan {
            destination: self,
            _source: source_owner,
            lease,
            prepared: PreparedResidentGraphCopy::Graph { plan, stage },
            binary_base,
        })))
    }

    /// Copy one incoming message in a single walk of its source graph.
    ///
    /// A message keeps no sharing: every occurrence of a child becomes its own
    /// destination object, as in OTP's default copy. The walk therefore needs no
    /// coordinate index and no intermediate aliasing plan. It expands the graph
    /// straight into the destination plan, stops at the first family it does not
    /// write directly, and stops when the vacant tail or the vacant descriptor
    /// directory cannot take the next object. Unsupported and oversize graphs
    /// leave both owners unchanged and take the detached delivery path.
    #[allow(clippy::too_many_arguments)]
    fn with_prepared_message_copy<R>(
        &mut self,
        source: LiveB5Source<'_>,
        source_owner: &Self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        binary_base: RegionSetFragmentInstallVHeapBase,
        allocation: Option<RegionSetIncomingMessageAllocation>,
        callback: impl for<'loan> FnOnce(Option<RegionSetGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        let target = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?;
        let reader = RegionSetTermReadLoan {
            owner: source_owner,
            geometry: None,
            source: std::cell::OnceCell::from(source),
            _thread_bound: PhantomData,
        };
        let source = reader
            .source
            .get()
            .expect("the graph source is already open");
        // The copied-word observer is exact for any graph, and refuses an
        // expansion that overflows its counter before any destination write.
        let flat_words = || -> Result<usize, RegionSetTermBuildRejection> {
            let mut words = 0usize;
            for root in roots {
                let copied = source_owner
                    .with_term_ref(lease, *root, |term| {
                        let message = SocketMessageSource {
                            live: term.semantic_source()?,
                        };
                        flat_copy_size::count(&message)
                    })
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    .map_err(|failure| match failure {
                        PersistentMapRejection::Storage { .. }
                        | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
                            RegionSetTermBuildRejection::Allocation
                        }
                        PersistentMapRejection::CounterOverflow => {
                            RegionSetTermBuildRejection::Capacity
                        }
                        _ => RegionSetTermBuildRejection::InvalidBuiltTerm,
                    })?;
                words = words
                    .checked_add(
                        usize::try_from(copied)
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    )
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
            }
            Ok(words)
        };
        let mut plan = match expand_message_graph(
            source,
            &reader,
            roots,
            target.descriptor.young_capacity - target.descriptor.young_len,
            target.descriptor.cold_capacity - target.descriptor.cold_len,
        )? {
            MessageExpansion::Ready(plan) => plan,
            MessageExpansion::Overflow => {
                flat_words()?;
                return Ok(callback(None));
            }
            MessageExpansion::Unsupported => {
                return Ok(callback(None));
            }
        };
        // Expansion visits every copied occurrence. Its allocation receipt is
        // the copied size except for a large flat descriptor: OTP copies that
        // map under canonical HAMT routes, which only the borrowed observer
        // can count from the original key graph.
        let words = if plan.nodes.iter().any(
            |node| matches!(node, TermBuildNode::FlatMap { pair_count, .. } if *pair_count > 32),
        ) {
            flat_words()?
        } else {
            plan.allocation_words
        };
        // An off-heap queue never receives its message on the heap.
        let placement = allocation.map_or(HeapObjectPlacement::Fragment, |allocation| {
            allocation.placement(Some(words))
        });
        let mut stage = Self::prepare_term_tail_in_source(
            lease,
            &[],
            &mut plan,
            binary_base,
            &target,
            None,
            None,
        )?;
        if let Some(stage) = &mut stage {
            stage.placement = placement;
            if placement != HeapObjectPlacement::Fragment {
                stage.fragment_span = None;
            } else if stage.fragment_span.is_none()
                && (stage.young_end > stage.descriptor.young_len || !stage.records.is_empty())
            {
                let mut cold_loci = BuildVec::new_in(capture_allocator());
                cold_loci
                    .try_reserve_exact(stage.records.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                if !has_exact_build_capacity(&cold_loci, stage.records.len()) {
                    return Err(RegionSetTermBuildRejection::Allocation);
                }
                cold_loci.extend(
                    stage
                        .records
                        .iter()
                        .map(|(record, _, slot)| (record.index, slot.generation)),
                );
                let cold_loci = finish_exact_build_box(cold_loci, stage.records.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                stage.fragment_span = Some(RegionSetLiteralAreaFragmentSpan::from_committed_tail(
                    target.marker().generation(),
                    target.core.layout_generation,
                    stage.descriptor.young_len,
                    stage.young_end,
                    cold_loci,
                )?);
            }
        }
        Ok(callback(stage.map(|stage| RegionSetGraphCopyCommitLoan {
            destination: self,
            _source: source_owner,
            lease,
            prepared: PreparedResidentGraphCopy::Graph { plan, stage },
            binary_base,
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
