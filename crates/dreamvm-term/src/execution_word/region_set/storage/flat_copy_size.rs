//! Borrowed copied-word observation over the original qualified graph.

use super::map_allocation::{direct_hamt_child, node_kind};
use super::semantic_source::map_direct_hamt_semantic_rejection;
use super::*;
use crate::execution_word::persistent_map_store::{
    FixedMapKeyState, SemanticWorkspaceBudget, exact_semantic_value_hash_using_budget,
};
use crate::execution_word::structural_fragment::{
    FragmentBackingV1, FragmentStructuralHamtNodeKind, FragmentStructuralMapCursor,
};

fn actual_direct_hamt_words(
    source: &LiveB5Source<'_>,
    root: DirectHamtNodeRef,
    pair_count: usize,
) -> Result<u64, PersistentMapRejection> {
    let mut pending = Vec::new();
    pending
        .try_reserve(1)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "copied HAMT node stack",
        })?;
    pending.push(root);
    let mut words = 0_u64;
    let mut entries = 0_usize;
    while let Some(node) = pending.pop() {
        let (header, children) = match node_kind(node) {
            DirectMapAllocationKind::HamtHead { bitmap, map_size } if map_size == pair_count => {
                (2_u64, bitmap.count_ones() as usize)
            }
            DirectMapAllocationKind::Bitmap { bitmap } => (1_u64, bitmap.count_ones() as usize),
            DirectMapAllocationKind::Collision { entry_count } => (1_u64, entry_count),
            DirectMapAllocationKind::Leaf
            | DirectMapAllocationKind::FlatMap { .. }
            | DirectMapAllocationKind::HamtHead { .. } => {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
        };
        words = words
            .checked_add(header)
            .and_then(|sum| sum.checked_add(children as u64))
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        for ordinal in 0..children {
            let child = direct_hamt_child(source, node, ordinal)
                .map_err(map_direct_hamt_semantic_rejection)?;
            match node_kind(child) {
                DirectMapAllocationKind::Leaf => {
                    words = words
                        .checked_add(2)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                    entries = entries
                        .checked_add(1)
                        .ok_or(PersistentMapRejection::CounterOverflow)?;
                }
                DirectMapAllocationKind::Bitmap { .. }
                | DirectMapAllocationKind::Collision { .. } => {
                    pending
                        .try_reserve(1)
                        .map_err(|_| PersistentMapRejection::Storage {
                            stage: "copied HAMT node stack",
                        })?;
                    pending.push(child);
                }
                DirectMapAllocationKind::FlatMap { .. }
                | DirectMapAllocationKind::HamtHead { .. } => {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
            }
        }
    }
    if entries != pair_count {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    Ok(words)
}

fn actual_store_hamt_words(
    root: crate::otp_hamt::OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>,
    pair_count: usize,
) -> Result<u64, PersistentMapRejection> {
    let (words, entries) =
        crate::otp_hamt::flat_copy_actual_container_words(root).map_err(|error| match error {
            crate::otp_hamt::OtpHamtError::Semantic(never) => match never {},
            crate::otp_hamt::OtpHamtError::Storage(stage) => {
                PersistentMapRejection::Storage { stage }
            }
            _ => PersistentMapRejection::InvalidFragmentProjection,
        })?;
    if entries != pair_count {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    Ok(words)
}

fn actual_fragment_hamt_words(
    backing: &FragmentBackingV1,
    root: ResolvedFragmentRoot,
    pair_count: usize,
) -> Result<u64, PersistentMapRejection> {
    let mut pending = Vec::new();
    pending
        .try_reserve(1)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "copied Fragment HAMT node stack",
        })?;
    pending.push(root);
    let mut words = 0_u64;
    let mut entries = 0_usize;
    while let Some(node) = pending.pop() {
        let projection = backing
            .structural_hamt_node(node)
            .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
        let header = match projection.kind {
            FragmentStructuralHamtNodeKind::Head { map_size, .. } if map_size == pair_count => 2,
            FragmentStructuralHamtNodeKind::Bitmap { .. }
            | FragmentStructuralHamtNodeKind::Collision { .. } => 1,
            _ => return Err(PersistentMapRejection::InvalidFragmentProjection),
        };
        words = words
            .checked_add(header + projection.children.len() as u64)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        for ordinal in 0..projection.children.len() {
            let child = backing
                .structural_hamt_child(node, ordinal)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let child_projection = backing
                .structural_hamt_node(child)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            if child_projection.kind == FragmentStructuralHamtNodeKind::Leaf {
                words = words
                    .checked_add(2)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
                entries = entries
                    .checked_add(1)
                    .ok_or(PersistentMapRejection::CounterOverflow)?;
            } else {
                pending
                    .try_reserve(1)
                    .map_err(|_| PersistentMapRejection::Storage {
                        stage: "copied Fragment HAMT node stack",
                    })?;
                pending.push(child);
            }
        }
    }
    if entries != pair_count {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    }
    Ok(words)
}

impl RegionSetTermRef<'_> {
    /// Count logical BEAM words needed by a flat copy of this value.
    ///
    /// Shared child edges count repeatedly and literals remain included.
    /// HAMT containers use the current owner's canonical routes; this is not
    /// a census of RegionSet allocation bytes or unique live objects.
    ///
    /// # Errors
    /// Returns allocation refusal, count overflow or malformed source storage.
    #[doc(hidden)]
    pub fn flat_copy_words(&self) -> Result<u64, RegionSetTermProjectionRejection> {
        let source = SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        };
        count(&source).map_err(term_ref::map_live_semantic_rejection)
    }
}

