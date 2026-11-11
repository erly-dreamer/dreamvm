//! Term builds, term tails, writable appends and cons and tuple loans.

#![forbid(unsafe_code)]

use super::*;

// Cold leaves share this source preparation whether the semantic recipe is a
// single value or part of a graph. Guarded originals remain in the recipe.
fn prepare_cold_leaf_input(
    node: &TermBuildNode,
) -> Result<ResidentDescriptorInput, RegionSetTermBuildRejection> {
    match node {
        TermBuildNode::Pid { identity } => {
            Ok(ResidentDescriptorInput::Pid(ResidentPidDescriptor {
                identity: identity.clone(),
            }))
        }
        TermBuildNode::Ref { identity } => {
            Ok(ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                identity: identity.clone(),
            }))
        }
        TermBuildNode::Port { identity } => {
            Ok(ResidentDescriptorInput::Port(ResidentPortDescriptor {
                identity: identity.clone(),
            }))
        }
        TermBuildNode::Float { bits } => Ok(ResidentDescriptorInput::Float(
            ResidentFloatDescriptor::new(f64::from_bits(*bits))
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )),
        TermBuildNode::Resource { descriptor } => {
            let resource = descriptor
                .as_ref()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            Ok(ResidentDescriptorInput::Resource(
                ContainedResourceDescriptor::new(resource.get().resource.clone()),
            ))
        }
        _ => Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
    }
}

impl RegionSetOwner {
    // A compact source still enters the canonical tail publication. Keep the
    // original node guarded until every fallible qualification has completed.
    fn try_install_cold_leaf_tail(
        &mut self,
        lease: &SchedulerTermLease,
        node: &mut TermBuildNode,
        allocation_words: usize,
        purpose: TermBuildMessagePurpose,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<Option<RegionSetTermBuildCommit>, RegionSetTermBuildRejection> {
        self.root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        let magic_credit = match node {
            TermBuildNode::MagicRef {
                descriptor: Some(magic),
            } => magic.get().policy_credited_words(),
            _ => 0,
        };
        let replacement_young_binary_words = binary_base
            .young_binary_words
            .checked_add(magic_credit)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let (
            descriptor,
            cold_end,
            publication,
            slot_plan,
            slot,
            placement,
            fragment_span,
            mut record,
            exported_root,
        ) = {
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_term_build_relocation_rejection)?;
            validate_term_build_identities(&source, core::slice::from_ref(node))?;
            if !collection::direct_tail_fits(source.descriptor, source.descriptor.young_len) {
                return Ok(None);
            }
            let Some(cold_slots) =
                prepare_cold_slot_append(&source, 1).map_err(map_term_build_build_rejection)?
            else {
                return Ok(None);
            };
            retain_term_build_identities(&source, lease, core::slice::from_mut(node))?;
            let index = cold_slots.indices[0];
            let generation = source
                .core
                .cold
                .get(index)
                .map_or(DescriptorSlotGeneration::INITIAL, |slot| slot.generation);
            let placement = match purpose {
                TermBuildMessagePurpose::Ordinary => HeapObjectPlacement::Heap,
                TermBuildMessagePurpose::Incoming(None) => HeapObjectPlacement::Fragment,
                TermBuildMessagePurpose::Incoming(Some(allocation)) => {
                    let words = matches!(
                        node,
                        TermBuildNode::Pid { .. }
                            | TermBuildNode::Ref { .. }
                            | TermBuildNode::Port { .. }
                            | TermBuildNode::Float { .. }
                            | TermBuildNode::BigInt { .. }
                    )
                    .then_some(allocation_words);
                    allocation.placement(words)
                }
            };
            let span = if placement == HeapObjectPlacement::Fragment {
                let mut loci = BuildVec::new_in(capture_allocator());
                loci.try_reserve_exact(1)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                if !has_exact_build_capacity(&loci, 1) {
                    return Err(RegionSetTermBuildRejection::Allocation);
                }
                loci.push((index, generation));
                let loci = finish_exact_build_box(loci, 1)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                Some(RegionSetLiteralAreaFragmentSpan::from_committed_tail(
                    source.marker().generation(),
                    source.core.layout_generation,
                    source.descriptor.young_len,
                    source.descriptor.young_len,
                    loci,
                )?)
            } else {
                None
            };
            let kind = match node {
                TermBuildNode::Pid { .. } => DescriptorRecordKind::ResidentPid,
                TermBuildNode::Ref { .. } => DescriptorRecordKind::ResidentRef,
                TermBuildNode::Port { .. } => DescriptorRecordKind::ResidentPort,
                TermBuildNode::Float { .. } => DescriptorRecordKind::ResidentFloat,
                TermBuildNode::BigInt { limbs, .. } if matches!(limbs.last(), Some(limb) if *limb != 0) => {
                    DescriptorRecordKind::ResidentBigInt
                }
                TermBuildNode::BigInt { .. } => return Err(RegionSetTermBuildRejection::Capacity),
                TermBuildNode::Resource { .. } => DescriptorRecordKind::ResidentResource,
                TermBuildNode::MagicRef {
                    descriptor: Some(magic),
                } => {
                    magic
                        .get()
                        .validate_marker(source.marker())
                        .map_err(|_| RegionSetTermBuildRejection::RefIdentity)?;
                    DescriptorRecordKind::ResidentMagicRef
                }
                _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
            };
            let record = match node {
                TermBuildNode::BigInt { .. } => None,
                TermBuildNode::MagicRef { .. } => Some(ColdRecord::MagicRef(
                    ControlBox::try_new_in(
                        ContainedMagicRefDescriptor(None),
                        source.core.cold.allocator().clone(),
                    )
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                )),
                _ => Some(
                    ColdRecord::prepare(
                        prepare_cold_leaf_input(node)?,
                        source.core.cold.allocator(),
                    )
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                ),
            };
            let one_based = index
                .checked_add(1)
                .and_then(|index| u32::try_from(index).ok())
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let word = ExecutionWord::external(ExternalKind::Boxed, one_based, 0)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            (
                source.descriptor,
                cold_slots.cold_len,
                source.marker().pin_receipt(),
                DescriptorRecordPlan { kind, index },
                ColdDescriptorSlot {
                    generation,
                    age: HeapObjectAge::Fresh,
                    placement,
                },
                placement,
                span,
                record,
                word,
            )
        };
        // These payloads move only after all fallible source and destination
        // checks, including the magic-record allocation and Fragment span.
        match node {
            TermBuildNode::BigInt { sign, limbs } => {
                record = Some(ColdRecord::BigInt(ResidentBigIntDescriptor {
                    sign: *sign,
                    limbs: core::mem::take(limbs),
                }));
            }
            TermBuildNode::MagicRef { descriptor } => {
                let Some(ColdRecord::MagicRef(prepared)) = &mut record else {
                    unreachable!()
                };
                **prepared = descriptor
                    .take()
                    .expect("the admitted magic leaf retains its payload");
            }
            _ => {}
        }
        let mut records = [(
            slot_plan,
            record.map(PreparedTermBuildTailRecord::Resident),
            slot,
        )];
        self.commit_prepared_term_tail(PreparedTermBuildTail {
            placement,
            publication,
            descriptor,
            young_end: descriptor.young_len,
            cold_end,
            words: &[][..],
            starts: PreparedTermTailStarts::Borrowed(&[]),
            records: &mut records,
        });
        Ok(Some(RegionSetTermBuildCommit {
            cohort_outputs: None,
            rewritten_existing_roots: None,
            exported_root,
            constructed_objects: 1,
            constructed_words: 0,
            allocation_words,
            fragment_words: if placement == HeapObjectPlacement::Fragment {
                allocation_words
            } else {
                0
            },
            fragment_span,
            replacement_young_binary_words,
            replacement_old_binary_words: binary_base.old_binary_words,
            retirement_incident: false,
        }))
    }
    pub(super) fn visit_prepared_payload_refs(
        &self,
        root: ExecutionWord,
        first_tuple_child: bool,
        visit: &mut dyn FnMut([u32; 3]),
    ) -> Result<(), RegionSetTermBuildRejection> {
        let malformed = || RegionSetTermBuildRejection::OwnerStorageInvariant;
        let payload = if first_tuple_child {
            self.with_owner_term_ref_in(None, root, |term| {
                if term.tuple_arity()?.is_none_or(|arity| arity == 0) {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                let mut payload = ExecutionWord::nil();
                if !term.project_tuple_element_into(0, &mut payload)? {
                    return Err(RegionSetTermProjectionRejection::OwnerStorageMalformed);
                }
                Ok(payload)
            })
            .map_err(|_| malformed())?
            .map_err(|rejection| match rejection {
                RegionSetTermProjectionRejection::Allocation => {
                    RegionSetTermBuildRejection::Allocation
                }
                _ => malformed(),
            })?
        } else {
            root
        };
        self.with_owner_term_ref_in(None, payload, |term| term.visit_internal_refs(visit))
            .map_err(|_| malformed())?
            .map_err(|rejection| match rejection {
                RegionSetTermProjectionRejection::Allocation => {
                    RegionSetTermBuildRejection::Allocation
                }
                _ => malformed(),
            })
    }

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
        plan: PreparedTermBuild,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        self.install_prepared_term_build_inner(
            lease,
            existing_roots,
            binary_vheap_base,
            plan,
            None,
            None,
            false,
            None,
        )
    }

