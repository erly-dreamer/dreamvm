//! Safe detach planning: direct plans, hybrid materialization and root batches.

#![forbid(unsafe_code)]

use super::*;

impl RegionSetDetachManifestMode {
    pub(super) const fn id(self) -> NonZeroU32 {
        match self {
            Self::ExternalRef { manifest_id }
            | Self::ExternalPort { manifest_id }
            | Self::ExternalPid { manifest_id }
            | Self::Resource { manifest_id }
            | Self::Magic { manifest_id }
            | Self::PersistentMap { manifest_id } => manifest_id,
        }
    }
}

impl RegionSetDetachNode {
    pub(super) fn is_literal(
        &self,
        source: &LiveB5Source<'_>,
    ) -> Result<bool, RegionSetFragmentDetachRejection> {
        if source
            .literal_origins
            .iter()
            .any(|origin| self.selection.resident_word().ok() == Some(origin.word))
        {
            return Ok(true);
        }
        let RegionSetDetachCoordinate::Descriptor {
            slot_index,
            slot_generation,
            ..
        } = self.coordinate
        else {
            return Ok(false);
        };
        let (slot, plan, record) = source
            .record_pointer(slot_index)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        if slot.generation != slot_generation {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
            let DecodedExecutionWord::External(reference) = self
                .selection
                .resident_word()?
                .decode()
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
            else {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            };
            source
                .literal_area_binding(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            return Ok(true);
        }
        if plan.kind == DescriptorRecordKind::ResidentFun {
            let fun = record.fun();
            fun.validate_marker(source.marker())
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            // OTP exports are global literals. Persistent insertion copies
            // each encountered shell even though ordinary creation costs zero.
            return Ok(fun.carrier == FunCarrier::GlobalExport);
        }
        Ok(false)
    }

    /// Read one actual owning field without reconstructing an intermediate
    /// heap or replacing original literal selections with scalar values.
    pub(super) fn field_word(
        &self,
        source: &LiveB5Source<'_>,
        field: usize,
    ) -> Result<(ExecutionWord, RelocationWordLocation), RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        if field >= self.field_count {
            return Err(invalid());
        }
        match self.coordinate {
            RegionSetDetachCoordinate::Direct { space, index } => {
                if self.shape == FragmentObjectShape::FlatMap {
                    let (pair_count, keys_tuple) = direct_flat_map_shape(source, space, index)?;
                    if self.field_count != pair_count + 1 {
                        return Err(invalid());
                    }
                    let field_index = if field == 0 {
                        index + 2
                    } else {
                        index
                            .checked_add(2)
                            .and_then(|base| base.checked_add(field))
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?
                    };
                    let word = if field == 0 {
                        keys_tuple
                    } else {
                        source
                            .word(space, field_index)
                            .map_err(|_| invalid())?
                            .decode_execution()
                            .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?
                    };
                    if field != 0
                        && source.start(space, field_index).map_err(|_| invalid())?
                            != DirectStartShape::Interior
                    {
                        return Err(invalid());
                    }
                    return Ok((
                        word,
                        RelocationWordLocation::Direct {
                            space,
                            index: field_index,
                        },
                    ));
                }
                let first = index
                    .checked_add(usize::from(self.shape == FragmentObjectShape::Tuple))
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                let index = first
                    .checked_add(field)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                let word = source
                    .word(space, index)
                    .map_err(|_| invalid())?
                    .decode_execution()
                    .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?;
                Ok((word, RelocationWordLocation::Direct { space, index }))
            }
            RegionSetDetachCoordinate::Descriptor {
                slot_index,
                slot_generation,
                ..
            } => {
                let (slot, plan, record) =
                    source.record_pointer(slot_index).map_err(|_| invalid())?;
                if slot.generation != slot_generation {
                    return Err(invalid());
                }
                let location = RelocationWordLocation::DescriptorChild {
                    one_based_slot: NonZeroU32::new(
                        u32::try_from(slot_index + 1)
                            .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                    )
                    .ok_or_else(invalid)?,
                    index: field,
                };
                let word = {
                    let children = match plan.kind {
                        DescriptorRecordKind::ResidentFun => &record.fun().children.slots,
                        DescriptorRecordKind::ResidentFlatMap => &record.flat_map().children.slots,
                        DescriptorRecordKind::ResidentNativeRecord => {
                            &record.native_record().children.slots
                        }
                        _ => return Err(invalid()),
                    };
                    *children.get(field).ok_or_else(invalid)?
                };
                Ok((word, location))
            }
            RegionSetDetachCoordinate::Fragment { .. }
            | RegionSetDetachCoordinate::OriginalMap(_) => Err(invalid()),
        }
    }

    pub(super) fn direct_coordinate(
        &self,
    ) -> Result<(DirectSpace, usize), RegionSetFragmentDetachRejection> {
        match self.coordinate {
            RegionSetDetachCoordinate::Direct { space, index } => Ok((space, index)),
            RegionSetDetachCoordinate::Descriptor { .. }
            | RegionSetDetachCoordinate::Fragment { .. }
            | RegionSetDetachCoordinate::OriginalMap(_) => {
                Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
            }
        }
    }
}

impl RegionSetFragmentDetachCancellation {
    /// Retire every immutable source outside the former execution scope.
    ///
    /// # Errors
    /// Returns the first retirement panic after all other sources retire.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            maps,
            current_store,
            current_key,
            current_value,
            bindings,
            route_plan,
            hybrid_bindings,
            replacements,
            detached_roots,
        } = self;
        let mut incident = None;
        let mut record = |result: std::thread::Result<()>| {
            if let Err(error) = result {
                if incident.is_none() {
                    incident = Some(error);
                } else if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(error)))
                {
                    core::mem::forget(payload);
                }
            }
        };
        macro_rules! retire {
            ($value:expr) => {
                record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop($value),
                )));
            };
        }
        for map in maps {
            retire!(map);
        }
        retire!(current_key);
        retire!(current_value);
        retire!(current_store);
        retire!(route_plan);
        if let Some(bindings) = bindings {
            record(bindings.retire());
        }
        for bindings in hybrid_bindings {
            record(bindings.retire());
        }
        for replacement in replacements {
            retire!(replacement.store);
        }
        for (_, root) in detached_roots {
            retire!(root);
        }
        incident.map_or(Ok(()), Err)
    }
}

