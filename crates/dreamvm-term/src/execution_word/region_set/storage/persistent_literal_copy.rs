//! Occurrence bindings for the existing persistent-term detach writer.

#![forbid(unsafe_code)]

use super::*;
use core::ops::Range;

struct NodeBinding {
    literal: bool,
    children: Range<usize>,
}

pub(super) struct PersistentLiteralBindings {
    nodes: BuildVec<NodeBinding>,
    children: BuildVec<Option<usize>>,
    roots: BuildVec<usize>,
    retained_vec_bytes: usize,
    planning_vec_bytes_peak: usize,
}

impl PersistentLiteralBindings {
    pub(super) fn child(&self, node: usize, field: usize) -> Option<usize> {
        self.children[self.nodes[node].children.start + field]
    }

    pub(super) fn root(&self, root: usize) -> usize {
        self.roots[root]
    }

    pub(super) fn is_literal(&self, node: usize) -> bool {
        self.nodes[node].literal
    }

    pub(super) fn requested_peak(&self, writer_vec_bytes: usize) -> Option<usize> {
        writer_vec_bytes
            .checked_add(self.retained_vec_bytes)
            .map(|writer| writer.max(self.planning_vec_bytes_peak))
    }
}

#[derive(Clone, Copy, Default)]
struct Extent {
    words: usize,
    nodes: usize,
    fields: usize,
    manifests: usize,
}

impl Extent {
    fn add(self, other: Self) -> Result<Self, RegionSetFragmentDetachRejection> {
        let result = Self {
            words: self
                .words
                .checked_add(other.words)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
            nodes: self
                .nodes
                .checked_add(other.nodes)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
            fields: self
                .fields
                .checked_add(other.fields)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
            manifests: self
                .manifests
                .checked_add(other.manifests)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
        };
        if u64::try_from(result.words).map_or(true, |words| words > MAX_PROCESS_HEAP_WORDS)
            || result.manifests > u32::MAX as usize
        {
            return Err(RegionSetFragmentDetachRejection::Capacity);
        }
        Ok(result)
    }
}

fn own_extent(node: &RegionSetDetachNode, fields: usize) -> Extent {
    Extent {
        words: node.fragment_span,
        nodes: 1,
        fields,
        manifests: usize::from(
            node.manifest.is_some()
                || matches!(
                    node.binary,
                    Some(
                        RegionSetDetachBinaryMode::Carrier { .. }
                            | RegionSetDetachBinaryMode::Alias { .. }
                    )
                ),
        ),
    }
}

#[derive(Clone, Copy)]
enum Destination {
    Root(usize),
    Child(usize),
}

#[derive(Clone, Copy)]
struct Occurrence {
    original: usize,
    literal: bool,
    destination: Destination,
}

fn ordinal(
    source: &LiveB5Source<'_>,
    index: &DetachMap<RegionSetDetachCoordinate, usize>,
    word: ExecutionWord,
) -> Result<Option<usize>, RegionSetFragmentDetachRejection> {
    let coordinate = match word
        .decode()
        .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?
    {
        DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Nil => return Ok(None),
        DecodedExecutionWord::NonValue => {
            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
        }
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
            let slot_index = (reference.owner_slot() - 1) as usize;
            let (slot, _, _) = source
                .record_pointer(slot_index)
                .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            RegionSetDetachCoordinate::Descriptor {
                slot_index,
                slot_generation: slot.generation,
            }
        }
    };
    index
        .get(&coordinate)
        .copied()
        .map(Some)
        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)
}

fn set_destination(
    bindings: &mut PersistentLiteralBindings,
    destination: Destination,
    node: usize,
) {
    match destination {
        Destination::Root(root) => bindings.roots[root] = node,
        Destination::Child(child) => bindings.children[child] = Some(node),
    }
}

