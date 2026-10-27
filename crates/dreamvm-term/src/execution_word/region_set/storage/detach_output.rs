//! Retained output preparation for the existing detach transaction.

#![forbid(unsafe_code)]

use super::*;

#[derive(Clone, Copy, Default)]
pub(super) struct RegionSetDetachOutputAccounting {
    pub(super) literal_origin_metadata_requested_bytes: usize,
    pub(super) literal_origin_metadata_requested_allocations: usize,
    pub(super) exported_roots: usize,
    pub(super) copied_objects: usize,
    pub(super) segment_live_words: usize,
    pub(super) manifest_leases: usize,
    pub(super) traversal_work_peak_len: usize,
    pub(super) traversal_work_capacity: usize,
    pub(super) reachable_node_capacity: usize,
    pub(super) reachable_index_capacity: usize,
    pub(super) binary_carrier_index_capacity: usize,
    pub(super) binary_manifest_plan_capacity: usize,
    pub(super) planner_vec_payload_requested_bytes_peak: usize,
}

pub(super) struct RegionSetDetachPreparedPayload {
    pub(super) traversal: RegionSetDetachTraversal,
    pub(super) segments: BuildVec<StructuralFragmentSegment>,
    pub(super) fragment_roots:
        crate::execution_word::structural_fragment::FragmentBox<FragmentRootLocation>,
    pub(super) manifest_entries:
        crate::execution_word::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>,
    pub(super) literal_origins: BuildBox<DetachedModuleLiteralOrigin>,
    /// Stable node ordinals. The committing owner qualifies their current
    /// source slots before atomically pinning the selected carrier cohort.
    pub(super) active_writable_carriers: Box<[usize]>,
    pub(super) accounting: RegionSetDetachOutputAccounting,
}

pub(super) struct RegionSetDetachOutputStep {
    pub(super) work_performed: usize,
    pub(super) result: Result<RegionSetDetachOutputProgress, RegionSetFragmentDetachRejection>,
}

pub(super) enum RegionSetDetachOutputProgress {
    Pending,
    Ready,
}

#[derive(Clone, Copy)]
enum OutputPhase {
    Literals,
    Geometry(usize),
    ReserveOrigins,
    InitializeOrigins,
    SelectOrigins(usize),
    CountOrigins(usize),
    ReserveLiteralOrigins,
    LiteralOrigins(usize),
    ReserveWords,
    Words { node: usize, word: usize },
    ReserveManifests,
    Manifests(usize),
    CountWritable(usize),
    ReserveWritable,
    Writable(usize),
    ReserveRoots,
    Roots(usize),
    Finish,
    Complete,
}

pub(super) struct RegionSetDetachOutputPreparation {
    traversal: Option<RegionSetDetachTraversal>,
    literal_copy: Option<persistent_literal_copy::PersistentLiteralCopyPreparation>,
    literal_bindings: Option<persistent_literal_copy::PersistentLiteralBindings>,
    phase: OutputPhase,
    resume_after_origins: Option<OutputPhase>,
    faults: RegionSetFragmentDetachFaultSelector,
    root_count: usize,
    word_count: usize,
    object_count: usize,
    origin_count: usize,
    literal_selection_peak: usize,
    selected_origins: BuildVec<Option<usize>>,
    single_origin: Option<usize>,
    literal_origins: BuildVec<DetachedModuleLiteralOrigin>,
    words: BuildVec<FragmentStorageWord>,
    starts: BuildVec<FragmentObjectStart>,
    manifest_entries: BuildVec<RegionSetDetachBinaryManifestEntry>,
    active_writable_carriers: Vec<usize>,
    writable_count: usize,
    fragment_roots: BuildVec<FragmentRootLocation>,
    accounting: RegionSetDetachOutputAccounting,
    ready: Option<RegionSetDetachPreparedPayload>,
}

impl RegionSetDetachOutputPreparation {
    pub(super) fn new(
        traversal: RegionSetDetachTraversal,
        root_count: usize,
        faults: RegionSetFragmentDetachFaultSelector,
    ) -> Self {
        let allocator = traversal.nodes.allocator().clone();
        Self {
            literal_copy: Some(
                persistent_literal_copy::PersistentLiteralCopyPreparation::new(
                    &traversal, root_count,
                ),
            ),
            traversal: Some(traversal),
            literal_bindings: None,
            phase: OutputPhase::Literals,
            resume_after_origins: None,
            faults,
            root_count,
            word_count: 0,
            object_count: 0,
            origin_count: 0,
            literal_selection_peak: 0,
            selected_origins: BuildVec::new_in(allocator.clone()),
            single_origin: None,
            literal_origins: BuildVec::new_in(allocator.clone()),
            words: BuildVec::new_in(allocator.clone()),
            starts: BuildVec::new_in(allocator.clone()),
            manifest_entries: BuildVec::new_in(allocator.clone()),
            active_writable_carriers: Vec::new(),
            writable_count: 0,
            fragment_roots: BuildVec::new_in(allocator),
            accounting: RegionSetDetachOutputAccounting::default(),
            ready: None,
        }
    }

    pub(super) fn resident_root_count(&self) -> usize {
        self.traversal.as_ref().map_or(0, |t| t.resident_roots)
            + self.literal_copy.as_ref().map_or(0, |c| c.resident_roots)
    }

    pub(super) fn adjust_resident_roots(&mut self, batch: usize, before: bool, after: bool) {
        let count = match batch {
            0 => {
                &mut self
                    .traversal
                    .as_mut()
                    .expect("traversal batch")
                    .resident_roots
            }
            1 => {
                &mut self
                    .literal_copy
                    .as_mut()
                    .expect("literal batch")
                    .resident_roots
            }
            _ => unreachable!("valid source batch"),
        };
        *count = *count - usize::from(before) + usize::from(after);
    }

    pub(super) fn source_node_batch(&self, batch: usize) -> Option<&[RegionSetDetachNode]> {
        match batch {
            0 => self.traversal.as_ref().map(|traversal| &*traversal.nodes),
            1 => self.literal_copy.as_ref().map(|copy| &*copy.nodes),
            _ => None,
        }
    }

    pub(super) fn source_node_batch_mut(
        &mut self,
        batch: usize,
    ) -> Option<&mut [RegionSetDetachNode]> {
        match batch {
            0 => self
                .traversal
                .as_mut()
                .map(|traversal| &mut *traversal.nodes),
            1 => self.literal_copy.as_mut().map(|copy| &mut *copy.nodes),
            _ => None,
        }
    }

    pub(super) fn source_node_batches_mut(
        &mut self,
    ) -> (
        Option<&mut [RegionSetDetachNode]>,
        Option<&mut [RegionSetDetachNode]>,
    ) {
        let traversal = self
            .traversal
            .as_mut()
            .map(|traversal| &mut *traversal.nodes);
        let literal_copy = self.literal_copy.as_mut().map(|copy| &mut *copy.nodes);
        (traversal, literal_copy)
    }

    pub(super) fn source_index_mut(
        &mut self,
        batch: usize,
    ) -> Option<&mut DetachMap<RegionSetDetachCoordinate, usize>> {
        match batch {
            0 => self
                .traversal
                .as_mut()
                .map(|traversal| &mut traversal.index),
            1 => self.literal_copy.as_mut().map(|copy| &mut copy.index),
            _ => None,
        }
    }