fn container_words(
    source: &SocketMessageSource<'_>,
    object: SocketMessageObject<'_>,
    header: SemanticObjectHeader<'_>,
) -> Result<u64, PersistentMapRejection> {
    if let Some(words) = semantic_container_copy_words(header)? {
        return Ok(words);
    }
    let SemanticObjectHeader::Map { pair_count, .. } = header else {
        return Err(PersistentMapRejection::InvalidFragmentProjection);
    };
    if let Some(root) = source.map_hash_node(object)? {
        return actual_store_hamt_words(root, pair_count);
    }
    let budget = SemanticWorkspaceBudget::new(MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES);
    match object {
        SocketMessageObject::Live(object @ LiveSemanticObject::Resident(_))
            if source.live.direct_hamt_root(object)?.is_some() =>
        {
            let (root, map_size) = source
                .live
                .direct_hamt_root(object)?
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if map_size != pair_count {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            actual_direct_hamt_words(&source.live.source, root, pair_count)
        }
        SocketMessageObject::Live(LiveSemanticObject::Resident(
            LiveResidentSemanticObject::Descriptor(reference),
        )) if reference.kind == DescriptorRecordKind::HamtMap => {
            let descriptor = source
                .live
                .owner
                .project_hamt_descriptor(reference)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            let mut origin_routes = Vec::new();
            for entry in descriptor.origins.entries() {
                origin_routes
                    .try_reserve(1)
                    .map_err(|_| PersistentMapRejection::Storage {
                        stage: "copied map routes",
                    })?;
                let value =
                    source.origin_value(descriptor, *entry.key(), ResidentMapOriginRole::Key)?;
                let (digest, _) = exact_semantic_value_hash_using_budget(
                    &FixedMapKeyState,
                    source,
                    value,
                    &budget,
                )?;
                origin_routes.push(MapKeyHash64::from_raw(digest));
            }
            descriptor
                .store
                .flat_copy_hamt_words(origin_routes.into_iter())
        }
        SocketMessageObject::Persistent(SocketPersistentObject::Fragment { root, resolved })
            if resolved.shape() == FragmentObjectShape::HamtMap =>
        {
            actual_fragment_hamt_words(
                socket_persistent_fragment_backing(root)?,
                resolved,
                pair_count,
            )
        }
        _ => {
            // Large Flat descriptors and raw Fragment pair payloads
            // have no cached routes. Reuse canonical key hashing over
            // their original borrowed fields, as map iteration does.
            let mut routes = Vec::new();
            routes
                .try_reserve_exact(pair_count)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "copied map routes",
                })?;
            for key in 0..pair_count {
                let value = source.object_field_value(object, key)?;
                let (digest, _) = exact_semantic_value_hash_using_budget(
                    &FixedMapKeyState,
                    source,
                    value,
                    &budget,
                )?;
                routes.push(MapKeyHash64::from_raw(digest));
            }
            crate::otp_hamt::flat_copy_container_words(routes.into_iter()).map_err(|error| {
                match error {
                    crate::otp_hamt::OtpHamtError::Semantic(never) => match never {},
                    crate::otp_hamt::OtpHamtError::Storage(stage) => {
                        PersistentMapRejection::Storage { stage }
                    }
                    _ => PersistentMapRejection::InvalidFragmentProjection,
                }
            })
        }
    }
}

