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
    },
}

#[expect(
    clippy::large_enum_variant,
    reason = "fitting tuple preparation keeps its bounded stage inline instead of allocating another owner"
)]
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
            } => {
                let mut commit =
                    self.destination
                        .commit_single_tuple_tail(stage, words, self.binary_base);
                commit.cohort_outputs = Some(outputs);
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
                    .get(&RegionSetDetachCoordinate::Descriptor {
                        slot_index,
                        slot_generation: slot.generation,
                    })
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

fn message_copy_value(
    source_value: usize,
    values: &mut BuildVec<PreparedTermBuildValue>,
    work: &mut BuildVec<(usize, usize)>,
) -> Result<usize, RegionSetTermBuildRejection> {
    values
        .try_reserve(1)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    work.try_reserve(1)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let destination = values.len();
    // These unpublished scalar slots are filled by the same finite worklist
    // before a destination commit loan can exist.
    values.push(PreparedTermBuildValue::Inline(ExecutionWord::non_value()));
    work.push((source_value, destination));
    Ok(destination)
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

// The source graph has already passed the canonical trace and nonliteral
// family admission. Ordinary copies retain that graph's aliases. A message
// instead materializes every child and root occurrence in these same writer
// arrays. Destination extents bound expansion before any commit loan exists.
fn flatten_message_graph(
    plan: &mut PreparedTermBuild,
    direct_capacity: usize,
    cold_capacity: usize,
) -> Result<bool, RegionSetTermBuildRejection> {
    let allocator = plan.nodes.allocator().clone();
    let mut values = BuildVec::new_in(allocator.clone());
    let mut nodes = BuildVec::new_in(allocator.clone());
    let mut placements = BuildVec::new_in(allocator.clone());
    let mut starts = BuildVec::new_in(allocator.clone());
    let mut outputs = BuildVec::new_in(allocator.clone());
    let mut work = BuildVec::new_in(allocator.clone());
    let original_outputs = &plan
        .cohort_outputs
        .as_ref()
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
        .values;
    outputs
        .try_reserve_exact(original_outputs.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for source_value in original_outputs.iter().copied() {
        outputs.push(message_copy_value(source_value, &mut values, &mut work)?);
    }
    let mut direct_words = 0usize;
    let mut cold_descriptors = 0usize;
    let mut young_binary_words = 0usize;
    let mut allocation_words = 0usize;
    while let Some((source_value, destination)) = work.pop() {
        let original = plan
            .values
            .get(source_value)
            .copied()
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let PreparedTermBuildValue::Node(index) = original else {
            if !matches!(original, PreparedTermBuildValue::Inline(_)) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            values[destination] = original;
            continue;
        };
        let original = plan
            .nodes
            .get(index)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let placement = original.selected_seal_placement(
            &mut direct_words,
            &mut cold_descriptors,
            &mut young_binary_words,
        )?;
        if direct_words > direct_capacity || cold_descriptors > cold_capacity {
            return Ok(false);
        }
        nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        placements
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = match original {
            TermBuildNode::Cons { head, tail } => TermBuildNode::Cons {
                head: message_copy_value(*head, &mut values, &mut work)?,
                tail: message_copy_value(*tail, &mut values, &mut work)?,
            },
            TermBuildNode::Tuple { fields } => {
                let mut copied = BuildVec::new_in(allocator.clone());
                copied
                    .try_reserve_exact(fields.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for field in fields.iter().copied() {
                    copied.push(message_copy_value(field, &mut values, &mut work)?);
                }
                TermBuildNode::Tuple {
                    fields: finish_exact_build_box(copied, fields.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                }
            }
            // Each occurrence of an identity record is its own cold descriptor
            // in the receiver, as the Fragment import path makes it.
            TermBuildNode::Pid { identity } => TermBuildNode::Pid {
                identity: identity.clone(),
            },
            TermBuildNode::Ref { identity } => TermBuildNode::Ref {
                identity: identity.clone(),
            },
            TermBuildNode::Binary {
                kind,
                bit_start,
                bit_len,
                payload: Some(TermBuildBinaryPayload::Inline(bytes)),
            } => TermBuildNode::Binary {
                kind: *kind,
                bit_start: *bit_start,
                bit_len: *bit_len,
                payload: Some(TermBuildBinaryPayload::Inline(OwnedBinaryBytes::from_vec(
                    bytes.bytes.clone(),
                ))),
            },
            TermBuildNode::Float { bits } => TermBuildNode::Float { bits: *bits },
            TermBuildNode::BigInt { sign, limbs } => TermBuildNode::BigInt {
                sign: *sign,
                limbs: limbs.clone(),
            },
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        allocation_words = allocation_words
            .checked_add(node.allocation_words()?)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if let Some((shape, words)) = node.selected_seal_direct_shape()? {
            starts
                .try_reserve(words)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            starts.push(shape);
            starts.extend(core::iter::repeat_n(DirectStartShape::Interior, words - 1));
        }
        values[destination] = PreparedTermBuildValue::Node(nodes.len());
        placements.push(placement);
        nodes.push(node);
    }
    let output_count = outputs.len();
    let values = finish_message_array(values)?;
    let placements = finish_message_array(placements)?;
    let starts = finish_message_array(starts)?;
    let outputs = finish_exact_build_box(outputs, output_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    plan.root = outputs[0];
    plan.values = values;
    plan.nodes = nodes;
    plan.node_placements = placements;
    plan.direct_starts = starts;
    plan.direct_words = direct_words;
    plan.cold_descriptors = cold_descriptors;
    plan.young_binary_words = young_binary_words;
    plan.allocation_words = allocation_words;
    plan.cohort_outputs.as_mut().unwrap().values = outputs;
    Ok(true)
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
                if matches!(purpose, ResidentGraphCopyPurpose::Message(_)) && words.len() == 1 {
                    // The preparer already refuses literal-origin roots.
                    // A global empty tuple needs its zero-word shell policy.
                    return Ok(callback(None));
                }
                stage.placement =
                    incoming_message_allocation.map_or(HeapObjectPlacement::Heap, |allocation| {
                        allocation.placement(Some(if words.len() == 1 { 0 } else { words.len() }))
                    });
                drop(source);
                return Ok(callback(Some(RegionSetGraphCopyCommitLoan {
                    destination: self,
                    _source: source_owner,
                    lease,
                    prepared: PreparedResidentGraphCopy::ScalarTuple {
                        stage,
                        words,
                        outputs,
                    },
                    binary_base,
                })));
            }
        }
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
        let message = matches!(purpose, ResidentGraphCopyPurpose::Message(_));
        if traversal.nodes.iter().any(|node| {
            !matches!(
                node.shape,
                FragmentObjectShape::Cons
                    | FragmentObjectShape::Tuple
                    | FragmentObjectShape::Pid
                    | FragmentObjectShape::Ref
            ) && !(message
                && (matches!(
                    node.shape,
                    FragmentObjectShape::Float | FragmentObjectShape::BigInt
                ) || (node.shape == FragmentObjectShape::Binary
                    && matches!(node.binary, Some(RegionSetDetachBinaryMode::Inline)))))
        }) {
            return Ok(callback(None));
        }
        if matches!(purpose, ResidentGraphCopyPurpose::Message(_))
            && traversal
                .nodes
                .iter()
                .any(|node| node.shape == FragmentObjectShape::Tuple && node.source_span == 1)
        {
            // A zero-word global tuple needs its original semantic shell
            // policy, not expansion of physical B5 records.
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
                    .any(|origin| origin.word == node.word)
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
                            RegionSetDetachCoordinate::Descriptor {
                                slot_index,
                                slot_generation: slot.generation,
                            }
                        }
                        _ => return None,
                    };
                    let index = traversal.index.get(&coordinate)?;
                    Some(traversal.nodes[*index].word == origin.word)
                })()
                .unwrap_or(false)
            })
        };
        if has_literal {
            return Ok(callback(None));
        }
        // This admission has proved that every supported child is nonliteral.
        // The borrowed copied-word observer therefore has the same purpose as
        // the original incoming copy, including repeated child occurrences.
        let placement = if let ResidentGraphCopyPurpose::Message(allocation) = purpose {
            let mut words = 0usize;
            for root in roots {
                let copied = source_owner
                    .with_term_ref(lease, *root, |term| {
                        let source = SocketMessageSource {
                            live: term.semantic_source()?,
                        };
                        flat_copy_size::count(&source)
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
            allocation.map_or(HeapObjectPlacement::Heap, |allocation| {
                allocation.placement(Some(words))
            })
        } else {
            HeapObjectPlacement::Heap
        };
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
                            .checked_add(node.source_span)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    ))
                } else if node.shape == FragmentObjectShape::Binary {
                    // An inline binary is one object of its source span.
                    Ok((
                        values,
                        starts
                            .checked_add(node.source_span)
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
                        .with_term_ref(node.word, |term| term.with_pid(Clone::clone))
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                },
                FragmentObjectShape::Ref => TermBuildNode::Ref {
                    identity: reader
                        .with_term_ref(node.word, |term| term.with_ordinary_ref(Clone::clone))
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                },
                FragmentObjectShape::Float => {
                    let view = reader
                        .with_term_ref(node.word, |term| match term.external_descriptor() {
                            Ok(Some(ResidentDescriptorView::Float(value))) => Some(value.bits),
                            _ => None,
                        })
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    TermBuildNode::Float { bits: view }
                }
                FragmentObjectShape::BigInt => {
                    let (sign, limbs) = reader
                        .with_term_ref(node.word, |term| match term.external_descriptor() {
                            Ok(Some(ResidentDescriptorView::BigInt(value))) => {
                                Some((value.sign, Box::<[u64]>::from(&value.limbs[..])))
                            }
                            _ => None,
                        })
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    TermBuildNode::BigInt { sign, limbs }
                }
                FragmentObjectShape::Binary => {
                    let (space, start) = node
                        .direct_coordinate()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let header = match source
                        .word(space, start)
                        .map_err(map_term_build_relocation_rejection)?
                        .decode_control()
                        .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    {
                        ObjectStorageControl::Header(header)
                            if header.kind() == ObjectKind::Binary =>
                        {
                            header
                        }
                        _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
                    };
                    let window = source
                        .validate_binary_window(space, start, header)
                        .map_err(map_term_build_relocation_rejection)?;
                    if window.lease.is_some() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let byte_len = usize::try_from(window.bit_len / 8)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    let mut bytes = Vec::new();
                    bytes
                        .try_reserve_exact(byte_len)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    for index in start + 3..start + node.source_span {
                        let word = source
                            .word(space, index)
                            .map_err(map_term_build_relocation_rejection)?
                            .raw()
                            .to_be_bytes();
                        let take = (byte_len - bytes.len()).min(BEAM_WORD_BYTES);
                        bytes.extend_from_slice(&word[..take]);
                    }
                    if bytes.len() != byte_len {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    TermBuildNode::Binary {
                        kind: ObjectKind::Binary,
                        bit_start: 0,
                        bit_len: window.bit_len,
                        payload: Some(TermBuildBinaryPayload::Inline(OwnedBinaryBytes::from_vec(
                            bytes,
                        ))),
                    }
                }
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
            if let Some((shape, words)) = prepared.selected_seal_direct_shape()? {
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
        if matches!(purpose, ResidentGraphCopyPurpose::Message(_))
            && !flatten_message_graph(
                &mut plan,
                target.descriptor.young_capacity - target.descriptor.young_len,
                target.descriptor.cold_capacity - target.descriptor.cold_len,
            )?
        {
            drop(target);
            drop(reader);
            return Ok(callback(None));
        }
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
        drop(target);
        drop(reader);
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
