//! Checked direct map-allocation views shared by semantic readers and GC.

use super::*;

/// One checked target for a private map edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectMapAllocationLink {
    /// A private allocation in this process heap.
    Process {
        space: DirectSpace,
        start: usize,
        kind: DirectMapAllocationKind,
    },
    /// A private allocation in a bound immutable literal area.
    LiteralArea {
        reference: ExternalReference,
        generation: DescriptorSlotGeneration,
        kind: DirectMapAllocationKind,
    },
}

/// One exact role carried by a direct map allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectMapAllocationField {
    /// A BEAM value stored in a FlatMap, leaf, or public keys tuple.
    PublicValue {
        location: RelocationWordLocation,
        value: ExecutionWord,
    },
    /// A private HAMT node, leaf, or collision-tuple edge.
    PrivateMapLink {
        location: RelocationWordLocation,
        target: DirectMapAllocationLink,
    },
}

/// One typed field in an immutable area map allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiteralAreaMapAllocationField {
    /// Ordinary BEAM term value, qualified by this literal area binding.
    PublicValue { value: ExecutionWord },
    /// Private node edge within this same immutable area graph.
    PrivateMapLink {
        reference: ExternalReference,
        kind: DirectMapAllocationKind,
    },
}

/// Typed direct map allocation shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectMapAllocationKind {
    /// Public FlatMap head, including its actual keys-tuple edge.
    FlatMap { pair_count: usize },
    /// Public HAMT head. `bitmap` selects private node links.
    HamtHead { bitmap: u16, map_size: usize },
    /// Private bitmap node.
    Bitmap { bitmap: u16 },
    /// Private key/value leaf cons.
    Leaf,
    /// Private ordered collision tuple.
    Collision { entry_count: usize },
}

/// One public pair supplied to the direct resident HAMT builder.
///
/// Entries arrive in the canonical BEAM key order. That order is retained for
/// every full-hash collision tuple.
#[derive(Clone, Copy)]
pub(super) struct DirectHamtBuildEntry {
    pub(super) hash: MapKeyHash64,
    pub(super) key: ExecutionWord,
    pub(super) value: ExecutionWord,
}

/// Initialized direct allocations for one newly built resident HAMT.
pub(super) struct DirectHamtBuild {
    pub(super) words: BuildVec<ObjectStorageWord>,
    pub(super) starts: BuildVec<DirectStartMetadata>,
    pub(super) root: ExecutionWord,
    pub(super) semantic_words: u64,
}