// Persistent object keys compare only their borrowed owner address and sealed
// fragment coordinates. Allocator accounting inside those owners cannot change
// their Eq/Hash identity during this lexical graph loan.
#[allow(
    clippy::large_enum_variant,
    reason = "map cursors live in a separate map-only stack; boxing would allocate per visited map"
)]
enum MapFields<'source> {
    Resident {
        root: DirectHamtNodeRef,
        pair_count: usize,
        cursor: DirectHamtPairCursor,
        values_started: bool,
    },
    Hybrid {
        descriptor: &'source HamtDescriptor,
        pair_count: usize,
        base_count: usize,
        checkpoint: PersistentMapSnapshotCheckpoint,
        origins:
            crate::otp_hamt::OtpHamtIter<'source, ResidentMapOriginToken, ResidentMapOriginToken>,
        values_started: bool,
    },
    Persistent {
        store: &'source PersistentMapStore,
        pair_count: usize,
        checkpoint: PersistentMapSnapshotCheckpoint,
        values_started: bool,
    },
    Fragment {
        root: &'source PersistentRoot,
        resolved: ResolvedFragmentRoot,
        pair_count: usize,
        cursor: FragmentStructuralMapCursor,
        values_started: bool,
    },
}

fn next_map_field<'source>(
    source: &'source SocketMessageSource<'source>,
    fields: &mut MapFields<'source>,
    index: usize,
) -> Result<SemanticValue<'source, SocketMessageObject<'source>>, PersistentMapRejection> {
    let (pair, is_value) = match fields {
        MapFields::Resident { pair_count, .. }
        | MapFields::Hybrid { pair_count, .. }
        | MapFields::Persistent { pair_count, .. }
        | MapFields::Fragment { pair_count, .. } => {
            let field_count = (*pair_count)
                .checked_mul(2)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if index >= field_count {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            if index < *pair_count {
                (index, false)
            } else {
                (index - *pair_count, true)
            }
        }
    };
    match fields {
        MapFields::Resident {
            root,
            pair_count,
            cursor,
            values_started,
        } => {
            if is_value && !*values_started {
                *cursor = DirectHamtPairCursor::new(*pair_count);
                *values_started = true;
            }
            let [key, value] = cursor
                .next_pair(&source.live.source, *root)
                .map_err(map_direct_hamt_semantic_rejection)?
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            source.word_value(if is_value { value } else { key })
        }
        MapFields::Hybrid {
            descriptor,
            base_count,
            checkpoint,
            origins,
            values_started,
            ..
        } => {
            if is_value && !*values_started {
                *checkpoint = PersistentMapSnapshotCheckpoint::Initial;
                *origins = descriptor.origins.map.iter();
                *values_started = true;
            }
            if pair < *base_count {
                let PersistentMapSnapshotBorrowedSelection::Selected {
                    key,
                    value,
                    next_checkpoint,
                    ..
                } = descriptor.store.representation_snapshot_borrowed_entry(
                    *checkpoint,
                    PersistentMapSnapshotDirection::Forward,
                )?
                else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                *checkpoint = next_checkpoint;
                source.persistent_value(if is_value { value } else { key })
            } else {
                if pair == *base_count
                    && !matches!(
                        descriptor.store.representation_snapshot_borrowed_entry(
                            *checkpoint,
                            PersistentMapSnapshotDirection::Forward,
                        )?,
                        PersistentMapSnapshotBorrowedSelection::End { .. }
                    )
                {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                }
                let entry = origins
                    .next()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                source.origin_value(
                    descriptor,
                    if is_value {
                        *entry.value()
                    } else {
                        *entry.key()
                    },
                    if is_value {
                        ResidentMapOriginRole::Value
                    } else {
                        ResidentMapOriginRole::Key
                    },
                )
            }
        }
        MapFields::Persistent {
            store,
            checkpoint,
            values_started,
            ..
        } => {
            if is_value && !*values_started {
                *checkpoint = PersistentMapSnapshotCheckpoint::Initial;
                *values_started = true;
            }
            let PersistentMapSnapshotBorrowedSelection::Selected {
                key,
                value,
                next_checkpoint,
                ..
            } = store.representation_snapshot_borrowed_entry(
                *checkpoint,
                PersistentMapSnapshotDirection::Forward,
            )?
            else {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            };
            *checkpoint = next_checkpoint;
            source.persistent_value(if is_value { value } else { key })
        }
        MapFields::Fragment {
            root,
            resolved,
            cursor,
            values_started,
            ..
        } => {
            let backing = socket_persistent_fragment_backing(root)?;
            if is_value && !*values_started {
                *cursor = backing.structural_map_projection(*resolved)?.cursor()?;
                *values_started = true;
            }
            let (key, value) = cursor
                .next_pair(backing)?
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            Ok(
                match socket_persistent_fragment_word(root, if is_value { value } else { key })? {
                    SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(SocketMessageObject::Persistent(object))
                    }
                },
            )
        }
    }
}

