//! Checked direct map-allocation views shared by semantic readers and GC.

use super::*;
use crate::execution_word::hamt_layout::{
    HamtLayoutRejection, HamtRouteLayout, HamtRouteLeaf, HamtRouteNode, HamtRouteStart, build_hamt_route_layout,
    hamt_route_index,
};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

/// A checked route plan retained between exact sizing and direct writing.
pub(super) struct DirectHamtRouteLayout(HamtRouteLayout);

impl DirectHamtRouteLayout {
    pub(super) fn into_layout(self) -> HamtRouteLayout {
        self.0
    }
    pub(super) const fn physical_words(&self) -> usize {
        self.0.physical_words
    }

    pub(super) const fn semantic_words(&self) -> u64 {
        self.0.semantic_words
    }

    pub(super) const fn head_offset(&self) -> usize {
        self.0.head_offset
    }

    pub(super) fn starts(&self) -> &[HamtRouteStart] {
        &self.0.starts
    }

    pub(super) fn try_clone(&self) -> Result<Self, B5RelocationRejection> {
        fn children(nodes: &[HamtRouteNode]) -> Result<Vec<HamtRouteNode>, B5RelocationRejection> {
            let mut copy = Vec::new();
            copy.try_reserve_exact(nodes.len())
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            for node in nodes {
                copy.push(match node {
                    HamtRouteNode::Leaf { pair, offset } => HamtRouteNode::Leaf {
                        pair: *pair,
                        offset: *offset,
                    },
                    HamtRouteNode::Bitmap { bitmap, children: nested, offset } => HamtRouteNode::Bitmap {
                        bitmap: *bitmap,
                        children: children(nested)?,
                        offset: *offset,
                    },
                    HamtRouteNode::Collision { pairs, offset } => {
                        let mut leaves = Vec::new();
                        leaves.try_reserve_exact(pairs.len())
                            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
                        leaves.extend(pairs.iter().map(|leaf| HamtRouteLeaf {
                            pair: leaf.pair,
                            offset: leaf.offset,
                        }));
                        HamtRouteNode::Collision { pairs: leaves, offset: *offset }
                    }
                });
            }
            Ok(copy)
        }
        let mut starts = Vec::new();
        starts.try_reserve_exact(self.0.starts.len())
            .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
        starts.extend(self.0.starts.iter().map(|start| HamtRouteStart {
            offset: start.offset,
            shape: start.shape,
            private: start.private,
        }));
        Ok(Self(HamtRouteLayout {
            bitmap: self.0.bitmap,
            children: children(&self.0.children)?,
            head_offset: self.0.head_offset,
            physical_words: self.0.physical_words,
            semantic_words: self.0.semantic_words,
            starts,
        }))
    }

    fn hash_children(&self, path: [u8; 16], depth: u8) -> Result<RouteHashChildren<'_>, PersistentMapRejection> {
        let invalid = || PersistentMapRejection::InvalidFragmentProjection;
        let mut children = self.0.children.as_slice();
        for level in 0..usize::from(depth) {
            let node = children.get(usize::from(*path.get(level).ok_or_else(invalid)?))
                .ok_or_else(invalid)?;
            match node {
                HamtRouteNode::Bitmap { children: nested, .. } => children = nested,
                HamtRouteNode::Collision { pairs, .. } if level + 1 == usize::from(depth) => {
                    return Ok(RouteHashChildren::Collision(pairs));
                }
                _ => return Err(invalid()),
            }
        }
        Ok(RouteHashChildren::Nodes(children))
    }

    pub(super) fn hash_root<Object: Copy>(&self, object: Object, pair_count: usize) -> ResidentMapHashNode<Object> {
        let tag = if self.0.bitmap == u16::MAX {
            crate::otp_hamt::OtpHamtHashNodeTag::HeadArray16 { size: pair_count }
        } else {
            crate::otp_hamt::OtpHamtHashNodeTag::HeadBitmap { size: pair_count }
        };
        ResidentMapHashNode::new(object, [0; 16], 0, tag, self.0.children.len())
    }

    pub(super) fn hash_child<Object: Copy>(&self, parent: ResidentMapHashNode<Object>, index: usize) -> Result<RouteHashChild<Object>, PersistentMapRejection> {
        let invalid = || PersistentMapRejection::InvalidFragmentProjection;
        if index >= parent.child_count() {
            return Err(invalid());
        }
        let nodes = match self.hash_children(parent.path(), parent.depth())? {
            RouteHashChildren::Collision(pairs) => {
                return pairs.get(index).map(|leaf| RouteHashChild::Pair(leaf.pair)).ok_or_else(invalid);
            }
            RouteHashChildren::Nodes(nodes) => nodes,
        };
        let node = nodes.get(index).ok_or_else(invalid)?;
        let (tag, count) = match node {
            HamtRouteNode::Leaf { pair, .. } => return Ok(RouteHashChild::Pair(*pair)),
            HamtRouteNode::Bitmap { children, .. } => (crate::otp_hamt::OtpHamtHashNodeTag::Bitmap, children.len()),
            HamtRouteNode::Collision { pairs, .. } => (crate::otp_hamt::OtpHamtHashNodeTag::Collision { len: pairs.len() }, pairs.len()),
        };
        let mut path = parent.path();
        *path.get_mut(usize::from(parent.depth())).ok_or_else(invalid)? = u8::try_from(index).map_err(|_| invalid())?;
        Ok(RouteHashChild::Node(ResidentMapHashNode::new(parent.object(), path, parent.depth() + 1, tag, count)))
    }
}

