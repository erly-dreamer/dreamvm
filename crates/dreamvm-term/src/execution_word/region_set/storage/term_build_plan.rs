//! Term build plans, roles and canonical map sources.

#![forbid(unsafe_code)]

use super::*;

fn exact_copy_box<T: Copy>(source: &[T]) -> Result<Box<[T]>, ()> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(source.len()).map_err(|_| ())?;
    if !has_exact_capacity(&copy, source.len()) {
        return Err(());
    }
    copy.extend_from_slice(source);
    finish_exact_box(copy, source.len()).map_err(|_| ())
}

fn exact_copy_control_box<T: Copy>(source: &BuildBox<T>) -> Result<BuildBox<T>, ()> {
    let mut copy = BuildVec::new_in(ControlBox::allocator(source).clone());
    copy.try_reserve_exact(source.len()).map_err(|_| ())?;
    if !has_exact_build_capacity(&copy, source.len()) {
        return Err(());
    }
    copy.extend_from_slice(source);
    finish_exact_build_box(copy, source.len()).map_err(|_| ())
}

fn exact_copy_bytes(source: &[u8]) -> Result<Vec<u8>, ()> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(source.len()).map_err(|_| ())?;
    if !has_exact_capacity(&copy, source.len()) {
        return Err(());
    }
    copy.extend_from_slice(source);
    Ok(copy)
}

fn duplicate_payload(source: &TermBuildBinaryPayload) -> Result<TermBuildBinaryPayload, ()> {
    match source {
        TermBuildBinaryPayload::Inline(bytes) => Ok(TermBuildBinaryPayload::Inline(
            OwnedBinaryBytes::from_vec(exact_copy_bytes(&bytes.bytes)?),
        )),
        TermBuildBinaryPayload::Leased(descriptor) => Ok(TermBuildBinaryPayload::Leased(
            ResidentBinaryLeaseDescriptor {
                owner: descriptor.owner.clone_exact(),
                generation: descriptor.generation,
                borrowed_immutable: descriptor.borrowed_immutable,
                policy_credited_words: descriptor.policy_credited_words,
                purpose: descriptor.purpose,
                writable_epoch: descriptor.writable_epoch,
                writable_active: descriptor.writable_active,
            },
        )),
    }
}

fn duplicate_node(source: &TermBuildNode) -> Result<TermBuildNode, ()> {
    match source {
        TermBuildNode::Ref { identity } => Ok(TermBuildNode::Ref {
            identity: identity.clone(),
        }),
        TermBuildNode::MagicRef { descriptor } => Ok(TermBuildNode::MagicRef {
            descriptor: descriptor
                .as_ref()
                .map(|descriptor| ContainedMagicRefDescriptor::duplicate(descriptor.get())),
        }),
        TermBuildNode::Port { identity } => Ok(TermBuildNode::Port {
            identity: identity.clone(),
        }),
        TermBuildNode::Resource { descriptor } => Ok(TermBuildNode::Resource {
            descriptor: descriptor.as_ref().map(|descriptor| {
                ContainedResourceDescriptor::new(descriptor.get().resource.clone())
            }),
        }),
        TermBuildNode::Pid { identity } => Ok(TermBuildNode::Pid {
            identity: identity.clone(),
        }),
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
            carrier,
        } => Ok(TermBuildNode::Fun {
            module: *module,
            function: *function,
            creator: creator.clone(),
            env: exact_copy_control_box(env)?,
            new_uniq: *new_uniq,
            arity: *arity,
            fun_label: *fun_label,
            index: *index,
            old_index: *old_index,
            old_uniq: *old_uniq,
            carrier: *carrier,
        }),
        TermBuildNode::Cons { head, tail } => Ok(TermBuildNode::Cons {
            head: *head,
            tail: *tail,
        }),
        TermBuildNode::Tuple { fields } => Ok(TermBuildNode::Tuple {
            fields: exact_copy_control_box(fields)?,
        }),
        TermBuildNode::TupleUpdate { source, fields } => Ok(TermBuildNode::TupleUpdate {
            source: *source,
            fields: exact_copy_control_box(fields)?,
        }),
        TermBuildNode::NativeRecordUpdate {
            source,
            module,
            name,
            is_exported,
            field_count,
            updates,
        } => Ok(TermBuildNode::NativeRecordUpdate {
            source: *source,
            module: *module,
            name: *name,
            is_exported: *is_exported,
            field_count: *field_count,
            updates: exact_copy_control_box(updates)?,
        }),
        TermBuildNode::NativeRecord {
            definition,
            definition_fields,
            module,
            name,
            is_exported,
            field_names,
            fields,
        } => Ok(TermBuildNode::NativeRecord {
            definition: *definition,
            definition_fields: definition_fields
                .as_ref()
                .map(exact_copy_control_box)
                .transpose()?,
            module: *module,
            name: *name,
            is_exported: *is_exported,
            field_names: exact_copy_control_box(field_names)?,
            fields: exact_copy_control_box(fields)?,
        }),
        TermBuildNode::FlatMap {
            pair_count,
            children,
        } => Ok(TermBuildNode::FlatMap {
            pair_count: *pair_count,
            children: exact_copy_control_box(children)?,
        }),
        TermBuildNode::HamtMap { children, route } => Ok(TermBuildNode::HamtMap {
            children: exact_copy_control_box(children)?,
            route: route.try_clone().map_err(|_| ())?,
        }),
        TermBuildNode::BigInt { sign, limbs } => Ok(TermBuildNode::BigInt {
            sign: *sign,
            limbs: exact_copy_box(limbs)?,
        }),
        TermBuildNode::Float { bits } => Ok(TermBuildNode::Float { bits: *bits }),
        TermBuildNode::Binary {
            kind,
            bit_start,
            bit_len,
            payload,
            source,
        } => Ok(TermBuildNode::Binary {
            kind: *kind,
            bit_start: *bit_start,
            bit_len: *bit_len,
            payload: payload.as_ref().map(duplicate_payload).transpose()?,
            source: *source,
        }),
        TermBuildNode::BinaryView {
            expected,
            source,
            kind,
            bit_start,
            bit_len,
            is_match_context_backing,
        } => Ok(TermBuildNode::BinaryView {
            expected: expected.clone_exact(),
            source: *source,
            kind: *kind,
            bit_start: *bit_start,
            bit_len: *bit_len,
            is_match_context_backing: *is_match_context_backing,
        }),
        TermBuildNode::MatchContext {
            source,
            expected,
            bit_position,
            bit_end,
        } => Ok(TermBuildNode::MatchContext {
            source: *source,
            expected: expected
                .as_ref()
                .map(MatchContextSourceExpectation::clone_exact),
            bit_position: *bit_position,
            bit_end: *bit_end,
        }),
    }
}

impl MatchContextSourceExpectation {
    fn clone_exact(&self) -> Self {
        match self {
            Self::Leased(expected) => Self::Leased(expected.clone_exact()),
            Self::Area {
                bit_len,
                context_cursor,
                backing,
            } => Self::Area {
                bit_len: *bit_len,
                context_cursor: *context_cursor,
                backing: match backing {
                    MatchAreaBackingExpectation::Inline(bytes) => {
                        MatchAreaBackingExpectation::Inline(*bytes)
                    }
                    MatchAreaBackingExpectation::Leased { owner, bit_start } => {
                        MatchAreaBackingExpectation::Leased {
                            owner: owner.clone_exact(),
                            bit_start: *bit_start,
                        }
                    }
                },
            },
            Self::Inline {
                bytes,
                bit_len,
                context_cursor,
            } => Self::Inline {
                bytes: *bytes,
                bit_len: *bit_len,
                context_cursor: *context_cursor,
            },
        }
    }
}

impl BinaryViewSourceExpectation {
    fn clone_exact(&self) -> Self {
        Self {
            owner: self.owner.clone_exact(),
            bit_start: self.bit_start,
            bit_len: self.bit_len,
            context_cursor: self.context_cursor,
        }
    }
}

impl TermBuildBinaryPayload {
    pub(super) fn bytes(&self) -> &[u8] {
        match self {
            Self::Inline(payload) => &payload.bytes,
            Self::Leased(descriptor) => descriptor.owner.accessible_bytes(),
        }
    }

    pub(super) fn retained_words(&self) -> usize {
        match self {
            Self::Inline(_) => 0,
            Self::Leased(descriptor) => descriptor.policy_charge_words(),
        }
    }

    pub(super) fn is_leased(&self) -> bool {
        matches!(self, Self::Leased(_))
    }

    pub(super) fn active_writable_epoch(&self) -> Option<u64> {
        match self {
            Self::Leased(descriptor) if descriptor.writable_active => {
                Some(descriptor.writable_epoch)
            }
            Self::Inline(_) | Self::Leased(_) => None,
        }
    }
}

impl<'build> TermBuildRootCohort<'build> {
    /// Number of exact resident roots made available to this builder.
    #[must_use]
    pub const fn len(self) -> usize {
        self.len
    }

    /// Whether this build has no resident input roots.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Borrow one opaque cohort-local root handle.
    #[must_use]
    pub const fn get(self, local_ordinal: usize) -> Option<TermBuildRoot<'build>> {
        if local_ordinal >= self.len {
            return None;
        }
        Some(TermBuildRoot {
            local_ordinal,
            _brand: PhantomData,
        })
    }

    /// Borrow the first opaque cohort-local root handle.
    #[must_use]
    pub const fn first(self) -> Option<TermBuildRoot<'build>> {
        self.get(0)
    }

    /// Borrow the last opaque cohort-local root handle.
    #[must_use]
    pub const fn last(self) -> Option<TermBuildRoot<'build>> {
        let Some(local_ordinal) = self.len.checked_sub(1) else {
            return None;
        };
        self.get(local_ordinal)
    }
}

impl TermBuildRootMap {
    /// Seal one exact scheduler-owned local-to-complete root map.
    ///
    /// The caller must derive every entry from the already verified complete
    /// root inventory. This doc-hidden constructor is guarded to the scheduler
    /// composition point and focused authority tests.
    #[doc(hidden)]
    pub fn from_complete_inventory_ordinals(
        complete_root_count: usize,
        complete_inventory_ordinals: Box<[usize]>,
    ) -> Result<Self, TermBuildRootMapRejection> {
        let mut max_accepted: Option<usize> = None;
        for (local_ordinal, complete_ordinal) in
            complete_inventory_ordinals.iter().copied().enumerate()
        {
            if complete_ordinal >= complete_root_count {
                return Err(TermBuildRootMapRejection::OutOfRange {
                    local_ordinal,
                    complete_ordinal,
                    complete_root_count,
                });
            }
            if max_accepted.is_none_or(|max| complete_ordinal > max) {
                max_accepted = Some(complete_ordinal);
                continue;
            }
            if let Some(first_local_ordinal) = complete_inventory_ordinals[..local_ordinal]
                .iter()
                .position(|prior| *prior == complete_ordinal)
            {
                return Err(TermBuildRootMapRejection::Duplicate {
                    first_local_ordinal,
                    second_local_ordinal: local_ordinal,
                    complete_ordinal,
                });
            }
        }
        Ok(Self {
            complete_inventory_ordinals,
            _thread_bound: PhantomData,
        })
    }
}

impl TermBuildLeaf {
    pub(super) fn allocation_words(&self) -> Result<usize, RegionSetTermBuildRejection> {
        match self {
            Self::Cold(leaf) => leaf.allocation_words(),
            _ => Ok(0),
        }
    }

    fn resolve_scalar<E>(
        &self,
        resolve_atom: &mut (impl AtomResolver<Error = E> + ?Sized),
    ) -> Result<Option<ExecutionWord>, TermBuildPlanPreparationRejection<E>> {
        Ok(Some(match self {
            Self::Small(value) => ExecutionWord::small(*value)
                .map_err(TermBuildPlanPreparationRejection::ImmediateWord)?,
            Self::Atom(atom) => {
                let resolved = resolve_atom
                    .resolve(atom.clone())
                    .map_err(TermBuildPlanPreparationRejection::AtomResolution)?;
                if resolved.atom() != atom || resolved.generation() != 0 || resolved.reserved() != 0
                {
                    return Err(TermBuildPlanPreparationRejection::AtomIdentity);
                }
                ExecutionWord::atom(resolved.index())
                    .map_err(TermBuildPlanPreparationRejection::ImmediateWord)?
            }
            Self::Nil => ExecutionWord::nil(),
            Self::EmptyTuple => ExecutionWord::empty_tuple(),
            Self::Cold(_) => return Ok(None),
        }))
    }

    fn try_duplicate(&self) -> Result<Self, ()> {
        Ok(match self {
            Self::Small(value) => Self::Small(*value),
            Self::Atom(atom) => Self::Atom(atom.clone()),
            Self::Nil => Self::Nil,
            Self::EmptyTuple => Self::EmptyTuple,
            Self::Cold(leaf) => Self::Cold(leaf.try_duplicate()?),
        })
    }
}

