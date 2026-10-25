//! Borrowed original selections for the existing detach copier.
//!
//! Original coordinates name real owners and loci. They never become execution
//! words or receiver seats, and the caller's forest loan retains their owners.

use super::*;
use crate::execution_word::UniqueFragmentIdentity;
use crate::execution_word::persistent_map_store::PersistentNestedStoreIdentity;

#[derive(Clone, Copy)]
pub(super) enum RegionSetDetachSource<'source, 'owner> {
    Resident(&'source LiveB5Source<'owner>),
    Original(&'source PersistentSemanticForest),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum RegionSetDetachSelection {
    Resident(ExecutionWord),
    PrivateMap(DirectMapAllocationLink),
    Immediate(FragmentStorageWord),
    Fragment {
        identity: UniqueFragmentIdentity,
        object: ResolvedFragmentRoot,
        inherited_literal: bool,
    },
    Store(PersistentNestedStoreIdentity),
}

impl RegionSetDetachSelection {
    pub(super) fn resident_word(self) -> Result<ExecutionWord, RegionSetFragmentDetachRejection> {
        match self {
            Self::Resident(word) => Ok(word),
            _ => Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
        }
    }

    pub(super) fn resident_word_mut(&mut self) -> Option<&mut ExecutionWord> {
        match self {
            Self::Resident(word) => Some(word),
            _ => None,
        }
    }
}

impl<'source, 'owner> RegionSetDetachSource<'source, 'owner> {
    pub(super) fn original_projection(
        self,
        projection: PersistentLiteralProjection<'_>,
    ) -> Result<RegionSetDetachSelection, RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        let Self::Original(forest) = self else {
            return Err(invalid());
        };
        Ok(match projection {
            PersistentLiteralProjection::Inline(value) => {
                let word = if let Some(value) = value.as_small() {
                    ExecutionWord::small(value).map_err(|_| invalid())?
                } else if let Some(atom) = value.as_atom() {
                    let atom = crate::atom_registry::try_intern_atom(atom)
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                    ExecutionWord::atom(atom.index()).map_err(|_| invalid())?
                } else if value.is_empty_tuple() {
                    ExecutionWord::empty_tuple()
                } else if value.is_nil() {
                    ExecutionWord::nil()
                } else {
                    return Err(invalid());
                };
                RegionSetDetachSelection::Immediate(
                    FragmentStorageWord::from_region_set_immediate(word)
                        .map_err(RegionSetFragmentDetachRejection::Word)?,
                )
            }
            PersistentLiteralProjection::Immediate(word) => {
                match word.decode().map_err(|_| invalid())? {
                    DecodedFragmentStorageWord::Small(_)
                    | DecodedFragmentStorageWord::Atom(_)
                    | DecodedFragmentStorageWord::EmptyTuple
                    | DecodedFragmentStorageWord::Nil => {}
                    _ => return Err(invalid()),
                }
                RegionSetDetachSelection::Immediate(word)
            }
            PersistentLiteralProjection::Fragment {
                owner,
                object,
                inherited_literal,
            } => {
                let identity = forest
                    .original_copy_fragment_identity(owner)
                    .map_err(|_| invalid())?;
                if object.shape() == FragmentObjectShape::Tuple
                    && forest
                        .original_copy_fragment_field_count(identity, object)
                        .map_err(|_| invalid())?
                        == 0
                {
                    RegionSetDetachSelection::Immediate(
                        FragmentStorageWord::from_region_set_immediate(ExecutionWord::empty_tuple())
                            .map_err(RegionSetFragmentDetachRejection::Word)?,
                    )
                } else {
                    RegionSetDetachSelection::Fragment {
                        identity,
                        object,
                        inherited_literal,
                    }
                }
            }
            PersistentLiteralProjection::Store { store } => RegionSetDetachSelection::Store(
                forest
                    .original_copy_store_identity(store)
                    .map_err(|_| invalid())?,
            ),
        })
    }

