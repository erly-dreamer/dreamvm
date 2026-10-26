//! Safe detach planning, source refresh and root batches.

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

fn retire_cancellation_field<T>(field: T) {
    drop(field);
}

impl RegionSetFragmentDetachCancellation {
    /// Retire every immutable source outside the former execution scope.
    ///
    /// # Errors
    /// Returns the first retirement panic after all other sources retire.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            identity,
            roots,
            traversal,
            output,
            prepared_output,
            seal_storage,
            backing_preparation,
            proof_parts,
            manifest_preparation,
            manifest,
            local_preparation,
            pending_building_retirement,
            origin_install_storage,
            pending_unique_fragment,
            structural_report,
            publication_report,
            publication,
            output_refresh,
        } = self;
        let mut incident = None;
        macro_rules! retire_field {
            ($value:expr) => {
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    retire_cancellation_field($value)
                })) {
                    if incident.is_none() {
                        incident = Some(payload);
                    } else if let Err(payload) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
                    {
                        core::mem::forget(payload);
                    }
                }
            };
        }
        retire_field!(roots);
        retire_field!(traversal);
        retire_field!(output);
        retire_field!(prepared_output);
        retire_field!(seal_storage);
        retire_field!(backing_preparation);
        retire_field!(proof_parts);
        retire_field!(manifest_preparation);
        retire_field!(manifest);
        retire_field!(local_preparation);
        retire_field!(pending_building_retirement.map(LocalFragmentBuildingRetirement::retire));
        retire_field!(origin_install_storage);
        retire_field!(pending_unique_fragment);
        retire_field!(publication);
        retire_field!(output_refresh);
        retire_field!(identity);
        retire_field!(structural_report);
        retire_field!(publication_report);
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
            identity,
            roots,
            traversal,
            output,
            prepared_output,
            seal_storage,
            backing_preparation,
            proof_parts,
            manifest_preparation,
            manifest,
            local_preparation,
            pending_building_retirement,
            origin_install_storage,
            pending_unique_fragment,
            structural_report,
            publication_report,
            publication,
            output_refresh,
            completion: _,
            retained_structural: _,
            _custody: _,
        } = self;
        RegionSetFragmentDetachCancellation {
            identity,
            roots,
            traversal,
            output,
            prepared_output,
            seal_storage,
            backing_preparation,
            proof_parts,
            manifest_preparation,
            manifest,
            local_preparation,
            pending_building_retirement,
            origin_install_storage,
            pending_unique_fragment,
            structural_report,
            publication_report,
            publication,
            output_refresh,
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
        if let Some(traversal) = &mut self.traversal {
            for node in &mut traversal.nodes {
                if let Some(word) = node.selection.resident_word_mut() {
                    visit(word);
                }
            }
        }
        if let Some(output) = &mut self.output {
            let (traversal_nodes, literal_nodes) = output.source_node_batches_mut();
            for nodes in [traversal_nodes, literal_nodes].into_iter().flatten() {
                for node in nodes {
                    if let Some(word) = node.selection.resident_word_mut() {
                        visit(word);
                    }
                }
            }
        }
        if let Some(prepared) = &mut self.prepared_output {
            for node in &mut prepared.traversal.nodes {
                if let Some(word) = node.selection.resident_word_mut() {
                    visit(word);
                }
            }
        }
        if let Some(publication) = &mut self.publication {
            publication.visit_roots_mut(visit);
        }
    }

    /// Number of execution roots retained by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        let traversal_roots = self.traversal.as_ref().map_or(0, |traversal| {
            traversal
                .nodes
                .iter()
                .map(|node| usize::from(node.selection.resident_word().is_ok()))
                .sum::<usize>()
        });
        let output_roots = self.output.as_ref().map_or(0, |output| {
            (0..2)
                .filter_map(|batch| output.source_node_batch(batch))
                .flat_map(|nodes| nodes.iter())
                .map(|node| usize::from(node.selection.resident_word().is_ok()))
                .sum::<usize>()
        });
        let prepared_roots = self.prepared_output.as_ref().map_or(0, |prepared| {
            prepared
                .traversal
                .nodes
                .iter()
                .map(|node| usize::from(node.selection.resident_word().is_ok()))
                .sum::<usize>()
        });
        let publication_roots = self
            .publication
            .as_ref()
            .map_or(0, RegionSetFragmentDetachPublication::root_count);
        self.roots
            .len()
            .saturating_add(traversal_roots)
            .saturating_add(output_roots)
            .saturating_add(prepared_roots)
            .saturating_add(publication_roots)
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
    // The tuple header and owner-qualified start establish its extent here.
    // Each child is checked when the bounded detach cursor visits that field;
    // scanning the complete keys tuple from this shape query would make a
    // single wide FlatMap discovery step proportional to its pair count.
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
    )
}