fn map_fields_are_exhausted(
    source: &SocketMessageSource<'_>,
    fields: &mut MapFields<'_>,
) -> Result<bool, PersistentMapRejection> {
    match fields {
        MapFields::Resident {
            root,
            cursor,
            values_started,
            ..
        } => Ok(*values_started
            && cursor
                .next_pair(&source.live.source, *root)
                .map_err(map_direct_hamt_semantic_rejection)?
                .is_none()),
        MapFields::Hybrid {
            descriptor,
            checkpoint,
            origins,
            values_started,
            ..
        } => Ok(*values_started
            && matches!(
                descriptor.store.representation_snapshot_borrowed_entry(
                    *checkpoint,
                    PersistentMapSnapshotDirection::Forward,
                )?,
                PersistentMapSnapshotBorrowedSelection::End { .. }
            )
            && origins.next().is_none()),
        MapFields::Persistent {
            store,
            checkpoint,
            values_started,
            ..
        } => Ok(*values_started
            && matches!(
                store.representation_snapshot_borrowed_entry(
                    *checkpoint,
                    PersistentMapSnapshotDirection::Forward,
                )?,
                PersistentMapSnapshotBorrowedSelection::End { .. }
            )),
        MapFields::Fragment {
            root,
            cursor,
            values_started,
            ..
        } => Ok(*values_started
            && cursor
                .next_pair(socket_persistent_fragment_backing(root)?)?
                .is_none()),
    }
}

