//! Lexical graph copy into the original canonical nonmoving tail writer.
use super::young_cursor::persistent::message::MessageMeasure;
use super::*;

enum CursorMessageAttempt<R, State> {
    Completed(R),
    Miss(State),
    Unsupported(State),
}

/// One staged copy lent only while both original graph owners remain borrowed.
/// Dropping this loan leaves the destination unchanged.
#[doc(hidden)]
pub struct RegionSetGraphCopyCommitLoan<'a> {
    _source: Option<&'a RegionSetOwner>,
    lease: &'a SchedulerTermLease,
    prepared: PreparedResidentGraphCopy<'a>,
    binary_base: RegionSetFragmentInstallVHeapBase,
    message_copy_words: Option<Box<[usize]>>,
}

/// One same-owner queue conversion, kept within the original owner loan.
/// A capacity miss carries its complete expanded copy privately until the
/// scheduler admits the complete moving root inventory.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the fitting variant carries its staged copy loan without another allocation"
)]
pub enum RegionSetSameOwnerMessageConversionAttempt<'a> {
    Fit(RegionSetGraphCopyCommitLoan<'a>),
    NeedsInventory(PreparedRegionSetSameOwnerMessageConversion),
}

/// Opaque, publication-qualified custody of a queue conversion whose copy
/// cannot use the current vacant tail. No source word or reusable build plan
/// is exposed to the scheduler.
#[doc(hidden)]
#[must_use = "the original message remains unchanged until this copy installs or retires"]
pub struct PreparedRegionSetSameOwnerMessageConversion {
    identity: RegionRootScanIdentity,
    source_roots: [ExecutionWord; 2],
    source_root_count: usize,
    literal_roots: BuildBox<ExecutionWord>,
    plan: PreparedGraphTermBuild,
    message_copy_words: Option<Box<[usize]>>,
    _thread_bound: PhantomData<std::rc::Rc<()>>,
}

impl PreparedRegionSetSameOwnerMessageConversion {
    /// Selected-send extent for an original role, independent of placement.
    #[doc(hidden)]
    pub fn message_copy_words(&self, role: usize) -> Option<usize> {
        self.message_copy_words.as_ref()?.get(role).copied()
    }

    #[doc(hidden)]
    pub fn fragment_words(&self) -> usize {
        if self.requires_fragment_slot() {
            self.plan.allocation_words
        } else {
            0
        }
    }

    #[doc(hidden)]
    pub fn requires_fragment_slot(&self) -> bool {
        self.plan.direct_words != 0 || self.plan.cold_descriptors != 0
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "prepared tail stages stay inline within the lexical copy loan to avoid another fallible allocation"
)]
enum PreparedResidentGraphCopy<'a> {
    Graph {
        destination: &'a mut RegionSetOwner,
        plan: PreparedGraphTermBuild,
        stage: PreparedTermBuildTailStage,
    },
    Cursor {
        cursor: YoungCursor<'a>,
        commit: RegionSetTermBuildCommit,
        single_copy_words: Option<usize>,
    },
    DirectImmediateTuple {
        destination: &'a mut RegionSetOwner,
        source_words: &'a [ObjectStorageWord],
        include_outputs: bool,
        single_copy_words: Option<usize>,
    },
    DirectSmallTree {
        destination: &'a mut RegionSetOwner,
        plan: &'a super::portable_small_message::PortableSmallTreePlan,
        single_copy_words: Option<usize>,
    },
    Unchanged {
        destination: &'a mut RegionSetOwner,
        outputs: RegionSetTermBuildOutputs,
        single_copy_words: Option<usize>,
    },
}

#[derive(Clone, Copy)]
struct MeasuredTupleCopy {
    source_space: DirectSpace,
    source_start: usize,
    words: usize,
}

enum TupleCopyMeasure {
    OtherGraph,
    Miss,
    Ready(MeasuredTupleCopy),
}

#[derive(Clone, Copy)]
enum ResidentGraphCopyPurpose {
    Ordinary,
    Message(Option<RegionSetIncomingMessageAllocation>),
}