/// Build one complete direct HAMT from canonically ordered public pairs.
///
/// This is used at the FlatMap promotion boundary. Ordinary point updates use
/// the same node geometry while copying only the changed route.
pub(super) fn build_direct_hamt(
    destination: &RegionSetCore,
    start: usize,
    entries: &[DirectHamtBuildEntry],
) -> Result<DirectHamtBuild, B5RelocationRejection> {
    if entries.is_empty() {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let word_count = direct_hamt_word_count(entries, 0, true)?;
    let mut words = BuildVec::new_in(capture_allocator());
    words
        .try_reserve_exact(word_count)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    let mut starts = BuildVec::new_in(capture_allocator());
    starts
        .try_reserve_exact(word_count)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    if words.capacity() != word_count || starts.capacity() != word_count {
        return Err(B5RelocationRejection::TraversalAllocationFailure);
    }

    let mut bitmap = 0_u16;
    let mut children = BuildVec::new_in(capture_allocator());
    let child_count = direct_hamt_group_count(entries, 0);
    children
        .try_reserve_exact(child_count)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    if children.capacity() != child_count {
        return Err(B5RelocationRejection::TraversalAllocationFailure);
    }
    for slot in 0..16 {
        let count = direct_hamt_slot_count(entries, 0, slot);
        if count == 0 {
            continue;
        }
        bitmap |= 1_u16 << slot;
        let group = direct_hamt_slot_group(entries, 0, slot, count)?;
        children.push(emit_direct_hamt_node(
            destination,
            start,
            &group,
            1,
            &mut words,
            &mut starts,
        )?);
    }

    let head_start = start
        .checked_add(words.len())
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    let head_pointer = destination_direct_pointer(destination, DirectSpace::Young, head_start)
        .map_err(B5RelocationRejection::Source)?;
    words.push(
        ObjectStorageWord::header(
            ObjectKind::HamtMap,
            u64::try_from(child_count)
                .ok()
                .and_then(|count| count.checked_add(2))
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
        )
        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
    );
    words.push(ObjectStorageWord::from_raw(u64::from(bitmap)));
    words.push(ObjectStorageWord::from_raw(
        u64::try_from(entries.len()).map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
    ));
    for child in children {
        words.push(ObjectStorageWord::execution(child));
    }
    starts.push(DirectStartMetadata::allocated(
        DirectStartShape::Boxed,
        HeapObjectPlacement::Heap,
    ));
    starts.extend((1..3 + child_count).map(|_| {
        DirectStartMetadata::heap(DirectStartShape::Interior)
    }));
    if words.len() != word_count || starts.len() != word_count {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let root = ExecutionWord::direct(head_pointer, DirectKind::Boxed)
        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
    Ok(DirectHamtBuild {
        words,
        starts,
        root,
        semantic_words: direct_hamt_semantic_word_count(entries, 0, true)?,
    })
}

pub(super) fn direct_hamt_physical_words(
    entries: &[DirectHamtBuildEntry],
) -> Result<usize, B5RelocationRejection> {
    direct_hamt_word_count(entries, 0, true)
}

fn direct_hamt_word_count(
    entries: &[DirectHamtBuildEntry],
    depth: usize,
    head: bool,
) -> Result<usize, B5RelocationRejection> {
    if entries.is_empty() {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let base = if head { 3 } else if entries.len() == 1 { return Ok(2); } else { 2 };
    if !head
        && depth == 16
        && entries.iter().all(|entry| entry.hash == entries[0].hash)
    {
        return entries
            .len()
            .checked_mul(3)
            .and_then(|leaves| leaves.checked_add(1))
            .ok_or(B5RelocationRejection::TraversalBoundExceeded);
    }
    if depth >= 16 {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let mut words: usize = base;
    for slot in 0..16 {
        let count = direct_hamt_slot_count(entries, depth, slot);
        if count == 0 {
            continue;
        }
        let group = direct_hamt_slot_group(entries, depth, slot, count)?;
        let child_words = direct_hamt_word_count(&group, depth + 1, false)?;
        words = words
            .checked_add(child_words)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    }
    Ok(words)
}

fn direct_hamt_semantic_word_count(
    entries: &[DirectHamtBuildEntry],
    depth: usize,
    head: bool,
) -> Result<u64, B5RelocationRejection> {
    if entries.is_empty() {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    if !head && entries.len() == 1 {
        return Ok(2);
    }
    if !head
        && depth == 16
        && entries.iter().all(|entry| entry.hash == entries[0].hash)
    {
        let count = u64::try_from(entries.len())
            .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
        return count
            .checked_mul(3)
            .and_then(|leaves| leaves.checked_add(1))
            .ok_or(B5RelocationRejection::TraversalBoundExceeded);
    }
    if depth >= 16 {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let mut words = if head { 2_u64 } else { 1_u64 };
    for slot in 0..16 {
        let count = direct_hamt_slot_count(entries, depth, slot);
        if count == 0 {
            continue;
        }
        let group = direct_hamt_slot_group(entries, depth, slot, count)?;
        words = words
            .checked_add(direct_hamt_semantic_word_count(
                &group,
                depth + 1,
                false,
            )?)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    }
    Ok(words)
}

fn direct_hamt_group_count(entries: &[DirectHamtBuildEntry], depth: usize) -> usize {
    (0..16)
        .filter(|slot| direct_hamt_slot_count(entries, depth, *slot) != 0)
        .count()
}

fn direct_hamt_slot_count(entries: &[DirectHamtBuildEntry], depth: usize, slot: usize) -> usize {
    entries
        .iter()
        .filter(|entry| direct_hamt_route_index(entry.hash, depth) == slot)
        .count()
}

fn direct_hamt_slot_group(
    entries: &[DirectHamtBuildEntry],
    depth: usize,
    slot: usize,
    count: usize,
) -> Result<BuildVec<DirectHamtBuildEntry>, B5RelocationRejection> {
    let mut group = BuildVec::new_in(capture_allocator());
    group
        .try_reserve_exact(count)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    if group.capacity() != count {
        return Err(B5RelocationRejection::TraversalAllocationFailure);
    }
    group.extend(
        entries
            .iter()
            .copied()
            .filter(|entry| direct_hamt_route_index(entry.hash, depth) == slot),
    );
    if group.len() != count {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    Ok(group)
}

fn direct_hamt_route_index(hash: MapKeyHash64, depth: usize) -> usize {
    ((hash.get() >> (depth * 4)) & 0xf) as usize
}

fn emit_direct_hamt_node(
    destination: &RegionSetCore,
    allocation_start: usize,
    entries: &[DirectHamtBuildEntry],
    depth: usize,
    words: &mut BuildVec<ObjectStorageWord>,
    starts: &mut BuildVec<DirectStartMetadata>,
) -> Result<ExecutionWord, B5RelocationRejection> {
    if entries.len() == 1 {
        return emit_direct_hamt_leaf(destination, allocation_start, entries[0], words, starts);
    }
    if depth >= 16 {
        if entries.iter().all(|entry| entry.hash == entries[0].hash) {
            return emit_direct_hamt_collision(
                destination,
                allocation_start,
                entries,
                words,
                starts,
            );
        }
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let child_count = direct_hamt_group_count(entries, depth);
    let mut bitmap = 0_u16;
    let mut children = BuildVec::new_in(capture_allocator());
    children
        .try_reserve_exact(child_count)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    if children.capacity() != child_count {
        return Err(B5RelocationRejection::TraversalAllocationFailure);
    }
    for slot in 0..16 {
        let count = direct_hamt_slot_count(entries, depth, slot);
        if count == 0 {
            continue;
        }
        bitmap |= 1_u16 << slot;
        let group = direct_hamt_slot_group(entries, depth, slot, count)?;
        children.push(emit_direct_hamt_node(
            destination,
            allocation_start,
            &group,
            depth + 1,
            words,
            starts,
        )?);
    }
    let node_start = allocation_start
        .checked_add(words.len())
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    let node_pointer = destination_direct_pointer(destination, DirectSpace::Young, node_start)
        .map_err(B5RelocationRejection::Source)?;
    words.push(
        ObjectStorageWord::header(
            ObjectKind::HamtMap,
            u64::try_from(child_count)
                .ok()
                .and_then(|count| count.checked_add(1))
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
        )
        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
    );
    words.push(ObjectStorageWord::from_raw(u64::from(bitmap)));
    for child in children {
        words.push(ObjectStorageWord::execution(child));
    }
    starts.push(DirectStartMetadata::private_map_allocation(
        DirectStartShape::Boxed,
        HeapObjectPlacement::Heap,
    ));
    starts.extend((1..2 + child_count).map(|_| {
        DirectStartMetadata::heap(DirectStartShape::Interior)
    }));
    ExecutionWord::direct(node_pointer, DirectKind::Boxed)
        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)
}

fn emit_direct_hamt_leaf(
    destination: &RegionSetCore,
    allocation_start: usize,
    entry: DirectHamtBuildEntry,
    words: &mut BuildVec<ObjectStorageWord>,
    starts: &mut BuildVec<DirectStartMetadata>,
) -> Result<ExecutionWord, B5RelocationRejection> {
    let leaf_start = allocation_start
        .checked_add(words.len())
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    let leaf_pointer = destination_direct_pointer(destination, DirectSpace::Young, leaf_start)
        .map_err(B5RelocationRejection::Source)?;
    words.push(ObjectStorageWord::execution(entry.key));
    words.push(ObjectStorageWord::execution(entry.value));
    starts.push(DirectStartMetadata::private_map_allocation(
        DirectStartShape::Cons,
        HeapObjectPlacement::Heap,
    ));
    starts.push(DirectStartMetadata::heap(DirectStartShape::Interior));
    ExecutionWord::direct(leaf_pointer, DirectKind::Cons)
        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)
}

fn emit_direct_hamt_collision(
    destination: &RegionSetCore,
    allocation_start: usize,
    entries: &[DirectHamtBuildEntry],
    words: &mut BuildVec<ObjectStorageWord>,
    starts: &mut BuildVec<DirectStartMetadata>,
) -> Result<ExecutionWord, B5RelocationRejection> {
    if entries.len() < 2 {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let mut children = BuildVec::new_in(capture_allocator());
    children
        .try_reserve_exact(entries.len())
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    if children.capacity() != entries.len() {
        return Err(B5RelocationRejection::TraversalAllocationFailure);
    }
    for entry in entries.iter().copied() {
        children.push(emit_direct_hamt_leaf(
            destination,
            allocation_start,
            entry,
            words,
            starts,
        )?);
    }
    let collision_start = allocation_start
        .checked_add(words.len())
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    let collision_pointer =
        destination_direct_pointer(destination, DirectSpace::Young, collision_start)
            .map_err(B5RelocationRejection::Source)?;
    words.push(
        ObjectStorageWord::header(
            ObjectKind::Tuple,
            u64::try_from(entries.len())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
        )
        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
    );
    for child in children {
        words.push(ObjectStorageWord::execution(child));
    }
    starts.push(DirectStartMetadata::private_map_allocation(
        DirectStartShape::Boxed,
        HeapObjectPlacement::Heap,
    ));
    starts.extend((1..1 + entries.len()).map(|_| {
        DirectStartMetadata::heap(DirectStartShape::Interior)
    }));
    ExecutionWord::direct(collision_pointer, DirectKind::Boxed)
        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)
}

/// A source-qualified view over one exact direct map allocation.
pub(super) struct DirectMapAllocationView<'source, 'owner> {
    source: &'source LiveB5Source<'owner>,
    space: DirectSpace,
    start: usize,
    end: usize,
    kind: DirectMapAllocationKind,
}

/// Checked immutable-area map node view for literal-copy planning.
pub(super) struct LiteralAreaMapAllocationView<'area> {
    area: &'area ResidentLiteralArea,
    binding_slot: u32,
    generation: DescriptorSlotGeneration,
    reference: ExternalReference,
    kind: DirectMapAllocationKind,
    root: ResolvedFragmentRoot,
    physical_words: usize,
}

/// One validated route result, containing temporary source coordinates only.
/// Callers turn candidate keys into rooted terms before yielding.
pub(super) struct DirectHamtPointRoute {
    pub(super) terminal: DirectHamtPointTerminal,
    pub(super) route_depth: usize,
    path: [Option<DirectHamtPathStep>; 16],
    path_len: usize,
}

#[derive(Clone, Copy)]
pub(super) struct DirectHamtPathStep {
    pub(super) parent: DirectHamtNodeRef,
    pub(super) slot: usize,
    pub(super) child_ordinal: usize,
    pub(super) child_present: bool,
}

impl DirectHamtPointRoute {
    pub(super) fn path_step(&self, index: usize) -> Option<DirectHamtPathStep> {
        self.path.get(index).copied().flatten()
    }

    pub(super) const fn path_len(&self) -> usize {
        self.path_len
    }

    pub(super) fn candidate_leaf(
        &self,
        source: &LiveB5Source<'_>,
        candidate: usize,
    ) -> Result<DirectHamtNodeRef, B5RelocationRejection> {
        match self.terminal {
            DirectHamtPointTerminal::EmptySlot => {
                Err(B5RelocationRejection::CandidateReachabilityMismatch)
            }
            DirectHamtPointTerminal::Leaf(leaf) if candidate == 0 => Ok(leaf),
            DirectHamtPointTerminal::Leaf(_) => {
                Err(B5RelocationRejection::CandidateReachabilityMismatch)
            }
            DirectHamtPointTerminal::Collision {
                node,
                entry_count,
            } if candidate < entry_count => direct_hamt_child(source, node, candidate),
            DirectHamtPointTerminal::Collision { .. } => {
                Err(B5RelocationRejection::CandidateReachabilityMismatch)
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum DirectHamtPointTerminal {
    EmptySlot,
    Leaf(DirectHamtNodeRef),
    Collision {
        node: DirectHamtNodeRef,
        entry_count: usize,
    },
}

#[derive(Clone, Copy)]
pub(super) enum DirectHamtNodeRef {
    Process {
        space: DirectSpace,
        start: usize,
        kind: DirectMapAllocationKind,
    },
    LiteralArea {
        reference: ExternalReference,
        generation: DescriptorSlotGeneration,
        kind: DirectMapAllocationKind,
    },
}

pub(super) enum DirectHamtPointChange {
    Replace {
        candidate: usize,
        key: ExecutionWord,
        value: ExecutionWord,
    },
    Insert {
        key: ExecutionWord,
        value: ExecutionWord,
        route: PreparedDirectHamtInsertRoute,
    },
    Remove {
        candidate: usize,
    },
}

pub(super) struct DirectHamtPointBuild {
    pub(super) words: BuildVec<ObjectStorageWord>,
    pub(super) starts: BuildVec<DirectStartMetadata>,
    pub(super) root: ExecutionWord,
    pub(super) semantic_words: u64,
}

impl DirectHamtPointRoute {
    pub(super) fn candidate_count(&self) -> usize {
        match self.terminal {
            DirectHamtPointTerminal::EmptySlot => 0,
            DirectHamtPointTerminal::Leaf(_) => 1,
            DirectHamtPointTerminal::Collision { entry_count, .. } => entry_count,
        }
    }

    pub(super) fn candidate_key(
        &self,
        source: &LiveB5Source<'_>,
        candidate: usize,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let leaf = self.candidate_leaf(source, candidate)?;
        if node_kind(leaf) != DirectMapAllocationKind::Leaf {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                location: node_location(leaf),
            });
        }
        match leaf {
            DirectHamtNodeRef::Process { space, start, .. } => {
                let view = DirectMapAllocationView::at(source, space, start)?
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                let mut key = None;
                view.visit_fields(|field| {
                    if let DirectMapAllocationField::PublicValue { value, .. } = field
                        && key.is_none()
                    {
                        key = Some(value);
                    }
                    Ok(())
                })?;
                key.ok_or(B5RelocationRejection::CandidateReachabilityMismatch)
            }
            DirectHamtNodeRef::LiteralArea {
                reference,
                generation,
                kind,
            } => {
                let view = LiteralAreaMapAllocationView::at(
                    source,
                    reference,
                    kind,
                    node_location(leaf),
                )?;
                if view.generation() != generation {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                        location: node_location(leaf),
                    });
                }
                match view.field_at(0, node_location(leaf))? {
                    Some(LiteralAreaMapAllocationField::PublicValue { value }) => Ok(value),
                    _ => Err(B5RelocationRejection::CandidateReachabilityMismatch),
                }
            }
        }
    }
}

/// Rebuild the exact nibble path from a public direct Hamt head. Private nodes
/// may remain in the process heap or be shared from a qualified literal area.
pub(super) fn direct_hamt_point_route(
    source: &LiveB5Source<'_>,
    root_space: DirectSpace,
    root_start: usize,
    hash: MapKeyHash64,
) -> Result<DirectHamtPointRoute, B5RelocationRejection> {
    let root = DirectMapAllocationView::at(source, root_space, root_start)?
        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
    if !matches!(root.kind(), DirectMapAllocationKind::HamtHead { .. }) || root.is_private() {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let mut node = DirectHamtNodeRef::Process {
        space: root_space,
        start: root_start,
        kind: root.kind(),
    };
    let mut depth = 0_usize;
    let mut path = [None; 16];
    loop {
        let kind = node_kind(node);
        let bitmap = match kind {
            DirectMapAllocationKind::HamtHead { bitmap, .. }
            | DirectMapAllocationKind::Bitmap { bitmap } => bitmap,
            DirectMapAllocationKind::Leaf => {
                return Ok(DirectHamtPointRoute {
                    terminal: DirectHamtPointTerminal::Leaf(node),
                    route_depth: depth,
                    path,
                    path_len: depth,
                });
            }
            DirectMapAllocationKind::Collision { entry_count } => {
                if depth != 16 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                return Ok(DirectHamtPointRoute {
                    terminal: DirectHamtPointTerminal::Collision { node, entry_count },
                    route_depth: depth,
                    path,
                    path_len: depth,
                });
            }
            DirectMapAllocationKind::FlatMap { .. } => {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
        };
        if depth >= path.len() {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let slot = direct_hamt_route_index(hash, depth);
        let bit = 1_u16 << slot;
        let child_ordinal = (bitmap & bit.wrapping_sub(1)).count_ones() as usize;
        let child_present = bitmap & bit != 0;
        path[depth] = Some(DirectHamtPathStep {
            parent: node,
            slot,
            child_ordinal,
            child_present,
        });
        if !child_present {
            return Ok(DirectHamtPointRoute {
                terminal: DirectHamtPointTerminal::EmptySlot,
                route_depth: depth + 1,
                path,
                path_len: depth + 1,
            });
        }
        node = direct_hamt_child(source, node, child_ordinal)?;
        depth = depth
            .checked_add(1)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        if depth > 16 {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
    }
}

/// Copy the selected Hamt path and create only the changed leaf, collision
/// node, split route, and bitmap ancestors. Unchanged private subtrees remain
/// source-qualified references, including links into immutable literal areas.
pub(super) fn build_direct_hamt_point_change(
    source: &LiveB5Source<'_>,
    route: &DirectHamtPointRoute,
    hash: MapKeyHash64,
    new_pair_count: usize,
    allocation_start: usize,
    change: DirectHamtPointChange,
) -> Result<DirectHamtPointBuild, B5RelocationRejection> {
    let mut builder = DirectHamtPointBuilder::new(source.core, allocation_start);
    if new_pair_count == 0 {
        let root = builder.append_empty_flat_map()?;
        return builder.finish(root);
    }

    let mut replacement = match change {
        DirectHamtPointChange::Replace { candidate, key, value } => {
            let replacement_leaf = builder.append_leaf(key, value)?;
            match route.terminal {
                DirectHamtPointTerminal::Leaf(_) if candidate == 0 => Some(replacement_leaf),
                DirectHamtPointTerminal::Collision {
                    node,
                    entry_count,
                } if candidate < entry_count => {
                    let mut children = BuildVec::new_in(capture_allocator());
                    children
                        .try_reserve_exact(entry_count)
                        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                    for index in 0..entry_count {
                        children.push(if index == candidate {
                            replacement_leaf
                        } else {
                            direct_hamt_node_word(
                                source,
                                direct_hamt_child(source, node, index)?,
                            )?
                        });
                    }
                    Some(builder.append_collision(&children)?)
                }
                _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
            }
        }
        DirectHamtPointChange::Remove { candidate } => {
            match route.terminal {
                DirectHamtPointTerminal::Leaf(_) => {
                    if candidate != 0 {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                    None
                }
                DirectHamtPointTerminal::Collision {
                    node,
                    entry_count,
                } => {
                    if candidate >= entry_count {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                    if entry_count == 2 {
                        let survivor = if candidate == 0 { 1 } else { 0 };
                        Some(direct_hamt_node_word(
                            source,
                            direct_hamt_child(source, node, survivor)?,
                        )?)
                    } else {
                        let mut children = BuildVec::new_in(capture_allocator());
                        children
                            .try_reserve_exact(entry_count - 1)
                            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                        for index in 0..entry_count {
                            if index != candidate {
                                children.push(direct_hamt_node_word(
                                    source,
                                    direct_hamt_child(source, node, index)?,
                                )?);
                            }
                        }
                        Some(builder.append_collision(&children)?)
                    }
                }
                _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
            }
        }
        DirectHamtPointChange::Insert { key, value, route: insertion } => match insertion {
            PreparedDirectHamtInsertRoute::EmptySlot => {
                if !matches!(route.terminal, DirectHamtPointTerminal::EmptySlot) {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                Some(builder.append_leaf(key, value)?)
            }
            PreparedDirectHamtInsertRoute::SplitLeaf { existing_hash } => {
                let DirectHamtPointTerminal::Leaf(existing_leaf) = route.terminal else {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                };
                direct_hamt_leaf_pair(source, existing_leaf)?;
                let existing_leaf_word = direct_hamt_node_word(source, existing_leaf)?;
                let new_leaf_word = builder.append_leaf(key, value)?;
                Some(builder.append_split_leaf(
                    existing_leaf_word,
                    new_leaf_word,
                    MapKeyHash64::from_raw(existing_hash),
                    hash,
                    route.route_depth,
                )?)
            }
            PreparedDirectHamtInsertRoute::LeafCollision {
                existing_hash,
                insertion,
            } => {
                if MapKeyHash64::from_raw(existing_hash) != hash || insertion > 1 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                let DirectHamtPointTerminal::Leaf(existing_leaf) = route.terminal else {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                };
                let mut children = BuildVec::new_in(capture_allocator());
                children
                    .try_reserve_exact(2)
                    .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                let new_leaf = builder.append_leaf(key, value)?;
                let existing_leaf = direct_hamt_node_word(source, existing_leaf)?;
                if insertion == 0 {
                    children.push(new_leaf);
                    children.push(existing_leaf);
                } else {
                    children.push(existing_leaf);
                    children.push(new_leaf);
                }
                let mut subtree = builder.append_collision(&children)?;
                if route.route_depth > 16 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                for depth in (route.route_depth..16).rev() {
                    let slot = direct_hamt_route_index(hash, depth);
                    let mut bitmap_children = [None; 16];
                    bitmap_children[slot] = Some(subtree);
                    subtree = builder.append_bitmap(1_u16 << slot, &bitmap_children)?;
                }
                Some(subtree)
            }
            PreparedDirectHamtInsertRoute::Collision { insertion } => {
                let DirectHamtPointTerminal::Collision { node, entry_count } = route.terminal else {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                };
                if insertion > entry_count {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                let output_count = entry_count
                    .checked_add(1)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                let mut children = BuildVec::new_in(capture_allocator());
                children
                    .try_reserve_exact(output_count)
                    .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                let new_leaf = builder.append_leaf(key, value)?;
                for output_index in 0..output_count {
                    if output_index == insertion {
                        children.push(new_leaf);
                    } else {
                        let source_index = if output_index > insertion {
                            output_index - 1
                        } else {
                            output_index
                        };
                        let leaf = direct_hamt_child(source, node, source_index)?;
                        children.push(direct_hamt_node_word(source, leaf)?);
                    }
                }
                Some(builder.append_collision(&children)?)
            }
        },
    };

    for path_index in (0..route.path_len()).rev() {
        let step = route
            .path_step(path_index)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        replacement = builder.append_updated_parent(source, step, replacement, new_pair_count)?;
    }
    let root = replacement.ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
    builder.finish(root)
}

struct DirectHamtPointBuilder<'a> {
    destination: &'a RegionSetCore,
    allocation_start: usize,
    words: BuildVec<ObjectStorageWord>,
    starts: BuildVec<DirectStartMetadata>,
    semantic_words: u64,
}

impl<'a> DirectHamtPointBuilder<'a> {
    fn new(destination: &'a RegionSetCore, allocation_start: usize) -> Self {
        Self {
            destination,
            allocation_start,
            words: BuildVec::new_in(capture_allocator()),
            starts: BuildVec::new_in(capture_allocator()),
            semantic_words: 0,
        }
    }

    fn finish(self, root: ExecutionWord) -> Result<DirectHamtPointBuild, B5RelocationRejection> {
        if self.words.len() != self.starts.len() {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        Ok(DirectHamtPointBuild {
            words: self.words,
            starts: self.starts,
            root,
            semantic_words: self.semantic_words,
        })
    }

    fn append_leaf(
        &mut self,
        key: ExecutionWord,
        value: ExecutionWord,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let start = self.next_start()?;
        let pointer = destination_direct_pointer(self.destination, DirectSpace::Young, start)
            .map_err(B5RelocationRejection::Source)?;
        let root = ExecutionWord::direct(pointer, DirectKind::Cons)
            .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
        self.append_word(
            ObjectStorageWord::execution(key),
            DirectStartMetadata::private_map_allocation(
                DirectStartShape::Cons,
                HeapObjectPlacement::Heap,
            ),
        )?;
        self.append_word(
            ObjectStorageWord::execution(value),
            DirectStartMetadata::heap(DirectStartShape::Interior),
        )?;
        self.semantic_words = self
            .semantic_words
            .checked_add(2)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        Ok(root)
    }

    fn append_collision(
        &mut self,
        children: &[ExecutionWord],
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        if children.len() < 2 {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let start = self.next_start()?;
        let pointer = destination_direct_pointer(self.destination, DirectSpace::Young, start)
            .map_err(B5RelocationRejection::Source)?;
        let root = ExecutionWord::direct(pointer, DirectKind::Boxed)
            .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
        self.append_word(
            ObjectStorageWord::header(
                ObjectKind::Tuple,
                u64::try_from(children.len())
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            )
            .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
            DirectStartMetadata::private_map_allocation(
                DirectStartShape::Boxed,
                HeapObjectPlacement::Heap,
            ),
        )?;
        for child in children {
            self.append_word(
                ObjectStorageWord::execution(*child),
                DirectStartMetadata::heap(DirectStartShape::Interior),
            )?;
        }
        self.semantic_words = self
            .semantic_words
            .checked_add(
                u64::try_from(children.len() + 1)
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            )
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        Ok(root)
    }

    fn append_split_leaf(
        &mut self,
        existing: ExecutionWord,
        incoming: ExecutionWord,
        existing_hash: MapKeyHash64,
        incoming_hash: MapKeyHash64,
        depth: usize,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        if depth >= 16 {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let old_slot = direct_hamt_route_index(existing_hash, depth);
        let new_slot = direct_hamt_route_index(incoming_hash, depth);
        let mut children = [None; 16];
        let mut bitmap = 0_u16;
        if old_slot == new_slot {
            let nested = self.append_split_leaf(
                existing,
                incoming,
                existing_hash,
                incoming_hash,
                depth + 1,
            )?;
            children[old_slot] = Some(nested);
            bitmap |= 1_u16 << old_slot;
        } else {
            children[old_slot] = Some(existing);
            children[new_slot] = Some(incoming);
            bitmap |= (1_u16 << old_slot) | (1_u16 << new_slot);
        }
        self.append_bitmap(bitmap, &children)
    }

    fn append_bitmap(
        &mut self,
        bitmap: u16,
        children: &[Option<ExecutionWord>; 16],
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let child_count = bitmap.count_ones() as usize;
        if child_count == 0 {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let start = self.next_start()?;
        let pointer = destination_direct_pointer(self.destination, DirectSpace::Young, start)
            .map_err(B5RelocationRejection::Source)?;
        let root = ExecutionWord::direct(pointer, DirectKind::Boxed)
            .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
        self.append_word(
            ObjectStorageWord::header(
                ObjectKind::HamtMap,
                u64::try_from(child_count + 1)
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            )
            .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
            DirectStartMetadata::private_map_allocation(
                DirectStartShape::Boxed,
                HeapObjectPlacement::Heap,
            ),
        )?;
        self.append_word(
            ObjectStorageWord::from_raw(u64::from(bitmap)),
            DirectStartMetadata::heap(DirectStartShape::Interior),
        )?;
        for (slot, child) in children.iter().enumerate() {
            if bitmap & (1_u16 << slot) != 0 {
                self.append_word(
                    ObjectStorageWord::execution(
                        child.ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                    ),
                    DirectStartMetadata::heap(DirectStartShape::Interior),
                )?;
            }
        }
        self.semantic_words = self
            .semantic_words
            .checked_add(
                u64::try_from(child_count + 1)
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            )
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        Ok(root)
    }

    fn append_updated_parent(
        &mut self,
        source: &LiveB5Source<'_>,
        step: DirectHamtPathStep,
        replacement: Option<ExecutionWord>,
        map_size: usize,
    ) -> Result<Option<ExecutionWord>, B5RelocationRejection> {
        let kind = node_kind(step.parent);
        let bitmap = match kind {
            DirectMapAllocationKind::HamtHead { bitmap, .. }
            | DirectMapAllocationKind::Bitmap { bitmap } => bitmap,
            _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
        };
        let bit = 1_u16 << step.slot;
        if (bitmap & bit != 0) != step.child_present {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let old_count = bitmap.count_ones() as usize;
        let expected_ordinal = (bitmap & bit.wrapping_sub(1)).count_ones() as usize;
        if step.child_ordinal > old_count
            || (step.child_present && step.child_ordinal >= old_count)
            || step.child_ordinal != expected_ordinal
        {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let mut children = [None; 16];
        let mut source_ordinal = 0_usize;
        let mut new_bitmap = bitmap;
        for slot in 0..16 {
            let child_present = bitmap & (1_u16 << slot) != 0;
            if slot == step.slot {
                if let Some(word) = replacement {
                    children[slot] = Some(word);
                } else {
                    new_bitmap &= !bit;
                }
                if child_present {
                    source_ordinal += 1;
                }
            } else if child_present {
                children[slot] = Some(direct_hamt_node_child_word(
                    source,
                    step.parent,
                    source_ordinal,
                )?);
                source_ordinal += 1;
            }
        }
        if !step.child_present && replacement.is_some() {
            new_bitmap |= bit;
        }
        if source_ordinal != old_count {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let output_count = new_bitmap.count_ones() as usize;
        if output_count == 0 {
            return match kind {
                DirectMapAllocationKind::Bitmap { .. } => Ok(None),
                DirectMapAllocationKind::HamtHead { .. } => Ok(None),
                _ => Err(B5RelocationRejection::CandidateReachabilityMismatch),
            };
        }
        let pointer = match kind {
            DirectMapAllocationKind::HamtHead { .. } => {
                Some(self.append_hamt_head(new_bitmap, map_size, &children)?)
            }
            DirectMapAllocationKind::Bitmap { .. } => {
                Some(self.append_bitmap(new_bitmap, &children)?)
            }
            _ => None,
        };
        Ok(pointer)
    }

    fn append_hamt_head(
        &mut self,
        bitmap: u16,
        map_size: usize,
        children: &[Option<ExecutionWord>; 16],
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let child_count = bitmap.count_ones() as usize;
        if child_count == 0 || map_size == 0 {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let start = self.next_start()?;
        let pointer = destination_direct_pointer(self.destination, DirectSpace::Young, start)
            .map_err(B5RelocationRejection::Source)?;
        let root = ExecutionWord::direct(pointer, DirectKind::Boxed)
            .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
        self.append_word(
            ObjectStorageWord::header(
                ObjectKind::HamtMap,
                u64::try_from(child_count + 2)
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            )
            .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
            DirectStartMetadata::allocated(DirectStartShape::Boxed, HeapObjectPlacement::Heap),
        )?;
        self.append_word(
            ObjectStorageWord::from_raw(u64::from(bitmap)),
            DirectStartMetadata::heap(DirectStartShape::Interior),
        )?;
        self.append_word(
            ObjectStorageWord::from_raw(
                u64::try_from(map_size).map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            ),
            DirectStartMetadata::heap(DirectStartShape::Interior),
        )?;
        for (slot, child) in children.iter().enumerate() {
            if bitmap & (1_u16 << slot) != 0 {
                self.append_word(
                    ObjectStorageWord::execution(
                        child.ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?,
                    ),
                    DirectStartMetadata::heap(DirectStartShape::Interior),
                )?;
            }
        }
        self.semantic_words = self
            .semantic_words
            .checked_add(
                u64::try_from(child_count + 2)
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
            )
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        Ok(root)
    }

    fn append_empty_flat_map(&mut self) -> Result<ExecutionWord, B5RelocationRejection> {
        let start = self.next_start()?;
        let pointer = destination_direct_pointer(self.destination, DirectSpace::Young, start)
            .map_err(B5RelocationRejection::Source)?;
        let root = ExecutionWord::direct(pointer, DirectKind::Boxed)
            .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
        self.append_word(
            ObjectStorageWord::header(ObjectKind::FlatMap, 2)
                .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
            DirectStartMetadata::allocated(DirectStartShape::Boxed, HeapObjectPlacement::Heap),
        )?;
        self.append_word(
            ObjectStorageWord::from_raw(0),
            DirectStartMetadata::heap(DirectStartShape::Interior),
        )?;
        self.append_word(
            ObjectStorageWord::execution(ExecutionWord::empty_tuple()),
            DirectStartMetadata::heap(DirectStartShape::Interior),
        )?;
        self.semantic_words = self
            .semantic_words
            .checked_add(3)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        Ok(root)
    }

    fn append_word(
        &mut self,
        word: ObjectStorageWord,
        start: DirectStartMetadata,
    ) -> Result<(), B5RelocationRejection> {
        self.words
            .try_reserve(1)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        self.starts
            .try_reserve(1)
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        self.words.push(word);
        self.starts.push(start);
        Ok(())
    }

    fn next_start(&self) -> Result<usize, B5RelocationRejection> {
        self.allocation_start
            .checked_add(self.words.len())
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)
    }
}

fn direct_hamt_child(
    source: &LiveB5Source<'_>,
    node: DirectHamtNodeRef,
    ordinal: usize,
) -> Result<DirectHamtNodeRef, B5RelocationRejection> {
    let mut selected = None;
    let mut seen = 0_usize;
    let mut visit = |field| {
        if seen == ordinal {
            if let DirectMapAllocationField::PrivateMapLink { target, .. } = field {
                selected = Some(target);
            }
        }
        seen = seen
            .checked_add(1)
            .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
        Ok(())
    };
    match node {
        DirectHamtNodeRef::Process { space, start, .. } => {
            DirectMapAllocationView::at(source, space, start)?
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?
                .visit_fields(&mut visit)?;
        }
        DirectHamtNodeRef::LiteralArea {
            reference,
            generation,
            kind,
        } => {
            let view = LiteralAreaMapAllocationView::at(
                source,
                reference,
                kind,
                node_location(node),
            )?;
            if view.generation() != generation {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                    location: node_location(node),
                });
            }
            view.visit_fields(&mut |field| {
                if seen == ordinal {
                    if let LiteralAreaMapAllocationField::PrivateMapLink {
                        reference,
                        kind,
                    } = field
                    {
                        let (slot, _) = source.literal_area_binding(reference, node_location(node))?;
                        selected = Some(DirectMapAllocationLink::LiteralArea {
                            reference,
                            generation: slot.generation,
                            kind,
                        });
                    }
                }
                seen = seen
                    .checked_add(1)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                Ok(())
            }, node_location(node))?;
        }
    }
    let target = selected.ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
    let child = match target {
        DirectMapAllocationLink::Process { space, start, kind } => {
            let view = DirectMapAllocationView::at(source, space, start)?
                .ok_or(B5RelocationRejection::PrivateDescriptorEscaped {
                    location: RelocationWordLocation::Direct {
                        space,
                        index: start,
                    },
                })?;
            if view.kind() != kind || !view.is_private() {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                    location: RelocationWordLocation::Direct {
                        space,
                        index: start,
                    },
                });
            }
            DirectHamtNodeRef::Process { space, start, kind }
        }
        DirectMapAllocationLink::LiteralArea {
            reference,
            generation,
            kind,
        } => DirectHamtNodeRef::LiteralArea {
            reference,
            generation,
            kind,
        },
    };
    Ok(child)
}

fn node_kind(node: DirectHamtNodeRef) -> DirectMapAllocationKind {
    match node {
        DirectHamtNodeRef::Process { kind, .. }
        | DirectHamtNodeRef::LiteralArea { kind, .. } => kind,
    }
}

fn node_location(node: DirectHamtNodeRef) -> RelocationWordLocation {
    match node {
        DirectHamtNodeRef::Process { space, start, .. } => {
            RelocationWordLocation::Direct { space, index: start }
        }
        DirectHamtNodeRef::LiteralArea { reference, .. } => {
            RelocationWordLocation::Root(reference.word_offset() as usize)
        }
    }
}

fn direct_hamt_node_word(
    source: &LiveB5Source<'_>,
    node: DirectHamtNodeRef,
) -> Result<ExecutionWord, B5RelocationRejection> {
    match node {
        DirectHamtNodeRef::Process { space, start, kind } => {
            let direct_kind = match kind {
                DirectMapAllocationKind::Leaf => DirectKind::Cons,
                _ => DirectKind::Boxed,
            };
            let location = RelocationWordLocation::Direct { space, index: start };
            ExecutionWord::direct(source.core.direct(space).pointer(start)?, direct_kind)
                .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })
        }
        DirectHamtNodeRef::LiteralArea { reference, .. } => {
            ExecutionWord::external(
                reference.kind(),
                reference.owner_slot(),
                reference.word_offset(),
            )
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped {
                location: node_location(node),
            })
        }
    }
}

fn direct_hamt_node_child_word(
    source: &LiveB5Source<'_>,
    node: DirectHamtNodeRef,
    ordinal: usize,
) -> Result<ExecutionWord, B5RelocationRejection> {
    let kind = node_kind(node);
    let (field_start, child_count): (usize, usize) = match kind {
        DirectMapAllocationKind::HamtHead { bitmap, .. }
        | DirectMapAllocationKind::Bitmap { bitmap } => {
            let start = if matches!(kind, DirectMapAllocationKind::HamtHead { .. }) {
                3
            } else {
                2
            };
            (start, bitmap.count_ones() as usize)
        }
        DirectMapAllocationKind::Collision { entry_count } => (1, entry_count),
        _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
    };
    if ordinal >= child_count {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let field_index = field_start
        .checked_add(ordinal)
        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    match node {
        DirectHamtNodeRef::Process { space, start, .. } => {
            let view = DirectMapAllocationView::at(source, space, start)?
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            if !matches!(
                view.field_at(start + field_index)?,
                Some(DirectMapAllocationField::PrivateMapLink { .. })
            ) {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                    location: RelocationWordLocation::Direct {
                        space,
                        index: start + field_index,
                    },
                });
            }
            source
                .word(space, start + field_index)?
                .decode_execution()
                .map_err(|error| {
                    B5RelocationRejection::InvalidExecutionWord {
                        location: RelocationWordLocation::Direct {
                            space,
                            index: start + field_index,
                        },
                        error,
                    }
                })
        }
        DirectHamtNodeRef::LiteralArea {
            reference,
            generation,
            kind,
        } => {
            let view = LiteralAreaMapAllocationView::at(
                source,
                reference,
                kind,
                node_location(node),
            )?;
            if view.generation() != generation {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                    location: node_location(node),
                });
            }
            match view.field_at(field_index, node_location(node))? {
                Some(LiteralAreaMapAllocationField::PrivateMapLink { reference, .. }) => {
                    ExecutionWord::external(
                        reference.kind(),
                        reference.owner_slot(),
                        reference.word_offset(),
                    )
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped {
                        location: node_location(node),
                    })
                }
                _ => Err(B5RelocationRejection::PrivateDescriptorEscaped {
                    location: node_location(node),
                }),
            }
        }
    }
}

fn direct_hamt_leaf_pair(
    source: &LiveB5Source<'_>,
    leaf: DirectHamtNodeRef,
) -> Result<[ExecutionWord; 2], B5RelocationRejection> {
    if node_kind(leaf) != DirectMapAllocationKind::Leaf {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    match leaf {
        DirectHamtNodeRef::Process { space, start, .. } => {
            let view = DirectMapAllocationView::at(source, space, start)?
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            let first = match view.field_at(start)? {
                Some(DirectMapAllocationField::PublicValue { value, .. }) => value,
                _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
            };
            let second = match view.field_at(start + 1)? {
                Some(DirectMapAllocationField::PublicValue { value, .. }) => value,
                _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
            };
            Ok([first, second])
        }
        DirectHamtNodeRef::LiteralArea {
            reference,
            generation,
            kind,
        } => {
            let view = LiteralAreaMapAllocationView::at(
                source,
                reference,
                kind,
                node_location(leaf),
            )?;
            if view.generation() != generation {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                    location: node_location(leaf),
                });
            }
            let first = match view.field_at(0, node_location(leaf))? {
                Some(LiteralAreaMapAllocationField::PublicValue { value }) => value,
                _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
            };
            let second = match view.field_at(1, node_location(leaf))? {
                Some(LiteralAreaMapAllocationField::PublicValue { value }) => value,
                _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
            };
            Ok([first, second])
        }
    }
}

impl<'area> LiteralAreaMapAllocationView<'area> {
    /// Classify a public area root as a map head when its checked physical
    /// shape is one of the selected direct representations.
    pub(super) fn public_root_kind(
        source: &LiveB5Source<'_>,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<Option<DirectMapAllocationKind>, B5RelocationRejection> {
        let (_, area) = source.literal_area_binding(reference, location)?;
        let Some(root) = area.resolve_external_root(reference) else {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        };
        if area
            .fragment_storage()
            .is_private_map_allocation(root)
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
        {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        if !area.contains_public_root(root) {
            return Ok(None);
        }
        let words = area
            .object_words(root)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        checked_literal_public_map_kind(area, root, words, location)
    }

    /// Classify a nested area object used in an ordinary PublicValue field.
    /// The caller supplies that role from its checked parent field visitor;
    /// area publication-root membership is not required for nested values.
    pub(super) fn public_value_kind(
        source: &LiveB5Source<'_>,
        reference: ExternalReference,
        location: RelocationWordLocation,
    ) -> Result<Option<DirectMapAllocationKind>, B5RelocationRejection> {
        let (_, area) = source.literal_area_binding(reference, location)?;
        let root = area
            .resolve_external_root(reference)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        if area
            .fragment_storage()
            .is_private_map_allocation(root)
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
        {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        let words = area
            .object_words(root)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        checked_literal_public_map_kind(area, root, words, location)
    }

    /// Qualify one exact public map root or private map link in an area.
    pub(super) fn at(
        source: &LiveB5Source<'area>,
        reference: ExternalReference,
        kind: DirectMapAllocationKind,
        location: RelocationWordLocation,
    ) -> Result<Self, B5RelocationRejection> {
        let (slot, area) = source.literal_area_binding(reference, location)?;
        let root = area
            .resolve_external_root(reference)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        let words = area
            .object_words(root)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        validate_literal_area_map_node(area, root, words, kind, location)?;
        Ok(Self {
            area,
            binding_slot: reference.owner_slot(),
            generation: slot.generation,
            reference,
            kind,
            root,
            physical_words: words.len(),
        })
    }

    pub(super) const fn binding_slot(&self) -> u32 {
        self.binding_slot
    }

    pub(super) const fn generation(&self) -> DescriptorSlotGeneration {
        self.generation
    }

    pub(super) const fn reference(&self) -> ExternalReference {
        self.reference
    }

    pub(super) const fn kind(&self) -> DirectMapAllocationKind {
        self.kind
    }

    pub(super) const fn physical_words(&self) -> usize {
        self.physical_words
    }

    pub(super) fn semantic_words(&self) -> Result<u64, B5RelocationRejection> {
        let words = match self.kind {
            DirectMapAllocationKind::HamtHead { bitmap, .. } => 2 + bitmap.count_ones() as usize,
            DirectMapAllocationKind::Bitmap { bitmap } => 1 + bitmap.count_ones() as usize,
            DirectMapAllocationKind::FlatMap { .. }
            | DirectMapAllocationKind::Leaf
            | DirectMapAllocationKind::Collision { .. } => self.physical_words,
        };
        u64::try_from(words).map_err(|_| B5RelocationRejection::TraversalBoundExceeded)
    }

    /// Borrow the complete checked source node for the canonical destination
    /// writer. Scalar/header words remain inert until classified by `kind`.
    pub(super) fn words(&self) -> &'area [FragmentStorageWord] {
        self.area
            .object_words(self.root)
            .expect("a checked immutable map root retains its sealed span")
    }

    /// Visit public values and private links in source word order.
    pub(super) fn visit_fields(
        &self,
        mut visit: impl FnMut(LiteralAreaMapAllocationField) -> Result<(), B5RelocationRejection>,
        location: RelocationWordLocation,
    ) -> Result<(), B5RelocationRejection> {
        for index in 0..self.physical_words {
            if let Some(field) = self.field_at(index, location)? {
                visit(field)?;
            }
        }
        Ok(())
    }

    /// Return the typed role of one source physical word, leaving headers and
    /// scalar shape fields unclassified for the canonical node writer.
    pub(super) fn field_at(
        &self,
        index: usize,
        location: RelocationWordLocation,
    ) -> Result<Option<LiteralAreaMapAllocationField>, B5RelocationRejection> {
        if index >= self.physical_words {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let (first, private_links) = match self.kind {
            DirectMapAllocationKind::FlatMap { .. } => (2, false),
            DirectMapAllocationKind::HamtHead { .. } => (3, true),
            DirectMapAllocationKind::Bitmap { .. } => (2, true),
            DirectMapAllocationKind::Leaf => (0, false),
            DirectMapAllocationKind::Collision { .. } => (1, true),
        };
        if index < first {
            return Ok(None);
        }
        let word = self
            .words()
            .get(index)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        let decoded = word
            .decode()
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        if private_links {
            let DecodedFragmentStorageWord::Local(reference) = decoded else {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            };
            let external = self.externalize(reference, location)?;
            let kind = literal_area_private_link_kind(self.area, external, location)?;
            if matches!(self.kind, DirectMapAllocationKind::Collision { .. })
                && kind != DirectMapAllocationKind::Leaf
            {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            Ok(Some(LiteralAreaMapAllocationField::PrivateMapLink {
                reference: external,
                kind,
            }))
        } else {
            let value = self.execution_value(decoded, location)?;
            Ok(Some(LiteralAreaMapAllocationField::PublicValue { value }))
        }
    }

    fn externalize(
        &self,
        reference: super::super::super::FragmentReference,
        location: RelocationWordLocation,
    ) -> Result<ExternalReference, B5RelocationRejection> {
        if reference.segment() != self.area.segment() {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }
        let kind = match reference.kind() {
            FragmentReferenceKind::Boxed => ExternalKind::Boxed,
            FragmentReferenceKind::Cons => ExternalKind::Cons,
        };
        match ExecutionWord::external(kind, self.binding_slot, reference.word_offset().get())
            .and_then(|word| word.decode())
        {
            Ok(DecodedExecutionWord::External(reference)) => Ok(reference),
            _ => Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
        }
    }

    fn execution_value(
        &self,
        word: DecodedFragmentStorageWord,
        location: RelocationWordLocation,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let value = match word {
            DecodedFragmentStorageWord::Small(value) => ExecutionWord::small(value),
            DecodedFragmentStorageWord::Atom(index) => ExecutionWord::atom(index),
            DecodedFragmentStorageWord::Nil => Ok(ExecutionWord::nil()),
            DecodedFragmentStorageWord::EmptyTuple => Ok(ExecutionWord::empty_tuple()),
            DecodedFragmentStorageWord::Local(reference) => {
                return self
                    .externalize(reference, location)
                    .and_then(|reference| {
                        ExecutionWord::external(
                            reference.kind(),
                            reference.owner_slot(),
                            reference.word_offset(),
                        )
                        .map_err(|_| {
                            B5RelocationRejection::PrivateDescriptorEscaped { location }
                        })
                    })
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            DecodedFragmentStorageWord::Header(_) => {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
        };
        value.map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })
    }
}

fn checked_literal_public_map_kind(
    area: &ResidentLiteralArea,
    root: ResolvedFragmentRoot,
    words: &[FragmentStorageWord],
    location: RelocationWordLocation,
) -> Result<Option<DirectMapAllocationKind>, B5RelocationRejection> {
    let kind = match root.shape() {
            FragmentObjectShape::FlatMap => {
                let header = fragment_header(words, ObjectKind::FlatMap, location)?;
                let count = words
                    .get(1)
                    .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?
                    .scalar_payload_bits();
                let pair_count = usize::try_from(count)
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
                if usize::try_from(header.payload_words()).ok() != pair_count.checked_add(2) {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                DirectMapAllocationKind::FlatMap { pair_count }
            }
            FragmentObjectShape::HamtMap => {
                let header = fragment_header(words, ObjectKind::HamtMap, location)?;
                let payload = usize::try_from(header.payload_words())
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
                if payload < 2 {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                let bitmap = u16::try_from(words[1].scalar_payload_bits())
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
                let map_size = usize::try_from(words[2].scalar_payload_bits())
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
                if map_size == 0 || bitmap.count_ones() as usize != payload - 2 {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
                DirectMapAllocationKind::HamtHead { bitmap, map_size }
            }
            _ => return Ok(None),
        };
        validate_literal_area_map_node(area, root, words, kind, location)?;
        Ok(Some(kind))
}

impl<'source, 'owner> DirectMapAllocationView<'source, 'owner> {
    /// Classify one exact direct allocation, including private map nodes.
    ///
    /// Ordinary direct objects return `Ok(None)`. A marked private start with
    /// an unsupported header or malformed map shape fails closed.
    pub(super) fn at(
        source: &'source LiveB5Source<'owner>,
        space: DirectSpace,
        start: usize,
    ) -> Result<Option<Self>, B5RelocationRejection> {
        let location = RelocationWordLocation::Direct {
            space,
            index: start,
        };
        let metadata = source.start_metadata(space, start)?;
        if !matches!(
            metadata.shape,
            DirectStartShape::Boxed | DirectStartShape::Cons
        ) {
            return Ok(None);
        }

        if metadata.shape == DirectStartShape::Cons {
            if !metadata.private_map_allocation {
                return Ok(None);
            }
            let end = start
                .checked_add(2)
                .filter(|end| *end <= direct_live_len(source, space))
                .ok_or(B5RelocationRejection::DirectObjectOutsideLiveExtent {
                    space,
                    index: start,
                })?;
            return Ok(Some(Self {
                source,
                space,
                start,
                end,
                kind: DirectMapAllocationKind::Leaf,
            }));
        }

        let header = match source
            .word(space, start)?
            .decode_control()
            .map_err(|error| B5RelocationRejection::InvalidObjectStorage {
                space,
                index: start,
                error,
            })? {
            ObjectStorageControl::Header(header) => header,
            _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
        };
        let kind = header.kind();
        if !metadata.private_map_allocation
            && kind != ObjectKind::FlatMap
            && kind != ObjectKind::HamtMap
        {
            return Ok(None);
        }
        if metadata.private_map_allocation
            && kind != ObjectKind::HamtMap
            && kind != ObjectKind::Tuple
        {
            return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
        }

        let live_len = direct_live_len(source, space);
        let end = usize::try_from(
            header
                .checked_end_word(
                    u64::try_from(start).map_err(|_| {
                        B5RelocationRejection::DirectObjectOutsideLiveExtent {
                            space,
                            index: start,
                        }
                    })?,
                    u64::try_from(live_len).map_err(|_| {
                        B5RelocationRejection::DirectObjectOutsideLiveExtent {
                            space,
                            index: start,
                        }
                    })?,
                )
                .map_err(|_| B5RelocationRejection::DirectObjectOutsideLiveExtent {
                    space,
                    index: start,
                })?,
        )
        .map_err(|_| B5RelocationRejection::DirectObjectOutsideLiveExtent {
            space,
            index: start,
        })?;
        let payload = usize::try_from(header.payload_words()).map_err(|_| {
            B5RelocationRejection::DirectObjectOutsideLiveExtent {
                space,
                index: start,
            }
        })?;
        let allocation_kind = match (metadata.private_map_allocation, kind) {
            (false, ObjectKind::FlatMap) => {
                let pair_count = payload
                    .checked_sub(2)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                let count = source.word(space, start + 1)?.raw();
                if count
                    != u64::try_from(pair_count)
                        .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?
                {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                DirectMapAllocationKind::FlatMap { pair_count }
            }
            (false, ObjectKind::HamtMap) => {
                if payload < 2 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                let bitmap = checked_bitmap(source.word(space, start + 1)?.raw(), location)?;
                let map_size = usize::try_from(source.word(space, start + 2)?.raw())
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
                if map_size == 0 || bitmap.count_ones() as usize != payload - 2 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                DirectMapAllocationKind::HamtHead { bitmap, map_size }
            }
            (true, ObjectKind::HamtMap) => {
                if payload < 1 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                let bitmap = checked_bitmap(source.word(space, start + 1)?.raw(), location)?;
                if bitmap.count_ones() as usize != payload - 1 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                DirectMapAllocationKind::Bitmap { bitmap }
            }
            (true, ObjectKind::Tuple) => {
                if payload < 2 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                DirectMapAllocationKind::Collision {
                    entry_count: payload,
                }
            }
            (true, _) => return Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
            (false, _) => return Ok(None),
        };
        if end <= start {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        Ok(Some(Self {
            source,
            space,
            start,
            end,
            kind: allocation_kind,
        }))
    }

    /// Exact allocation kind after shape and extent validation.
    pub(super) const fn kind(&self) -> DirectMapAllocationKind {
        self.kind
    }

    pub(super) const fn space(&self) -> DirectSpace {
        self.space
    }

    pub(super) const fn start(&self) -> usize {
        self.start
    }

    pub(super) const fn end(&self) -> usize {
        self.end
    }

    pub(super) const fn is_private(&self) -> bool {
        matches!(
            self.kind,
            DirectMapAllocationKind::Bitmap { .. }
                | DirectMapAllocationKind::Leaf
                | DirectMapAllocationKind::Collision { .. }
        )
    }

    /// Whole semantic span in direct heap words.
    pub(super) fn semantic_words(&self) -> u64 {
        let physical_words = self.end - self.start;
        let semantic_words = match self.kind {
            DirectMapAllocationKind::FlatMap { .. }
            | DirectMapAllocationKind::Leaf
            | DirectMapAllocationKind::Collision { .. } => physical_words,
            DirectMapAllocationKind::HamtHead { bitmap, .. } => 2 + bitmap.count_ones() as usize,
            DirectMapAllocationKind::Bitmap { bitmap } => 1 + bitmap.count_ones() as usize,
        };
        u64::try_from(semantic_words).expect("a direct allocation span fits u64")
    }

    /// Visit value-bearing fields and source-qualified private links in
    /// physical order.
    pub(super) fn visit_fields(
        &self,
        mut visit: impl FnMut(DirectMapAllocationField) -> Result<(), B5RelocationRejection>,
    ) -> Result<(), B5RelocationRejection> {
        for index in self.start..self.end {
            if let Some(field) = self.field_at(index)? {
                visit(field)?;
            }
        }
        Ok(())
    }

    /// Return one typed field role, preserving scalar and header positions as
    /// `None` so relocation can copy them without treating them as terms.
    pub(super) fn field_at(
        &self,
        index: usize,
    ) -> Result<Option<DirectMapAllocationField>, B5RelocationRejection> {
        if index < self.start || index >= self.end {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let (first, private_links) = match self.kind {
            DirectMapAllocationKind::FlatMap { .. } => (self.start + 2, false),
            DirectMapAllocationKind::HamtHead { .. } => (self.start + 3, true),
            DirectMapAllocationKind::Bitmap { .. } => (self.start + 2, true),
            DirectMapAllocationKind::Leaf => (self.start, false),
            DirectMapAllocationKind::Collision { .. } => (self.start + 1, true),
        };
        if index < first {
            return Ok(None);
        }
        let location = RelocationWordLocation::Direct {
            space: self.space,
            index,
        };
        let word = self
            .source
            .word(self.space, index)?
            .decode_execution()
            .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?;
        if private_links {
            let target = match word.decode().map_err(|error| {
                B5RelocationRejection::InvalidExecutionWord { location, error }
            })? {
                DecodedExecutionWord::Direct(reference) => {
                    let target = self.source.direct_allocation_coordinate(reference, location)?;
                    if !target.metadata.private_map_allocation {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    let target_view = Self::at(self.source, target.space, target.index)?
                        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                    if matches!(self.kind, DirectMapAllocationKind::Collision { .. })
                        && target_view.kind != DirectMapAllocationKind::Leaf
                    {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    DirectMapAllocationLink::Process {
                        space: target.space,
                        start: target.index,
                        kind: target_view.kind,
                    }
                }
                DecodedExecutionWord::External(reference) => {
                    let (slot, area) = self.source.literal_area_binding(reference, location)?;
                    let kind = literal_area_private_link_kind(area, reference, location)?;
                    if matches!(self.kind, DirectMapAllocationKind::Collision { .. })
                        && kind != DirectMapAllocationKind::Leaf
                    {
                        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                    }
                    DirectMapAllocationLink::LiteralArea {
                        reference,
                        generation: slot.generation,
                        kind,
                    }
                }
                _ => return Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
            };
            Ok(Some(DirectMapAllocationField::PrivateMapLink { location, target }))
        } else {
            validate_public_map_value(self.source, word, location)?;
            Ok(Some(DirectMapAllocationField::PublicValue {
                location,
                value: word,
            }))
        }
    }
}

fn literal_area_private_link_kind(
    area: &ResidentLiteralArea,
    reference: ExternalReference,
    location: RelocationWordLocation,
) -> Result<DirectMapAllocationKind, B5RelocationRejection> {
    let root = area
        .resolve_external_root(reference)
        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    let words = area
        .object_words(root)
        .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
    match root.shape() {
        FragmentObjectShape::Cons => {
            if words.len() != 2 {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            Ok(DirectMapAllocationKind::Leaf)
        }
        FragmentObjectShape::Tuple => {
            let header = fragment_header(words, ObjectKind::Tuple, location)?;
            let entry_count = usize::try_from(header.payload_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            if entry_count < 2
                || words.len() != entry_count + 1
                || words[1..].iter().any(|word| {
                    let Ok(DecodedFragmentStorageWord::Local(reference)) = word.decode() else {
                        return true;
                    };
                    if reference.kind() != FragmentReferenceKind::Cons {
                        return true;
                    }
                    area.fragment_storage()
                        .resolve_reference(reference)
                        .map_or(true, |leaf| {
                            leaf.segment() != area.segment().get()
                                || leaf.shape() != FragmentObjectShape::Cons
                                || area
                                    .object_words(leaf)
                                    .is_none_or(|fields| fields.len() != 2)
                        })
                })
            {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            Ok(DirectMapAllocationKind::Collision { entry_count })
        }
        FragmentObjectShape::HamtMap => {
            let header = fragment_header(words, ObjectKind::HamtMap, location)?;
            let payload_words = usize::try_from(header.payload_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            let bitmap_word = words
                .get(1)
                .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
            let bitmap = u16::try_from(bitmap_word.scalar_payload_bits())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            let child_count = bitmap.count_ones() as usize;
            if payload_words != child_count + 1 || words.len() != payload_words + 1 {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            for word in &words[2..] {
                let DecodedFragmentStorageWord::Local(reference) = word
                    .decode()
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
                else {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                };
                let child = area
                    .fragment_storage()
                    .resolve_reference(reference)
                    .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
                if child.segment() != area.segment().get()
                    || !matches!(
                        child.shape(),
                        FragmentObjectShape::Cons
                            | FragmentObjectShape::Tuple
                            | FragmentObjectShape::HamtMap
                    )
                {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
                }
            }
            Ok(DirectMapAllocationKind::Bitmap { bitmap })
        }
        _ => Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
    }
}

fn validate_literal_area_map_node(
    area: &ResidentLiteralArea,
    root: ResolvedFragmentRoot,
    words: &[FragmentStorageWord],
    kind: DirectMapAllocationKind,
    location: RelocationWordLocation,
) -> Result<(), B5RelocationRejection> {
    match kind {
        DirectMapAllocationKind::FlatMap { pair_count } => {
            if root.shape() != FragmentObjectShape::FlatMap {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            let header = fragment_header(words, ObjectKind::FlatMap, location)?;
            let payload = usize::try_from(header.payload_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            if payload
                != pair_count
                    .checked_add(2)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?
                || words[1].scalar_payload_bits() != pair_count as u64
            {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
        }
        DirectMapAllocationKind::HamtHead { bitmap, map_size } => {
            if root.shape() != FragmentObjectShape::HamtMap {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            let header = fragment_header(words, ObjectKind::HamtMap, location)?;
            let payload = usize::try_from(header.payload_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            if payload != bitmap.count_ones() as usize + 2
                || words[1].scalar_payload_bits() != u64::from(bitmap)
                || words[2].scalar_payload_bits() != map_size as u64
                || map_size == 0
            {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
        }
        DirectMapAllocationKind::Bitmap { bitmap } => {
            if root.shape() != FragmentObjectShape::HamtMap {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            let header = fragment_header(words, ObjectKind::HamtMap, location)?;
            let payload = usize::try_from(header.payload_words())
                .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?;
            if payload != bitmap.count_ones() as usize + 1
                || words[1].scalar_payload_bits() != u64::from(bitmap)
            {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
        }
        DirectMapAllocationKind::Leaf => {
            if root.shape() != FragmentObjectShape::Cons
                || words.len() != 2
                || words
                    .iter()
                    .any(|word| matches!(word.decode(), Ok(DecodedFragmentStorageWord::Header(_))))
            {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
        }
        DirectMapAllocationKind::Collision { entry_count } => {
            if root.shape() != FragmentObjectShape::Tuple {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            let header = fragment_header(words, ObjectKind::Tuple, location)?;
            if entry_count < 2
                || usize::try_from(header.payload_words()).ok() != Some(entry_count)
                || words[1..].iter().any(|word| {
                    let Ok(DecodedFragmentStorageWord::Local(reference)) = word.decode() else {
                        return true;
                    };
                    reference.kind() != FragmentReferenceKind::Cons
                        || area.fragment_storage().resolve_reference(reference).map_or(
                            true,
                            |leaf| {
                                leaf.segment() != area.segment().get()
                                    || leaf.shape() != FragmentObjectShape::Cons
                                    || area
                                        .object_words(leaf)
                                        .is_none_or(|fields| fields.len() != 2)
                            },
                        )
                })
            {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
        }
    }
    Ok(())
}

fn fragment_header(
    words: &[FragmentStorageWord],
    expected: ObjectKind,
    location: RelocationWordLocation,
) -> Result<crate::execution_word::ObjectHeader, B5RelocationRejection> {
    match words.first().and_then(|word| word.decode().ok()) {
        Some(DecodedFragmentStorageWord::Header(header)) if header.kind() == expected => {
            let expected_words = usize::try_from(header.payload_words())
                .ok()
                .and_then(|payload| payload.checked_add(1))
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            if words.len() != expected_words {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            Ok(header)
        }
        _ => Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
    }
}

fn direct_live_len(source: &LiveB5Source<'_>, space: DirectSpace) -> usize {
    match space {
        DirectSpace::Young => source.descriptor.young_len,
        DirectSpace::Old => source.descriptor.old_len,
    }
}

fn checked_bitmap(
    raw: u64,
    _location: RelocationWordLocation,
) -> Result<u16, B5RelocationRejection> {
    u16::try_from(raw).map_err(|_| B5RelocationRejection::TraversalBoundExceeded)
}

fn validate_public_map_value(
    source: &LiveB5Source<'_>,
    word: ExecutionWord,
    location: RelocationWordLocation,
) -> Result<(), B5RelocationRejection> {
    match word
        .decode()
        .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
    {
        DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Nil => Ok(()),
        DecodedExecutionWord::NonValue => {
            Err(B5RelocationRejection::PrivateDescriptorEscaped { location })
        }
        DecodedExecutionWord::Direct(reference) => {
            source.direct_coordinate(reference, location)?;
            Ok(())
        }
        DecodedExecutionWord::External(reference) => source.validate_external(reference, location),
    }
}