#[allow(clippy::mutable_key_type)]
pub(super) fn count(source: &SocketMessageSource<'_>) -> Result<u64, PersistentMapRejection> {
    struct Frame<Object> {
        object: Object,
        next: usize,
        fields: usize,
        words: u64,
        has_map_fields: bool,
    }
    let mut stack: Vec<Frame<SocketMessageObject<'_>>> = Vec::new();
    let mut map_fields: Vec<MapFields<'_>> = Vec::new();
    let mut completed: HashMap<_, _, CoordinateHashState> =
        HashMap::with_hasher(CoordinateHashState);
    let mut active: HashSet<_, CoordinateHashState> = HashSet::with_hasher(CoordinateHashState);
    let mut value = source.root_value()?;
    loop {
        let words = match value {
            SemanticValue::Scalar(scalar) => semantic_scalar_flat_copy_words(scalar)?,
            SemanticValue::Object(object) => {
                if let Some(words) = completed.get(&object) {
                    *words
                } else {
                    if active.contains(&object) {
                        return Err(PersistentMapRejection::InvalidFragmentProjection);
                    }
                    let header = source.object_header(object)?;
                    let fields = header.value_count();
                    let words = container_words(source, object, header)?;
                    let mut map_fields_for_object = match object {
                        SocketMessageObject::Live(LiveSemanticObject::Resident(
                            LiveResidentSemanticObject::Descriptor(reference),
                        )) if reference.kind == DescriptorRecordKind::HamtMap => {
                            let descriptor = source
                                .live
                                .owner
                                .project_hamt_descriptor(reference)
                                .map_err(|_| {
                                PersistentMapRejection::InvalidFragmentProjection
                            })?;
                            let SemanticObjectHeader::Map {
                                pair_count: observed,
                                ..
                            } = header
                            else {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            };
                            if descriptor.logical_len()? != observed {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            }
                            Some(MapFields::Hybrid {
                                descriptor,
                                pair_count: observed,
                                base_count: descriptor.store.len(),
                                checkpoint: PersistentMapSnapshotCheckpoint::Initial,
                                origins: descriptor.origins.map.iter(),
                                values_started: false,
                            })
                        }
                        SocketMessageObject::Live(object) => source
                            .live
                            .direct_hamt_root(object)?
                            .map(|(root, pair_count)| {
                                if !matches!(header, SemanticObjectHeader::Map {
                                    pair_count: observed,
                                    ..
                                } if observed == pair_count)
                                {
                                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                                }
                                Ok(MapFields::Resident {
                                    root,
                                    pair_count,
                                    cursor: DirectHamtPairCursor::new(pair_count),
                                    values_started: false,
                                })
                            })
                            .transpose()?,
                        SocketMessageObject::Persistent(SocketPersistentObject::Map(store)) => {
                            let SemanticObjectHeader::Map {
                                pair_count: observed,
                                ..
                            } = header
                            else {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            };
                            if store.len() != observed {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            }
                            Some(MapFields::Persistent {
                                store,
                                pair_count: observed,
                                checkpoint: PersistentMapSnapshotCheckpoint::Initial,
                                values_started: false,
                            })
                        }
                        SocketMessageObject::Persistent(SocketPersistentObject::Fragment {
                            root,
                            resolved,
                        }) if matches!(
                            resolved.shape(),
                            FragmentObjectShape::FlatMap | FragmentObjectShape::HamtMap
                        ) =>
                        {
                            let SemanticObjectHeader::Map { pair_count, .. } = header else {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            };
                            let cursor = socket_persistent_fragment_backing(root)?
                                .structural_map_projection(resolved)?
                                .cursor()?;
                            if cursor.pair_count() != pair_count {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            }
                            Some(MapFields::Fragment {
                                root,
                                resolved,
                                pair_count,
                                cursor,
                                values_started: false,
                            })
                        }
                        SocketMessageObject::Persistent(_) => None,
                    };
                    if fields == 0 {
                        words
                    } else {
                        stack
                            .try_reserve(1)
                            .map_err(|_| PersistentMapRejection::Storage {
                                stage: "copied-size traversal",
                            })?;
                        active
                            .try_reserve(1)
                            .map_err(|_| PersistentMapRejection::Storage {
                                stage: "copied-size active path",
                            })?;
                        if map_fields_for_object.is_some() {
                            map_fields.try_reserve(1).map_err(|_| {
                                PersistentMapRejection::Storage {
                                    stage: "copied-size HAMT cursors",
                                }
                            })?;
                        }
                        let first = match map_fields_for_object.as_mut() {
                            Some(fields) => next_map_field(source, fields, 0)?,
                            None => source.object_field_value(object, 0)?,
                        };
                        active.insert(object);
                        let has_map_fields = map_fields_for_object.is_some();
                        if let Some(fields) = map_fields_for_object {
                            map_fields.push(fields);
                        }
                        stack.push(Frame {
                            object,
                            next: 1,
                            fields,
                            words,
                            has_map_fields,
                        });
                        value = first;
                        continue;
                    }
                }
            }
        };
        let mut subtotal = words;
        loop {
            let Some(frame) = stack.last_mut() else {
                return Ok(subtotal);
            };
            frame.words = frame
                .words
                .checked_add(subtotal)
                .ok_or(PersistentMapRejection::CounterOverflow)?;
            if frame.next < frame.fields {
                value = if frame.has_map_fields {
                    next_map_field(
                        source,
                        map_fields
                            .last_mut()
                            .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                        frame.next,
                    )?
                } else {
                    source.object_field_value(frame.object, frame.next)?
                };
                frame.next += 1;
                break;
            }
            if frame.has_map_fields
                && !map_fields_are_exhausted(
                    source,
                    map_fields
                        .last_mut()
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                )?
            {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            let frame = stack.pop().expect("the completed frame is present");
            if frame.has_map_fields {
                map_fields
                    .pop()
                    .expect("a map frame owns the last pair cursor");
            }
            active.remove(&frame.object);
            completed
                .try_reserve(1)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "copied-size completed objects",
                })?;
            completed.insert(frame.object, frame.words);
            subtotal = frame.words;
        }
    }
}