impl RegionSetGraphCopyCommitLoan<'_> {
    /// OTP copied words for one original message role, capped at the maximum
    /// send-fee extent. Role zero is the literal-optimized payload; later roles
    /// use ordinary copy semantics. This is independent of heap placement.
    /// `None` declines selected-send pricing for an unsupported signal family
    /// or a loan prepared for ordinary graph copying.
    #[doc(hidden)]
    pub fn message_copy_words(&self, role: usize) -> Option<usize> {
        match &self.prepared {
            PreparedResidentGraphCopy::Cursor {
                single_copy_words, ..
            }
            | PreparedResidentGraphCopy::DirectImmediateTuple {
                single_copy_words, ..
            }
            | PreparedResidentGraphCopy::DirectSmallTree {
                single_copy_words, ..
            } if self.message_copy_words.is_none() => {
                (role == 0).then_some(*single_copy_words).flatten()
            }
            PreparedResidentGraphCopy::Unchanged {
                outputs,
                single_copy_words,
                ..
            } if role < outputs.len() => *single_copy_words,
            _ => self.message_copy_words.as_ref()?.get(role).copied(),
        }
    }

    /// Whether this prepared copy retains an exact attached Fragment span.
    #[doc(hidden)]
    pub fn requires_fragment_slot(&self) -> bool {
        match &self.prepared {
            PreparedResidentGraphCopy::Graph { stage, .. } => stage.fragment_span.is_some(),
            PreparedResidentGraphCopy::Cursor { commit, .. } => commit.fragment_span.is_some(),
            PreparedResidentGraphCopy::DirectImmediateTuple { .. }
            | PreparedResidentGraphCopy::DirectSmallTree { .. }
            | PreparedResidentGraphCopy::Unchanged { .. } => false,
        }
    }

    /// Semantic words retained by the prepared attached message copy.
    #[doc(hidden)]
    pub fn fragment_words(&self) -> usize {
        match &self.prepared {
            PreparedResidentGraphCopy::Graph { plan, stage, .. }
                if stage.placement == HeapObjectPlacement::Fragment
                    && stage.fragment_span.is_some() =>
            {
                plan.allocation_words
            }
            PreparedResidentGraphCopy::Cursor { commit, .. } => commit.fragment_words,
            PreparedResidentGraphCopy::Graph { .. }
            | PreparedResidentGraphCopy::DirectImmediateTuple { .. }
            | PreparedResidentGraphCopy::DirectSmallTree { .. }
            | PreparedResidentGraphCopy::Unchanged { .. } => 0,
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
    /// Refuses a closed domain before making the copied result visible.
    #[doc(hidden)]
    pub fn commit(self) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        match self.prepared {
            PreparedResidentGraphCopy::Graph {
                destination,
                mut plan,
                stage,
            } => {
                destination
                    .validate_term_publication(self.lease)
                    .map_err(RegionSetTermBuildRejection::TermDomain)?;
                Ok(destination.finish_prepared_term_tail_stage(&mut plan, self.binary_base, stage))
            }
            PreparedResidentGraphCopy::Cursor { cursor, commit, .. } => {
                cursor.validate_publication(self.lease)?;
                let report = cursor.commit().map_err(|error| match error {
                    YoungAllocError::Rejected(error) => error,
                    YoungAllocError::OutOfSpace { .. } => {
                        unreachable!("the copy loan is fully built")
                    }
                })?;
                debug_assert_eq!(report.allocation_words, commit.allocation_words);
                Ok(commit)
            }
            PreparedResidentGraphCopy::DirectImmediateTuple {
                destination,
                source_words,
                include_outputs,
                ..
            } => {
                destination
                    .validate_term_publication(self.lease)
                    .map_err(RegionSetTermBuildRejection::TermDomain)?;
                let words = source_words.len();
                let core = destination
                    .core
                    .as_mut()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                let start = core.descriptor.young_len;
                let end = start + words;
                core.young.words[start..end].copy_from_slice(source_words);
                let exported_root = super::segment::finish_young_direct_object(
                    core,
                    start,
                    words,
                    DirectStartShape::Boxed,
                    DirectKind::Boxed,
                )?;
                let cohort_outputs =
                    include_outputs.then(|| RegionSetTermBuildOutputs::from_buf([exported_root]));
                Ok(RegionSetTermBuildCommit {
                    cohort_outputs,
                    rewritten_existing_roots: None,
                    exported_root,
                    constructed_objects: 1,
                    constructed_words: words,
                    allocation_words: words,
                    fragment_words: 0,
                    fragment_span: None,
                    replacement_young_binary_words: self.binary_base.young_binary_words,
                    replacement_old_binary_words: self.binary_base.old_binary_words,
                    retirement_incident: false,
                })
            }
            PreparedResidentGraphCopy::DirectSmallTree {
                destination, plan, ..
            } => {
                destination
                    .validate_term_publication(self.lease)
                    .map_err(RegionSetTermBuildRejection::TermDomain)?;
                let physical_words = usize::from(plan.physical_words);
                let semantic_words = usize::from(plan.semantic_words);
                let constructed_objects = usize::from(plan.constructed_objects);
                let core = destination
                    .core
                    .as_mut()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                let start = core.descriptor.young_len;
                let end = start + physical_words;
                let exported_root =
                    super::portable_small_message::install_portable_small_tree_into_core(
                        plan, core, start, end, None,
                    )
                    .map_err(|()| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                Ok(RegionSetTermBuildCommit {
                    cohort_outputs: None,
                    rewritten_existing_roots: None,
                    exported_root,
                    constructed_objects,
                    constructed_words: semantic_words,
                    allocation_words: semantic_words,
                    fragment_words: 0,
                    fragment_span: None,
                    replacement_young_binary_words: self.binary_base.young_binary_words,
                    replacement_old_binary_words: self.binary_base.old_binary_words,
                    retirement_incident: false,
                })
            }
            PreparedResidentGraphCopy::Unchanged {
                destination,
                outputs,
                ..
            } => {
                destination
                    .validate_term_publication(self.lease)
                    .map_err(RegionSetTermBuildRejection::TermDomain)?;
                let exported_root = outputs[0];
                Ok(RegionSetTermBuildCommit {
                    cohort_outputs: Some(outputs),
                    rewritten_existing_roots: None,
                    exported_root,
                    constructed_objects: 0,
                    constructed_words: 0,
                    allocation_words: 0,
                    fragment_words: 0,
                    fragment_span: None,
                    replacement_young_binary_words: self.binary_base.young_binary_words,
                    replacement_old_binary_words: self.binary_base.old_binary_words,
                    retirement_incident: false,
                })
            }
        }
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
        DecodedExecutionWord::LocalPid { id, serial } => PreparedTermBuildValue::Node(
            *traversal
                .index
                .get(&RegionSetDetachCoordinate::LocalPid { id, serial })
                .ok_or_else(invalid)?,
        ),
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
    Ready {
        plan: PreparedGraphTermBuild,
        copy_words: Option<Box<[usize]>>,
    },
}

pub(super) type MessageValuesScratch = smallvec::SmallVec<[PreparedTermBuildValue; 16]>;
pub(super) type MessageWorkScratch = smallvec::SmallVec<[(ExecutionWord, usize, bool); 16]>;

pub(super) fn push_message_copy_child(
    word: ExecutionWord,
    reuse_literal: bool,
    values: &mut MessageValuesScratch,
    work: &mut MessageWorkScratch,
) -> Result<usize, RegionSetTermBuildRejection> {
    reserve_one(values)?;
    reserve_one(work)?;
    let destination = values.len();
    values.push(PreparedTermBuildValue::Inline(ExecutionWord::non_value()));
    work.push((word, destination, reuse_literal));
    Ok(destination)
}

fn expand_direct_map(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    start: usize,
    reuse_literal: bool,
    allocator: &OriginAllocator,
    values: &mut MessageValuesScratch,
    work: &mut MessageWorkScratch,
) -> Result<Option<TermBuildNode>, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let Some(view) = DirectMapAllocationView::at(source, space, start).map_err(|_| invalid())?
    else {
        return Ok(None);
    };
    if view.is_private() {
        return Ok(None);
    }
    let pair_count = match view.kind() {
        DirectMapAllocationKind::FlatMap { pair_count } => pair_count,
        DirectMapAllocationKind::HamtHead { map_size, .. } => map_size,
        DirectMapAllocationKind::Bitmap { .. }
        | DirectMapAllocationKind::Leaf
        | DirectMapAllocationKind::Collision { .. } => return Ok(None),
    };
    let child_count = pair_count
        .checked_mul(2)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let mut children = BuildVec::new_in(allocator.clone());
    children
        .try_reserve_exact(child_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    values
        .try_reserve(child_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    work.try_reserve(child_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;

    match view.kind() {
        DirectMapAllocationKind::FlatMap { .. } => {
            if pair_count == 0 {
                return Ok(Some(TermBuildNode::FlatMap {
                    pair_count,
                    children: finish_exact_build_box(children, 0)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                }));
            }
            let keys_word = source
                .word(space, start + 2)
                .map_err(|_| invalid())?
                .decode_execution()
                .map_err(|_| invalid())?;
            let DecodedExecutionWord::Direct(keys_reference) =
                keys_word.decode().map_err(|_| invalid())?
            else {
                return Err(invalid());
            };
            let (keys_space, keys_start, keys_kind) = source
                .direct_coordinate(keys_reference, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?;
            if keys_kind != DirectKind::Boxed {
                return Err(invalid());
            }
            let keys_plan =
                detach_direct_plan(source, keys_space, keys_start).map_err(|_| invalid())?;
            if keys_plan.shape != FragmentObjectShape::Tuple
                || keys_plan.source_span != pair_count + 1
            {
                return Err(invalid());
            }
            for pair in 0..pair_count {
                let key = source
                    .word(keys_space, keys_start + 1 + pair)
                    .map_err(|_| invalid())?
                    .decode_execution()
                    .map_err(|_| invalid())?;
                let value_index = start
                    .checked_add(3)
                    .and_then(|index| index.checked_add(pair))
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                if !matches!(
                    view.field_at(value_index).map_err(|_| invalid())?,
                    Some(DirectMapAllocationField::PublicValue { .. })
                ) {
                    return Err(invalid());
                }
                let value = source
                    .word(space, value_index)
                    .map_err(|_| invalid())?
                    .decode_execution()
                    .map_err(|_| invalid())?;
                children.push(push_message_copy_child(key, reuse_literal, values, work)?);
                children.push(push_message_copy_child(value, reuse_literal, values, work)?);
            }
        }
        DirectMapAllocationKind::HamtHead { .. } => {
            let root = DirectHamtNodeRef::Process {
                space,
                start,
                kind: view.kind(),
            };
            let mut cursor = DirectHamtPairCursor::new(pair_count);
            while let Some([key, value]) = cursor.next_pair(source, root).map_err(|_| invalid())? {
                children.push(push_message_copy_child(key, reuse_literal, values, work)?);
                children.push(push_message_copy_child(value, reuse_literal, values, work)?);
            }
            if children.len() != child_count {
                return Err(invalid());
            }
        }
        DirectMapAllocationKind::Bitmap { .. }
        | DirectMapAllocationKind::Leaf
        | DirectMapAllocationKind::Collision { .. } => unreachable!(),
    }

    Ok(Some(TermBuildNode::FlatMap {
        pair_count,
        children: finish_exact_build_box(children, child_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
    }))
}

fn expand_message_fun(
    reader: &RegionSetTermReadLoan<'_>,
    word: ExecutionWord,
    allocator: &OriginAllocator,
    values: &mut MessageValuesScratch,
    work: &mut MessageWorkScratch,
    reuse_literal: bool,
    carrier: FunCarrier,
) -> Result<Option<TermBuildNode>, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let metadata = reader
        .with_term_ref(word, |term| term.fun_metadata())
        .map_err(|_| invalid())?
        .map_err(|_| invalid())?;
    let Some(metadata) = metadata else {
        return Ok(None);
    };

    let module_word = ExecutionWord::atom(metadata.module().index()).map_err(|_| invalid())?;
    let function_word = ExecutionWord::atom(metadata.function().index()).map_err(|_| invalid())?;
    reserve_one(values)?;
    let module = values.len();
    values.push(PreparedTermBuildValue::Inline(module_word));
    reserve_one(values)?;
    let function = values.len();
    values.push(PreparedTermBuildValue::Inline(function_word));

    let environment_len = metadata.environment_len();
    let mut environment = BuildVec::new_in(allocator.clone());
    environment
        .try_reserve_exact(environment_len)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for child_index in 0..environment_len {
        let child = reader
            .etf_encode_fun_child(word, child_index)
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        environment.push(push_message_copy_child(child, reuse_literal, values, work)?);
    }
    let environment = finish_exact_build_box(environment, environment_len)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;

    Ok(Some(TermBuildNode::Fun {
        module,
        function,
        creator: metadata.creator().cloned(),
        env: environment,
        new_uniq: metadata.new_uniq().copied(),
        arity: metadata.arity(),
        fun_label: metadata.fun_label(),
        index: metadata.index(),
        old_index: metadata.old_index(),
        old_uniq: metadata.old_uniq(),
        carrier,
    }))
}

fn push_message_definition_atom(
    reader: &RegionSetTermReadLoan<'_>,
    definition: ExecutionWord,
    field: usize,
    values: &mut MessageValuesScratch,
) -> Result<usize, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let word = reader
        .etf_encode_tuple_child(definition, field)
        .map_err(|_| invalid())?
        .ok_or_else(invalid)?;
    if !matches!(
        word.decode().map_err(|_| invalid())?,
        DecodedExecutionWord::Atom(_)
    ) {
        return Err(invalid());
    }
    reserve_one(values)?;
    let index = values.len();
    values.push(PreparedTermBuildValue::Inline(word));
    Ok(index)
}

fn expand_message_native_record(
    reader: &RegionSetTermReadLoan<'_>,
    word: ExecutionWord,
    allocator: &OriginAllocator,
    values: &mut MessageValuesScratch,
    work: &mut MessageWorkScratch,
    reuse_literal: bool,
) -> Result<Option<TermBuildNode>, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let Some((definition, field_count, is_exported, fields)) = reader
        .with_term_ref(word, |term| {
            let Some((definition, field_count, is_exported)) = term
                .with_native_record(|record| {
                    (
                        record.definition_word(),
                        record.field_count(),
                        record.is_exported(),
                    )
                })
                .map_err(|_| invalid())?
            else {
                return Ok(None);
            };
            let mut fields = BuildVec::new_in(allocator.clone());
            fields
                .try_reserve_exact(field_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for index in 0..field_count {
                let child = term
                    .with_native_record_field_at(index, |child| child.execution_word())
                    .map_err(|_| invalid())?
                    .ok_or_else(invalid)?;
                fields.push(push_message_copy_child(child, reuse_literal, values, work)?);
            }
            Ok::<_, RegionSetTermBuildRejection>(Some((
                definition,
                field_count,
                is_exported,
                finish_exact_build_box(fields, field_count)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
            )))
        })
        .map_err(|_| invalid())??
    else {
        return Ok(None);
    };

    let definition_root = push_message_copy_child(definition, reuse_literal, values, work)?;
    let module = push_message_definition_atom(reader, definition, 2, values)?;
    let name = push_message_definition_atom(reader, definition, 3, values)?;
    let mut field_names = BuildVec::new_in(allocator.clone());
    field_names
        .try_reserve_exact(field_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for index in 0..field_count {
        field_names.push(push_message_definition_atom(
            reader,
            definition,
            index
                .checked_add(5)
                .ok_or(RegionSetTermBuildRejection::Capacity)?,
            values,
        )?);
    }
    let field_names = finish_exact_build_box(field_names, field_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;

    Ok(Some(TermBuildNode::NativeRecord {
        definition: definition_root,
        definition_fields: None,
        module,
        name,
        is_exported,
        field_names,
        fields,
    }))
}

// A label has ordinary copy purpose even when its source is a qualified
// module literal. Read each public child through the area's checked binding;
// only the payload branch may retain a literal leaf as an existing root.
#[allow(
    clippy::too_many_arguments,
    reason = "literal expansion carries its checked source and builder state for one graph node"
)]
fn expand_literal_area_message_node(
    source: &LiveB5Source<'_>,
    reader: &RegionSetTermReadLoan<'_>,
    reference: ExternalReference,
    word: ExecutionWord,
    allocator: &OriginAllocator,
    values: &mut MessageValuesScratch,
    work: &mut MessageWorkScratch,
    reuse_literal: bool,
    semantic_shell: &mut Option<usize>,
) -> Result<TermBuildNode, RegionSetTermBuildRejection> {
    use crate::execution_word::fragment_lifecycle::{
        B5ExternalIdentityHandoff, JoinedFragmentBinaryProjection,
    };
    use crate::execution_word::structural_fragment::FragmentNumericProjection;
    use crate::vm_identity::LocalIdentityMaterialization;

    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let location = RelocationWordLocation::Root(0);
    let view = LiteralAreaObjectView::at(source, reference, location).map_err(|_| invalid())?;
    let (_, area) = source
        .literal_area_binding(reference, location)
        .map_err(|_| invalid())?;
    let root = area.resolve_external_root(reference).ok_or_else(invalid)?;
    let owner = area.select_internal_root(root).ok_or_else(invalid)?;
    let (backing, projected) = owner.projection().map_err(|_| invalid())?;
    if projected != root {
        return Err(invalid());
    }
    match view.shape() {
        FragmentObjectShape::Cons => {
            let head = view
                .public_value_at(0, location)
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
            let tail = view
                .public_value_at(1, location)
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
            Ok(TermBuildNode::Cons {
                head: push_message_copy_child(head, reuse_literal, values, work)?,
                tail: push_message_copy_child(tail, reuse_literal, values, work)?,
            })
        }
        FragmentObjectShape::Tuple => {
            let count = view.physical_words().checked_sub(1).ok_or_else(invalid)?;
            let mut fields = BuildVec::new_in(allocator.clone());
            fields
                .try_reserve_exact(count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for index in 0..count {
                let child = view
                    .public_value_at(index + 1, location)
                    .map_err(|_| invalid())?
                    .ok_or_else(invalid)?;
                fields.push(push_message_copy_child(child, reuse_literal, values, work)?);
            }
            Ok(TermBuildNode::Tuple {
                fields: finish_exact_build_box(fields, count)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
            })
        }
        FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap => {
            super::message_flat_map::expand_flat_map(
                reader,
                word,
                allocator,
                values,
                work,
                reuse_literal,
            )?
            .ok_or_else(invalid)
        }
        FragmentObjectShape::Float | FragmentObjectShape::BigInt => {
            match backing.numeric_projection(root).map_err(|_| invalid())? {
                FragmentNumericProjection::FloatBits(bits) => Ok(TermBuildNode::Float { bits }),
                FragmentNumericProjection::BigInt { sign, limbs } => {
                    let mut copied = Vec::new();
                    copied
                        .try_reserve_exact(limbs.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    copied.extend(limbs.iter());
                    Ok(TermBuildNode::BigInt {
                        sign: match sign {
                            FragmentBigIntSign::Positive => ResidentBigIntSign::Positive,
                            FragmentBigIntSign::Negative => ResidentBigIntSign::Negative,
                        },
                        limbs: finish_exact_box(copied, limbs.len())
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                    })
                }
            }
        }
        FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid => {
            let identity = match owner
                .clone_external_identity_for_portable(root)
                .map_err(|_| invalid())?
            {
                Some(B5ExternalIdentityHandoff::Ref(value)) => {
                    LocalIdentityMaterialization::Ref(value)
                }
                Some(B5ExternalIdentityHandoff::Port(value)) => {
                    LocalIdentityMaterialization::Port(value)
                }
                Some(B5ExternalIdentityHandoff::Pid(value)) => {
                    LocalIdentityMaterialization::Pid(value)
                }
                None => backing
                    .identity_projection(root)
                    .map_err(|_| invalid())?
                    .materialize(owner.vm()),
            };
            match identity {
                LocalIdentityMaterialization::Ref(identity) => Ok(TermBuildNode::Ref { identity }),
                LocalIdentityMaterialization::Port(identity) => {
                    Ok(TermBuildNode::Port { identity })
                }
                LocalIdentityMaterialization::Pid(identity) => Ok(TermBuildNode::Pid { identity }),
            }
        }
        FragmentObjectShape::Resource => Ok(TermBuildNode::Resource {
            descriptor: Some(ContainedResourceDescriptor::new(
                area.joined_resource_identity(root)
                    .map_err(|_| invalid())?
                    .clone_resource(),
            )),
        }),
        FragmentObjectShape::MagicRef => {
            let magic = area.joined_magic_projection(root).map_err(|_| invalid())?;
            Ok(TermBuildNode::MagicRef {
                descriptor: Some(ContainedMagicRefDescriptor::deferred(
                    magic.identity.clone(),
                    magic.payload.clone(),
                )),
            })
        }
        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
            if let JoinedFragmentBinaryProjection::Leased {
                owner,
                bit_start,
                bit_len,
                ..
            } = owner
                .joined_binary_projection(root)
                .map_err(|_| invalid())?
            {
                *semantic_shell = Some(ERL_REFC_BITS_WORDS);
                return Ok(TermBuildNode::Binary {
                    kind: if bit_len.is_multiple_of(8) {
                        ObjectKind::Binary
                    } else {
                        ObjectKind::BitBinary
                    },
                    bit_start,
                    bit_len,
                    payload: Some(TermBuildBinaryPayload::Leased(
                        ResidentBinaryLeaseDescriptor::from_validated_owner(
                            BinaryLeaseGeneration::Young,
                            owner.clone_pinned_exact().map_err(|_| invalid())?,
                        ),
                    )),
                    source: TermBuildBinarySource::Refc,
                });
            }
            let binary = area
                .joined_binary_semantic_view(root)
                .map_err(|_| invalid())?;
            let byte_count = usize::try_from(binary.bit_len().div_ceil(8))
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(byte_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for byte in 0..byte_count {
                let start = u64::try_from(byte)
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?
                    .checked_mul(8)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let (bits, _) = binary.chunk_bits(start).ok_or_else(invalid)?;
                bytes.push((bits >> 56) as u8);
            }
            let bit_len = binary.bit_len();
            *semantic_shell = Some(
                usize::try_from(bit_len.div_ceil(64))
                    .ok()
                    .and_then(|words| words.checked_add(2))
                    .ok_or(RegionSetTermBuildRejection::Capacity)?,
            );
            let payload = if bit_len <= BINARY_INLINE_BITS_LIMIT {
                TermBuildBinaryPayload::Inline(OwnedBinaryBytes::from_vec(bytes))
            } else {
                let owner = BinaryOwnerLease::try_from_prepared_bytes(bytes)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                TermBuildBinaryPayload::Leased(ResidentBinaryLeaseDescriptor::from_validated_owner(
                    BinaryLeaseGeneration::Young,
                    owner,
                ))
            };
            Ok(TermBuildNode::Binary {
                kind: binary.kind(),
                bit_start: 0,
                bit_len,
                payload: Some(payload),
                source: TermBuildBinarySource::Refc,
            })
        }
        FragmentObjectShape::Fun => {
            let fun = backing.fun_projection(root).map_err(|_| invalid())?;
            let module = push_message_copy_atom(&fun.module, values)?;
            let function = push_message_copy_atom(&fun.function, values)?;
            let mut env = BuildVec::new_in(allocator.clone());
            env.try_reserve_exact(fun.env.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for index in 0..fun.env.len() {
                let child = view
                    .public_value_at(1 + FRAGMENT_FUN_METADATA_WORDS + index, location)
                    .map_err(|_| invalid())?
                    .ok_or_else(invalid)?;
                env.push(push_message_copy_child(child, reuse_literal, values, work)?);
            }
            let creator = fun
                .creator
                .map(|payload| match payload.materialize(owner.vm()) {
                    LocalIdentityMaterialization::Pid(value) => Ok(value),
                    _ => Err(invalid()),
                })
                .transpose()?;
            Ok(TermBuildNode::Fun {
                module,
                function,
                creator,
                env: finish_exact_build_box(env, fun.env.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                new_uniq: fun.new_uniq,
                arity: fun.arity,
                fun_label: fun.fun_label,
                index: fun.index,
                old_index: fun.old_index,
                old_uniq: fun.old_uniq,
                carrier: fun.carrier.literal_copy(),
            })
        }
        FragmentObjectShape::NativeRecord => {
            let record = backing
                .native_record_projection(root)
                .map_err(|_| invalid())?;
            let definition = view
                .public_value_at(1, location)
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
            let definition = push_message_copy_child(definition, reuse_literal, values, work)?;
            let module = push_message_copy_atom(&record.module, values)?;
            let name = push_message_copy_atom(&record.name, values)?;
            let mut field_names = BuildVec::new_in(allocator.clone());
            let mut fields = BuildVec::new_in(allocator.clone());
            let count = record.field_count();
            field_names
                .try_reserve_exact(count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            fields
                .try_reserve_exact(count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for index in 0..count {
                field_names.push(push_message_copy_atom(
                    &record.field_name(index).ok_or_else(invalid)?,
                    values,
                )?);
                let physical_index = record.value_index(index).ok_or_else(invalid)?;
                let child = view
                    .public_value_at(physical_index + 2, location)
                    .map_err(|_| invalid())?
                    .ok_or_else(invalid)?;
                fields.push(push_message_copy_child(child, reuse_literal, values, work)?);
            }
            Ok(TermBuildNode::NativeRecord {
                definition,
                definition_fields: None,
                module,
                name,
                is_exported: record.is_exported,
                field_names: finish_exact_build_box(field_names, count)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                fields: finish_exact_build_box(fields, count)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
            })
        }
    }
}

fn push_message_copy_atom(
    atom: &AtomIndex,
    values: &mut MessageValuesScratch,
) -> Result<usize, RegionSetTermBuildRejection> {
    reserve_one(values)?;
    let index = values.len();
    values.push(PreparedTermBuildValue::Inline(
        ExecutionWord::atom(atom.index())
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
    ));
    Ok(index)
}

// Reserve room for one more element so the following push cannot allocate.
#[inline]
fn reserve_one<A: smallvec::Array>(
    vector: &mut smallvec::SmallVec<A>,
) -> Result<(), RegionSetTermBuildRejection> {
    if vector.len() == vector.capacity() {
        vector
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    }
    Ok(())
}

fn finish_message_slice<T: Copy>(
    values: &[T],
    allocator: &OriginAllocator,
) -> Result<BuildBox<T>, RegionSetTermBuildRejection> {
    let count = values.len();
    let mut exact = BuildVec::new_in(allocator.clone());
    if count == 0 {
        return Ok(exact.into_boxed_slice());
    }
    exact
        .try_reserve_exact(count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    if !has_exact_build_capacity(&exact, count) {
        return Err(RegionSetTermBuildRejection::Allocation);
    }
    exact.extend_from_slice(values);
    finish_exact_build_box(exact, count).map_err(|_| RegionSetTermBuildRejection::Allocation)
}

fn finish_message_array<T: Copy>(
    values: BuildVec<T>,
) -> Result<BuildBox<T>, RegionSetTermBuildRejection> {
    let count = values.len();
    if values.capacity() == count {
        return finish_exact_build_box(values, count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation);
    }
    finish_message_slice(&values, values.allocator())
}

fn unchanged_message_outputs(
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
) -> Result<RegionSetTermBuildOutputs, RegionSetTermBuildRejection> {
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    if !plan.nodes.is_empty() {
        return Err(invalid());
    }
    let selected = plan
        .cohort_outputs
        .as_ref()
        .map(|outputs| outputs.values.as_ref())
        .unwrap_or(core::slice::from_ref(&plan.root));
    let mut outputs = RegionSetTermBuildOutputs::new();
    outputs
        .try_reserve_exact(selected.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for selected in selected {
        let word = match plan.values.get(*selected).ok_or_else(invalid)? {
            PreparedTermBuildValue::Inline(word) => *word,
            PreparedTermBuildValue::ExistingRoot(index) => {
                *existing_roots.get(*index).ok_or_else(invalid)?
            }
            PreparedTermBuildValue::Node(_) | PreparedTermBuildValue::ImportedRole(_) => {
                return Err(invalid());
            }
        };
        outputs.push(word);
    }
    Ok(outputs)
}

// Expand a message graph into the destination plan in one walk. Each reachable
// occurrence becomes its own node, in work-stack order, with its placement,
// packed start shapes and allocation words accumulated as it is created. The
// walk validates every object it reads with the same coordinate and extent
// checks the detach trace makes, and refuses before any destination write.
#[allow(
    clippy::too_many_arguments,
    reason = "the copy retains its source, limits and work receipt"
)]
fn expand_message_graph(
    source: &LiveB5Source<'_>,
    reader: &RegionSetTermReadLoan<'_>,
    roots: &[ExecutionWord],
    direct_capacity: usize,
    cold_capacity: usize,
    literal_reuse_payload: bool,
    existing_roots: &mut BuildVec<ExecutionWord>,
    work_budget: Option<usize>,
    work_performed: &mut usize,
) -> Result<MessageExpansion, RegionSetTermBuildRejection> {
    macro_rules! charge_work {
        ($amount:expr) => {{
            let amount = $amount;
            if work_budget.is_some_and(|budget| amount > budget.saturating_sub(*work_performed)) {
                return Ok(MessageExpansion::Overflow);
            }
            *work_performed = work_performed.saturating_add(amount);
        }};
    }
    let invalid = || RegionSetTermBuildRejection::InvalidBuiltTerm;
    let allocator = capture_allocator();
    let mut values = MessageValuesScratch::new();
    let mut nodes: smallvec::SmallVec<[TermBuildNode; 8]> = smallvec::SmallVec::new();
    let mut placements: smallvec::SmallVec<[TermBuildNodePlacement; 8]> = smallvec::SmallVec::new();
    let mut starts: smallvec::SmallVec<[PlannedDirectStart; 16]> = smallvec::SmallVec::new();
    let mut outputs = BuildVec::new_in(allocator.clone());
    let mut work = MessageWorkScratch::new();
    outputs
        .try_reserve_exact(roots.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for (root_index, root) in roots.iter().enumerate() {
        reserve_one(&mut values)?;
        reserve_one(&mut work)?;
        let slot = values.len();
        values.push(PreparedTermBuildValue::Inline(ExecutionWord::non_value()));
        work.push((*root, slot, literal_reuse_payload && root_index == 0));
        outputs.push(slot);
    }
    let mut direct_words = 0usize;
    let mut cold_descriptors = 0usize;
    let mut young_binary_words = 0usize;
    let mut allocation_words = 0usize;
    let mut copy_words: smallvec::SmallVec<[usize; 4]> = smallvec::SmallVec::new();
    if roots.len() > copy_words.capacity() {
        copy_words
            .try_reserve_exact(roots.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    }
    copy_words.resize(roots.len(), 0usize);
    let mut signal_shapes = true;
    let mut pending_roots = roots.len();
    let mut role = 0;
    while !work.is_empty() {
        charge_work!(1);
        if work.len() == pending_roots {
            pending_roots -= 1;
            role = pending_roots;
        }
        let (word, slot, reuse_literal) = work.pop().expect("a pending message occurrence");
        let global_fun = if role == 0 {
            match word.decode().map_err(|_| invalid())? {
                DecodedExecutionWord::External(reference) => {
                    let index =
                        usize::try_from(reference.owner_slot() - 1).map_err(|_| invalid())?;
                    let (_, plan, record) = source.record_pointer(index).map_err(|_| invalid())?;
                    plan.kind == DescriptorRecordKind::ResidentFun
                        && record.fun().carrier == FunCarrier::GlobalExport
                }
                _ => false,
            }
        } else {
            false
        };
        let literal_area = match word.decode().map_err(|_| invalid())? {
            DecodedExecutionWord::External(reference) => source
                .literal_area_binding(reference, RelocationWordLocation::Root(0))
                .is_ok(),
            _ => false,
        };
        // A peer cannot reuse source coordinates, and copying here would
        // discard the literal origin needed by unread release. The detached
        // path retains that provenance and its admission transaction.
        if !literal_reuse_payload && literal_area {
            return Ok(MessageExpansion::Unsupported);
        }
        // Same-owner litopt copying retains original Area and export literals.
        if reuse_literal && (literal_area || global_fun) {
            existing_roots
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            let existing_root = existing_roots.len();
            existing_roots.push(word);
            values[slot] = PreparedTermBuildValue::ExistingRoot(existing_root);
            continue;
        }
        let mut semantic_shell = None;
        let node = match word.decode().map_err(|_| invalid())? {
            DecodedExecutionWord::LocalPid { id, serial } => TermBuildNode::Pid {
                identity: Pid::from_internal(source.core.vm.clone(), id, serial),
            },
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
                if let Some(map) =
                    DirectMapAllocationView::at(source, space, index).map_err(|_| invalid())?
                {
                    if map.is_private() {
                        return Err(invalid());
                    }
                    let large = matches!(map.kind(),
                        DirectMapAllocationKind::FlatMap { pair_count } if pair_count > PERSISTENT_FLAT_MAP_LIMIT)
                        || matches!(map.kind(), DirectMapAllocationKind::HamtHead { map_size, .. } if map_size > PERSISTENT_FLAT_MAP_LIMIT);
                    if work_budget.is_some() {
                        if large {
                            return Ok(MessageExpansion::Unsupported);
                        }
                        let DirectMapAllocationKind::FlatMap { pair_count } = map.kind() else {
                            return Ok(MessageExpansion::Unsupported);
                        };
                        charge_work!(pair_count.saturating_mul(2));
                    }
                    let node = if large {
                        super::message_flat_map::expand_flat_map(
                            reader,
                            word,
                            &allocator,
                            &mut values,
                            &mut work,
                            reuse_literal,
                        )?
                    } else {
                        expand_direct_map(
                            source,
                            space,
                            index,
                            reuse_literal,
                            &allocator,
                            &mut values,
                            &mut work,
                        )?
                    };
                    let Some(node) = node else {
                        return Ok(MessageExpansion::Unsupported);
                    };
                    node
                } else {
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
                    charge_work!(plan.source_span);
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
                        FragmentObjectShape::Ref => {
                            let header =
                                LiveRegionSemanticSource::direct_header(source, space, index)
                                    .map_err(|_| invalid())?;
                            let payload = source
                                .direct_ref_payload(space, index, header)
                                .map_err(|_| invalid())?;
                            TermBuildNode::Ref {
                                identity: Ref::from_internal(source.core.vm.clone(), payload.ids()),
                            }
                        }
                        FragmentObjectShape::Float => {
                            let header =
                                LiveRegionSemanticSource::direct_header(source, space, index)
                                    .map_err(|_| invalid())?;
                            let bits = source
                                .direct_float_bits(space, index, header)
                                .map_err(|_| invalid())?;
                            TermBuildNode::Float { bits }
                        }
                        FragmentObjectShape::Cons => {
                            let child = |offset: usize,
                                         values: &mut MessageValuesScratch,
                                         work: &mut MessageWorkScratch|
                             -> Result<usize, RegionSetTermBuildRejection> {
                            let field = source
                                .word(space, index + offset)
                                .map_err(|_| invalid())?
                                .decode_execution()
                                .map_err(|_| invalid())?;
                            reserve_one(values)?;
                            reserve_one(work)?;
                            let destination = values.len();
                            values.push(PreparedTermBuildValue::Inline(ExecutionWord::non_value()));
                            work.push((field, destination, reuse_literal));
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
                                values.push(PreparedTermBuildValue::Inline(
                                    ExecutionWord::non_value(),
                                ));
                                work.push((field, destination, reuse_literal));
                                fields.push(destination);
                            }
                            TermBuildNode::Tuple {
                                fields: finish_exact_build_box(fields, count)
                                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                            }
                        }
                        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                            super::message_binary::expand_binary(source, space, index, end, &plan)?
                        }
                        _ => return Ok(MessageExpansion::Unsupported),
                    }
                }
            }
            DecodedExecutionWord::External(reference) => {
                source
                    .validate_external(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
                let slot_index =
                    usize::try_from(reference.owner_slot() - 1).map_err(|_| invalid())?;
                let (_, record, descriptor) =
                    source.record_pointer(slot_index).map_err(|_| invalid())?;
                // Variable-sized cold records need their bounded detach
                // consumer. Literal payloads have already been retained above.
                if work_budget.is_some()
                    && !matches!(
                        record.kind,
                        DescriptorRecordKind::ResidentPid
                            | DescriptorRecordKind::ResidentRef
                            | DescriptorRecordKind::ResidentPort
                    )
                {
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
                    DescriptorRecordKind::ResidentPort => TermBuildNode::Port {
                        identity: reader
                            .with_term_ref(word, |term| match term.external_descriptor() {
                                Ok(Some(ResidentDescriptorView::Port(value))) => {
                                    Some(value.identity.clone())
                                }
                                _ => None,
                            })
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?,
                    },
                    DescriptorRecordKind::ResidentResource => {
                        let resource = reader
                            .with_term_ref(word, |term| match term.external_descriptor() {
                                Ok(Some(ResidentDescriptorView::Resource(value))) => {
                                    Some(value.resource.clone())
                                }
                                _ => None,
                            })
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?;
                        TermBuildNode::Resource {
                            descriptor: Some(ContainedResourceDescriptor::new(resource)),
                        }
                    }
                    DescriptorRecordKind::ResidentMagicRef => {
                        let (identity, payload) = reader
                            .with_term_ref(word, |term| match term.external_descriptor() {
                                Ok(Some(ResidentDescriptorView::MagicRef(value))) => {
                                    Some((value.identity.clone(), value.payload.clone()))
                                }
                                _ => None,
                            })
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?;
                        TermBuildNode::MagicRef {
                            descriptor: Some(ContainedMagicRefDescriptor::deferred(
                                identity, payload,
                            )),
                        }
                    }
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
                    DescriptorRecordKind::ResidentMatchContext => {
                        let (binary, bit_position, bit_end) = reader
                            .with_term_ref(word, |term| match term.external_descriptor() {
                                Ok(Some(ResidentDescriptorView::MatchContext(context))) => Some((
                                    context.source,
                                    context.bit_position.get(),
                                    context.bit_end,
                                )),
                                _ => None,
                            })
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?;
                        TermBuildNode::MatchContext {
                            source: push_message_copy_child(
                                binary,
                                reuse_literal,
                                &mut values,
                                &mut work,
                            )?,
                            expected: None,
                            bit_position,
                            bit_end,
                        }
                    }
                    DescriptorRecordKind::ResidentFun => {
                        match expand_message_fun(
                            reader,
                            word,
                            &allocator,
                            &mut values,
                            &mut work,
                            reuse_literal,
                            if role == 0 {
                                descriptor.fun().carrier
                            } else {
                                descriptor.fun().carrier.literal_copy()
                            },
                        )? {
                            Some(node) => node,
                            None => return Ok(MessageExpansion::Unsupported),
                        }
                    }
                    DescriptorRecordKind::ResidentNativeRecord => {
                        match expand_message_native_record(
                            reader,
                            word,
                            &allocator,
                            &mut values,
                            &mut work,
                            reuse_literal,
                        )? {
                            Some(node) => node,
                            None => return Ok(MessageExpansion::Unsupported),
                        }
                    }
                    DescriptorRecordKind::ResidentLiteralArea => expand_literal_area_message_node(
                        source,
                        reader,
                        reference,
                        word,
                        &allocator,
                        &mut values,
                        &mut work,
                        reuse_literal,
                        &mut semantic_shell,
                    )?,
                    _ => return Ok(MessageExpansion::Unsupported),
                }
            }
        };
        // Local PIDs and ports have immediate BEAM semantics even though
        // this representation keeps typed cold metadata. A same-owner copy
        // retains those exact words for either role, with no message stock.
        if literal_reuse_payload
            && match &node {
                TermBuildNode::Pid { identity } => identity.beam_heap_words() == 0,
                TermBuildNode::Port { identity } => identity.beam_heap_words() == 0,
                _ => false,
            }
        {
            existing_roots
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            let existing_root = existing_roots.len();
            existing_roots.push(word);
            values[slot] = PreparedTermBuildValue::ExistingRoot(existing_root);
            continue;
        }
        let placement = node.selected_seal_placement(
            &mut direct_words,
            &mut cold_descriptors,
            &mut young_binary_words,
        )?;
        if direct_words > direct_capacity || cold_descriptors > cold_capacity {
            return Ok(MessageExpansion::Overflow);
        }
        let constructed_words = node.allocation_words()?;
        // Each admitted constructor has the OTP copy shell it writes. Native
        // records retain their separate definition edge in this same worklist;
        // their header debit must not fold that definition into the instance.
        let shell = match &node {
            TermBuildNode::Cons { .. }
            | TermBuildNode::Tuple { .. }
            | TermBuildNode::Float { .. }
            | TermBuildNode::Ref { .. }
            | TermBuildNode::Pid { .. }
            | TermBuildNode::Port { .. }
            | TermBuildNode::BigInt { .. }
            | TermBuildNode::MagicRef { .. }
            | TermBuildNode::Resource { .. }
            | TermBuildNode::FlatMap { .. }
            | TermBuildNode::HamtMap { .. }
            | TermBuildNode::NativeRecord { .. } => constructed_words,
            // Message expansion normalizes ordinary Direct binaries to Refc:
            // a retained BinRef view costs eight words even for a small view.
            // An Area source supplies its qualified original shell explicitly.
            TermBuildNode::Binary {
                source: TermBuildBinarySource::Refc,
                ..
            } => semantic_shell.unwrap_or(constructed_words),
            TermBuildNode::Fun { .. } => {
                if global_fun {
                    0
                } else {
                    constructed_words
                }
            }
            // Internal queue conversion continues to support contexts. They
            // are not public signal values, and this plan cannot price a send.
            _ => {
                signal_shapes = false;
                0
            }
        };
        copy_words[role] = copy_words[role].saturating_add(shell).min(256_000);
        allocation_words = allocation_words
            .checked_add(constructed_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if let TermBuildNode::HamtMap { route, .. } = &node {
            let base = starts.len();
            starts
                .try_reserve(route.physical_words())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            starts.resize(
                base + route.physical_words(),
                PlannedDirectStart::public(DirectStartShape::Interior),
            );
            for start in route.starts() {
                let offset = base
                    .checked_add(start.offset)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let shape = if start.shape == FragmentObjectShape::Cons {
                    DirectStartShape::Cons
                } else {
                    DirectStartShape::Boxed
                };
                starts[offset] = if start.private {
                    PlannedDirectStart::private(shape)
                } else {
                    PlannedDirectStart::public(shape)
                };
            }
        } else {
            for (shape, words) in node.selected_seal_direct_shapes()? {
                if words == 0 {
                    continue;
                }
                starts
                    .try_reserve(words)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                starts.push(PlannedDirectStart::public(shape));
                starts.extend(core::iter::repeat_n(
                    PlannedDirectStart::public(DirectStartShape::Interior),
                    words - 1,
                ));
            }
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
    let mut exact_nodes = BuildVec::new_in(allocator.clone());
    if !nodes.is_empty() {
        exact_nodes
            .try_reserve_exact(nodes.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        exact_nodes.extend(nodes);
    }
    let sealed_copy_words = if signal_shapes {
        let mut exact = Vec::new();
        exact
            .try_reserve_exact(roots.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        exact.extend_from_slice(&copy_words);
        Some(
            finish_exact_box(exact, roots.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
        )
    } else {
        None
    };
    Ok(MessageExpansion::Ready {
        plan: PreparedGraphTermBuild {
            cohort_outputs: Some(PreparedTermBuildCohortOutputScratch {
                values: finish_exact_build_box(outputs, output_count)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                words: Some(output_words.into_boxed_slice()),
            }),
            values: finish_message_slice(&values, &allocator)?,
            nodes: exact_nodes,
            root,
            node_placements: finish_message_slice(&placements, &allocator)?,
            direct_starts: finish_message_slice(&starts, &allocator)?,
            direct_words,
            allocation_words,
            cold_descriptors,
            young_binary_words,
            message_purpose: TermBuildMessagePurpose::Ordinary,
            active_writable_alias: None,
        },
        copy_words: sealed_copy_words,
    })
}

impl RegionSetOwner {
    #[allow(
        clippy::too_many_arguments,
        reason = "the original source, placement, work receipt and callback state remain independent"
    )]
    fn try_cursor_message_copy<R, State>(
        &mut self,
        source_owner: Option<&Self>,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        binary_base: RegionSetFragmentInstallVHeapBase,
        allocation: Option<RegionSetIncomingMessageAllocation>,
        work_budget: Option<usize>,
        work_performed: &mut usize,
        callback_state: State,
        finish: impl for<'loan> FnOnce(State, RegionSetGraphCopyCommitLoan<'loan>) -> R,
    ) -> Result<CursorMessageAttempt<R, State>, RegionSetTermBuildRejection> {
        if roots.is_empty() {
            return Ok(CursorMessageAttempt::Unsupported(callback_state));
        }
        let mut outputs = {
            let mut words = RegionSetTermBuildOutputs::new();
            words
                .try_reserve_exact(roots.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            words.resize(roots.len(), ExecutionWord::nil());
            Some(words)
        };
        let mut fees = if roots.len() > 1 {
            let mut fees = Vec::new();
            fees.try_reserve_exact(roots.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            fees.resize(roots.len(), 0usize);
            Some(
                finish_exact_box(fees, roots.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
            )
        } else {
            None
        };
        let mut direct_words = 0usize;
        let mut cold_slots = 0usize;
        let mut allocation_words = 0usize;
        let mut constructed_objects = 0usize;
        let mut prices_send = true;
        let mut measured_fees = [0usize; 1];
        // The peer remains immutably borrowed through both passes. Only the
        // destination changes, so its source needs one qualification.
        let peer = source_owner
            .map(LiveB5Source::open_region_set_detach)
            .transpose()
            .map_err(map_term_build_relocation_rejection)?;
        {
            // A peer supplies every source projection. Destination metadata
            // only bounds reservation and is requalified by cursor admission.
            let target = if peer.is_none() {
                Some(
                    LiveB5Source::open_region_set_detach(self)
                        .map_err(map_term_build_relocation_rejection)?,
                )
            } else {
                None
            };
            let source = peer
                .as_ref()
                .or(target.as_ref())
                .expect("the original peer or same-owner source remains borrowed");
            let core = self
                .core
                .as_ref()
                .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            let descriptor = core.descriptor;
            let limit = if descriptor.old_capacity == 0 {
                descriptor.young_capacity
            } else {
                descriptor
                    .young_capacity
                    .min(descriptor.old_capacity.saturating_sub(descriptor.old_len))
            };
            let direct_limit = limit.saturating_sub(descriptor.young_len);
            let cold_bound = if source_owner.is_some() {
                MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize
            } else {
                descriptor.cold_capacity
            };
            let cold_limit = cold_bound
                .saturating_sub(core.cold.len())
                .saturating_add(core.free_cold_slots.len());
            for (role, root) in roots.iter().copied().enumerate() {
                let measured = match YoungCursor::measure_message_root(
                    source,
                    root,
                    source_owner.is_none(),
                    role == 0,
                    direct_limit.saturating_sub(direct_words),
                    cold_limit.saturating_sub(cold_slots),
                    work_budget,
                    work_performed,
                )? {
                    MessageMeasure::Ready(measured) => measured,
                    MessageMeasure::Miss => return Ok(CursorMessageAttempt::Miss(callback_state)),
                    MessageMeasure::Unsupported => {
                        return Ok(CursorMessageAttempt::Unsupported(callback_state));
                    }
                };
                direct_words = direct_words
                    .checked_add(measured.direct_words)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                cold_slots = cold_slots
                    .checked_add(measured.cold_slots)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                allocation_words = allocation_words
                    .checked_add(measured.allocation_words)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                constructed_objects = constructed_objects
                    .checked_add(measured.constructed_objects)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                prices_send &= measured.prices_send;
                if let Some(fees) = &mut fees {
                    fees[role] = measured.allocation_words.min(256_000);
                } else {
                    measured_fees[0] = measured.allocation_words.min(256_000);
                }
            }
        }
        if source_owner.is_some() {
            let core = self
                .core
                .as_ref()
                .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            let additional = cold_slots.saturating_sub(core.free_cold_slots.len());
            let extent = core
                .cold
                .len()
                .checked_add(additional)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            self.reserve_cold_capacity(extent)?;
        }
        let placement = allocation.map_or(HeapObjectPlacement::Fragment, |allocation| {
            allocation.placement(Some(allocation_words))
        });
        let mut state = RegionSetSegmentState::default();
        let mut segment = self.open_segment(&mut state);
        let Some(mut cursor) = segment.open_young_cursor_in(placement)? else {
            return Ok(CursorMessageAttempt::Miss(callback_state));
        };
        let mut exported_root = ExecutionWord::nil();
        for (role, root) in roots.iter().copied().enumerate() {
            let word = match cursor.copy_message_root(peer.as_ref(), root, role == 0) {
                Ok(word) => word,
                Err(YoungAllocError::OutOfSpace { .. }) => {
                    return Ok(CursorMessageAttempt::Miss(callback_state));
                }
                Err(YoungAllocError::Rejected(error)) => return Err(error),
            };
            if role == 0 {
                exported_root = word;
            }
            if let Some(outputs) = &mut outputs {
                outputs[role] = word;
            }
        }
        let report = cursor.allocation_report();
        if report.allocation_words != allocation_words
            || cursor.direct_words_written() != direct_words
        {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let young_binary_words = binary_base
            .young_binary_words
            .checked_add(report.young_binary_words_added)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let old_binary_words = binary_base
            .old_binary_words
            .checked_add(report.old_binary_words_added)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let fragment_span = cursor.prepare_fragment_span()?;
        let commit = RegionSetTermBuildCommit {
            cohort_outputs: outputs,
            rewritten_existing_roots: None,
            exported_root,
            constructed_objects,
            constructed_words: direct_words,
            allocation_words,
            fragment_words: if placement == HeapObjectPlacement::Fragment {
                allocation_words
            } else {
                0
            },
            fragment_span,
            replacement_young_binary_words: young_binary_words,
            replacement_old_binary_words: old_binary_words,
            retirement_incident: false,
        };
        if !prices_send {
            fees = None;
        }
        let single_copy_words = (prices_send && roots.len() == 1).then_some(measured_fees[0]);
        Ok(CursorMessageAttempt::Completed(finish(
            callback_state,
            RegionSetGraphCopyCommitLoan {
                _source: source_owner,
                lease,
                prepared: PreparedResidentGraphCopy::Cursor {
                    cursor,
                    commit,
                    single_copy_words,
                },
                binary_base,
                message_copy_words: fees,
            },
        )))
    }

    /// Prepare a fitting message copy within its original owner.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the lexical copy retains its placement and work receipt"
    )]
    pub fn with_prepared_same_owner_message_copy<R>(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
        binary_base: RegionSetFragmentInstallVHeapBase,
        incoming: Option<RegionSetIncomingMessageAllocation>,
        work_budget: usize,
        work_performed: &mut usize,
        callback: impl for<'loan> FnOnce(Option<RegionSetGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        self.validate_term_publication(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        self.shallow_validate_root_word(&identity, root)
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let measured = {
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_term_build_relocation_rejection)?;
            Self::measure_tuple_copy(&source, &[root], Some(work_budget), work_performed)?
        };
        match measured {
            TupleCopyMeasure::Ready(copy) => self.with_cursor_tuple_copy(
                None,
                lease,
                copy,
                binary_base,
                ResidentGraphCopyPurpose::Message(incoming),
                callback,
            ),
            TupleCopyMeasure::Miss => Ok(callback(None)),
            TupleCopyMeasure::OtherGraph => self.with_prepared_same_owner_message_conversion_inner(
                lease,
                root,
                None,
                binary_base,
                Some(incoming),
                Some(work_budget),
                work_performed,
                |attempt| {
                    callback(match attempt {
                        RegionSetSameOwnerMessageConversionAttempt::Fit(copy) => Some(copy),
                        RegionSetSameOwnerMessageConversionAttempt::NeedsInventory(_) => None,
                    })
                },
            ),
        }
    }

    // Scalar eligibility retains no destination stage. Actual capacity and
    // publication belong to the common cursor used by both copy consumers.
    fn measure_tuple_copy(
        source: &LiveB5Source<'_>,
        roots: &[ExecutionWord],
        work_budget: Option<usize>,
        work_performed: &mut usize,
    ) -> Result<TupleCopyMeasure, RegionSetTermBuildRejection> {
        let [root] = roots else {
            return Ok(TupleCopyMeasure::OtherGraph);
        };
        let DecodedExecutionWord::Direct(reference) = root
            .decode()
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
        else {
            return Ok(TupleCopyMeasure::OtherGraph);
        };
        if reference.kind() != DirectKind::Boxed {
            return Ok(TupleCopyMeasure::OtherGraph);
        }
        let (space, start, _) = source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .map_err(map_term_build_relocation_rejection)?;
        let header = source
            .word(space, start)
            .map_err(map_term_build_relocation_rejection)?
            .decode_control()
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        if !matches!(header, ObjectStorageControl::Header(header) if header.kind() == ObjectKind::Tuple)
        {
            return Ok(TupleCopyMeasure::OtherGraph);
        }
        let direct = detach_direct_plan(source, space, start)
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        if direct.shape != FragmentObjectShape::Tuple || direct.source_span == 1 {
            return Ok(TupleCopyMeasure::OtherGraph);
        }
        let words = direct.source_span;
        let end = start
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let live_len = match space {
            DirectSpace::Young => source.descriptor.young_len,
            DirectSpace::Old => source.descriptor.old_len,
        };
        if end > live_len {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        if let Some(budget) = work_budget {
            if words > source.descriptor.young_capacity - source.descriptor.young_len
                || words > budget.saturating_sub(*work_performed)
            {
                return Ok(TupleCopyMeasure::Miss);
            }
            *work_performed = work_performed.saturating_add(words);
            let target_end = source
                .descriptor
                .young_len
                .checked_add(words)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            if !collection::direct_tail_fits(source.descriptor, target_end) {
                return Ok(TupleCopyMeasure::Miss);
            }
        }
        for index in start + 1..end {
            if work_budget.is_some_and(|budget| *work_performed >= budget) {
                return Ok(TupleCopyMeasure::Miss);
            }
            *work_performed = work_performed.saturating_add(1);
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
                return Ok(TupleCopyMeasure::OtherGraph);
            }
        }
        if work_budget.is_some_and(|budget| words > budget.saturating_sub(*work_performed)) {
            return Ok(TupleCopyMeasure::Miss);
        }
        *work_performed = work_performed.saturating_add(words);
        Ok(TupleCopyMeasure::Ready(MeasuredTupleCopy {
            source_space: space,
            source_start: start,
            words,
        }))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one lexical copy joins its original source, lease, placement and result callback"
    )]
    fn with_cursor_tuple_copy<R>(
        &mut self,
        source_owner: Option<&Self>,
        lease: &SchedulerTermLease,
        copy: MeasuredTupleCopy,
        binary_base: RegionSetFragmentInstallVHeapBase,
        purpose: ResidentGraphCopyPurpose,
        callback: impl for<'loan> FnOnce(Option<RegionSetGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        let placement = match purpose {
            ResidentGraphCopyPurpose::Ordinary => HeapObjectPlacement::Heap,
            ResidentGraphCopyPurpose::Message(allocation) => allocation
                .map_or(HeapObjectPlacement::Fragment, |allocation| {
                    allocation.placement(Some(copy.words))
                }),
        };
        let mut outputs = if matches!(purpose, ResidentGraphCopyPurpose::Ordinary) {
            Some(RegionSetTermBuildOutputs::from_buf([ExecutionWord::nil()]))
        } else {
            None
        };
        let peer = source_owner
            .map(LiveB5Source::open_region_set_detach)
            .transpose()
            .map_err(map_term_build_relocation_rejection)?;
        let mut state = RegionSetSegmentState::default();
        let mut segment = self.open_segment(&mut state);
        let Some(mut cursor) = segment.open_young_cursor_in(placement)? else {
            return Ok(callback(None));
        };
        let built = cursor.alloc_tuple_with(copy.words - 1, |cursor, index| {
            let index = copy.source_start + 1 + index;
            let word = match &peer {
                Some(source) => source.word(copy.source_space, index),
                None => cursor.with_source(|source| source.word(copy.source_space, index))?,
            }
            .map_err(map_term_build_relocation_rejection)?;
            word.decode_execution()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm.into())
        });
        let word = match built {
            Ok(word) => word,
            Err(YoungAllocError::OutOfSpace { .. }) => {
                drop(cursor);
                return Ok(callback(None));
            }
            Err(YoungAllocError::Rejected(error)) => return Err(error),
        };
        if let Some(outputs) = &mut outputs {
            outputs[0] = word
        }
        let fragment_span = cursor.prepare_fragment_span()?;
        let commit = RegionSetTermBuildCommit {
            cohort_outputs: outputs,
            rewritten_existing_roots: None,
            exported_root: word,
            constructed_objects: 1,
            constructed_words: copy.words,
            allocation_words: copy.words,
            fragment_words: if placement == HeapObjectPlacement::Fragment {
                copy.words
            } else {
                0
            },
            fragment_span,
            replacement_young_binary_words: binary_base.young_binary_words,
            replacement_old_binary_words: binary_base.old_binary_words,
            retirement_incident: false,
        };
        Ok(callback(Some(RegionSetGraphCopyCommitLoan {
            _source: source_owner,
            lease,
            prepared: PreparedResidentGraphCopy::Cursor {
                cursor,
                commit,
                single_copy_words: matches!(purpose, ResidentGraphCopyPurpose::Message(_))
                    .then_some(copy.words.min(256_000)),
            },
            binary_base,
            message_copy_words: None,
        })))
    }

    /// Copy one complete lexical source cohort into this owner's vacant tail.
    /// Unsupported graphs and capacity misses leave both owners unchanged.
    /// The caller must retain each output in its original receiver root holder
    /// before the enclosing distinct-body loan ends.
    ///
    /// # Errors
    /// Returns original domain, graph, allocation or tail qualification refusal
    /// without publishing destination data.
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
    /// Returns source, domain, allocation or extent refusal without publication.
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
        if let [word] = roots
            && matches!(
                word.decode(),
                Ok(DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::EmptyTuple
                    | DecodedExecutionWord::Nil
                    | DecodedExecutionWord::LocalPid { .. })
            )
        {
            if self
                .core
                .as_ref()
                .is_none_or(|core| core.validate_geometry().is_err())
            {
                return Ok(callback(None));
            }
            let outputs = RegionSetTermBuildOutputs::from_buf([*word]);
            let single_copy_words =
                matches!(purpose, ResidentGraphCopyPurpose::Message(_)).then_some(0);
            return Ok(callback(Some(RegionSetGraphCopyCommitLoan {
                _source: Some(source_owner),
                lease,
                prepared: PreparedResidentGraphCopy::Unchanged {
                    destination: self,
                    outputs,
                    single_copy_words,
                },
                binary_base,
                message_copy_words: None,
            })));
        }
        let source = LiveB5Source::open_region_set_detach(source_owner)
            .map_err(map_term_build_relocation_rejection)?;
        match Self::measure_tuple_copy(&source, roots, None, &mut 0)? {
            TupleCopyMeasure::OtherGraph => {}
            TupleCopyMeasure::Miss => return Ok(callback(None)),
            TupleCopyMeasure::Ready(copy) => {
                let placement = match purpose {
                    ResidentGraphCopyPurpose::Ordinary => HeapObjectPlacement::Heap,
                    ResidentGraphCopyPurpose::Message(allocation) => allocation
                        .map_or(HeapObjectPlacement::Fragment, |allocation| {
                            allocation.placement(Some(copy.words))
                        }),
                };
                if placement == HeapObjectPlacement::Heap {
                    let Some(core) = self.core.as_ref() else {
                        return Ok(callback(None));
                    };
                    if core.validate_geometry().is_err() {
                        return Ok(callback(None));
                    }
                    let young_limit = if core.descriptor.old_capacity == 0 {
                        core.descriptor.young_capacity
                    } else {
                        core.descriptor.young_capacity.min(
                            core.descriptor
                                .old_capacity
                                .saturating_sub(core.descriptor.old_len),
                        )
                    };
                    let start = core.descriptor.young_len;
                    let end = start
                        .checked_add(copy.words)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    if end > young_limit || !collection::direct_tail_fits(core.descriptor, end) {
                        return Ok(callback(None));
                    }
                    let source_words = &source.core.direct(copy.source_space).words
                        [copy.source_start..copy.source_start + copy.words];
                    return Ok(callback(Some(RegionSetGraphCopyCommitLoan {
                        _source: Some(source_owner),
                        lease,
                        prepared: PreparedResidentGraphCopy::DirectImmediateTuple {
                            destination: self,
                            source_words,
                            include_outputs: matches!(purpose, ResidentGraphCopyPurpose::Ordinary),
                            single_copy_words: matches!(
                                purpose,
                                ResidentGraphCopyPurpose::Message(_)
                            )
                            .then_some(copy.words.min(256_000)),
                        },
                        binary_base,
                        message_copy_words: None,
                    })));
                }
                return self.with_cursor_tuple_copy(
                    Some(source_owner),
                    lease,
                    copy,
                    binary_base,
                    purpose,
                    callback,
                );
            }
        }
        if let ResidentGraphCopyPurpose::Message(allocation) = purpose {
            if let [root] = roots
                && let Some(alloc) = allocation
                && let Some(core) = self.core.as_ref()
                && core.vm.same_vm(&source.core.vm)
                && core.validate_geometry().is_ok()
                && let Some(plan) =
                    super::portable_small_message::try_build_portable_small_tree_plan(
                        &source, *root,
                    )
            {
                let semantic_words = usize::from(plan.semantic_words);
                let physical_words = usize::from(plan.physical_words);
                if alloc.placement(Some(semantic_words)) == HeapObjectPlacement::Heap {
                    let young_limit = if core.descriptor.old_capacity == 0 {
                        core.descriptor.young_capacity
                    } else {
                        core.descriptor.young_capacity.min(
                            core.descriptor
                                .old_capacity
                                .saturating_sub(core.descriptor.old_len),
                        )
                    };
                    let start = core.descriptor.young_len;
                    if let Some(end) = start.checked_add(physical_words)
                        && end <= young_limit
                        && collection::direct_tail_fits(core.descriptor, end)
                    {
                        return Ok(callback(Some(RegionSetGraphCopyCommitLoan {
                            _source: Some(source_owner),
                            lease,
                            prepared: PreparedResidentGraphCopy::DirectSmallTree {
                                destination: self,
                                plan: &plan,
                                single_copy_words: Some(semantic_words.min(256_000)),
                            },
                            binary_base,
                            message_copy_words: None,
                        })));
                    }
                }
            }
            return self.with_prepared_message_copy(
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
        // Their original detach discovery and seal are synchronous; advance
        // charges zero, and refresh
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
        let placement = HeapObjectPlacement::Heap;
        let reader = RegionSetTermReadLoan {
            owner: source_owner,
            qualified_core: None,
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
                starts.push(PlannedDirectStart::public(shape));
                starts.extend(core::iter::repeat_n(
                    PlannedDirectStart::public(DirectStartShape::Interior),
                    words - 1,
                ));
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
        let mut plan = PreparedGraphTermBuild {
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
            _source: Some(source_owner),
            lease,
            prepared: PreparedResidentGraphCopy::Graph {
                destination: self,
                plan,
                stage,
            },
            binary_base,
            message_copy_words: None,
        })))
    }

    /// Prepare one payload and optional sequence token for the same owner's
    /// OffHeap message transition. The payload may retain a checked resident
    /// literal leaf. The token uses ordinary copy semantics and an independent
    /// occurrence walk. No source word escapes this lexical transaction.
    #[doc(hidden)]
    pub fn with_prepared_same_owner_message_conversion<R>(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        label: Option<ExecutionWord>,
        binary_base: RegionSetFragmentInstallVHeapBase,
        callback: impl for<'loan> FnOnce(RegionSetSameOwnerMessageConversionAttempt<'loan>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        self.with_prepared_same_owner_message_conversion_inner(
            lease,
            payload,
            label,
            binary_base,
            None,
            None,
            &mut 0,
            callback,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "conversion and send share the original copy preparation"
    )]
    fn with_prepared_same_owner_message_conversion_inner<R>(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        label: Option<ExecutionWord>,
        binary_base: RegionSetFragmentInstallVHeapBase,
        incoming: Option<Option<RegionSetIncomingMessageAllocation>>,
        work_budget: Option<usize>,
        work_performed: &mut usize,
        callback: impl for<'loan> FnOnce(RegionSetSameOwnerMessageConversionAttempt<'loan>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
        let source_identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        self.validate_term_publication(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        self.shallow_validate_root_word(&source_identity, payload)
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        if let Some(label) = label {
            self.shallow_validate_root_word(&source_identity, label)
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        }

        let roots = [payload, label.unwrap_or(ExecutionWord::non_value())];
        let roots = &roots[..if label.is_some() { 2 } else { 1 }];
        let callback = match self.try_cursor_message_copy(
            None,
            lease,
            roots,
            binary_base,
            incoming.flatten(),
            work_budget,
            work_performed,
            callback,
            |callback, loan| callback(RegionSetSameOwnerMessageConversionAttempt::Fit(loan)),
        )? {
            CursorMessageAttempt::Completed(result) => return Ok(result),
            CursorMessageAttempt::Miss(callback) | CursorMessageAttempt::Unsupported(callback) => {
                callback
            }
        };

        enum PreparedConversion {
            NeedsInventory(PreparedRegionSetSameOwnerMessageConversion),
            Graph {
                plan: PreparedGraphTermBuild,
                stage: PreparedTermBuildTailStage,
                copy_words: Option<Box<[usize]>>,
            },
            Unchanged(RegionSetTermBuildOutputs),
        }

        let prepared = {
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_term_build_relocation_rejection)?;
            let reader = RegionSetTermReadLoan {
                owner: self,
                qualified_core: None,
                source: std::cell::OnceCell::from(source),
                _thread_bound: PhantomData,
            };
            let source = reader.source.get().expect("the conversion source is open");
            let target = source;
            let roots = match label {
                Some(label) => [payload, label],
                None => [payload, ExecutionWord::non_value()],
            };
            let roots = &roots[..if label.is_some() { 2 } else { 1 }];
            let mut existing_roots = BuildVec::new_in(capture_allocator());
            let max_direct_words = if incoming.is_some() {
                target.descriptor.young_capacity - target.descriptor.young_len
            } else {
                usize::try_from(MAX_PROCESS_HEAP_WORDS)
                    .unwrap_or(usize::MAX)
                    .saturating_sub(target.descriptor.young_len)
            };
            match expand_message_graph(
                source,
                &reader,
                roots,
                max_direct_words,
                if incoming.is_some() {
                    target.descriptor.cold_capacity - target.descriptor.cold_len
                } else {
                    usize::MAX
                },
                true,
                &mut existing_roots,
                work_budget,
                work_performed,
            )? {
                MessageExpansion::Ready {
                    mut plan,
                    copy_words,
                } => {
                    let fits = plan.direct_words
                        <= target.descriptor.young_capacity - target.descriptor.young_len
                        && plan.cold_descriptors
                            <= target.descriptor.cold_capacity - target.descriptor.cold_len;
                    let words = plan.allocation_words;
                    let stage = if fits {
                        Self::prepare_term_tail_in_source(
                            lease,
                            &existing_roots,
                            &mut plan,
                            binary_base,
                            target,
                            None,
                            None,
                        )?
                    } else {
                        None
                    };
                    match stage {
                        Some(mut stage) => {
                            stage.placement =
                                incoming.map_or(HeapObjectPlacement::Fragment, |allocation| {
                                    allocation.map_or(HeapObjectPlacement::Fragment, |allocation| {
                                        allocation.placement(Some(words))
                                    })
                                });
                            if stage.placement != HeapObjectPlacement::Fragment {
                                stage.fragment_span = None;
                            } else if stage.fragment_span.is_none()
                                && (stage.young_end > stage.descriptor.young_len
                                    || !stage.records.is_empty())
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
                                let cold_loci =
                                    finish_exact_build_box(cold_loci, stage.records.len())
                                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                                stage.fragment_span =
                                    Some(RegionSetLiteralAreaFragmentSpan::from_committed_tail(
                                        target.marker().generation(),
                                        target.core.layout_generation,
                                        stage.descriptor.young_len,
                                        stage.young_end,
                                        cold_loci,
                                    )?);
                            }
                            if stage.fragment_span.is_some() && words == 0 {
                                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                            }
                            PreparedConversion::Graph {
                                plan,
                                stage,
                                copy_words,
                            }
                        }
                        None if plan.nodes.is_empty() => PreparedConversion::Unchanged(
                            unchanged_message_outputs(&plan, &existing_roots)?,
                        ),
                        None => {
                            plan.message_purpose = TermBuildMessagePurpose::Incoming(None);
                            PreparedConversion::NeedsInventory(
                                PreparedRegionSetSameOwnerMessageConversion {
                                    identity: source_identity.clone(),
                                    source_roots: [
                                        payload,
                                        label.unwrap_or(ExecutionWord::non_value()),
                                    ],
                                    source_root_count: roots.len(),
                                    literal_roots: finish_message_array(existing_roots)?,
                                    plan,
                                    message_copy_words: copy_words,
                                    _thread_bound: PhantomData,
                                },
                            )
                        }
                    }
                }
                MessageExpansion::Unsupported => {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                MessageExpansion::Overflow => {
                    return Err(RegionSetTermBuildRejection::Capacity);
                }
            }
        };

        match prepared {
            PreparedConversion::NeedsInventory(pending) => Ok(callback(
                RegionSetSameOwnerMessageConversionAttempt::NeedsInventory(pending),
            )),
            PreparedConversion::Unchanged(outputs) => Ok(callback(
                RegionSetSameOwnerMessageConversionAttempt::Fit(RegionSetGraphCopyCommitLoan {
                    _source: None,
                    lease,
                    prepared: PreparedResidentGraphCopy::Unchanged {
                        destination: self,
                        outputs,
                        single_copy_words: Some(0),
                    },
                    binary_base,
                    message_copy_words: None,
                }),
            )),
            PreparedConversion::Graph {
                plan,
                stage,
                copy_words,
            } => Ok(callback(RegionSetSameOwnerMessageConversionAttempt::Fit(
                RegionSetGraphCopyCommitLoan {
                    _source: None,
                    lease,
                    prepared: PreparedResidentGraphCopy::Graph {
                        destination: self,
                        plan,
                        stage,
                    },
                    binary_base,
                    message_copy_words: copy_words,
                },
            ))),
        }
    }

    /// Complete a capacity-missed queue conversion against the scheduler's
    /// exact moving inventory. The expanded payload and independent label
    /// have already been read; this operation never repeats the source walk.
    /// Every fallible relocation and Fragment span is prepared in a private
    /// candidate before one owner swap.
    #[doc(hidden)]
    pub fn install_prepared_same_owner_message_conversion_growing(
        &mut self,
        lease: &SchedulerTermLease,
        complete_roots: Box<[ExecutionWord]>,
        root_map: TermBuildRootMap,
        binary_base: RegionSetFragmentInstallVHeapBase,
        pending: PreparedRegionSetSameOwnerMessageConversion,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        let expected_fragment_words = pending.fragment_words();
        let expected_fragment_slot = pending.requires_fragment_slot();
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        if !identity.same_publication(&pending.identity)
            || root_map.complete_inventory_ordinals.len() != pending.source_root_count
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        for (source, ordinal) in pending.source_roots[..pending.source_root_count]
            .iter()
            .zip(root_map.complete_inventory_ordinals.iter().copied())
        {
            if complete_roots.get(ordinal) != Some(source) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
        }

        let complete_count = complete_roots.len();
        let total = complete_count
            .checked_add(pending.literal_roots.len())
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let mut combined = Vec::new();
        combined
            .try_reserve_exact(total)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        combined.extend(complete_roots);
        for (offset, literal) in pending.literal_roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, literal)
                .map_err(|rejection| RegionSetTermBuildRejection::Root {
                    index: complete_count + offset,
                    rejection,
                })?;
            combined.push(literal);
        }
        let combined = finish_exact_box(combined, total)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let PreparedRegionSetSameOwnerMessageConversion {
            mut plan,
            literal_roots,
            ..
        } = pending;
        for value in plan.values.iter_mut() {
            if let PreparedTermBuildValue::ExistingRoot(ordinal) = value {
                if *ordinal >= literal_roots.len() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                *ordinal = complete_count
                    .checked_add(*ordinal)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
            }
        }
        let replacement_young_binary_words = binary_base
            .young_binary_words
            .checked_add(plan.young_binary_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let replacement_old_binary_words = binary_base.old_binary_words;
        let prepared = self.prepare_term_build_candidate(
            lease,
            &combined,
            plan,
            replacement_young_binary_words,
            replacement_old_binary_words,
        )?;
        if prepared.fragment_span.is_some() != expected_fragment_slot
            || prepared.fragment_words != expected_fragment_words
        {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let mut candidate = prepared.candidate;
        let retirement_incident = self.commit_stopped_replacement(
            &mut candidate,
            prepared.retirement,
            "a staged same-owner message conversion publishes one handle",
        );
        Ok(RegionSetTermBuildCommit {
            cohort_outputs: prepared.cohort_outputs,
            rewritten_existing_roots: Some(prepared.existing_roots),
            exported_root: prepared.exported_root,
            constructed_objects: prepared.constructed_objects,
            constructed_words: prepared.constructed_words,
            allocation_words: prepared.allocation_words,
            fragment_words: prepared.fragment_words,
            fragment_span: prepared.fragment_span,
            replacement_young_binary_words: prepared.replacement_young_binary_words,
            replacement_old_binary_words: prepared.replacement_old_binary_words,
            retirement_incident: retirement_incident.is_some(),
        })
    }

    /// Reserve the cold metadata vectors before copying an incoming message.
    /// Copy one incoming message in a single walk of its source graph.
    ///
    /// A message keeps no sharing: every occurrence of a child becomes its own
    /// destination object, as in OTP's default copy. Unsupported or oversized
    /// graphs retain detached delivery; cold capacity is admitted before any
    /// copied message is published.
    #[allow(clippy::too_many_arguments)]
    fn with_prepared_message_copy<R>(
        &mut self,
        source_owner: &Self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        binary_base: RegionSetFragmentInstallVHeapBase,
        allocation: Option<RegionSetIncomingMessageAllocation>,
        callback: impl for<'loan> FnOnce(Option<RegionSetGraphCopyCommitLoan<'loan>>) -> R,
    ) -> Result<R, RegionSetTermBuildRejection> {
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
        match self.try_cursor_message_copy(
            Some(source_owner),
            lease,
            roots,
            binary_base,
            allocation,
            None,
            &mut 0,
            callback,
            |callback, loan| callback(Some(loan)),
        )? {
            CursorMessageAttempt::Completed(result) => Ok(result),
            CursorMessageAttempt::Unsupported(callback) => Ok(callback(None)),
            CursorMessageAttempt::Miss(callback) => {
                flat_words()?;
                Ok(callback(None))
            }
        }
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