impl RegionSetFragmentDetachSession {
    /// Withdraw immutable partial outputs before dropping execution seats.
    /// This consumes the transaction without resolving a source or allocating.
    ///
    /// # Panics
    /// Panics if admitted retirement capacity or private semantic workspace
    /// invariants are violated.
    #[must_use]
    pub fn into_cancellation(self) -> RegionSetFragmentDetachCancellation {
        let Self {
            identity: _,
            roots: _,
            traversal,
            hybrid,
            mut cancellation_maps,
        } = self;
        for mut node in traversal.nodes {
            if let Some(map) = node.persistent_map.take() {
                assert!(cancellation_maps.len() < cancellation_maps.capacity());
                cancellation_maps.push(map);
            }
        }
        let mut current_store = None;
        let mut current_key = None;
        let mut current_value = None;
        let mut bindings = None;
        let mut route_plan = None;
        let mut hybrid_bindings = Vec::new();
        if let Some(current) = hybrid.current {
            current_store = Some(current.store);
            if let Some(entry) = current.entry {
                current_key = entry.key;
                current_value = entry.value;
            }
            let mut workspace = current.workspace;
            // Candidate comparison never enters GetMapElements selection.
            assert!(workspace.semantic.get_map_elements.is_none());
            route_plan = workspace
                .routed_lookup
                .take()
                .and_then(|route| match route.source {
                    PreparedRoutedMapLookupSource::Store(receipt) => Some(receipt.plan),
                    PreparedRoutedMapLookupSource::Direct { .. } => None,
                });
            bindings = Some(core::mem::replace(
                &mut workspace.bindings,
                PersistentSemanticPlanBindingSession::new(),
            ));
            hybrid_bindings = core::mem::take(&mut workspace.cancellation_bindings);
            for mut schedule in workspace.map_schedules {
                assert!(schedule.order_semantic().get_map_elements.is_none());
                let Some(schedule) = schedule.hybrid_mut() else {
                    continue;
                };
                assert!(hybrid_bindings.len() < hybrid_bindings.capacity());
                hybrid_bindings.push(core::mem::replace(
                    &mut schedule.bindings,
                    PersistentSemanticPlanBindingSession::new(),
                ));
            }
        }
        RegionSetFragmentDetachCancellation {
            maps: cancellation_maps,
            current_store,
            current_key,
            current_value,
            bindings,
            route_plan,
            hybrid_bindings,
            replacements: hybrid.replacements,
            detached_roots: hybrid.detached_roots,
        }
    }

    /// Visit every root retained by the suspended transaction.
    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ExecutionWord),
    ) {
        for root in &mut self.roots {
            visit(root);
        }
        for node in &mut self.traversal.nodes {
            if let Some(word) = node.selection.resident_word_mut() {
                visit(word);
            }
        }
        if let Some(current) = &mut self.hybrid.current {
            for root in &mut current.semantic_roots {
                visit(root);
            }
            if let Some(entry) = &mut current.entry {
                if entry.key.is_none() {
                    visit(&mut entry.key_word);
                }
                if entry.value.is_none() {
                    visit(&mut entry.value_word);
                }
            }
        }
    }

    /// Number of execution roots retained by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.roots.len()
            + self
                .traversal
                .nodes
                .iter()
                .filter(|node| node.selection.resident_word().is_ok())
                .count()
            + self.hybrid.current.as_ref().map_or(0, |current| {
                current.semantic_roots.len()
                    + current.entry.as_ref().map_or(0, |entry| {
                        usize::from(entry.key.is_none()) + usize::from(entry.value.is_none())
                    })
            })
    }
}

pub(super) fn detach_direct_plan(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
) -> Result<RegionSetDetachDirectPlan, RegionSetFragmentDetachRejection> {
    match source
        .start(space, index)
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
    {
        DirectStartShape::Cons => Ok(RegionSetDetachDirectPlan {
            shape: FragmentObjectShape::Cons,
            source_span: 2,
            fragment_span: 2,
            field_count: 2,
            binary_window: None,
        }),
        DirectStartShape::Boxed => {
            if let Some(view) = DirectMapAllocationView::at(source, space, index)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                && !view.is_private()
                && let DirectMapAllocationKind::HamtHead { bitmap, .. } = view.kind()
            {
                let child_count = bitmap.count_ones() as usize;
                return Ok(RegionSetDetachDirectPlan {
                    shape: FragmentObjectShape::HamtMap,
                    source_span: view.end() - index,
                    fragment_span: view.end() - index,
                    field_count: child_count,
                    binary_window: None,
                });
            }
            let header = match source
                .word(space, index)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                .decode_control()
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
            {
                ObjectStorageControl::Header(header) => header,
                _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
            };
            let span = usize::try_from(header.payload_words())
                .ok()
                .and_then(|payload| payload.checked_add(1))
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
            match header.kind() {
                ObjectKind::Tuple => Ok(RegionSetDetachDirectPlan {
                    shape: FragmentObjectShape::Tuple,
                    source_span: span,
                    fragment_span: span,
                    field_count: span - 1,
                    binary_window: None,
                }),
                ObjectKind::FlatMap => {
                    let (pair_count, _) = direct_flat_map_shape(source, space, index)?;
                    Ok(RegionSetDetachDirectPlan {
                        shape: FragmentObjectShape::FlatMap,
                        source_span: span,
                        fragment_span: pair_count
                            .checked_add(3)
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                        field_count: pair_count
                            .checked_add(1)
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                        binary_window: None,
                    })
                }
                kind @ (ObjectKind::Binary | ObjectKind::BitBinary) => {
                    let binary_window = source
                        .validate_binary_window(space, index, header)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    Ok(RegionSetDetachDirectPlan {
                        shape: match kind {
                            ObjectKind::Binary => FragmentObjectShape::Binary,
                            ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
                            _ => unreachable!("the binary kind pattern is closed"),
                        },
                        source_span: span,
                        fragment_span: if binary_window.lease.is_some() {
                            5
                        } else {
                            span
                        },
                        field_count: 0,
                        binary_window: Some(binary_window),
                    })
                }
                other => Err(RegionSetFragmentDetachRejection::UnsupportedFamily(
                    object_family(other),
                )),
            }
        }
        DirectStartShape::Interior | DirectStartShape::Vacant => {
            Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
        }
    }
}