fn reset_manifest(
    mode: RegionSetDetachManifestMode,
    id: NonZeroU32,
) -> RegionSetDetachManifestMode {
    match mode {
        RegionSetDetachManifestMode::ExternalRef { .. } => {
            RegionSetDetachManifestMode::ExternalRef { manifest_id: id }
        }
        RegionSetDetachManifestMode::ExternalPort { .. } => {
            RegionSetDetachManifestMode::ExternalPort { manifest_id: id }
        }
        RegionSetDetachManifestMode::ExternalPid { .. } => {
            RegionSetDetachManifestMode::ExternalPid { manifest_id: id }
        }
        RegionSetDetachManifestMode::Resource { .. } => {
            RegionSetDetachManifestMode::Resource { manifest_id: id }
        }
        RegionSetDetachManifestMode::Magic { .. } => {
            RegionSetDetachManifestMode::Magic { manifest_id: id }
        }
        RegionSetDetachManifestMode::PersistentMap { .. } => {
            RegionSetDetachManifestMode::PersistentMap { manifest_id: id }
        }
    }
}

/// OTP copy_literals preserves runtime sharing, but blunt-copies each literal
/// edge and every object below it (copy.c copy_shared_calculate/copy_perform).
/// Stage that distinction in the original traversal before its leaf writer.
pub(super) fn prepare(
    source: &LiveB5Source<'_>,
    roots: &[ExecutionWord],
    traversal: &mut RegionSetDetachTraversal,
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<Option<PersistentLiteralBindings>, RegionSetFragmentDetachRejection> {
    if !traversal.copy_literals
        || traversal.nodes.iter().any(|node| {
            !super::super::super::persistent_map_store::persistent_literal_copy_shape_supported(
                node.shape,
                node.source_span.saturating_sub(1),
            )
        })
        || !traversal.nodes.iter().any(|node| {
            source
                .literal_origins
                .iter()
                .any(|origin| origin.word == node.word)
        })
    {
        return Ok(None);
    }
    let allocator = traversal.nodes.allocator().clone();
    let mut original_children = BuildVec::new_in(allocator.clone());
    let mut ranges = BuildVec::new_in(allocator.clone());
    let mut literals = BuildVec::new_in(allocator.clone());
    reserve_detach_vec(
        &mut ranges,
        traversal.nodes.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
    )?;
    reserve_detach_vec(
        &mut literals,
        traversal.nodes.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
    )?;
    for node in &traversal.nodes {
        let start = original_children.len();
        let fields = match node.shape {
            FragmentObjectShape::Cons => node.source_span,
            FragmentObjectShape::Tuple => node.source_span - 1,
            FragmentObjectShape::FlatMap => {
                let slot_index = match node.coordinate {
                    RegionSetDetachCoordinate::Descriptor { slot_index, .. } => slot_index,
                    RegionSetDetachCoordinate::Direct { .. } => {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                };
                source.flat_map_descriptor_children(slot_index)?.len()
            }
            _ => 0,
        };
        reserve_detach_vec(
            &mut original_children,
            fields,
            faults,
            RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
        )?;
        if fields != 0 {
            if node.shape == FragmentObjectShape::FlatMap {
                let slot_index = match node.coordinate {
                    RegionSetDetachCoordinate::Descriptor { slot_index, .. } => slot_index,
                    RegionSetDetachCoordinate::Direct { .. } => {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                };
                for child in source
                    .flat_map_descriptor_children(slot_index)?
                    .iter()
                    .copied()
                {
                    original_children.push(ordinal(source, &traversal.index, child)?);
                }
            } else {
                let (space, index) = node.direct_coordinate()?;
                let first = index + usize::from(node.shape == FragmentObjectShape::Tuple);
                for field in first..first + fields {
                    let word = source
                        .word(space, field)
                        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                        .decode_execution()
                        .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?;
                    original_children.push(ordinal(source, &traversal.index, word)?);
                }
            }
        }
        ranges.push(start..original_children.len());
        literals.push(
            source
                .literal_origins
                .iter()
                .any(|origin| origin.word == node.word),
        );
    }

    // Memoized flat extents reject compact DAG overflow before expanded arrays
    // or per-occurrence work are admitted. Active visits reject source cycles.
    let mut states = BuildVec::new_in(allocator.clone());
    let mut extents = BuildVec::new_in(allocator.clone());
    reserve_detach_vec(
        &mut states,
        traversal.nodes.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
    )?;
    reserve_detach_vec(
        &mut extents,
        traversal.nodes.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
    )?;
    states.resize(traversal.nodes.len(), 0u8);
    extents.resize(traversal.nodes.len(), Extent::default());
    let mut trace = BuildVec::new_in(allocator.clone());
    for root in 0..traversal.nodes.len() {
        if !literals[root] {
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
                let mut extent = own_extent(&traversal.nodes[node], ranges[node].len());
                for child in original_children[ranges[node].clone()]
                    .iter()
                    .flatten()
                    .copied()
                {
                    extent = extent.add(extents[child])?;
                }
                extents[node] = extent;
                states[node] = 2;
            } else {
                match states[node] {
                    2 => continue,
                    1 => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                    _ => {}
                }
                states[node] = 1;
                reserve_detach_vec(
                    &mut trace,
                    1 + ranges[node].len(),
                    faults,
                    RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                )?;
                trace.push((node, true));
                for child in original_children[ranges[node].clone()]
                    .iter()
                    .rev()
                    .flatten()
                    .copied()
                {
                    trace.push((child, false));
                }
            }
        }
    }
    let mut original_roots = BuildVec::new_in(allocator.clone());
    // The lower writer accepts compound roots. The GC cohort owner keeps
    // inline key/value roles separately and restores their original positions.
    reserve_detach_vec(
        &mut original_roots,
        roots.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::RootBackingAllocation,
    )?;
    for root in roots {
        original_roots.push(
            ordinal(source, &traversal.index, *root)?
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
        );
    }
    let mut ordinary = BuildVec::new_in(allocator.clone());
    reserve_detach_vec(
        &mut ordinary,
        traversal.nodes.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
    )?;
    ordinary.resize(traversal.nodes.len(), None);
    let mut pending = BuildVec::new_in(allocator.clone());
    reserve_detach_vec(
        &mut pending,
        original_roots.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
    )?;
    pending.extend(original_roots.iter().copied());
    let mut total = Extent::default();
    while let Some(node) = pending.pop() {
        if literals[node] {
            total = total.add(extents[node])?;
        } else if ordinary[node].replace(0).is_none() {
            total = total.add(own_extent(&traversal.nodes[node], ranges[node].len()))?;
            reserve_detach_vec(
                &mut pending,
                ranges[node].len(),
                faults,
                RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
            )?;
            pending.extend(
                original_children[ranges[node].clone()]
                    .iter()
                    .flatten()
                    .copied(),
            );
        }
    }
    ordinary.fill(None);
    let mut nodes = BuildVec::<RegionSetDetachNode>::new_in(allocator.clone());
    let mut bindings = PersistentLiteralBindings {
        nodes: BuildVec::new_in(allocator.clone()),
        children: BuildVec::new_in(allocator.clone()),
        roots: BuildVec::new_in(allocator.clone()),
        retained_vec_bytes: 0,
        planning_vec_bytes_peak: 0,
    };
    reserve_detach_vec(
        &mut nodes,
        total.nodes,
        faults,
        RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
    )?;
    reserve_detach_vec(
        &mut bindings.nodes,
        total.nodes,
        faults,
        RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
    )?;
    reserve_detach_vec(
        &mut bindings.children,
        total.fields,
        faults,
        RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
    )?;
    reserve_detach_vec(
        &mut bindings.roots,
        roots.len(),
        faults,
        RegionSetFragmentDetachFaultPoint::RootBackingAllocation,
    )?;
    bindings.roots.resize(roots.len(), usize::MAX);
    let mut work = BuildVec::new_in(allocator.clone());
    reserve_detach_vec(
        &mut work,
        total
            .fields
            .checked_add(roots.len())
            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
        faults,
        RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
    )?;
    for (root, original) in original_roots.iter().copied().enumerate().rev() {
        work.push(Occurrence {
            original,
            literal: false,
            destination: Destination::Root(root),
        });
    }
    let mut index = DetachMap::with_hasher_in(Default::default(), allocator.clone());
    faults.check(RegionSetFragmentDetachFaultPoint::ReachableIndexAllocation)?;
    index
        .try_reserve(traversal.nodes.len())
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let mut binary_carriers = DetachMap::<RegionSetDetachBinaryLeaseKey, usize>::with_hasher_in(
        Default::default(),
        allocator,
    );
    faults.check(RegionSetFragmentDetachFaultPoint::BinaryCarrierIndexAllocation)?;
    binary_carriers
        .try_reserve(traversal.binary_carriers.len())
        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
    let mut manifest_count = 0;
    let mut words = 0usize;
    while let Some(occurrence) = work.pop() {
        let original = occurrence.original;
        let literal = occurrence.literal || literals[original];
        if !literal && let Some(node) = ordinary[original] {
            set_destination(&mut bindings, occurrence.destination, node);
            continue;
        }
        let node_ordinal = nodes.len();
        let mut node = traversal.nodes[original].clone();
        node.offset = WordOffset::new(
            u64::try_from(words).map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
        )
        .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?;
        words = words
            .checked_add(node.fragment_span)
            .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
        if let Some(
            RegionSetDetachBinaryMode::Carrier { key, .. }
            | RegionSetDetachBinaryMode::Alias { key, .. },
        ) = node.binary
        {
            let previous = binary_carriers.get(&key).copied();
            if !literal && previous.is_some_and(|prior| !bindings.is_literal(prior)) {
                node.binary = Some(RegionSetDetachBinaryMode::Alias {
                    key,
                    carrier_ordinal: previous.unwrap(),
                });
            } else {
                let manifest_id = next_detach_manifest_id(&mut manifest_count)?;
                node.binary = Some(RegionSetDetachBinaryMode::Carrier { key, manifest_id });
                if !literal || previous.is_none() {
                    binary_carriers.insert(key, node_ordinal);
                }
            }
        }
        if let Some(mode) = node.manifest {
            node.manifest = Some(reset_manifest(
                mode,
                next_detach_manifest_id(&mut manifest_count)?,
            ));
        }
        let first_child = bindings.children.len();
        let children = ranges[original].clone();
        bindings.children.resize(first_child + children.len(), None);
        bindings.nodes.push(NodeBinding {
            literal,
            children: first_child..bindings.children.len(),
        });
        set_destination(&mut bindings, occurrence.destination, node_ordinal);
        index.entry(node.coordinate).or_insert(node_ordinal);
        nodes.push(node);
        if !literal {
            ordinary[original] = Some(node_ordinal);
        }
        for (field, child) in original_children[children]
            .iter()
            .copied()
            .enumerate()
            .rev()
        {
            if let Some(original) = child {
                work.push(Occurrence {
                    original,
                    literal,
                    destination: Destination::Child(first_child + field),
                });
            }
        }
    }
    if nodes.len() != total.nodes || words != total.words || bindings.children.len() != total.fields
    {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    let retained = [
        detach_vec_payload_bytes::<NodeBinding>(bindings.nodes.capacity())?,
        detach_vec_payload_bytes::<Option<usize>>(bindings.children.capacity())?,
        detach_vec_payload_bytes::<usize>(bindings.roots.capacity())?,
    ];
    bindings.retained_vec_bytes = retained
        .into_iter()
        .try_fold(0usize, |sum, bytes| sum.checked_add(bytes))
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    let scratch = [
        detach_vec_payload_bytes::<RegionSetDetachNode>(traversal.nodes.capacity())?,
        detach_vec_payload_bytes::<RegionSetDetachNode>(nodes.capacity())?,
        detach_vec_payload_bytes::<Option<usize>>(original_children.capacity())?,
        detach_vec_payload_bytes::<Range<usize>>(ranges.capacity())?,
        detach_vec_payload_bytes::<bool>(literals.capacity())?,
        detach_vec_payload_bytes::<u8>(states.capacity())?,
        detach_vec_payload_bytes::<Extent>(extents.capacity())?,
        detach_vec_payload_bytes::<(usize, bool)>(trace.capacity())?,
        detach_vec_payload_bytes::<usize>(original_roots.capacity())?,
        detach_vec_payload_bytes::<Option<usize>>(ordinary.capacity())?,
        detach_vec_payload_bytes::<usize>(pending.capacity())?,
        detach_vec_payload_bytes::<Occurrence>(work.capacity())?,
    ];
    bindings.planning_vec_bytes_peak = scratch
        .into_iter()
        .try_fold(bindings.retained_vec_bytes, |sum, bytes| {
            sum.checked_add(bytes)
        })
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
    // Every allocation and binding is prepared before replacing the original
    // unpublished traversal. The live source and caller's roots never change.
    traversal.nodes = nodes;
    traversal.index = index;
    traversal.binary_carriers = binary_carriers;
    traversal.manifest_lease_count = manifest_count;
    Ok(Some(bindings))
}