    /// Install an interrupted process's graph while lending its active Flat
    /// merge to this exact semantic-preserving publication.
    ///
    /// # Errors
    /// Rejects changed original roots or refused construction before publishing
    /// either the new owner or a refreshed merge proof.
    #[doc(hidden)]
    pub fn install_prepared_term_build_with_flat_merge_refresh(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        plan: PreparedTermBuild,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        self.install_prepared_term_build_inner(
            lease,
            existing_roots,
            binary_vheap_base,
            plan,
            None,
            None,
            false,
            flat_merge,
        )
    }

    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the original commit retains independent root, reservation, event and merge loans"
    )]
    pub fn install_prepared_message_term_build(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        plan: PreparedTermBuild,
        reserve_fragment_slot: &mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        self.install_prepared_term_build_inner(
            lease,
            existing_roots,
            binary_vheap_base,
            plan,
            Some(reserve_fragment_slot),
            ref_events,
            false,
            flat_merge,
        )
    }

    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the original commit retains independent root, reservation, event and merge loans"
    )]
    pub fn install_prepared_message_pair_term_build(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        plan: PreparedTermBuild,
        reserve_fragment_slot: &mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        self.install_prepared_term_build_inner(
            lease,
            existing_roots,
            binary_vheap_base,
            plan,
            Some(reserve_fragment_slot),
            ref_events,
            true,
            flat_merge,
        )
    }

    /// Visit the first value of an ordinary deferred-result aggregate before
    /// publishing the replacement owner. Earlier yielded nodes remain in
    /// their original heap allocation purpose and are reached from that value.
    #[doc(hidden)]
    pub fn install_prepared_tuple_payload_ref_term_build(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        plan: PreparedTermBuild,
        ref_events: &mut dyn FnMut([u32; 3]),
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        let purpose = match &plan.recipe {
            PreparedTermBuildRecipe::Leaf(leaf) => leaf.message_purpose,
            PreparedTermBuildRecipe::Graph(graph) => graph.message_purpose,
        };
        if purpose.is_message() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        self.install_prepared_term_build_inner(
            lease,
            existing_roots,
            binary_vheap_base,
            plan,
            None,
            Some(ref_events),
            true,
            flat_merge,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one term-build commit keeps original roots and independent reservation and observation hooks"
    )]
    fn install_prepared_term_build_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        plan: PreparedTermBuild,
        reserve_fragment_slot: Option<&mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
        first_tuple_child: bool,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        match plan.recipe {
            PreparedTermBuildRecipe::Graph(graph) => self.install_prepared_graph_term_build_inner(
                lease,
                existing_roots,
                binary_vheap_base,
                graph,
                reserve_fragment_slot,
                ref_events,
                first_tuple_child,
                flat_merge,
            ),
            PreparedTermBuildRecipe::Leaf(leaf) => self
                .install_prepared_leaf_term_build_preserving_roots(
                    lease,
                    existing_roots,
                    binary_vheap_base,
                    leaf,
                    reserve_fragment_slot,
                    ref_events,
                    first_tuple_child,
                    flat_merge,
                )
                .map(|(commit, _)| commit),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the canonical transaction retains independent root, reservation, observation and merge loans"
    )]
    pub(super) fn install_prepared_leaf_term_build_preserving_roots(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        base: RegionSetFragmentInstallVHeapBase,
        leaf: PreparedTermBuildLeaf,
        reserve_fragment_slot: Option<&mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>>,
        mut ref_events: Option<&mut dyn FnMut([u32; 3])>,
        first_tuple_child: bool,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<(RegionSetTermBuildCommit, Box<[ExecutionWord]>), RegionSetTermBuildRejection> {
        if reserve_fragment_slot.is_some() && !leaf.message_purpose.is_message() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        if let Some(refresh) = &flat_merge {
            refresh
                .validate(self, &identity, &existing_roots)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        }
        for (index, word) in existing_roots.iter().copied().enumerate() {
            self.shallow_validate_root_word(&identity, word)
                .map_err(|rejection| RegionSetTermBuildRejection::Root { index, rejection })?;
        }
        match leaf.value {
            PreparedTermBuildLeafValue::Inline(word) => {
                if let Some(visit) = ref_events.as_deref_mut() {
                    self.visit_prepared_payload_refs(word, first_tuple_child, visit)?;
                }
                if let Some(refresh) = flat_merge {
                    refresh.refresh(self, lease, &existing_roots);
                }
                Ok((
                    RegionSetTermBuildCommit {
                        cohort_outputs: None,
                        rewritten_existing_roots: None,
                        exported_root: word,
                        constructed_objects: 0,
                        constructed_words: 0,
                        allocation_words: 0,
                        fragment_words: 0,
                        fragment_span: None,
                        replacement_young_binary_words: base.young_binary_words,
                        replacement_old_binary_words: base.old_binary_words,
                        retirement_incident: false,
                    },
                    existing_roots,
                ))
            }
            PreparedTermBuildLeafValue::Cold(cold) => {
                let mut node = cold.into_node();
                if !leaf.message_purpose.is_message()
                    && ref_events.is_none()
                    && let Some(commit) = self.try_install_cold_leaf_tail(
                        lease,
                        &mut node,
                        leaf.allocation_words,
                        leaf.message_purpose,
                        base,
                    )?
                {
                    if let Some(refresh) = flat_merge {
                        refresh.refresh(self, lease, &existing_roots);
                    }
                    return Ok((commit, existing_roots));
                }
                self.install_cold_leaf_growing(
                    lease,
                    existing_roots,
                    node,
                    leaf.allocation_words,
                    leaf.message_purpose,
                    base,
                    reserve_fragment_slot,
                    ref_events,
                    first_tuple_child,
                    flat_merge,
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn install_cold_leaf_growing(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        mut node: TermBuildNode,
        allocation_words: usize,
        purpose: TermBuildMessagePurpose,
        base: RegionSetFragmentInstallVHeapBase,
        reserve_fragment_slot: Option<&mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>>,
        ref_events: Option<&mut dyn FnMut([u32; 3])>,
        first_tuple_child: bool,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<(RegionSetTermBuildCommit, Box<[ExecutionWord]>), RegionSetTermBuildRejection> {
        let magic_credit = match &node {
            TermBuildNode::MagicRef {
                descriptor: Some(magic),
            } => magic.get().policy_credited_words(),
            _ => 0,
        };
        let replacement_young_binary_words = base
            .young_binary_words
            .checked_add(magic_credit)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let (mut candidate, rewritten, exported_root, fragment_span, retirement, slot_index) = {
            let source = LiveB5Source::open(self).map_err(map_term_build_relocation_rejection)?;
            retain_term_build_identities(&source, lease, core::slice::from_mut(&mut node))?;
            let (kind, record) = match &node {
                TermBuildNode::BigInt { sign, limbs } => {
                    if !matches!(limbs.last(), Some(limb) if *limb != 0) {
                        return Err(RegionSetTermBuildRejection::Capacity);
                    }
                    let mut copied = Vec::new();
                    copied
                        .try_reserve_exact(limbs.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    if !has_exact_capacity(&copied, limbs.len()) {
                        return Err(RegionSetTermBuildRejection::Allocation);
                    }
                    copied.extend_from_slice(limbs);
                    (
                        DescriptorRecordKind::ResidentBigInt,
                        ResidentDescriptorInput::BigInt(ResidentBigIntDescriptor {
                            sign: *sign,
                            limbs: copied.into_boxed_slice(),
                        }),
                    )
                }
                TermBuildNode::MagicRef {
                    descriptor: Some(magic),
                } => {
                    magic
                        .get()
                        .validate_marker(source.marker())
                        .map_err(|_| RegionSetTermBuildRejection::RefIdentity)?;
                    (
                        DescriptorRecordKind::ResidentMagicRef,
                        ResidentDescriptorInput::MagicRef(ContainedMagicRefDescriptor::duplicate(
                            magic.get(),
                        )),
                    )
                }
                _ => {
                    let record = prepare_cold_leaf_input(&node)?;
                    (record.kind(), record)
                }
            };
            let placement = match purpose {
                TermBuildMessagePurpose::Ordinary => HeapObjectPlacement::Heap,
                TermBuildMessagePurpose::Incoming(None) => HeapObjectPlacement::Fragment,
                TermBuildMessagePurpose::Incoming(Some(allocation)) => {
                    let words = matches!(
                        node,
                        TermBuildNode::Pid { .. }
                            | TermBuildNode::Ref { .. }
                            | TermBuildNode::Port { .. }
                            | TermBuildNode::Float { .. }
                            | TermBuildNode::BigInt { .. }
                    )
                    .then_some(allocation_words);
                    allocation.placement(words)
                }
            };
            let cold_len = source
                .descriptor
                .cold_len
                .checked_add(1)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let descriptor = CanonicalDescriptor {
                cold_len,
                cold_capacity: Self::term_build_cold_capacity(source.descriptor, cold_len)?,
                ..source.descriptor
            };
            validate_canonical_descriptor_for_build(descriptor)
                .map_err(map_term_build_build_rejection)?;
            let mut record_kinds = Vec::new();
            record_kinds
                .try_reserve_exact(cold_len)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            if !has_exact_capacity(&record_kinds, cold_len) {
                return Err(RegionSetTermBuildRejection::Allocation);
            }
            record_kinds.extend(source.record_kinds());
            record_kinds.push(kind);
            let layout = B5LayoutPlan::prepare_descriptor(Some(descriptor), &record_kinds)
                .map_err(map_term_build_build_rejection)?;
            let faults = RelocationFaultSelector::default();
            let mut draft = begin_stopped_replacement(
                Some(lease),
                &source,
                Some(descriptor),
                layout,
                &faults,
                None,
                None,
            )
            .map_err(map_term_build_relocation_rejection)?;
            draft.new_object_placement = placement;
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
            .map_err(map_term_build_relocation_rejection)?;
            initialize_relocated_direct_space(
                &mut draft,
                &source,
                DirectSpace::Old,
                descriptor.old_capacity,
                &faults,
                &mut work,
                DirectRelocationTail::PreserveCapacity,
            )
            .map_err(map_term_build_relocation_rejection)?;
            let rewritten =
                rewrite_stopped_roots(&existing_roots, &source, draft.core(), &faults, &mut work)
                    .map_err(map_term_build_relocation_rejection)?;
            initialize_relocated_descriptors(&mut draft, &source, None, &faults, &mut work)
                .map_err(map_term_build_relocation_rejection)?;
            install_initial_term_build_descriptor(
                &mut draft,
                source.descriptor.cold_len,
                record,
                &faults,
            )?;
            for index in descriptor.young_len..descriptor.young_capacity {
                write_relocated_direct_word(
                    &mut draft,
                    DirectSpace::Young,
                    index,
                    ObjectStorageWord::uninitialized(),
                    &faults,
                )
                .map_err(map_term_build_relocation_rejection)?;
            }
            initialize_term_build_starts(
                &mut draft,
                &source,
                &[],
                descriptor.young_capacity,
                descriptor.young_len,
                &faults,
            )?;
            let slot =
                u32::try_from(cold_len).map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            let exported_root = ExecutionWord::external(ExternalKind::Boxed, slot, 0)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            draft
                .validate_before_publication(Some(descriptor))
                .map_err(map_term_build_build_rejection)?;
            let candidate = draft
                .publish()
                .map_err(map_term_build_relocation_rejection)?;
            let candidate_source =
                LiveB5Source::open(&candidate).map_err(map_term_build_relocation_rejection)?;
            let reachability =
                trace_b5_reachability(&candidate_source, core::slice::from_ref(&exported_root))
                    .map_err(map_term_build_relocation_rejection)?;
            if reachability.descriptors.get(source.descriptor.cold_len) != Some(&1) {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
            let fragment_span = if placement == HeapObjectPlacement::Fragment {
                let (slot, _, _) = candidate_source
                    .record_pointer(source.descriptor.cold_len)
                    .map_err(map_term_build_relocation_rejection)?;
                let mut loci = BuildVec::new_in(capture_allocator());
                loci.try_reserve_exact(1)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                if !has_exact_build_capacity(&loci, 1) {
                    return Err(RegionSetTermBuildRejection::Allocation);
                }
                loci.push((source.descriptor.cold_len, slot.generation));
                let loci = finish_exact_build_box(loci, 1)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                Some(RegionSetLiteralAreaFragmentSpan::from_committed_tail(
                    candidate_source.marker().generation(),
                    candidate_source.core.layout_generation,
                    source.descriptor.young_len,
                    candidate_source.descriptor.young_len,
                    loci,
                )?)
            } else {
                None
            };
            (
                candidate,
                rewritten,
                exported_root,
                fragment_span,
                source.retirement_plan(),
                source.descriptor.cold_len,
            )
        };
        if fragment_span.is_some()
            && let Some(reserve) = reserve_fragment_slot
        {
            reserve()?;
        }
        if let Some(visit) = ref_events {
            candidate.visit_prepared_payload_refs(exported_root, first_tuple_child, visit)?;
        }
        // The candidate was validated with equivalent guarded copies. Move
        // the originals only after its final fallible publication checks.
        let record = &mut candidate
            .core
            .as_deref_mut()
            .expect("the validated candidate retains its core")
            .cold[slot_index]
            .record;
        match (&mut node, record) {
            (TermBuildNode::BigInt { limbs, .. }, ColdRecord::BigInt(record)) => {
                record.limbs = core::mem::take(limbs);
            }
            (TermBuildNode::MagicRef { descriptor }, ColdRecord::MagicRef(record)) => {
                **record = descriptor
                    .take()
                    .expect("the admitted magic leaf retains its original payload");
            }
            (TermBuildNode::Resource { descriptor }, ColdRecord::Resource(record)) => {
                *record = descriptor
                    .take()
                    .expect("the admitted resource leaf retains its original payload");
            }
            _ => {}
        }
        let incident = self.commit_stopped_replacement(
            &mut candidate,
            retirement,
            "a validated leaf term build publishes one handle",
        );
        if let Some(refresh) = flat_merge {
            refresh.refresh(self, lease, &rewritten);
        }
        Ok((
            RegionSetTermBuildCommit {
                cohort_outputs: None,
                rewritten_existing_roots: Some(rewritten),
                exported_root,
                constructed_objects: 1,
                constructed_words: 0,
                allocation_words,
                fragment_words: if fragment_span.is_some() {
                    allocation_words
                } else {
                    0
                },
                fragment_span,
                replacement_young_binary_words,
                replacement_old_binary_words: base.old_binary_words,
                retirement_incident: incident.is_some(),
            },
            existing_roots,
        ))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the canonical transaction retains independent root, reservation, observation and merge loans"
    )]
    fn install_prepared_graph_term_build_inner(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        mut plan: PreparedGraphTermBuild,
        reserve_fragment_slot: Option<&mut dyn FnMut() -> Result<(), RegionSetTermBuildRejection>>,
        mut ref_events: Option<&mut dyn FnMut([u32; 3])>,
        first_tuple_child: bool,
        flat_merge: Option<RegionSetFlatMergeCollectionRefresh<'_>>,
    ) -> Result<RegionSetTermBuildCommit, RegionSetTermBuildRejection> {
        if reserve_fragment_slot.is_some() && !plan.message_purpose.is_message() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let identity = self
            .root_scan_identity(lease)
            .map_err(RegionSetTermBuildRejection::TermDomain)?;
        if let Some(refresh) = &flat_merge {
            refresh
                .validate(self, &identity, &existing_roots)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        }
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
            for node in &plan.nodes {
                match node {
                    TermBuildNode::Tuple { fields } if fields.is_empty() => {}
                    TermBuildNode::TupleUpdate { source, fields } if fields.is_empty() => {
                        let word =
                            resolve_immediate_term_build_value(&plan, *source, &existing_roots)?;
                        let observed = self
                            .with_term_ref(lease, word, |term| term.tuple_arity())
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        if observed != Some(0) {
                            return Err(RegionSetTermBuildRejection::TupleUpdateSource {
                                expected: 0,
                                observed,
                            });
                        }
                    }
                    _ => return Err(RegionSetTermBuildRejection::OwnerStorageInvariant),
                }
            }
            let exported_root =
                resolve_immediate_term_build_value(&plan, plan.root, &existing_roots)?;
            if let Some(visit) = ref_events.as_deref_mut() {
                self.visit_prepared_payload_refs(exported_root, first_tuple_child, visit)?;
            }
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
            if let Some(refresh) = flat_merge {
                refresh.refresh(self, lease, &existing_roots);
            }
            return Ok(RegionSetTermBuildCommit {
                cohort_outputs,
                rewritten_existing_roots: None,
                exported_root,
                constructed_objects: 0,
                constructed_words: 0,
                allocation_words: 0,
                fragment_words: 0,
                fragment_span: None,
                replacement_young_binary_words,
                replacement_old_binary_words,
                retirement_incident: false,
            });
        }

        if !plan.message_purpose.is_message() && ref_events.is_none() {
            if let Some(commit) =
                self.try_install_prepared_single_tuple(&existing_roots, &plan, binary_vheap_base)?
            {
                if let Some(refresh) = flat_merge {
                    refresh.refresh(self, lease, &existing_roots);
                }
                return Ok(commit);
            }

            if let Some(commit) = self.try_install_prepared_term_tail(
                lease,
                &existing_roots,
                &mut plan,
                binary_vheap_base,
            )? {
                if let Some(refresh) = flat_merge {
                    refresh.refresh(self, lease, &existing_roots);
                }
                return Ok(commit);
            }
        }

        // Ordinary result builders use the selected audited cons writer when
        // its complete plan fits vacant capacity. Capacity misses reuse the
        // existing complete-root growth transaction.
        if !plan.message_purpose.is_message()
            && ref_events.is_none()
            && plan.cohort_outputs.is_none()
            && plan.nodes.len() <= 64
            && plan.cold_descriptors == 0
            && plan.young_binary_words == 0
            && plan
                .nodes
                .iter()
                .all(|node| matches!(node, TermBuildNode::Cons { .. }))
        {
            if let Some(commit) = self.try_install_prepared_cons_graph(
                lease,
                &existing_roots,
                &plan,
                binary_vheap_base,
            )? {
                if let Some(refresh) = flat_merge {
                    refresh.refresh(self, lease, &existing_roots);
                }
                return Ok(commit);
            }
            // The complete admitted cohort also serves the existing moving
            // cons writer. Its growth leaves spare capacity for later builds.
            let (commit, _work) = self.install_prepared_cons_graph_growing(
                lease,
                existing_roots,
                &plan,
                binary_vheap_base,
            )?;
            if let Some(refresh) = flat_merge {
                refresh.refresh(
                    self,
                    lease,
                    commit
                        .rewritten_existing_roots
                        .as_deref()
                        .expect("moving cons construction returns its actual rewritten roots"),
                );
            }
            return Ok(commit);
        }

        let prepared = self.prepare_term_build_candidate(
            lease,
            &existing_roots,
            plan,
            replacement_young_binary_words,
            replacement_old_binary_words,
        )?;
        if prepared.fragment_span.is_some()
            && let Some(reserve) = reserve_fragment_slot
        {
            reserve()?;
        }
        if let Some(visit) = ref_events {
            prepared.candidate.visit_prepared_payload_refs(
                prepared.exported_root,
                first_tuple_child,
                visit,
            )?;
        }
        let mut candidate = prepared.candidate;
        candidate.pin_active_writable_slots(&prepared.match_lease_pins);
        let retirement_incident = self.commit_stopped_replacement(
            &mut candidate,
            prepared.retirement,
            "a validated direct term build publishes one handle",
        );
        if let Some(refresh) = flat_merge {
            refresh.refresh(self, lease, &prepared.existing_roots);
        }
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

    /// Append one exact bit payload through the active-writable descriptor.
    ///
    /// The complete root inventory remains caller-owned on every rejection.
    /// Checked zero append returns the exact source without relocating or
    /// touching its epoch. A current writer prepares every fallible growth and
    /// replacement allocation first. A current backing publishes its new
    /// epoch-qualified window in a fitting vacant tail when it is unique or its
    /// copy-on-write replacement is prepared; otherwise the complete owner
    /// relocates before descriptor mutation. Existing windows retain their
    /// prior epoch and extent. Other direct and literal-area sources seed an
    /// independent writer, relocating only when its owner-local tails do not fit.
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

    /// Try one owner-local append without complete-root relocation.
    /// A current writer keeps its epoch-qualified path. Other valid binary
    /// sources seed an independent writer when the direct and cold tails fit.
    /// A capacity or qualification miss returns the unchanged local roots
    /// and tail for the complete-root installer.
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
        tail: &OwnedBitstringBytes,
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

    /// Append one validated scalar snapshot prefix under a single complete
    /// inventory admission. Every key and destination slot is checked before
    /// the first cons; the audited single-cons writer then has no retry edge.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn install_scalar_snapshot_batch(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        batch: PreparedResidentScalarSnapshotBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<Option<RegionSetScalarSnapshotBatchCommit>, RegionSetTermBuildRejection> {
        self.install_scalar_snapshot_batch_inner(
            lease,
            existing_roots,
            map_root_ordinal,
            accumulator_root_ordinal,
            batch,
            binary_vheap_base,
            true,
        )
        .map(|attempt| match attempt {
            Ok(committed) => committed,
            Err(_) => unreachable!("complete roots authorize the growth fallback"),
        })
    }

    /// Try a bounded scalar prefix using only qualified local pins.
    /// A tail miss returns the unchanged source-free batch for full admission.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn try_install_scalar_snapshot_batch_tail(
        &mut self,
        lease: &SchedulerTermLease,
        roots: Box<[ExecutionWord]>,
        batch: PreparedResidentScalarSnapshotBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        Result<Option<RegionSetScalarSnapshotBatchCommit>, PreparedResidentScalarSnapshotBatch>,
        RegionSetTermBuildRejection,
    > {
        self.install_scalar_snapshot_batch_inner(
            lease,
            roots,
            0,
            1,
            batch,
            binary_vheap_base,
            false,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    fn install_scalar_snapshot_batch_inner(
        &mut self,
        lease: &SchedulerTermLease,
        mut existing_roots: Box<[ExecutionWord]>,
        map_root_ordinal: usize,
        accumulator_root_ordinal: usize,
        mut batch: PreparedResidentScalarSnapshotBatch,
        binary_vheap_base: RegionSetFragmentInstallVHeapBase,
        allow_growth: bool,
    ) -> Result<
        Result<Option<RegionSetScalarSnapshotBatchCommit>, PreparedResidentScalarSnapshotBatch>,
        RegionSetTermBuildRejection,
    > {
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
            || batch.limit == 0
            || batch.position >= batch.pair_count
            || batch.limit > 64
            || batch.limit > batch.pair_count - batch.position
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        self.with_term_ref(lease, accumulator, |_| ())
            .map_err(RegionSetTermBuildRejection::ExistingValue)?;
        let original_cursor = batch.cursor.clone();
        let mut heads = Vec::new();
        heads
            .try_reserve_exact(batch.limit)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let scalar = |head: ExecutionWord| -> Result<bool, RegionSetTermBuildRejection> {
            match head.decode_public() {
                Ok(
                    DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::EmptyTuple
                    | DecodedExecutionWord::Nil,
                ) => Ok(true),
                Ok(DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_)) => {
                    Ok(false)
                }
                Ok(DecodedExecutionWord::NonValue) | Err(_) => {
                    Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
                }
            }
        };
        {
            let cursor = &mut batch.cursor;
            let role = &batch.role;
            let publication = &batch.publication;
            if !identity.same_publication(publication) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let source = LiveRegionSemanticSource::new(self, map)
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let SemanticValue::Object(object) = source
                .root_value()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
            else {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            };
            let (root, pair_count) = source
                .direct_hamt_root(object)
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            if pair_count != batch.pair_count {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let side = match role {
                RegionSetPersistentMapSnapshotRole::Key => 0,
                RegionSetPersistentMapSnapshotRole::Value => 1,
                RegionSetPersistentMapSnapshotRole::Association => {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
            };
            for _ in 0..batch.limit {
                let mut next = cursor.clone();
                let pair = next
                    .next_pair(&source.source, root)
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                if !scalar(pair[side])? {
                    break;
                }
                heads.push(pair[side]);
                *cursor = next;
            }
        }
        if heads.is_empty() {
            return Ok(Ok(None));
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
        if needed > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, needed) {
            if !allow_growth {
                batch.cursor = original_cursor;
                return Ok(Err(batch));
            }
            let minimum = needed
                .max(descriptor.young_capacity.saturating_add(1))
                .max(64);
            let capacity = if needed > descriptor.young_capacity {
                minimum
                    .checked_next_power_of_two()
                    .filter(|capacity| {
                        u64::try_from(*capacity).is_ok_and(|n| n <= MAX_PROCESS_HEAP_WORDS)
                    })
                    .unwrap_or(needed)
            } else {
                descriptor.young_capacity
            };
            if needed > descriptor.young_capacity && capacity <= descriptor.young_capacity {
                return Err(RegionSetTermBuildRejection::Capacity);
            }
            let old_capacity = collection::physical_old_capacity(
                descriptor.old_capacity,
                descriptor.old_len,
                capacity,
            )
            .map_err(map_term_build_relocation_rejection)?;
            let (grown_roots, growth_retirement_incident) = self.with_owned(|owner| match owner
                .grow_stopped_inner(
                    Some(lease),
                    existing_roots,
                    B5Growth {
                        young_capacity: capacity,
                        old_capacity,
                        cold_capacity: descriptor.cold_capacity,
                    },
                    RelocationFaultSelector::default(),
                ) {
                Ok(grown) => (
                    grown.owner,
                    Ok((grown.roots, grown.retirement_incident.is_some())),
                ),
                Err(failure) => (
                    failure.owner,
                    Err(map_term_build_relocation_rejection(failure.rejection)),
                ),
            })?;
            retirement_incident = growth_retirement_incident;
            existing_roots = grown_roots;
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
            let pointer = destination_direct_pointer(source.core, DirectSpace::Young, index)
                .expect("reserved snapshot cons pointer belongs to the live owner");
            ExecutionWord::direct(pointer, DirectKind::Cons)
                .expect("reserved snapshot cons pointer remains encodable");
        }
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
        Ok(Ok(Some(RegionSetScalarSnapshotBatchCommit {
            commit,
            associations: count,
            has_more: batch.position + count < batch.pair_count,
            batch,
        })))
    }

    /// Append fitting cons, tuple, flat-map, native-record, binary, context,
    /// fun and identity graphs.
    pub(super) fn try_install_prepared_term_tail(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        plan: &mut PreparedGraphTermBuild,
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
        Ok(stage.map(|stage| self.finish_prepared_term_tail_stage(plan, binary_base, stage)))
    }

    pub(super) fn finish_prepared_term_tail_stage(
        &mut self,
        plan: &mut PreparedGraphTermBuild,
        binary_base: RegionSetFragmentInstallVHeapBase,
        stage: PreparedTermBuildTailStage,
    ) -> RegionSetTermBuildCommit {
        let PreparedTermBuildTailStage {
            placement,
            publication,
            descriptor,
            young_end,
            cold_end,
            fragment_span,
            words,
            mut records,
            pending_magic,
            exported_root,
            replacement_young_binary_words,
            match_lease_pins,
        } = stage;
        // Pending magnitudes remain in the plan through all fallible staging.
        // Their normalized shape and destination slots are already checked.
        for (_, record, _) in &mut records {
            if let Some(PreparedTermBuildTailRecord::PendingBigInt { node_index }) = record {
                let TermBuildNode::BigInt { sign, limbs } = &mut plan.nodes[*node_index] else {
                    unreachable!("a pending bigint retains its sealed node kind");
                };
                *record = Some(PreparedTermBuildTailRecord::Resident(ColdRecord::BigInt(
                    ResidentBigIntDescriptor {
                        sign: *sign,
                        limbs: core::mem::take(limbs),
                    },
                )));
            }
        }
        // Each hole was checked against one distinct Magic node and its exact
        // ordinal above. All allocations, projections and arithmetic are done.
        // This move-only fill and the audited commit cannot refuse or replay.
        for (ordinal, node_index) in pending_magic {
            let record = records
                .get_mut(ordinal)
                .expect("every pending magic record has its checked ordinal");
            let Some(PreparedTermBuildTailRecord::Resident(ColdRecord::MagicRef(prepared))) =
                &mut record.1
            else {
                unreachable!("every checked magic hole owns its prepared box");
            };
            assert!(prepared.0.is_none());
            let TermBuildNode::MagicRef { descriptor } = &mut plan.nodes[node_index] else {
                unreachable!("a prepared magic node retains its sealed kind");
            };
            **prepared = descriptor
                .take()
                .expect("a checked magic node retains its payload until final handoff");
        }
        self.pin_active_writable_slots(&match_lease_pins);
        self.commit_prepared_term_tail(PreparedTermBuildTail {
            placement,
            publication,
            descriptor,
            young_end,
            cold_end,
            words,
            starts: PreparedTermTailStarts::Planned(&plan.direct_starts),
            records,
        });
        let cohort_outputs = plan.cohort_outputs.take().and_then(|outputs| outputs.words);
        RegionSetTermBuildCommit {
            cohort_outputs,
            rewritten_existing_roots: None,
            exported_root,
            constructed_objects: plan
                .node_placements
                .iter()
                .filter(|placement| !matches!(placement, TermBuildNodePlacement::EmptyTuple))
                .count(),
            constructed_words: plan.direct_words,
            allocation_words: plan.allocation_words,
            fragment_words: if placement == HeapObjectPlacement::Fragment {
                plan.allocation_words
            } else {
                0
            },
            fragment_span,
            replacement_young_binary_words,
            replacement_old_binary_words: binary_base.old_binary_words,
            retirement_incident: false,
        }
    }

    fn term_tail_plan_supported(roots: &[ExecutionWord], plan: &PreparedGraphTermBuild) -> bool {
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
                        | TermBuildNode::HamtMap { .. }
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
        plan: &mut PreparedGraphTermBuild,
        binary_base: RegionSetFragmentInstallVHeapBase,
        source: &LiveB5Source<'_>,
        qualified: Option<&QualifiedBinaryMatchSource<'_, '_>>,
        imported: Option<ImportedTermTail<'_>>,
    ) -> Result<Option<PreparedTermBuildTailStage>, RegionSetTermBuildRejection> {
        let mut descriptor = source.descriptor;
        let imported_layout = if let Some(imported) = imported {
            let ImportedTermTail {
                direct_end,
                logical_cold_end,
                fragment_records,
                generated_slots,
                ..
            } = imported;
            let expected_fragment_records = logical_cold_end
                .checked_sub(source.descriptor.cold_len)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            if fragment_records.len() != expected_fragment_records
                || generated_slots.len() != plan.cold_descriptors
            {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            descriptor.young_len = direct_end;
            descriptor.cold_len = logical_cold_end;
            Some((fragment_records, generated_slots))
        } else {
            None
        };
        let imported_roots = imported.map_or(&[][..], |imported| imported.roots);
        normalize_term_build_flat_atoms(plan, roots, imported_roots)?;
        let young_end = descriptor
            .young_len
            .checked_add(plan.direct_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if young_end > descriptor.young_capacity
            || !collection::direct_tail_fits(descriptor, young_end)
        {
            return Ok(None);
        }
        // Imported definitions may still be staged outside the published
        // source. The complete transaction validates their actual tuple before
        // installing the record. Generated ordinary definitions are typed
        // tuple nodes in this same tail.
        if plan.nodes.iter().any(|node| {
            matches!(node,
                TermBuildNode::NativeRecord { definition, .. }
                    if !matches!(plan.values[*definition], PreparedTermBuildValue::Node(_))
            )
        }) {
            return Ok(None);
        }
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
                | TermBuildNode::FlatMap { .. }
                | TermBuildNode::HamtMap { .. }
                | TermBuildNode::BinaryView { .. }
                | TermBuildNode::Binary {
                    payload: Some(TermBuildBinaryPayload::Inline(_)),
                    ..
                } => None,
                _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
            };
            if kind.is_some() {
                record_count += 1;
            }
        }
        if record_count != plan.cold_descriptors || plan.direct_starts.len() != plan.direct_words {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let cold_slots = if let Some((fragment_records, generated_slots)) = imported_layout {
            let mut indices = smallvec::SmallVec::<[usize; 1]>::new();
            indices
                .try_reserve_exact(record_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            indices.extend_from_slice(generated_slots);
            let cold_len = fragment_records
                .iter()
                .map(|record| record.index)
                .chain(generated_slots.iter().copied())
                .try_fold(source.descriptor.cold_len, |len, index| {
                    index.checked_add(1).map(|end| len.max(end))
                })
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            if cold_len > descriptor.cold_capacity {
                return Ok(None);
            }
            ColdSlotAppendPlan { indices, cold_len }
        } else {
            match prepare_cold_slot_append(source, record_count)
                .map_err(map_term_build_build_rejection)?
            {
                Some(slots) => slots,
                None => return Ok(None),
            }
        };
        let cold_end = cold_slots.cold_len;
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
        let mut next_record_index = 0usize;
        let mut work = B5RelocationWork::default();
        for (node_index, node) in plan.nodes.iter().enumerate() {
            let placement = plan
                .node_placements
                .get(node_index)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let record = match node {
                TermBuildNode::Float { .. } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    Some(prepare_cold_leaf_input(node)?)
                }
                TermBuildNode::BigInt { limbs, .. } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    if !matches!(limbs.last(), Some(limb) if *limb != 0) {
                        return Err(RegionSetTermBuildRejection::Capacity);
                    }
                    None
                }
                TermBuildNode::BinaryView {
                    expected,
                    source: value,
                    kind,
                    bit_start,
                    bit_len,
                    is_match_context_backing,
                } => {
                    let TermBuildNodePlacement::Direct { offset, .. } = *placement else {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    };
                    if offset != words.len() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let mut window = term_build_binary_view_words_with_loan(
                        source,
                        plan,
                        roots,
                        *value,
                        expected,
                        *kind,
                        *bit_start,
                        *bit_len,
                        *is_match_context_backing,
                        &mut work,
                        qualified,
                    )?;
                    if *is_match_context_backing {
                        window[1] = ObjectStorageWord::from_raw(BINARY_WINDOW_MATCH_BACKING);
                    }
                    words.extend(window);
                    None
                }
                TermBuildNode::Binary {
                    kind,
                    bit_start,
                    bit_len,
                    payload,
                    source: provenance,
                } => {
                    let temporary_inline = *provenance == TermBuildBinarySource::TemporaryWritable
                        && *bit_len <= BINARY_INLINE_BITS_LIMIT;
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
                            let extent = if temporary_inline {
                                fresh_inline_writer_words(*bit_len)
                                    .ok_or(RegionSetTermBuildRejection::Capacity)?
                            } else if active_epoch == 0 {
                                6
                            } else {
                                7
                            };
                            words.push(
                                ObjectStorageWord::header(*kind, (extent - 1) as u64)
                                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                            );
                            words.push(ObjectStorageWord::from_raw(if temporary_inline {
                                BINARY_WINDOW_TEMP_INLINE
                            } else if active_epoch == 0 {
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
                            words.resize(offset + extent, ObjectStorageWord::from_raw(0));
                            Some(ResidentDescriptorInput::BinaryLease(
                                ResidentBinaryLeaseDescriptor {
                                    owner: binary.owner.clone_exact(),
                                    writable_epoch: binary.writable_epoch,
                                    generation: binary.generation,
                                    writable_active: binary.writable_active,
                                    borrowed_immutable: binary.borrowed_immutable,
                                    policy_credited_words: binary.policy_credited_words,
                                    purpose: binary.purpose,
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
                TermBuildNode::Pid { .. }
                | TermBuildNode::Ref { .. }
                | TermBuildNode::Resource { .. } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal }
                        if ordinal == records.len())
                    {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    Some(prepare_cold_leaf_input(node)?)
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
                            source.core,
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
                    if fields.is_empty() && matches!(*placement, TermBuildNodePlacement::EmptyTuple)
                    {
                        continue;
                    }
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
                            source.core,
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
                TermBuildNode::HamtMap { children, route } => {
                    let TermBuildNodePlacement::Direct {
                        offset,
                        kind: DirectKind::Boxed,
                    } = *placement
                    else {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    };
                    if offset.checked_sub(route.head_offset()) != Some(words.len()) {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let build = prepare_term_build_hamt_words(
                        source,
                        source.core,
                        plan,
                        roots,
                        imported_roots,
                        children,
                        route,
                        descriptor.young_len,
                        descriptor.cold_len,
                        offset,
                        &mut work,
                    )?;
                    words.extend(build.words);
                    None
                }
                TermBuildNode::FlatMap {
                    pair_count,
                    children: staged_children,
                } => {
                    let TermBuildNodePlacement::Direct {
                        offset,
                        kind: DirectKind::Boxed,
                    } = *placement
                    else {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    };
                    let child_count = pair_count
                        .checked_mul(2)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    if staged_children.len() != child_count || offset != words.len() {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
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
                    let key_tuple_index = descriptor
                        .young_len
                        .checked_add(offset)
                        .and_then(|index| index.checked_add(map_words))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let map_payload = pair_count
                        .checked_add(2)
                        .and_then(|words| u64::try_from(words).ok())
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let tuple_arity = u64::try_from(*pair_count)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    let keys_word = if *pair_count == 0 {
                        ExecutionWord::empty_tuple()
                    } else {
                        let keys_pointer = destination_direct_pointer(
                            source.core,
                            DirectSpace::Young,
                            key_tuple_index,
                        )
                        .map_err(|rejection| {
                            map_term_build_relocation_rejection(B5RelocationRejection::from(
                                rejection,
                            ))
                        })?;
                        ExecutionWord::direct(keys_pointer, DirectKind::Boxed)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    };
                    words.push(
                        ObjectStorageWord::header(ObjectKind::FlatMap, map_payload)
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    );
                    words.push(ObjectStorageWord::from_raw(
                        u64::try_from(*pair_count)
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                    ));
                    words.push(ObjectStorageWord::execution(keys_word));
                    for pair in 0..*pair_count {
                        let value = resolve_term_build_value(
                            plan,
                            roots,
                            imported_roots,
                            staged_children[pair * 2 + 1],
                            source,
                            source.core,
                            descriptor.young_len,
                            descriptor.cold_len,
                            RelocationWordLocation::Direct {
                                space: DirectSpace::Young,
                                index: descriptor.young_len + offset + 3 + pair,
                            },
                            &mut work,
                        )?;
                        words.push(ObjectStorageWord::execution(value));
                    }
                    if key_tuple_words != 0 {
                        words.push(
                            ObjectStorageWord::header(ObjectKind::Tuple, tuple_arity)
                                .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                        );
                    }
                    for pair in 0..*pair_count {
                        let key = resolve_term_build_value(
                            plan,
                            roots,
                            imported_roots,
                            staged_children[pair * 2],
                            source,
                            source.core,
                            descriptor.young_len,
                            descriptor.cold_len,
                            RelocationWordLocation::Direct {
                                space: DirectSpace::Young,
                                index: key_tuple_index + 1 + pair,
                            },
                            &mut work,
                        )?;
                        words.push(ObjectStorageWord::execution(key));
                    }
                    None
                }
                TermBuildNode::NativeRecord {
                    definition, fields, ..
                } => {
                    if !matches!(*placement, TermBuildNodePlacement::Cold { ordinal } if ordinal == records.len())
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
                    let count = fields
                        .len()
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let mut children = Vec::new();
                    children
                        .try_reserve_exact(count)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    if !has_exact_capacity(&children, count) {
                        return Err(RegionSetTermBuildRejection::Allocation);
                    }
                    for (index, field) in core::iter::once(*definition)
                        .chain(fields.iter().copied())
                        .enumerate()
                    {
                        children.push(resolve_term_build_value(
                            plan,
                            roots,
                            imported_roots,
                            field,
                            source,
                            source.core,
                            descriptor.young_len,
                            descriptor.cold_len,
                            RelocationWordLocation::DescriptorChild {
                                one_based_slot: slot,
                                index,
                            },
                            &mut work,
                        )?);
                    }
                    let children = finish_exact_box(children, count)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    Some(ResidentDescriptorInput::NativeRecord(
                        ResidentNativeRecordDescriptor::new(children)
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
                    carrier,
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
                            source.core,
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
                        carrier: *carrier,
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
                        source.core,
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
                None if matches!(node, TermBuildNode::BigInt { .. }) => {
                    Some(DescriptorRecordKind::ResidentBigInt)
                }
                None if matches!(node, TermBuildNode::MagicRef { .. }) => {
                    Some(DescriptorRecordKind::ResidentMagicRef)
                }
                None => None,
            };
            if let Some(kind) = kind {
                let typed_plan = DescriptorRecordPlan {
                    kind,
                    index: *cold_slots
                        .indices
                        .get(next_record_index)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                };
                next_record_index += 1;
                let slot = ColdDescriptorSlot {
                    generation: source
                        .core
                        .cold
                        .get(typed_plan.index)
                        .map_or(DescriptorSlotGeneration::INITIAL, |slot| slot.generation),
                    age: HeapObjectAge::Fresh,
                    placement: HeapObjectPlacement::Heap,
                };
                records.push((
                    typed_plan,
                    Some(if matches!(node, TermBuildNode::BigInt { .. }) {
                        PreparedTermBuildTailRecord::PendingBigInt { node_index }
                    } else {
                        PreparedTermBuildTailRecord::Resident(match record {
                            Some(record) => {
                                ColdRecord::prepare(record, source.core.cold.allocator())
                                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?
                            }
                            None => ColdRecord::MagicRef(
                                ControlBox::try_new_in(
                                    ContainedMagicRefDescriptor(None),
                                    source.core.cold.allocator().clone(),
                                )
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                            ),
                        })
                    }),
                    slot,
                ));
            }
        }
        if words.len() != plan.direct_words
            || records.len() != plan.cold_descriptors
            || next_record_index != plan.cold_descriptors
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let mut exported_root = resolve_term_build_value(
            plan,
            roots,
            imported_roots,
            plan.root,
            source,
            source.core,
            descriptor.young_len,
            descriptor.cold_len,
            RelocationWordLocation::Root(roots.len()),
            &mut work,
        )?;
        remap_prepared_term_build_tail_slots(
            source,
            plan,
            descriptor.cold_len,
            &cold_slots.indices,
            &mut words,
            &mut records,
            &mut exported_root,
        )?;
        resolve_term_build_cohort_outputs(
            plan,
            roots,
            imported_roots,
            source,
            source.core,
            descriptor.young_len,
            descriptor.cold_len,
            &mut work,
        )?;
        if let Some(outputs) = plan
            .cohort_outputs
            .as_mut()
            .and_then(|outputs| outputs.words.as_deref_mut())
        {
            for word in outputs {
                *word =
                    remap_cold_append_word(source, descriptor.cold_len, &cold_slots.indices, *word)
                        .map_err(map_term_build_relocation_rejection)?
                        .0;
            }
        }
        let replacement_young_binary_words = binary_base
            .young_binary_words
            .checked_add(plan.young_binary_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let placement = match plan.message_purpose {
            TermBuildMessagePurpose::Ordinary => HeapObjectPlacement::Heap,
            TermBuildMessagePurpose::Incoming(None) => HeapObjectPlacement::Fragment,
            TermBuildMessagePurpose::Incoming(Some(allocation)) => {
                allocation.placement(plan.direct_message_copy_words())
            }
        };
        let fragment_span = if placement == HeapObjectPlacement::Fragment
            && (young_end > source.descriptor.young_len || !records.is_empty())
        {
            let mut cold_loci = BuildVec::new_in(capture_allocator());
            cold_loci
                .try_reserve_exact(records.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            if !has_exact_build_capacity(&cold_loci, records.len()) {
                return Err(RegionSetTermBuildRejection::Allocation);
            }
            cold_loci.extend(
                records
                    .iter()
                    .map(|(record, _, slot)| (record.index, slot.generation)),
            );
            let cold_loci = finish_exact_build_box(cold_loci, records.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            Some(RegionSetLiteralAreaFragmentSpan::from_committed_tail(
                source.marker().generation(),
                source.core.layout_generation,
                source.descriptor.young_len,
                young_end,
                cold_loci,
            )?)
        } else {
            None
        };
        let match_lease_pins = prepare_match_lease_pins(source, plan, roots, qualified)?;
        Ok(Some(PreparedTermBuildTailStage {
            placement,
            publication: source.marker().pin_receipt(),
            descriptor,
            young_end,
            cold_end,
            fragment_span,
            words,
            records,
            pending_magic,
            exported_root,
            replacement_young_binary_words,
            match_lease_pins,
        }))
    }

    /// Append one sealed tuple into vacant capacity without moving roots.
    fn try_install_prepared_single_tuple(
        &mut self,
        roots: &[ExecutionWord],
        plan: &PreparedGraphTermBuild,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<Option<RegionSetTermBuildCommit>, RegionSetTermBuildRejection> {
        if plan.cohort_outputs.is_some() {
            return Ok(None);
        }
        let [TermBuildNode::Tuple { fields }] = plan.nodes.as_slice() else {
            return Ok(None);
        };
        if fields.is_empty() {
            return Ok(None);
        }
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
            || plan.direct_starts.first().map(|start| start.shape())
                != Some(DirectStartShape::Boxed)
            || plan.direct_starts[1..]
                .iter()
                .any(|start| start.shape() != DirectStartShape::Interior)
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

    /// Append one tuple into vacant young capacity, from geometry the caller
    /// qualified for this exact owner. A tuple too wide for the inline buffer,
    /// or one that does not fit, is a miss that changes nothing.
    pub(super) fn append_tuple_in_geometry(
        &mut self,
        geometry: &SegmentGeometry,
        fields: &[ExecutionWord],
    ) -> Result<Option<(ExecutionWord, CanonicalDescriptor)>, RegionSetTermBuildRejection> {
        const INLINE_FIELDS: usize = 8;
        if fields.len() > INLINE_FIELDS {
            return Ok(None);
        }
        let words = fields.len() + 1;
        let core = self
            .core
            .as_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.validate_geometry()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let descriptor = core.descriptor;
        if descriptor != geometry.descriptor {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let start = descriptor.young_len;
        let end = start
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end) {
            return Ok(None);
        }
        for index in start..end {
            if core
                .young
                .start(index)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                .shape
                != DirectStartShape::Vacant
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        let pointer = core
            .young
            .pointer(start)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let result = ExecutionWord::direct(pointer, DirectKind::Boxed)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.young.words[start] = ObjectStorageWord::header(
            ObjectKind::Tuple,
            u64::try_from(fields.len()).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
        )
        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        for (offset, field) in fields.iter().enumerate() {
            core.young.words[start + 1 + offset] = ObjectStorageWord::execution(*field);
        }
        core.young
            .set_start(start, DirectStartMetadata::heap(DirectStartShape::Boxed))
            .expect("a staged tuple retains its admitted starts");
        for index in (start + 1)..end {
            core.young
                .set_start(index, DirectStartMetadata::heap(DirectStartShape::Interior))
                .expect("a staged tuple retains its admitted starts");
        }
        core.descriptor = CanonicalDescriptor {
            young_len: end,
            ..descriptor
        };
        let mut stock = RegionSetHeapWordObservation::default();
        stock
            .include_cold(HeapObjectAge::Fresh, HeapObjectPlacement::Heap, words)
            .expect("appended tuple word stock fits");
        core.add_heap_word_stock(stock);
        Ok(Some((result, core.descriptor)))
    }

    /// Append one single-pair FlatMap update into vacant young capacity, if it
    /// is decided by immediate keys and fits in the young tail.
    pub(super) fn append_flat_map_update_in_geometry(
        &mut self,
        geometry: &SegmentGeometry,
        exact: bool,
        source_word: ExecutionWord,
        incoming_key: ExecutionWord,
        incoming_value: ExecutionWord,
    ) -> Option<(RegionSetInlineFlatMapUpdate, CanonicalDescriptor)> {
        fn fast_flat_key_rank(word: ExecutionWord) -> Option<(u8, i64)> {
            match word.decode().ok()? {
                DecodedExecutionWord::Small(val) => Some((0, val)),
                DecodedExecutionWord::Atom(idx) => Some((2, i64::from(idx))),
                DecodedExecutionWord::EmptyTuple => Some((7, 0)),
                DecodedExecutionWord::Nil => Some((10, 0)),
                _ => None,
            }
        }

        let incoming_rank = fast_flat_key_rank(incoming_key)?;
        let (pair_count, keys_tuple, keys, mut values) = {
            let source = LiveB5Source::from_geometry(self, geometry).ok()?;
            let incoming_value_decoded = incoming_value.decode().ok()?;
            self.validate_decoded_owner_term_in_source(incoming_value_decoded, Some(&source))
                .ok()?;
            let mut keys = [ExecutionWord::nil(); 32];
            let mut values = [ExecutionWord::nil(); 32];
            let (pair_count, keys_tuple, keys_decoded) = match source_word.decode().ok()? {
                DecodedExecutionWord::Direct(reference)
                    if reference.kind() == DirectKind::Boxed =>
                {
                    let (space, start, kind) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .ok()?;
                    if kind != DirectKind::Boxed
                        || source.start(space, start).ok() != Some(DirectStartShape::Boxed)
                    {
                        return None;
                    }
                    let view = DirectMapAllocationView::at(&source, space, start).ok()??;
                    if view.is_private() {
                        return None;
                    }
                    let DirectMapAllocationKind::FlatMap { pair_count } = view.kind() else {
                        return None;
                    };
                    if pair_count > 32 {
                        return None;
                    }
                    if source.word(space, start + 1).ok()?.raw() != pair_count as u64 {
                        return None;
                    }
                    let keys_tuple = source
                        .word(space, start + 2)
                        .ok()?
                        .decode_execution()
                        .ok()?;
                    for (slot, offset) in values[..pair_count].iter_mut().zip(0..pair_count) {
                        *slot = source
                            .word(space, start + 3 + offset)
                            .ok()?
                            .decode_execution()
                            .ok()?;
                    }
                    (pair_count, keys_tuple, false)
                }
                DecodedExecutionWord::External(reference)
                    if reference.kind() == ExternalKind::Boxed =>
                {
                    let slot_idx = usize::try_from(reference.owner_slot().checked_sub(1)?).ok()?;
                    let (_, plan, record) = source.record_pointer(slot_idx).ok()?;
                    if plan.kind != DescriptorRecordKind::ResidentLiteralArea {
                        return None;
                    }
                    let area = record.literal_area();
                    let (root, map_words) =
                        area.resolve_public_external_root_and_words(reference)?;
                    if root.shape() != FragmentObjectShape::FlatMap {
                        return None;
                    }
                    let Some(DecodedFragmentStorageWord::Header(header)) =
                        map_words.first().and_then(|w| w.decode().ok())
                    else {
                        return None;
                    };
                    if header.kind() != ObjectKind::FlatMap {
                        return None;
                    }
                    let pair_count =
                        usize::try_from(map_words.get(1)?.scalar_payload_bits()).ok()?;
                    if pair_count > 32
                        || usize::try_from(header.payload_words()).ok() != Some(pair_count + 2)
                        || map_words.len() != pair_count + 3
                    {
                        return None;
                    }
                    let binding_slot = reference.owner_slot();
                    let keys_tuple = match map_words[2].decode().ok()? {
                        DecodedFragmentStorageWord::EmptyTuple if pair_count == 0 => {
                            ExecutionWord::empty_tuple()
                        }
                        DecodedFragmentStorageWord::Local(keys_ref)
                            if pair_count > 0 && keys_ref.segment() == area.segment() =>
                        {
                            let (keys_root, keys_words) = area
                                .fragment_storage()
                                .resolve_public_reference_and_words(keys_ref)
                                .ok()?;
                            if keys_root.shape() != FragmentObjectShape::Tuple
                                || keys_words.len() != pair_count + 1
                            {
                                return None;
                            }
                            let Some(DecodedFragmentStorageWord::Header(keys_header)) =
                                keys_words.first().and_then(|w| w.decode().ok())
                            else {
                                return None;
                            };
                            if keys_header.kind() != ObjectKind::Tuple
                                || usize::try_from(keys_header.payload_words()).ok()
                                    != Some(pair_count)
                            {
                                return None;
                            }
                            for (slot, word) in keys[..pair_count].iter_mut().zip(&keys_words[1..])
                            {
                                *slot = match word.decode().ok()? {
                                    DecodedFragmentStorageWord::Small(v) => {
                                        ExecutionWord::small(v).ok()?
                                    }
                                    DecodedFragmentStorageWord::Atom(idx) => {
                                        ExecutionWord::atom(idx).ok()?
                                    }
                                    DecodedFragmentStorageWord::Nil => ExecutionWord::nil(),
                                    DecodedFragmentStorageWord::EmptyTuple => {
                                        ExecutionWord::empty_tuple()
                                    }
                                    _ => return None,
                                };
                            }
                            area.external_word_for_root(binding_slot, keys_root)?
                        }
                        _ => return None,
                    };
                    for (slot, word) in values[..pair_count].iter_mut().zip(&map_words[3..]) {
                        *slot = match word.decode().ok()? {
                            DecodedFragmentStorageWord::Small(v) => ExecutionWord::small(v).ok()?,
                            DecodedFragmentStorageWord::Atom(idx) => {
                                ExecutionWord::atom(idx).ok()?
                            }
                            DecodedFragmentStorageWord::Nil => ExecutionWord::nil(),
                            DecodedFragmentStorageWord::EmptyTuple => ExecutionWord::empty_tuple(),
                            DecodedFragmentStorageWord::Local(val_ref)
                                if val_ref.segment() == area.segment() =>
                            {
                                let val_root = area
                                    .fragment_storage()
                                    .resolve_public_reference(val_ref)
                                    .ok()?;
                                area.external_word_for_root(binding_slot, val_root)?
                            }
                            _ => return None,
                        };
                    }
                    (pair_count, keys_tuple, true)
                }
                _ => return None,
            };
            if !keys_decoded {
                match keys_tuple.decode().ok()? {
                    DecodedExecutionWord::EmptyTuple if pair_count == 0 => {}
                    DecodedExecutionWord::Direct(keys_ref)
                        if pair_count > 0 && keys_ref.kind() == DirectKind::Boxed =>
                    {
                        let (keys_space, keys_start, keys_kind) = source
                            .direct_coordinate(keys_ref, RelocationWordLocation::Root(0))
                            .ok()?;
                        if keys_kind != DirectKind::Boxed
                            || source.start(keys_space, keys_start).ok()
                                != Some(DirectStartShape::Boxed)
                        {
                            return None;
                        }
                        let Ok(ObjectStorageControl::Header(keys_header)) =
                            source.word(keys_space, keys_start).ok()?.decode_control()
                        else {
                            return None;
                        };
                        if keys_header.kind() != ObjectKind::Tuple
                            || usize::try_from(keys_header.payload_words()).ok() != Some(pair_count)
                        {
                            return None;
                        }
                        for (slot, offset) in keys[..pair_count].iter_mut().zip(0..pair_count) {
                            *slot = source
                                .word(keys_space, keys_start + 1 + offset)
                                .ok()?
                                .decode_execution()
                                .ok()?;
                        }
                    }
                    DecodedExecutionWord::External(keys_ref)
                        if pair_count > 0 && keys_ref.kind() == ExternalKind::Boxed =>
                    {
                        let location =
                            RelocationWordLocation::Root(keys_ref.word_offset() as usize);
                        let view = LiteralAreaObjectView::at(&source, keys_ref, location).ok()?;
                        if view.root().shape() != FragmentObjectShape::Tuple
                            || view.physical_words() != pair_count + 1
                        {
                            return None;
                        }
                        for (slot, offset) in keys[..pair_count].iter_mut().zip(0..pair_count) {
                            *slot = view.public_value_at(1 + offset, location).ok()??;
                        }
                    }
                    _ => return None,
                }
            }
            (pair_count, keys_tuple, keys, values)
        };

        if let Some(physical_pair) = keys[..pair_count]
            .iter()
            .position(|k| k.raw() == incoming_key.raw())
        {
            if incoming_value.raw() == values[physical_pair].raw() {
                return Some((
                    RegionSetInlineFlatMapUpdate::Updated {
                        word: source_word,
                        allocated_words: 0,
                    },
                    geometry.descriptor,
                ));
            }
            values[physical_pair] = incoming_value;
            let map_words = pair_count + 3;
            let core = self.core.as_mut()?;
            core.validate_geometry().ok()?;
            let descriptor = core.descriptor;
            if descriptor != geometry.descriptor {
                return None;
            }
            let start = descriptor.young_len;
            let end = start.checked_add(map_words)?;
            if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end) {
                return Some((
                    RegionSetInlineFlatMapUpdate::NeedYoungCapacity {
                        needed_words: map_words,
                    },
                    descriptor,
                ));
            }
            for index in start..end {
                if core.young.start(index).ok()?.shape != DirectStartShape::Vacant {
                    return None;
                }
            }
            let pointer = core.young.pointer(start).ok()?;
            let result_word = ExecutionWord::direct(pointer, DirectKind::Boxed).ok()?;
            core.young.words[start] =
                ObjectStorageWord::header(ObjectKind::FlatMap, (pair_count + 2) as u64).ok()?;
            core.young.words[start + 1] = ObjectStorageWord::from_raw(pair_count as u64);
            core.young.words[start + 2] = ObjectStorageWord::execution(keys_tuple);
            for (offset, &val) in values[..pair_count].iter().enumerate() {
                core.young.words[start + 3 + offset] = ObjectStorageWord::execution(val);
            }
            core.young
                .set_start(start, DirectStartMetadata::heap(DirectStartShape::Boxed))
                .expect("the admitted flat map tail remains in the original buffer");
            for index in (start + 1)..end {
                core.young
                    .set_start(index, DirectStartMetadata::heap(DirectStartShape::Interior))
                    .expect("the admitted flat map tail remains in the original buffer");
            }
            core.descriptor = CanonicalDescriptor {
                young_len: end,
                ..descriptor
            };
            let mut stock = RegionSetHeapWordObservation::default();
            stock
                .include_cold(HeapObjectAge::Fresh, HeapObjectPlacement::Heap, map_words)
                .expect("appended flat map word stock fits");
            core.add_heap_word_stock(stock);
            return Some((
                RegionSetInlineFlatMapUpdate::Updated {
                    word: result_word,
                    allocated_words: map_words,
                },
                core.descriptor,
            ));
        }
        if exact {
            return Some((
                RegionSetInlineFlatMapUpdate::ExactKeyAbsent,
                geometry.descriptor,
            ));
        }
        if pair_count >= 32 {
            return None;
        }
        let mut insertion = pair_count;
        let mut prev_rank: Option<(u8, i64)> = None;
        for (idx, &k) in keys[..pair_count].iter().enumerate() {
            let k_rank = fast_flat_key_rank(k)?;
            if prev_rank.is_some_and(|prev| prev >= k_rank) {
                return None;
            }
            prev_rank = Some(k_rank);
            if incoming_rank < k_rank && insertion == pair_count {
                insertion = idx;
            }
        }
        let replacement_pair_count = pair_count + 1;
        let map_words = replacement_pair_count + 3;
        let tuple_words = replacement_pair_count + 1;
        let physical_words = map_words + tuple_words;
        let core = self.core.as_mut()?;
        core.validate_geometry().ok()?;
        let descriptor = core.descriptor;
        if descriptor != geometry.descriptor {
            return None;
        }
        let start = descriptor.young_len;
        let end = start.checked_add(physical_words)?;
        if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end) {
            return Some((
                RegionSetInlineFlatMapUpdate::NeedYoungCapacity {
                    needed_words: physical_words,
                },
                descriptor,
            ));
        }
        for index in start..end {
            if core.young.start(index).ok()?.shape != DirectStartShape::Vacant {
                return None;
            }
        }
        let tuple_start = start + map_words;
        let tuple_pointer = core.young.pointer(tuple_start).ok()?;
        let new_keys_tuple = ExecutionWord::direct(tuple_pointer, DirectKind::Boxed).ok()?;
        let map_pointer = core.young.pointer(start).ok()?;
        let result_word = ExecutionWord::direct(map_pointer, DirectKind::Boxed).ok()?;
        core.young.words[start] =
            ObjectStorageWord::header(ObjectKind::FlatMap, (replacement_pair_count + 2) as u64)
                .ok()?;
        core.young.words[start + 1] = ObjectStorageWord::from_raw(replacement_pair_count as u64);
        core.young.words[start + 2] = ObjectStorageWord::execution(new_keys_tuple);
        core.young.words[tuple_start] =
            ObjectStorageWord::header(ObjectKind::Tuple, replacement_pair_count as u64).ok()?;
        for output_pair in 0..replacement_pair_count {
            let (k, v) = if output_pair == insertion {
                (incoming_key, incoming_value)
            } else if output_pair < insertion {
                (keys[output_pair], values[output_pair])
            } else {
                (keys[output_pair - 1], values[output_pair - 1])
            };
            core.young.words[start + 3 + output_pair] = ObjectStorageWord::execution(v);
            core.young.words[tuple_start + 1 + output_pair] = ObjectStorageWord::execution(k);
        }
        core.young
            .set_start(start, DirectStartMetadata::heap(DirectStartShape::Boxed))
            .expect("the admitted flat map tail remains in the original buffer");
        for index in (start + 1)..tuple_start {
            core.young
                .set_start(index, DirectStartMetadata::heap(DirectStartShape::Interior))
                .expect("the admitted flat map tail remains in the original buffer");
        }
        core.young
            .set_start(
                tuple_start,
                DirectStartMetadata::heap(DirectStartShape::Boxed),
            )
            .expect("the admitted flat map keys tuple remains in the original buffer");
        for index in (tuple_start + 1)..end {
            core.young
                .set_start(index, DirectStartMetadata::heap(DirectStartShape::Interior))
                .expect("the admitted flat map keys tuple remains in the original buffer");
        }
        core.descriptor = CanonicalDescriptor {
            young_len: end,
            ..descriptor
        };
        let mut stock = RegionSetHeapWordObservation::default();
        stock
            .include_cold(
                HeapObjectAge::Fresh,
                HeapObjectPlacement::Heap,
                physical_words,
            )
            .expect("appended flat map word stock fits");
        core.add_heap_word_stock(stock);
        Some((
            RegionSetInlineFlatMapUpdate::Updated {
                word: result_word,
                allocated_words: physical_words,
            },
            core.descriptor,
        ))
    }

    pub(super) fn append_reversed_proper_list_in_geometry(
        &mut self,
        geometry: &SegmentGeometry,
        list_word: ExecutionWord,
        tail_word: ExecutionWord,
        max_cells: usize,
    ) -> Result<Option<(ExecutionWord, CanonicalDescriptor, usize)>, RegionSetTermBuildRejection>
    {
        const CAP: usize = 39;
        let limit = max_cells.min(CAP);
        let mut heads = [ExecutionWord::nil(); CAP];
        let len = {
            let source = LiveB5Source::from_geometry(self, geometry)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            let mut count = 0_usize;
            let mut word = list_word;
            loop {
                match word
                    .decode()
                    .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
                {
                    DecodedExecutionWord::Nil => break count,
                    DecodedExecutionWord::Direct(reference)
                        if reference.kind() == DirectKind::Cons =>
                    {
                        if count == limit {
                            return Ok(None);
                        }
                        let (space, start, kind) = source
                            .direct_coordinate(reference, RelocationWordLocation::Root(0))
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        if kind != DirectKind::Cons {
                            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                        }
                        let head = source
                            .word(space, start)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                            .decode_execution()
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        let tail = source
                            .word(space, start + 1)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                            .decode_execution()
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        heads[count] = head;
                        count += 1;
                        word = tail;
                    }
                    DecodedExecutionWord::External(reference)
                        if reference.kind() == ExternalKind::Cons =>
                    {
                        if count == limit {
                            return Ok(None);
                        }
                        let Some(view) = term_ref::literal_area_object_view(
                            self,
                            &source,
                            reference,
                            ExternalKind::Cons,
                        )
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                        else {
                            return Ok(None);
                        };
                        if view.shape() != FragmentObjectShape::Cons || view.physical_words() != 2 {
                            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                        }
                        let location = RelocationWordLocation::Root(0);
                        let head = view
                            .public_value_at(0, location)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        let tail = view
                            .public_value_at(1, location)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        heads[count] = head;
                        count += 1;
                        word = tail;
                    }
                    DecodedExecutionWord::NonValue => {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    _ => return Ok(None),
                }
            }
        };
        if len == 0 {
            return Ok(Some((tail_word, geometry.descriptor, 0)));
        }
        let words = len * 2;
        let core = self
            .core
            .as_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.validate_geometry()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let descriptor = core.descriptor;
        if descriptor != geometry.descriptor {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let start = descriptor.young_len;
        let end = start
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end) {
            return Ok(None);
        }
        for index in start..end {
            if core
                .young
                .start(index)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                .shape
                != DirectStartShape::Vacant
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        let mut acc = tail_word;
        for (i, &head) in heads[..len].iter().enumerate() {
            let cell_start = start + i * 2;
            let pointer = core
                .young
                .pointer(cell_start)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            core.young.words[cell_start] = ObjectStorageWord::execution(head);
            core.young.words[cell_start + 1] = ObjectStorageWord::execution(acc);
            core.young
                .set_start(
                    cell_start,
                    DirectStartMetadata::heap(DirectStartShape::Cons),
                )
                .expect("admitted reversed cons start fits");
            core.young
                .set_start(
                    cell_start + 1,
                    DirectStartMetadata::heap(DirectStartShape::Interior),
                )
                .expect("admitted reversed cons tail fits");
            acc = ExecutionWord::direct(pointer, DirectKind::Cons)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        }
        core.descriptor = CanonicalDescriptor {
            young_len: end,
            ..descriptor
        };
        let mut stock = RegionSetHeapWordObservation::default();
        stock
            .include_cold(HeapObjectAge::Fresh, HeapObjectPlacement::Heap, words)
            .expect("appended reversed cons stock fits");
        core.add_heap_word_stock(stock);
        Ok(Some((acc, core.descriptor, words)))
    }

    pub(super) fn append_atom_codepoints_in_geometry(
        &mut self,
        geometry: &SegmentGeometry,
        atom_word: ExecutionWord,
    ) -> Result<Option<(ExecutionWord, CanonicalDescriptor, usize)>, RegionSetTermBuildRejection>
    {
        const CAP: usize = 64;
        let DecodedExecutionWord::Atom(index) = atom_word
            .decode()
            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
        else {
            return Ok(None);
        };
        let atom = crate::atom_registry::resolve(index)
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let mut chars = [0_i64; CAP];
        let mut len = 0_usize;
        for ch in atom.name().chars() {
            if len == CAP {
                return Ok(None);
            }
            chars[len] = i64::from(u32::from(ch));
            len += 1;
        }
        if len == 0 {
            return Ok(Some((ExecutionWord::nil(), geometry.descriptor, 0)));
        }
        let words = len * 2;
        let core = self
            .core
            .as_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.validate_geometry()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let descriptor = core.descriptor;
        if descriptor != geometry.descriptor {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let start = descriptor.young_len;
        let end = start
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end) {
            return Ok(None);
        }
        for index in start..end {
            if core
                .young
                .start(index)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                .shape
                != DirectStartShape::Vacant
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        let mut acc = ExecutionWord::nil();
        for (i, &cp) in chars[..len].iter().rev().enumerate() {
            let cell_start = start + i * 2;
            let pointer = core
                .young
                .pointer(cell_start)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            let head = ExecutionWord::small(cp)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            core.young.words[cell_start] = ObjectStorageWord::execution(head);
            core.young.words[cell_start + 1] = ObjectStorageWord::execution(acc);
            core.young
                .set_start(
                    cell_start,
                    DirectStartMetadata::heap(DirectStartShape::Cons),
                )
                .expect("admitted atom_to_list cons start fits");
            core.young
                .set_start(
                    cell_start + 1,
                    DirectStartMetadata::heap(DirectStartShape::Interior),
                )
                .expect("admitted atom_to_list cons tail fits");
            acc = ExecutionWord::direct(pointer, DirectKind::Cons)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        }
        core.descriptor = CanonicalDescriptor {
            young_len: end,
            ..descriptor
        };
        let mut stock = RegionSetHeapWordObservation::default();
        stock
            .include_cold(HeapObjectAge::Fresh, HeapObjectPlacement::Heap, words)
            .expect("appended atom_to_list cons stock fits");
        core.add_heap_word_stock(stock);
        Ok(Some((acc, core.descriptor, words)))
    }

    pub(super) fn append_setelement_in_geometry(
        &mut self,
        geometry: &SegmentGeometry,
        index_one_based: i64,
        tuple_word: ExecutionWord,
        value_word: ExecutionWord,
    ) -> Result<Option<(ExecutionWord, CanonicalDescriptor, usize)>, RegionSetTermBuildRejection>
    {
        const CAP: usize = 16;
        if index_one_based < 1 {
            return Ok(None);
        }
        let Some(target_idx) = usize::try_from(index_one_based - 1).ok() else {
            return Ok(None);
        };
        let mut fields = [ExecutionWord::nil(); CAP];
        let arity = {
            let source = LiveB5Source::from_geometry(self, geometry)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            match tuple_word
                .decode()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
            {
                DecodedExecutionWord::Direct(reference)
                    if reference.kind() == DirectKind::Boxed =>
                {
                    let (space, start, kind) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    if kind != DirectKind::Boxed {
                        return Ok(None);
                    }
                    let ObjectStorageControl::Header(header) = source
                        .word(space, start)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                        .decode_control()
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    if header.kind() != ObjectKind::Tuple {
                        return Ok(None);
                    }
                    let arity = usize::try_from(header.payload_words())
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    if arity == 0 || arity > CAP || target_idx >= arity {
                        return Ok(None);
                    }
                    for (slot, offset) in fields[..arity].iter_mut().zip(0..arity) {
                        *slot = source
                            .word(space, start + 1 + offset)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                            .decode_execution()
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    }
                    arity
                }
                DecodedExecutionWord::External(reference)
                    if reference.kind() == ExternalKind::Boxed =>
                {
                    let Some(view) = term_ref::literal_area_object_view(
                        self,
                        &source,
                        reference,
                        ExternalKind::Boxed,
                    )
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    else {
                        return Ok(None);
                    };
                    if view.shape() != FragmentObjectShape::Tuple || view.physical_words() < 2 {
                        return Ok(None);
                    }
                    let arity = view.physical_words() - 1;
                    if arity > CAP || target_idx >= arity {
                        return Ok(None);
                    }
                    let location = RelocationWordLocation::Root(0);
                    for (slot, offset) in fields[..arity].iter_mut().zip(0..arity) {
                        *slot = view
                            .public_value_at(1 + offset, location)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    }
                    arity
                }
                _ => return Ok(None),
            }
        };
        fields[target_idx] = value_word;
        let words = arity + 1;
        let core = self
            .core
            .as_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.validate_geometry()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let descriptor = core.descriptor;
        if descriptor != geometry.descriptor {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let start = descriptor.young_len;
        let end = start
            .checked_add(words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end) {
            return Ok(None);
        }
        for index in start..end {
            if core
                .young
                .start(index)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                .shape
                != DirectStartShape::Vacant
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
        let pointer = core
            .young
            .pointer(start)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let result = ExecutionWord::direct(pointer, DirectKind::Boxed)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.young.words[start] = ObjectStorageWord::header(ObjectKind::Tuple, arity as u64)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        for (offset, &field) in fields[..arity].iter().enumerate() {
            core.young.words[start + 1 + offset] = ObjectStorageWord::execution(field);
        }
        core.young
            .set_start(start, DirectStartMetadata::heap(DirectStartShape::Boxed))
            .expect("admitted setelement tuple start fits");
        for index in (start + 1)..end {
            core.young
                .set_start(index, DirectStartMetadata::heap(DirectStartShape::Interior))
                .expect("admitted setelement tuple interior fits");
        }
        core.descriptor = CanonicalDescriptor {
            young_len: end,
            ..descriptor
        };
        let mut stock = RegionSetHeapWordObservation::default();
        stock
            .include_cold(HeapObjectAge::Fresh, HeapObjectPlacement::Heap, words)
            .expect("appended setelement tuple stock fits");
        core.add_heap_word_stock(stock);
        Ok(Some((result, core.descriptor, words)))
    }

    pub(super) fn append_binary_part_in_geometry(
        &mut self,
        geometry: &SegmentGeometry,
        subject_word: ExecutionWord,
        byte_start: usize,
        byte_len: usize,
    ) -> Result<
        Option<(ExecutionWord, CanonicalDescriptor, usize, usize)>,
        RegionSetTermBuildRejection,
    > {
        enum PreparedPart {
            Inline {
                bytes: [u8; 64],
                byte_len: usize,
            },
            Leased {
                bit_len: u64,
                absolute_bit_start: u64,
                lease_word: ExecutionWord,
                slot_generation: u64,
            },
        }

        let Some(byte_end) = byte_start.checked_add(byte_len) else {
            return Ok(None);
        };
        let prepared = {
            let source = LiveB5Source::from_geometry(self, geometry)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            match subject_word
                .decode()
                .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?
            {
                DecodedExecutionWord::Direct(reference)
                    if reference.kind() == DirectKind::Boxed =>
                {
                    let (space, start, kind) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    if kind != DirectKind::Boxed {
                        return Ok(None);
                    }
                    let ObjectStorageControl::Header(header) = source
                        .word(space, start)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                        .decode_control()
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    if header.kind() != ObjectKind::Binary {
                        return Ok(None);
                    }
                    let window = source
                        .validate_binary_window(space, start, header)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    if window.active_writable_epoch.is_some() || !window.bit_len.is_multiple_of(8) {
                        return Ok(None);
                    }
                    let total_bytes = usize::try_from(window.bit_len / 8)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    if byte_end > total_bytes {
                        return Ok(None);
                    }
                    if byte_len <= 64 {
                        let mut bytes = [0_u8; 64];
                        if let Some(lease) = window.lease {
                            let Some(bit_start) = window.bit_start else {
                                return Ok(None);
                            };
                            if !bit_start.is_multiple_of(8) {
                                return Ok(None);
                            }
                            let (_, _, record) = source
                                .record_pointer(lease.slot_index)
                                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                            if record.binary_lease().writable_epoch != 0 {
                                return Ok(None);
                            }
                            let backing = record.binary_lease().owner.accessible_bytes();
                            let base = usize::try_from(bit_start / 8)
                                .ok()
                                .and_then(|b| b.checked_add(byte_start))
                                .ok_or(RegionSetTermBuildRejection::Capacity)?;
                            let slice = backing
                                .get(base..base + byte_len)
                                .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                            bytes[..byte_len].copy_from_slice(slice);
                        } else {
                            let mut all = [0_u8; 64];
                            let src_words = total_bytes.div_ceil(8);
                            for w in 0..src_words {
                                let raw = source
                                    .word(space, start + 3 + w)
                                    .map_err(|_| {
                                        RegionSetTermBuildRejection::OwnerStorageInvariant
                                    })?
                                    .raw()
                                    .to_be_bytes();
                                let dst_off = w * 8;
                                let copy_n = (total_bytes - dst_off).min(8);
                                all[dst_off..dst_off + copy_n].copy_from_slice(&raw[..copy_n]);
                            }
                            bytes[..byte_len].copy_from_slice(&all[byte_start..byte_end]);
                        }
                        PreparedPart::Inline { bytes, byte_len }
                    } else {
                        let (Some(lease), Some(window_bit_start)) =
                            (window.lease, window.bit_start)
                        else {
                            return Ok(None);
                        };
                        let (_, _, record) = source
                            .record_pointer(lease.slot_index)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        if record.binary_lease().writable_epoch != 0 {
                            return Ok(None);
                        }
                        let bit_offset = (byte_start as u64)
                            .checked_mul(8)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let absolute_bit_start = window_bit_start
                            .checked_add(bit_offset)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let bit_len = (byte_len as u64)
                            .checked_mul(8)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let one_based_slot = u32::try_from(lease.slot_index)
                            .ok()
                            .and_then(|s| s.checked_add(1))
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let lease_word =
                            ExecutionWord::external(ExternalKind::Boxed, one_based_slot, 0)
                                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        PreparedPart::Leased {
                            bit_len,
                            absolute_bit_start,
                            lease_word,
                            slot_generation: lease.slot_generation.get(),
                        }
                    }
                }
                DecodedExecutionWord::External(reference)
                    if reference.kind() == ExternalKind::Boxed && byte_len <= 64 =>
                {
                    let Some(view) = term_ref::literal_area_object_view(
                        self,
                        &source,
                        reference,
                        ExternalKind::Boxed,
                    )
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    else {
                        return Ok(None);
                    };
                    if view.shape() != FragmentObjectShape::Binary {
                        return Ok(None);
                    }
                    let binary = view
                        .area()
                        .joined_binary_semantic_view(view.root())
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    if binary.kind() != ObjectKind::Binary || !binary.bit_len().is_multiple_of(8) {
                        return Ok(None);
                    }
                    let total_bytes = usize::try_from(binary.bit_len() / 8)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    if byte_end > total_bytes {
                        return Ok(None);
                    }
                    let mut bytes = [0_u8; 64];
                    let mut copied = 0_usize;
                    while copied < byte_len {
                        let bit_start = ((byte_start + copied) as u64) * 8;
                        let (chunk, _) = binary
                            .chunk_bits(bit_start)
                            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                        let raw = chunk.to_be_bytes();
                        let copy_n = (byte_len - copied).min(8);
                        bytes[copied..copied + copy_n].copy_from_slice(&raw[..copy_n]);
                        copied += copy_n;
                    }
                    PreparedPart::Inline { bytes, byte_len }
                }
                _ => return Ok(None),
            }
        };

        let core = self
            .core
            .as_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.validate_geometry()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let descriptor = core.descriptor;
        if descriptor != geometry.descriptor {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let start = descriptor.young_len;
        match prepared {
            PreparedPart::Inline { bytes, byte_len } => {
                let data_words = byte_len.div_ceil(8);
                let physical_words = 3 + data_words;
                let stock_words = 2 + data_words;
                let end = start
                    .checked_add(physical_words)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end)
                {
                    return Ok(None);
                }
                for index in start..end {
                    if core
                        .young
                        .start(index)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                        .shape
                        != DirectStartShape::Vacant
                    {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    }
                }
                let pointer = core
                    .young
                    .pointer(start)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                let result = ExecutionWord::direct(pointer, DirectKind::Boxed)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                core.young.words[start] =
                    ObjectStorageWord::header(ObjectKind::Binary, stock_words as u64)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                core.young.words[start + 1] = ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE);
                core.young.words[start + 2] = ObjectStorageWord::from_raw((byte_len * 8) as u64);
                for w in 0..data_words {
                    let mut chunk = [0_u8; 8];
                    let src_off = w * 8;
                    let copy_n = (byte_len - src_off).min(8);
                    chunk[..copy_n].copy_from_slice(&bytes[src_off..src_off + copy_n]);
                    core.young.words[start + 3 + w] =
                        ObjectStorageWord::from_raw(u64::from_be_bytes(chunk));
                }
                core.young
                    .set_start(start, DirectStartMetadata::heap(DirectStartShape::Boxed))
                    .expect("admitted inline binary_part start fits");
                for index in (start + 1)..end {
                    core.young
                        .set_start(index, DirectStartMetadata::heap(DirectStartShape::Interior))
                        .expect("admitted inline binary_part interior fits");
                }
                core.descriptor = CanonicalDescriptor {
                    young_len: end,
                    ..descriptor
                };
                let mut stock = RegionSetHeapWordObservation::default();
                stock
                    .include_cold(HeapObjectAge::Fresh, HeapObjectPlacement::Heap, stock_words)
                    .expect("appended inline binary_part stock fits");
                core.add_heap_word_stock(stock);
                Ok(Some((
                    result,
                    core.descriptor,
                    physical_words,
                    ERL_SUB_BITS_WORDS,
                )))
            }
            PreparedPart::Leased {
                bit_len,
                absolute_bit_start,
                lease_word,
                slot_generation,
            } => {
                let physical_words = 6;
                let stock_words = 5;
                let end = start
                    .checked_add(physical_words)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end)
                {
                    return Ok(None);
                }
                for index in start..end {
                    if core
                        .young
                        .start(index)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                        .shape
                        != DirectStartShape::Vacant
                    {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    }
                }
                let pointer = core
                    .young
                    .pointer(start)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                let result = ExecutionWord::direct(pointer, DirectKind::Boxed)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                core.young.words[start] = ObjectStorageWord::header(ObjectKind::Binary, 5)
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                core.young.words[start + 1] = ObjectStorageWord::from_raw(BINARY_WINDOW_LEASED);
                core.young.words[start + 2] = ObjectStorageWord::from_raw(bit_len);
                core.young.words[start + 3] = ObjectStorageWord::from_raw(absolute_bit_start);
                core.young.words[start + 4] = ObjectStorageWord::execution(lease_word);
                core.young.words[start + 5] = ObjectStorageWord::from_raw(slot_generation);
                core.young
                    .set_start(start, DirectStartMetadata::heap(DirectStartShape::Boxed))
                    .expect("admitted leased binary_part start fits");
                for index in (start + 1)..end {
                    core.young
                        .set_start(index, DirectStartMetadata::heap(DirectStartShape::Interior))
                        .expect("admitted leased binary_part interior fits");
                }
                core.descriptor = CanonicalDescriptor {
                    young_len: end,
                    ..descriptor
                };
                let mut stock = RegionSetHeapWordObservation::default();
                stock
                    .include_cold(HeapObjectAge::Fresh, HeapObjectPlacement::Heap, stock_words)
                    .expect("appended leased binary_part stock fits");
                core.add_heap_word_stock(stock);
                Ok(Some((
                    result,
                    core.descriptor,
                    physical_words,
                    ERL_SUB_BITS_WORDS,
                )))
            }
        }
    }

    pub(super) fn append_ets_roots_list_in_geometry(
        &mut self,
        geometry: &SegmentGeometry,
        roots: &[crate::execution_word::persistent_map::PersistentRoot],
    ) -> Result<
        Option<(ExecutionWord, CanonicalDescriptor, usize, usize)>,
        RegionSetTermBuildRejection,
    > {
        use crate::execution_word::persistent_map::PersistentRootProjection;
        use crate::execution_word::structural_fragment::FragmentBinaryProjection;

        const MAX_BUCKET_OBJECTS: usize = 8;
        const MAX_TOTAL_WORDS: usize = 256;
        const MAX_DEPTH: usize = 8;

        fn measure_fragment_word(
            backing: &crate::execution_word::structural_fragment::FragmentBackingV1,
            word: FragmentStorageWord,
            depth: usize,
            total_words: &mut usize,
            stock_words: &mut usize,
        ) -> Result<bool, RegionSetTermBuildRejection> {
            match word
                .decode()
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            {
                DecodedFragmentStorageWord::Small(v) => {
                    ExecutionWord::small(v)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    Ok(true)
                }
                DecodedFragmentStorageWord::Atom(idx) => {
                    ExecutionWord::atom(idx)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    Ok(true)
                }
                DecodedFragmentStorageWord::Nil | DecodedFragmentStorageWord::EmptyTuple => {
                    Ok(true)
                }
                DecodedFragmentStorageWord::Local(reference) => {
                    let resolved = backing
                        .resolve_reference(reference)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    measure_fragment_object(backing, resolved, depth + 1, total_words, stock_words)
                }
                DecodedFragmentStorageWord::Header(_) => {
                    Err(RegionSetTermBuildRejection::OwnerStorageInvariant)
                }
            }
        }

        fn measure_fragment_object(
            backing: &crate::execution_word::structural_fragment::FragmentBackingV1,
            resolved: crate::execution_word::structural_fragment::ResolvedFragmentRoot,
            depth: usize,
            total_words: &mut usize,
            stock_words: &mut usize,
        ) -> Result<bool, RegionSetTermBuildRejection> {
            if depth > MAX_DEPTH {
                return Ok(false);
            }
            match resolved.shape() {
                FragmentObjectShape::Tuple => {
                    let fields = backing
                        .object_fields(resolved)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    if fields.len() > 16 {
                        return Ok(false);
                    }
                    ObjectStorageWord::header(ObjectKind::Tuple, fields.len() as u64)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    for &field in fields {
                        if !measure_fragment_word(backing, field, depth, total_words, stock_words)?
                        {
                            return Ok(false);
                        }
                    }
                    let n = 1 + fields.len();
                    *total_words = total_words.saturating_add(n);
                    *stock_words = stock_words.saturating_add(n);
                    Ok(*total_words <= MAX_TOTAL_WORDS)
                }
                FragmentObjectShape::Cons => {
                    let fields = backing
                        .object_fields(resolved)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    let [head_f, tail_f] = *fields else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    if !measure_fragment_word(backing, head_f, depth, total_words, stock_words)?
                        || !measure_fragment_word(backing, tail_f, depth, total_words, stock_words)?
                    {
                        return Ok(false);
                    }
                    *total_words = total_words.saturating_add(2);
                    *stock_words = stock_words.saturating_add(2);
                    Ok(*total_words <= MAX_TOTAL_WORDS)
                }
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                    let FragmentBinaryProjection::Inline {
                        kind,
                        bit_len,
                        data,
                    } = backing
                        .binary_projection(resolved)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    else {
                        return Ok(false);
                    };
                    if bit_len > BINARY_INLINE_BITS_LIMIT
                        || Some(data.len()) != usize::try_from(bit_len.div_ceil(64)).ok()
                    {
                        return Ok(false);
                    }
                    let payload_words = 2 + data.len();
                    let physical_words = 3 + data.len();
                    ObjectStorageWord::header(kind, payload_words as u64)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    *total_words = total_words.saturating_add(physical_words);
                    *stock_words = stock_words.saturating_add(payload_words);
                    Ok(*total_words <= MAX_TOTAL_WORDS)
                }
                _ => Ok(false),
            }
        }

        fn emit_fragment_word(
            young: &mut super::physical::DirectBuffer,
            cursor: &mut usize,
            backing: &crate::execution_word::structural_fragment::FragmentBackingV1,
            word: FragmentStorageWord,
        ) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
            match word
                .decode()
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            {
                DecodedFragmentStorageWord::Small(v) => ExecutionWord::small(v)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant),
                DecodedFragmentStorageWord::Atom(idx) => ExecutionWord::atom(idx)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant),
                DecodedFragmentStorageWord::Nil => Ok(ExecutionWord::nil()),
                DecodedFragmentStorageWord::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
                DecodedFragmentStorageWord::Local(reference) => {
                    let resolved = backing
                        .resolve_reference(reference)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    emit_fragment_object(young, cursor, backing, resolved)
                }
                DecodedFragmentStorageWord::Header(_) => {
                    Err(RegionSetTermBuildRejection::OwnerStorageInvariant)
                }
            }
        }

        fn emit_fragment_object(
            young: &mut super::physical::DirectBuffer,
            cursor: &mut usize,
            backing: &crate::execution_word::structural_fragment::FragmentBackingV1,
            resolved: crate::execution_word::structural_fragment::ResolvedFragmentRoot,
        ) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
            match resolved.shape() {
                FragmentObjectShape::Tuple => {
                    let fields = backing
                        .object_fields(resolved)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    let mut built = [ExecutionWord::nil(); 16];
                    for (slot, &field) in built[..fields.len()].iter_mut().zip(fields.iter()) {
                        *slot = emit_fragment_word(young, cursor, backing, field)?;
                    }
                    let abs = *cursor;
                    *cursor += 1 + fields.len();
                    young.words[abs] =
                        ObjectStorageWord::header(ObjectKind::Tuple, fields.len() as u64)
                            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    young
                        .set_start(abs, DirectStartMetadata::heap(DirectStartShape::Boxed))
                        .expect("admitted ETS tuple start fits");
                    for (i, &w) in built[..fields.len()].iter().enumerate() {
                        young.words[abs + 1 + i] = ObjectStorageWord::execution(w);
                        young
                            .set_start(
                                abs + 1 + i,
                                DirectStartMetadata::heap(DirectStartShape::Interior),
                            )
                            .expect("admitted ETS tuple field fits");
                    }
                    let ptr = young
                        .pointer(abs)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    ExecutionWord::direct(ptr, DirectKind::Boxed)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)
                }
                FragmentObjectShape::Cons => {
                    let fields = backing
                        .object_fields(resolved)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    let [head_f, tail_f] = *fields else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    let head_w = emit_fragment_word(young, cursor, backing, head_f)?;
                    let tail_w = emit_fragment_word(young, cursor, backing, tail_f)?;
                    let abs = *cursor;
                    *cursor += 2;
                    young.words[abs] = ObjectStorageWord::execution(head_w);
                    young.words[abs + 1] = ObjectStorageWord::execution(tail_w);
                    young
                        .set_start(abs, DirectStartMetadata::heap(DirectStartShape::Cons))
                        .expect("admitted ETS cons start fits");
                    young
                        .set_start(
                            abs + 1,
                            DirectStartMetadata::heap(DirectStartShape::Interior),
                        )
                        .expect("admitted ETS cons tail fits");
                    let ptr = young
                        .pointer(abs)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    ExecutionWord::direct(ptr, DirectKind::Cons)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)
                }
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => {
                    let FragmentBinaryProjection::Inline {
                        kind,
                        bit_len,
                        data,
                    } = backing
                        .binary_projection(resolved)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    else {
                        return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                    };
                    let payload_words = 2 + data.len();
                    let physical_words = 3 + data.len();
                    let abs = *cursor;
                    *cursor += physical_words;
                    young.words[abs] = ObjectStorageWord::header(kind, payload_words as u64)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    young.words[abs + 1] = ObjectStorageWord::from_raw(BINARY_WINDOW_INLINE);
                    young.words[abs + 2] = ObjectStorageWord::from_raw(bit_len);
                    young
                        .set_start(abs, DirectStartMetadata::heap(DirectStartShape::Boxed))
                        .expect("admitted ETS binary start fits");
                    young
                        .set_start(
                            abs + 1,
                            DirectStartMetadata::heap(DirectStartShape::Interior),
                        )
                        .expect("admitted ETS binary window fits");
                    young
                        .set_start(
                            abs + 2,
                            DirectStartMetadata::heap(DirectStartShape::Interior),
                        )
                        .expect("admitted ETS binary bit_len fits");
                    for (i, w) in data.iter().enumerate() {
                        young.words[abs + 3 + i] =
                            ObjectStorageWord::from_raw(w.scalar_payload_bits());
                        young
                            .set_start(
                                abs + 3 + i,
                                DirectStartMetadata::heap(DirectStartShape::Interior),
                            )
                            .expect("admitted ETS binary payload fits");
                    }
                    let ptr = young
                        .pointer(abs)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    ExecutionWord::direct(ptr, DirectKind::Boxed)
                        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)
                }
                _ => Err(RegionSetTermBuildRejection::OwnerStorageInvariant),
            }
        }

        if roots.is_empty() {
            return Ok(Some((ExecutionWord::nil(), geometry.descriptor, 0, 0)));
        }
        if roots.len() > MAX_BUCKET_OBJECTS {
            return Ok(None);
        }

        let mut total_words = 0usize;
        let mut stock_words = 0usize;
        for root in roots {
            match root
                .project()
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            {
                PersistentRootProjection::Inline(imm) => {
                    if let Some(v) = imm.as_small() {
                        ExecutionWord::small(v)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    } else if imm.as_atom().is_some() || imm.is_nil() || imm.is_empty_tuple() {
                    } else {
                        return Ok(None);
                    }
                }
                PersistentRootProjection::Fragment { backing, resolved } => {
                    if !measure_fragment_object(
                        backing,
                        resolved,
                        0,
                        &mut total_words,
                        &mut stock_words,
                    )? {
                        return Ok(None);
                    }
                }
                PersistentRootProjection::NestedMap => {
                    return Ok(None);
                }
            }
        }
        let cons_words = 2 * roots.len();
        total_words = total_words.saturating_add(cons_words);
        stock_words = stock_words.saturating_add(cons_words);
        if total_words > MAX_TOTAL_WORDS {
            return Ok(None);
        }

        let core = self
            .core
            .as_mut()
            .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        core.validate_geometry()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        let descriptor = core.descriptor;
        if descriptor != geometry.descriptor {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let base_start = descriptor.young_len;
        let Some(end) = base_start.checked_add(total_words) else {
            return Ok(None);
        };
        if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end) {
            return Ok(None);
        }
        for index in base_start..end {
            if core
                .young
                .start(index)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                .shape
                != DirectStartShape::Vacant
            {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }

        let mut cursor = base_start;
        let mut obj_words = [ExecutionWord::nil(); MAX_BUCKET_OBJECTS];
        for (slot, root) in obj_words[..roots.len()].iter_mut().zip(roots.iter()) {
            let word = match root
                .project()
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
            {
                PersistentRootProjection::Inline(imm) => {
                    if let Some(v) = imm.as_small() {
                        ExecutionWord::small(v)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    } else if let Some(atom) = imm.as_atom() {
                        let idx = crate::atom_registry::intern(atom.as_str()).index();
                        ExecutionWord::atom(idx)
                            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?
                    } else if imm.is_nil() {
                        ExecutionWord::nil()
                    } else {
                        ExecutionWord::empty_tuple()
                    }
                }
                PersistentRootProjection::Fragment { backing, resolved } => {
                    emit_fragment_object(&mut core.young, &mut cursor, backing, resolved)?
                }
                PersistentRootProjection::NestedMap => {
                    return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
                }
            };
            *slot = word;
        }
        let mut acc = ExecutionWord::nil();
        for &obj_w in obj_words[..roots.len()].iter().rev() {
            let abs = cursor;
            cursor += 2;
            core.young.words[abs] = ObjectStorageWord::execution(obj_w);
            core.young.words[abs + 1] = ObjectStorageWord::execution(acc);
            core.young
                .set_start(abs, DirectStartMetadata::heap(DirectStartShape::Cons))
                .expect("admitted ETS bucket cons start fits");
            core.young
                .set_start(
                    abs + 1,
                    DirectStartMetadata::heap(DirectStartShape::Interior),
                )
                .expect("admitted ETS bucket cons tail fits");
            let ptr = core
                .young
                .pointer(abs)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            acc = ExecutionWord::direct(ptr, DirectKind::Cons)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        }
        debug_assert_eq!(cursor, end);
        core.descriptor = CanonicalDescriptor {
            young_len: end,
            ..descriptor
        };
        let mut stock = RegionSetHeapWordObservation::default();
        stock
            .include_cold(HeapObjectAge::Fresh, HeapObjectPlacement::Heap, stock_words)
            .expect("appended ETS bucket stock fits");
        core.add_heap_word_stock(stock);
        Ok(Some((acc, core.descriptor, total_words, stock_words)))
    }

    pub(super) fn append_float_in_geometry(
        &mut self,
        geometry: &SegmentGeometry,
        value: f64,
    ) -> Result<Option<(ExecutionWord, CanonicalDescriptor)>, RegionSetTermBuildRejection> {
        let float_desc = ResidentFloatDescriptor::new(value)
            .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        let (descriptor, cold_end, publication, index, generation, exported_root) = {
            let source = LiveB5Source::from_geometry(self, geometry)
                .map_err(map_term_build_relocation_rejection)?;
            if !collection::direct_tail_fits(source.descriptor, source.descriptor.young_len) {
                return Ok(None);
            }
            let Some(cold_slots) =
                prepare_cold_slot_append(&source, 1).map_err(map_term_build_build_rejection)?
            else {
                return Ok(None);
            };
            let index = cold_slots.indices[0];
            let generation = source
                .core
                .cold
                .get(index)
                .map_or(DescriptorSlotGeneration::INITIAL, |slot| slot.generation);
            let one_based = index
                .checked_add(1)
                .and_then(|index| u32::try_from(index).ok())
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let word = ExecutionWord::external(ExternalKind::Boxed, one_based, 0)
                .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
            (
                source.descriptor,
                cold_slots.cold_len,
                source.marker().pin_receipt(),
                index,
                generation,
                word,
            )
        };
        let mut records = [(
            DescriptorRecordPlan {
                kind: DescriptorRecordKind::ResidentFloat,
                index,
            },
            Some(PreparedTermBuildTailRecord::Resident(ColdRecord::Float(
                float_desc,
            ))),
            ColdDescriptorSlot {
                generation,
                age: HeapObjectAge::Fresh,
                placement: HeapObjectPlacement::Heap,
            },
        )];
        self.commit_prepared_term_tail(PreparedTermBuildTail {
            placement: HeapObjectPlacement::Heap,
            publication,
            descriptor,
            young_end: descriptor.young_len,
            cold_end,
            words: &[][..],
            starts: PreparedTermTailStarts::Borrowed(&[]),
            records: &mut records,
        });
        let published = self
            .current_descriptor()
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        Ok(Some((exported_root, published)))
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
        if end > descriptor.young_capacity || !collection::direct_tail_fits(descriptor, end) {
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
        let pointer =
            destination_direct_pointer(source.core, DirectSpace::Young, descriptor.young_len)
                .map_err(|rejection| map_term_build_relocation_rejection(rejection.into()))?;
        let result = ExecutionWord::direct(pointer, DirectKind::Boxed)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        Ok(Some(PreparedSingleTupleTail {
            placement: HeapObjectPlacement::Heap,
            publication: source.marker().pin_receipt(),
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
        let initialized = initialized.as_ref();
        self.commit_single_tuple_tail_with(stage, initialized.len(), binary_base, |core, start| {
            core.young.words[start..start + initialized.len()].copy_from_slice(initialized);
        })
    }

    pub(super) fn commit_single_tuple_tail_with(
        &mut self,
        stage: PreparedSingleTupleTail,
        words: usize,
        binary_base: RegionSetFragmentInstallVHeapBase,
        copy: impl FnOnce(&mut RegionSetCore, usize),
    ) -> RegionSetTermBuildCommit {
        let core = self
            .core
            .as_mut()
            .expect("a staged tuple retains its owner");
        assert!(
            core.marker.same_domain(&stage.publication)
                && core.marker.generation() == stage.publication.generation()
                && core.marker.epoch() == stage.publication.epoch(),
            "a staged tuple joins its original publication"
        );
        assert_eq!(core.descriptor, stage.descriptor);
        assert_eq!(words, stage.end - stage.descriptor.young_len);
        assert!(stage.end <= core.descriptor.young_capacity);
        core.validate_geometry()
            .expect("a staged tuple retains its admitted buffers");
        copy(core, stage.descriptor.young_len);
        for index in stage.descriptor.young_len..stage.end {
            let shape = if index == stage.descriptor.young_len {
                DirectStartShape::Boxed
            } else {
                DirectStartShape::Interior
            };
            core.young
                .set_start(
                    index,
                    DirectStartMetadata::allocated(shape, stage.placement),
                )
                .expect("a staged tuple retains its admitted starts");
        }
        core.descriptor = CanonicalDescriptor {
            young_len: stage.end,
            young_fragment_words: stage.descriptor.young_fragment_words
                + if stage.placement == HeapObjectPlacement::Fragment {
                    words
                } else {
                    0
                },
            ..stage.descriptor
        };
        let mut stock = RegionSetHeapWordObservation::default();
        stock
            .include_cold(HeapObjectAge::Fresh, stage.placement, words)
            .expect("appended tuple word stock fits");
        core.add_heap_word_stock(stock);
        RegionSetTermBuildCommit {
            cohort_outputs: None,
            rewritten_existing_roots: None,
            exported_root: stage.result,
            constructed_objects: 1,
            constructed_words: words,
            allocation_words: words,
            fragment_words: if stage.placement == HeapObjectPlacement::Fragment {
                words
            } else {
                0
            },
            fragment_span: None,
            replacement_young_binary_words: binary_base.young_binary_words,
            replacement_old_binary_words: binary_base.old_binary_words,
            retirement_incident: false,
        }
    }

    /// Publish an already checked tail with no allocation or refusal afterward.
    pub(super) fn commit_prepared_term_tail<
        Words: AsRef<[ObjectStorageWord]>,
        Records: AsMut<[PreparedTermTailRecord]>,
    >(
        &mut self,
        tail: PreparedTermBuildTail<'_, Words, Records>,
    ) {
        self.try_commit_prepared_term_tail(tail)
            .expect("a prepared tail retains its admitted geometry");
    }

    // Prototype a direct physical discharge of an already sealed cursor-only
    // recipe. The evaluator and portable plan remain the original authorities;
    // unsupported values or capacity misses use their ordinary graph installer.
    fn prepare_single_match_context_tail(
        &self,
        lease: &SchedulerTermLease,
        plan: &GraphTermBuildPlan,
        qualified: &QualifiedBinaryMatchSource<'_, '_>,
        binary_base: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        Option<(PreparedTermBuildTail<'static>, RegionSetTermBuildCommit)>,
        RegionSetTermBuildRejection,
    > {
        let [
            TermBuildNode::MatchContext {
                source: value,
                expected: Some(MatchContextSourceExpectation::Leased(expected)),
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
                        | TermBuildValue::EmptyTuple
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
        let cold_slots =
            match prepare_cold_slot_append(source, 1).map_err(map_term_build_build_rejection)? {
                Some(slots) => slots,
                None => return Ok(None),
            };
        let slot_index = cold_slots.indices[0];
        let cold_end = cold_slots.cold_len;
        let kind = DescriptorRecordKind::ResidentMatchContext;
        let record_plan = DescriptorRecordPlan {
            kind,
            index: slot_index,
        };
        let slot = ColdDescriptorSlot {
            generation: source
                .core
                .cold
                .get(slot_index)
                .map_or(DescriptorSlotGeneration::INITIAL, |slot| slot.generation),
            age: HeapObjectAge::Fresh,
            placement: HeapObjectPlacement::Heap,
        };
        let context_word = ExecutionWord::external(
            ExternalKind::Boxed,
            u32::try_from(slot_index + 1).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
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
                Some(TermBuildValue::EmptyTuple) => ExecutionWord::empty_tuple(),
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
                ColdRecord::MatchContext(record),
            )),
            slot,
        ));
        Ok(Some((
            PreparedTermBuildTail {
                placement: HeapObjectPlacement::Heap,
                publication: source.marker().pin_receipt(),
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
                fragment_words: 0,
                fragment_span: None,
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
        let cursor = prepared_source
            .as_ref()
            .ok()
            .and_then(|source| source.as_ref())
            .and_then(|source| source.original_context_cursor);
        let portable = match prepare(prepared_source) {
            Ok(PreparedResidentBinaryMatchCompletion::Build(plan)) => plan.into_transaction_plan(),
            Ok(PreparedResidentBinaryMatchCompletion::NoBuild) => return Ok(Ok(None)),
            Ok(PreparedResidentBinaryMatchCompletion::ScalarCursor(position)) => {
                let (_, end) = cursor.ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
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
            && let TermBuildPlanRecipe::Graph(graph) = &portable.recipe
            && let Some((tail, commit)) =
                self.prepare_single_match_context_tail(lease, graph, qualified, base)?
        {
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
        let stage = if let PreparedTermBuildRecipe::Graph(graph) = &mut plan.recipe {
            if Self::term_tail_plan_supported(&roots, graph) {
                Self::prepare_term_tail_in_source(
                    lease,
                    &roots,
                    graph,
                    base,
                    &source,
                    qualified.as_ref(),
                    None,
                )?
            } else {
                None
            }
        } else {
            None
        };
        match stage {
            Some(stage) => {
                let PreparedTermBuildRecipe::Graph(graph) = &mut plan.recipe else {
                    unreachable!()
                };
                Ok(Ok(Some(Ok(
                    self.finish_prepared_term_tail_stage(graph, base, stage)
                ))))
            }
            None => {
                if let PreparedTermBuildRecipe::Graph(graph) = &mut plan.recipe
                    && let Some(words) = graph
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
            let PreparedTermBuildRecipe::Graph(graph) = &mut plan.recipe else {
                let PreparedTermBuildRecipe::Leaf(leaf) = &mut plan.recipe else {
                    unreachable!()
                };
                return match core::mem::replace(
                    &mut leaf.value,
                    PreparedTermBuildLeafValue::Inline(ExecutionWord::nil()),
                ) {
                    PreparedTermBuildLeafValue::Inline(word) => {
                        leaf.value = PreparedTermBuildLeafValue::Inline(word);
                        Ok(Some(RegionSetTermBuildCommit {
                            cohort_outputs: None,
                            rewritten_existing_roots: None,
                            exported_root: word,
                            constructed_objects: 0,
                            constructed_words: 0,
                            allocation_words: 0,
                            fragment_words: 0,
                            fragment_span: None,
                            replacement_young_binary_words: base.young_binary_words,
                            replacement_old_binary_words: base.old_binary_words,
                            retirement_incident: false,
                        }))
                    }
                    PreparedTermBuildLeafValue::Cold(cold) => {
                        let mut node = cold.into_node();
                        let result = self.try_install_cold_leaf_tail(
                            lease,
                            &mut node,
                            leaf.allocation_words,
                            leaf.message_purpose,
                            base,
                        );
                        leaf.value = PreparedTermBuildLeafValue::Cold(
                            TermBuildColdLeaf::from_node(node).unwrap_or_else(|_| {
                                unreachable!("the cold leaf retains its family")
                            }),
                        );
                        result
                    }
                };
            };
            if graph.active_writable_alias.is_some() {
                return Ok(None);
            }
            if let Some(commit) =
                self.try_install_prepared_single_tuple(local_roots, graph, base)?
            {
                return Ok(Some(commit));
            }
            if graph.cohort_outputs.is_none()
                && !graph.nodes.is_empty()
                && graph.nodes.len() <= 64
                && graph.cold_descriptors == 0
                && graph.young_binary_words == 0
                && graph
                    .nodes
                    .iter()
                    .all(|node| matches!(node, TermBuildNode::Cons { .. }))
                && let Some(commit) =
                    self.try_install_prepared_cons_graph(lease, local_roots, graph, base)?
            {
                return Ok(Some(commit));
            }
            self.try_install_prepared_term_tail(lease, local_roots, graph, base)
        })();
        if !matches!(&attempt, Ok(Some(_)))
            && let PreparedTermBuildRecipe::Graph(graph) = &mut plan.recipe
            && let Some(words) = graph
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
        if matches!(
            &plan.recipe,
            PreparedTermBuildRecipe::Leaf(PreparedTermBuildLeaf {
                value: PreparedTermBuildLeafValue::Cold(TermBuildColdLeaf::Pid { .. }),
                ..
            })
        ) {
            return self.try_install_prepared_term_tail_build(lease, &[], plan, binary_base);
        }
        let qualification = (|| {
            self.root_scan_identity(lease)
                .map_err(RegionSetTermBuildRejection::TermDomain)?;
            let PreparedTermBuildRecipe::Graph(graph) = &plan.recipe else {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            };
            if graph.young_binary_words != 0
                || graph.direct_words != 0
                || graph.cold_descriptors != 1
                || !matches!(graph.nodes.as_slice(), [TermBuildNode::Pid { .. }])
                || !matches!(
                    graph.values.get(graph.root),
                    Some(PreparedTermBuildValue::Node(0))
                )
                || graph.values.iter().any(|value| {
                    matches!(
                        value,
                        PreparedTermBuildValue::ExistingRoot(_)
                            | PreparedTermBuildValue::ImportedRole(_)
                    )
                })
                || graph.active_writable_alias.is_some()
            {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_term_build_relocation_rejection)?;
            validate_term_build_identities(&source, &graph.nodes)
        })();
        if let Err(rejection) = qualification {
            return Err((plan, rejection));
        }
        let PreparedTermBuildRecipe::Graph(graph) = &mut plan.recipe else {
            unreachable!()
        };
        match self.try_install_prepared_term_tail(lease, &[], graph, binary_base) {
            Ok(Some(commit)) => Ok(Ok(commit)),
            Ok(None) => Ok(Err(plan)),
            Err(rejection) => Err((plan, rejection)),
        }
    }

    /// Return `true` when vacant cold-descriptor and direct-tail capacity can
    /// absorb one rootless PID leaf without moving or growing this owner.
    #[doc(hidden)]
    pub fn has_vacant_rootless_pid_capacity(&self, lease: &SchedulerTermLease) -> bool {
        if self.root_scan_identity(lease).is_err() {
            return false;
        }
        let Ok(source) = LiveB5Source::open_region_set_detach(self) else {
            return false;
        };
        collection::direct_tail_fits(source.descriptor, source.descriptor.young_len)
            && matches!(prepare_cold_slot_append(&source, 1), Ok(Some(_)))
    }

    /// Return `true` when vacant young direct-word capacity can absorb a
    /// bounded cons plan of `direct_words` without moving or growing this owner.
    #[doc(hidden)]
    pub fn has_vacant_bounded_cons_capacity(
        &self,
        lease: &SchedulerTermLease,
        direct_words: usize,
    ) -> bool {
        if self.root_scan_identity(lease).is_err() {
            return false;
        }
        let Ok(source) = LiveB5Source::open_region_set_detach(self) else {
            return false;
        };
        matches!(
            Self::has_cons_build_capacity(&source, direct_words),
            Ok(true)
        )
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
        let PreparedTermBuildRecipe::Graph(graph) = &plan.recipe else {
            return Ok(None);
        };
        self.try_install_prepared_cons_graph(lease, local_roots, graph, binary_vheap_base)
    }

    fn try_install_prepared_cons_graph(
        &mut self,
        lease: &SchedulerTermLease,
        local_roots: &[ExecutionWord],
        plan: &PreparedGraphTermBuild,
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
        let PreparedTermBuildRecipe::Graph(graph) = &plan.recipe else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        self.install_prepared_cons_graph_growing(lease, existing_roots, graph, binary_vheap_base)
    }

    fn install_prepared_cons_graph_growing(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        plan: &PreparedGraphTermBuild,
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
        let needed = descriptor
            .young_len
            .checked_add(plan.direct_words)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let capacity = if needed > descriptor.young_capacity {
            Self::term_build_growth_capacity(descriptor, plan.direct_words)?
        } else {
            descriptor.young_capacity
        };
        let old_capacity = collection::physical_old_capacity(
            descriptor.old_capacity,
            descriptor.old_len,
            capacity,
        )
        .map_err(map_term_build_relocation_rejection)?;
        if capacity == descriptor.young_capacity && old_capacity == descriptor.old_capacity {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        let work = existing_roots
            .len()
            .saturating_add(descriptor.young_len)
            .saturating_add(descriptor.old_len)
            .saturating_add(descriptor.cold_len);
        let (grown_roots, growth_retirement_incident) = self.with_owned(|owner| {
            match owner.grow_stopped_inner(
                Some(lease),
                existing_roots,
                B5Growth {
                    young_capacity: capacity,
                    old_capacity,
                    cold_capacity: descriptor.cold_capacity,
                },
                RelocationFaultSelector::default(),
            ) {
                Ok(grown) => (
                    grown.owner,
                    Ok((grown.roots, grown.retirement_incident.is_some())),
                ),
                Err(failure) => (
                    failure.owner,
                    Err(map_term_build_relocation_rejection(failure.rejection)),
                ),
            }
        })?;
        let result = self
            .resolve_cons_append_pairs(&grown_roots, plan, &mut pairs)
            .expect("validated geometric growth reserves every bounded cons dependency");
        let mut commit = self.commit_cons_append_pairs(pairs, result, binary_vheap_base);
        commit.rewritten_existing_roots = Some(grown_roots);
        commit.retirement_incident = growth_retirement_incident;
        Ok((commit, work))
    }

    fn validate_bounded_cons_plan<'owner>(
        &'owner self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        plan: &PreparedGraphTermBuild,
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
        if end > source.descriptor.young_capacity
            || !collection::direct_tail_fits(source.descriptor, end)
        {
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
        plan: &PreparedGraphTermBuild,
        pairs: &mut Vec<(ExecutionWord, ExecutionWord)>,
    ) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_term_build_relocation_rejection)?;
        Self::resolve_cons_append_pairs_in_source(&source, roots, plan, pairs)
    }

    fn resolve_cons_append_pairs_in_source(
        source: &LiveB5Source<'_>,
        roots: &[ExecutionWord],
        plan: &PreparedGraphTermBuild,
        pairs: &mut Vec<(ExecutionWord, ExecutionWord)>,
    ) -> Result<ExecutionWord, RegionSetTermBuildRejection> {
        let resolve = |value: usize| match plan.values[value] {
            PreparedTermBuildValue::ExistingRoot(index) => Ok(roots[index]),
            PreparedTermBuildValue::Inline(word) => Ok(word),
            PreparedTermBuildValue::Node(index) => {
                let pointer = destination_direct_pointer(
                    source.core,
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
            fragment_words: 0,
            fragment_span: None,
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
