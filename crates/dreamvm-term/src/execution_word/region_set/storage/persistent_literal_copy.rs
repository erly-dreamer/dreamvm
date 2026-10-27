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
    Child {
        slot: usize,
        parent: usize,
        field: usize,
    },
}

#[derive(Clone, Copy)]
struct Occurrence {
    original: usize,
    literal: bool,
    destination: Destination,
}

fn set_destination(
    bindings: &mut PersistentLiteralBindings,
    destination: Destination,
    node: usize,
) {
    match destination {
        Destination::Root(root) => bindings.roots[root] = node,
        Destination::Child { slot, .. } => bindings.children[slot] = Some(node),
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

#[derive(Clone, Copy)]
enum PreparationPhase {
    DetectNode(usize),
    DetectOriginalOrigin {
        node: usize,
        origin: usize,
    },
    DetectOrigin(usize),
    Reserve,
    Initialize(usize),
    InitializeOriginalOrigin {
        node: usize,
        origin: usize,
    },
    Origins(usize),
    Children {
        node: usize,
        field: usize,
        start: usize,
    },
    Extents(usize),
    Roots(usize),
    ReserveCensus,
    InitializeCensus(usize),
    CensusRoots(usize),
    Census,
    CensusChildren {
        node: usize,
        next: usize,
    },
    ResetCensus(usize),
    ReserveOutput,
    InitializeRoots(usize),
    OutputRoots(usize),
    Output,
    InitializeChildren {
        original: usize,
        ordinal: usize,
        next: usize,
    },
    OutputChildren {
        original: usize,
        ordinal: usize,
        next: usize,
    },
    Finish,
}

struct ExtentFrame {
    node: usize,
    next: usize,
    extent: Extent,
}

pub(super) enum PersistentLiteralCopyProgress {
    Pending,
    Ready(Option<PersistentLiteralBindings>),
}

/// The existing occurrence planner, retained through child and postorder
/// visits. Both node batches use local parent-before-child source paths.
pub(super) struct PersistentLiteralCopyPreparation {
    phase: PreparationPhase,
    original_children: BuildVec<Option<usize>>,
    ranges: BuildVec<Range<usize>>,
    literals: BuildVec<bool>,
    states: BuildVec<u8>,
    extents: BuildVec<Extent>,
    trace: BuildVec<ExtentFrame>,
    original_roots: BuildVec<usize>,
    ordinary: BuildVec<Option<usize>>,
    pending: BuildVec<usize>,
    work: BuildVec<Occurrence>,
    pub(super) nodes: BuildVec<RegionSetDetachNode>,
    pub(super) resident_roots: usize,
    pub(super) index: DetachMap<RegionSetDetachCoordinate, usize>,
    pub(super) binary_carriers: DetachMap<RegionSetDetachBinaryLeaseKey, usize>,
    bindings: Option<PersistentLiteralBindings>,
    total: Extent,
    words: usize,
    manifest_count: usize,
    root_count: usize,
}

impl PersistentLiteralCopyPreparation {
    pub(super) fn source_changed(&mut self) {
        self.phase = match self.phase {
            PreparationPhase::DetectOrigin(_) => PreparationPhase::DetectOrigin(0),
            PreparationPhase::Origins(_) => PreparationPhase::Origins(0),
            phase => phase,
        };
    }

    pub(super) fn new(traversal: &RegionSetDetachTraversal, root_count: usize) -> Self {
        let allocator = traversal.nodes.allocator().clone();
        Self {
            phase: PreparationPhase::DetectNode(0),
            original_children: BuildVec::new_in(allocator.clone()),
            ranges: BuildVec::new_in(allocator.clone()),
            literals: BuildVec::new_in(allocator.clone()),
            states: BuildVec::new_in(allocator.clone()),
            extents: BuildVec::new_in(allocator.clone()),
            trace: BuildVec::new_in(allocator.clone()),
            original_roots: BuildVec::new_in(allocator.clone()),
            ordinary: BuildVec::new_in(allocator.clone()),
            pending: BuildVec::new_in(allocator.clone()),
            work: BuildVec::new_in(allocator.clone()),
            nodes: BuildVec::new_in(allocator.clone()),
            resident_roots: 0,
            index: DetachMap::with_hasher_in(Default::default(), allocator.clone()),
            binary_carriers: DetachMap::with_hasher_in(Default::default(), allocator.clone()),
            bindings: Some(PersistentLiteralBindings {
                nodes: BuildVec::new_in(allocator.clone()),
                children: BuildVec::new_in(allocator.clone()),
                roots: BuildVec::new_in(allocator),
                retained_vec_bytes: 0,
                planning_vec_bytes_peak: 0,
            }),
            total: Extent::default(),
            words: 0,
            manifest_count: 0,
            root_count,
        }
    }

    pub(super) fn advance_one(
        &mut self,
        source: RegionSetDetachSource<'_, '_>,
        root_at: impl Fn(usize) -> RegionSetDetachSelection,
        traversal: &mut RegionSetDetachTraversal,
        faults: RegionSetFragmentDetachFaultSelector,
    ) -> Result<PersistentLiteralCopyProgress, RegionSetFragmentDetachRejection> {
        if !traversal.copy_literals {
            return Ok(PersistentLiteralCopyProgress::Ready(None));
        }
        let bindings = self
            .bindings
            .as_mut()
            .expect("literal preparation owns bindings");
        match self.phase {
            PreparationPhase::DetectNode(index) => {
                if let Some(node) = traversal.nodes.get(index) {
                    self.phase = match literal_step(source, node, 0)? {
                        Some(true) => PreparationPhase::Reserve,
                        Some(false) => PreparationPhase::DetectNode(index + 1),
                        None => PreparationPhase::DetectOriginalOrigin {
                            node: index,
                            origin: 1,
                        },
                    };
                } else {
                    self.phase = PreparationPhase::DetectOrigin(0);
                }
            }
            PreparationPhase::DetectOriginalOrigin { node, origin } => {
                self.phase = match literal_step(source, &traversal.nodes[node], origin)? {
                    Some(true) => PreparationPhase::Reserve,
                    Some(false) => PreparationPhase::DetectNode(node + 1),
                    None => PreparationPhase::DetectOriginalOrigin {
                        node,
                        origin: origin + 1,
                    },
                };
            }
            PreparationPhase::DetectOrigin(index) => {
                let RegionSetDetachSource::Resident(resident) = source else {
                    return Ok(PersistentLiteralCopyProgress::Ready(None));
                };
                if let Some(origin) = resident.literal_origins.get(index) {
                    self.phase = if reachable_origin(resident, traversal, origin).is_some() {
                        PreparationPhase::Reserve
                    } else {
                        PreparationPhase::DetectOrigin(index + 1)
                    };
                } else {
                    return Ok(PersistentLiteralCopyProgress::Ready(None));
                }
            }
            PreparationPhase::Reserve => {
                let len = traversal.nodes.len();
                reserve_detach_vec(
                    &mut self.ranges,
                    len,
                    faults,
                    RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
                )?;
                reserve_detach_vec(
                    &mut self.literals,
                    len,
                    faults,
                    RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
                )?;
                reserve_detach_vec(
                    &mut self.states,
                    len,
                    faults,
                    RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
                )?;
                reserve_detach_vec(
                    &mut self.extents,
                    len,
                    faults,
                    RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
                )?;
                self.phase = PreparationPhase::Initialize(0);
            }
            PreparationPhase::Initialize(index) => {
                if let Some(node) = traversal.nodes.get(index) {
                    if let Some(literal) = literal_step(source, node, 0)? {
                        self.ranges.push(0..0);
                        self.literals.push(literal);
                        self.states.push(0);
                        self.extents.push(Extent::default());
                        self.phase = PreparationPhase::Initialize(index + 1);
                    } else {
                        self.phase = PreparationPhase::InitializeOriginalOrigin {
                            node: index,
                            origin: 1,
                        };
                    }
                } else {
                    self.phase = PreparationPhase::Origins(0);
                }
            }
            PreparationPhase::InitializeOriginalOrigin { node, origin } => {
                if let Some(literal) = literal_step(source, &traversal.nodes[node], origin)? {
                    self.ranges.push(0..0);
                    self.literals.push(literal);
                    self.states.push(0);
                    self.extents.push(Extent::default());
                    self.phase = PreparationPhase::Initialize(node + 1);
                } else {
                    self.phase = PreparationPhase::InitializeOriginalOrigin {
                        node,
                        origin: origin + 1,
                    };
                }
            }
            PreparationPhase::Origins(index) => {
                if let RegionSetDetachSource::Resident(resident) = source
                    && let Some(origin) = resident.literal_origins.get(index)
                {
                    if let Some(node) = reachable_origin(resident, traversal, origin) {
                        self.literals[node] = true;
                    }
                    self.phase = PreparationPhase::Origins(index + 1);
                } else {
                    self.phase = PreparationPhase::Children {
                        node: 0,
                        field: 0,
                        start: 0,
                    };
                }
            }
            PreparationPhase::Children { node, field, start } => {
                let Some(current) = traversal.nodes.get(node) else {
                    self.phase = PreparationPhase::Extents(0);
                    return Ok(PersistentLiteralCopyProgress::Pending);
                };
                if field == 0 {
                    reserve_detach_vec(
                        &mut self.original_children,
                        current.field_count,
                        faults,
                        RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                    )?;
                }
                if field < current.field_count {
                    let (selection, location) = source.field(current, field)?;
                    self.original_children.push(source.ordinal(
                        &traversal.index,
                        selection,
                        location,
                    )?);
                    self.phase = PreparationPhase::Children {
                        node,
                        field: field + 1,
                        start,
                    };
                } else {
                    self.ranges[node] = start..self.original_children.len();
                    self.phase = PreparationPhase::Children {
                        node: node + 1,
                        field: 0,
                        start: self.original_children.len(),
                    };
                }
            }
            PreparationPhase::Extents(root) => {
                if let Some(frame) = self.trace.last_mut() {
                    if let Some(child) = self.original_children[self.ranges[frame.node].clone()]
                        .get(frame.next)
                        .copied()
                    {
                        frame.next += 1;
                        if let Some(child) = child {
                            match self.states[child] {
                                2 => frame.extent = frame.extent.add(self.extents[child])?,
                                1 => {
                                    return Err(
                                        RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                                    );
                                }
                                _ => {
                                    self.states[child] = 1;
                                    let extent = own_extent(
                                        &traversal.nodes[child],
                                        self.ranges[child].len(),
                                    );
                                    reserve_detach_vec(
                                        &mut self.trace,
                                        1,
                                        faults,
                                        RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                                    )?;
                                    self.trace.push(ExtentFrame {
                                        node: child,
                                        next: 0,
                                        extent,
                                    });
                                }
                            }
                        }
                    } else {
                        let frame = self.trace.pop().expect("extent frame exists");
                        self.extents[frame.node] = frame.extent;
                        self.states[frame.node] = 2;
                        if let Some(parent) = self.trace.last_mut() {
                            parent.extent = parent.extent.add(frame.extent)?;
                        }
                    }
                } else if root < traversal.nodes.len() {
                    if self.literals[root] && self.states[root] == 0 {
                        self.states[root] = 1;
                        reserve_detach_vec(
                            &mut self.trace,
                            1,
                            faults,
                            RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                        )?;
                        self.trace.push(ExtentFrame {
                            node: root,
                            next: 0,
                            extent: own_extent(&traversal.nodes[root], self.ranges[root].len()),
                        });
                    }
                    self.phase = PreparationPhase::Extents(root + 1);
                } else {
                    reserve_detach_vec(
                        &mut self.original_roots,
                        self.root_count,
                        faults,
                        RegionSetFragmentDetachFaultPoint::RootBackingAllocation,
                    )?;
                    self.phase = PreparationPhase::Roots(0);
                }
            }
            PreparationPhase::Roots(index) => {
                if index < self.root_count {
                    self.original_roots.push(
                        source
                            .ordinal(
                                &traversal.index,
                                root_at(index),
                                RelocationWordLocation::Root(index),
                            )?
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                    );
                    self.phase = PreparationPhase::Roots(index + 1);
                } else {
                    self.phase = PreparationPhase::ReserveCensus;
                }
            }
            PreparationPhase::ReserveCensus => {
                reserve_detach_vec(
                    &mut self.ordinary,
                    traversal.nodes.len(),
                    faults,
                    RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
                )?;
                reserve_detach_vec(
                    &mut self.pending,
                    self.root_count,
                    faults,
                    RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                )?;
                self.phase = PreparationPhase::InitializeCensus(0);
            }
            PreparationPhase::InitializeCensus(index) => {
                if index < traversal.nodes.len() {
                    self.ordinary.push(None);
                    self.phase = PreparationPhase::InitializeCensus(index + 1);
                } else {
                    self.phase = PreparationPhase::CensusRoots(self.root_count);
                }
            }
            PreparationPhase::CensusRoots(next) => {
                if let Some(index) = next.checked_sub(1) {
                    self.pending.push(self.original_roots[index]);
                    self.phase = PreparationPhase::CensusRoots(index);
                } else {
                    self.phase = PreparationPhase::Census;
                }
            }
            PreparationPhase::Census => {
                if let Some(node) = self.pending.pop() {
                    if self.literals[node] {
                        self.total = self.total.add(self.extents[node])?;
                    } else if self.ordinary[node].replace(0).is_none() {
                        self.total = self
                            .total
                            .add(own_extent(&traversal.nodes[node], self.ranges[node].len()))?;
                        reserve_detach_vec(
                            &mut self.pending,
                            self.ranges[node].len(),
                            faults,
                            RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                        )?;
                        self.phase = PreparationPhase::CensusChildren {
                            node,
                            next: self.ranges[node].len(),
                        };
                    }
                } else {
                    self.phase = PreparationPhase::ResetCensus(0);
                }
            }
            PreparationPhase::CensusChildren { node, next } => {
                if let Some(index) = next.checked_sub(1) {
                    if let Some(child) = self.original_children[self.ranges[node].start + index] {
                        self.pending.push(child);
                    }
                    self.phase = PreparationPhase::CensusChildren { node, next: index };
                } else {
                    self.phase = PreparationPhase::Census;
                }
            }
            PreparationPhase::ResetCensus(index) => {
                if let Some(value) = self.ordinary.get_mut(index) {
                    *value = None;
                    self.phase = PreparationPhase::ResetCensus(index + 1);
                } else {
                    self.phase = PreparationPhase::ReserveOutput;
                }
            }
            PreparationPhase::ReserveOutput => {
                reserve_detach_vec(
                    &mut self.nodes,
                    self.total.nodes,
                    faults,
                    RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
                )?;
                reserve_detach_vec(
                    &mut bindings.nodes,
                    self.total.nodes,
                    faults,
                    RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
                )?;
                reserve_detach_vec(
                    &mut bindings.children,
                    self.total.fields,
                    faults,
                    RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                )?;
                reserve_detach_vec(
                    &mut bindings.roots,
                    self.root_count,
                    faults,
                    RegionSetFragmentDetachFaultPoint::RootBackingAllocation,
                )?;
                reserve_detach_vec(
                    &mut self.work,
                    self.total
                        .fields
                        .checked_add(self.root_count)
                        .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                    faults,
                    RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
                )?;
                faults.check(RegionSetFragmentDetachFaultPoint::ReachableIndexAllocation)?;
                self.index
                    .try_reserve(traversal.nodes.len())
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                faults.check(RegionSetFragmentDetachFaultPoint::BinaryCarrierIndexAllocation)?;
                self.binary_carriers
                    .try_reserve(traversal.binary_carriers.len())
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                self.phase = PreparationPhase::InitializeRoots(0);
            }
            PreparationPhase::InitializeRoots(index) => {
                if index < self.root_count {
                    bindings.roots.push(usize::MAX);
                    self.phase = PreparationPhase::InitializeRoots(index + 1);
                } else {
                    self.phase = PreparationPhase::OutputRoots(self.root_count);
                }
            }
            PreparationPhase::OutputRoots(next) => {
                if let Some(index) = next.checked_sub(1) {
                    self.work.push(Occurrence {
                        original: self.original_roots[index],
                        literal: false,
                        destination: Destination::Root(index),
                    });
                    self.phase = PreparationPhase::OutputRoots(index);
                } else {
                    self.phase = PreparationPhase::Output;
                }
            }
            PreparationPhase::Output => {
                let Some(occurrence) = self.work.pop() else {
                    self.phase = PreparationPhase::Finish;
                    return Ok(PersistentLiteralCopyProgress::Pending);
                };
                let original = occurrence.original;
                let literal = occurrence.literal || self.literals[original];
                if !literal && let Some(node) = self.ordinary[original] {
                    set_destination(bindings, occurrence.destination, node);
                    return Ok(PersistentLiteralCopyProgress::Pending);
                }
                let ordinal = self.nodes.len();
                let mut node = traversal.nodes[original].clone();
                node.source_path = match occurrence.destination {
                    Destination::Root(index) => RegionSetDetachSourcePath::Root(index),
                    Destination::Child { parent, field, .. } => RegionSetDetachSourcePath::Field {
                        parent,
                        index: field,
                    },
                };
                node.offset = WordOffset::new(
                    u64::try_from(self.words)
                        .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                )
                .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?;
                self.words = self
                    .words
                    .checked_add(node.fragment_span)
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                if let Some(
                    RegionSetDetachBinaryMode::Carrier { key, .. }
                    | RegionSetDetachBinaryMode::Alias { key, .. },
                ) = node.binary
                {
                    let previous = self.binary_carriers.get(&key).copied();
                    if !literal && previous.is_some_and(|prior| !bindings.is_literal(prior)) {
                        node.binary = Some(RegionSetDetachBinaryMode::Alias {
                            key,
                            carrier_ordinal: previous.expect("previous carrier exists"),
                        });
                    } else {
                        let manifest_id = next_detach_manifest_id(&mut self.manifest_count)?;
                        node.binary = Some(RegionSetDetachBinaryMode::Carrier { key, manifest_id });
                        if !literal || previous.is_none() {
                            self.binary_carriers.insert(key, ordinal);
                        }
                    }
                }
                if let Some(mode) = node.manifest {
                    node.manifest = Some(reset_manifest(
                        mode,
                        next_detach_manifest_id(&mut self.manifest_count)?,
                    ));
                }
                let first_child = bindings.children.len();
                bindings.nodes.push(NodeBinding {
                    literal,
                    children: first_child..first_child + self.ranges[original].len(),
                });
                set_destination(bindings, occurrence.destination, ordinal);
                self.index.entry(node.coordinate).or_insert(ordinal);
                self.resident_roots += usize::from(node.selection.resident_word().is_ok());
                self.nodes.push(node);
                if !literal {
                    self.ordinary[original] = Some(ordinal);
                }
                self.phase = PreparationPhase::InitializeChildren {
                    original,
                    ordinal,
                    next: 0,
                };
            }
            PreparationPhase::InitializeChildren {
                original,
                ordinal,
                next,
            } => {
                if next < self.ranges[original].len() {
                    bindings.children.push(None);
                    self.phase = PreparationPhase::InitializeChildren {
                        original,
                        ordinal,
                        next: next + 1,
                    };
                } else {
                    self.phase = PreparationPhase::OutputChildren {
                        original,
                        ordinal,
                        next,
                    };
                }
            }
            PreparationPhase::OutputChildren {
                original,
                ordinal,
                next,
            } => {
                if let Some(field) = next.checked_sub(1) {
                    if let Some(original) =
                        self.original_children[self.ranges[original].start + field]
                    {
                        self.work.push(Occurrence {
                            original,
                            literal: bindings.nodes[ordinal].literal,
                            destination: Destination::Child {
                                slot: bindings.nodes[ordinal].children.start + field,
                                parent: ordinal,
                                field,
                            },
                        });
                    }
                    self.phase = PreparationPhase::OutputChildren {
                        original,
                        ordinal,
                        next: field,
                    };
                } else {
                    self.phase = PreparationPhase::Output;
                }
            }
            PreparationPhase::Finish => {
                if self.nodes.len() != self.total.nodes
                    || self.words != self.total.words
                    || bindings.children.len() != self.total.fields
                {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                bindings.retained_vec_bytes = [
                    detach_vec_payload_bytes::<NodeBinding>(bindings.nodes.capacity())?,
                    detach_vec_payload_bytes::<Option<usize>>(bindings.children.capacity())?,
                    detach_vec_payload_bytes::<usize>(bindings.roots.capacity())?,
                ]
                .into_iter()
                .try_fold(0usize, |sum, bytes| sum.checked_add(bytes))
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                bindings.planning_vec_bytes_peak = [
                    detach_vec_payload_bytes::<RegionSetDetachNode>(traversal.nodes.capacity())?,
                    detach_vec_payload_bytes::<RegionSetDetachNode>(self.nodes.capacity())?,
                    detach_vec_payload_bytes::<Option<usize>>(self.original_children.capacity())?,
                    detach_vec_payload_bytes::<Range<usize>>(self.ranges.capacity())?,
                    detach_vec_payload_bytes::<bool>(self.literals.capacity())?,
                    detach_vec_payload_bytes::<u8>(self.states.capacity())?,
                    detach_vec_payload_bytes::<Extent>(self.extents.capacity())?,
                    detach_vec_payload_bytes::<ExtentFrame>(self.trace.capacity())?,
                    detach_vec_payload_bytes::<usize>(self.original_roots.capacity())?,
                    detach_vec_payload_bytes::<Option<usize>>(self.ordinary.capacity())?,
                    detach_vec_payload_bytes::<usize>(self.pending.capacity())?,
                    detach_vec_payload_bytes::<Occurrence>(self.work.capacity())?,
                ]
                .into_iter()
                .try_fold(bindings.retained_vec_bytes, |sum, bytes| {
                    sum.checked_add(bytes)
                })
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                core::mem::swap(&mut traversal.nodes, &mut self.nodes);
                core::mem::swap(&mut traversal.resident_roots, &mut self.resident_roots);
                core::mem::swap(&mut traversal.index, &mut self.index);
                core::mem::swap(&mut traversal.binary_carriers, &mut self.binary_carriers);
                traversal.manifest_lease_count = self.manifest_count;
                return Ok(PersistentLiteralCopyProgress::Ready(self.bindings.take()));
            }
        }
        Ok(PersistentLiteralCopyProgress::Pending)
    }
}

fn literal_step(
    source: RegionSetDetachSource<'_, '_>,
    node: &RegionSetDetachNode,
    origin: usize,
) -> Result<Option<bool>, RegionSetFragmentDetachRejection> {
    let RegionSetDetachSource::Resident(resident) = source else {
        return source.original_literal_step(node, origin);
    };
    let RegionSetDetachCoordinate::Descriptor {
        slot_index,
        slot_generation,
        ..
    } = node.coordinate
    else {
        return Ok(Some(false));
    };
    let (slot, plan, record) = resident
        .record_pointer(slot_index)
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    if slot.generation != slot_generation {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
        return Ok(Some(true));
    }
    if plan.kind == DescriptorRecordKind::ResidentFun {
        let fun = record.fun();
        fun.validate_marker(resident.marker())
            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        return Ok(Some(fun.carrier == FunCarrier::GlobalExport));
    }
    Ok(Some(false))
}

fn reachable_origin(
    source: &LiveB5Source<'_>,
    traversal: &RegionSetDetachTraversal,
    origin: &ResidentLiteralOrigin,
) -> Option<usize> {
    let coordinate = detach_literal_origin_coordinate(source, origin)?;
    let ordinal = *traversal.index.get(&coordinate)?;
    (traversal.nodes[ordinal].selection.resident_word().ok() == Some(origin.word))
        .then_some(ordinal)
}