    pub(super) fn source_carrier_index_mut(
        &mut self,
        batch: usize,
    ) -> Option<&mut DetachMap<RegionSetDetachBinaryLeaseKey, usize>> {
        match batch {
            0 => self
                .traversal
                .as_mut()
                .map(|traversal| &mut traversal.binary_carriers),
            1 => self
                .literal_copy
                .as_mut()
                .map(|copy| &mut copy.binary_carriers),
            _ => None,
        }
    }

    pub(super) fn source_changed(&mut self) {
        match self.phase {
            OutputPhase::Literals => {
                if let Some(copy) = &mut self.literal_copy {
                    copy.source_changed();
                }
            }
            OutputPhase::Geometry(_) | OutputPhase::Complete => {}
            OutputPhase::ReserveOrigins
            | OutputPhase::InitializeOrigins
            | OutputPhase::SelectOrigins(_) => {
                self.phase = OutputPhase::ReserveOrigins;
            }
            phase @ (OutputPhase::CountOrigins(_)
            | OutputPhase::ReserveLiteralOrigins
            | OutputPhase::LiteralOrigins(_)) => {
                if self.resume_after_origins.is_none() {
                    self.resume_after_origins = Some(phase);
                }
                self.phase = OutputPhase::ReserveOrigins;
            }
            _ => {}
        }
    }

    pub(super) fn advance(
        &mut self,
        source: RegionSetDetachSource<'_, '_>,
        root_at: impl Fn(usize) -> RegionSetDetachSelection,
        vm: &VmIdentityDomain,
        budget: usize,
    ) -> RegionSetDetachOutputStep {
        let mut work_performed = 0;
        while work_performed < budget {
            work_performed += 1;
            match self.advance_one(source, &root_at, vm) {
                Ok(false) => {}
                Ok(true) => {
                    return RegionSetDetachOutputStep {
                        work_performed,
                        result: Ok(RegionSetDetachOutputProgress::Ready),
                    };
                }
                Err(error) => {
                    return RegionSetDetachOutputStep {
                        work_performed,
                        result: Err(error),
                    };
                }
            }
        }
        RegionSetDetachOutputStep {
            work_performed,
            result: Ok(RegionSetDetachOutputProgress::Pending),
        }
    }

    pub(super) fn take_ready(&mut self) -> RegionSetDetachPreparedPayload {
        self.ready.take().expect("detach output is prepared")
    }