pub(super) fn detach_private_map_plan(
    source: &LiveB5Source<'_>,
    link: DirectMapAllocationLink,
) -> Result<RegionSetDetachDescriptorPlan, RegionSetFragmentDetachRejection> {
    let kind = match link {
        DirectMapAllocationLink::Process { space, start, kind } => {
            let view = DirectMapAllocationView::at(source, space, start)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                .filter(|view| view.is_private() && view.kind() == kind)
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let physical_words = view.end() - start;
            detach_private_map_shape(kind, physical_words)
        }
        DirectMapAllocationLink::LiteralArea {
            reference,
            generation,
            kind,
        } => {
            let view = LiteralAreaMapAllocationView::at(
                source,
                reference,
                kind,
                RelocationWordLocation::Root(0),
            )
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            if view.generation() != generation {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            detach_private_map_shape(kind, view.physical_words())
        }
    }?;
    Ok(kind)
}

fn detach_private_map_shape(
    kind: DirectMapAllocationKind,
    physical_words: usize,
) -> Result<RegionSetDetachDescriptorPlan, RegionSetFragmentDetachRejection> {
    let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
    let (shape, expected_span, field_count) = match kind {
        DirectMapAllocationKind::Bitmap { bitmap } => {
            let count = bitmap.count_ones() as usize;
            (
                FragmentObjectShape::HamtMap,
                count
                    .checked_add(2)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                count,
            )
        }
        DirectMapAllocationKind::Leaf => (FragmentObjectShape::Cons, 2, 2),
        DirectMapAllocationKind::Collision { entry_count } => (
            FragmentObjectShape::Tuple,
            entry_count
                .checked_add(1)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
            entry_count,
        ),
        DirectMapAllocationKind::FlatMap { .. } | DirectMapAllocationKind::HamtHead { .. } => {
            return Err(invalid());
        }
    };
    if physical_words != expected_span {
        return Err(invalid());
    }
    Ok(RegionSetDetachDescriptorPlan {
        shape,
        fragment_span: expected_span,
        manifest: None,
        field_count,
    })
}

pub(super) fn direct_flat_map_shape(
    source: &LiveB5Source<'_>,
    space: DirectSpace,
    index: usize,
) -> Result<(usize, ExecutionWord), RegionSetFragmentDetachRejection> {
    let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
    let header = match source
        .word(space, index)
        .map_err(|_| invalid())?
        .decode_control()
        .map_err(|_| invalid())?
    {
        ObjectStorageControl::Header(header) if header.kind() == ObjectKind::FlatMap => header,
        _ => return Err(invalid()),
    };
    let payload = usize::try_from(header.payload_words()).map_err(|_| invalid())?;
    let pair_count = payload.checked_sub(2).ok_or_else(invalid)?;
    let count_word = source.word(space, index + 1).map_err(|_| invalid())?;
    if count_word.raw()
        != u64::try_from(pair_count).map_err(|_| RegionSetFragmentDetachRejection::Capacity)?
    {
        return Err(invalid());
    }
    let keys_tuple = source
        .word(space, index + 2)
        .map_err(|_| invalid())?
        .decode_execution()
        .map_err(|_| invalid())?;
    if pair_count == 0 {
        if keys_tuple != ExecutionWord::empty_tuple() {
            return Err(invalid());
        }
        return Ok((pair_count, keys_tuple));
    }
    let DecodedExecutionWord::Direct(reference) = keys_tuple.decode().map_err(|_| invalid())?
    else {
        // A replacement may retain the qualified keys tuple from a literal
        // area. Validate that original owner and its exact pair count.
        if LiveRegionSemanticSource::direct_flat_map_keys_tuple_arity(source, keys_tuple)
            .map_err(|_| invalid())?
            != pair_count
        {
            return Err(invalid());
        }
        return Ok((pair_count, keys_tuple));
    };
    let (tuple_space, tuple_index, kind) = source
        .direct_coordinate(
            reference,
            RelocationWordLocation::Direct {
                space,
                index: index + 2,
            },
        )
        .map_err(|_| invalid())?;
    if kind != DirectKind::Boxed {
        return Err(invalid());
    }
    let tuple_header = match source
        .word(tuple_space, tuple_index)
        .map_err(|_| invalid())?
        .decode_control()
        .map_err(|_| invalid())?
    {
        ObjectStorageControl::Header(header) if header.kind() == ObjectKind::Tuple => header,
        _ => return Err(invalid()),
    };
    if usize::try_from(tuple_header.payload_words()).map_err(|_| invalid())? != pair_count {
        return Err(invalid());
    }
    let tuple_end = tuple_index
        .checked_add(pair_count)
        .and_then(|end| end.checked_add(1))
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    for field in tuple_index + 1..tuple_end {
        if source.start(tuple_space, field).map_err(|_| invalid())? != DirectStartShape::Interior {
            return Err(invalid());
        }
    }
    Ok((pair_count, keys_tuple))
}

/// Encode one original or resident selection through the same traversal.
/// Compound selections always use their admitted node's destination locus.
pub(super) fn encode_detached_selection(
    source: RegionSetDetachSource<'_, '_>,
    nodes: &[RegionSetDetachNode],
    index: &DetachMap<RegionSetDetachCoordinate, usize>,
    segment: SegmentId,
    selection: RegionSetDetachSelection,
    location: RelocationWordLocation,
) -> Result<FragmentStorageWord, RegionSetFragmentDetachRejection> {
    let Some(ordinal) = source.ordinal(index, selection, location)? else {
        return match selection {
            RegionSetDetachSelection::Resident(word) => {
                FragmentStorageWord::from_region_set_immediate(word)
                    .map_err(RegionSetFragmentDetachRejection::Word)
            }
            RegionSetDetachSelection::Immediate(word) => Ok(word),
            RegionSetDetachSelection::PrivateMap(_) => {
                Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
            }
            _ => Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
        };
    };
    let node = nodes
        .get(ordinal)
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    Ok(FragmentStorageWord::from_region_set_local(
        if node.shape == FragmentObjectShape::Cons {
            FragmentReferenceKind::Cons
        } else {
            FragmentReferenceKind::Boxed
        },
        segment,
        node.offset,
    ))
}

pub(super) fn encode_detached_execution_word_with_occurrence(
    source: &LiveB5Source<'_>,
    nodes: &[RegionSetDetachNode],
    index: &DetachMap<RegionSetDetachCoordinate, usize>,
    segment: SegmentId,
    word: ExecutionWord,
    location: RelocationWordLocation,
    occurrence: Option<usize>,
) -> Result<FragmentStorageWord, RegionSetFragmentDetachRejection> {
    encode_detached_selection_with_occurrence(
        RegionSetDetachSource::Resident(source),
        nodes,
        index,
        segment,
        RegionSetDetachSelection::Resident(word),
        location,
        occurrence,
    )
}

pub(super) fn encode_detached_selection_with_occurrence(
    source: RegionSetDetachSource<'_, '_>,
    nodes: &[RegionSetDetachNode],
    index: &DetachMap<RegionSetDetachCoordinate, usize>,
    segment: SegmentId,
    selection: RegionSetDetachSelection,
    location: RelocationWordLocation,
    occurrence: Option<usize>,
) -> Result<FragmentStorageWord, RegionSetFragmentDetachRejection> {
    let Some(occurrence) = occurrence else {
        return encode_detached_selection(source, nodes, index, segment, selection, location);
    };
    let node = nodes
        .get(occurrence)
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    Ok(FragmentStorageWord::from_region_set_local(
        if node.shape == FragmentObjectShape::Cons {
            FragmentReferenceKind::Cons
        } else {
            FragmentReferenceKind::Boxed
        },
        segment,
        node.offset,
    ))
}

pub(super) fn reserve_detach_vec<T>(
    values: &mut BuildVec<T>,
    additional: usize,
    faults: RegionSetFragmentDetachFaultSelector,
    point: RegionSetFragmentDetachFaultPoint,
) -> Result<(), RegionSetFragmentDetachRejection> {
    if values.capacity().saturating_sub(values.len()) < additional {
        faults.check(point)?;
        values
            .try_reserve(additional)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    }
    Ok(())
}

pub(super) fn detach_vec_payload_bytes<T>(
    capacity: usize,
) -> Result<usize, RegionSetFragmentDetachRejection> {
    capacity
        .checked_mul(size_of::<T>())
        .ok_or(RegionSetFragmentDetachRejection::Capacity)
}

pub(super) fn detach_binary_mode(
    is_binary: bool,
    key: Option<RegionSetDetachBinaryLeaseKey>,
    ordinal: usize,
    carriers: &mut DetachMap<RegionSetDetachBinaryLeaseKey, usize>,
    manifest_count: &mut usize,
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<Option<RegionSetDetachBinaryMode>, RegionSetFragmentDetachRejection> {
    let Some(key) = key else {
        return Ok(is_binary.then_some(RegionSetDetachBinaryMode::Inline));
    };
    if let Some(carrier_ordinal) = carriers.get(&key).copied() {
        return Ok(Some(RegionSetDetachBinaryMode::Alias {
            key,
            carrier_ordinal,
        }));
    }
    if carriers.capacity() == carriers.len() {
        faults.check(RegionSetFragmentDetachFaultPoint::BinaryCarrierIndexAllocation)?;
        carriers
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    }
    let manifest_id = next_detach_manifest_id(manifest_count)?;
    if carriers.insert(key, ordinal).is_some() {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    Ok(Some(RegionSetDetachBinaryMode::Carrier {
        key,
        manifest_id,
    }))
}

pub(super) fn validate_detach_binary_lease_key(
    window: ValidatedBinaryWindow,
    key: RegionSetDetachBinaryLeaseKey,
) -> Result<u64, RegionSetFragmentDetachRejection> {
    let lease = window
        .lease
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    if key
        != (RegionSetDetachBinaryLeaseKey::Resident {
            slot_index: lease.slot_index,
            slot_generation: lease.slot_generation,
            word_offset: 0,
        })
    {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    window
        .bit_start
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
}

pub(super) fn next_detach_manifest_id(
    manifest_lease_count: &mut usize,
) -> Result<NonZeroU32, RegionSetFragmentDetachRejection> {
    let next = manifest_lease_count
        .checked_add(1)
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    let id = u32::try_from(next)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    *manifest_lease_count = next;
    Ok(id)
}

pub(super) fn trace_region_set_detach_cohort(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    faults: RegionSetFragmentDetachFaultSelector,
    copy_literals: bool,
) -> Result<RegionSetDetachTraversal, RegionSetFragmentDetachRejection> {
    trace_region_set_detach_cohort_with_hybrid_replacements(
        capture_allocator(),
        source,
        roots,
        faults,
        copy_literals,
        None,
    )
}

fn detach_hybrid_postorder(
    traversal: &RegionSetDetachTraversal,
) -> Result<BuildVec<usize>, RegionSetFragmentDetachRejection> {
    let count = traversal.hybrid_nodes.len();
    let mut colors = BuildVec::new_in(traversal.nodes.allocator().clone());
    colors
        .try_reserve_exact(count)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    colors.resize(count, 0_u8);
    let mut order = BuildVec::new_in(traversal.nodes.allocator().clone());
    order
        .try_reserve_exact(count)
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let mut stack = BuildVec::new_in(traversal.nodes.allocator().clone());
    for root in 0..count {
        if colors[root] != 0 {
            continue;
        }
        stack
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        stack.push((root, false));
        while let Some((node, expanded)) = stack.pop() {
            if expanded {
                if colors[node] == 1 {
                    colors[node] = 2;
                    order.push(node);
                }
                continue;
            }
            match colors[node] {
                2 => continue,
                1 => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                _ => colors[node] = 1,
            }
            stack
                .try_reserve(1)
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            stack.push((node, true));
            for dependency in traversal.hybrid_dependencies[node].iter().copied().rev() {
                match colors
                    .get(dependency)
                    .copied()
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                {
                    2 => {}
                    1 => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                    _ => {
                        stack
                            .try_reserve(1)
                            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                        stack.push((dependency, false));
                    }
                }
            }
        }
    }
    Ok(order)
}

pub(super) fn refresh_detach_traversal_after_collection(
    owner: &RegionSetOwner,
    roots: &[ExecutionWord],
    replacements: &[RegionSetDetachHybridReplacement],
    traversal: &mut RegionSetDetachTraversal,
) -> Result<(), RegionSetFragmentDetachRejection> {
    let source = LiveB5Source::open_region_set_detach(owner)
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    let has_private_map_nodes = traversal
        .nodes
        .iter()
        .any(|node| matches!(node.selection, RegionSetDetachSelection::PrivateMap(_)));
    traversal.index.clear();
    traversal.binary_carriers.clear();
    for (ordinal, node) in traversal.nodes.iter_mut().enumerate() {
        if matches!(node.selection, RegionSetDetachSelection::PrivateMap(_)) {
            continue;
        }
        let decoded = node
            .selection
            .resident_word()?
            .decode()
            .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?;
        let coordinate = match decoded {
            DecodedExecutionWord::Direct(reference) => {
                let (space, index, _) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(ordinal))
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let plan = detach_direct_plan(&source, space, index)?;
                if plan.shape != node.shape
                    || (matches!(node.coordinate, RegionSetDetachCoordinate::Direct { .. })
                        && plan.source_span != node.source_span)
                    || plan.fragment_span != node.fragment_span
                {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                node.source_span = plan.source_span;
                match (
                    &mut node.binary,
                    plan.binary_window.and_then(|window| window.lease),
                ) {
                    (None, None) | (Some(RegionSetDetachBinaryMode::Inline), None) => {}
                    (
                        Some(
                            RegionSetDetachBinaryMode::Carrier { key, .. }
                            | RegionSetDetachBinaryMode::Alias { key, .. },
                        ),
                        Some(lease),
                    ) => {
                        *key = RegionSetDetachBinaryLeaseKey::Resident {
                            slot_index: lease.slot_index,
                            slot_generation: lease.slot_generation,
                            word_offset: 0,
                        };
                    }
                    _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                }
                RegionSetDetachCoordinate::Direct { space, index }
            }
            DecodedExecutionWord::External(reference) => {
                source
                    .validate_external(reference, RelocationWordLocation::Root(ordinal))
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let slot_index = usize::try_from(reference.owner_slot() - 1)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let (slot, _, _) = source
                    .record_pointer(slot_index)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                RegionSetDetachCoordinate::descriptor(slot_index, slot.generation, reference)
            }
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::EmptyTuple
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
        };
        node.coordinate = coordinate;
        if traversal.index.insert(coordinate, ordinal).is_some() {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        if let Some(RegionSetDetachBinaryMode::Carrier { key, .. }) = node.binary
            && traversal.binary_carriers.insert(key, ordinal).is_some()
        {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
    }
    if has_private_map_nodes {
        let allocator = traversal.index.allocator().clone();
        let refreshed = super::trace_region_set_detach_cohort_with_hybrid_replacements(
            allocator,
            &source,
            roots,
            RegionSetFragmentDetachFaultSelector::default(),
            traversal.copy_literals,
            Some((traversal, replacements)),
        )?;
        *traversal = refreshed;
        return Ok(());
    }
    for node in &traversal.nodes {
        if let Some(RegionSetDetachBinaryMode::Alias {
            key,
            carrier_ordinal,
        }) = node.binary
            && traversal.binary_carriers.get(&key).copied() != Some(carrier_ordinal)
        {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
    }
    Ok(())
}

fn persistent_root_from_detach_word(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    word: ExecutionWord,
    replacements: &[RegionSetDetachHybridReplacement],
    original_traversal: &RegionSetDetachTraversal,
    detached_roots: &mut DetachMap<usize, PersistentRoot>,
    active_writable_slots: &mut BuildVec<usize>,
) -> Result<PersistentRoot, RegionSetFragmentDetachRejection> {
    match word
        .decode()
        .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?
    {
        DecodedExecutionWord::Small(value) => PortableImmediate::small(value)
            .map(PersistentRoot::inline)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant),
        DecodedExecutionWord::Atom(index) => crate::atom_registry::resolve(index)
            .map(|entry| {
                PersistentRoot::inline(PortableImmediate::atom(entry.atom_index().atom().clone()))
            })
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
        DecodedExecutionWord::EmptyTuple => {
            Ok(PersistentRoot::inline(PortableImmediate::empty_tuple()))
        }
        DecodedExecutionWord::Nil => Ok(PersistentRoot::inline(PortableImmediate::nil())),
        DecodedExecutionWord::NonValue => {
            Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
        }
        DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => {
            let source = LiveB5Source::open_region_set_detach(owner)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let coordinate = match word
                .decode()
                .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?
            {
                DecodedExecutionWord::Direct(reference) => {
                    let (space, index, _) = source
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    RegionSetDetachCoordinate::Direct { space, index }
                }
                DecodedExecutionWord::External(reference) => {
                    source
                        .validate_external(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    let slot_index = usize::try_from(reference.owner_slot() - 1)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    let (slot, _, _) = source
                        .record_pointer(slot_index)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    RegionSetDetachCoordinate::descriptor(slot_index, slot.generation, reference)
                }
                _ => unreachable!("the compound arm was selected above"),
            };
            let node_ordinal = original_traversal
                .index
                .get(&coordinate)
                .copied()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            if let Some(retained) = detached_roots.get(&node_ordinal) {
                return Ok(retained.clone());
            }
            let node = &original_traversal.nodes[node_ordinal];
            let store = if node.hybrid {
                Some(
                    &replacements
                        .iter()
                        .find(|replacement| replacement.node_ordinal == node_ordinal)
                        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                        .store,
                )
            } else {
                node.persistent_map.as_ref()
            };
            if let Some(store) = store {
                let root = PersistentRoot::from_nested_store_edge(
                    PersistentNestedStoreEdge::from_shared(Arc::clone(store)),
                );
                if detached_roots.insert(node_ordinal, root.clone()).is_some() {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                return Ok(root);
            }
            let traversal = trace_region_set_detach_cohort_with_hybrid_replacements(
                original_traversal.index.allocator().clone(),
                &source,
                &[word],
                RegionSetFragmentDetachFaultSelector::default(),
                original_traversal.copy_literals,
                Some((original_traversal, replacements)),
            )?;
            let commit = seal_region_set_detach_traversal(
                owner,
                lease,
                &[word],
                traversal,
                RegionSetFragmentDetachFaultSelector::default(),
            )?;
            active_writable_slots
                .try_reserve(commit.active_writable_slots.len())
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            active_writable_slots.extend(commit.active_writable_slots.iter().copied());
            let shared = commit
                .fragment
                .into_shared()
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let roots = shared
                .publish_roots()
                .map_err(|rejection| match rejection {
                    SharedRootPublicationRejection::Storage => {
                        RegionSetFragmentDetachRejection::AllocationFailure
                    }
                    SharedRootPublicationRejection::AccountingOverflow => {
                        RegionSetFragmentDetachRejection::Capacity
                    }
                    SharedRootPublicationRejection::InvalidRoot
                    | SharedRootPublicationRejection::FaultInjected => {
                        RegionSetFragmentDetachRejection::OwnerStorageInvariant
                    }
                })?;
            if roots.len() != 1 {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            let root = PersistentRoot::from_fragment_group(roots, 0)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            Ok(root)
        }
    }
}

/// Share only runtime Flat heads whose fields need no literal occurrence copy.
/// The original adjacency remains available here, before the map DAG replaces it.
pub(super) fn qualify_detach_flat_map_heads(
    source: RegionSetDetachSource<'_, '_>,
    nodes: &mut BuildVec<RegionSetDetachNode>,
    edges: &BuildVec<BuildVec<usize>>,
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<(), RegionSetFragmentDetachRejection> {
    if !matches!(source, RegionSetDetachSource::Resident(_))
        || !nodes.iter().any(|node| node.hybrid)
        || !nodes
            .iter()
            .any(|node| node.shape == FragmentObjectShape::FlatMap)
    {
        return Ok(());
    }
    let allocator = nodes.allocator().clone();
    let mut inherited_literal = BuildVec::new_in(allocator.clone());
    let mut contains_literal = BuildVec::new_in(allocator.clone());
    let mut states = BuildVec::new_in(allocator.clone());
    for output in [&mut inherited_literal, &mut contains_literal] {
        reserve_detach_vec(
            output,
            nodes.len(),
            faults,
            RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
        )?;
    }
    reserve_detach_vec(
        &mut states,
        nodes.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
    )?;
    for node in nodes.iter() {
        let literal = source.is_literal(node)?;
        inherited_literal.push(literal);
        contains_literal.push(literal);
    }
    states.resize(nodes.len(), 0_u8);
    let mut trace = BuildVec::new_in(allocator.clone());
    for root in 0..nodes.len() {
        if states[root] == 2 {
            continue;
        }
        reserve_detach_vec(
            &mut trace,
            1,
            faults,
            RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
        )?;
        trace.push((root, false));
        while let Some((node, complete)) = trace.pop() {
            if complete {
                let child_literal = edges[node].iter().any(|child| contains_literal[*child]);
                contains_literal[node] |= child_literal;
                states[node] = 2;
                continue;
            }
            match states[node] {
                2 => continue,
                1 => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                _ => {}
            }
            states[node] = 1;
            let extent = edges[node]
                .len()
                .checked_add(1)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
            reserve_detach_vec(
                &mut trace,
                extent,
                faults,
                RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
            )?;
            trace.push((node, true));
            trace.extend(edges[node].iter().rev().map(|child| (*child, false)));
        }
    }
    let mut pending = BuildVec::new_in(allocator);
    reserve_detach_vec(
        &mut pending,
        nodes.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
    )?;
    pending.extend(
        inherited_literal
            .iter()
            .enumerate()
            .filter_map(|(node, literal)| literal.then_some(node)),
    );
    while let Some(node) = pending.pop() {
        for child in edges[node].iter().copied() {
            if !inherited_literal[child] {
                inherited_literal[child] = true;
                reserve_detach_vec(
                    &mut pending,
                    1,
                    faults,
                    RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                )?;
                pending.push(child);
            }
        }
    }
    states.fill(0);
    pending.extend(
        nodes
            .iter()
            .enumerate()
            .filter_map(|(node, entry)| entry.hybrid.then_some(node)),
    );
    while let Some(node) = pending.pop() {
        if states[node] != 0 {
            continue;
        }
        states[node] = 1;
        // Opaque Store carriers currently qualify HAMT-sized maps only.
        // SmallFlat ordering and shared key-tuple identity keep their pair path.
        if nodes[node].shape == FragmentObjectShape::FlatMap
            && nodes[node].field_count / 2 > 32
            && !inherited_literal[node]
            && !contains_literal[node]
        {
            nodes[node].hybrid = true;
        }
        reserve_detach_vec(
            &mut pending,
            edges[node].len(),
            faults,
            RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
        )?;
        pending.extend(edges[node].iter().copied());
    }
    Ok(())
}

pub(super) fn prepare_detach_hybrid_materializer(
    traversal: &RegionSetDetachTraversal,
) -> Result<RegionSetDetachHybridMaterializer, RegionSetFragmentDetachRejection> {
    if traversal.hybrid_nodes.is_empty() {
        let allocator = traversal.nodes.allocator();
        return Ok(RegionSetDetachHybridMaterializer {
            order: BuildVec::new_in(allocator.clone()),
            cursor: 0,
            current: None,
            replacements: BuildVec::new_in(allocator.clone()),
            detached_roots: DetachMap::with_hasher_in(Default::default(), allocator.clone()),
            active_writable_slots: BuildVec::new_in(allocator.clone()),
            replacements_applied: true,
        });
    }
    let order = detach_hybrid_postorder(traversal)?;
    let mut replacements = BuildVec::new_in(traversal.nodes.allocator().clone());
    replacements
        .try_reserve_exact(order.len())
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let mut detached_roots =
        DetachMap::with_hasher_in(Default::default(), traversal.nodes.allocator().clone());
    detached_roots
        .try_reserve(traversal.nodes.len())
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    Ok(RegionSetDetachHybridMaterializer {
        order,
        cursor: 0,
        current: None,
        replacements,
        detached_roots,
        active_writable_slots: BuildVec::new_in(traversal.nodes.allocator().clone()),
        replacements_applied: false,
    })
}

pub(super) fn detach_hybrid_generation(
    hybrid_ordinal: usize,
) -> Result<u64, RegionSetFragmentDetachRejection> {
    u64::try_from(hybrid_ordinal)
        .ok()
        .and_then(|ordinal| ordinal.checked_add(1))
        .ok_or(RegionSetFragmentDetachRejection::Capacity)
}

fn detach_hybrid_role_word(
    source: ExecutionWord,
    semantic_roots: &[ExecutionWord],
    role: usize,
) -> Option<ExecutionWord> {
    if role == 0 {
        Some(source)
    } else {
        semantic_roots.get(role - 1).copied()
    }
}

fn detach_hybrid_start_current(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    traversal: &RegionSetDetachTraversal,
    hybrid_ordinal: usize,
) -> Result<RegionSetDetachHybridCurrent, RegionSetFragmentDetachRejection> {
    let node_ordinal = *traversal
        .hybrid_nodes
        .get(hybrid_ordinal)
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    let word = traversal
        .nodes
        .get(node_ordinal)
        .filter(|node| node.hybrid)
        .and_then(|node| node.selection.resident_word().ok())
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    let store = if let Some(descriptor) = owner.map_update_hamt_descriptor(word) {
        if !matches!(&descriptor.semantic, HamtSemanticAuthority::Hybrid { .. })
            || descriptor.origins.lineage.is_none()
        {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        descriptor.store.persistent_term_clone_version()
    } else if owner.map_update_flat_descriptor(word).is_some() {
        PersistentMapStore::new_hamt_dynamic(lease.vm_identity_domain())
    } else {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    };
    Ok(RegionSetDetachHybridCurrent {
        hybrid_ordinal,
        node_ordinal,
        position: 0,
        store,
        workspace: PreparedMapUpdateCandidateSemanticWorkspace::new(),
        semantic_roots: BuildVec::new_in(traversal.nodes.allocator().clone()),
        pending_need: None,
        entry: None,
    })
}

fn detach_hybrid_map_failure(
    rejection: &PersistentMapRejection,
) -> RegionSetFragmentDetachRejection {
    match rejection {
        PersistentMapRejection::Storage { .. } => {
            RegionSetFragmentDetachRejection::AllocationFailure
        }
        #[cfg(test)]
        PersistentMapRejection::FaultInjected(_) => {
            RegionSetFragmentDetachRejection::AllocationFailure
        }
        PersistentMapRejection::CounterOverflow
        | PersistentMapRejection::SemanticWorkspaceLimit { .. } => {
            RegionSetFragmentDetachRejection::Capacity
        }
        _ => RegionSetFragmentDetachRejection::OwnerStorageInvariant,
    }
}

pub(super) fn advance_detach_hybrid_materializer(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    roots: &[ExecutionWord],
    traversal: &mut RegionSetDetachTraversal,
    hybrid: &mut RegionSetDetachHybridMaterializer,
    cancellation_maps: &mut BuildVec<Arc<PersistentMapStore>>,
) -> Result<RegionSetFragmentDetachProgress, RegionSetFragmentDetachRejection> {
    if hybrid.replacements_applied {
        return Ok(RegionSetFragmentDetachProgress::Ready { work_charged: 0 });
    }
    if hybrid.current.is_none() {
        if hybrid.cursor == hybrid.order.len() {
            let source = LiveB5Source::open_region_set_detach(owner)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let replaced = trace_region_set_detach_cohort_with_hybrid_replacements(
                traversal.nodes.allocator().clone(),
                &source,
                roots,
                RegionSetFragmentDetachFaultSelector::default(),
                traversal.copy_literals,
                Some((traversal, &hybrid.replacements)),
            )?;
            cancellation_maps
                .try_reserve(
                    replaced
                        .nodes
                        .iter()
                        .filter(|node| node.persistent_map.is_some())
                        .count(),
                )
                .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
            *traversal = replaced;
            hybrid.active_writable_slots.sort_unstable();
            hybrid.active_writable_slots.dedup();
            hybrid.replacements_applied = true;
            return Ok(RegionSetFragmentDetachProgress::Ready { work_charged: 0 });
        }
        let ordinal = *hybrid
            .order
            .get(hybrid.cursor)
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        hybrid.current = Some(detach_hybrid_start_current(
            owner, lease, traversal, ordinal,
        )?);
        return Ok(RegionSetFragmentDetachProgress::Pending { work_charged: 1 });
    }

    let current = hybrid
        .current
        .as_mut()
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    let source_word = traversal
        .nodes
        .get(current.node_ordinal)
        .filter(|node| node.hybrid)
        .and_then(|node| node.selection.resident_word().ok())
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    if let Some((need, role)) = &current.pending_need {
        return Ok(RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
            work_charged: 0,
            need: need.clone(),
            placeholder_prepared: role.is_some(),
        });
    }
    if let Some(entry) = current.entry.as_mut() {
        if entry.key.is_none() {
            match persistent_root_from_detach_word(
                owner,
                lease,
                entry.key_word,
                &hybrid.replacements,
                traversal,
                &mut hybrid.detached_roots,
                &mut hybrid.active_writable_slots,
            ) {
                Ok(key) => entry.key = Some(key),
                Err(RegionSetFragmentDetachRejection::AllocationFailure) => {
                    return Ok(RegionSetFragmentDetachProgress::NeedEntryAllocation {
                        work_charged: 0,
                    });
                }
                Err(rejection) => return Err(rejection),
            }
            return Ok(RegionSetFragmentDetachProgress::Pending { work_charged: 1 });
        }
        if entry.value.is_none() {
            match persistent_root_from_detach_word(
                owner,
                lease,
                entry.value_word,
                &hybrid.replacements,
                traversal,
                &mut hybrid.detached_roots,
                &mut hybrid.active_writable_slots,
            ) {
                Ok(value) => entry.value = Some(value),
                Err(RegionSetFragmentDetachRejection::AllocationFailure) => {
                    return Ok(RegionSetFragmentDetachProgress::NeedEntryAllocation {
                        work_charged: 0,
                    });
                }
                Err(rejection) => return Err(rejection),
            }
            return Ok(RegionSetFragmentDetachProgress::Pending { work_charged: 1 });
        }
        let next_position = current
            .position
            .checked_add(1)
            .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
        let mut entry = current
            .entry
            .take()
            .expect("both ready association owners were prevalidated above");
        let key = entry
            .key
            .take()
            .expect("the ready association key was prevalidated above");
        let value = entry
            .value
            .take()
            .expect("the ready association value was prevalidated above");
        match current.store.put_independent(key, value) {
            Ok((store, true)) => current.store = store,
            Ok((_, false)) => {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            Err(failure) => {
                let (cause, key, value) = failure.into_parts();
                let rejection = detach_hybrid_map_failure(&cause);
                return if rejection == RegionSetFragmentDetachRejection::AllocationFailure {
                    entry.key = Some(key);
                    entry.value = Some(value);
                    current.entry = Some(entry);
                    Ok(RegionSetFragmentDetachProgress::NeedEntryAllocation { work_charged: 0 })
                } else {
                    Err(rejection)
                };
            }
        }
        current.position = next_position;
        return Ok(RegionSetFragmentDetachProgress::Pending { work_charged: 1 });
    }

    let generation = detach_hybrid_generation(current.hybrid_ordinal)?;
    let source = [source_word];
    match owner
        .start_or_resume_resident_map_representation_snapshot(
            lease,
            generation,
            &mut current.workspace,
            PreparedMapUpdateResidentRootSet::new(&source, &current.semantic_roots),
            0,
            current.position,
            RegionSetPersistentMapSnapshotRole::Association,
            1,
        )
        .map_err(|failure| match failure.rejection {
            PreparedMapUpdateCandidateSemanticRejection::Plan(
                PreparedMapUpdateSemanticPlanRejection::Allocation,
            )
            | PreparedMapUpdateCandidateSemanticRejection::Semantic(
                PreparedLexicalSemanticWorkspaceRejection::Allocation,
            ) => RegionSetFragmentDetachRejection::AllocationFailure,
            _ => RegionSetFragmentDetachRejection::OwnerStorageInvariant,
        })? {
        PreparedResidentMapSnapshotProgress::Pending { work_charged } => {
            Ok(RegionSetFragmentDetachProgress::Pending { work_charged })
        }
        PreparedResidentMapSnapshotProgress::NeedPairCapacity { work_charged, .. } => {
            Ok(RegionSetFragmentDetachProgress::NeedCapacity {
                work_charged,
                need: RegionSetFragmentDetachCapacityNeed::Pair,
            })
        }
        PreparedResidentMapSnapshotProgress::NeedBindingCapacity { work_charged, .. } => {
            Ok(RegionSetFragmentDetachProgress::NeedCapacity {
                work_charged,
                need: RegionSetFragmentDetachCapacityNeed::Binding,
            })
        }
        PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity { work_charged } => {
            Ok(RegionSetFragmentDetachProgress::NeedCapacity {
                work_charged,
                need: RegionSetFragmentDetachCapacityNeed::ResidentIdentity,
            })
        }
        PreparedResidentMapSnapshotProgress::NeedScheduleCapacity { work_charged } => {
            Ok(RegionSetFragmentDetachProgress::NeedCapacity {
                work_charged,
                need: RegionSetFragmentDetachCapacityNeed::HybridSchedule,
            })
        }
        PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot { work_charged, need } => {
            current.pending_need = Some((need.clone(), None));
            Ok(RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared: false,
            })
        }
        PreparedResidentMapSnapshotProgress::RetireDuplicateResidentRoot {
            work_charged,
            duplicate_role,
            ..
        } => {
            let expected = current.semantic_roots.len();
            if duplicate_role != expected || current.semantic_roots.pop().is_none() {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            Ok(RegionSetFragmentDetachProgress::Pending { work_charged })
        }
        PreparedResidentMapSnapshotProgress::Ready {
            work_charged,
            entry,
            ..
        } => {
            if entry.base_checkpoint().is_some() {
                current.position = current
                    .position
                    .checked_add(1)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                return Ok(RegionSetFragmentDetachProgress::Pending {
                    work_charged: work_charged.max(1),
                });
            }
            let key_role = entry
                .key_role()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let value_role = entry
                .value_role()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            current.entry = Some(RegionSetDetachHybridEntry {
                key_word: detach_hybrid_role_word(source_word, &current.semantic_roots, key_role)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                value_word: detach_hybrid_role_word(
                    source_word,
                    &current.semantic_roots,
                    value_role,
                )
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                key: None,
                value: None,
            });
            Ok(RegionSetFragmentDetachProgress::Pending {
                work_charged: work_charged.max(1),
            })
        }
        PreparedResidentMapSnapshotProgress::End { work_charged } => {
            if current.workspace.pending_resident_root.is_some()
                || current.pending_need.is_some()
                || current.entry.is_some()
            {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            let replacement = RegionSetDetachHybridReplacement {
                node_ordinal: current.node_ordinal,
                store: Arc::new(current.store.persistent_term_clone_version()),
            };
            hybrid.replacements.push(replacement);
            hybrid.current = None;
            hybrid.cursor = hybrid
                .cursor
                .checked_add(1)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
            Ok(RegionSetFragmentDetachProgress::Pending {
                work_charged: work_charged.max(1),
            })
        }
    }
}

pub(super) fn detach_region_set_root_batch(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    roots: &[ExecutionWord],
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<RegionSetFragmentDetachCommit, RegionSetFragmentDetachRejection> {
    let source = LiveB5Source::open_region_set_detach(owner)
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    let traversal = trace_region_set_detach_cohort(&source, roots, faults, false)?;
    if traversal.hybrid_nodes.is_empty() {
        return seal_region_set_detach_traversal(owner, lease, roots, traversal, faults);
    }
    // Complete the existing semantic materializer against the unchanged source.
    // No collection or source mutation occurs in this synchronous boundary.
    let hybrid = prepare_detach_hybrid_materializer(&traversal)?;
    let mut retained_roots = Vec::new();
    retained_roots
        .try_reserve_exact(roots.len())
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    retained_roots.extend_from_slice(roots);
    let mut cancellation_maps = BuildVec::new_in(traversal.nodes.allocator().clone());
    cancellation_maps
        .try_reserve_exact(
            traversal
                .nodes
                .iter()
                .filter(|node| node.persistent_map.is_some())
                .count(),
        )
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let mut session = RegionSetFragmentDetachSession {
        identity: owner
            .root_scan_identity(lease)
            .map_err(RegionSetFragmentDetachRejection::TermDomain)?,
        roots: retained_roots,
        traversal,
        hybrid,
        cancellation_maps,
    };
    loop {
        match owner.advance_fragment_root_batch_detach(lease, &mut session)? {
            RegionSetFragmentDetachProgress::Pending { .. } => {}
            RegionSetFragmentDetachProgress::NeedCapacity { need, .. } => {
                owner.try_reserve_fragment_root_batch_detach_capacity(&mut session, need)?;
            }
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                need,
                placeholder_prepared: false,
                ..
            } => owner.prepare_fragment_root_batch_detach_semantic_root(&mut session, &need)?,
            RegionSetFragmentDetachProgress::NeedResidentSemanticRoot {
                need,
                placeholder_prepared: true,
                ..
            } => owner.fulfill_fragment_root_batch_detach_semantic_root(
                lease,
                &mut session,
                &need,
            )?,
            RegionSetFragmentDetachProgress::NeedEntryAllocation { .. } => {
                return Err(RegionSetFragmentDetachRejection::AllocationFailure);
            }
            RegionSetFragmentDetachProgress::Ready { .. } => break,
        }
    }
    let RegionSetFragmentDetachSession {
        roots,
        traversal,
        hybrid,
        ..
    } = session;
    let mut commit = seal_region_set_detach_traversal(owner, lease, &roots, traversal, faults)?;
    if !hybrid.active_writable_slots.is_empty() {
        let mut slots = commit.active_writable_slots.into_vec();
        slots
            .try_reserve(hybrid.active_writable_slots.len())
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        slots.extend(hybrid.active_writable_slots);
        slots.sort_unstable();
        slots.dedup();
        commit.active_writable_slots = slots.into_boxed_slice();
    }
    Ok(commit)
}