enum RouteHashChildren<'a> {
    Nodes(&'a [HamtRouteNode]),
    Collision(&'a [HamtRouteLeaf]),
}

pub(super) enum RouteHashChild<Object> {
    Node(ResidentMapHashNode<Object>),
    Pair(usize),
}

/// Build one complete direct HAMT from canonically ordered public pairs.
///
/// This is used at the FlatMap promotion boundary. Ordinary point updates use
/// the same node geometry while copying only the changed route.
pub(super) fn build_direct_hamt(
    destination: &RegionSetCore,
    start: usize,
    entries: &[DirectHamtBuildEntry],
    route: &DirectHamtRouteLayout,
) -> Result<DirectHamtBuild, B5RelocationRejection> {
    build_direct_hamt_layout(destination, start, entries, &route.0)
}

pub(super) fn build_direct_hamt_layout(
    destination: &RegionSetCore,
    start: usize,
    entries: &[DirectHamtBuildEntry],
    layout: &HamtRouteLayout,
) -> Result<DirectHamtBuild, B5RelocationRejection> {
    let word_count = layout.physical_words;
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
    starts.resize(
        word_count,
        DirectStartMetadata::heap(DirectStartShape::Interior),
    );
    for start in &layout.starts {
        let metadata = direct_hamt_start_metadata(start)?;
        let slot = starts
            .get_mut(start.offset)
            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
        *slot = metadata;
    }

    let mut children = BuildVec::new_in(capture_allocator());
    let child_count = layout.children.len();
    children
        .try_reserve_exact(child_count)
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    if children.capacity() != child_count {
        return Err(B5RelocationRejection::TraversalAllocationFailure);
    }
    for child in &layout.children {
        children.push(emit_direct_hamt_node(
            destination,
            start,
            entries,
            child,
            &mut words,
        )?);
    }

    if words.len() != layout.head_offset {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let head_start = start
        .checked_add(layout.head_offset)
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
    words.push(ObjectStorageWord::from_raw(u64::from(layout.bitmap)));
    words.push(ObjectStorageWord::from_raw(
        u64::try_from(entries.len()).map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
    ));
    for child in children {
        words.push(ObjectStorageWord::execution(child));
    }
    if words.len() != word_count {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let root = ExecutionWord::direct(head_pointer, DirectKind::Boxed)
        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?;
    Ok(DirectHamtBuild {
        words,
        starts,
        root,
        semantic_words: layout.semantic_words,
    })
}

pub(super) fn prepare_direct_hamt_route(
    entries: &[DirectHamtBuildEntry],
) -> Result<DirectHamtRouteLayout, B5RelocationRejection> {
    Ok(DirectHamtRouteLayout(direct_hamt_route_layout(entries)?))
}

fn direct_hamt_route_layout(
    entries: &[DirectHamtBuildEntry],
) -> Result<HamtRouteLayout, B5RelocationRejection> {
    if entries.is_empty() {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let mut hashes = Vec::new();
    hashes
        .try_reserve_exact(entries.len())
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    let mut pair_order = Vec::new();
    pair_order
        .try_reserve_exact(entries.len())
        .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
    for (pair, entry) in entries.iter().enumerate() {
        hashes.push(entry.hash.get());
        pair_order.push(pair);
    }
    build_hamt_route_layout(&hashes, &pair_order).map_err(|rejection| match rejection {
        HamtLayoutRejection::Allocation => B5RelocationRejection::TraversalAllocationFailure,
        HamtLayoutRejection::Capacity => B5RelocationRejection::TraversalBoundExceeded,
        HamtLayoutRejection::InvalidInput => B5RelocationRejection::CandidateReachabilityMismatch,
    })
}

fn emit_direct_hamt_node(
    destination: &RegionSetCore,
    allocation_start: usize,
    entries: &[DirectHamtBuildEntry],
    node: &HamtRouteNode,
    words: &mut BuildVec<ObjectStorageWord>,
) -> Result<ExecutionWord, B5RelocationRejection> {
    match node {
        HamtRouteNode::Leaf { pair, offset } => {
            if words.len() != *offset {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let entry = *entries
                .get(*pair)
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            let start = allocation_start
                .checked_add(*offset)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            let pointer = destination_direct_pointer(destination, DirectSpace::Young, start)
                .map_err(B5RelocationRejection::Source)?;
            words.push(ObjectStorageWord::execution(entry.key));
            words.push(ObjectStorageWord::execution(entry.value));
            ExecutionWord::direct(pointer, DirectKind::Cons)
                .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)
        }
        HamtRouteNode::Bitmap {
            bitmap,
            children: layout_children,
            offset,
        } => {
            let mut children = BuildVec::new_in(capture_allocator());
            children
                .try_reserve_exact(layout_children.len())
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            if children.capacity() != layout_children.len() {
                return Err(B5RelocationRejection::TraversalAllocationFailure);
            }
            for child in layout_children {
                children.push(emit_direct_hamt_node(
                    destination,
                    allocation_start,
                    entries,
                    child,
                    words,
                )?);
            }
            if words.len() != *offset {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let start = allocation_start
                .checked_add(*offset)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            let pointer = destination_direct_pointer(destination, DirectSpace::Young, start)
                .map_err(B5RelocationRejection::Source)?;
            words.push(
                ObjectStorageWord::header(
                    ObjectKind::HamtMap,
                    u64::try_from(children.len())
                        .ok()
                        .and_then(|count| count.checked_add(1))
                        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?,
                )
                .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
            );
            words.push(ObjectStorageWord::from_raw(u64::from(*bitmap)));
            for child in children {
                words.push(ObjectStorageWord::execution(child));
            }
            ExecutionWord::direct(pointer, DirectKind::Boxed)
                .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)
        }
        HamtRouteNode::Collision { pairs, offset } => {
            if pairs.len() < 2 {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let mut children = BuildVec::new_in(capture_allocator());
            children
                .try_reserve_exact(pairs.len())
                .map_err(|_| B5RelocationRejection::TraversalAllocationFailure)?;
            if children.capacity() != pairs.len() {
                return Err(B5RelocationRejection::TraversalAllocationFailure);
            }
            for leaf in pairs {
                if words.len() != leaf.offset {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                let entry = *entries
                    .get(leaf.pair)
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                let start = allocation_start
                    .checked_add(leaf.offset)
                    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                let pointer = destination_direct_pointer(destination, DirectSpace::Young, start)
                    .map_err(B5RelocationRejection::Source)?;
                children.push(
                    ExecutionWord::direct(pointer, DirectKind::Cons)
                        .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
                );
                words.push(ObjectStorageWord::execution(entry.key));
                words.push(ObjectStorageWord::execution(entry.value));
            }
            if words.len() != *offset {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let start = allocation_start
                .checked_add(*offset)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            let pointer = destination_direct_pointer(destination, DirectSpace::Young, start)
                .map_err(B5RelocationRejection::Source)?;
            words.push(
                ObjectStorageWord::header(
                    ObjectKind::Tuple,
                    u64::try_from(pairs.len())
                        .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
                )
                .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)?,
            );
            for child in children {
                words.push(ObjectStorageWord::execution(child));
            }
            ExecutionWord::direct(pointer, DirectKind::Boxed)
                .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)
        }
    }
}

fn direct_hamt_start_metadata(
    start: &HamtRouteStart,
) -> Result<DirectStartMetadata, B5RelocationRejection> {
    let shape = match start.shape {
        FragmentObjectShape::Cons => DirectStartShape::Cons,
        FragmentObjectShape::HamtMap | FragmentObjectShape::Tuple => DirectStartShape::Boxed,
        _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
    };
    Ok(if start.private {
        DirectStartMetadata::private_map_allocation(shape, HeapObjectPlacement::Heap)
    } else {
        DirectStartMetadata::allocated(shape, HeapObjectPlacement::Heap)
    })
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
    #[cfg(test)]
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

/// Source-free progress for sequential resident HAMT iteration.
///
/// The cursor retains child ordinals only. Each step requalifies the current
/// root and follows those ordinals through its typed links, so a scheduler may
/// retain this value across collection without keeping process coordinates or
/// private execution words alive.
pub(super) struct DirectHamtPairCursor {
    path: [usize; 17],
    next_child: [usize; 17],
    depth: usize,
    emitted: usize,
    map_size: usize,
    direction: PersistentMapSnapshotDirection,
    finished: bool,
    entered_internal_bitmaps: usize,
}

/// One source-free route to a public key/value leaf in a resident HAMT.
///
/// Bitmap ordinals fit in one byte. The last ordinal may select a member of a
/// full-hash collision tuple, so it keeps the map's native index width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct DirectHamtLeafCheckpoint {
    path: [u8; 17],
    depth: u8,
    leaf_ordinal: usize,
}

impl DirectHamtLeafCheckpoint {
    pub(super) fn matches_hash_entry(self, path: [u8; 16], depth: u8, index: usize) -> bool {
        self.depth == depth
            && self.leaf_ordinal == index
            && self.path[..usize::from(depth)] == path[..usize::from(depth)]
    }

    pub(super) fn with_member(self, member: usize) -> Self {
        Self {
            leaf_ordinal: member,
            ..self
        }
    }

    pub(super) fn pair(
        self,
        source: &LiveB5Source<'_>,
        root: DirectHamtNodeRef,
        map_size: usize,
    ) -> Result<[ExecutionWord; 2], B5RelocationRejection> {
        if !matches!(
            node_kind(root),
            DirectMapAllocationKind::HamtHead { map_size: observed, .. } if observed == map_size
        ) {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        let mut parent = root;
        for ordinal in self.path.iter().take(usize::from(self.depth)) {
            parent = direct_hamt_child(source, parent, usize::from(*ordinal))?;
        }
        let leaf = direct_hamt_child(source, parent, self.leaf_ordinal)?;
        if node_kind(leaf) != DirectMapAllocationKind::Leaf {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
        direct_hamt_leaf_pair(source, leaf)
    }
}

/// Decode a packed traversal-rank path against the actual typed HAMT graph.
/// A full collision consumes the complete terminal; high digits after a leaf
/// are ignored. Only inert leaf ordinals and the successor path leave the loan.
pub(super) fn select_direct_hamt_iteration(
    source: &LiveB5Source<'_>,
    root: DirectHamtNodeRef,
    pair_count: usize,
    packed: [u64; 2],
    reverse: bool,
) -> Result<Option<PreparedResidentMapIterationRun>, B5RelocationRejection> {
    if !matches!(node_kind(root), DirectMapAllocationKind::HamtHead { map_size, .. } if map_size == pair_count)
    {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let mut parent = root;
    let mut ranks = [0_usize; 16];
    let mut counts = [0_usize; 16];
    let mut path = [0_u8; 17];
    let mut depth = 0;
    loop {
        let count = match node_kind(parent) {
            DirectMapAllocationKind::HamtHead { bitmap, .. }
            | DirectMapAllocationKind::Bitmap { bitmap }
                if depth < 16 =>
            {
                bitmap.count_ones() as usize
            }
            _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
        };
        let rank = ((packed[0] >> (depth * 4)) & 15) as usize;
        if rank >= count {
            return Ok(None);
        }
        let ordinal = if reverse { count - rank - 1 } else { rank };
        ranks[depth] = rank;
        counts[depth] = count;
        let child = direct_hamt_child(source, parent, ordinal)?;
        let terminal = match node_kind(child) {
            DirectMapAllocationKind::Leaf => Some((
                DirectHamtLeafCheckpoint {
                    path,
                    depth: depth as u8,
                    leaf_ordinal: ordinal,
                },
                1,
                0,
            )),
            DirectMapAllocationKind::Collision { entry_count }
                if depth == 15 && entry_count > 1 =>
            {
                path[depth] = ordinal as u8;
                let member = (packed[1] & 15) as usize;
                if member >= entry_count {
                    return Ok(None);
                }
                Some((
                    DirectHamtLeafCheckpoint {
                        path,
                        depth: 16,
                        leaf_ordinal: 0,
                    },
                    entry_count,
                    member,
                ))
            }
            DirectMapAllocationKind::Bitmap { .. } if depth < 15 => None,
            _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
        };
        if let Some((checkpoint, entry_count, member)) = terminal {
            let mut next_path = None;
            for level in (0..=depth).rev() {
                if ranks[level] + 1 < counts[level] {
                    ranks[level] += 1;
                    let mut next = 0;
                    for (index, rank) in ranks[..=level].iter().enumerate() {
                        next |= (*rank as u64) << (index * 4);
                    }
                    next_path = Some([next, 0]);
                    break;
                }
            }
            return Ok(Some(PreparedResidentMapIterationRun {
                source: PreparedResidentMapIterationSource::Direct {
                    pair_count,
                    checkpoint,
                    entry_count,
                },
                member,
                next_path,
            }));
        }
        path[depth] = ordinal as u8;
        parent = child;
        depth += 1;
    }
}

type DirectHamtPairSelection = ([ExecutionWord; 2], Option<DirectHamtLeafCheckpoint>);

impl DirectHamtPairCursor {
    pub(super) const fn new(map_size: usize) -> Self {
        Self::with_direction(map_size, PersistentMapSnapshotDirection::Forward)
    }

    pub(super) const fn new_reverse(map_size: usize) -> Self {
        Self::with_direction(map_size, PersistentMapSnapshotDirection::Reverse)
    }

    const fn with_direction(map_size: usize, direction: PersistentMapSnapshotDirection) -> Self {
        Self {
            path: [0; 17],
            next_child: [0; 17],
            depth: 0,
            emitted: 0,
            map_size,
            direction,
            finished: false,
            entered_internal_bitmaps: 0,
        }
    }

    pub(super) fn take_internal_bitmap_work(&mut self) -> usize {
        std::mem::take(&mut self.entered_internal_bitmaps)
    }

    /// Return the next key/value pair from a freshly qualified public head.
    pub(super) fn next_pair(
        &mut self,
        source: &LiveB5Source<'_>,
        root: DirectHamtNodeRef,
    ) -> Result<Option<[ExecutionWord; 2]>, B5RelocationRejection> {
        self.next_pair_inner(source, root, false)
            .map(|selected| selected.map(|(pair, _)| pair))
    }

    /// Return the next pair with a compact route that can be requalified later.
    pub(super) fn next_pair_with_checkpoint(
        &mut self,
        source: &LiveB5Source<'_>,
        root: DirectHamtNodeRef,
    ) -> Result<Option<([ExecutionWord; 2], DirectHamtLeafCheckpoint)>, B5RelocationRejection> {
        self.next_pair_inner(source, root, true)
            .and_then(|selected| {
                selected
                    .map(|(pair, checkpoint)| {
                        checkpoint
                            .map(|checkpoint| (pair, checkpoint))
                            .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)
                    })
                    .transpose()
            })
    }

    fn next_pair_inner(
        &mut self,
        source: &LiveB5Source<'_>,
        root: DirectHamtNodeRef,
        include_checkpoint: bool,
    ) -> Result<Option<DirectHamtPairSelection>, B5RelocationRejection> {
        self.entered_internal_bitmaps = 0;
        if self.finished {
            return Ok(None);
        }
        if !matches!(
            node_kind(root),
            DirectMapAllocationKind::HamtHead { map_size, .. } if map_size == self.map_size
        ) {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }

        loop {
            let mut parent = root;
            for path_index in 0..self.depth {
                parent = direct_hamt_child(source, parent, self.path[path_index])?;
            }
            let child_count = match node_kind(parent) {
                DirectMapAllocationKind::HamtHead { bitmap, .. }
                | DirectMapAllocationKind::Bitmap { bitmap } => bitmap.count_ones() as usize,
                DirectMapAllocationKind::Collision { entry_count } => entry_count,
                DirectMapAllocationKind::Leaf | DirectMapAllocationKind::FlatMap { .. } => {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
            };

            if self.next_child[self.depth] >= child_count {
                if self.depth == 0 {
                    self.finished = true;
                    if self.emitted != self.map_size {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                    return Ok(None);
                }
                self.depth -= 1;
                continue;
            }

            let position = self.next_child[self.depth];
            self.next_child[self.depth] = position
                .checked_add(1)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            let ordinal = match self.direction {
                PersistentMapSnapshotDirection::Forward => position,
                PersistentMapSnapshotDirection::Reverse => child_count - position - 1,
            };
            let child = direct_hamt_child(source, parent, ordinal)?;
            match node_kind(child) {
                DirectMapAllocationKind::Leaf => {
                    if self.emitted >= self.map_size {
                        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                    }
                    self.emitted = self
                        .emitted
                        .checked_add(1)
                        .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
                    let checkpoint = if include_checkpoint {
                        let mut path = [0; 17];
                        for (stored, ordinal) in
                            path.iter_mut().zip(self.path.iter().take(self.depth))
                        {
                            *stored = u8::try_from(*ordinal).map_err(|_| {
                                B5RelocationRejection::CandidateReachabilityMismatch
                            })?;
                        }
                        Some(DirectHamtLeafCheckpoint {
                            path,
                            depth: u8::try_from(self.depth).map_err(|_| {
                                B5RelocationRejection::CandidateReachabilityMismatch
                            })?,
                            leaf_ordinal: ordinal,
                        })
                    } else {
                        None
                    };
                    return direct_hamt_leaf_pair(source, child)
                        .map(|pair| Some((pair, checkpoint)));
                }
                DirectMapAllocationKind::Bitmap { .. }
                | DirectMapAllocationKind::Collision { .. } => {
                    let child_depth = self
                        .depth
                        .checked_add(1)
                        .filter(|depth| *depth < self.path.len())
                        .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
                    match node_kind(child) {
                        DirectMapAllocationKind::Bitmap { .. } if child_depth < 16 => {
                            self.entered_internal_bitmaps =
                                self.entered_internal_bitmaps.saturating_add(1);
                        }
                        DirectMapAllocationKind::Collision { .. } if child_depth == 16 => {}
                        _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
                    }
                    self.path[self.depth] = ordinal;
                    self.next_child[child_depth] = 0;
                    self.depth = child_depth;
                }
                DirectMapAllocationKind::FlatMap { .. }
                | DirectMapAllocationKind::HamtHead { .. } => {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
            }
        }
    }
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
            DirectHamtPointTerminal::Collision { node, entry_count } if candidate < entry_count => {
                direct_hamt_child(source, node, candidate)
            }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

#[derive(Clone, Copy)]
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
                let view =
                    LiteralAreaMapAllocationView::at(source, reference, kind, node_location(leaf))?;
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

    pub(super) fn candidate_value(
        &self,
        source: &LiveB5Source<'_>,
        candidate: usize,
    ) -> Result<ExecutionWord, B5RelocationRejection> {
        let leaf = self.candidate_leaf(source, candidate)?;
        direct_hamt_leaf_pair(source, leaf).map(|pair| pair[1])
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
    direct_hamt_point_route_from_node(
        source,
        DirectHamtNodeRef::Process {
            space: root_space,
            start: root_start,
            kind: root.kind(),
        },
        hash,
    )
}

pub(super) fn direct_hamt_point_route_from_node(
    source: &LiveB5Source<'_>,
    root: DirectHamtNodeRef,
    hash: MapKeyHash64,
) -> Result<DirectHamtPointRoute, B5RelocationRejection> {
    let root_kind = match root {
        DirectHamtNodeRef::Process { space, start, kind } => {
            let view = DirectMapAllocationView::at(source, space, start)?
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            if view.kind() != kind || view.is_private() {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            view.kind()
        }
        DirectHamtNodeRef::LiteralArea {
            reference,
            generation,
            kind,
        } => {
            let location = node_location(root);
            let (slot, _) = source.literal_area_binding(reference, location)?;
            if slot.generation != generation
                || !matches!(kind, DirectMapAllocationKind::HamtHead { .. })
            {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            let public_kind =
                LiteralAreaMapAllocationView::public_value_kind(source, reference, location)?
                    .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?;
            if public_kind != kind {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            kind
        }
    };
    if !matches!(root_kind, DirectMapAllocationKind::HamtHead { .. }) {
        return Err(B5RelocationRejection::CandidateReachabilityMismatch);
    }
    let mut node = root;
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
        let slot = hamt_route_index(hash.get(), depth);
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

/// Size the changed path before borrowing any destination coordinate.
/// The point writer checks this extent again before publication.
pub(super) fn direct_hamt_point_change_words(
    route: &DirectHamtPointRoute,
    hash: MapKeyHash64,
    new_pair_count: usize,
    change: DirectHamtPointChange,
) -> Result<usize, B5RelocationRejection> {
    use B5RelocationRejection::{CandidateReachabilityMismatch, TraversalBoundExceeded};
    if new_pair_count == 0 {
        return Ok(3);
    }
    let collision_words =
        |entry_count: usize| entry_count.checked_add(1).ok_or(TraversalBoundExceeded);
    let (mut words, mut replacement) = match change {
        DirectHamtPointChange::Replace { candidate, .. } => {
            let collision = match route.terminal {
                DirectHamtPointTerminal::Leaf(_) if candidate == 0 => 0,
                DirectHamtPointTerminal::Collision { entry_count, .. }
                    if candidate < entry_count =>
                {
                    collision_words(entry_count)?
                }
                _ => return Err(CandidateReachabilityMismatch),
            };
            (
                2_usize
                    .checked_add(collision)
                    .ok_or(TraversalBoundExceeded)?,
                true,
            )
        }
        DirectHamtPointChange::Remove { candidate } => match route.terminal {
            DirectHamtPointTerminal::Leaf(_) if candidate == 0 => (0, false),
            DirectHamtPointTerminal::Collision { entry_count, .. }
                if candidate < entry_count && entry_count >= 2 =>
            {
                (if entry_count == 2 { 0 } else { entry_count }, true)
            }
            _ => return Err(CandidateReachabilityMismatch),
        },
        DirectHamtPointChange::Insert {
            route: insertion, ..
        } => {
            let extra = match insertion {
                PreparedDirectHamtInsertRoute::EmptySlot
                    if matches!(route.terminal, DirectHamtPointTerminal::EmptySlot) =>
                {
                    0
                }
                PreparedDirectHamtInsertRoute::SplitLeaf { existing_hash }
                    if matches!(route.terminal, DirectHamtPointTerminal::Leaf(_)) =>
                {
                    let mut depth = route.route_depth;
                    while depth < 16
                        && hamt_route_index(existing_hash, depth)
                            == hamt_route_index(hash.get(), depth)
                    {
                        depth += 1;
                    }
                    if depth >= 16 {
                        return Err(CandidateReachabilityMismatch);
                    }
                    4 + 3 * (depth - route.route_depth)
                }
                PreparedDirectHamtInsertRoute::LeafCollision {
                    existing_hash,
                    insertion,
                } if matches!(route.terminal, DirectHamtPointTerminal::Leaf(_))
                    && existing_hash == hash.get()
                    && insertion <= 1
                    && route.route_depth <= 16 =>
                {
                    3 + 3 * (16 - route.route_depth)
                }
                PreparedDirectHamtInsertRoute::Collision { insertion } => {
                    let DirectHamtPointTerminal::Collision { entry_count, .. } = route.terminal
                    else {
                        return Err(CandidateReachabilityMismatch);
                    };
                    if insertion > entry_count {
                        return Err(CandidateReachabilityMismatch);
                    }
                    entry_count.checked_add(2).ok_or(TraversalBoundExceeded)?
                }
                _ => return Err(CandidateReachabilityMismatch),
            };
            (
                2_usize.checked_add(extra).ok_or(TraversalBoundExceeded)?,
                true,
            )
        }
    };
    for index in (0..route.path_len()).rev() {
        let step = route
            .path_step(index)
            .ok_or(CandidateReachabilityMismatch)?;
        let (bitmap, overhead) = match node_kind(step.parent) {
            DirectMapAllocationKind::HamtHead { bitmap, .. } => (bitmap, 3),
            DirectMapAllocationKind::Bitmap { bitmap } => (bitmap, 2),
            _ => return Err(CandidateReachabilityMismatch),
        };
        let children = (bitmap.count_ones() as usize)
            .checked_sub(usize::from(step.child_present))
            .and_then(|count| count.checked_add(usize::from(replacement)))
            .ok_or(TraversalBoundExceeded)?;
        replacement = children != 0;
        if replacement {
            words = words
                .checked_add(children)
                .and_then(|words| words.checked_add(overhead))
                .ok_or(TraversalBoundExceeded)?;
        }
    }
    Ok(words)
}

/// Copy the selected Hamt path and create only the changed leaf, collision
/// node, split route, and bitmap ancestors. Unchanged private subtrees remain
/// source-qualified references, including links into immutable literal areas.
pub(super) fn build_direct_hamt_point_change(
    source: &LiveB5Source<'_>,
    destination: &RegionSetCore,
    route: &DirectHamtPointRoute,
    hash: MapKeyHash64,
    new_pair_count: usize,
    allocation_start: usize,
    change: DirectHamtPointChange,
) -> Result<DirectHamtPointBuild, B5RelocationRejection> {
    let mut builder = DirectHamtPointBuilder::new(destination, allocation_start);
    if new_pair_count == 0 {
        let root = builder.append_empty_flat_map()?;
        return builder.finish(root);
    }

    let mut replacement = match change {
        DirectHamtPointChange::Replace {
            candidate,
            key,
            value,
        } => {
            let replacement_leaf = builder.append_leaf(key, value)?;
            match route.terminal {
                DirectHamtPointTerminal::Leaf(_) if candidate == 0 => Some(replacement_leaf),
                DirectHamtPointTerminal::Collision { node, entry_count }
                    if candidate < entry_count =>
                {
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
                                destination,
                                direct_hamt_child(source, node, index)?,
                            )?
                        });
                    }
                    Some(builder.append_collision(&children)?)
                }
                _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
            }
        }
        DirectHamtPointChange::Remove { candidate } => match route.terminal {
            DirectHamtPointTerminal::Leaf(_) => {
                if candidate != 0 {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                None
            }
            DirectHamtPointTerminal::Collision { node, entry_count } => {
                if candidate >= entry_count {
                    return Err(B5RelocationRejection::CandidateReachabilityMismatch);
                }
                if entry_count == 2 {
                    let survivor = if candidate == 0 { 1 } else { 0 };
                    Some(direct_hamt_node_word(
                        source,
                        destination,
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
                                destination,
                                direct_hamt_child(source, node, index)?,
                            )?);
                        }
                    }
                    Some(builder.append_collision(&children)?)
                }
            }
            _ => return Err(B5RelocationRejection::CandidateReachabilityMismatch),
        },
        DirectHamtPointChange::Insert {
            key,
            value,
            route: insertion,
        } => match insertion {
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
                let existing_leaf_word = direct_hamt_node_word(source, destination, existing_leaf)?;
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
                let existing_leaf = direct_hamt_node_word(source, destination, existing_leaf)?;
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
                    let slot = hamt_route_index(hash.get(), depth);
                    let mut bitmap_children = [None; 16];
                    bitmap_children[slot] = Some(subtree);
                    subtree = builder.append_bitmap(1_u16 << slot, &bitmap_children)?;
                }
                Some(subtree)
            }
            PreparedDirectHamtInsertRoute::Collision { insertion } => {
                let DirectHamtPointTerminal::Collision { node, entry_count } = route.terminal
                else {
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
                        children.push(direct_hamt_node_word(source, destination, leaf)?);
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
        let old_slot = hamt_route_index(existing_hash.get(), depth);
        let new_slot = hamt_route_index(incoming_hash.get(), depth);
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
        for (slot, child) in children.iter_mut().enumerate() {
            let child_present = bitmap & (1_u16 << slot) != 0;
            if slot == step.slot {
                if let Some(word) = replacement {
                    *child = Some(word);
                } else {
                    new_bitmap &= !bit;
                }
                if child_present {
                    source_ordinal += 1;
                }
            } else if child_present {
                *child = Some(direct_hamt_node_word(
                    source,
                    self.destination,
                    direct_hamt_child(source, step.parent, source_ordinal)?,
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
                u64::try_from(map_size)
                    .map_err(|_| B5RelocationRejection::TraversalBoundExceeded)?,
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

pub(super) fn direct_hamt_child(
    source: &LiveB5Source<'_>,
    node: DirectHamtNodeRef,
    ordinal: usize,
) -> Result<DirectHamtNodeRef, B5RelocationRejection> {
    let child_offset = match node_kind(node) {
        DirectMapAllocationKind::HamtHead { bitmap, .. }
        | DirectMapAllocationKind::Bitmap { bitmap } => {
            let child_count = bitmap.count_ones() as usize;
            if ordinal >= child_count {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            ordinal
        }
        DirectMapAllocationKind::Collision { entry_count } => {
            if ordinal >= entry_count {
                return Err(B5RelocationRejection::CandidateReachabilityMismatch);
            }
            ordinal
        }
        DirectMapAllocationKind::FlatMap { .. } | DirectMapAllocationKind::Leaf => {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
    };
    let field_offset: usize = match node_kind(node) {
        DirectMapAllocationKind::HamtHead { .. } => 3_usize,
        DirectMapAllocationKind::Bitmap { .. } => 2_usize,
        DirectMapAllocationKind::Collision { .. } => 1_usize,
        DirectMapAllocationKind::FlatMap { .. } | DirectMapAllocationKind::Leaf => {
            return Err(B5RelocationRejection::CandidateReachabilityMismatch);
        }
    }
    .checked_add(child_offset)
    .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
    let target = match node {
        DirectHamtNodeRef::Process { space, start, .. } => {
            let field_index = start
                .checked_add(field_offset)
                .ok_or(B5RelocationRejection::TraversalBoundExceeded)?;
            match DirectMapAllocationView::at(source, space, start)?
                .ok_or(B5RelocationRejection::CandidateReachabilityMismatch)?
                .field_at(field_index)?
            {
                Some(DirectMapAllocationField::PrivateMapLink { target, .. }) => target,
                _ => {
                    return Err(B5RelocationRejection::PrivateDescriptorEscaped {
                        location: RelocationWordLocation::Direct {
                            space,
                            index: field_index,
                        },
                    });
                }
            }
        }
        DirectHamtNodeRef::LiteralArea {
            reference,
            generation,
            kind,
        } => {
            let location = node_location(node);
            let view = LiteralAreaMapAllocationView::at(source, reference, kind, location)?;
            if view.generation() != generation {
                return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
            }
            match view.field_at(field_offset, location)? {
                Some(LiteralAreaMapAllocationField::PrivateMapLink { reference, kind }) => {
                    let (slot, _) = source.literal_area_map_binding(reference, kind, location)?;
                    DirectMapAllocationLink::LiteralArea {
                        reference,
                        generation: slot.generation,
                        kind,
                    }
                }
                _ => return Err(B5RelocationRejection::PrivateDescriptorEscaped { location }),
            }
        }
    };
    let child = match target {
        DirectMapAllocationLink::Process { space, start, kind } => {
            let view = DirectMapAllocationView::at(source, space, start)?.ok_or(
                B5RelocationRejection::PrivateDescriptorEscaped {
                    location: RelocationWordLocation::Direct {
                        space,
                        index: start,
                    },
                },
            )?;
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

pub(super) fn node_kind(node: DirectHamtNodeRef) -> DirectMapAllocationKind {
    match node {
        DirectHamtNodeRef::Process { kind, .. } | DirectHamtNodeRef::LiteralArea { kind, .. } => {
            kind
        }
    }
}

fn node_location(node: DirectHamtNodeRef) -> RelocationWordLocation {
    match node {
        DirectHamtNodeRef::Process { space, start, .. } => RelocationWordLocation::Direct {
            space,
            index: start,
        },
        DirectHamtNodeRef::LiteralArea { reference, .. } => {
            RelocationWordLocation::Root(reference.word_offset() as usize)
        }
    }
}

fn direct_hamt_node_word(
    source: &LiveB5Source<'_>,
    destination: &RegionSetCore,
    node: DirectHamtNodeRef,
) -> Result<ExecutionWord, B5RelocationRejection> {
    let target = match node {
        DirectHamtNodeRef::Process { space, start, kind } => {
            DirectMapAllocationLink::Process { space, start, kind }
        }
        DirectHamtNodeRef::LiteralArea {
            reference,
            generation,
            kind,
        } => DirectMapAllocationLink::LiteralArea {
            reference,
            generation,
            kind,
        },
    };
    // Stopped replacement preserves each original coordinate. Reuse the
    // collector's typed private-link qualification for both fitting and
    // moving updates; ordinary root rewriting cannot admit private nodes.
    collection::rewrite_relocated_direct_map_field(
        source,
        DirectMapAllocationField::PrivateMapLink {
            location: node_location(node),
            target,
        },
        destination,
        &mut B5RelocationWork::default(),
    )?
    .decode_execution()
    .map_err(|_| B5RelocationRejection::CandidateReachabilityMismatch)
}

pub(super) fn direct_hamt_leaf_pair(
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
            let view =
                LiteralAreaMapAllocationView::at(source, reference, kind, node_location(leaf))?;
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
        checked_literal_public_map_kind(root, words, location)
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
        checked_literal_public_map_kind(root, words, location)
    }

    /// Qualify one exact public map root or private map link in an area.
    pub(super) fn at(
        source: &LiveB5Source<'area>,
        reference: ExternalReference,
        kind: DirectMapAllocationKind,
        location: RelocationWordLocation,
    ) -> Result<Self, B5RelocationRejection> {
        let (slot, area) = source.literal_area_map_binding(reference, kind, location)?;
        let root = area
            .resolve_external_root(reference)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        let words = area
            .object_words(root)
            .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?;
        validate_literal_area_map_node(root, words, kind, location)?;
        Ok(Self {
            area,
            binding_slot: reference.owner_slot(),
            generation: slot.generation,
            #[cfg(test)]
            reference,
            kind,
            root,
            physical_words: words.len(),
        })
    }

    #[cfg(test)]
    pub(super) const fn binding_slot(&self) -> u32 {
        self.binding_slot
    }

    pub(super) const fn generation(&self) -> DescriptorSlotGeneration {
        self.generation
    }

    #[cfg(test)]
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
                        .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })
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
    validate_literal_area_map_node(root, words, kind, location)?;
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
            let target = match word
                .decode()
                .map_err(|error| B5RelocationRejection::InvalidExecutionWord { location, error })?
            {
                DecodedExecutionWord::Direct(reference) => {
                    let target = self
                        .source
                        .direct_allocation_coordinate(reference, location)?;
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
                    let (slot, area) = self
                        .source
                        .literal_area_private_map_binding(reference, location)?;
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
            Ok(Some(DirectMapAllocationField::PrivateMapLink {
                location,
                target,
            }))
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
    if !area
        .fragment_storage()
        .is_private_map_allocation(root)
        .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?
    {
        return Err(B5RelocationRejection::PrivateDescriptorEscaped { location });
    }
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
            // The sealed Fragment already validates every private child. Keep
            // indexed access bounded by the one selected field; scanning every
            // collision leaf here would make each candidate lookup O(n).
            if entry_count < 2 || words.len() != entry_count + 1 {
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
            if entry_count < 2 || usize::try_from(header.payload_words()).ok() != Some(entry_count)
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
        DecodedExecutionWord::External(reference) => {
            source.validate_external(reference, location)?;
            let index = usize::try_from(
                reference
                    .owner_slot()
                    .checked_sub(1)
                    .ok_or(B5RelocationRejection::PrivateDescriptorEscaped { location })?,
            )
            .map_err(|_| B5RelocationRejection::PrivateDescriptorEscaped { location })?;
            let (_, plan, _) = source.record_pointer(index)?;
            if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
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
            }
            Ok(())
        }
    }
}