// One semantic allocation census serves graph nodes and compact leaves.
enum TermBuildLeafAllocation<'a> {
    Pid(&'a Pid),
    Ref(&'a Ref),
    Port(&'a Port),
    BigInt(&'a [u64]),
    Float,
    MagicReference,
}

impl TermBuildLeafAllocation<'_> {
    fn words(self) -> Result<usize, RegionSetTermBuildRejection> {
        match self {
            Self::Pid(identity) => usize::try_from(identity.beam_heap_words())
                .map_err(|_| RegionSetTermBuildRejection::Capacity),
            Self::Ref(identity) => usize::try_from(identity.beam_heap_words())
                .map_err(|_| RegionSetTermBuildRejection::Capacity),
            Self::Port(identity) => usize::try_from(identity.beam_heap_words())
                .map_err(|_| RegionSetTermBuildRejection::Capacity),
            Self::BigInt(limbs) => normalized_bigint_heap_words(limbs.len())
                .ok_or(RegionSetTermBuildRejection::Capacity),
            Self::Float => Ok(FLOAT_HEAP_WORDS),
            Self::MagicReference => Ok(ERTS_MAGIC_REF_WORDS),
        }
    }
}

impl TermBuildColdLeaf {
    pub(super) fn allocation_words(&self) -> Result<usize, RegionSetTermBuildRejection> {
        match self {
            Self::Ref { identity } => TermBuildLeafAllocation::Ref(identity),
            Self::Port { identity } => TermBuildLeafAllocation::Port(identity),
            Self::Pid { identity } => TermBuildLeafAllocation::Pid(identity),
            Self::Float { .. } => TermBuildLeafAllocation::Float,
            Self::BigInt { limbs, .. } => TermBuildLeafAllocation::BigInt(limbs),
            Self::MagicRef { .. } | Self::Resource { .. } => {
                TermBuildLeafAllocation::MagicReference
            }
        }
        .words()
    }

    fn try_duplicate(&self) -> Result<Self, ()> {
        Ok(match self {
            Self::Ref { identity } => Self::Ref {
                identity: identity.clone(),
            },
            Self::Port { identity } => Self::Port {
                identity: identity.clone(),
            },
            Self::Pid { identity } => Self::Pid {
                identity: identity.clone(),
            },
            Self::Float { bits } => Self::Float { bits: *bits },
            Self::BigInt { sign, limbs } => Self::BigInt {
                sign: *sign,
                limbs: exact_copy_box(limbs)?,
            },
            Self::Resource { descriptor } => Self::Resource {
                descriptor: descriptor.as_ref().map(|descriptor| {
                    ContainedResourceDescriptor::new(descriptor.get().resource.clone())
                }),
            },
            Self::MagicRef { descriptor } => Self::MagicRef {
                descriptor: descriptor.as_ref().map(|descriptor| {
                    let descriptor = descriptor.get();
                    ContainedMagicRefDescriptor::duplicate(descriptor)
                }),
            },
        })
    }

    pub(super) fn into_node(self) -> TermBuildNode {
        match self {
            Self::Ref { identity } => TermBuildNode::Ref { identity },
            Self::MagicRef { descriptor } => TermBuildNode::MagicRef { descriptor },
            Self::Port { identity } => TermBuildNode::Port { identity },
            Self::Resource { descriptor } => TermBuildNode::Resource { descriptor },
            Self::Pid { identity } => TermBuildNode::Pid { identity },
            Self::BigInt { sign, limbs } => TermBuildNode::BigInt { sign, limbs },
            Self::Float { bits } => TermBuildNode::Float { bits },
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "a mismatched move returns the original guarded node without allocation"
    )]
    pub(super) fn from_node(node: TermBuildNode) -> Result<Self, TermBuildNode> {
        Ok(match node {
            TermBuildNode::Ref { identity } => Self::Ref { identity },
            TermBuildNode::MagicRef { descriptor } => Self::MagicRef { descriptor },
            TermBuildNode::Port { identity } => Self::Port { identity },
            TermBuildNode::Resource { descriptor } => Self::Resource { descriptor },
            TermBuildNode::Pid { identity } => Self::Pid { identity },
            TermBuildNode::BigInt { sign, limbs } => Self::BigInt { sign, limbs },
            TermBuildNode::Float { bits } => Self::Float { bits },
            node => return Err(node),
        })
    }
}

impl PreparedTermBuild {
    /// Bind this exact prepared recipe to an incoming-message fit decision.
    #[doc(hidden)]
    pub fn with_incoming_message_allocation(
        mut self,
        allocation: Option<RegionSetIncomingMessageAllocation>,
    ) -> Self {
        match &mut self.recipe {
            PreparedTermBuildRecipe::Leaf(leaf) => {
                leaf.message_purpose = TermBuildMessagePurpose::Incoming(allocation)
            }
            PreparedTermBuildRecipe::Graph(graph) => {
                graph.message_purpose = TermBuildMessagePurpose::Incoming(allocation)
            }
        }
        self
    }

    /// Move the original resolved recipe without allocating or changing its bindings.
    /// The enclosing owner must qualify its complete pending receipt first.
    #[doc(hidden)]
    pub fn into_owner_transfer(self) -> PreparedTermBuildTransfer {
        PreparedTermBuildTransfer {
            recipe: self.recipe,
        }
    }
}

impl PreparedTermBuild {
    /// Rebind a bounded transient-root cohort behind a complete root prefix.
    ///
    /// No source word or owner is exposed. All ordinal arithmetic is checked
    /// before any binding changes, so a refusal retains the original plan.
    #[doc(hidden)]
    pub fn prepend_existing_root_prefix(
        &mut self,
        prefix: usize,
    ) -> Result<(), RegionSetTermBuildRejection> {
        let PreparedTermBuildRecipe::Graph(graph) = &mut self.recipe else {
            return Ok(());
        };

        for value in graph.values.iter() {
            if let PreparedTermBuildValue::ExistingRoot(ordinal) = value {
                ordinal
                    .checked_add(prefix)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
            }
        }
        for value in graph.values.iter_mut() {
            if let PreparedTermBuildValue::ExistingRoot(ordinal) = value {
                *ordinal += prefix;
            }
        }
        Ok(())
    }
}

impl PreparedImportedTermBuildSource {
    pub(super) fn root_count(&self) -> usize {
        match self {
            Self::ModuleLiteral(source) => source.root_count(),
            Self::OwnedTerm(source) => source.root_count(),
        }
    }

    pub(super) fn retire_contained(self) -> bool {
        match self {
            Self::ModuleLiteral(source) => source.retire_contained(),
            Self::OwnedTerm(source) => source.retire_contained(),
        }
    }

    pub(super) fn reject_heap_copy_destination(
        self,
        rejection: TermDomainClockRejection,
    ) -> crate::execution_word::fragment_lifecycle::FragmentHeapCopyClockFailure {
        match self {
            Self::ModuleLiteral(source) => source.reject_heap_copy_destination(rejection),
            Self::OwnedTerm(source) => source.reject_heap_copy_destination(rejection),
        }
    }

    pub(super) fn into_import_heap_copy_transit(
        self,
        destination: crate::execution_word::term_domain::FragmentHeapCopyBinding,
    ) -> FragmentHeapCopyTransit {
        match self {
            Self::ModuleLiteral(source) => source.into_import_heap_copy_transit(destination),
            Self::OwnedTerm(source) => source.into_import_heap_copy_transit(destination),
        }
    }
}

impl CanonicalMapBuildBudget {
    /// Seal one finite canonical-map work envelope.
    #[must_use]
    pub const fn new(
        maximum_pairs: usize,
        maximum_comparisons: usize,
        maximum_semantic_work: usize,
        semantic_workspace_bytes: usize,
    ) -> Self {
        Self {
            maximum_pairs,
            maximum_comparisons,
            maximum_semantic_work,
            semantic_workspace_bytes,
        }
    }
}

impl RegionSetTermBuildCommit {
    /// Transfer only the ordered output scratch of a cohort transaction.
    /// Ordinary single-result commits return `None`.
    #[doc(hidden)]
    pub fn take_cohort_outputs(&mut self) -> Option<RegionSetTermBuildOutputs> {
        self.cohort_outputs.take()
    }
}

impl TermBuildSemanticSource<'_> {
    fn atom_name(&self, value: usize) -> Result<&str, PersistentMapRejection> {
        match self.values.get(value) {
            Some(TermBuildValue::Atom(atom)) => Ok(atom.as_str()),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn value(&self, value: usize) -> Result<SemanticValue<'_, usize>, PersistentMapRejection> {
        match self.values.get(value) {
            Some(TermBuildValue::Small(value)) => Ok(SemanticValue::Scalar(SemanticScalar::Small(
                CanonicalSmall::new(*value)?,
            ))),
            Some(TermBuildValue::Atom(atom)) => Ok(SemanticValue::Scalar(SemanticScalar::Atom(
                crate::execution_word::persistent_map_store::SemanticAtom::from_str(atom.as_str()),
            ))),
            Some(TermBuildValue::EmptyTuple) => {
                Ok(SemanticValue::Scalar(SemanticScalar::EmptyTuple))
            }
            Some(TermBuildValue::Nil) => Ok(SemanticValue::Scalar(SemanticScalar::Nil)),
            Some(TermBuildValue::Node(node)) => self.node_value(*node),
            Some(TermBuildValue::ExistingRoot(_)) | None => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
        }
    }

    fn node_value(&self, node: usize) -> Result<SemanticValue<'_, usize>, PersistentMapRejection> {
        match self.nodes.get(node) {
            Some(TermBuildNode::Ref { identity }) => Ok(SemanticValue::Scalar(
                SemanticScalar::CanonicalIdentity(SemanticCanonicalIdentity::reference(
                    identity,
                    identity.node_atom(),
                    identity.creation(),
                )?),
            )),
            Some(TermBuildNode::MagicRef { descriptor }) => {
                let descriptor = descriptor
                    .as_ref()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let identity = &descriptor.get().identity;
                Ok(SemanticValue::Scalar(SemanticScalar::CanonicalIdentity(
                    SemanticCanonicalIdentity::reference(
                        identity,
                        identity.node_atom(),
                        identity.creation(),
                    )?,
                )))
            }
            Some(TermBuildNode::Port { identity }) => Ok(SemanticValue::Scalar(
                SemanticScalar::CanonicalIdentity(SemanticCanonicalIdentity::port(
                    identity,
                    identity.node_atom(),
                    identity.creation(),
                )),
            )),
            Some(TermBuildNode::Resource { descriptor }) => {
                let descriptor = descriptor
                    .as_ref()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(SemanticValue::Scalar(SemanticScalar::Resource(
                    SemanticResourceIdentity::Borrowed(&descriptor.get().resource),
                )))
            }
            Some(TermBuildNode::Pid { identity }) => Ok(SemanticValue::Scalar(
                SemanticScalar::CanonicalIdentity(SemanticCanonicalIdentity::pid(
                    identity,
                    identity.node_atom(),
                    identity.creation(),
                )),
            )),
            Some(TermBuildNode::Fun { .. }) => Ok(SemanticValue::Object(node)),
            Some(TermBuildNode::BigInt { sign, limbs }) => Ok(SemanticValue::Scalar(
                SemanticScalar::BigInt(CanonicalBigInt::from_borrowed(
                    matches!(sign, ResidentBigIntSign::Negative),
                    limbs,
                )?),
            )),
            Some(TermBuildNode::Float { bits }) => Ok(SemanticValue::Scalar(
                SemanticScalar::Float(ExactFiniteFloat::from_bits(*bits)?),
            )),
            Some(TermBuildNode::Binary {
                bit_start,
                bit_len,
                payload,
                ..
            }) => {
                let payload = payload
                    .as_ref()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(SemanticValue::Scalar(SemanticScalar::Binary(
                    SemanticBinary::Borrowed {
                        data: payload.bytes(),
                        bit_start: *bit_start,
                        bit_len: *bit_len,
                    },
                )))
            }
            Some(TermBuildNode::MatchContext { .. } | TermBuildNode::BinaryView { .. }) => {
                Err(PersistentMapRejection::InvalidFragmentProjection)
            }
            Some(
                TermBuildNode::Cons { .. }
                | TermBuildNode::Tuple { .. }
                | TermBuildNode::TupleUpdate { .. }
                | TermBuildNode::NativeRecord { .. }
                | TermBuildNode::NativeRecordUpdate { .. }
                | TermBuildNode::FlatMap { .. }
                | TermBuildNode::HamtMap { .. },
            ) => Ok(SemanticValue::Object(node)),
            None => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }
}

impl ExactMapKeySemanticSource for TermBuildSemanticSource<'_> {
    type Object = usize;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        self.value(self.root)
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        match self.nodes.get(object) {
            Some(TermBuildNode::Cons { .. }) => Ok(SemanticObjectHeader::Cons),
            Some(TermBuildNode::Fun {
                module,
                function,
                arity,
                index,
                old_uniq,
                env,
                carrier,
                ..
            }) => match carrier.kind() {
                FunKind::Local => Ok(SemanticObjectHeader::FunLocal {
                    module: self.atom_name(*module)?,
                    index: *index,
                    old_uniq: *old_uniq,
                    arity: *arity,
                    env_count: env.len(),
                }),
                FunKind::External => Ok(SemanticObjectHeader::FunExternal {
                    module: self.atom_name(*module)?,
                    function: self.atom_name(*function)?,
                    arity: *arity,
                }),
            },
            Some(TermBuildNode::Tuple { fields }) => Ok(SemanticObjectHeader::Tuple {
                arity: fields.len(),
            }),
            Some(TermBuildNode::TupleUpdate { fields, .. }) => Ok(SemanticObjectHeader::Tuple {
                arity: fields.len(),
            }),
            Some(TermBuildNode::NativeRecord {
                module,
                name,
                is_exported,
                fields,
                ..
            }) => Ok(SemanticObjectHeader::NativeRecord {
                module: self.atom_name(*module)?,
                name: self.atom_name(*name)?,
                is_exported: *is_exported,
                field_count: fields.len(),
            }),
            Some(TermBuildNode::NativeRecordUpdate {
                module,
                name,
                is_exported,
                field_count,
                ..
            }) => Ok(SemanticObjectHeader::NativeRecord {
                module: self.atom_name(*module)?,
                name: self.atom_name(*name)?,
                is_exported: *is_exported,
                field_count: *field_count,
            }),
            Some(TermBuildNode::FlatMap {
                pair_count,
                children,
            }) => Ok(SemanticObjectHeader::Map {
                pair_count: *pair_count,
                field_count: children.len(),
            }),
            Some(TermBuildNode::HamtMap { children, .. }) => Ok(SemanticObjectHeader::Map {
                pair_count: children.len() / 2,
                field_count: children.len(),
            }),
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        let Some(TermBuildNode::NativeRecord { field_names, .. }) = self.nodes.get(object) else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        self.atom_name(
            *field_names
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
        )
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        let value = match self.nodes.get(object) {
            Some(TermBuildNode::Cons { head, tail }) => match index {
                0 => *head,
                1 => *tail,
                _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
            },
            Some(TermBuildNode::Fun { env, .. }) => *env
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
            Some(TermBuildNode::Tuple { fields }) => *fields
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
            Some(TermBuildNode::TupleUpdate { fields, .. }) => fields
                .get(index)
                .copied()
                .flatten()
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
            Some(TermBuildNode::NativeRecord { fields, .. }) => *fields
                .get(index)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
            Some(
                TermBuildNode::FlatMap { children, .. } | TermBuildNode::HamtMap { children, .. },
            ) => {
                let pair_count = children.len() / 2;
                if index < pair_count {
                    *children
                        .get(
                            index
                                .checked_mul(2)
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                        )
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                } else {
                    let pair = index
                        .checked_sub(pair_count)
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                    *children
                        .get(
                            pair.checked_mul(2)
                                .and_then(|offset| offset.checked_add(1))
                                .ok_or(PersistentMapRejection::CounterOverflow)?,
                        )
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
                }
            }
            _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
        };
        self.value(value)
    }

    fn resident_map_hash_node(
        &self,
        object: usize,
    ) -> Result<Option<ResidentMapHashNode<usize>>, PersistentMapRejection> {
        Ok(match self.nodes.get(object) {
            Some(TermBuildNode::HamtMap { children, route }) => {
                Some(route.hash_root(object, children.len() / 2))
            }
            _ => None,
        })
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<usize>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, usize>, PersistentMapRejection> {
        let Some(TermBuildNode::HamtMap { children, route }) = self.nodes.get(node.object()) else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        match route.hash_child(node, index)? {
            super::super::super::hamt_layout::HamtRouteHashChild::Node(child) => {
                Ok(ResidentMapHashChild::Node(child))
            }
            super::super::super::hamt_layout::HamtRouteHashChild::Pair(pair) => {
                let fields = children
                    .get(pair * 2..pair * 2 + 2)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(ResidentMapHashChild::Entry {
                    key: self.value(fields[0])?,
                    value: self.value(fields[1])?,
                })
            }
        }
    }
}

pub(super) fn map_term_build_semantic_rejection(
    rejection: PersistentMapRejection,
) -> RegionSetTermBuildRejection {
    match rejection {
        PersistentMapRejection::Storage { .. } => RegionSetTermBuildRejection::Allocation,
        PersistentMapRejection::SemanticWorkspaceLimit { .. }
        | PersistentMapRejection::CounterOverflow => RegionSetTermBuildRejection::Capacity,
        _ => RegionSetTermBuildRejection::InvalidBuiltTerm,
    }
}

pub(super) fn canonical_map_semantic_source_work(
    values: &[TermBuildValue],
    nodes: &[TermBuildNode],
    scratch: &mut term_build::TermBuildMapCensusScratch,
    roots: impl ExactSizeIterator<Item = usize>,
    maximum: usize,
) -> Result<CanonicalMapSourceWork, RegionSetTermBuildRejection> {
    fn charge(
        total: &mut usize,
        additional: usize,
        maximum: usize,
    ) -> Result<(), RegionSetTermBuildRejection> {
        *total = total
            .checked_add(additional)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if *total > maximum {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        Ok(())
    }

    if values.len().saturating_add(nodes.len()) > maximum {
        return Err(RegionSetTermBuildRejection::Capacity);
    }
    let stamp_base = scratch.reserve_key_stamps(roots.len())?;
    while scratch.initialize_one(values.len(), nodes.len())? {}
    let mut stack = Vec::new();
    stack
        .try_reserve_exact(values.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    let mut census = CanonicalMapSourceWork {
        total: 0,
        largest_key: 0,
    };

    for (ordinal, root) in roots.into_iter().enumerate() {
        let stamp = stamp_base + ordinal + 1;
        let mut work = 0usize;
        stack.push(root);
        while let Some(value) = stack.pop() {
            if !term_build::TermBuildMapCensusScratch::visit(
                &mut scratch.seen_values,
                value,
                stamp,
            )? {
                continue;
            }
            charge(&mut work, 1, maximum)?;
            match values
                .get(value)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
            {
                TermBuildValue::ExistingRoot(_) => {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                TermBuildValue::Small(_) | TermBuildValue::EmptyTuple | TermBuildValue::Nil => {}
                TermBuildValue::Atom(atom) => charge(&mut work, atom.as_str().len(), maximum)?,
                TermBuildValue::Node(node) => {
                    if !term_build::TermBuildMapCensusScratch::visit(
                        &mut scratch.seen_nodes,
                        *node,
                        stamp,
                    )? {
                        continue;
                    }
                    charge(&mut work, 1, maximum)?;
                    let node = nodes
                        .get(*node)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let mut push = |child: usize, extra_work: usize| {
                        charge(&mut work, extra_work, maximum)?;
                        charge(&mut work, 1, maximum)?;
                        stack.push(child);
                        Ok::<(), RegionSetTermBuildRejection>(())
                    };
                    match node {
                        TermBuildNode::Ref { identity } => {
                            charge(&mut work, identity.node_atom().as_str().len(), maximum)?;
                        }
                        TermBuildNode::MagicRef { descriptor } => {
                            let descriptor = descriptor
                                .as_ref()
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                            charge(
                                &mut work,
                                descriptor.get().identity.node_atom().as_str().len(),
                                maximum,
                            )?;
                        }
                        TermBuildNode::Port { identity } => {
                            charge(&mut work, identity.node_atom().as_str().len(), maximum)?;
                        }
                        TermBuildNode::Pid { identity } => {
                            charge(&mut work, identity.node_atom().as_str().len(), maximum)?;
                        }
                        TermBuildNode::Fun {
                            module,
                            function,
                            creator,
                            env,
                            ..
                        } => {
                            push(
                                *module,
                                creator
                                    .as_ref()
                                    .map_or(0, |creator| creator.node_atom().as_str().len()),
                            )?;
                            push(*function, 0)?;
                            for child in env.iter().copied() {
                                push(child, 0)?;
                            }
                        }
                        TermBuildNode::Resource { descriptor } => {
                            if descriptor.is_none() {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                            }
                        }
                        TermBuildNode::Cons { head, tail } => {
                            push(*head, 0)?;
                            push(*tail, 0)?;
                        }
                        TermBuildNode::Tuple { fields } => {
                            for field in fields.iter().copied() {
                                push(field, 0)?;
                            }
                        }
                        TermBuildNode::TupleUpdate { source, fields } => {
                            push(*source, 0)?;
                            for field in fields.iter().copied().flatten() {
                                push(field, 0)?;
                            }
                        }
                        TermBuildNode::NativeRecord {
                            definition,
                            module,
                            name,
                            field_names,
                            fields,
                            ..
                        } => {
                            push(*definition, 0)?;
                            push(*module, 0)?;
                            push(*name, 0)?;
                            for field_name in field_names.iter().copied() {
                                push(field_name, 0)?;
                            }
                            for field in fields.iter().copied() {
                                push(field, 0)?;
                            }
                        }
                        TermBuildNode::NativeRecordUpdate {
                            source,
                            module,
                            name,
                            updates,
                            ..
                        } => {
                            push(*source, 0)?;
                            push(*module, 0)?;
                            push(*name, 0)?;
                            for (_, value) in updates.iter().copied() {
                                push(value, 0)?;
                            }
                        }
                        TermBuildNode::FlatMap { children, .. }
                        | TermBuildNode::HamtMap { children, .. } => {
                            for child in children.iter().copied() {
                                push(child, 0)?;
                            }
                        }
                        TermBuildNode::BigInt { limbs, .. } => {
                            charge(&mut work, limbs.len(), maximum)?;
                        }
                        TermBuildNode::Float { .. } => charge(&mut work, 1, maximum)?,
                        TermBuildNode::Binary {
                            bit_len, payload, ..
                        } => {
                            if payload.is_none() {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                            }
                            let bytes = usize::try_from(bit_len.div_ceil(8))
                                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                            charge(&mut work, bytes, maximum)?;
                        }
                        TermBuildNode::MatchContext { source, .. }
                        | TermBuildNode::BinaryView { source, .. } => push(*source, 0)?,
                    }
                }
            }
        }
        census.total = census
            .total
            .checked_add(work)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if census.total > maximum {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        census.largest_key = census.largest_key.max(work);
    }
    Ok(census)
}

impl TermBuildNode {
    // Semantic BEAM quantity, separate from C1 direct storage. Remaining cold
    // classes and binary headers are intentionally not approximated here.
    pub(super) fn allocation_words(&self) -> Result<usize, RegionSetTermBuildRejection> {
        match self {
            Self::Cons { .. } => Ok(2),
            Self::Tuple { fields } if fields.is_empty() => Ok(0),
            Self::TupleUpdate { fields, .. } if fields.is_empty() => Ok(0),
            Self::Tuple { fields } => fields
                .len()
                .checked_add(1)
                .ok_or(RegionSetTermBuildRejection::Capacity),
            Self::TupleUpdate { fields, .. } => fields
                .len()
                .checked_add(1)
                .ok_or(RegionSetTermBuildRejection::Capacity),
            Self::Float { .. } => TermBuildLeafAllocation::Float.words(),
            Self::Ref { identity } => TermBuildLeafAllocation::Ref(identity).words(),
            Self::Port { identity } => TermBuildLeafAllocation::Port(identity).words(),
            Self::Pid { identity } => TermBuildLeafAllocation::Pid(identity).words(),
            Self::BigInt { limbs, .. } => TermBuildLeafAllocation::BigInt(limbs).words(),
            Self::MagicRef { .. } => TermBuildLeafAllocation::MagicReference.words(),
            Self::Resource { .. } => TermBuildLeafAllocation::MagicReference.words(),
            Self::Fun { env, carrier, .. } => carrier
                .heap_words(env.len())
                .ok_or(RegionSetTermBuildRejection::Capacity),
            Self::NativeRecord { fields, .. } => fields
                .len()
                .checked_add(RECORD_INST_HEADER_WORDS)
                .ok_or(RegionSetTermBuildRejection::Capacity),
            Self::NativeRecordUpdate { field_count, .. } => field_count
                .checked_add(RECORD_INST_HEADER_WORDS)
                .ok_or(RegionSetTermBuildRejection::Capacity),
            Self::FlatMap { pair_count, .. } => {
                if *pair_count == 0 {
                    Ok(MAP_HEADER_FLATMAP_WORDS)
                } else {
                    pair_count
                        .checked_mul(2)
                        .and_then(|w| w.checked_add(4))
                        .ok_or(RegionSetTermBuildRejection::Capacity)
                }
            }
            Self::HamtMap { route, .. } => usize::try_from(route.semantic_words())
                .map_err(|_| RegionSetTermBuildRejection::Capacity),
            Self::Binary {
                bit_len,
                payload,
                source,
                ..
            } => match source {
                TermBuildBinarySource::ExtractedSlice => Ok(ERL_SUB_BITS_WORDS),
                TermBuildBinarySource::Refc => {
                    if matches!(payload, Some(TermBuildBinaryPayload::Leased(_))) {
                        Ok(ERL_REFC_BITS_WORDS)
                    } else if matches!(payload, Some(TermBuildBinaryPayload::Inline(_)))
                        || (payload.is_none() && *bit_len <= BINARY_INLINE_BITS_LIMIT)
                    {
                        let words = usize::try_from(bit_len.div_ceil(64))
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                        words
                            .checked_add(2)
                            .ok_or(RegionSetTermBuildRejection::Capacity)
                    } else {
                        Ok(ERL_REFC_BITS_WORDS)
                    }
                }
                TermBuildBinarySource::TemporaryWritable => {
                    if *bit_len <= BINARY_INLINE_BITS_LIMIT {
                        usize::try_from(bit_len.div_ceil(64))
                            .ok()
                            .and_then(|words| words.checked_add(2))
                            .ok_or(RegionSetTermBuildRejection::Capacity)
                    } else {
                        Ok(ERL_REFC_BITS_WORDS)
                    }
                }
            },
            Self::BinaryView {
                is_match_context_backing,
                ..
            } => {
                if *is_match_context_backing {
                    Ok(0)
                } else {
                    Ok(ERL_SUB_BITS_WORDS)
                }
            }
            Self::MatchContext { .. } => Ok(ERL_SUB_BITS_WORDS),
        }
    }

    pub(super) fn selected_census_child_count(&self) -> Result<usize, RegionSetTermBuildRejection> {
        let count = match self {
            Self::Fun { env, .. } => env.len().checked_add(2),
            Self::Cons { .. } => Some(2),
            Self::Tuple { fields } => Some(fields.len()),
            Self::TupleUpdate { fields, .. } => fields.len().checked_add(1),
            Self::NativeRecord {
                field_names,
                fields,
                ..
            } => field_names
                .len()
                .checked_add(fields.len())
                .and_then(|count| count.checked_add(3)),
            Self::NativeRecordUpdate { updates, .. } => updates.len().checked_add(3),
            Self::FlatMap { children, .. } | Self::HamtMap { children, .. } => Some(children.len()),
            Self::MatchContext { .. } | Self::BinaryView { .. } => Some(1),
            _ => Some(0),
        };
        count.ok_or(RegionSetTermBuildRejection::Capacity)
    }

    pub(super) fn selected_census_child(&self, index: usize) -> Option<usize> {
        match self {
            Self::Fun {
                module,
                function,
                env,
                ..
            } => match index {
                0 => Some(*module),
                1 => Some(*function),
                _ => env.get(index - 2).copied(),
            },
            Self::Cons { head, tail } => match index {
                0 => Some(*head),
                1 => Some(*tail),
                _ => None,
            },
            Self::Tuple { fields } => fields.get(index).copied(),
            Self::TupleUpdate { source, fields } => {
                if index == 0 {
                    Some(*source)
                } else {
                    fields.get(index - 1).copied().flatten()
                }
            }
            Self::NativeRecord {
                definition,
                module,
                name,
                field_names,
                fields,
                ..
            } => match index {
                0 => Some(*definition),
                1 => Some(*module),
                2 => Some(*name),
                _ if index - 3 < field_names.len() => field_names.get(index - 3).copied(),
                _ => fields.get(index - 3 - field_names.len()).copied(),
            },
            Self::NativeRecordUpdate {
                source,
                module,
                name,
                updates,
                ..
            } => match index {
                0 => Some(*source),
                1 => Some(*module),
                2 => Some(*name),
                _ => updates.get(index - 3).map(|(_, value)| *value),
            },
            Self::FlatMap { children, .. } | Self::HamtMap { children, .. } => {
                children.get(index).copied()
            }
            Self::MatchContext { source, .. } | Self::BinaryView { source, .. } if index == 0 => {
                Some(*source)
            }
            _ => None,
        }
    }

    fn remap_message_children(
        &mut self,
        mut map: impl FnMut(usize) -> Result<usize, RegionSetTermBuildRejection>,
    ) -> Result<(), RegionSetTermBuildRejection> {
        let mut replace = |value: &mut usize| {
            *value = map(*value)?;
            Ok::<_, RegionSetTermBuildRejection>(())
        };
        match self {
            Self::Fun {
                module,
                function,
                env,
                ..
            } => {
                replace(module)?;
                replace(function)?;
                for value in env.iter_mut() {
                    replace(value)?;
                }
            }
            Self::Cons { head, tail } => {
                replace(head)?;
                replace(tail)?;
            }
            Self::Tuple { fields } => {
                for value in fields.iter_mut() {
                    replace(value)?;
                }
            }
            Self::TupleUpdate { source, fields } => {
                replace(source)?;
                for value in fields.iter_mut().flatten() {
                    replace(value)?;
                }
            }
            Self::NativeRecord {
                definition,
                definition_fields,
                module,
                name,
                field_names,
                fields,
                ..
            } => {
                replace(definition)?;
                replace(module)?;
                replace(name)?;
                for value in field_names.iter_mut().chain(fields.iter_mut()) {
                    replace(value)?;
                }
                if let Some(rows) = definition_fields {
                    for row in rows.iter_mut() {
                        // Construction rows borrow the canonical recipe edges;
                        // they are not additional graph occurrences.
                        row.name = *field_names
                            .get(row.original)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        row.value = *fields
                            .get(row.original)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    }
                }
            }
            Self::NativeRecordUpdate {
                source,
                module,
                name,
                updates,
                ..
            } => {
                replace(source)?;
                replace(module)?;
                replace(name)?;
                for (_, value) in updates.iter_mut() {
                    replace(value)?;
                }
            }
            Self::FlatMap { children, .. } | Self::HamtMap { children, .. } => {
                for value in children.iter_mut() {
                    replace(value)?;
                }
            }
            Self::MatchContext { source, .. } | Self::BinaryView { source, .. } => replace(source)?,
            Self::Ref { .. }
            | Self::MagicRef { .. }
            | Self::Port { .. }
            | Self::Resource { .. }
            | Self::Pid { .. }
            | Self::BigInt { .. }
            | Self::Float { .. }
            | Self::Binary { .. } => {}
        }
        Ok(())
    }

    pub(super) fn selected_census_extra_work(&self) -> Result<usize, RegionSetTermBuildRejection> {
        match self {
            Self::Ref { identity } => Ok(identity.node_atom().as_str().len()),
            Self::MagicRef { descriptor } => Ok(descriptor
                .as_ref()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                .get()
                .identity
                .node_atom()
                .as_str()
                .len()),
            Self::Port { identity } => Ok(identity.node_atom().as_str().len()),
            Self::Pid { identity } => Ok(identity.node_atom().as_str().len()),
            Self::Fun { creator, .. } => Ok(creator
                .as_ref()
                .map_or(0, |creator| creator.node_atom().as_str().len())),
            Self::Resource { descriptor } if descriptor.is_none() => {
                Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
            }
            Self::BigInt { limbs, .. } => Ok(limbs.len()),
            Self::Float { .. } => Ok(1),
            Self::Binary {
                bit_len, payload, ..
            } => {
                if payload.is_none() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                usize::try_from(bit_len.div_ceil(8))
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)
            }
            _ => Ok(0),
        }
    }

    pub(super) fn selected_seal_placement(
        &self,
        direct_words: &mut usize,
        cold_descriptors: &mut usize,
        young_binary_words: &mut usize,
    ) -> Result<TermBuildNodePlacement, RegionSetTermBuildRejection> {
        match self {
            Self::Pid { identity } if identity.is_internal() => {
                ExecutionWord::local_pid(identity.id(), identity.serial())
                    .map_err(|_| RegionSetTermBuildRejection::PidIdentity)?;
                Ok(TermBuildNodePlacement::LocalPid {
                    id: identity.id(),
                    serial: identity.serial(),
                })
            }
            Self::Ref { identity } if identity.is_internal() => {
                let placement = TermBuildNodePlacement::Direct {
                    offset: *direct_words,
                    kind: DirectKind::Boxed,
                };
                *direct_words = direct_words
                    .checked_add(if identity.ids().len() > 3 { 4 } else { 3 })
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
            Self::BigInt { sign, limbs } => {
                validate_canonical_bigint_slice(*sign, limbs)
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                let placement = TermBuildNodePlacement::Direct {
                    offset: *direct_words,
                    kind: DirectKind::Boxed,
                };
                *direct_words = direct_words
                    .checked_add(
                        limbs
                            .len()
                            .checked_add(2)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    )
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
            Self::Float { bits } => {
                if !f64::from_bits(*bits).is_finite() {
                    return Err(RegionSetTermBuildRejection::Capacity);
                }
                let placement = TermBuildNodePlacement::Direct {
                    offset: *direct_words,
                    kind: DirectKind::Boxed,
                };
                *direct_words = direct_words
                    .checked_add(FLOAT_HEAP_WORDS)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
            Self::Cons { .. } => {
                let placement = TermBuildNodePlacement::Direct {
                    offset: *direct_words,
                    kind: DirectKind::Cons,
                };
                *direct_words = direct_words
                    .checked_add(2)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
            Self::Tuple { .. } | Self::TupleUpdate { .. } => {
                let field_count = match self {
                    Self::Tuple { fields } => fields.len(),
                    Self::TupleUpdate { fields, .. } => fields.len(),
                    _ => unreachable!("matched tuple family"),
                };
                if field_count == 0 {
                    return Ok(TermBuildNodePlacement::EmptyTuple);
                }
                let placement = TermBuildNodePlacement::Direct {
                    offset: *direct_words,
                    kind: DirectKind::Boxed,
                };
                *direct_words = direct_words
                    .checked_add(
                        field_count
                            .checked_add(1)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    )
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
            Self::BinaryView { .. } => {
                let placement = TermBuildNodePlacement::Direct {
                    offset: *direct_words,
                    kind: DirectKind::Boxed,
                };
                *direct_words = direct_words
                    .checked_add(6)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
            Self::FlatMap { pair_count, .. } => {
                let placement = TermBuildNodePlacement::Direct {
                    offset: *direct_words,
                    kind: DirectKind::Boxed,
                };
                let map_words = pair_count
                    .checked_add(3)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let key_tuple_words = if *pair_count == 0 {
                    0
                } else {
                    pair_count
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?
                };
                *direct_words = direct_words
                    .checked_add(map_words)
                    .and_then(|words| words.checked_add(key_tuple_words))
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
            Self::HamtMap { route, .. } => {
                let offset = direct_words
                    .checked_add(route.head_offset())
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                *direct_words = direct_words
                    .checked_add(route.physical_words())
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(TermBuildNodePlacement::Direct {
                    offset,
                    kind: DirectKind::Boxed,
                })
            }
            Self::Binary {
                payload,
                source,
                bit_len,
                ..
            } => {
                let payload = payload
                    .as_ref()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                let lease_ordinal = if payload.is_leased() {
                    let ordinal = *cold_descriptors;
                    *cold_descriptors = cold_descriptors
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    *young_binary_words = young_binary_words
                        .checked_add(payload.retained_words())
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    Some(ordinal)
                } else {
                    None
                };
                let placement = TermBuildNodePlacement::Binary {
                    offset: *direct_words,
                    lease_ordinal,
                };
                let words = if lease_ordinal.is_some() {
                    if *source == TermBuildBinarySource::TemporaryWritable
                        && *bit_len <= BINARY_INLINE_BITS_LIMIT
                    {
                        fresh_inline_writer_words(*bit_len)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?
                    } else if payload.active_writable_epoch().is_some() {
                        7
                    } else {
                        6
                    }
                } else {
                    3_usize
                        .checked_add(payload.bytes().len().div_ceil(BEAM_WORD_BYTES))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?
                };
                *direct_words = direct_words
                    .checked_add(words)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
            Self::MagicRef { descriptor } => {
                let descriptor = descriptor
                    .as_ref()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                *young_binary_words = young_binary_words
                    .checked_add(descriptor.get().policy_credited_words())
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                let placement = TermBuildNodePlacement::Cold {
                    ordinal: *cold_descriptors,
                };
                *cold_descriptors = cold_descriptors
                    .checked_add(1)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
            _ => {
                let placement = TermBuildNodePlacement::Cold {
                    ordinal: *cold_descriptors,
                };
                *cold_descriptors = cold_descriptors
                    .checked_add(1)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                Ok(placement)
            }
        }
    }

    pub(super) fn selected_seal_direct_shapes(
        &self,
    ) -> Result<[(DirectStartShape, usize); 2], RegionSetTermBuildRejection> {
        let empty = (DirectStartShape::Vacant, 0);
        match self {
            Self::Tuple { fields } if fields.is_empty() => Ok([empty; 2]),
            Self::TupleUpdate { fields, .. } if fields.is_empty() => Ok([empty; 2]),
            Self::Ref { identity } if identity.is_internal() => Ok([
                (
                    DirectStartShape::Boxed,
                    if identity.ids().len() > 3 { 4 } else { 3 },
                ),
                empty,
            ]),
            Self::BigInt { limbs, .. } => Ok([
                (
                    DirectStartShape::Boxed,
                    limbs
                        .len()
                        .checked_add(2)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?,
                ),
                empty,
            ]),
            Self::Float { .. } => Ok([(DirectStartShape::Boxed, FLOAT_HEAP_WORDS), empty]),
            Self::Cons { .. } => Ok([(DirectStartShape::Cons, 2), empty]),
            Self::Tuple { .. } | Self::TupleUpdate { .. } => Ok([
                (
                    DirectStartShape::Boxed,
                    match self {
                        Self::Tuple { fields } => fields.len(),
                        Self::TupleUpdate { fields, .. } => fields.len(),
                        _ => unreachable!("matched tuple family"),
                    }
                    .checked_add(1)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?,
                ),
                empty,
            ]),
            Self::FlatMap { pair_count, .. } => {
                let key_tuple_words = if *pair_count == 0 {
                    0
                } else {
                    pair_count
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?
                };
                Ok([
                    (
                        DirectStartShape::Boxed,
                        pair_count
                            .checked_add(3)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    ),
                    if key_tuple_words == 0 {
                        empty
                    } else {
                        (DirectStartShape::Boxed, key_tuple_words)
                    },
                ])
            }
            Self::BinaryView { .. } => Ok([(DirectStartShape::Boxed, 6), empty]),
            Self::Binary {
                payload,
                source,
                bit_len,
                ..
            } => {
                let payload = payload
                    .as_ref()
                    .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                let words = if payload.is_leased() {
                    if *source == TermBuildBinarySource::TemporaryWritable
                        && *bit_len <= BINARY_INLINE_BITS_LIMIT
                    {
                        fresh_inline_writer_words(*bit_len)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?
                    } else if payload.active_writable_epoch().is_some() {
                        7
                    } else {
                        6
                    }
                } else {
                    3_usize
                        .checked_add(payload.bytes().len().div_ceil(BEAM_WORD_BYTES))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?
                };
                Ok([(DirectStartShape::Boxed, words), empty])
            }
            _ => Ok([empty; 2]),
        }
    }
}

pub(super) fn canonical_map_comparison_bound(
    pair_count: usize,
) -> Result<usize, RegionSetTermBuildRejection> {
    let levels = if pair_count <= 1 {
        0
    } else {
        usize::BITS as usize - (pair_count - 1).leading_zeros() as usize
    };
    pair_count
        .checked_mul(levels)
        .and_then(|sort| sort.checked_add(pair_count.saturating_sub(1)))
        .ok_or(RegionSetTermBuildRejection::Capacity)
}

impl PreparedTermBuildPlan {
    /// Complete additional heap words for a qualified list/integer plan.
    ///
    /// Existing roots and immediate values add no allocation. Sealing already
    /// rejects unreachable nodes and checks the once-per-node quantity. Other
    /// node families return `None`; the partial construction census cannot
    /// authorize their capacity admission.
    #[doc(hidden)]
    #[must_use]
    pub fn complete_heap_words(&self) -> Option<usize> {
        match &self.recipe {
            TermBuildPlanRecipe::Leaf(plan) => match &plan.leaf {
                TermBuildLeaf::Cold(TermBuildColdLeaf::BigInt { .. }) => {
                    plan.leaf.allocation_words().ok()
                }
                TermBuildLeaf::Cold(_) => None,
                _ => Some(0),
            },
            TermBuildPlanRecipe::Graph(graph) => graph.complete_heap_words(),
        }
    }

    /// Move this source-free recipe into inert custody without allocation.
    ///
    /// The original local-root roles and retained backing remain unchanged.
    /// This operation grants no heap access or resident-transfer authority.
    #[doc(hidden)]
    pub fn into_transfer(self) -> PreparedTermBuildPlanTransfer {
        PreparedTermBuildPlanTransfer {
            recipe: self.recipe,
        }
    }

    /// Build one move-only semantic plan against an exact local root cohort.
    ///
    /// The higher-ranked brand prevents the builder, its root handles, and its
    /// built-value handles from escaping. No destination owner is borrowed and
    /// no atom is admitted while the callback runs.
    ///
    /// # Errors
    ///
    /// Returns the callback's build rejection or a final reachability,
    /// capacity, geometry, or result-selection rejection from plan sealing.
    ///
    /// # Panics
    ///
    /// Panics if the build callback panics.
    pub fn build(
        local_root_count: usize,
        build: impl for<'build> FnOnce(
            &mut TermBuilder<'build>,
            TermBuildRootCohort<'build>,
        ) -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let mut build = Some(build);
        Self::build_erased(local_root_count, &mut |builder, cohort| {
            build.take().expect("plan builder callback runs once")(builder, cohort)
        })
    }

    fn build_erased(
        local_root_count: usize,
        build: &mut dyn for<'build> FnMut(
            &mut TermBuilder<'build>,
            TermBuildRootCohort<'build>,
        ) -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let mut builder = TermBuilder::new(local_root_count);
        build(
            &mut builder,
            TermBuildRootCohort {
                len: local_root_count,
                _brand: PhantomData,
            },
        )?;
        if builder.has_cohort_outputs() {
            return Err(RegionSetTermBuildRejection::ResultSelection);
        }
        builder.prepare()
    }

    /// Qualify an identity-only plan over one existing immutable Fragment role.
    ///
    /// The original source remains borrowed. No graph, atom resolver or
    /// destination preparation runs. Portable inputs and constructed plans
    /// retain their ordinary build path.
    #[doc(hidden)]
    #[must_use]
    pub fn can_forward_single_fragment_role(
        &self,
        lease: &SchedulerTermLease,
        owned: &[OwnedTerm],
    ) -> bool {
        match &self.recipe {
            TermBuildPlanRecipe::Graph(graph) => {
                graph.can_forward_single_fragment_role(lease, owned)
            }
            TermBuildPlanRecipe::Leaf(_) => false,
        }
    }

    /// Resolve one sealed rootless scalar without allocating destination scratch.
    /// All other plans retain the ordinary preparation and installation path.
    ///
    /// # Errors
    /// Returns the same atom-resolution, identity, or immediate rejection as
    /// ordinary plan preparation. The borrowed plan remains intact on refusal.
    #[doc(hidden)]
    pub fn prepare_rootless_scalar<ResolveError>(
        &self,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<Option<ExecutionWord>, TermBuildPlanPreparationRejection<ResolveError>> {
        match &self.recipe {
            TermBuildPlanRecipe::Leaf(plan) if plan.local_root_count == 0 => {
                plan.leaf.resolve_scalar(&mut resolve_atom)
            }
            TermBuildPlanRecipe::Leaf(_) => Ok(None),
            TermBuildPlanRecipe::Graph(graph) => graph.prepare_rootless_scalar(resolve_atom),
        }
    }

    /// Resolve this semantic plan for one exact same-VM process install.
    ///
    /// Every canonical atom and local-root mapping is resolved before the
    /// returned value can enter RegionSet mutation. The plan itself carries no
    /// destination word or atom index.
    ///
    /// # Errors
    ///
    /// Returns a preparation rejection for root-map arity or ordinal errors,
    /// atom resolution or identity mismatch, invalid immediates, or allocation
    /// and counter overflow.
    pub fn prepare_same_vm_process_term_build<ResolveError>(
        self,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        root_map: TermBuildRootMap,
    ) -> Result<PreparedTermBuild, TermBuildPlanPreparationRejection<ResolveError>> {
        self.prepare_with_root_binding(
            resolve_atom,
            PreparedTermBuildRootBinding::ExistingScratch(root_map.complete_inventory_ordinals),
        )
    }

    /// Resolve this semantic plan against a private transient-pin suffix.
    ///
    /// The complete process inventory remains the prefix of the transaction's
    /// combined scratch. Local builder roots name only the following pin
    /// suffix, so preparing this plan does not widen the published inventory.
    ///
    /// # Errors
    ///
    /// Returns a preparation rejection for local-root arity, combined-count
    /// overflow, exact ordinal-scratch allocation, atom resolution or identity
    /// mismatch, or invalid immediates.
    pub fn prepare_same_vm_process_term_build_with_transient_pins<ResolveError>(
        self,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        complete_root_count: usize,
        transient_pin_count: usize,
    ) -> Result<PreparedTermBuild, TermBuildPlanPreparationRejection<ResolveError>> {
        self.prepare_same_vm_process_term_build_with_transient_pins_recovering(
            resolve_atom,
            complete_root_count,
            transient_pin_count,
        )
        .map_err(|(_plan, rejection)| rejection)
    }

    /// Resolve transient inputs while retaining the original plan on refusal.
    ///
    /// # Errors
    /// Scratch or atom refusal returns every original move-only payload.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original move-only plan"
    )]
    pub fn prepare_same_vm_process_term_build_with_transient_pins_recovering<ResolveError>(
        self,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        complete_root_count: usize,
        transient_pin_count: usize,
    ) -> Result<PreparedTermBuild, (Self, TermBuildPlanPreparationRejection<ResolveError>)> {
        let binding = complete_root_count
            .checked_add(transient_pin_count)
            .ok_or(TermBuildPlanPreparationRejection::Allocation)
            .map(|end| PreparedTermBuildRootBinding::ExistingRange(complete_root_count..end));
        match binding {
            Ok(binding) => self.prepare_with_root_binding_recovering(resolve_atom, binding),
            Err(rejection) => Err((self, rejection)),
        }
    }

    /// Join zero, one, or two activated literal roles to one enclosing build.
    ///
    /// Builder roots name the supplied roles in order. They never name the
    /// process root inventory, and the returned purpose type can only enter
    /// the fused module-literal RegionSet transaction.
    ///
    /// # Errors
    ///
    /// Returns a typed arity, literal qualification, atom resolution, plan,
    /// capacity, or allocation rejection before destination mutation.
    pub fn prepare_same_vm_module_literal_term_build<ResolveError>(
        self,
        imported: PreparedModuleLiteralValueBatch,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<
        PreparedModuleLiteralTermBuild,
        ModuleLiteralTermBuildPreparationRejection<ResolveError>,
    > {
        const MAXIMUM_LITERAL_ROLES: usize = 2;

        let literal_count = imported.len();
        if literal_count > MAXIMUM_LITERAL_ROLES {
            return Err(
                ModuleLiteralTermBuildPreparationRejection::LiteralRoleArity {
                    maximum: MAXIMUM_LITERAL_ROLES,
                    observed: literal_count,
                },
            );
        }
        let (roles, shared) = imported.into_module_literal_batch_parts();
        let roles = prepare_module_literal_term_build_roles(roles).map_err(|_| {
            ModuleLiteralTermBuildPreparationRejection::Plan(
                TermBuildPlanPreparationRejection::Allocation,
            )
        })?;
        let shared = prepare_module_literal_term_build_sources(shared).map_err(|_| {
            ModuleLiteralTermBuildPreparationRejection::Plan(
                TermBuildPlanPreparationRejection::Allocation,
            )
        })?;
        let plan = self
            .prepare_with_root_binding(
                resolve_atom,
                PreparedTermBuildRootBinding::ImportedRoles(literal_count),
            )
            .map_err(ModuleLiteralTermBuildPreparationRejection::Plan)?;
        Ok(PreparedModuleLiteralTermBuild {
            imported: PreparedImportedTermBuild {
                roles,
                shared,
                plan,
            },
        })
    }

    /// Join resident roots and activated defaults to one native-record build.
    #[doc(hidden)]
    pub fn prepare_same_vm_native_record_term_build<ResolveError>(
        self,
        imported: PreparedModuleLiteralValueBatch,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        root_map: TermBuildRootMap,
    ) -> Result<
        PreparedModuleLiteralTermBuild,
        ModuleLiteralTermBuildPreparationRejection<ResolveError>,
    > {
        let literal_count = imported.len();
        let (roles, shared) = imported.into_module_literal_batch_parts();
        let roles = prepare_module_literal_term_build_roles(roles).map_err(|_| {
            ModuleLiteralTermBuildPreparationRejection::Plan(
                TermBuildPlanPreparationRejection::Allocation,
            )
        })?;
        let shared = prepare_module_literal_term_build_sources(shared).map_err(|_| {
            ModuleLiteralTermBuildPreparationRejection::Plan(
                TermBuildPlanPreparationRejection::Allocation,
            )
        })?;
        let plan = self
            .prepare_with_root_binding(
                resolve_atom,
                PreparedTermBuildRootBinding::ExistingThenImported {
                    ordinals: root_map.complete_inventory_ordinals,
                    imported: literal_count,
                },
            )
            .map_err(ModuleLiteralTermBuildPreparationRejection::Plan)?;
        Ok(PreparedModuleLiteralTermBuild {
            imported: PreparedImportedTermBuild {
                roles,
                shared,
                plan,
            },
        })
    }

    /// Join an ordered OwnedTerm cohort to one enclosing destination build.
    ///
    /// Builder roots name the supplied roles in order. Portable roles remain
    /// inline, while compound roles sharing one immutable backing retain one
    /// import source. No role can escape independently of the selected result.
    ///
    /// # Errors
    ///
    /// Returns a typed owned-value, atom-resolution, plan, capacity, or exact
    /// storage rejection before destination mutation.
    pub fn prepare_same_vm_owned_term_term_build<Resolve, ResolveError>(
        self,
        owned: Vec<OwnedTerm>,
        resolve_atom: Resolve,
    ) -> Result<PreparedOwnedTermTermBuild, OwnedTermTermBuildPreparationRejection<ResolveError>>
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        self.prepare_borrowed_owned_term_term_build(&owned, resolve_atom)
    }

    /// Prepare the same canonical imported build while its actual deferred
    /// source owner remains borrowed. Only unpublished preparation retains
    /// immutable backing clones; it never withdraws the original input roles.
    ///
    /// # Errors
    /// Returns the ordinary import or semantic-plan refusal without mutation.
    #[doc(hidden)]
    pub fn prepare_borrowed_owned_term_term_build<Resolve, ResolveError>(
        self,
        owned: &[OwnedTerm],
        resolve_atom: Resolve,
    ) -> Result<PreparedOwnedTermTermBuild, OwnedTermTermBuildPreparationRejection<ResolveError>>
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        let role_count = owned.len();
        self.prepare_borrowed_owned_term_term_build_with_binding(
            owned,
            resolve_atom,
            PreparedTermBuildRootBinding::ImportedRoles(role_count),
        )
    }

    /// Join current resident roots followed by borrowed owned roles in one
    /// enclosing build. The root map retains the original complete-inventory
    /// ordinals; imported roles retain their supplied order and backing cohort.
    ///
    /// # Errors
    /// Returns the same import, root-binding or plan refusal as an owned-role
    /// build, before any destination mutation or source withdrawal.
    #[doc(hidden)]
    pub fn prepare_same_vm_owned_term_term_build_borrowed_with_roots<Resolve, ResolveError>(
        self,
        owned: &[OwnedTerm],
        resolve_atom: Resolve,
        root_map: TermBuildRootMap,
    ) -> Result<PreparedOwnedTermTermBuild, OwnedTermTermBuildPreparationRejection<ResolveError>>
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        self.prepare_borrowed_owned_term_term_build_with_binding(
            owned,
            resolve_atom,
            PreparedTermBuildRootBinding::ExistingThenImported {
                ordinals: root_map.complete_inventory_ordinals,
                imported: owned.len(),
            },
        )
    }

    fn map_erased_plan_rejection<ResolveError>(
        rejection: TermBuildPlanPreparationRejection<()>,
        resolve_error: &mut Option<ResolveError>,
    ) -> TermBuildPlanPreparationRejection<ResolveError> {
        match rejection {
            TermBuildPlanPreparationRejection::RootMapArity { expected, observed } => {
                TermBuildPlanPreparationRejection::RootMapArity { expected, observed }
            }
            TermBuildPlanPreparationRejection::AtomResolution(()) => {
                TermBuildPlanPreparationRejection::AtomResolution(
                    resolve_error
                        .take()
                        .expect("erased atom resolution retains its original error"),
                )
            }
            TermBuildPlanPreparationRejection::AtomIdentity => {
                TermBuildPlanPreparationRejection::AtomIdentity
            }
            TermBuildPlanPreparationRejection::ImmediateWord(err) => {
                TermBuildPlanPreparationRejection::ImmediateWord(err)
            }
            TermBuildPlanPreparationRejection::Allocation => {
                TermBuildPlanPreparationRejection::Allocation
            }
        }
    }

    fn map_erased_owned_rejection<ResolveError>(
        rejection: OwnedTermTermBuildPreparationRejection<()>,
        resolve_error: &mut Option<ResolveError>,
    ) -> OwnedTermTermBuildPreparationRejection<ResolveError> {
        match rejection {
            OwnedTermTermBuildPreparationRejection::Plan(plan) => {
                OwnedTermTermBuildPreparationRejection::Plan(Self::map_erased_plan_rejection(
                    plan,
                    resolve_error,
                ))
            }
            OwnedTermTermBuildPreparationRejection::OwnedTerm(import) => {
                OwnedTermTermBuildPreparationRejection::OwnedTerm(match import {
                    OwnedTermImportBatchPreparationRejection::Empty => {
                        OwnedTermImportBatchPreparationRejection::Empty
                    }
                    OwnedTermImportBatchPreparationRejection::AtomResolution(()) => {
                        OwnedTermImportBatchPreparationRejection::AtomResolution(
                            resolve_error
                                .take()
                                .expect("erased import atom resolution retains its original error"),
                        )
                    }
                    OwnedTermImportBatchPreparationRejection::AtomIdentityMismatch => {
                        OwnedTermImportBatchPreparationRejection::AtomIdentityMismatch
                    }
                    OwnedTermImportBatchPreparationRejection::AtomIndex(err) => {
                        OwnedTermImportBatchPreparationRejection::AtomIndex(err)
                    }
                    OwnedTermImportBatchPreparationRejection::InvalidSharedRoot => {
                        OwnedTermImportBatchPreparationRejection::InvalidSharedRoot
                    }
                    OwnedTermImportBatchPreparationRejection::Storage => {
                        OwnedTermImportBatchPreparationRejection::Storage
                    }
                })
            }
        }
    }

    fn prepare_borrowed_owned_term_term_build_with_binding<Resolve, ResolveError>(
        self,
        owned: &[OwnedTerm],
        mut resolve_atom: Resolve,
        root_binding: PreparedTermBuildRootBinding,
    ) -> Result<PreparedOwnedTermTermBuild, OwnedTermTermBuildPreparationRejection<ResolveError>>
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        let mut resolve_error = None;
        let result = {
            let mut erased = |atom: Atom| {
                resolve_atom.resolve(atom).map_err(|err| {
                    resolve_error = Some(err);
                })
            };
            self.prepare_borrowed_owned_term_term_build_with_binding_erased(
                owned,
                &mut erased,
                root_binding,
            )
        };
        result.map_err(|rejection| Self::map_erased_owned_rejection(rejection, &mut resolve_error))
    }

    fn prepare_borrowed_owned_term_term_build_with_binding_erased(
        self,
        owned: &[OwnedTerm],
        resolve_atom: &mut dyn FnMut(Atom) -> Result<AtomIndex, ()>,
        root_binding: PreparedTermBuildRootBinding,
    ) -> Result<PreparedOwnedTermTermBuild, OwnedTermTermBuildPreparationRejection<()>> {
        let (roles, shared) = if owned.is_empty() {
            (Vec::new().into_boxed_slice(), Vec::new().into_boxed_slice())
        } else {
            let prepared =
                OwnedTerm::prepare_same_vm_process_import_batch_borrowed(owned, &mut *resolve_atom)
                    .map_err(OwnedTermTermBuildPreparationRejection::OwnedTerm)?;
            let (roles, shared) = prepared.into_import_parts();
            let roles = prepare_owned_term_build_roles(roles).map_err(|_| {
                OwnedTermTermBuildPreparationRejection::OwnedTerm(
                    OwnedTermImportBatchPreparationRejection::Storage,
                )
            })?;
            let shared = prepare_owned_term_build_sources(shared).map_err(|_| {
                OwnedTermTermBuildPreparationRejection::OwnedTerm(
                    OwnedTermImportBatchPreparationRejection::Storage,
                )
            })?;
            (roles, shared)
        };
        let plan = self
            .prepare_with_root_binding_erased(resolve_atom, root_binding)
            .map_err(|(_plan, rejection)| {
                OwnedTermTermBuildPreparationRejection::Plan(rejection)
            })?;
        Ok(PreparedOwnedTermTermBuild {
            imported: PreparedImportedTermBuild {
                roles,
                shared,
                plan,
            },
        })
    }

    /// Prepare one fused owned-role build while retaining the exact recipe on
    /// every rejection.
    ///
    /// Immutable compound owners are cloned only into unpublished preparation
    /// state. The caller's exact ordered roles and semantic plan remain intact
    /// on success and rejection for the caller's retirement boundary. Supplied
    /// roles are available roots; only roles referenced by the selected result
    /// enter the prepared import. Their original ordinal positions are kept.
    /// The destination transaction receives only the prepared same-backing
    /// authorities.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unchanged move-only plan and source owners without another allocation"
    )]
    pub fn prepare_same_vm_owned_term_term_build_recoverable<Resolve, ResolveError>(
        self,
        owned: Vec<OwnedTerm>,
        mut resolve_atom: Resolve,
    ) -> Result<
        RecoverablePreparedOwnedTermTermBuild,
        RecoverableOwnedTermTermBuildPreparationFailure<ResolveError>,
    >
    where
        Resolve: AtomResolver<Error = ResolveError>,
    {
        let mut resolve_error = None;
        let result = {
            let mut erased = |atom: Atom| {
                resolve_atom.resolve(atom).map_err(|err| {
                    resolve_error = Some(err);
                })
            };
            self.prepare_same_vm_owned_term_term_build_recoverable_erased(owned, &mut erased)
        };
        result.map_err(|failure| RecoverableOwnedTermTermBuildPreparationFailure {
            owned: failure.owned,
            plan: failure.plan,
            rejection: Self::map_erased_owned_rejection(failure.rejection, &mut resolve_error),
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unchanged move-only plan and source owners without another allocation"
    )]
    fn prepare_same_vm_owned_term_term_build_recoverable_erased(
        self,
        owned: Vec<OwnedTerm>,
        resolve_atom: &mut dyn FnMut(Atom) -> Result<AtomIndex, ()>,
    ) -> Result<
        RecoverablePreparedOwnedTermTermBuild,
        RecoverableOwnedTermTermBuildPreparationFailure<()>,
    > {
        let reject = |owned, plan, rejection| RecoverableOwnedTermTermBuildPreparationFailure {
            owned,
            plan,
            rejection,
        };
        let role_count = owned.len();
        // Available source roles need not occur in the selected result. Keep
        // their ordinals and original owners, but do not copy unused graphs.
        let local_root_count = match &self.recipe {
            TermBuildPlanRecipe::Leaf(plan) => plan.local_root_count,
            TermBuildPlanRecipe::Graph(plan) => plan.local_root_count,
        };
        if local_root_count != role_count {
            let expected = local_root_count;
            return Err(reject(
                owned,
                self,
                OwnedTermTermBuildPreparationRejection::Plan(
                    TermBuildPlanPreparationRejection::RootMapArity {
                        expected,
                        observed: role_count,
                    },
                ),
            ));
        }
        let mut used = Vec::new();
        let mut selected = Vec::new();
        if used.try_reserve_exact(role_count).is_err()
            || selected.try_reserve_exact(role_count).is_err()
        {
            return Err(reject(
                owned,
                self,
                OwnedTermTermBuildPreparationRejection::Plan(
                    TermBuildPlanPreparationRejection::Allocation,
                ),
            ));
        }
        used.resize(role_count, false);
        if let TermBuildPlanRecipe::Graph(graph) = &self.recipe {
            let mut mark = |value: usize| {
                if let TermBuildValue::ExistingRoot(role) = graph.values[value] {
                    used[role] = true;
                }
            };
            mark(graph.root);
            if let Some(outputs) = &graph.cohort_outputs {
                for value in outputs.values.iter().copied() {
                    mark(value);
                }
            }
            for node in &graph.nodes {
                let count = node
                    .selected_census_child_count()
                    .expect("a prepared node retains its checked child extent");
                for index in 0..count {
                    mark(
                        node.selected_census_child(index)
                            .expect("prepared node child count matches its fields"),
                    );
                }
            }
        }
        for (source, used) in owned.iter().zip(used) {
            selected.push(if used {
                source.clone()
            } else {
                OwnedTerm::portable_nil()
            });
        }
        let prepared = if owned.is_empty() {
            None
        } else {
            match OwnedTerm::prepare_same_vm_process_import_batch_borrowed(
                &selected,
                &mut *resolve_atom,
            ) {
                Ok(prepared) => Some(prepared),
                Err(rejection) => {
                    return Err(reject(
                        owned,
                        self,
                        OwnedTermTermBuildPreparationRejection::OwnedTerm(rejection),
                    ));
                }
            }
        };
        let (roles, shared) = match prepared {
            None => (Vec::new().into_boxed_slice(), Vec::new().into_boxed_slice()),
            Some(prepared) => {
                let (roles, shared) = prepared.into_import_parts();
                let roles = match prepare_owned_term_build_roles(roles) {
                    Ok(roles) => roles,
                    Err(()) => {
                        drop(shared);
                        return Err(reject(
                            owned,
                            self,
                            OwnedTermTermBuildPreparationRejection::OwnedTerm(
                                OwnedTermImportBatchPreparationRejection::Storage,
                            ),
                        ));
                    }
                };
                let shared = match prepare_owned_term_build_sources(shared) {
                    Ok(shared) => shared,
                    Err(()) => {
                        drop(roles);
                        return Err(reject(
                            owned,
                            self,
                            OwnedTermTermBuildPreparationRejection::OwnedTerm(
                                OwnedTermImportBatchPreparationRejection::Storage,
                            ),
                        ));
                    }
                };
                (roles, shared)
            }
        };
        let prepared_plan = match self.try_duplicate_for_recoverable_preparation() {
            Ok(duplicate) => match duplicate.prepare_with_root_binding_erased(
                resolve_atom,
                PreparedTermBuildRootBinding::ImportedRoles(role_count),
            ) {
                Ok(plan) => plan,
                Err((_duplicate, rejection)) => {
                    drop((roles, shared));
                    return Err(reject(
                        owned,
                        self,
                        OwnedTermTermBuildPreparationRejection::Plan(rejection),
                    ));
                }
            },
            Err(()) => {
                drop((roles, shared));
                return Err(reject(
                    owned,
                    self,
                    OwnedTermTermBuildPreparationRejection::Plan(
                        TermBuildPlanPreparationRejection::Allocation,
                    ),
                ));
            }
        };
        Ok(RecoverablePreparedOwnedTermTermBuild {
            prepared: PreparedOwnedTermTermBuild {
                imported: PreparedImportedTermBuild {
                    roles,
                    shared,
                    plan: prepared_plan,
                },
            },
            owned,
            plan: self,
        })
    }

    /// Expand each incoming Message recipe edge through the original builder.
    ///
    /// The source plan and owned roles remain borrowed until the complete
    /// replacement recipe is prepared. Original role qualifications are cloned
    /// unchanged; the ordinary importer still owns their later grouping.
    ///
    /// # Errors
    /// Returns typed capacity, allocation or source-shape refusal before any
    /// destination owner is borrowed or published. The original inputs remain
    /// available to their request owner on every refusal.
    #[doc(hidden)]
    pub fn prepare_incoming_message_copy(
        &self,
        owned: &[OwnedTerm],
    ) -> Result<(Self, Vec<OwnedTerm>), RegionSetTermBuildRejection> {
        match &self.recipe {
            TermBuildPlanRecipe::Leaf(plan) => {
                if owned.len() != plan.local_root_count {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                let duplicate = self
                    .try_duplicate_for_recoverable_preparation()
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                let mut duplicate = duplicate;
                if let TermBuildPlanRecipe::Leaf(plan) = &mut duplicate.recipe {
                    plan.local_root_count = 0;
                }
                Ok((duplicate, Vec::new()))
            }
            TermBuildPlanRecipe::Graph(graph) => graph.prepare_incoming_message_copy(owned),
        }
    }

    pub(super) fn try_duplicate_for_recoverable_preparation(&self) -> Result<Self, ()> {
        let recipe = match &self.recipe {
            TermBuildPlanRecipe::Leaf(plan) => TermBuildPlanRecipe::Leaf(TermBuildLeafPlan {
                leaf: plan.leaf.try_duplicate()?,
                local_root_count: plan.local_root_count,
                allocator: plan.allocator.clone(),
            }),
            TermBuildPlanRecipe::Graph(graph) => {
                TermBuildPlanRecipe::Graph(graph.try_duplicate_for_recoverable_preparation()?)
            }
        };
        Ok(Self {
            recipe,
            _thread_bound: PhantomData,
        })
    }

    pub(super) fn prepare_with_root_binding<ResolveError>(
        self,
        resolve_atom: impl AtomResolver<Error = ResolveError>,
        root_binding: PreparedTermBuildRootBinding,
    ) -> Result<PreparedTermBuild, TermBuildPlanPreparationRejection<ResolveError>> {
        self.prepare_with_root_binding_recovering(resolve_atom, root_binding)
            .map_err(|(_plan, rejection)| rejection)
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unchanged move-only plan and source owners without another allocation"
    )]
    fn prepare_with_root_binding_recovering<ResolveError>(
        self,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
        root_binding: PreparedTermBuildRootBinding,
    ) -> Result<PreparedTermBuild, (Self, TermBuildPlanPreparationRejection<ResolveError>)> {
        let mut resolve_error = None;
        let result = {
            let mut erased = |atom: Atom| {
                resolve_atom.resolve(atom).map_err(|err| {
                    resolve_error = Some(err);
                })
            };
            self.prepare_with_root_binding_erased(&mut erased, root_binding)
        };
        result.map_err(|(plan, rejection)| {
            (
                plan,
                Self::map_erased_plan_rejection(rejection, &mut resolve_error),
            )
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection returns the unchanged move-only plan and source owners without another allocation"
    )]
    fn prepare_with_root_binding_erased(
        self,
        resolve_atom: &mut dyn FnMut(Atom) -> Result<AtomIndex, ()>,
        root_binding: PreparedTermBuildRootBinding,
    ) -> Result<PreparedTermBuild, (Self, TermBuildPlanPreparationRejection<()>)> {
        match self.recipe {
            TermBuildPlanRecipe::Graph(graph) => graph
                .prepare_with_root_binding_recovering(&mut *resolve_atom, root_binding)
                .map_err(|(graph, rejection)| {
                    (
                        Self {
                            recipe: TermBuildPlanRecipe::Graph(graph),
                            _thread_bound: PhantomData,
                        },
                        rejection,
                    )
                }),
            TermBuildPlanRecipe::Leaf(plan) => {
                let resolved = (|| {
                    if plan.local_root_count != root_binding.len() {
                        return Err(TermBuildPlanPreparationRejection::RootMapArity {
                            expected: plan.local_root_count,
                            observed: root_binding.len(),
                        });
                    }
                    plan.leaf.resolve_scalar(&mut *resolve_atom)
                })();
                let inline = match resolved {
                    Ok(inline) => inline,
                    Err(rejection) => {
                        return Err((
                            Self {
                                recipe: TermBuildPlanRecipe::Leaf(plan),
                                _thread_bound: PhantomData,
                            },
                            rejection,
                        ));
                    }
                };
                let allocation_words = plan
                    .leaf
                    .allocation_words()
                    .expect("sealed leaf retains checked allocation words");
                let value = match (inline, plan.leaf) {
                    (Some(word), _) => PreparedTermBuildLeafValue::Inline(word),
                    (None, TermBuildLeaf::Cold(leaf)) => PreparedTermBuildLeafValue::Cold(leaf),
                    _ => unreachable!("a sealed scalar resolves to its inline value"),
                };
                Ok(PreparedTermBuild {
                    recipe: PreparedTermBuildRecipe::Leaf(PreparedTermBuildLeaf {
                        value,
                        allocation_words,
                        message_purpose: TermBuildMessagePurpose::Ordinary,
                    }),
                    _thread_bound: PhantomData,
                })
            }
        }
    }
}

impl GraphTermBuildPlan {
    pub fn complete_heap_words(&self) -> Option<usize> {
        self.nodes
            .iter()
            .all(|node| {
                matches!(
                    node,
                    TermBuildNode::Cons { .. } | TermBuildNode::BigInt { .. }
                )
            })
            .then_some(self.allocation_words)
    }
    pub fn can_forward_single_fragment_role(
        &self,
        lease: &SchedulerTermLease,
        owned: &[OwnedTerm],
    ) -> bool {
        if self.cohort_outputs.is_some()
            || self.local_root_count != 1
            || owned.len() != 1
            || self.values.len() != 1
            || self.root != 0
            || !matches!(self.values[0], TermBuildValue::ExistingRoot(0))
            || !self.nodes.is_empty()
            || !self.node_placements.is_empty()
            || !self.direct_starts.is_empty()
            || self.direct_words != 0
            || self.allocation_words != 0
            || self.cold_descriptors != 0
            || self.young_binary_words != 0
            || lease.validate_region_set_detach_open().is_err()
        {
            return false;
        }
        owned[0]
            .storage
            .fragment_root()
            .is_some_and(|root| lease.belongs_to_vm(root.vm()) && root.resolve().is_ok())
    }
    pub(super) fn has_rootless_scalar_shape(&self) -> bool {
        !(self.cohort_outputs.is_some()
            || self.local_root_count != 0
            || !self.nodes.is_empty()
            || self.direct_words != 0
            || self.allocation_words != 0
            || self.cold_descriptors != 0
            || self.young_binary_words != 0
            || self.values.len() != 1
            || self.root != 0)
    }
    pub fn prepare_rootless_scalar<ResolveError>(
        &self,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<Option<ExecutionWord>, TermBuildPlanPreparationRejection<ResolveError>> {
        if !self.has_rootless_scalar_shape() {
            return Ok(None);
        }
        let word = match &self.values[0] {
            TermBuildValue::Small(value) => ExecutionWord::small(*value)
                .map_err(TermBuildPlanPreparationRejection::ImmediateWord)?,
            TermBuildValue::Atom(atom) => {
                let resolved = resolve_atom
                    .resolve(atom.clone())
                    .map_err(TermBuildPlanPreparationRejection::AtomResolution)?;
                if resolved.atom() != atom || resolved.generation() != 0 || resolved.reserved() != 0
                {
                    return Err(TermBuildPlanPreparationRejection::AtomIdentity);
                }
                ExecutionWord::atom(resolved.index())
                    .map_err(TermBuildPlanPreparationRejection::ImmediateWord)?
            }
            TermBuildValue::EmptyTuple => ExecutionWord::empty_tuple(),
            TermBuildValue::Nil => ExecutionWord::nil(),
            TermBuildValue::ExistingRoot(_) | TermBuildValue::Node(_) => return Ok(None),
        };
        Ok(Some(word))
    }
    pub fn prepare_incoming_message_copy(
        &self,
        owned: &[OwnedTerm],
    ) -> Result<(PreparedTermBuildPlan, Vec<OwnedTerm>), RegionSetTermBuildRejection> {
        use RegionSetTermBuildRejection as Failure;
        if owned.len() != self.local_root_count || self.cohort_outputs.is_some() {
            return Err(Failure::InvalidBuiltTerm);
        }
        #[derive(Clone, Copy)]
        struct Extent {
            values: usize,
            nodes: usize,
            roles: usize,
        }
        impl Extent {
            fn add(self, other: Self) -> Result<Self, RegionSetTermBuildRejection> {
                let add = |left: usize, right: usize| {
                    left.checked_add(right)
                        .filter(|count| {
                            u64::try_from(*count).is_ok_and(|count| count <= MAX_PROCESS_HEAP_WORDS)
                        })
                        .ok_or(RegionSetTermBuildRejection::Capacity)
                };
                Ok(Self {
                    values: add(self.values, other.values)?,
                    nodes: add(self.nodes, other.nodes)?,
                    roles: add(self.roles, other.roles)?,
                })
            }
        }
        let mut extents = Vec::<Extent>::new();
        extents
            .try_reserve_exact(self.values.len())
            .map_err(|_| Failure::Allocation)?;
        for (index, value) in self.values.iter().enumerate() {
            let mut extent = Extent {
                values: 1,
                nodes: 0,
                roles: usize::from(matches!(value, TermBuildValue::ExistingRoot(_))),
            };
            if let TermBuildValue::Node(node) = value {
                extent.nodes = 1;
                let node = self.nodes.get(*node).ok_or(Failure::InvalidBuiltTerm)?;
                for child in 0..node.selected_census_child_count()? {
                    if let Some(child) = node.selected_census_child(child) {
                        if child >= index {
                            return Err(Failure::InvalidBuiltTerm);
                        }
                        extent =
                            extent.add(*extents.get(child).ok_or(Failure::InvalidBuiltTerm)?)?;
                    }
                }
            }
            extents.push(extent);
        }
        let extent = *extents.get(self.root).ok_or(Failure::InvalidBuiltTerm)?;
        let mut builder = GraphTermBuilder::new(extent.roles);
        builder
            .values
            .try_reserve_exact(extent.values)
            .map_err(|_| Failure::Allocation)?;
        builder
            .nodes
            .try_reserve_exact(extent.nodes)
            .map_err(|_| Failure::Allocation)?;
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(extent.roles)
            .map_err(|_| Failure::Allocation)?;
        let mut work = Vec::new();
        work.try_reserve_exact(
            extent
                .values
                .checked_add(extent.nodes)
                .ok_or(Failure::Capacity)?,
        )
        .map_err(|_| Failure::Allocation)?;
        let mut results = Vec::new();
        results
            .try_reserve_exact(extent.values)
            .map_err(|_| Failure::Allocation)?;
        work.push((self.root, false));
        while let Some((value, exit)) = work.pop() {
            let original = self.values.get(value).ok_or(Failure::InvalidBuiltTerm)?;
            let staged = match original {
                TermBuildValue::Node(node) => {
                    let original = self.nodes.get(*node).ok_or(Failure::InvalidBuiltTerm)?;
                    let children = original.selected_census_child_count()?;
                    if !exit {
                        work.push((value, true));
                        for child in (0..children).rev() {
                            if let Some(child) = original.selected_census_child(child) {
                                work.push((child, false));
                            }
                        }
                        continue;
                    }
                    let count = (0..children)
                        .filter(|child| original.selected_census_child(*child).is_some())
                        .count();
                    let first = results
                        .len()
                        .checked_sub(count)
                        .ok_or(Failure::InvalidBuiltTerm)?;
                    let mut mapped = results[first..].iter().copied();
                    let mut node = duplicate_node(original).map_err(|_| Failure::Allocation)?;
                    node.remap_message_children(|_| {
                        mapped.next().ok_or(Failure::InvalidBuiltTerm)
                    })?;
                    if mapped.next().is_some() {
                        return Err(Failure::InvalidBuiltTerm);
                    }
                    results.truncate(first);
                    let index = builder.nodes.len();
                    builder.nodes.push(node);
                    TermBuildValue::Node(index)
                }
                TermBuildValue::ExistingRoot(role) => {
                    let original = owned.get(*role).ok_or(Failure::InvalidBuiltTerm)?;
                    let index = roles.len();
                    roles.push(original.clone());
                    TermBuildValue::ExistingRoot(index)
                }
                TermBuildValue::Small(value) => TermBuildValue::Small(*value),
                TermBuildValue::Atom(atom) => TermBuildValue::Atom(atom.clone()),
                TermBuildValue::EmptyTuple => TermBuildValue::EmptyTuple,
                TermBuildValue::Nil => TermBuildValue::Nil,
            };
            let index = builder.values.len();
            builder.values.push(staged);
            results.push(index);
        }
        if results.len() != 1
            || builder.values.len() != extent.values
            || builder.nodes.len() != extent.nodes
            || roles.len() != extent.roles
        {
            return Err(Failure::InvalidBuiltTerm);
        }
        builder.root = results.pop();
        Ok((builder.prepare()?, roles))
    }
    pub(super) fn try_duplicate_for_recoverable_preparation(&self) -> Result<Self, ()> {
        let mut values = BuildVec::new_in(self.values.allocator().clone());
        values
            .try_reserve_exact(self.values.len())
            .map_err(|_| ())?;
        if !has_exact_build_capacity(&values, self.values.len()) {
            return Err(());
        }
        for value in &self.values {
            values.push(match value {
                TermBuildValue::ExistingRoot(ordinal) => TermBuildValue::ExistingRoot(*ordinal),
                TermBuildValue::Small(value) => TermBuildValue::Small(*value),
                TermBuildValue::Atom(atom) => TermBuildValue::Atom(atom.clone()),
                TermBuildValue::EmptyTuple => TermBuildValue::EmptyTuple,
                TermBuildValue::Nil => TermBuildValue::Nil,
                TermBuildValue::Node(ordinal) => TermBuildValue::Node(*ordinal),
            });
        }

        let mut nodes = BuildVec::new_in(self.nodes.allocator().clone());
        nodes.try_reserve_exact(self.nodes.len()).map_err(|_| ())?;
        if !has_exact_build_capacity(&nodes, self.nodes.len()) {
            return Err(());
        }
        for node in &self.nodes {
            nodes.push(duplicate_node(node)?);
        }

        let cohort_outputs = self
            .cohort_outputs
            .as_ref()
            .map(|outputs| {
                Ok::<_, ()>(PreparedTermBuildCohortOutputs {
                    values: exact_copy_control_box(&outputs.values)?,
                })
            })
            .transpose()?;
        Ok(Self {
            cohort_outputs,
            values,
            nodes,
            root: self.root,
            local_root_count: self.local_root_count,
            node_placements: exact_copy_control_box(&self.node_placements)?,
            direct_starts: exact_copy_control_box(&self.direct_starts)?,
            direct_words: self.direct_words,
            allocation_words: self.allocation_words,
            cold_descriptors: self.cold_descriptors,
            young_binary_words: self.young_binary_words,
        })
    }
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the exact graph and move-only payloads without a failure allocation"
    )]
    fn prepare_with_root_binding_recovering<ResolveError>(
        self,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
        root_binding: PreparedTermBuildRootBinding,
    ) -> Result<PreparedTermBuild, (Self, TermBuildPlanPreparationRejection<ResolveError>)> {
        if self.local_root_count != root_binding.len() {
            let expected = self.local_root_count;
            return Err((
                self,
                TermBuildPlanPreparationRejection::RootMapArity {
                    expected,
                    observed: root_binding.len(),
                },
            ));
        }

        let value_count = self.values.len();
        let mut values = BuildVec::new_in(capture_allocator());
        if values.try_reserve_exact(value_count).is_err() {
            return Err((self, TermBuildPlanPreparationRejection::Allocation));
        }
        if !has_exact_build_capacity(&values, value_count) {
            return Err((self, TermBuildPlanPreparationRejection::Allocation));
        }
        let prepared_values = (|| {
            for value in &self.values {
                let value = match value {
                    TermBuildValue::ExistingRoot(local) => root_binding.resolve(*local).ok_or(
                        TermBuildPlanPreparationRejection::RootMapArity {
                            expected: self.local_root_count,
                            observed: root_binding.len(),
                        },
                    )?,
                    TermBuildValue::Small(value) => {
                        let word = ExecutionWord::small(*value)
                            .map_err(TermBuildPlanPreparationRejection::ImmediateWord)?;
                        PreparedTermBuildValue::Inline(word)
                    }
                    TermBuildValue::Atom(atom) => {
                        let resolved = resolve_atom
                            .resolve(atom.clone())
                            .map_err(TermBuildPlanPreparationRejection::AtomResolution)?;
                        if resolved.atom() != atom
                            || resolved.generation() != 0
                            || resolved.reserved() != 0
                        {
                            return Err(TermBuildPlanPreparationRejection::AtomIdentity);
                        }
                        let word = ExecutionWord::atom(resolved.index())
                            .map_err(TermBuildPlanPreparationRejection::ImmediateWord)?;
                        PreparedTermBuildValue::Inline(word)
                    }
                    TermBuildValue::EmptyTuple => {
                        PreparedTermBuildValue::Inline(ExecutionWord::empty_tuple())
                    }
                    TermBuildValue::Nil => PreparedTermBuildValue::Inline(ExecutionWord::nil()),
                    TermBuildValue::Node(node) => PreparedTermBuildValue::Node(*node),
                };
                values.push(value);
            }
            finish_exact_build_box(values, value_count)
                .map_err(|_| TermBuildPlanPreparationRejection::Allocation)
        })();
        let values = match prepared_values {
            Ok(values) => values,
            Err(rejection) => return Err((self, rejection)),
        };
        let mut cohort_words = None;
        if let Some(outputs) = &self.cohort_outputs {
            let mut words = Vec::new();
            if words.try_reserve_exact(outputs.values.len()).is_err()
                || !has_exact_capacity(&words, outputs.values.len())
            {
                return Err((self, TermBuildPlanPreparationRejection::Allocation));
            }
            words.resize(outputs.values.len(), ExecutionWord::nil());
            cohort_words = match finish_exact_box(words, outputs.values.len()) {
                Ok(words) => Some(words),
                Err(_) => return Err((self, TermBuildPlanPreparationRejection::Allocation)),
            };
        }
        let Self {
            values: _,
            cohort_outputs,
            mut nodes,
            root,
            local_root_count: _,
            node_placements,
            direct_starts,
            direct_words,
            allocation_words,
            cold_descriptors,
            young_binary_words,
        } = self;
        // All shape and storage admission precedes this in-place finalization.
        // Generated definitions keep ordinary tuple nodes; only their payload
        // order changes once the destination VM's atom indices are known.
        for record in 0..nodes.len() {
            let (definition, mut rows) = match &mut nodes[record] {
                TermBuildNode::NativeRecord {
                    definition,
                    definition_fields,
                    ..
                } => {
                    let Some(rows) = definition_fields.take() else {
                        continue;
                    };
                    (*definition, rows)
                }
                _ => continue,
            };
            if rows.is_empty() {
                continue;
            }
            rows.sort_unstable_by_key(|row| match values[row.name] {
                PreparedTermBuildValue::Inline(word) => (word.raw(), row.original),
                _ => unreachable!("record field atoms resolve to inline atom words"),
            });
            if let PreparedTermBuildValue::Node(definition) = values[definition] {
                let TermBuildNode::Tuple { fields } = &mut nodes[definition] else {
                    unreachable!("a generated definition remains a tuple");
                };
                let order = fields[0];
                for (key, row) in fields[5..].iter_mut().zip(rows.iter()) {
                    *key = row.name;
                }
                let PreparedTermBuildValue::Node(order) = values[order] else {
                    unreachable!("a generated definition retains its order tuple");
                };
                let TermBuildNode::Tuple { fields } = &mut nodes[order] else {
                    unreachable!("a generated field order remains a tuple");
                };
                if let Some(base) = fields.first().copied() {
                    for (sorted, row) in rows.iter().enumerate() {
                        fields[row.original] = base + sorted;
                    }
                }
            }
            let TermBuildNode::NativeRecord {
                fields,
                field_names,
                ..
            } = &mut nodes[record]
            else {
                unreachable!("the selected record retains its node kind");
            };
            for ((field, name), row) in fields
                .iter_mut()
                .zip(field_names.iter_mut())
                .zip(rows.iter())
            {
                *field = row.value;
                *name = row.name;
            }
        }
        Ok(PreparedTermBuild {
            recipe: PreparedTermBuildRecipe::Graph(PreparedGraphTermBuild {
                cohort_outputs: cohort_outputs.map(|outputs| {
                    PreparedTermBuildCohortOutputScratch {
                        values: outputs.values,
                        words: cohort_words,
                    }
                }),
                values,
                nodes,
                root,
                node_placements,
                direct_starts,
                direct_words,
                allocation_words,
                cold_descriptors,
                young_binary_words,
                message_purpose: TermBuildMessagePurpose::Ordinary,
                active_writable_alias: None,
            }),
            _thread_bound: PhantomData,
        })
    }
}

impl PreparedTermBuildRootBinding {
    fn len(&self) -> usize {
        match self {
            Self::ExistingScratch(ordinals) => ordinals.len(),
            Self::ExistingRange(ordinals) => ordinals.len(),
            Self::ImportedRoles(count) => *count,
            Self::ExistingThenImported { ordinals, imported } => {
                ordinals.len().saturating_add(*imported)
            }
        }
    }

    fn resolve(&self, local: usize) -> Option<PreparedTermBuildValue> {
        match self {
            Self::ExistingScratch(ordinals) => ordinals
                .get(local)
                .copied()
                .map(PreparedTermBuildValue::ExistingRoot),
            Self::ExistingRange(ordinals) if local < ordinals.len() => ordinals
                .start
                .checked_add(local)
                .map(PreparedTermBuildValue::ExistingRoot),
            Self::ExistingRange(_) => None,
            Self::ImportedRoles(count) if local < *count => {
                Some(PreparedTermBuildValue::ImportedRole(local))
            }
            Self::ImportedRoles(_) => None,
            Self::ExistingThenImported { ordinals, imported } => ordinals
                .get(local)
                .copied()
                .map(PreparedTermBuildValue::ExistingRoot)
                .or_else(|| {
                    local
                        .checked_sub(ordinals.len())
                        .filter(|local| *local < *imported)
                        .map(PreparedTermBuildValue::ImportedRole)
                }),
        }
    }
}

impl PreparedModuleLiteralTermBuild {
    /// Retire all retained literal sources under their existing containment.
    #[doc(hidden)]
    pub fn retire_contained(self) -> bool {
        let mut incident = false;
        for source in self.imported.shared.into_vec() {
            incident |= source.retire_contained();
        }
        incident
    }

    /// Rebind a retained local record recipe after exact complete-root admission.
    ///
    /// Every mapping and original word is checked before any plan index changes.
    ///
    /// # Errors
    /// Returns an invalid-build refusal if a mapping, source word, or plan index differs.
    #[doc(hidden)]
    pub fn rebind_record_roots(
        &mut self,
        local: &[ExecutionWord],
        complete: &[ExecutionWord],
        map: TermBuildRootMap,
    ) -> Result<(), RegionSetTermBuildRejection> {
        let ordinals = map.complete_inventory_ordinals;
        let PreparedTermBuildRecipe::Graph(graph) = &mut self.imported.plan.recipe else {
            return if ordinals.len() == local.len()
                && ordinals
                    .iter()
                    .zip(local)
                    .all(|(ordinal, word)| complete.get(*ordinal) == Some(word))
            {
                Ok(())
            } else {
                Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
            };
        };
        if ordinals.len() != local.len()
            || ordinals
                .iter()
                .zip(local)
                .any(|(ordinal, word)| complete.get(*ordinal) != Some(word))
            || graph.values.iter().any(|value| {
                matches!(value,
                PreparedTermBuildValue::ExistingRoot(index) if *index >= ordinals.len())
            })
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        for value in graph.values.iter_mut() {
            if let PreparedTermBuildValue::ExistingRoot(index) = value {
                *index = ordinals[*index];
            }
        }
        Ok(())
    }

    pub(super) fn into_imported(self) -> PreparedImportedTermBuild {
        self.imported
    }
}

impl PreparedOwnedTermTermBuild {
    /// Bind imported roles and their enclosing build to the original arrival.
    #[doc(hidden)]
    pub fn with_incoming_message_allocation(
        mut self,
        allocation: Option<RegionSetIncomingMessageAllocation>,
    ) -> Self {
        self.imported.plan = self
            .imported
            .plan
            .with_incoming_message_allocation(allocation);
        self
    }

    pub(super) fn into_imported(self) -> PreparedImportedTermBuild {
        self.imported
    }
}

impl RecoverablePreparedOwnedTermTermBuild {
    /// Consume into the destination preparation and exact retry recipe.
    pub fn into_parts(
        self,
    ) -> (
        PreparedOwnedTermTermBuild,
        Vec<OwnedTerm>,
        PreparedTermBuildPlan,
    ) {
        (self.prepared, self.owned, self.plan)
    }
}

fn prepare_module_literal_term_build_roles(
    roles: Box<[PreparedModuleLiteralValueBatchRole]>,
) -> Result<Box<[PreparedImportedTermBuildRole]>, ()> {
    let role_count = roles.len();
    let mut imported = Vec::new();
    imported.try_reserve_exact(role_count).map_err(|_| ())?;
    if !has_exact_capacity(&imported, role_count) {
        return Err(());
    }
    imported.extend(roles.into_vec().into_iter().map(|role| match role {
        PreparedModuleLiteralValueBatchRole::Inline(ActivatedModuleLiteralInline::Small(value)) => {
            PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Small(value))
        }
        PreparedModuleLiteralValueBatchRole::Inline(ActivatedModuleLiteralInline::Atom(atom)) => {
            PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Atom(atom))
        }
        PreparedModuleLiteralValueBatchRole::Inline(ActivatedModuleLiteralInline::EmptyTuple) => {
            PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::EmptyTuple)
        }
        PreparedModuleLiteralValueBatchRole::Inline(ActivatedModuleLiteralInline::Nil) => {
            PreparedImportedTermBuildRole::Inline(DetachedInlineTerm::Nil)
        }
        PreparedModuleLiteralValueBatchRole::SharedRoot { source, root } => {
            PreparedImportedTermBuildRole::SharedRoot { source, root }
        }
    }));
    finish_exact_box(imported, role_count).map_err(|_| ())
}

fn prepare_owned_term_build_roles(
    roles: Box<[PreparedOwnedTermImportRole]>,
) -> Result<Box<[PreparedImportedTermBuildRole]>, ()> {
    let role_count = roles.len();
    let mut imported = Vec::new();
    imported.try_reserve_exact(role_count).map_err(|_| ())?;
    if !has_exact_capacity(&imported, role_count) {
        return Err(());
    }
    imported.extend(roles.into_vec().into_iter().map(|role| match role {
        PreparedOwnedTermImportRole::Inline(inline) => {
            PreparedImportedTermBuildRole::Inline(inline)
        }
        PreparedOwnedTermImportRole::SharedRoot { source, root } => {
            PreparedImportedTermBuildRole::SharedRoot { source, root }
        }
    }));
    finish_exact_box(imported, role_count).map_err(|_| ())
}

fn prepare_module_literal_term_build_sources(
    shared: Box<[PreparedSharedModuleLiteralImport]>,
) -> Result<Box<[PreparedImportedTermBuildSource]>, ()> {
    prepare_imported_term_build_sources(
        shared.into_vec(),
        PreparedImportedTermBuildSource::ModuleLiteral,
    )
}

fn prepare_owned_term_build_sources(
    shared: Box<[PreparedSharedOwnedTermImport]>,
) -> Result<Box<[PreparedImportedTermBuildSource]>, ()> {
    prepare_imported_term_build_sources(
        shared.into_vec(),
        PreparedImportedTermBuildSource::OwnedTerm,
    )
}

fn prepare_imported_term_build_sources<Source>(
    shared: Vec<Source>,
    wrap: impl FnMut(Source) -> PreparedImportedTermBuildSource,
) -> Result<Box<[PreparedImportedTermBuildSource]>, ()> {
    let source_count = shared.len();
    let mut imported = Vec::new();
    imported.try_reserve_exact(source_count).map_err(|_| ())?;
    if !has_exact_capacity(&imported, source_count) {
        return Err(());
    }
    imported.extend(shared.into_iter().map(wrap));
    finish_exact_box(imported, source_count).map_err(|_| ())
}

// Resolve the original pair roles once, then let the existing direct HAMT
// writer emit the exact route prepared before layout and capacity admission.
#[allow(
    clippy::too_many_arguments,
    reason = "the map writer retains its exact source roles and destination"
)]
pub(super) fn prepare_term_build_hamt_words(
    source: &LiveB5Source<'_>,
    destination: &RegionSetCore,
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_roots: &[ExecutionWord],
    children: &[usize],
    route: &map_allocation::DirectHamtRouteLayout,
    first_direct_index: usize,
    first_descriptor_index: usize,
    head_offset: usize,
    work: &mut B5RelocationWork,
) -> Result<map_allocation::DirectHamtBuild, RegionSetTermBuildRejection> {
    if !children.len().is_multiple_of(2) || children.len() / 2 <= PERSISTENT_FLAT_MAP_LIMIT {
        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
    }
    let offset = head_offset
        .checked_sub(route.head_offset())
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
    let start = first_direct_index
        .checked_add(offset)
        .ok_or(RegionSetTermBuildRejection::Capacity)?;
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(children.len() / 2)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for fields in children.as_chunks::<2>().0 {
        let mut resolve = |value| {
            resolve_term_build_value(
                plan,
                existing_roots,
                imported_roots,
                value,
                source,
                destination,
                first_direct_index,
                first_descriptor_index,
                RelocationWordLocation::Root(existing_roots.len()),
                work,
            )
        };
        entries.push(DirectHamtBuildEntry {
            // Routing is complete. The shared word writer reads this plan's
            // actual leaf ordinals and never hashes a destination placeholder.
            hash: MapKeyHash64::from_raw(0),
            key: resolve(fields[0])?,
            value: resolve(fields[1])?,
        });
    }
    build_direct_hamt(destination, start, &entries, route)
        .map_err(map_term_build_relocation_rejection)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the map writer retains its exact source roles and destination"
)]
pub(super) fn initialize_term_build_hamt_map(
    draft: &mut B5Draft,
    source: &LiveB5Source<'_>,
    plan: &PreparedGraphTermBuild,
    existing_roots: &[ExecutionWord],
    imported_roots: &[ExecutionWord],
    children: &[usize],
    route: &map_allocation::DirectHamtRouteLayout,
    first_direct_index: usize,
    first_descriptor_index: usize,
    head_offset: usize,
    faults: &RelocationFaultSelector,
    work: &mut B5RelocationWork,
) -> Result<(), RegionSetTermBuildRejection> {
    let build = prepare_term_build_hamt_words(
        source,
        draft.core(),
        plan,
        existing_roots,
        imported_roots,
        children,
        route,
        first_direct_index,
        first_descriptor_index,
        head_offset,
        work,
    )?;
    let start = first_direct_index + head_offset - route.head_offset();
    for (offset, word) in build.words.into_iter().enumerate() {
        write_relocated_direct_word(draft, DirectSpace::Young, start + offset, word, faults)
            .map_err(map_term_build_relocation_rejection)?;
    }
    Ok(())
}

impl PreparedGraphTermBuild {
    pub(super) fn direct_message_copy_words(&self) -> Option<usize> {
        self.nodes
            .iter()
            .all(|node| {
                matches!(
                    node,
                    TermBuildNode::Cons { .. }
                        | TermBuildNode::Tuple { .. }
                        | TermBuildNode::BigInt { .. }
                        | TermBuildNode::Float { .. }
                        | TermBuildNode::Ref { .. }
                        | TermBuildNode::Port { .. }
                        | TermBuildNode::Pid { .. }
                )
            })
            .then_some(self.allocation_words)
    }
}