    fn advance_one(
        &mut self,
        source: RegionSetDetachSource<'_, '_>,
        root_at: &impl Fn(usize) -> RegionSetDetachSelection,
        vm: &VmIdentityDomain,
    ) -> Result<bool, RegionSetFragmentDetachRejection> {
        let segment = SegmentId::new(1).expect("one is a valid Fragment segment");
        let traversal = self
            .traversal
            .as_mut()
            .expect("output preparation retains source traversal");
        match self.phase {
            OutputPhase::Literals => {
                match self
                    .literal_copy
                    .as_mut()
                    .expect("literal planning is retained")
                    .advance_one(source, root_at, traversal, self.faults)?
                {
                    persistent_literal_copy::PersistentLiteralCopyProgress::Pending => {}
                    persistent_literal_copy::PersistentLiteralCopyProgress::Ready(bindings) => {
                        self.literal_bindings = bindings;
                        self.literal_copy = None;
                        self.phase = OutputPhase::Geometry(0);
                    }
                }
            }
            OutputPhase::Geometry(index) => {
                if let Some(node) = traversal.nodes.get(index) {
                    self.word_count = self
                        .word_count
                        .checked_add(node.fragment_span)
                        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                    self.object_count = self
                        .object_count
                        .checked_add(1)
                        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                    self.phase = OutputPhase::Geometry(index + 1);
                } else {
                    self.phase = OutputPhase::ReserveOrigins;
                }
            }
            OutputPhase::ReserveOrigins => {
                self.selected_origins.clear();
                self.single_origin = None;
                if !traversal.copy_literals
                    && traversal.nodes.len() > 1
                    && let RegionSetDetachSource::Resident(resident) = source
                    && !resident.literal_origins.is_empty()
                {
                    self.faults.check(
                        RegionSetFragmentDetachFaultPoint::LiteralOriginSelectionAllocation,
                    )?;
                    self.selected_origins
                        .try_reserve_exact(traversal.nodes.len())
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                }
                self.phase = OutputPhase::InitializeOrigins;
            }
            OutputPhase::InitializeOrigins => {
                let enabled = !traversal.copy_literals
                    && traversal.nodes.len() > 1
                    && matches!(source, RegionSetDetachSource::Resident(resident) if !resident.literal_origins.is_empty());
                if enabled && self.selected_origins.len() < traversal.nodes.len() {
                    self.selected_origins.push(None);
                } else {
                    self.phase = OutputPhase::SelectOrigins(0);
                }
            }
            OutputPhase::SelectOrigins(index) => {
                if !traversal.copy_literals
                    && let RegionSetDetachSource::Resident(resident) = source
                    && let Some(origin) = resident.literal_origins.get(index)
                {
                    if let Some(ordinal) = detach_literal_origin_coordinate(resident, origin)
                        .and_then(|coordinate| traversal.index.get(&coordinate))
                        .copied()
                        && traversal.nodes[ordinal].selection.resident_word().ok()
                            == Some(origin.word)
                    {
                        if traversal.nodes.len() == 1 {
                            self.single_origin.get_or_insert(index);
                        } else {
                            self.selected_origins[ordinal].get_or_insert(index);
                        }
                    }
                    self.phase = OutputPhase::SelectOrigins(index + 1);
                } else {
                    self.phase = self
                        .resume_after_origins
                        .take()
                        .unwrap_or(OutputPhase::CountOrigins(0));
                }
            }
            OutputPhase::CountOrigins(index) => {
                if traversal.copy_literals {
                    self.phase = OutputPhase::ReserveLiteralOrigins;
                } else if let Some(node) = traversal.nodes.get(index) {
                    let RegionSetDetachSource::Resident(resident) = source else {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    };
                    let origin = selected_origin(
                        resident,
                        &self.selected_origins,
                        self.single_origin,
                        index,
                    );
                    if detached_literal_origin_candidate(resident, node, origin)?.is_some() {
                        self.origin_count = self
                            .origin_count
                            .checked_add(1)
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                    }
                    self.phase = OutputPhase::CountOrigins(index + 1);
                } else {
                    self.phase = OutputPhase::ReserveLiteralOrigins;
                }
            }
            OutputPhase::ReserveLiteralOrigins => {
                self.literal_origins
                    .try_reserve_exact(self.origin_count)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                self.accounting.literal_origin_metadata_requested_bytes = self
                    .literal_origins
                    .capacity()
                    .checked_mul(size_of::<DetachedModuleLiteralOrigin>())
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                self.accounting
                    .literal_origin_metadata_requested_allocations =
                    usize::from(self.origin_count != 0);
                self.phase = OutputPhase::LiteralOrigins(0);
            }
            OutputPhase::LiteralOrigins(index) => {
                if traversal.copy_literals {
                    self.phase = OutputPhase::ReserveWords;
                } else if let Some(node) = traversal.nodes.get(index) {
                    let RegionSetDetachSource::Resident(resident) = source else {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    };
                    let origin = selected_origin(
                        resident,
                        &self.selected_origins,
                        self.single_origin,
                        index,
                    );
                    if let Some((origin, source_root)) =
                        detached_literal_origin_candidate(resident, node, origin)?
                    {
                        if !origin.belongs_to_vm(vm) {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        }
                        self.literal_origins.push(DetachedModuleLiteralOrigin {
                            detached_root: FragmentRootLocation::from_region_set_detach(
                                if node.shape == FragmentObjectShape::Cons {
                                    FragmentRootShape::Cons
                                } else {
                                    FragmentRootShape::Boxed
                                },
                                segment,
                                node.offset,
                            ),
                            origin,
                            source_root,
                        });
                    }
                    self.phase = OutputPhase::LiteralOrigins(index + 1);
                } else {
                    self.phase = OutputPhase::ReserveWords;
                }
            }
            OutputPhase::ReserveWords => {
                self.literal_selection_peak =
                    detach_vec_payload_bytes::<RegionSetDetachNode>(traversal.nodes.capacity())?
                        .checked_add(detach_vec_payload_bytes::<Option<usize>>(
                            self.selected_origins.capacity(),
                        )?)
                        .and_then(|bytes| {
                            bytes.checked_add(
                                self.accounting.literal_origin_metadata_requested_bytes,
                            )
                        })
                        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                self.selected_origins = BuildVec::new_in(traversal.nodes.allocator().clone());
                self.single_origin = None;
                self.faults
                    .check(RegionSetFragmentDetachFaultPoint::WordBackingAllocation)?;
                self.words
                    .try_reserve_exact(self.word_count)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                self.faults
                    .check(RegionSetFragmentDetachFaultPoint::ObjectLedgerAllocation)?;
                self.starts
                    .try_reserve_exact(self.object_count)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                self.phase = OutputPhase::Words { node: 0, word: 0 };
            }
            OutputPhase::Words {
                node: ordinal,
                word,
            } => {
                if let Some(node) = traversal.nodes.get(ordinal) {
                    if word == 0 {
                        if node.offset.get() != self.words.len() as u64 {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        }
                        self.starts
                            .push(if source.is_private_map_allocation(node)? {
                                FragmentObjectStart::private_map_from_region_set_detach(
                                    node.offset,
                                    node.shape,
                                )
                            } else {
                                FragmentObjectStart::from_region_set_detach(node.offset, node.shape)
                            });
                    }
                    if word < node.fragment_span {
                        self.words.push(detached_node_word(
                            source,
                            &traversal.nodes,
                            &traversal.index,
                            self.literal_bindings.as_ref(),
                            traversal.copy_literals,
                            segment,
                            ordinal,
                            word,
                        )?);
                        self.phase = OutputPhase::Words {
                            node: ordinal,
                            word: word + 1,
                        };
                    } else {
                        self.phase = OutputPhase::Words {
                            node: ordinal + 1,
                            word: 0,
                        };
                    }
                } else {
                    if self.words.len() != self.word_count || self.starts.len() != self.object_count
                    {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                    self.phase = OutputPhase::ReserveManifests;
                }
            }
            OutputPhase::ReserveManifests => {
                if traversal.manifest_lease_count != 0 {
                    self.faults
                        .check(RegionSetFragmentDetachFaultPoint::ManifestPlanAllocation)?;
                    self.manifest_entries
                        .try_reserve_exact(traversal.manifest_lease_count)
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                }
                self.phase = OutputPhase::Manifests(0);
            }
            OutputPhase::Manifests(index) => {
                if let Some(node) = traversal.nodes.get(index) {
                    if let Some((id, entry)) = detached_node_manifest(
                        source,
                        traversal,
                        self.literal_bindings.as_ref(),
                        index,
                        node,
                        segment,
                    )? {
                        if usize::try_from(id.get()).ok() != Some(self.manifest_entries.len() + 1) {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        }
                        self.manifest_entries.push(entry);
                        self.faults.check(
                            RegionSetFragmentDetachFaultPoint::AfterManifestOwnerClone(
                                self.manifest_entries.len(),
                            ),
                        )?;
                    }
                    self.phase = OutputPhase::Manifests(index + 1);
                } else {
                    if self.manifest_entries.len() != traversal.manifest_lease_count {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                    self.phase = OutputPhase::CountWritable(0);
                }
            }
            OutputPhase::CountWritable(index) => {
                if index < traversal.nodes.len() {
                    self.writable_count +=
                        usize::from(detached_writable_carrier(source, traversal, index)?);
                    self.phase = OutputPhase::CountWritable(index + 1);
                } else {
                    self.phase = OutputPhase::ReserveWritable;
                }
            }
            OutputPhase::ReserveWritable => {
                if self.writable_count != 0 {
                    self.faults
                        .check(RegionSetFragmentDetachFaultPoint::ManifestPlanAllocation)?;
                    self.active_writable_carriers
                        .try_reserve_exact(self.writable_count)
                        .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                }
                self.phase = OutputPhase::Writable(0);
            }
            OutputPhase::Writable(index) => {
                if index < traversal.nodes.len() {
                    if detached_writable_carrier(source, traversal, index)? {
                        self.active_writable_carriers.push(index);
                    }
                    self.phase = OutputPhase::Writable(index + 1);
                } else {
                    if self.active_writable_carriers.len() != self.writable_count {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                    self.phase = OutputPhase::ReserveRoots;
                }
            }
            OutputPhase::ReserveRoots => {
                self.faults
                    .check(RegionSetFragmentDetachFaultPoint::RootBackingAllocation)?;
                self.fragment_roots
                    .try_reserve_exact(self.root_count)
                    .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
                self.phase = OutputPhase::Roots(0);
            }
            OutputPhase::Roots(index) => {
                if index < self.root_count {
                    let root = root_at(index);
                    if let RegionSetDetachSelection::Resident(word) = root
                        && matches!(
                            word.decode().map_err(|error| {
                                RegionSetFragmentDetachRejection::Word(error.into())
                            })?,
                            DecodedExecutionWord::NonValue
                        )
                    {
                        return Err(RegionSetFragmentDetachRejection::Word(
                            FragmentStorageWordError::InternalNonValueForbidden,
                        ));
                    }
                    let coordinate = source
                        .coordinate(root, RelocationWordLocation::Root(index))?
                        .ok_or(RegionSetFragmentDetachRejection::UnsupportedFamily(
                            TermFamily::Immediate,
                        ))?;
                    let ordinal = match &self.literal_bindings {
                        Some(bindings) => bindings.root(index),
                        None => *traversal
                            .index
                            .get(&coordinate)
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?,
                    };
                    let node = traversal
                        .nodes
                        .get(ordinal)
                        .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                    self.fragment_roots
                        .push(FragmentRootLocation::from_region_set_detach(
                            if node.shape == FragmentObjectShape::Cons {
                                FragmentRootShape::Cons
                            } else {
                                FragmentRootShape::Boxed
                            },
                            segment,
                            node.offset,
                        ));
                    self.phase = OutputPhase::Roots(index + 1);
                } else {
                    self.phase = OutputPhase::Finish;
                }
            }
            OutputPhase::Finish => {
                self.finish_output()?;
                return Ok(true);
            }
            OutputPhase::Complete => unreachable!("completed output is moved out"),
        }
        Ok(false)
    }

    fn finish_output(&mut self) -> Result<(), RegionSetFragmentDetachRejection> {
        let traversal = self.traversal.as_ref().expect("output retains traversal");
        let allocator = traversal.nodes.allocator().clone();
        if self.literal_origins.len() != self.origin_count
            || self.literal_origins.capacity() != self.origin_count
            || self.manifest_entries.len() != traversal.manifest_lease_count
            || self.manifest_entries.capacity() != traversal.manifest_lease_count
            || self.active_writable_carriers.len() != self.writable_count
            || self.active_writable_carriers.capacity() != self.writable_count
            || self.fragment_roots.len() != self.root_count
            || self.fragment_roots.capacity() != self.root_count
        {
            return Err(RegionSetFragmentDetachRejection::AllocationFailure);
        }
        let mut segments = BuildVec::new_in(allocator.clone());
        self.faults
            .check(RegionSetFragmentDetachFaultPoint::SegmentBackingAllocation)?;
        segments
            .try_reserve_exact(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        let discovery_peak = detach_vec_payload_bytes::<(
            RegionSetDetachSelection,
            RelocationWordLocation,
            Option<usize>,
        )>(traversal.work_capacity)?
        .checked_add(detach_vec_payload_bytes::<RegionSetDetachNode>(
            traversal.nodes.capacity(),
        )?)
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
        let writer_peak = [
            detach_vec_payload_bytes::<RegionSetDetachNode>(traversal.nodes.capacity())?,
            detach_vec_payload_bytes::<FragmentStorageWord>(self.words.capacity())?,
            detach_vec_payload_bytes::<FragmentObjectStart>(self.starts.capacity())?,
            detach_vec_payload_bytes::<FragmentRootLocation>(self.fragment_roots.capacity())?,
            detach_vec_payload_bytes::<StructuralFragmentSegment>(segments.capacity())?,
            detach_vec_payload_bytes::<RegionSetDetachBinaryManifestEntry>(
                self.manifest_entries.capacity(),
            )?,
            detach_vec_payload_bytes::<usize>(self.active_writable_carriers.capacity())?,
        ]
        .into_iter()
        .try_fold(0usize, |sum, bytes| sum.checked_add(bytes))
        .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
        let peak = writer_peak
            .max(discovery_peak)
            .checked_add(self.accounting.literal_origin_metadata_requested_bytes)
            .ok_or(RegionSetFragmentDetachRejection::Capacity)?
            .max(self.literal_selection_peak);
        self.accounting.planner_vec_payload_requested_bytes_peak = match &self.literal_bindings {
            Some(bindings) => bindings
                .requested_peak(peak)
                .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
            None => peak,
        };
        self.accounting.exported_roots = self.root_count;
        self.accounting.copied_objects = self.object_count;
        self.accounting.segment_live_words = self.word_count;
        self.accounting.manifest_leases = traversal.manifest_lease_count;
        self.accounting.traversal_work_peak_len = traversal.work_peak_len;
        self.accounting.traversal_work_capacity = traversal.work_capacity;
        self.accounting.reachable_node_capacity = traversal.nodes.capacity();
        self.accounting.reachable_index_capacity = traversal.index.capacity();
        self.accounting.binary_carrier_index_capacity = traversal.binary_carriers.capacity();
        self.accounting.binary_manifest_plan_capacity = self.manifest_entries.capacity();
        let published_words = WordCount::new(
            u64::try_from(self.word_count)
                .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
        )
        .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?;
        let words = core::mem::replace(&mut self.words, BuildVec::new_in(allocator.clone()));
        let starts = core::mem::replace(&mut self.starts, BuildVec::new_in(allocator.clone()));
        segments.push(StructuralFragmentSegment::from_region_set_detach(
            SegmentId::new(1).expect("one is a valid Fragment segment"),
            published_words,
            words,
            starts,
        ));
        let fragment_roots = core::mem::replace(
            &mut self.fragment_roots,
            BuildVec::new_in(allocator.clone()),
        );
        let manifest_entries = core::mem::replace(
            &mut self.manifest_entries,
            BuildVec::new_in(allocator.clone()),
        );
        let literal_origins =
            core::mem::replace(&mut self.literal_origins, BuildVec::new_in(allocator));
        let carriers = core::mem::take(&mut self.active_writable_carriers);
        self.ready = Some(RegionSetDetachPreparedPayload {
            traversal: self
                .traversal
                .take()
                .expect("prepared output retains source traversal"),
            segments,
            fragment_roots: fragment_roots.into_boxed_slice().into(),
            manifest_entries: manifest_entries.into_boxed_slice().into(),
            literal_origins: literal_origins.into_boxed_slice(),
            active_writable_carriers: carriers.into_boxed_slice(),
            accounting: core::mem::take(&mut self.accounting),
        });
        self.phase = OutputPhase::Complete;
        Ok(())
    }
}

fn selected_origin<'a>(
    source: &'a LiveB5Source<'_>,
    selected: &[Option<usize>],
    single: Option<usize>,
    ordinal: usize,
) -> Option<&'a ResidentLiteralOrigin> {
    source.literal_origins.get(if selected.is_empty() {
        single?
    } else {
        selected[ordinal]?
    })
}

fn detached_writable_carrier(
    source: RegionSetDetachSource<'_, '_>,
    traversal: &RegionSetDetachTraversal,
    ordinal: usize,
) -> Result<bool, RegionSetFragmentDetachRejection> {
    let Some(RegionSetDetachBinaryMode::Carrier { key, .. }) = traversal.nodes[ordinal].binary
    else {
        return Ok(false);
    };
    if traversal.binary_carriers.get(&key).copied() != Some(ordinal) {
        return Ok(false);
    }
    let RegionSetDetachBinaryLeaseKey::Resident {
        slot_index,
        slot_generation,
        word_offset,
    } = key
    else {
        return Ok(false);
    };
    let RegionSetDetachSource::Resident(source) = source else {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    };
    let (slot, plan, record) = source
        .record_pointer(slot_index)
        .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
    if slot.generation != slot_generation
        || plan.kind != DescriptorRecordKind::ResidentBinaryLease
        || word_offset != 0
    {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    Ok(record.binary_lease().writable_active)
}

#[allow(
    clippy::too_many_arguments,
    reason = "one output word uses the existing source, occurrence memo and destination"
)]
fn detached_node_word(
    source: RegionSetDetachSource<'_, '_>,
    nodes: &[RegionSetDetachNode],
    index: &DetachMap<RegionSetDetachCoordinate, usize>,
    bindings: Option<&persistent_literal_copy::PersistentLiteralBindings>,
    copy_literals: bool,
    segment: SegmentId,
    ordinal: usize,
    word: usize,
) -> Result<FragmentStorageWord, RegionSetFragmentDetachRejection> {
    let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
    let node = nodes.get(ordinal).ok_or_else(invalid)?;
    let prefix = node
        .fragment_span
        .checked_sub(node.field_count)
        .ok_or_else(invalid)?;
    if word >= node.fragment_span {
        return Err(invalid());
    }
    if word >= prefix {
        let field = word - prefix;
        let (selection, location) = source.field(node, field)?;
        return detach::encode_detached_selection_with_occurrence(
            source,
            nodes,
            index,
            segment,
            selection,
            location,
            bindings.and_then(|bindings| bindings.child(ordinal, field)),
        );
    }
    if matches!(
        node.selection,
        RegionSetDetachSelection::Fragment { .. } | RegionSetDetachSelection::OriginalMap { .. }
    ) {
        return source.original_prefix_word(nodes, copy_literals, segment, ordinal, word);
    }
    let RegionSetDetachSource::Resident(resident) = source else {
        return Err(invalid());
    };
    if let Some(kind) = resident_detach_map_kind(resident, node)? {
        return detached_map_prefix_word(kind, node, word);
    }
    if let RegionSetDetachCoordinate::Descriptor {
        slot_index,
        slot_generation,
        ..
    } = node.coordinate
    {
        let (slot, plan, record) = resident.record_pointer(slot_index).map_err(|_| invalid())?;
        if slot.generation != slot_generation {
            return Err(invalid());
        }
        if plan.kind == DescriptorRecordKind::ResidentLiteralArea {
            let RegionSetDetachSelection::Resident(selected) = node.selection else {
                return Err(invalid());
            };
            let DecodedExecutionWord::External(reference) =
                selected.decode().map_err(|_| invalid())?
            else {
                return Err(invalid());
            };
            let view =
                LiteralAreaObjectView::at(resident, reference, RelocationWordLocation::Root(0))
                    .map_err(|_| invalid())?;
            if view.shape() != node.shape || view.physical_words() != node.fragment_span {
                return Err(invalid());
            }
            if matches!(
                node.shape,
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
            ) {
                let root = view.root();
                let owner = view.area().select_internal_root(root).ok_or_else(invalid)?;
                let projection = owner
                    .joined_binary_projection(root)
                    .map_err(|_| invalid())?;
                let key = match &projection {
                    crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection::Inline { .. } => None,
                    crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection::Leased { carrier, .. } =>
                        Some(RegionSetDetachBinaryLeaseKey::Fragment { identity: owner.fragment_identity_for_literal_reuse(), object: *carrier }),
                };
                return detach_source::binary_projection_word(
                    projection,
                    key,
                    node.binary,
                    nodes,
                    segment,
                    word,
                );
            }
            if node.shape == FragmentObjectShape::Fun && word == 1 {
                let root = view.root();
                let owner = view.area().select_internal_root(root).ok_or_else(invalid)?;
                let (backing, projected) = owner.projection().map_err(|_| invalid())?;
                if projected != root {
                    return Err(invalid());
                }
                let fun = backing.fun_projection(root).map_err(|_| invalid())?;
                if fun.env.len() != node.field_count {
                    return Err(invalid());
                }
                return Ok(FragmentStorageWord::from_region_set_scalar(
                    if copy_literals {
                        fun.carrier.literal_copy()
                    } else {
                        fun.carrier
                    }
                    .fragment_tag(),
                ));
            }
            if node.field_count == 0
                && word + 1 == node.fragment_span
                && let Some(mode) = node.manifest
            {
                return Ok(FragmentStorageWord::from_region_set_scalar(u64::from(
                    mode.id().get(),
                )));
            }
            return view.words().get(word).copied().ok_or_else(invalid);
        }
        let scalar = FragmentStorageWord::from_region_set_scalar;
        let header = |kind, payload: usize| {
            FragmentStorageWord::from_region_set_header(
                kind,
                u64::try_from(payload).map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
            )
            .map_err(RegionSetFragmentDetachRejection::Word)
        };
        return match (node.shape, plan.kind) {
            (FragmentObjectShape::Float, DescriptorRecordKind::ResidentFloat) => {
                let descriptor = record.float();
                descriptor.validate().map_err(|_| invalid())?;
                match word {
                    0 => header(ObjectKind::Float, 1),
                    1 => Ok(scalar(descriptor.bits)),
                    _ => Err(invalid()),
                }
            }
            (FragmentObjectShape::BigInt, DescriptorRecordKind::ResidentBigInt) => {
                let descriptor = record.big_int();
                descriptor.validate().map_err(|_| invalid())?;
                match word {
                    0 => header(
                        ObjectKind::BigInt,
                        descriptor
                            .limbs
                            .len()
                            .checked_add(1)
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                    ),
                    1 => Ok(scalar(match descriptor.sign {
                        ResidentBigIntSign::Positive => FragmentBigIntSign::Positive,
                        ResidentBigIntSign::Negative => FragmentBigIntSign::Negative,
                    } as u64)),
                    _ => descriptor
                        .limbs
                        .get(word - 2)
                        .copied()
                        .map(scalar)
                        .ok_or_else(invalid),
                }
            }
            (FragmentObjectShape::Ref, DescriptorRecordKind::ResidentRef) => {
                let descriptor = record.reference();
                match node.manifest {
                    Some(RegionSetDetachManifestMode::ExternalRef { manifest_id }) => {
                        external_identity_word(ObjectKind::Ref, manifest_id, word)
                    }
                    None => match word {
                        0 => header(ObjectKind::Ref, descriptor.identity.ids().len()),
                        _ => descriptor
                            .identity
                            .ids()
                            .get(word - 1)
                            .copied()
                            .map(|id| scalar(u64::from(id)))
                            .ok_or_else(invalid),
                    },
                    _ => Err(invalid()),
                }
            }
            (FragmentObjectShape::Port, DescriptorRecordKind::ResidentPort) => {
                let descriptor = record.port();
                match node.manifest {
                    Some(RegionSetDetachManifestMode::ExternalPort { manifest_id }) => {
                        external_identity_word(ObjectKind::Port, manifest_id, word)
                    }
                    None => match word {
                        0 => header(ObjectKind::Port, 1),
                        1 => Ok(scalar(descriptor.identity.id())),
                        _ => Err(invalid()),
                    },
                    _ => Err(invalid()),
                }
            }
            (FragmentObjectShape::Pid, DescriptorRecordKind::ResidentPid) => {
                let descriptor = record.pid();
                match node.manifest {
                    Some(RegionSetDetachManifestMode::ExternalPid { manifest_id }) => {
                        external_identity_word(ObjectKind::Pid, manifest_id, word)
                    }
                    None => match word {
                        0 => header(ObjectKind::Pid, 2),
                        1 => Ok(scalar(u64::from(descriptor.identity.id()))),
                        2 => Ok(scalar(u64::from(descriptor.identity.serial()))),
                        _ => Err(invalid()),
                    },
                    _ => Err(invalid()),
                }
            }
            (FragmentObjectShape::Fun, DescriptorRecordKind::ResidentFun) => {
                let descriptor = record.fun();
                descriptor
                    .validate_marker(resident.marker())
                    .map_err(|_| invalid())?;
                if descriptor.children.len() != node.field_count {
                    return Err(invalid());
                }
                match word {
                    0 => header(
                        ObjectKind::Fun,
                        descriptor
                            .children
                            .len()
                            .checked_add(FRAGMENT_FUN_METADATA_WORDS)
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                    ),
                    1 => Ok(scalar(
                        if copy_literals {
                            descriptor.carrier.literal_copy()
                        } else {
                            descriptor.carrier
                        }
                        .fragment_tag(),
                    )),
                    2 | 3 => FragmentStorageWord::from_region_set_immediate(
                        ExecutionWord::atom(if word == 2 {
                            descriptor.module.index()
                        } else {
                            descriptor.function.index()
                        })
                        .map_err(|error| RegionSetFragmentDetachRejection::Word(error.into()))?,
                    )
                    .map_err(RegionSetFragmentDetachRejection::Word),
                    4 => Ok(scalar(u64::from(descriptor.arity))),
                    5 => Ok(scalar(u64::from(descriptor.fun_label))),
                    6 => Ok(scalar(u64::from(descriptor.index))),
                    7 => Ok(scalar(u64::from(descriptor.old_index as u32))),
                    8 => Ok(scalar(u64::from(descriptor.old_uniq))),
                    9 => Ok(scalar(u64::from(descriptor.new_uniq.is_some()))),
                    10 | 11 => {
                        let mut bytes = [0u8; 8];
                        if let Some(unique) = descriptor.new_uniq {
                            let first = (word - 10) * 8;
                            bytes.copy_from_slice(&unique[first..first + 8]);
                        }
                        Ok(scalar(u64::from_le_bytes(bytes)))
                    }
                    12 => Ok(scalar(u64::from(descriptor.creator.is_some()))),
                    13 => Ok(scalar(
                        descriptor
                            .creator
                            .as_ref()
                            .map_or(0, |creator| u64::from(creator.id())),
                    )),
                    14 => Ok(scalar(
                        descriptor
                            .creator
                            .as_ref()
                            .map_or(0, |creator| u64::from(creator.serial())),
                    )),
                    _ => Err(invalid()),
                }
            }
            (FragmentObjectShape::NativeRecord, DescriptorRecordKind::ResidentNativeRecord) => {
                let descriptor = record.native_record();
                descriptor.validate().map_err(|_| invalid())?;
                if descriptor.children.len() != node.field_count || word != 0 {
                    return Err(invalid());
                }
                header(ObjectKind::NativeRecord, descriptor.children.len())
            }
            (FragmentObjectShape::Resource, DescriptorRecordKind::ResidentResource) => {
                let Some(RegionSetDetachManifestMode::Resource { manifest_id }) = node.manifest
                else {
                    return Err(invalid());
                };
                match word {
                    0 => header(ObjectKind::Resource, 1),
                    1 => Ok(scalar(u64::from(manifest_id.get()))),
                    _ => Err(invalid()),
                }
            }
            (FragmentObjectShape::MagicRef, DescriptorRecordKind::ResidentMagicRef) => {
                let Some(RegionSetDetachManifestMode::Magic { manifest_id }) = node.manifest else {
                    return Err(invalid());
                };
                match word {
                    0 => header(ObjectKind::MagicRef, 1),
                    1 => Ok(scalar(u64::from(manifest_id.get()))),
                    _ => Err(invalid()),
                }
            }
            _ => Err(invalid()),
        };
    }
    if node.shape == FragmentObjectShape::Tuple {
        return FragmentStorageWord::from_region_set_header(
            ObjectKind::Tuple,
            u64::try_from(node.field_count)
                .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
        )
        .map_err(RegionSetFragmentDetachRejection::Word);
    }
    if matches!(
        node.shape,
        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
    ) {
        return direct_binary_word(resident, node, nodes, segment, word);
    }
    Err(invalid())
}

fn external_identity_word(
    kind: ObjectKind,
    id: NonZeroU32,
    word: usize,
) -> Result<FragmentStorageWord, RegionSetFragmentDetachRejection> {
    match word {
        0 => FragmentStorageWord::from_region_set_header(kind, 2)
            .map_err(RegionSetFragmentDetachRejection::Word),
        1 => Ok(FragmentStorageWord::from_region_set_scalar(
            FRAGMENT_EXTERNAL_IDENTITY_MARKER,
        )),
        2 => Ok(FragmentStorageWord::from_region_set_scalar(u64::from(
            id.get(),
        ))),
        _ => Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
    }
}

fn detached_map_prefix_word(
    kind: DirectMapAllocationKind,
    node: &RegionSetDetachNode,
    word: usize,
) -> Result<FragmentStorageWord, RegionSetFragmentDetachRejection> {
    let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
    let (kind, payload, first, second, fields) = match kind {
        DirectMapAllocationKind::FlatMap { pair_count } => (
            ObjectKind::FlatMap,
            pair_count.checked_add(2),
            Some(pair_count as u64),
            None,
            pair_count.checked_add(1),
        ),
        DirectMapAllocationKind::HamtHead { bitmap, map_size } => (
            ObjectKind::HamtMap,
            (bitmap.count_ones() as usize).checked_add(2),
            Some(u64::from(bitmap)),
            Some(map_size as u64),
            Some(bitmap.count_ones() as usize),
        ),
        DirectMapAllocationKind::Bitmap { bitmap } => (
            ObjectKind::HamtMap,
            (bitmap.count_ones() as usize).checked_add(1),
            Some(u64::from(bitmap)),
            None,
            Some(bitmap.count_ones() as usize),
        ),
        DirectMapAllocationKind::Collision { entry_count } => (
            ObjectKind::Tuple,
            Some(entry_count),
            None,
            None,
            Some(entry_count),
        ),
        DirectMapAllocationKind::Leaf => return Err(invalid()),
    };
    if fields != Some(node.field_count) {
        return Err(invalid());
    }
    match word {
        0 => FragmentStorageWord::from_region_set_header(
            kind,
            u64::try_from(payload.ok_or(RegionSetFragmentDetachRejection::Capacity)?)
                .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
        )
        .map_err(RegionSetFragmentDetachRejection::Word),
        1 => first
            .map(FragmentStorageWord::from_region_set_scalar)
            .ok_or_else(invalid),
        2 => second
            .map(FragmentStorageWord::from_region_set_scalar)
            .ok_or_else(invalid),
        _ => Err(invalid()),
    }
}

fn direct_binary_word(
    source: &LiveB5Source<'_>,
    node: &RegionSetDetachNode,
    nodes: &[RegionSetDetachNode],
    segment: SegmentId,
    word: usize,
) -> Result<FragmentStorageWord, RegionSetFragmentDetachRejection> {
    let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
    let (space, start) = node.direct_coordinate()?;
    let kind = if node.shape == FragmentObjectShape::Binary {
        ObjectKind::Binary
    } else {
        ObjectKind::BitBinary
    };
    let header = match source
        .word(space, start)
        .map_err(|_| invalid())?
        .decode_control()
        .map_err(|_| invalid())?
    {
        ObjectStorageControl::Header(header) if header.kind() == kind => header,
        _ => return Err(invalid()),
    };
    let window = source
        .validate_binary_window(space, start, header)
        .map_err(|_| invalid())?;
    let scalar = FragmentStorageWord::from_region_set_scalar;
    match node.binary {
        Some(RegionSetDetachBinaryMode::Inline) if window.lease.is_none() => {
            if word == 0 {
                FragmentStorageWord::from_region_set_header(
                    kind,
                    u64::try_from(node.source_span - 1)
                        .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?,
                )
                .map_err(RegionSetFragmentDetachRejection::Word)
            } else {
                source
                    .word(
                        space,
                        start
                            .checked_add(word)
                            .ok_or(RegionSetFragmentDetachRejection::Capacity)?,
                    )
                    .map(|word| scalar(word.raw()))
                    .map_err(|_| invalid())
            }
        }
        Some(mode) => {
            let (key, carrier) = match mode {
                RegionSetDetachBinaryMode::Carrier { key, manifest_id } => {
                    (key, scalar(u64::from(manifest_id.get())))
                }
                RegionSetDetachBinaryMode::Alias {
                    key,
                    carrier_ordinal,
                } => {
                    let carrier = nodes.get(carrier_ordinal).ok_or_else(invalid)?;
                    if !matches!(carrier.binary, Some(RegionSetDetachBinaryMode::Carrier { key: other, .. }) if other == key)
                    {
                        return Err(invalid());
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
                _ => return Err(invalid()),
            };
            let bit_start = validate_detach_binary_lease_key(window, key)?;
            match word {
                0 => FragmentStorageWord::from_region_set_header(kind, 4)
                    .map_err(RegionSetFragmentDetachRejection::Word),
                1 => Ok(scalar(
                    if matches!(mode, RegionSetDetachBinaryMode::Carrier { .. }) {
                        BINARY_WINDOW_LEASED
                    } else {
                        BINARY_WINDOW_ALIAS
                    },
                )),
                2 => Ok(scalar(window.bit_len)),
                3 => Ok(scalar(bit_start)),
                4 => Ok(carrier),
                _ => Err(invalid()),
            }
        }
        _ => Err(invalid()),
    }
}

fn detached_node_manifest(
    source_view: RegionSetDetachSource<'_, '_>,
    traversal: &RegionSetDetachTraversal,
    literal_bindings: Option<&persistent_literal_copy::PersistentLiteralBindings>,
    node_ordinal: usize,
    node: &RegionSetDetachNode,
    segment: SegmentId,
) -> Result<
    Option<(NonZeroU32, RegionSetDetachBinaryManifestEntry)>,
    RegionSetFragmentDetachRejection,
> {
    let binary_carriers = &traversal.binary_carriers;
    let resident = match source_view {
        RegionSetDetachSource::Resident(source) => Some(source),
        RegionSetDetachSource::Original(_) => None,
    };
    let entry = if matches!(
        node.selection,
        RegionSetDetachSelection::Fragment { .. } | RegionSetDetachSelection::OriginalMap { .. }
    ) {
        let Some(entry) = source_view.original_manifest(node, segment)? else {
            return Ok(None);
        };
        entry
    } else {
        let source = resident.ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
        match (node.binary, node.manifest) {
            (Some(RegionSetDetachBinaryMode::Carrier { key, manifest_id }), None) => {
                if !literal_bindings
                    .as_ref()
                    .is_some_and(|bindings| bindings.is_literal(node_ordinal))
                    && binary_carriers.get(&key).copied() != Some(node_ordinal)
                {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                let owner = match key {
                    RegionSetDetachBinaryLeaseKey::Resident {
                        slot_index,
                        slot_generation,
                        word_offset: 0,
                    } => {
                        let (slot, plan, record) = source
                            .record_pointer(slot_index)
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        if slot.generation != slot_generation
                            || plan.kind != DescriptorRecordKind::ResidentBinaryLease
                        {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        }
                        let descriptor = record.binary_lease();
                        descriptor
                            .validate()
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        descriptor
                            .owner
                            .clone_pinned_exact()
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                    }
                    RegionSetDetachBinaryLeaseKey::Fragment { identity, object } => {
                        let RegionSetDetachSelection::Resident(word) = node.selection else {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        };
                        let DecodedExecutionWord::External(reference) = word
                            .decode()
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                        else {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        };
                        let (_, area) = source
                            .literal_area_binding(reference, RelocationWordLocation::Root(0))
                            .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        let root = area
                            .resolve_external_root(reference)
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        let original = area
                            .select_internal_root(root)
                            .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                        if original.fragment_identity_for_literal_reuse() != identity {
                            return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                        }
                        match original.joined_binary_projection(root).map_err(|_| {
                            RegionSetFragmentDetachRejection::OwnerStorageInvariant
                        })? {
                            crate::execution_word::fragment_lifecycle::JoinedFragmentBinaryProjection::Leased {
                                carrier,
                                owner,
                                ..
                            } if carrier == object => owner.clone_pinned_exact().map_err(|_| {
                                RegionSetFragmentDetachRejection::OwnerStorageInvariant
                            })?,
                            _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                        }
                    }
                    _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
                };
                let lease_word_offset = node
                    .offset
                    .get()
                    .checked_add(4)
                    .and_then(|offset| WordOffset::new(offset).ok())
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                (
                    manifest_id,
                    RegionSetDetachBinaryManifestEntry::new(owner, segment, lease_word_offset),
                )
            }
            (None, Some(mode)) => {
                let RegionSetDetachCoordinate::Descriptor {
                    slot_index,
                    slot_generation,
                    ..
                } = node.coordinate
                else {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                };
                let (slot, plan, record) = source
                    .record_pointer(slot_index)
                    .map_err(|_| RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
                if slot.generation != slot_generation {
                    return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                }
                let lease_field = match mode {
                    RegionSetDetachManifestMode::ExternalRef { .. }
                    | RegionSetDetachManifestMode::ExternalPort { .. }
                    | RegionSetDetachManifestMode::ExternalPid { .. } => 2,
                    RegionSetDetachManifestMode::Resource { .. }
                    | RegionSetDetachManifestMode::Magic { .. } => 1,
                    RegionSetDetachManifestMode::PersistentMap { .. } => 2,
                };
                let lease_word_offset = node
                    .offset
                    .get()
                    .checked_add(lease_field)
                    .and_then(|offset| WordOffset::new(offset).ok())
                    .ok_or(RegionSetFragmentDetachRejection::Capacity)?;
                let entry = match (mode, plan.kind) {
                    (
                        RegionSetDetachManifestMode::ExternalRef { .. }
                        | RegionSetDetachManifestMode::ExternalPort { .. }
                        | RegionSetDetachManifestMode::ExternalPid { .. }
                        | RegionSetDetachManifestMode::Resource { .. }
                        | RegionSetDetachManifestMode::Magic { .. },
                        DescriptorRecordKind::ResidentLiteralArea,
                    ) => source_view.literal_area_manifest(node, segment, lease_word_offset)?,
                    (
                        RegionSetDetachManifestMode::ExternalRef { .. },
                        DescriptorRecordKind::ResidentRef,
                    ) => {
                        // SAFETY: the exact checked kind selects one Ref.
                        let descriptor = record.reference();
                        RegionSetDetachBinaryManifestEntry::external_ref(
                            descriptor.identity.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|owner| {
                            drop(owner);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    (
                        RegionSetDetachManifestMode::ExternalPort { .. },
                        DescriptorRecordKind::ResidentPort,
                    ) => {
                        // SAFETY: the exact checked kind selects one Port.
                        let descriptor = record.port();
                        RegionSetDetachBinaryManifestEntry::external_port(
                            descriptor.identity.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|owner| {
                            drop(owner);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    (
                        RegionSetDetachManifestMode::ExternalPid { .. },
                        DescriptorRecordKind::ResidentPid,
                    ) => {
                        // SAFETY: the exact checked kind selects one Pid.
                        let descriptor = record.pid();
                        RegionSetDetachBinaryManifestEntry::external_pid(
                            descriptor.identity.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|owner| {
                            drop(owner);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    (
                        RegionSetDetachManifestMode::Resource { .. },
                        DescriptorRecordKind::ResidentResource,
                    ) => {
                        // SAFETY: the exact checked kind selects one Resource.
                        let descriptor = record.resource();
                        RegionSetDetachBinaryManifestEntry::resource(
                            descriptor.resource.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|owner| {
                            drop(owner);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    (
                        RegionSetDetachManifestMode::Magic { .. },
                        DescriptorRecordKind::ResidentMagicRef,
                    ) => {
                        // SAFETY: the exact checked kind selects one MagicRef.
                        let descriptor = record.magic_ref();
                        RegionSetDetachBinaryManifestEntry::magic(
                            descriptor.identity.clone(),
                            descriptor.payload.clone(),
                            segment,
                            lease_word_offset,
                        )
                        .map_err(|parts| {
                            drop(parts);
                            RegionSetFragmentDetachRejection::AllocationFailure
                        })?
                    }
                    _ => {
                        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
                    }
                };
                (mode.id(), entry)
            }
            (None, None)
            | (
                Some(RegionSetDetachBinaryMode::Inline | RegionSetDetachBinaryMode::Alias { .. }),
                None,
            ) => return Ok(None),
            _ => return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant),
        }
    };
    Ok(Some(entry))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_preparation_bounds_wide_fields_and_limbs_before_sealing() {
        const WIDTH: usize = 257;
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut words = vec![ObjectStorageWord::execution(ExecutionWord::nil()); WIDTH + 1];
        words[0] = ObjectStorageWord::header(ObjectKind::Tuple, WIDTH as u64).unwrap();
        let mut starts = vec![DirectStartShape::Interior; WIDTH + 1];
        starts[0] = DirectStartShape::Boxed;
        let owner = RegionSetOwner::build(
            &lease,
            FreshB5Input {
                young: FreshDirectInput {
                    words: words.into_boxed_slice(),
                    starts: starts.into_boxed_slice(),
                    capacity: WIDTH + 1,
                },
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(ResidentDescriptorInput::BigInt(
                    ResidentBigIntDescriptor::new(
                        ResidentBigIntSign::Positive,
                        vec![u64::MAX; WIDTH].into_boxed_slice(),
                    )
                    .unwrap(),
                ))]
                .into_boxed_slice(),
                hamt_descriptors: Box::new([]),
                descriptor_capacity: 1,
            },
        )
        .unwrap();
        let roots = [
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap(),
            ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap(),
        ];
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let faults = RegionSetFragmentDetachFaultSelector::default();
        let mut total_work = Vec::new();
        for budget in [1, 11] {
            let traversal = trace_region_set_detach_cohort(&source, &roots, faults, false).unwrap();
            let mut preparation =
                RegionSetDetachOutputPreparation::new(traversal, roots.len(), faults);
            assert!(preparation.words.is_empty());
            let zero = preparation.advance(
                RegionSetDetachSource::Resident(&source),
                |index| RegionSetDetachSelection::Resident(roots[index]),
                &vm,
                0,
            );
            assert_eq!(zero.work_performed, 0);
            assert!(matches!(
                zero.result,
                Ok(RegionSetDetachOutputProgress::Pending)
            ));
            let mut work = 0;
            loop {
                let before_words = preparation.words.len();
                let before_starts = preparation.starts.len();
                let step = preparation.advance(
                    RegionSetDetachSource::Resident(&source),
                    |index| RegionSetDetachSelection::Resident(roots[index]),
                    &vm,
                    budget,
                );
                assert!(step.work_performed > 0 && step.work_performed <= budget);
                work += step.work_performed;
                match step.result.unwrap() {
                    RegionSetDetachOutputProgress::Pending => {
                        assert!(preparation.words.len().saturating_sub(before_words) <= budget);
                        assert!(preparation.starts.len().saturating_sub(before_starts) <= budget);
                    }
                    RegionSetDetachOutputProgress::Ready => break,
                }
            }
            let output = preparation.take_ready();
            assert_eq!(output.accounting.segment_live_words, WIDTH * 2 + 3);
            assert_eq!(output.accounting.copied_objects, 2);
            assert!(output.manifest_entries.is_empty());
            assert!(output.active_writable_carriers.is_empty());
            let (proof, report) = FragmentStorageSealCandidate::from_region_set_detach(
                output.segments,
                output.fragment_roots,
            )
            .seal()
            .unwrap()
            .into_parts();
            assert_eq!(report.fields_decoded, WIDTH as u64);
            let (backing, roots) = proof.into_fragment_backing().unwrap().into_parts();
            let bigint = backing
                .resolve_location(roots.location(NonZeroU32::new(2).unwrap()).unwrap())
                .unwrap();
            match backing.numeric_projection(bigint).unwrap() {
                crate::execution_word::structural_fragment::FragmentNumericProjection::BigInt {
                    limbs,
                    ..
                } => {
                    assert_eq!(limbs.len(), WIDTH);
                    assert_eq!(limbs.get(WIDTH - 1), Some(u64::MAX));
                }
                _ => panic!("the second prepared role remains the wide BigInt"),
            }
            total_work.push(work);
        }
        assert_eq!(total_work[0], total_work[1]);

        let fault = RegionSetFragmentDetachFaultSelector::selected(
            RegionSetFragmentDetachFaultPoint::WordBackingAllocation,
        );
        let traversal = trace_region_set_detach_cohort(&source, &roots, faults, false).unwrap();
        let mut preparation = RegionSetDetachOutputPreparation::new(traversal, roots.len(), fault);
        loop {
            let step = preparation.advance(
                RegionSetDetachSource::Resident(&source),
                |index| RegionSetDetachSelection::Resident(roots[index]),
                &vm,
                1,
            );
            assert_eq!(step.work_performed, 1);
            match step.result {
                Ok(RegionSetDetachOutputProgress::Pending) => {}
                Ok(RegionSetDetachOutputProgress::Ready) => {
                    panic!("the injected output allocation must refuse")
                }
                Err(error) => {
                    assert_eq!(error, RegionSetFragmentDetachRejection::AllocationFailure);
                    assert!(preparation.words.is_empty());
                    break;
                }
            }
        }
        owner.close();
        domain.begin_close();
    }
}