pub(super) fn refresh_detach_traversal_after_collection(
    owner: &RegionSetOwner,
    observed: RegionRootScanIdentity,
    roots: &[ExecutionWord],
    traversal: &mut RegionSetDetachTraversal,
    advance_one: bool,
) -> Result<bool, RegionSetFragmentDetachRejection> {
    if traversal.refresh.is_none() {
        let allocator = traversal.nodes.allocator().clone();
        let mut index = DetachMap::with_hasher_in(Default::default(), allocator.clone());
        let mut binary_carriers = DetachMap::with_hasher_in(Default::default(), allocator);
        index
            .try_reserve(traversal.nodes.len())
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        binary_carriers
            .try_reserve(traversal.nodes.len())
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        traversal.refresh = Some(RegionSetDetachRefresh {
            observed: observed.clone(),
            cursor: 0,
            alias_cursor: 0,
            index,
            binary_carriers,
        });
    }

    if traversal
        .refresh
        .as_ref()
        .is_some_and(|refresh| !refresh.observed.same_publication(&observed))
    {
        let allocator = traversal.nodes.allocator().clone();
        let mut index = DetachMap::with_hasher_in(Default::default(), allocator.clone());
        let mut binary_carriers = DetachMap::with_hasher_in(Default::default(), allocator);
        index
            .try_reserve(traversal.nodes.len())
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        binary_carriers
            .try_reserve(traversal.nodes.len())
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        traversal.refresh = Some(RegionSetDetachRefresh {
            observed: observed.clone(),
            cursor: 0,
            alias_cursor: 0,
            index,
            binary_carriers,
        });
    }

    if !advance_one {
        return Ok(false);
    }

    if traversal
        .refresh
        .as_ref()
        .is_some_and(|refresh| refresh.cursor < traversal.nodes.len())
    {
        let source = LiveB5Source::open_region_set_detach(owner)
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let ordinal = traversal
            .refresh
            .as_ref()
            .map(|refresh| refresh.cursor)
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let coordinate =
            refresh_detach_node_after_collection(&source, roots, &mut traversal.nodes, ordinal)?;
        let node = traversal
            .nodes
            .get(ordinal)
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let refresh = traversal
            .refresh
            .as_mut()
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        if refresh.index.insert(coordinate, ordinal).is_some() {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        if let Some(RegionSetDetachBinaryMode::Carrier { key, .. }) = node.binary
            && refresh.binary_carriers.insert(key, ordinal).is_some()
        {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        refresh.cursor += 1;
        return Ok(false);
    }

    if traversal
        .refresh
        .as_ref()
        .is_some_and(|refresh| refresh.alias_cursor < traversal.nodes.len())
    {
        let refresh = traversal
            .refresh
            .as_mut()
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        let ordinal = refresh.alias_cursor;
        if let Some(RegionSetDetachBinaryMode::Alias {
            key,
            carrier_ordinal,
        }) = traversal.nodes[ordinal].binary
            && refresh.binary_carriers.get(&key).copied() != Some(carrier_ordinal)
        {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
        refresh.alias_cursor += 1;
        return Ok(false);
    }

    let refresh = traversal
        .refresh
        .take()
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    traversal.index = refresh.index;
    traversal.binary_carriers = refresh.binary_carriers;
    Ok(true)
}

pub(super) fn refresh_detach_node_after_collection(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    nodes: &mut [RegionSetDetachNode],
    ordinal: usize,
) -> Result<RegionSetDetachCoordinate, RegionSetFragmentDetachRejection> {
    let path = nodes
        .get(ordinal)
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
        .source_path;
    let (selection, location) = match path {
        RegionSetDetachSourcePath::Root(root) => (
            RegionSetDetachSelection::Resident(
                *roots
                    .get(root)
                    .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
            ),
            RelocationWordLocation::Root(root),
        ),
        RegionSetDetachSourcePath::Field { parent, index } => {
            let parent = nodes
                .get(parent)
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            RegionSetDetachSource::Resident(source).field(parent, index)?
        }
    };

    let coordinate = RegionSetDetachSource::Resident(source)
        .coordinate(selection, location)?
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    let node = &mut nodes[ordinal];
    if let RegionSetDetachSelection::Resident(word) = selection {
        match word
            .decode()
            .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?
        {
            DecodedExecutionWord::Direct(reference) => {
                let (space, index, _) = source
                    .direct_coordinate(reference, location)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                let plan = detach_direct_plan(source, space, index)?;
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
            }
            DecodedExecutionWord::External(reference) => {
                source
                    .validate_external(reference, location)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            }
            _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
        }
    } else if let RegionSetDetachSelection::PrivateMap(link) = selection {
        let plan = detach_private_map_plan(source, link)?;
        if plan.shape != node.shape
            || plan.fragment_span != node.fragment_span
            || plan.field_count != node.field_count
        {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
    }
    node.selection = selection;
    node.coordinate = coordinate;
    Ok(coordinate)
}