    /// Resolve the same coordinate used by discovery, occurrence expansion,
    /// and the final encoder. Immediate selections have no traversal node.
    pub(super) fn coordinate(
        self,
        selection: RegionSetDetachSelection,
        location: RelocationWordLocation,
    ) -> Result<Option<RegionSetDetachCoordinate>, RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        match (self, selection) {
            (Self::Resident(source), RegionSetDetachSelection::Resident(word)) => {
                match word
                    .decode()
                    .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?
                {
                    DecodedExecutionWord::Small(_)
                    | DecodedExecutionWord::Atom(_)
                    | DecodedExecutionWord::EmptyTuple
                    | DecodedExecutionWord::Nil => Ok(None),
                    DecodedExecutionWord::NonValue => Err(invalid()),
                    DecodedExecutionWord::Direct(reference) => {
                        let (space, index, _) = source
                            .direct_coordinate(reference, location)
                            .map_err(|_| invalid())?;
                        Ok(Some(RegionSetDetachCoordinate::Direct { space, index }))
                    }
                    DecodedExecutionWord::External(reference) => {
                        source
                            .validate_external(reference, location)
                            .map_err(|_| invalid())?;
                        let slot_index =
                            usize::try_from(reference.owner_slot() - 1).map_err(|_| invalid())?;
                        let (slot, _, _) =
                            source.record_pointer(slot_index).map_err(|_| invalid())?;
                        Ok(Some(RegionSetDetachCoordinate::descriptor(
                            slot_index,
                            slot.generation,
                            reference,
                        )))
                    }
                }
            }
            (Self::Resident(source), RegionSetDetachSelection::PrivateMap(link)) => {
                let coordinate = match link {
                    DirectMapAllocationLink::Process { space, start, kind } => {
                        let view = DirectMapAllocationView::at(source, space, start)
                            .map_err(|_| invalid())?
                            .ok_or_else(invalid)?;
                        if !view.is_private() || view.kind() != kind {
                            return Err(invalid());
                        }
                        RegionSetDetachCoordinate::Direct { space, index: start }
                    }
                    DirectMapAllocationLink::LiteralArea {
                        reference,
                        generation,
                        kind,
                    } => {
                        if !matches!(
                            kind,
                            DirectMapAllocationKind::Bitmap { .. }
                                | DirectMapAllocationKind::Leaf
                                | DirectMapAllocationKind::Collision { .. }
                        ) {
                            return Err(invalid());
                        }
                        let (slot, _) = source
                            .literal_area_binding(reference, location)
                            .map_err(|_| invalid())?;
                        let view = LiteralAreaMapAllocationView::at(
                            source, reference, kind, location,
                        )
                        .map_err(|_| invalid())?;
                        if slot.generation != generation || view.generation() != generation {
                            return Err(invalid());
                        }
                        RegionSetDetachCoordinate::descriptor(
                            usize::try_from(reference.owner_slot() - 1).map_err(|_| invalid())?,
                            generation,
                            reference,
                        )
                    }
                };
                Ok(Some(coordinate))
            }
            (Self::Original(_), RegionSetDetachSelection::Immediate(word)) => {
                match word.decode().map_err(|_| invalid())? {
                    DecodedFragmentStorageWord::Small(_)
                    | DecodedFragmentStorageWord::Atom(_)
                    | DecodedFragmentStorageWord::EmptyTuple
                    | DecodedFragmentStorageWord::Nil => Ok(None),
                    _ => Err(invalid()),
                }
            }
            (
                Self::Original(forest),
                RegionSetDetachSelection::Fragment {
                    identity, object, ..
                },
            ) => {
                let edge = forest
                    .original_copy_fragment(identity)
                    .map_err(|_| invalid())?;
                let backing = edge.semantic_backing().map_err(|_| invalid())?;
                if backing.resolve_location(object.root_location()) != Some(object) {
                    return Err(invalid());
                }
                Ok(Some(RegionSetDetachCoordinate::Fragment {
                    identity,
                    object,
                }))
            }
            (Self::Original(forest), RegionSetDetachSelection::Store(identity)) => {
                forest
                    .original_copy_store(identity)
                    .map_err(|_| invalid())?;
                Ok(Some(RegionSetDetachCoordinate::Store(identity)))
            }
            _ => Err(invalid()),
        }
    }

    pub(super) fn ordinal(
        self,
        index: &DetachMap<RegionSetDetachCoordinate, usize>,
        selection: RegionSetDetachSelection,
        location: RelocationWordLocation,
    ) -> Result<Option<usize>, RegionSetFragmentDetachRejection> {
        let Some(coordinate) = self.coordinate(selection, location)? else {
            return Ok(None);
        };
        index
            .get(&coordinate)
            .copied()
            .map(Some)
            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
    }
}

impl RegionSetDetachSource<'_, '_> {
    pub(super) fn field(
        self,
        node: &RegionSetDetachNode,
        index: usize,
    ) -> Result<(RegionSetDetachSelection, RelocationWordLocation), RegionSetFragmentDetachRejection>
    {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        if index >= node.field_count {
            return Err(invalid());
        }
        match (self, node.selection) {
            (Self::Resident(source), RegionSetDetachSelection::Resident(_)) => {
                resident_detach_field(source, node, index)
            }
            (Self::Resident(source), RegionSetDetachSelection::PrivateMap(link)) => {
                private_map_detach_field(source, link, index)
            }
            (
                Self::Original(forest),
                RegionSetDetachSelection::Fragment {
                    identity, object, ..
                },
            ) => {
                let projection = forest
                    .original_copy_fragment_field(identity, object, index)
                    .map_err(|_| invalid())?;
                Ok((
                    self.original_projection(projection)?,
                    RelocationWordLocation::Root(0),
                ))
            }
            (Self::Original(forest), RegionSetDetachSelection::Store(identity)) => {
                let projection = forest
                    .original_copy_store_field(identity, index)
                    .map_err(|_| invalid())?;
                Ok((
                    self.original_projection(projection)?,
                    RelocationWordLocation::Root(0),
                ))
            }
            _ => Err(invalid()),
        }
    }

    pub(super) fn is_literal(
        self,
        node: &RegionSetDetachNode,
    ) -> Result<bool, RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        match (self, node.selection) {
            (Self::Resident(source), RegionSetDetachSelection::Resident(_)) => {
                node.is_literal(source)
            }
            (
                Self::Original(forest),
                RegionSetDetachSelection::Fragment {
                    identity, object, ..
                },
            ) => {
                let edge = forest
                    .original_copy_fragment(identity)
                    .map_err(|_| invalid())?;
                let backing = edge.semantic_backing().map_err(|_| invalid())?;
                if object.shape() == FragmentObjectShape::Fun
                    && backing
                        .fun_projection(object)
                        .map_err(|_| invalid())?
                        .carrier
                        == FunCarrier::GlobalExport
                {
                    return Ok(true);
                }
                let RegionSetDetachSelection::Fragment {
                    inherited_literal, ..
                } = node.selection
                else {
                    return Err(invalid());
                };
                Ok(inherited_literal || edge.is_literal_copy_root(object))
            }
            (Self::Original(_), RegionSetDetachSelection::Store(_)) => Ok(false),
            (Self::Resident(_), RegionSetDetachSelection::PrivateMap(_)) => Ok(false),
            _ => Err(invalid()),
        }
    }
}

fn resident_detach_field(
    source: &LiveB5Source<'_>,
    node: &RegionSetDetachNode,
    index: usize,
) -> Result<
    (RegionSetDetachSelection, RelocationWordLocation),
    RegionSetFragmentDetachRejection,
> {
    let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
    if let RegionSetDetachCoordinate::Direct { space, index: start } = node.coordinate
        && let Some(view) = DirectMapAllocationView::at(source, space, start)
            .map_err(|_| invalid())?
    {
        let field = view
            .field_at(start.checked_add(index).ok_or(RegionSetFragmentDetachRejection::Capacity)?)
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        return direct_detach_field(field);
    }
    if let RegionSetDetachCoordinate::Descriptor {
        slot_index,
        slot_generation,
        ..
    } = node.coordinate
        && let RegionSetDetachSelection::Resident(word) = node.selection
        && let Ok(DecodedExecutionWord::External(reference)) = word.decode()
    {
        let (slot, plan, _) = source.record_pointer(slot_index).map_err(|_| invalid())?;
        if slot.generation != slot_generation {
            return Err(invalid());
        }
        if plan.kind == DescriptorRecordKind::ResidentLiteralArea
            && let Some(kind) = LiteralAreaMapAllocationView::public_root_kind(
                source,
                reference,
                RelocationWordLocation::Root(0),
            )
            .map_err(|_| invalid())?
        {
            let view = LiteralAreaMapAllocationView::at(
                source,
                reference,
                kind,
                RelocationWordLocation::Root(0),
            )
            .map_err(|_| invalid())?;
            let field = view
                .field_at(index, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
            return literal_area_detach_field(source, field);
        }
        if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
            let view = LiteralAreaObjectView::at(
                source,
                reference,
                RelocationWordLocation::Root(0),
            )
            .map_err(|_| invalid())?;
            let physical_index = match view.shape() {
                FragmentObjectShape::Cons => index,
                FragmentObjectShape::Tuple | FragmentObjectShape::NativeRecord => index + 1,
                FragmentObjectShape::Fun => index
                    .checked_add(1 + FRAGMENT_FUN_METADATA_WORDS)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                _ => return Err(invalid()),
            };
            let value = view
                .public_value_at(physical_index, RelocationWordLocation::Root(0))
                .map_err(|_| invalid())?
                .ok_or_else(invalid)?;
            return Ok((
                RegionSetDetachSelection::Resident(value),
                RelocationWordLocation::Root(0),
            ));
        }
    }
    let (word, location) = node.field_word(source, index)?;
    Ok((RegionSetDetachSelection::Resident(word), location))
}

fn private_map_detach_field(
    source: &LiveB5Source<'_>,
    link: DirectMapAllocationLink,
    index: usize,
) -> Result<
    (RegionSetDetachSelection, RelocationWordLocation),
    RegionSetFragmentDetachRejection,
> {
    match link {
        DirectMapAllocationLink::Process { space, start, kind } => {
            let view = DirectMapAllocationView::at(source, space, start)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                .filter(|view| view.is_private() && view.kind() == kind)
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            let field_index = start
                .checked_add(index)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
            let field = view
                .field_at(field_index)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            direct_detach_field(field)
        }
        DirectMapAllocationLink::LiteralArea {
            reference,
            generation,
            kind,
        } => {
            if !matches!(
                kind,
                DirectMapAllocationKind::Bitmap { .. }
                    | DirectMapAllocationKind::Leaf
                    | DirectMapAllocationKind::Collision { .. }
            ) {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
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
            let field = view
                .field_at(index, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            literal_area_detach_field(source, field)
        }
    }
}

fn direct_detach_field(
    field: DirectMapAllocationField,
) -> Result<
    (RegionSetDetachSelection, RelocationWordLocation),
    RegionSetFragmentDetachRejection,
> {
    Ok(match field {
        DirectMapAllocationField::PublicValue { location, value } => {
            (RegionSetDetachSelection::Resident(value), location)
        }
        DirectMapAllocationField::PrivateMapLink { location, target } => {
            (RegionSetDetachSelection::PrivateMap(target), location)
        }
    })
}

fn literal_area_detach_field(
    source: &LiveB5Source<'_>,
    field: LiteralAreaMapAllocationField,
) -> Result<
    (RegionSetDetachSelection, RelocationWordLocation),
    RegionSetFragmentDetachRejection,
> {
    Ok(match field {
        LiteralAreaMapAllocationField::PublicValue { value } => (
            RegionSetDetachSelection::Resident(value),
            RelocationWordLocation::Root(0),
        ),
        LiteralAreaMapAllocationField::PrivateMapLink { reference, kind } => {
            let (slot, _) = source
                .literal_area_binding(reference, RelocationWordLocation::Root(0))
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            (
                RegionSetDetachSelection::PrivateMap(DirectMapAllocationLink::LiteralArea {
                    reference,
                    generation: slot.generation,
                    kind,
                }),
                RelocationWordLocation::Root(0),
            )
        }
    })
}

impl RegionSetDetachSource<'_, '_> {
    pub(super) fn original_plan(
        self,
        selection: RegionSetDetachSelection,
        manifest_count: &mut usize,
    ) -> Result<RegionSetDetachDescriptorPlan, RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        let Self::Original(forest) = self else {
            return Err(invalid());
        };
        match selection {
            RegionSetDetachSelection::Store(identity) => {
                forest
                    .original_copy_store(identity)
                    .map_err(|_| invalid())?;
                Ok(RegionSetDetachDescriptorPlan {
                    shape: FragmentObjectShape::HamtMap,
                    fragment_span: 3,
                    manifest: Some(RegionSetDetachManifestMode::PersistentMap {
                        manifest_id: next_detach_manifest_id(manifest_count)?,
                    }),
                    field_count: 0,
                })
            }
            RegionSetDetachSelection::Fragment {
                identity, object, ..
            } => {
                if object.shape() == FragmentObjectShape::HamtMap {
                    // The old Fragment HAMT form exposes a semantic row
                    // projection, not the selected private node graph. Do
                    // not flatten it into a replacement map while detaching.
                    return Err(invalid());
                }
                let edge = forest
                    .original_copy_fragment(identity)
                    .map_err(|_| invalid())?;
                let backing = edge.semantic_backing().map_err(|_| invalid())?;
                let fields = forest
                    .original_copy_fragment_field_count(identity, object)
                    .map_err(|_| invalid())?;
                let shape = object.shape();
                let span = backing
                    .detach_object_words(object)
                    .map_err(|_| invalid())?
                    .len();
                let manifest = match shape {
                    FragmentObjectShape::Resource => {
                        edge.joined_resource_identity(object)
                            .map_err(|_| invalid())?;
                        Some(RegionSetDetachManifestMode::Resource {
                            manifest_id: next_detach_manifest_id(manifest_count)?,
                        })
                    }
                    FragmentObjectShape::MagicRef => {
                        edge.joined_local_magic_identity(object)
                            .map_err(|_| invalid())?;
                        Some(RegionSetDetachManifestMode::Magic {
                            manifest_id: next_detach_manifest_id(manifest_count)?,
                        })
                    }
                    FragmentObjectShape::Ref
                    | FragmentObjectShape::Port
                    | FragmentObjectShape::Pid => {
                        if edge
                            .joined_external_identity_semantic(object)
                            .map_err(|_| invalid())?
                            .is_some()
                        {
                            let manifest_id = next_detach_manifest_id(manifest_count)?;
                            Some(match shape {
                                FragmentObjectShape::Ref => {
                                    RegionSetDetachManifestMode::ExternalRef { manifest_id }
                                }
                                FragmentObjectShape::Port => {
                                    RegionSetDetachManifestMode::ExternalPort { manifest_id }
                                }
                                _ => RegionSetDetachManifestMode::ExternalPid { manifest_id },
                            })
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                Ok(RegionSetDetachDescriptorPlan {
                    shape,
                    fragment_span: span,
                    manifest,
                    field_count: fields,
                })
            }
            _ => Err(invalid()),
        }
    }
}

impl RegionSetDetachSource<'_, '_> {
    pub(super) fn original_binary_key(
        self,
        selection: RegionSetDetachSelection,
    ) -> Result<Option<RegionSetDetachBinaryLeaseKey>, RegionSetFragmentDetachRejection> {
        use crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection;
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        let (
            Self::Original(forest),
            RegionSetDetachSelection::Fragment {
                identity, object, ..
            },
        ) = (self, selection)
        else {
            return Err(invalid());
        };
        let edge = forest
            .original_copy_fragment(identity)
            .map_err(|_| invalid())?;
        Ok(
            match edge
                .joined_binary_projection(object)
                .map_err(|_| invalid())?
            {
                JoinedFragmentBinaryProjection::Inline { .. } => None,
                JoinedFragmentBinaryProjection::Leased { carrier, .. } => {
                    Some(RegionSetDetachBinaryLeaseKey::Fragment {
                        identity,
                        object: carrier,
                    })
                }
            },
        )
    }
}

pub(super) fn write_binary_projection(
    projection: crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection<'_>,
    actual_key: Option<RegionSetDetachBinaryLeaseKey>,
    mode: Option<RegionSetDetachBinaryMode>,
    nodes: &[RegionSetDetachNode],
    segment: SegmentId,
    words: &mut BuildVec<FragmentStorageWord>,
) -> Result<(), RegionSetFragmentDetachRejection> {
    use crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection;
    match (projection, mode) {
        (
            JoinedFragmentBinaryProjection::Inline {
                kind,
                bit_len,
                data,
            },
            Some(RegionSetDetachBinaryMode::Inline),
        ) => {
            if actual_key.is_some() {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            words.push(
                FragmentStorageWord::from_region_set_header(
                    kind,
                    u64::try_from(data.len() + 2)
                        .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                )
                .map_err(RegionSetFragmentDetachRejection::Word)?,
            );
            words.push(FragmentStorageWord::from_region_set_scalar(
                BINARY_WINDOW_INLINE,
            ));
            words.push(FragmentStorageWord::from_region_set_scalar(bit_len));
            words.extend_from_slice(data);
        }
        (
            JoinedFragmentBinaryProjection::Leased {
                kind,
                bit_len,
                bit_start,
                ..
            },
            Some(mode),
        ) => {
            let (key, carrier_word) = match mode {
                RegionSetDetachBinaryMode::Carrier { key, manifest_id } => (
                    key,
                    FragmentStorageWord::from_region_set_scalar(u64::from(manifest_id.get())),
                ),
                RegionSetDetachBinaryMode::Alias {
                    key,
                    carrier_ordinal,
                } => {
                    let carrier = nodes
                        .get(carrier_ordinal)
                        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    if !matches!(carrier.binary, Some(RegionSetDetachBinaryMode::Carrier { key: other, .. }) if other == key)
                    {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                    (
                        key,
                        FragmentStorageWord::from_region_set_local(
                            FragmentReferenceKind::Boxed,
                            segment,
                            carrier.offset,
                        ),
                    )
                }
                RegionSetDetachBinaryMode::Inline => {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
            };
            if actual_key != Some(key) {
                return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
            }
            words.push(
                FragmentStorageWord::from_region_set_header(kind, 4)
                    .map_err(RegionSetFragmentDetachRejection::Word)?,
            );
            words.push(FragmentStorageWord::from_region_set_scalar(
                if matches!(mode, RegionSetDetachBinaryMode::Carrier { .. }) {
                    BINARY_WINDOW_LEASED
                } else {
                    BINARY_WINDOW_ALIAS
                },
            ));
            words.push(FragmentStorageWord::from_region_set_scalar(bit_len));
            words.push(FragmentStorageWord::from_region_set_scalar(bit_start));
            words.push(carrier_word);
        }
        _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
    }
    Ok(())
}

impl RegionSetDetachSource<'_, '_> {
    /// Author original storage in the same destination and occurrence ledger
    /// as resident storage. Metadata remains original; only owning fields and
    /// manifest ordinals are rewritten.
    #[allow(
        clippy::too_many_arguments,
        reason = "one writer borrows the existing traversal, occurrence ledger and destination"
    )]
    pub(super) fn write_original(
        self,
        node_ordinal: usize,
        nodes: &[RegionSetDetachNode],
        index: &DetachMap<RegionSetDetachCoordinate, usize>,
        bindings: Option<&persistent_literal_copy::PersistentLiteralBindings>,
        copy_literals: bool,
        segment: SegmentId,
        words: &mut BuildVec<FragmentStorageWord>,
    ) -> Result<(), RegionSetFragmentDetachRejection> {
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        let node = nodes.get(node_ordinal).ok_or_else(invalid)?;
        let Self::Original(forest) = self else {
            return Err(invalid());
        };
        let raw = match node.selection {
            RegionSetDetachSelection::Fragment {
                identity, object, ..
            } => {
                let edge = forest
                    .original_copy_fragment(identity)
                    .map_err(|_| invalid())?;
                if matches!(
                    node.shape,
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                ) {
                    return write_binary_projection(
                        edge.joined_binary_projection(object)
                            .map_err(|_| invalid())?,
                        self.original_binary_key(node.selection)?,
                        node.binary,
                        nodes,
                        segment,
                        words,
                    );
                }
                Some(
                    edge.semantic_backing()
                        .map_err(|_| invalid())?
                        .detach_object_words(object)
                        .map_err(|_| invalid())?,
                )
            }
            RegionSetDetachSelection::Store(_) => None,
            _ => return Err(invalid()),
        };
        let field_start = match node.shape {
            FragmentObjectShape::Cons => 0,
            FragmentObjectShape::Tuple => {
                words.push(
                    FragmentStorageWord::from_region_set_header(
                        ObjectKind::Tuple,
                        node.field_count as u64,
                    )
                    .map_err(RegionSetFragmentDetachRejection::Word)?,
                );
                0
            }
            FragmentObjectShape::FlatMap => {
                let RegionSetDetachSelection::Fragment { object, .. } = node.selection else {
                    return Err(invalid());
                };
                if object.shape() != FragmentObjectShape::FlatMap {
                    // A semantic row view cannot be turned into the
                    // canonical FlatMap node graph without constructing a new
                    // keys tuple. Keep that conversion out of the copier.
                    return Err(invalid());
                }
                let pair_count = node.field_count.checked_sub(1).ok_or_else(invalid)?;
                let payload_words = node.field_count.checked_add(1).ok_or_else(invalid)?;
                words.push(
                    FragmentStorageWord::from_region_set_header(
                        ObjectKind::FlatMap,
                        u64::try_from(payload_words)
                            .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                    )
                    .map_err(RegionSetFragmentDetachRejection::Word)?,
                );
                words.push(FragmentStorageWord::from_region_set_scalar(
                    u64::try_from(pair_count)
                        .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                ));
                0
            }
            FragmentObjectShape::HamtMap => {
                let (RegionSetDetachSelection::Store(identity), Some(manifest)) =
                    (node.selection, node.manifest)
                else {
                    return Err(invalid());
                };
                let RegionSetDetachManifestMode::PersistentMap { manifest_id } = manifest else {
                    return Err(invalid());
                };
                forest
                    .original_copy_store(identity)
                    .map_err(|_| invalid())?;
                words.push(
                    FragmentStorageWord::from_region_set_header(ObjectKind::HamtMap, 2)
                        .map_err(RegionSetFragmentDetachRejection::Word)?,
                );
                words.push(FragmentStorageWord::from_region_set_scalar(
                    crate::execution_word::structural_fragment::FRAGMENT_PERSISTENT_MAP_MARKER,
                ));
                words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                    manifest_id.get(),
                )));
                return Ok(());
            }
            FragmentObjectShape::Fun => {
                let raw = raw.ok_or_else(invalid)?;
                words.push(*raw.first().ok_or_else(invalid)?);
                let RegionSetDetachSelection::Fragment {
                    identity, object, ..
                } = node.selection
                else {
                    return Err(invalid());
                };
                let edge = forest
                    .original_copy_fragment(identity)
                    .map_err(|_| invalid())?;
                let fun = edge
                    .semantic_backing()
                    .map_err(|_| invalid())?
                    .fun_projection(object)
                    .map_err(|_| invalid())?;
                words.push(FragmentStorageWord::from_region_set_scalar(
                    if copy_literals {
                        fun.carrier.literal_copy()
                    } else {
                        fun.carrier
                    }
                    .fragment_tag(),
                ));
                words.extend_from_slice(&fun.metadata[1..]);
                0
            }
            FragmentObjectShape::NativeRecord => {
                let raw = raw.ok_or_else(invalid)?;
                let first = raw
                    .len()
                    .checked_sub(node.field_count)
                    .ok_or_else(invalid)?;
                words.extend_from_slice(&raw[..first]);
                0
            }
            _ => {
                let raw = raw.ok_or_else(invalid)?;
                if let Some(mode) = node.manifest {
                    let last = raw.len().checked_sub(1).ok_or_else(invalid)?;
                    words.extend_from_slice(&raw[..last]);
                    words.push(FragmentStorageWord::from_region_set_scalar(u64::from(
                        mode.id().get(),
                    )));
                } else {
                    words.extend_from_slice(raw);
                }
                return Ok(());
            }
        };
        for field in field_start..node.field_count {
            let (selection, location) = self.field(node, field)?;
            let occurrence = bindings.and_then(|bindings| bindings.child(node_ordinal, field));
            words.push(detach::encode_detached_selection_with_occurrence(
                self, nodes, index, segment, selection, location, occurrence,
            )?);
        }
        Ok(())
    }
}

impl RegionSetDetachSource<'_, '_> {
    pub(super) fn original_manifest(
        self,
        node: &RegionSetDetachNode,
        segment: SegmentId,
    ) -> Result<
        Option<(NonZeroU32, RegionSetDetachBinaryManifestEntry)>,
        RegionSetFragmentDetachRejection,
    > {
        use crate::execution_word::fragment_lifecycle::{
            B5ExternalIdentityHandoff, JoinedFragmentBinaryProjection,
        };
        let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
        let allocation = || RegionSetFragmentDetachRejection::AllocationFailure;
        let Self::Original(forest) = self else {
            return Err(invalid());
        };
        if let RegionSetDetachSelection::Store(identity) = node.selection {
            let Some(RegionSetDetachManifestMode::PersistentMap { manifest_id }) = node.manifest
            else {
                return Err(invalid());
            };
            let offset = node
                .offset
                .get()
                .checked_add(2)
                .and_then(|offset| WordOffset::new(offset).ok())
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
            let store = forest
                .original_copy_store(identity)
                .map_err(|_| invalid())?
                .clone_for_root()
                .into_map_pair_store();
            return Ok(Some((
                manifest_id,
                RegionSetDetachBinaryManifestEntry::persistent_map(store, segment, offset),
            )));
        }
        let RegionSetDetachSelection::Fragment {
            identity, object, ..
        } = node.selection
        else {
            return Err(invalid());
        };
        let edge = forest
            .original_copy_fragment(identity)
            .map_err(|_| invalid())?;
        let (id, field) = match (node.binary, node.manifest) {
            (Some(RegionSetDetachBinaryMode::Carrier { manifest_id, .. }), None) => {
                (manifest_id, 4)
            }
            (None, Some(mode)) => (
                mode.id(),
                match mode {
                    RegionSetDetachManifestMode::ExternalRef { .. }
                    | RegionSetDetachManifestMode::ExternalPort { .. }
                    | RegionSetDetachManifestMode::ExternalPid { .. } => 2,
                    RegionSetDetachManifestMode::Resource { .. }
                    | RegionSetDetachManifestMode::Magic { .. } => 1,
                    RegionSetDetachManifestMode::PersistentMap { .. } => return Err(invalid()),
                },
            ),
            (None, None)
            | (
                Some(RegionSetDetachBinaryMode::Inline | RegionSetDetachBinaryMode::Alias { .. }),
                None,
            ) => return Ok(None),
            _ => return Err(invalid()),
        };
        let offset = node
            .offset
            .get()
            .checked_add(field)
            .and_then(|offset| WordOffset::new(offset).ok())
            .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
        let entry = match (node.binary, node.manifest) {
            (Some(RegionSetDetachBinaryMode::Carrier { key, .. }), None) => {
                let JoinedFragmentBinaryProjection::Leased { carrier, owner, .. } = edge
                    .joined_binary_projection(object)
                    .map_err(|_| invalid())?
                else {
                    return Err(invalid());
                };
                if key
                    != (RegionSetDetachBinaryLeaseKey::Fragment {
                        identity,
                        object: carrier,
                    })
                {
                    return Err(invalid());
                }
                RegionSetDetachBinaryManifestEntry::new(
                    owner.clone_pinned_exact().map_err(|_| invalid())?,
                    segment,
                    offset,
                )
            }
            (None, Some(RegionSetDetachManifestMode::Resource { .. })) => {
                let resource = edge
                    .joined_resource_identity(object)
                    .map_err(|_| invalid())?;
                RegionSetDetachBinaryManifestEntry::resource(
                    resource.clone_resource(),
                    segment,
                    offset,
                )
                .map_err(|owner| {
                    drop(owner);
                    allocation()
                })?
            }
            (None, Some(RegionSetDetachManifestMode::Magic { .. })) => {
                edge.joined_local_magic_identity(object)
                    .map_err(|_| invalid())?;
                let magic = edge
                    .joined_magic_projection(object)
                    .map_err(|_| invalid())?;
                RegionSetDetachBinaryManifestEntry::magic(
                    magic.identity.clone(),
                    magic.payload.clone(),
                    segment,
                    offset,
                )
                .map_err(|parts| {
                    drop(parts);
                    allocation()
                })?
            }
            (None, Some(mode)) => {
                let handoff = edge
                    .clone_external_identity_for_detach(object)
                    .map_err(|_| invalid())?
                    .ok_or_else(invalid)?;
                match (mode, handoff) {
                    (
                        RegionSetDetachManifestMode::ExternalRef { .. },
                        B5ExternalIdentityHandoff::Ref(owner),
                    ) => RegionSetDetachBinaryManifestEntry::external_ref(owner, segment, offset)
                        .map_err(|owner| {
                        drop(owner);
                        allocation()
                    })?,
                    (
                        RegionSetDetachManifestMode::ExternalPort { .. },
                        B5ExternalIdentityHandoff::Port(owner),
                    ) => RegionSetDetachBinaryManifestEntry::external_port(owner, segment, offset)
                        .map_err(|owner| {
                            drop(owner);
                            allocation()
                        })?,
                    (
                        RegionSetDetachManifestMode::ExternalPid { .. },
                        B5ExternalIdentityHandoff::Pid(owner),
                    ) => RegionSetDetachBinaryManifestEntry::external_pid(owner, segment, offset)
                        .map_err(|owner| {
                        drop(owner);
                        allocation()
                    })?,
                    _ => return Err(invalid()),
                }
            }
            _ => return Err(invalid()),
        };
        Ok(Some((id, entry)))
    }
}

/// Borrow the existing destination publication authority. This retains no
/// scheduler lease or independent shutdown owner.
#[derive(Clone, Copy)]
pub(super) enum RegionSetDetachPublication<'publication> {
    Resident(&'publication SchedulerTermLease),
    Original(&'publication crate::FragmentVmDomain),
}

impl RegionSetDetachPublication<'_> {
    pub(super) fn vm(self) -> VmIdentityDomain {
        match self {
            Self::Resident(lease) => lease.vm_identity_domain(),
            Self::Original(domain) => domain.vm_identity_domain(),
        }
    }

    pub(super) fn seal(
        self,
        proof: crate::ValidatedFragmentStorageProof,
        entries: impl Into<
            crate::execution_word::structural_fragment::FragmentBox<
                RegionSetDetachBinaryManifestEntry,
            >,
        >,
        faults: RegionSetFragmentDetachFaultSelector,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        let entries = entries.into();
        #[cfg(not(test))]
        let _ = faults;
        #[cfg(test)]
        if faults.matches(RegionSetFragmentDetachFaultPoint::LifecycleManifestAllocation) {
            return match self {
                Self::Resident(lease) => {
                    lease.seal_region_set_detach_manifest_fault(proof, entries)
                }
                Self::Original(domain) => {
                    domain.seal_region_set_detach_manifest_fault(proof, entries)
                }
            };
        }
        #[cfg(test)]
        if faults.matches(RegionSetFragmentDetachFaultPoint::LifecycleAfterJoin) {
            return match self {
                Self::Resident(lease) => {
                    lease.seal_region_set_detach_after_join_fault(proof, entries)
                }
                Self::Original(domain) => {
                    domain.seal_region_set_detach_after_join_fault(proof, entries)
                }
            };
        }
        #[cfg(test)]
        if faults.matches(RegionSetFragmentDetachFaultPoint::LifecycleSealPublication) {
            return match self {
                Self::Resident(lease) => {
                    lease.seal_region_set_detach_publication_fault(proof, entries)
                }
                Self::Original(domain) => {
                    domain.seal_region_set_detach_publication_fault(proof, entries)
                }
            };
        }
        match self {
            Self::Resident(lease) => lease.seal_region_set_detach(proof, entries),
            Self::Original(domain) => domain.seal_region_set_detach(proof, entries),
        }
    }
}
