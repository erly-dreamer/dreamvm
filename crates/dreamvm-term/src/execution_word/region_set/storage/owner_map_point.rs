//! Map update and remove point receipts, candidates and installs.

#![forbid(unsafe_code)]

use super::*;

struct DirectFlatMapUpdateView {
    source_word: ExecutionWord,
    pair_count: usize,
    keys_tuple: Option<ExecutionWord>,
    descriptor_reference: Option<DescriptorReference>,
    source_hamt: bool,
    // Keys and values stay in physical source order. Membership routes retain
    // their selected physical slot separately from the canonical route ordinal.
    membership_physical_pair: Option<usize>,
    keys: Vec<ExecutionWord>,
    values: Vec<ExecutionWord>,
}

struct DirectFlatMapUpdateShape {
    source_word: ExecutionWord,
    pair_count: usize,
    keys_tuple: ExecutionWord,
}

impl RegionSetOwner {
    /// Install a producer-qualified ascending unique resident map cohort.
    ///
    /// The key hashes come from the exact resident-key authority. Local roots
    /// permit a fitting append only; a capacity miss returns `None` without
    /// changing roots or policy. Moving publication requires complete roots.
    ///
    /// # Errors
    /// Returns a typed source, geometry or allocation rejection before commit.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn install_ordered_hamt_map(
        &mut self,
        lease: &SchedulerTermLease,
        existing_roots: Box<[ExecutionWord]>,
        result_root_ordinal: usize,
        pairs: &[(usize, usize)],
        hashes: &[u64],
        complete_roots: bool,
        baseline: RegionSetFragmentInstallVHeapBase,
    ) -> Result<Option<RegionSetMapUpdatePointCommit>, RegionSetMapUpdatePointRejection> {
        if pairs.len() <= 32
            || pairs.len() != hashes.len()
            || result_root_ordinal >= existing_roots.len()
        {
            return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
        }
        let identity = self
            .root_scan_identity(lease)
            .map_err(|_| RegionSetMapUpdatePointRejection::TermDomain)?;
        for word in &existing_roots {
            self.shallow_validate_root_word(&identity, *word)
                .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?;
        }
        let mut entries = BuildVec::new_in(capture_allocator());
        entries
            .try_reserve_exact(pairs.len())
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        for ((key, value), hash) in pairs.iter().zip(hashes) {
            if *key == result_root_ordinal || *value == result_root_ordinal {
                return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
            }
            entries.push(DirectHamtBuildEntry {
                hash: MapKeyHash64::from_raw(*hash),
                key: *existing_roots
                    .get(*key)
                    .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?,
                value: *existing_roots
                    .get(*value)
                    .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?,
            });
        }
        let coverage = if complete_roots {
            MapUpdatePointRootCoverage::Complete
        } else {
            MapUpdatePointRootCoverage::Local
        };
        let prepared = self.prepare_direct_hamt_map_candidate(
            lease,
            &existing_roots,
            result_root_ordinal,
            &entries,
            Some(baseline),
            &RelocationFaultSelector::default(),
            coverage,
        )?;
        if matches!(&prepared, PreparedRegionSetMapUpdatePoint::NeedsInventory) {
            return Ok(None);
        }
        Ok(Some(self.commit_prepared_resident_map(
            existing_roots,
            result_root_ordinal,
            prepared,
        )))
    }

    /// Admit the payload-owner-free plan carried by one current HAMT source.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_plan_receipt(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
    ) -> Result<PreparedMapUpdateSemanticPlanReceipt, PreparedMapUpdateSemanticPlanRejection> {
        self.root_scan_identity(lease)
            .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        // The targeted descriptor projection validates the exact boxed root
        // against this published owner without rebuilding its cold directory.
        let descriptor = self
            .map_update_hamt_descriptor(source)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        Ok(PreparedMapUpdateSemanticPlanReceipt {
            update_generation,
            source_role,
            plan: Arc::clone(descriptor.semantic_plan()),
            source_store: Arc::downgrade(&descriptor.store),
        })
    }

    /// Classify one current resident map without exposing its descriptor.
    #[doc(hidden)]
    pub fn map_update_source_kind(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<PreparedMapUpdateSourceKind, PreparedMapUpdateSemanticPlanRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        // HAMT point updates revisit this classification for each insertion.
        // Their exact boxed root is validated by the targeted projection.
        if self.map_update_hamt_descriptor(source).is_some() {
            return Ok(PreparedMapUpdateSourceKind::Hamt);
        }
        self.shallow_validate_root_word(&identity, source)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        if self.map_update_direct_hamt_shape(source)?.is_some() {
            return Ok(PreparedMapUpdateSourceKind::DirectHamt);
        }
        let class = self
            .with_owner_term_ref(source, |source| source.class())
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        if !matches!(class, LexicalTermClass::Map { .. }) {
            return Ok(PreparedMapUpdateSourceKind::NonMap);
        }
        if self.map_update_direct_flat_shape(source)?.is_some() {
            return Ok(PreparedMapUpdateSourceKind::Flat);
        }
        let DecodedExecutionWord::External(reference) = source
            .decode()
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
        else {
            return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
        };
        if reference.kind() != ExternalKind::Boxed || reference.word_offset() != 0 {
            return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
        }
        let one_based = NonZeroU32::new(reference.owner_slot())
            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let published = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let descriptor = self
            .descriptor_reference_in_source(one_based, Some(&published))
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        match descriptor.kind {
            DescriptorRecordKind::ResidentFlatMap => {
                let ResidentDescriptorView::FlatMap(_) = self
                    .project_descriptor_in_source(descriptor, Some(&published))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                else {
                    return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
                };
                Ok(PreparedMapUpdateSourceKind::Flat)
            }
            DescriptorRecordKind::HamtMap => {
                self.project_hamt_descriptor_in_source(descriptor, Some(&published))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                Ok(PreparedMapUpdateSourceKind::Hamt)
            }
            _ => Err(PreparedMapUpdateSemanticPlanRejection::MapRoot),
        }
    }

    fn map_update_direct_flat_shape(
        &self,
        source_word: ExecutionWord,
    ) -> Result<Option<DirectFlatMapUpdateShape>, PreparedMapUpdateSemanticPlanRejection> {
        let decoded = source_word
            .decode()
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let (pair_count, keys_tuple) = match decoded {
            DecodedExecutionWord::Direct(reference) if reference.kind() == DirectKind::Boxed => {
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                if kind != DirectKind::Boxed
                    || source.start(space, start).ok() != Some(DirectStartShape::Boxed)
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
                }
                let header = match source
                    .word(space, start)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                    .decode_control()
                {
                    Ok(ObjectStorageControl::Header(header))
                        if header.kind() == ObjectKind::FlatMap =>
                    {
                        header
                    }
                    _ => return Ok(None),
                };
                let payload = usize::try_from(header.payload_words())
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                let pair_count = payload
                    .checked_sub(2)
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                let count_word = source
                    .word(
                        space,
                        start
                            .checked_add(1)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?,
                    )
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                if count_word.raw()
                    != u64::try_from(pair_count)
                        .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
                }
                let keys_tuple = source
                    .word(
                        space,
                        start
                            .checked_add(2)
                            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?,
                    )
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                    .decode_execution()
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                if LiveRegionSemanticSource::direct_flat_map_keys_tuple_arity(&source, keys_tuple)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                    != pair_count
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
                }
                (pair_count, keys_tuple)
            }
            DecodedExecutionWord::External(reference)
                if reference.kind() == ExternalKind::Boxed =>
            {
                let slot = NonZeroU32::new(reference.owner_slot())
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                let descriptor = self
                    .descriptor_reference_in_source(slot, Some(&source))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                if descriptor.kind != DescriptorRecordKind::ResidentLiteralArea {
                    return Ok(None);
                }
                let (binding, _) = source
                    .literal_area_binding(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                let Some(kind @ DirectMapAllocationKind::FlatMap { pair_count }) =
                    LiteralAreaMapAllocationView::public_value_kind(
                        &source,
                        reference,
                        RelocationWordLocation::Root(0),
                    )
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                else {
                    return Ok(None);
                };
                let view = LiteralAreaMapAllocationView::at(
                    &source,
                    reference,
                    kind,
                    RelocationWordLocation::Root(0),
                )
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                if view.generation() != binding.generation {
                    return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
                }
                let keys_tuple = match view
                    .field_at(2, RelocationWordLocation::Root(0))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                {
                    Some(LiteralAreaMapAllocationField::PublicValue { value }) => value,
                    _ => return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot),
                };
                if LiveRegionSemanticSource::direct_flat_map_keys_tuple_arity(&source, keys_tuple)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                    != pair_count
                {
                    return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
                }
                (pair_count, keys_tuple)
            }
            _ => return Ok(None),
        };
        Ok(Some(DirectFlatMapUpdateShape {
            source_word,
            pair_count,
            keys_tuple,
        }))
    }

    pub(super) fn map_update_direct_hamt_shape(
        &self,
        source_word: ExecutionWord,
    ) -> Result<Option<(DirectHamtNodeRef, usize)>, PreparedMapUpdateSemanticPlanRejection> {
        let decoded = source_word
            .decode()
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        match decoded {
            DecodedExecutionWord::Direct(reference) => {
                if reference.kind() != DirectKind::Boxed {
                    return Ok(None);
                }
                let (space, start, kind) = source
                    .direct_coordinate(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                if kind != DirectKind::Boxed {
                    return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
                }
                let Some(view) = DirectMapAllocationView::at(&source, space, start)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                else {
                    return Ok(None);
                };
                if view.is_private() {
                    return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
                }
                match view.kind() {
                    DirectMapAllocationKind::HamtHead { map_size, .. } => Ok(Some((
                        DirectHamtNodeRef::Process {
                            space,
                            start,
                            kind: view.kind(),
                        },
                        map_size,
                    ))),
                    DirectMapAllocationKind::FlatMap { .. } => Ok(None),
                    _ => Err(PreparedMapUpdateSemanticPlanRejection::MapRoot),
                }
            }
            DecodedExecutionWord::External(reference) => {
                if reference.kind() != ExternalKind::Boxed {
                    return Ok(None);
                }
                let slot = NonZeroU32::new(reference.owner_slot())
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                let descriptor = self
                    .descriptor_reference_in_source(slot, Some(&source))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                if descriptor.kind != DescriptorRecordKind::ResidentLiteralArea {
                    return Ok(None);
                }
                let (binding, _) = source
                    .literal_area_binding(reference, RelocationWordLocation::Root(0))
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                let Some(kind) = LiteralAreaMapAllocationView::public_value_kind(
                    &source,
                    reference,
                    RelocationWordLocation::Root(0),
                )
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
                else {
                    return Ok(None);
                };
                match kind {
                    DirectMapAllocationKind::HamtHead { map_size, .. } => Ok(Some((
                        DirectHamtNodeRef::LiteralArea {
                            reference,
                            generation: binding.generation,
                            kind,
                        },
                        map_size,
                    ))),
                    DirectMapAllocationKind::FlatMap { .. } => Ok(None),
                    _ => Err(PreparedMapUpdateSemanticPlanRejection::MapRoot),
                }
            }
            _ => Ok(None),
        }
    }

    /// Capture the source-free candidate shape for one direct resident Hamt.
    #[doc(hidden)]
    pub fn prepare_direct_hamt_point_candidates(
        &self,
        lease: &SchedulerTermLease,
        source_word: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<PreparedDirectHamtPointCandidates, PreparedMapUpdateSemanticPlanRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        self.shallow_validate_root_word(&identity, source_word)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let (root, pair_count) = self
            .map_update_direct_hamt_shape(source_word)?
            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let live = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let route = direct_hamt_point_route_from_node(&live, root, MapKeyHash64::from_raw(hash))
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let terminal = match route.terminal {
            DirectHamtPointTerminal::EmptySlot => PreparedDirectHamtPointTerminal::EmptySlot,
            DirectHamtPointTerminal::Leaf(_) => PreparedDirectHamtPointTerminal::Leaf,
            DirectHamtPointTerminal::Collision { .. } => PreparedDirectHamtPointTerminal::Collision,
        };
        Ok(PreparedDirectHamtPointCandidates {
            update_generation,
            source_role,
            hash,
            pair_count,
            candidate_count: route.candidate_count(),
            route_depth: route.route_depth,
            terminal,
        })
    }

    /// Reopen a direct Hamt route and return one ordinary key for rooting.
    /// The caller must append this word to its existing collector-visible root
    /// bank before starting a semantic hash/equality/order slice.
    #[doc(hidden)]
    pub fn direct_hamt_point_candidate_key(
        &self,
        lease: &SchedulerTermLease,
        source_word: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        receipt: &PreparedDirectHamtPointCandidates,
        candidate: usize,
    ) -> Result<ExecutionWord, PreparedMapUpdateSemanticPlanRejection> {
        let (live, route) = self.revalidate_direct_hamt_point_route(
            lease,
            source_word,
            update_generation,
            source_role,
            receipt,
        )?;
        route
            .candidate_key(&live, candidate)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Candidate)
    }

    // The immutable route is rederived from the original inventoried root.
    // Only its source-free shape survives a yield or collection.
    pub(super) fn revalidate_direct_hamt_point_route(
        &self,
        lease: &SchedulerTermLease,
        source_word: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        receipt: &PreparedDirectHamtPointCandidates,
    ) -> Result<(LiveB5Source<'_>, DirectHamtPointRoute), PreparedMapUpdateSemanticPlanRejection>
    {
        let identity = self
            .root_scan_identity(lease)
            .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        self.shallow_validate_root_word(&identity, source_word)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let live = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let route = self.revalidate_direct_hamt_point_route_in_source(
            &live,
            source_word,
            update_generation,
            source_role,
            receipt,
        )?;
        Ok((live, route))
    }

    pub(super) fn revalidate_direct_hamt_point_route_in_source(
        &self,
        live: &LiveB5Source<'_>,
        source_word: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        receipt: &PreparedDirectHamtPointCandidates,
    ) -> Result<DirectHamtPointRoute, PreparedMapUpdateSemanticPlanRejection> {
        let (root, pair_count) = self
            .map_update_direct_hamt_shape(source_word)?
            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        if pair_count != receipt.pair_count {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        let route =
            direct_hamt_point_route_from_node(live, root, MapKeyHash64::from_raw(receipt.hash))
                .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let terminal = match route.terminal {
            DirectHamtPointTerminal::EmptySlot => PreparedDirectHamtPointTerminal::EmptySlot,
            DirectHamtPointTerminal::Leaf(_) => PreparedDirectHamtPointTerminal::Leaf,
            DirectHamtPointTerminal::Collision { .. } => PreparedDirectHamtPointTerminal::Collision,
        };
        if receipt.update_generation != update_generation
            || receipt.source_role != source_role
            || terminal != receipt.terminal
            || route.candidate_count() != receipt.candidate_count
            || route.route_depth != receipt.route_depth
        {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        Ok(route)
    }

    fn map_update_direct_flat_view(
        &self,
        source_word: ExecutionWord,
        membership_pair: Option<usize>,
    ) -> Result<Option<DirectFlatMapUpdateView>, PreparedMapUpdateSemanticPlanRejection> {
        let Some(shape) = self.map_update_direct_flat_shape(source_word)? else {
            return Ok(None);
        };
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let semantic = LiveRegionSemanticSource::from_open_source(self, &source, source_word)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let SemanticValue::Object(LiveSemanticObject::Resident(map)) = semantic
            .root_value()
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?
        else {
            return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
        };
        let mut keys = Vec::new();
        let mut values = Vec::new();
        keys.try_reserve_exact(shape.pair_count)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        values
            .try_reserve_exact(shape.pair_count)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::Allocation)?;
        for pair in 0..shape.pair_count {
            keys.push(
                semantic
                    .resident_loader_field_word(map, pair)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?,
            );
            values.push(
                semantic
                    .resident_loader_field_word(map, shape.pair_count + pair)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?,
            );
        }
        // Membership ordinals use semantic order. Resolve only the selected
        // source key back to its slot in the physical loader-order view.
        let membership_physical_pair = membership_pair
            .filter(|pair| *pair < shape.pair_count)
            .map(|pair| {
                let semantic_key = semantic
                    .resident_field_word(map, pair)
                    .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
                keys.iter()
                    .position(|key| key.raw() == semantic_key.raw())
                    .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)
            })
            .transpose()?;
        Ok(Some(DirectFlatMapUpdateView {
            source_word: shape.source_word,
            pair_count: shape.pair_count,
            keys_tuple: Some(shape.keys_tuple),
            descriptor_reference: None,
            source_hamt: false,
            membership_physical_pair,
            keys,
            values,
        }))
    }

    /// Return the exact physical pair count of one current resident Flat map.
    #[doc(hidden)]
    pub fn map_update_flat_pair_count(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
    ) -> Result<usize, PreparedMapUpdateSemanticPlanRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(PreparedMapUpdateSemanticPlanRejection::TermDomain)?;
        if let Some(shape) = self.map_update_direct_flat_shape(source)? {
            return Ok(shape.pair_count);
        }
        self.shallow_validate_root_word(&identity, source)
            .map_err(|_| PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let (_, map) = self
            .map_update_flat_descriptor(source)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        if map.order != FlatMapPhysicalOrder::CanonicalAtBuild {
            return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
        }
        Ok(map.pair_count)
    }

    /// Prepare one source-free Flat key root for point insertion ordering.
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_root_need(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        source: ExecutionWord,
        pair: usize,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<PreparedMapUpdateResidentSemanticRootNeed, PreparedMapUpdateSemanticPlanRejection>
    {
        let pair_count = self.map_update_flat_pair_count(lease, source)?;
        if pair >= pair_count || workspace.pending_resident_root.is_some() {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        let need = PreparedMapUpdateResidentSemanticRootNeed {
            update_generation,
            source_role,
            locus: PreparedMapUpdateResidentSemanticRootLocus::FlatEntry {
                parent_role: source_role,
                pair,
                pair_count,
            },
        };
        workspace.pending_resident_root = Some(need.clone());
        Ok(need)
    }

    /// Compare a fitting Flat insertion candidate without publishing its key.
    ///
    /// An unsupported comparison prepares the ordinary source-free key-root
    /// need. Only a charged scalar result escapes the immutable owner loan.
    #[allow(
        clippy::too_many_arguments,
        reason = "the scoped point comparison retains exact source and incoming root roles with its current operation capability and work budget"
    )]
    #[doc(hidden)]
    pub fn prepare_map_update_flat_key_order(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        source_role: usize,
        pair: usize,
        incoming_role: usize,
        roots: PreparedMapUpdateResidentRootSet<'_>,
        capability: &crate::execution_word::ActivatedModuleLiteralSemanticCapability<'_>,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
        work_budget: usize,
    ) -> Result<PreparedMapUpdateCandidateSemanticProgress, PreparedMapUpdateCandidateSemanticFailure>
    {
        let mut work_charged = 0;
        let result = (|| {
            let plan = PreparedMapUpdateCandidateSemanticRejection::Plan;
            let semantic = PreparedMapUpdateCandidateSemanticRejection::Semantic;
            let source_word = roots
                .word(source_role)
                .ok_or_else(|| plan(PreparedMapUpdateSemanticPlanRejection::RoleMismatch))?;
            let pair_count = self
                .map_update_flat_pair_count(lease, source_word)
                .map_err(plan)?;
            if pair >= pair_count || !workspace.is_clear() {
                return Err(plan(PreparedMapUpdateSemanticPlanRejection::Candidate));
            }
            if work_budget == 0 {
                return Err(semantic(
                    PreparedLexicalSemanticWorkspaceRejection::EmptyWorkBudget,
                ));
            }
            let incoming = roots
                .word(incoming_role)
                .ok_or_else(|| plan(PreparedMapUpdateSemanticPlanRejection::RoleMismatch))?;
            let identity = self
                .root_scan_identity(lease)
                .map_err(|error| plan(PreparedMapUpdateSemanticPlanRejection::TermDomain(error)))?;
            self.shallow_validate_root_word(&identity, incoming)
                .map_err(|_| plan(PreparedMapUpdateSemanticPlanRejection::RoleMismatch))?;
            let qualified = self
                .lexical_root_scan_identity(capability.vm())
                .map_err(|error| {
                    semantic(PreparedLexicalSemanticWorkspaceRejection::TermDomain(error))
                })?;
            if !identity.same_publication(&qualified) {
                return Err(semantic(
                    PreparedLexicalSemanticWorkspaceRejection::PublicationChanged,
                ));
            }
            if work_budget > 1
                && matches!(incoming.decode(),
                Ok(DecodedExecutionWord::Direct(reference)) if reference.kind() == DirectKind::Boxed)
            {
                let source = LiveB5Source::open_region_set_detach(self)
                    .map_err(|_| plan(PreparedMapUpdateSemanticPlanRejection::SourceChanged))?;
                let live = LiveRegionSemanticSource::from_open_source(self, &source, source_word)
                    .map_err(|error| semantic(map_lexical_semantic_rejection(error)))?;
                let SemanticValue::Object(LiveSemanticObject::Resident(map)) = live
                    .root_value()
                    .map_err(|error| semantic(map_lexical_semantic_rejection(error)))?
                else {
                    return Err(plan(PreparedMapUpdateSemanticPlanRejection::MapRoot));
                };
                let candidate = live
                    .resident_loader_field_word(map, pair)
                    .map_err(|error| semantic(map_lexical_semantic_rejection(error)))?;
                if let Some(order) = compare_flat_point_immediate_tuple_order(
                    self,
                    &source,
                    incoming,
                    candidate,
                    work_budget - 1,
                    &mut work_charged,
                )
                .map_err(|error| semantic(map_lexical_semantic_rejection(error)))?
                {
                    return Ok(PreparedMapUpdateCandidateSemanticProgress::ReadyOrder {
                        work_charged,
                        order,
                    });
                }
            }
            let need = self
                .prepare_map_update_flat_key_root_need(
                    lease,
                    update_generation,
                    source_role,
                    source_word,
                    pair,
                    workspace,
                )
                .map_err(plan)?;
            Ok(
                PreparedMapUpdateCandidateSemanticProgress::NeedResidentSemanticRoot {
                    work_charged,
                    need,
                },
            )
        })();
        result.map_err(|rejection| PreparedMapUpdateCandidateSemanticFailure {
            rejection,
            work_charged,
        })
    }

    /// Count the exact overlay-first collision route for one current source.
    #[doc(hidden)]
    pub fn map_update_candidate_count(
        &self,
        lease: &SchedulerTermLease,
        receipt: &PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<usize, PreparedMapUpdateSemanticPlanRejection> {
        self.revalidate_map_update_semantic_plan(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
        )
        .map_err(map_map_update_plan_rejection)?;
        let descriptor = self
            .map_update_hamt_descriptor(source)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let hash = MapKeyHash64::from_raw(hash);
        let base = descriptor
            .store
            .prepare_map_update_query_route(hash)
            .map_err(map_map_update_plan_rejection)?;
        let overlay = descriptor
            .origins
            .map
            .prepare_query_route(hash)
            .map_err(|rejection| {
                map_map_update_plan_rejection(map_overlay_query_rejection(rejection))
            })?;
        overlay
            .candidate_count()
            .checked_add(base.candidate_count())
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)
    }

    /// Report exact overlay and immutable-base collision counts.
    #[doc(hidden)]
    pub fn map_update_candidate_route_report(
        &self,
        lease: &SchedulerTermLease,
        receipt: &PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
    ) -> Result<PreparedMapUpdateCandidateRouteReport, PreparedMapUpdateSemanticPlanRejection> {
        self.revalidate_map_update_semantic_plan(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
        )
        .map_err(map_map_update_plan_rejection)?;
        let descriptor = self
            .map_update_hamt_descriptor(source)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let hash = MapKeyHash64::from_raw(hash);
        let base = descriptor
            .store
            .prepare_map_update_query_route(hash)
            .map_err(map_map_update_plan_rejection)?;
        let overlay = descriptor
            .origins
            .map
            .prepare_query_route(hash)
            .map_err(|rejection| {
                map_map_update_plan_rejection(map_overlay_query_rejection(rejection))
            })?;
        Ok(PreparedMapUpdateCandidateRouteReport {
            overlay_candidates: overlay.candidate_count(),
            base_candidates: base.candidate_count(),
        })
    }

    /// Prepare a source-free need for one current overlay candidate key.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "lease, receipt, source generation, root role and candidate identify distinct admission coordinates"
    )]
    pub fn prepare_map_update_resident_semantic_root_need(
        &self,
        lease: &SchedulerTermLease,
        receipt: &PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: u64,
        candidate: usize,
    ) -> Result<PreparedMapUpdateResidentSemanticRootNeed, PreparedMapUpdateSemanticPlanRejection>
    {
        let plan = self
            .revalidate_map_update_semantic_plan(
                lease,
                receipt,
                source,
                update_generation,
                source_role,
            )
            .map_err(map_map_update_plan_rejection)?;
        let descriptor = self
            .map_update_hamt_descriptor(source)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::MapRoot)?;
        let hash = MapKeyHash64::from_raw(hash);
        let base = descriptor
            .store
            .prepare_map_update_query_route(hash)
            .map_err(map_map_update_plan_rejection)?;
        let overlay = descriptor
            .origins
            .map
            .prepare_query_route(hash)
            .map_err(|rejection| {
                map_map_update_plan_rejection(map_overlay_query_rejection(rejection))
            })?;
        if candidate >= overlay.candidate_count() {
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        Ok(PreparedMapUpdateResidentSemanticRootNeed {
            update_generation,
            source_role,
            locus: PreparedMapUpdateResidentSemanticRootLocus::OverlayCandidate {
                hash,
                candidate,
                base_candidate_count: base.candidate_count(),
                base_depth: base.route_depth(),
                overlay_candidate_count: overlay.candidate_count(),
                overlay_depth: overlay.report().route_depth,
                plan: Arc::downgrade(plan),
                store: receipt.source_store.clone(),
            },
        })
    }

    /// Bind one source-free point receipt to the current inventoried roots.
    ///
    /// The caller has already performed bounded exact equality and, for a
    /// missing same-hash key, total-order insertion discovery. This admission
    /// validates only the current physical route shape. No route or token is
    /// retained in the returned receipt.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn prepare_map_update_point_receipt(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map_role: usize,
        current_map: ExecutionWord,
        key_role: usize,
        key: ExecutionWord,
        value_role: usize,
        value: ExecutionWord,
        hash: u64,
        route: PreparedMapUpdatePointRoute,
    ) -> Result<PreparedMapUpdatePointReceipt, RegionSetMapUpdatePointRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(|_| RegionSetMapUpdatePointRejection::TermDomain)?;
        // The route-specific Flat or HAMT descriptor check below validates the
        // map root. Avoid rebuilding the complete cold directory here for an
        // already published owner; immediate key/value roots are checked now.
        for word in [key, value] {
            self.shallow_validate_root_word(&identity, word)
                .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?;
        }
        let removing = matches!(
            route,
            PreparedMapUpdatePointRoute::FlatRemove { .. }
                | PreparedMapUpdatePointRoute::DirectHamtRemove { .. }
                | PreparedMapUpdatePointRoute::OverlayRemove { .. }
                | PreparedMapUpdatePointRoute::BaseRemove { .. }
                | PreparedMapUpdatePointRoute::RemoveMissing
        );
        if !removing && (current_map_role == key_role || current_map_role == value_role) {
            return Err(RegionSetMapUpdatePointRejection::RootOrdinal);
        }
        if matches!(route, PreparedMapUpdatePointRoute::RemoveMissing) {
            if self
                .map_update_direct_flat_shape(current_map)
                .ok()
                .flatten()
                .is_none()
                && self
                    .map_update_direct_hamt_shape(current_map)
                    .ok()
                    .flatten()
                    .is_none()
                && self.map_update_flat_descriptor(current_map).is_none()
                && self.map_update_hamt_descriptor(current_map).is_none()
            {
                return Err(RegionSetMapUpdatePointRejection::SourceChanged);
            }
            return Ok(PreparedMapUpdatePointReceipt {
                update_generation,
                current_map_role,
                key_role,
                value_role,
                hash: MapKeyHash64::from_raw(hash),
                route,
                base_candidate_count: 0,
                base_depth: 0,
                overlay_candidate_count: 0,
                overlay_depth: 0,
                flat_promotion: None,
            });
        }
        if matches!(
            route,
            PreparedMapUpdatePointRoute::DirectHamtReplace { .. }
                | PreparedMapUpdatePointRoute::DirectHamtInsert { .. }
                | PreparedMapUpdatePointRoute::DirectHamtRemove { .. }
        ) {
            let (root, observed_pair_count) = self
                .map_update_direct_hamt_shape(current_map)
                .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?
                .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?;
            let live = LiveB5Source::open_region_set_detach(self)
                .map_err(map_map_update_point_relocation_rejection)?;
            let direct_route =
                direct_hamt_point_route_from_node(&live, root, MapKeyHash64::from_raw(hash))
                    .map_err(map_map_update_point_relocation_rejection)?;
            if let PreparedMapUpdatePointRoute::DirectHamtReplace {
                candidate,
                pair_count,
            }
            | PreparedMapUpdatePointRoute::DirectHamtRemove {
                candidate,
                pair_count,
            } = route
            {
                if pair_count != observed_pair_count || candidate >= direct_route.candidate_count()
                {
                    return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
                }
            } else if let PreparedMapUpdatePointRoute::DirectHamtInsert {
                pair_count,
                route: insertion,
            } = route
            {
                if pair_count != observed_pair_count {
                    return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
                }
                let valid = match (insertion, direct_route.terminal) {
                    (
                        PreparedDirectHamtInsertRoute::EmptySlot,
                        DirectHamtPointTerminal::EmptySlot,
                    ) => true,
                    (
                        PreparedDirectHamtInsertRoute::SplitLeaf { existing_hash },
                        DirectHamtPointTerminal::Leaf(_),
                    ) => existing_hash != hash,
                    (
                        PreparedDirectHamtInsertRoute::LeafCollision {
                            existing_hash,
                            insertion,
                        },
                        DirectHamtPointTerminal::Leaf(_),
                    ) => existing_hash == hash && insertion <= 1,
                    (
                        PreparedDirectHamtInsertRoute::Collision { insertion },
                        DirectHamtPointTerminal::Collision { entry_count, .. },
                    ) => insertion <= entry_count,
                    _ => false,
                };
                if !valid {
                    return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
                }
            }
            return Ok(PreparedMapUpdatePointReceipt {
                update_generation,
                current_map_role,
                key_role,
                value_role,
                hash: MapKeyHash64::from_raw(hash),
                route,
                base_candidate_count: direct_route.candidate_count(),
                base_depth: direct_route.route_depth,
                overlay_candidate_count: 0,
                overlay_depth: 0,
                flat_promotion: None,
            });
        }
        if let PreparedMapUpdatePointRoute::FlatReplace { pair, pair_count }
        | PreparedMapUpdatePointRoute::FlatRemove { pair, pair_count }
        | PreparedMapUpdatePointRoute::FlatInsert {
            insertion: pair,
            pair_count,
        }
        | PreparedMapUpdatePointRoute::FlatPromote {
            insertion: pair,
            pair_count,
        } = route
        {
            let observed_pair_count = self
                .map_update_direct_flat_shape(current_map)
                .ok()
                .flatten()
                .map(|shape| shape.pair_count)
                .or_else(|| {
                    self.map_update_flat_descriptor(current_map)
                        .map(|(_, descriptor)| descriptor.pair_count)
                })
                .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?;
            let descriptor_order_valid =
                self.map_update_flat_descriptor(current_map)
                    .is_none_or(|(_, descriptor)| {
                        descriptor.order == FlatMapPhysicalOrder::CanonicalAtBuild
                    });
            if !descriptor_order_valid
                || observed_pair_count != pair_count
                || match route {
                    PreparedMapUpdatePointRoute::FlatReplace { .. }
                    | PreparedMapUpdatePointRoute::FlatRemove { .. } => pair >= pair_count,
                    PreparedMapUpdatePointRoute::FlatInsert { .. }
                    | PreparedMapUpdatePointRoute::FlatPromote { .. } => pair > pair_count,
                    _ => unreachable!("the outer pattern selected a Flat point"),
                }
            {
                return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
            }
            return Ok(PreparedMapUpdatePointReceipt {
                update_generation,
                current_map_role,
                key_role,
                value_role,
                hash: MapKeyHash64::from_raw(hash),
                route,
                base_candidate_count: pair_count,
                base_depth: 0,
                overlay_candidate_count: 0,
                overlay_depth: 0,
                flat_promotion: None,
            });
        }
        let descriptor = self
            .map_update_hamt_descriptor(current_map)
            .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?;
        let hash = MapKeyHash64::from_raw(hash);
        let base = descriptor
            .store
            .prepare_map_update_query_route(hash)
            .map_err(map_map_update_point_persistent_rejection)?;
        let overlay = descriptor
            .origins
            .map
            .prepare_query_route(hash)
            .map_err(|rejection| {
                map_map_update_point_persistent_rejection(map_overlay_query_rejection(rejection))
            })?;
        match route {
            PreparedMapUpdatePointRoute::Overlay { candidate }
            | PreparedMapUpdatePointRoute::OverlayRemove { candidate }
                if candidate >= overlay.candidate_count() =>
            {
                return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
            }
            PreparedMapUpdatePointRoute::Base { candidate, .. }
            | PreparedMapUpdatePointRoute::BaseRemove { candidate }
                if candidate >= base.candidate_count() =>
            {
                return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
            }
            PreparedMapUpdatePointRoute::Base { insertion, .. }
                if insertion > overlay.candidate_count() =>
            {
                return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
            }
            PreparedMapUpdatePointRoute::Missing { insertion }
                if insertion > overlay.candidate_count() =>
            {
                return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
            }
            PreparedMapUpdatePointRoute::Overlay { .. }
            | PreparedMapUpdatePointRoute::OverlayRemove { .. }
            | PreparedMapUpdatePointRoute::Base { .. }
            | PreparedMapUpdatePointRoute::BaseRemove { .. }
            | PreparedMapUpdatePointRoute::Missing { .. }
            | PreparedMapUpdatePointRoute::RemoveMissing => {}
            PreparedMapUpdatePointRoute::FlatReplace { .. }
            | PreparedMapUpdatePointRoute::FlatRemove { .. }
            | PreparedMapUpdatePointRoute::FlatInsert { .. }
            | PreparedMapUpdatePointRoute::FlatPromote { .. }
            | PreparedMapUpdatePointRoute::DirectHamtReplace { .. }
            | PreparedMapUpdatePointRoute::DirectHamtInsert { .. }
            | PreparedMapUpdatePointRoute::DirectHamtRemove { .. } => {
                unreachable!("Flat points returned before HAMT route validation")
            }
        }
        Ok(PreparedMapUpdatePointReceipt {
            update_generation,
            current_map_role,
            key_role,
            value_role,
            hash,
            route,
            base_candidate_count: base.candidate_count(),
            base_depth: base.route_depth(),
            overlay_candidate_count: overlay.candidate_count(),
            overlay_depth: overlay.report().route_depth,
            flat_promotion: None,
        })
    }

    /// Bind one source-free selected map deletion to the exact inventoried map
    /// and key roots. The key role also fills the unused value role so the
    /// stopped point transaction retains one complete root protocol.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_map_remove_point_receipt(
        &self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        current_map_role: usize,
        current_map: ExecutionWord,
        key_role: usize,
        key: ExecutionWord,
        hash: u64,
        route: PreparedMapUpdatePointRoute,
    ) -> Result<PreparedMapUpdatePointReceipt, RegionSetMapUpdatePointRejection> {
        if !matches!(
            route,
            PreparedMapUpdatePointRoute::FlatRemove { .. }
                | PreparedMapUpdatePointRoute::DirectHamtRemove { .. }
                | PreparedMapUpdatePointRoute::OverlayRemove { .. }
                | PreparedMapUpdatePointRoute::BaseRemove { .. }
                | PreparedMapUpdatePointRoute::RemoveMissing
        ) {
            return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
        }
        self.prepare_map_update_point_receipt(
            lease,
            update_generation,
            current_map_role,
            current_map,
            key_role,
            key,
            key_role,
            key,
            hash,
            route,
        )
    }

    /// Install one logical point through a single stopped owner transaction.
    ///
    /// Query routes, origin tokens, Store path copies, and overlay path copies
    /// are all function-local. Every fallible preparation completes before
    /// the owner swap, and rejection returns the exact move-only receipt and
    /// unchanged root box for retry or terminal retirement.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact move-only receipt and complete root inventory for retry"
    )]
    pub fn install_prepared_map_update_point(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        existing_roots: Box<[ExecutionWord]>,
        receipt: PreparedMapUpdatePointReceipt,
    ) -> Result<RegionSetMapUpdatePointCommit, RegionSetMapUpdatePointFailure> {
        self.install_prepared_map_update_point_with_faults(
            lease,
            update_generation,
            existing_roots,
            receipt,
            None,
            None,
            &RelocationFaultSelector::default(),
        )
    }

    /// Install one point with an optional move-only Flat promotion witness.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact move-only receipt and complete root inventory for retry"
    )]
    pub fn install_prepared_map_update_point_with_flat_promotion(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        existing_roots: Box<[ExecutionWord]>,
        receipt: PreparedMapUpdatePointReceipt,
        promotion: Option<PreparedMapUpdateFlatPromotion>,
    ) -> Result<RegionSetMapUpdatePointCommit, RegionSetMapUpdatePointFailure> {
        self.install_prepared_map_update_point_with_faults(
            lease,
            update_generation,
            existing_roots,
            receipt,
            promotion,
            None,
            &RelocationFaultSelector::default(),
        )
    }

    /// Install one point using the process holder's exact current binary-vheap
    /// totals. Fitting append preserves existing physical leases; a new HAMT
    /// Store must separately prove zero external lease words. Fully preserving
    /// Flat replacement carries the same baseline. Other routes scan the result.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact move-only receipt and complete root inventory for retry"
    )]
    pub fn install_prepared_map_update_point_with_binary_baseline(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        existing_roots: Box<[ExecutionWord]>,
        receipt: PreparedMapUpdatePointReceipt,
        promotion: Option<PreparedMapUpdateFlatPromotion>,
        baseline: RegionSetFragmentInstallVHeapBase,
    ) -> Result<RegionSetMapUpdatePointCommit, RegionSetMapUpdatePointFailure> {
        self.install_prepared_map_update_point_with_faults(
            lease,
            update_generation,
            existing_roots,
            receipt,
            promotion,
            Some(baseline),
            &RelocationFaultSelector::default(),
        )
    }

    /// Try the existing point writer without admitting moving roots.
    ///
    /// A miss returns the exact receipt and local roots unchanged. No moving
    /// candidate is prepared with this local cohort.
    ///
    /// # Errors
    /// Refusal retains the source-free receipt and local roots before mutation.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        clippy::type_complexity,
        clippy::too_many_arguments
    )]
    pub fn try_install_prepared_nonmoving_map_update_point(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        local_roots: Box<[ExecutionWord]>,
        mut receipt: PreparedMapUpdatePointReceipt,
        promotion: Option<PreparedMapUpdateFlatPromotion>,
        baseline: RegionSetFragmentInstallVHeapBase,
    ) -> Result<
        Result<
            RegionSetMapUpdatePointCommit,
            (Box<[ExecutionWord]>, PreparedMapUpdatePointReceipt),
        >,
        RegionSetMapUpdatePointFailure,
    > {
        if let Err(promotion) = receipt.bind_flat_promotion(promotion) {
            receipt.flat_promotion = promotion;
            return Err(RegionSetMapUpdatePointFailure {
                receipt,
                existing_roots: local_roots,
                rejection: RegionSetMapUpdatePointRejection::InvalidPoint,
            });
        }
        if update_generation != receipt.update_generation {
            return Err(RegionSetMapUpdatePointFailure {
                receipt,
                existing_roots: local_roots,
                rejection: RegionSetMapUpdatePointRejection::SourceChanged,
            });
        }
        let prepared = match self.prepare_map_update_point_candidate(
            lease,
            &local_roots,
            &receipt,
            Some(baseline),
            &RelocationFaultSelector::default(),
            MapUpdatePointRootCoverage::Local,
        ) {
            Ok(prepared) => prepared,
            Err(rejection) => {
                return Err(RegionSetMapUpdatePointFailure {
                    receipt,
                    existing_roots: local_roots,
                    rejection,
                });
            }
        };
        if matches!(prepared, PreparedRegionSetMapUpdatePoint::NeedsInventory) {
            return Ok(Err((local_roots, receipt)));
        }
        self.commit_prepared_map_update_point(local_roots, receipt, prepared)
            .map(Ok)
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact move-only receipt and complete root inventory for retry"
    )]
    pub(super) fn install_prepared_map_update_point_with_fault(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        existing_roots: Box<[ExecutionWord]>,
        receipt: PreparedMapUpdatePointReceipt,
        fault: RelocationFaultPoint,
    ) -> Result<RegionSetMapUpdatePointCommit, RegionSetMapUpdatePointFailure> {
        self.install_prepared_map_update_point_with_faults(
            lease,
            update_generation,
            existing_roots,
            receipt,
            None,
            None,
            &RelocationFaultSelector::selected(fault),
        )
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact move-only receipt and complete root inventory for retry"
    )]
    pub(super) fn install_prepared_map_update_point_with_flat_promotion_fault(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        existing_roots: Box<[ExecutionWord]>,
        receipt: PreparedMapUpdatePointReceipt,
        promotion: PreparedMapUpdateFlatPromotion,
        fault: RelocationFaultPoint,
    ) -> Result<RegionSetMapUpdatePointCommit, RegionSetMapUpdatePointFailure> {
        self.install_prepared_map_update_point_with_faults(
            lease,
            update_generation,
            existing_roots,
            receipt,
            Some(promotion),
            None,
            &RelocationFaultSelector::selected(fault),
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "failure retains the exact move-only receipt and complete root inventory for retry"
    )]
    #[allow(
        clippy::too_many_arguments,
        reason = "receipt, roots, promotion, binary baseline and fault selector retain independent ownership contracts"
    )]
    pub(super) fn install_prepared_map_update_point_with_faults(
        &mut self,
        lease: &SchedulerTermLease,
        update_generation: u64,
        existing_roots: Box<[ExecutionWord]>,
        mut receipt: PreparedMapUpdatePointReceipt,
        promotion: Option<PreparedMapUpdateFlatPromotion>,
        baseline: Option<RegionSetFragmentInstallVHeapBase>,
        faults: &RelocationFaultSelector,
    ) -> Result<RegionSetMapUpdatePointCommit, RegionSetMapUpdatePointFailure> {
        if let Err(promotion) = receipt.bind_flat_promotion(promotion) {
            receipt.flat_promotion = promotion;
            return Err(RegionSetMapUpdatePointFailure {
                receipt,
                existing_roots,
                rejection: RegionSetMapUpdatePointRejection::InvalidPoint,
            });
        }
        if update_generation != receipt.update_generation {
            return Err(RegionSetMapUpdatePointFailure {
                receipt,
                existing_roots,
                rejection: RegionSetMapUpdatePointRejection::SourceChanged,
            });
        }
        let prepared = match self.prepare_map_update_point_candidate(
            lease,
            &existing_roots,
            &receipt,
            baseline,
            faults,
            MapUpdatePointRootCoverage::Complete,
        ) {
            Ok(prepared) => prepared,
            Err(rejection) => {
                return Err(RegionSetMapUpdatePointFailure {
                    receipt,
                    existing_roots,
                    rejection,
                });
            }
        };
        self.commit_prepared_map_update_point(existing_roots, receipt, prepared)
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact point receipt and source roots"
    )]
    fn commit_prepared_map_update_point(
        &mut self,
        existing_roots: Box<[ExecutionWord]>,
        receipt: PreparedMapUpdatePointReceipt,
        prepared: PreparedRegionSetMapUpdatePoint,
    ) -> Result<RegionSetMapUpdatePointCommit, RegionSetMapUpdatePointFailure> {
        Ok(self.commit_prepared_resident_map(existing_roots, receipt.current_map_role, prepared))
    }

    fn commit_prepared_resident_map(
        &mut self,
        existing_roots: Box<[ExecutionWord]>,
        result_root_ordinal: usize,
        prepared: PreparedRegionSetMapUpdatePoint,
    ) -> RegionSetMapUpdatePointCommit {
        match prepared {
            PreparedRegionSetMapUpdatePoint::NeedsInventory => {
                unreachable!("the complete point installer permits moving preparation")
            }
            PreparedRegionSetMapUpdatePoint::NoOp => RegionSetMapUpdatePointCommit::NoOp {
                rewritten_existing_roots: existing_roots,
                result_root_ordinal,
            },
            PreparedRegionSetMapUpdatePoint::FlatAppend {
                tail,
                result_word,
                result_root_ordinal,
                binary_vheap_words,
                allocation_words,
            } => {
                self.commit_prepared_term_tail(tail);
                let mut rewritten_roots = existing_roots;
                rewritten_roots[result_root_ordinal] = result_word;
                RegionSetMapUpdatePointCommit::Changed {
                    rewritten_existing_roots: rewritten_roots,
                    result_root_ordinal,
                    replacement_young_binary_words: binary_vheap_words.0,
                    replacement_old_binary_words: binary_vheap_words.1,
                    retirement_incident: false,
                    allocation_words,
                }
            }
            PreparedRegionSetMapUpdatePoint::Append {
                result,
                origin,
                result_plan,
                origin_plan,
                result_word,
                result_root_ordinal,
                new_cold_len,
                binary_vheap_words,
                allocation_words,
            } => {
                let mut rewritten_roots = existing_roots;
                self.commit_map_update_point_append(
                    result,
                    origin,
                    result_plan,
                    origin_plan,
                    new_cold_len,
                );
                rewritten_roots[result_root_ordinal] = result_word;
                RegionSetMapUpdatePointCommit::Changed {
                    rewritten_existing_roots: rewritten_roots,
                    result_root_ordinal,
                    replacement_young_binary_words: binary_vheap_words.0,
                    replacement_old_binary_words: binary_vheap_words.1,
                    retirement_incident: false,
                    allocation_words,
                }
            }
            PreparedRegionSetMapUpdatePoint::Changed {
                mut candidate,
                rewritten_roots,
                result_root_ordinal,
                binary_vheap_words,
                retirement,
                allocation_words,
            } => {
                let retirement_incident = self.commit_stopped_replacement(
                    &mut candidate,
                    retirement,
                    "a validated map-update point publishes one handle",
                );
                RegionSetMapUpdatePointCommit::Changed {
                    rewritten_existing_roots: rewritten_roots,
                    result_root_ordinal,
                    replacement_young_binary_words: binary_vheap_words.0,
                    replacement_old_binary_words: binary_vheap_words.1,
                    retirement_incident: retirement_incident.is_some(),
                    allocation_words,
                }
            }
        }
    }

    fn prepare_map_update_point_candidate(
        &self,
        lease: &SchedulerTermLease,
        existing_roots: &[ExecutionWord],
        receipt: &PreparedMapUpdatePointReceipt,
        baseline: Option<RegionSetFragmentInstallVHeapBase>,
        faults: &RelocationFaultSelector,
        root_coverage: MapUpdatePointRootCoverage,
    ) -> Result<PreparedRegionSetMapUpdatePoint, RegionSetMapUpdatePointRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(|_| RegionSetMapUpdatePointRejection::TermDomain)?;
        let current_map = existing_roots
            .get(receipt.current_map_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        self.shallow_validate_root_word(&identity, current_map)
            .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?;
        let key = existing_roots
            .get(receipt.key_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let value = existing_roots
            .get(receipt.value_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let removing = matches!(
            receipt.route,
            PreparedMapUpdatePointRoute::FlatRemove { .. }
                | PreparedMapUpdatePointRoute::DirectHamtRemove { .. }
                | PreparedMapUpdatePointRoute::OverlayRemove { .. }
                | PreparedMapUpdatePointRoute::BaseRemove { .. }
                | PreparedMapUpdatePointRoute::RemoveMissing
        );
        if !removing
            && (receipt.current_map_role == receipt.key_role
                || receipt.current_map_role == receipt.value_role)
        {
            return Err(RegionSetMapUpdatePointRejection::RootOrdinal);
        }
        let identity = self
            .root_scan_identity(lease)
            .map_err(|_| RegionSetMapUpdatePointRejection::TermDomain)?;
        for word in [key, value] {
            self.shallow_validate_root_word(&identity, word)
                .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?;
        }
        if matches!(receipt.route, PreparedMapUpdatePointRoute::RemoveMissing) {
            if self
                .map_update_direct_flat_shape(current_map)
                .ok()
                .flatten()
                .is_none()
                && self
                    .map_update_direct_hamt_shape(current_map)
                    .ok()
                    .flatten()
                    .is_none()
                && self.map_update_flat_descriptor(current_map).is_none()
                && self.map_update_hamt_descriptor(current_map).is_none()
            {
                return Err(RegionSetMapUpdatePointRejection::SourceChanged);
            }
            return Ok(PreparedRegionSetMapUpdatePoint::NoOp);
        }
        if matches!(
            receipt.route,
            PreparedMapUpdatePointRoute::FlatReplace { .. }
                | PreparedMapUpdatePointRoute::FlatRemove { .. }
                | PreparedMapUpdatePointRoute::FlatInsert { .. }
                | PreparedMapUpdatePointRoute::FlatPromote { .. }
        ) {
            return self.prepare_flat_map_update_point_candidate(
                lease,
                existing_roots,
                receipt,
                baseline,
                faults,
                root_coverage,
            );
        }
        if matches!(
            receipt.route,
            PreparedMapUpdatePointRoute::DirectHamtReplace { .. }
                | PreparedMapUpdatePointRoute::DirectHamtInsert { .. }
                | PreparedMapUpdatePointRoute::DirectHamtRemove { .. }
        ) {
            return self.prepare_direct_hamt_map_update_point_candidate(
                lease,
                existing_roots,
                receipt,
                baseline,
                faults,
                root_coverage,
            );
        }
        let descriptor = self
            .map_update_hamt_descriptor(current_map)
            .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?;

        let base_route = descriptor
            .store
            .prepare_map_update_query_route(receipt.hash)
            .map_err(map_map_update_point_persistent_rejection)?;
        let overlay_route = descriptor
            .origins
            .map
            .prepare_query_route(receipt.hash)
            .map_err(|rejection| {
                map_map_update_point_persistent_rejection(map_overlay_query_rejection(rejection))
            })?;
        if base_route.candidate_count() != receipt.base_candidate_count
            || base_route.route_depth() != receipt.base_depth
            || overlay_route.candidate_count() != receipt.overlay_candidate_count
            || overlay_route.report().route_depth != receipt.overlay_depth
        {
            return Err(RegionSetMapUpdatePointRejection::RouteChanged);
        }

        // The retained route owns one immutable HAMT version for this stopped
        // point transaction. Resolve its selected origin pair once; both the
        // no-op check and binary lease proof must inspect those same tokens.
        let overlay_selected = match receipt.route {
            PreparedMapUpdatePointRoute::Overlay { candidate }
            | PreparedMapUpdatePointRoute::OverlayRemove { candidate } => {
                let selected = overlay_route
                    .candidate(candidate)
                    .map_err(|rejection| {
                        map_map_update_point_persistent_rejection(map_overlay_query_rejection(
                            rejection,
                        ))
                    })?
                    .ok_or(RegionSetMapUpdatePointRejection::RouteChanged)?;
                Some((*selected.key(), *selected.value()))
            }
            _ => None,
        };

        if let PreparedMapUpdatePointRoute::Base { candidate, .. } = receipt.route {
            let current_value = base_route
                .candidate_value(candidate)
                .map_err(map_map_update_point_persistent_rejection)?;
            if map_update_same_portable_word(value, current_value) {
                return Ok(PreparedRegionSetMapUpdatePoint::NoOp);
            }
        }

        if let PreparedMapUpdatePointRoute::Overlay { .. } = receipt.route {
            let current_value = overlay_selected
                .expect("an overlay route retains its selected origin pair")
                .1;
            let source = LiveB5Source::open_region_set_detach(self)
                .map_err(map_map_update_point_relocation_rejection)?;
            let qualified = source
                .qualify_resident_map_origin(
                    descriptor,
                    current_value,
                    ResidentMapOriginRole::Value,
                    RelocationWordLocation::Root(receipt.current_map_role),
                )
                .map_err(map_map_update_point_relocation_rejection)?;
            let stored_value = qualified
                .descriptor
                .child(qualified.offset)
                .ok_or(RegionSetMapUpdatePointRejection::OwnerStorage)?;
            if stored_value.raw() == value.raw() {
                return Ok(PreparedRegionSetMapUpdatePoint::NoOp);
            }
        }

        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_map_update_point_relocation_rejection)?;
        let new_result_index = source.descriptor.cold_len;
        let removing = matches!(
            receipt.route,
            PreparedMapUpdatePointRoute::OverlayRemove { .. }
                | PreparedMapUpdatePointRoute::BaseRemove { .. }
        );
        // Replacing or removing only portable immediates cannot change the
        // reachable external-binary lease set. Qualify the selected old pair
        // too: the route receipt records an ordinal, not an equality proof.
        let no_binary_delta = if is_immediate_execution_word(key)
            && (removing || is_immediate_execution_word(value))
        {
            match receipt.route {
                PreparedMapUpdatePointRoute::Missing { .. } => true,
                PreparedMapUpdatePointRoute::Base { candidate, .. }
                | PreparedMapUpdatePointRoute::BaseRemove { candidate } => {
                    base_route
                        .candidate_key(candidate)
                        .map_err(map_map_update_point_persistent_rejection)?
                        .as_inline()
                        .is_some()
                        && base_route
                            .candidate_value(candidate)
                            .map_err(map_map_update_point_persistent_rejection)?
                            .as_inline()
                            .is_some()
                }
                PreparedMapUpdatePointRoute::Overlay { .. }
                | PreparedMapUpdatePointRoute::OverlayRemove { .. } => {
                    let (old_key_token, old_value_token) = overlay_selected
                        .expect("an overlay route retains its selected origin pair");
                    let old_key = source
                        .qualify_resident_map_origin(
                            descriptor,
                            old_key_token,
                            ResidentMapOriginRole::Key,
                            RelocationWordLocation::Root(receipt.current_map_role),
                        )
                        .map_err(map_map_update_point_relocation_rejection)?;
                    let old_value = source
                        .qualify_resident_map_origin(
                            descriptor,
                            old_value_token,
                            ResidentMapOriginRole::Value,
                            RelocationWordLocation::Root(receipt.current_map_role),
                        )
                        .map_err(map_map_update_point_relocation_rejection)?;
                    is_immediate_execution_word(
                        old_key
                            .descriptor
                            .child(old_key.offset)
                            .ok_or(RegionSetMapUpdatePointRejection::OwnerStorage)?,
                    ) && is_immediate_execution_word(
                        old_value
                            .descriptor
                            .child(old_value.offset)
                            .ok_or(RegionSetMapUpdatePointRejection::OwnerStorage)?,
                    )
                }
                PreparedMapUpdatePointRoute::FlatReplace { .. }
                | PreparedMapUpdatePointRoute::FlatInsert { .. }
                | PreparedMapUpdatePointRoute::FlatPromote { .. }
                | PreparedMapUpdatePointRoute::FlatRemove { .. }
                | PreparedMapUpdatePointRoute::DirectHamtReplace { .. }
                | PreparedMapUpdatePointRoute::DirectHamtInsert { .. }
                | PreparedMapUpdatePointRoute::DirectHamtRemove { .. }
                | PreparedMapUpdatePointRoute::RemoveMissing => false,
            }
        } else {
            false
        };
        let new_origin_index = new_result_index
            .checked_add(1)
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let new_cold_len = source
            .descriptor
            .cold_len
            .checked_add(if removing { 1 } else { 2 })
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let incoming = if removing {
            None
        } else {
            let new_one_based = u32::try_from(new_cold_len)
                .map_err(|_| RegionSetMapUpdatePointRejection::RootOrdinal)?;
            let token = |offset| {
                ExecutionWord::external(ExternalKind::Boxed, new_one_based, offset)
                    .map(|word| ResidentMapOriginToken {
                        word,
                        generation: DescriptorSlotGeneration::INITIAL,
                    })
                    .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)
            };
            Some((
                token(ResidentMapOriginDescriptor::KEY_OFFSET)?,
                token(ResidentMapOriginDescriptor::VALUE_OFFSET)?,
            ))
        };

        let (replacement_store, replacement_overlay) = match receipt.route {
            PreparedMapUpdatePointRoute::Overlay { candidate } => {
                let (incoming_key, incoming_value) =
                    incoming.ok_or(RegionSetMapUpdatePointRejection::InvalidPoint)?;
                let selected = overlay_route.select(candidate).map_err(|rejection| {
                    map_map_update_point_persistent_rejection(map_overlay_query_rejection(
                        rejection,
                    ))
                })?;
                let prepared = selected
                    .try_prepare_replace(incoming_key, incoming_value)
                    .map_err(|failure| {
                        let (cause, _, _, _) = failure.into_parts();
                        map_map_update_point_persistent_rejection(map_overlay_query_rejection(
                            cause,
                        ))
                    })?;
                let mutation = prepared.commit();
                (
                    Arc::clone(&descriptor.store),
                    Arc::new(ResidentMapOriginOverlay::changed(mutation.map)),
                )
            }
            PreparedMapUpdatePointRoute::Base {
                candidate,
                insertion,
            } => {
                let (incoming_key, incoming_value) =
                    incoming.ok_or(RegionSetMapUpdatePointRejection::InvalidPoint)?;
                let prepared_base = base_route
                    .try_prepare_selected_remove(candidate)
                    .map_err(map_map_update_point_persistent_rejection)?;
                let prepared_overlay = overlay_route
                    .try_prepare_missing_insert(incoming_key, incoming_value, insertion)
                    .map_err(|failure| {
                        let (cause, _, _, _, _) = failure.into_parts();
                        map_map_update_point_persistent_rejection(map_overlay_query_rejection(
                            cause,
                        ))
                    })?;
                (
                    Arc::new(prepared_base.commit()),
                    Arc::new(ResidentMapOriginOverlay::changed(
                        prepared_overlay.commit().map,
                    )),
                )
            }
            PreparedMapUpdatePointRoute::Missing { insertion } => {
                let (incoming_key, incoming_value) =
                    incoming.ok_or(RegionSetMapUpdatePointRejection::InvalidPoint)?;
                let prepared_overlay = overlay_route
                    .try_prepare_missing_insert(incoming_key, incoming_value, insertion)
                    .map_err(|failure| {
                        let (cause, _, _, _, _) = failure.into_parts();
                        map_map_update_point_persistent_rejection(map_overlay_query_rejection(
                            cause,
                        ))
                    })?;
                (
                    Arc::clone(&descriptor.store),
                    Arc::new(ResidentMapOriginOverlay::changed(
                        prepared_overlay.commit().map,
                    )),
                )
            }
            PreparedMapUpdatePointRoute::OverlayRemove { candidate } => {
                let selected = overlay_route.select(candidate).map_err(|rejection| {
                    map_map_update_point_persistent_rejection(map_overlay_query_rejection(
                        rejection,
                    ))
                })?;
                let prepared = selected.try_prepare_remove().map_err(|failure| {
                    let (cause, _) = failure.into_parts();
                    map_map_update_point_persistent_rejection(map_overlay_query_rejection(cause))
                })?;
                (
                    Arc::clone(&descriptor.store),
                    Arc::new(ResidentMapOriginOverlay::changed(prepared.commit().map)),
                )
            }
            PreparedMapUpdatePointRoute::BaseRemove { candidate } => {
                let prepared = base_route
                    .try_prepare_selected_remove(candidate)
                    .map_err(map_map_update_point_persistent_rejection)?;
                let overlay = if descriptor.origins.lineage.is_some() {
                    Arc::clone(&descriptor.origins)
                } else {
                    Arc::new(ResidentMapOriginOverlay::changed(OtpHamtMap::new()))
                };
                (Arc::new(prepared.commit()), overlay)
            }
            PreparedMapUpdatePointRoute::FlatReplace { .. }
            | PreparedMapUpdatePointRoute::FlatInsert { .. }
            | PreparedMapUpdatePointRoute::FlatPromote { .. }
            | PreparedMapUpdatePointRoute::FlatRemove { .. }
            | PreparedMapUpdatePointRoute::DirectHamtReplace { .. }
            | PreparedMapUpdatePointRoute::DirectHamtInsert { .. }
            | PreparedMapUpdatePointRoute::DirectHamtRemove { .. }
            | PreparedMapUpdatePointRoute::RemoveMissing => {
                unreachable!("Flat points take the separate stopped builder")
            }
        };
        // A new young HAMT descriptor retains its Store leases separately,
        // even when the immutable Store is shared with the original map.
        // Its exact census is the only new binary charge; origin children
        // merely alias resident words already covered by the physical baseline.
        let append_store_words = if (baseline.is_some() || no_binary_delta)
            && !faults.is_selected()
            && new_cold_len <= source.descriptor.cold_capacity
        {
            let words = if replacement_store.is_empty()
                || (Arc::ptr_eq(&replacement_store, &descriptor.store)
                    && baseline.is_some_and(|base| {
                        base.young_binary_words == 0 && base.old_binary_words == 0
                    })) {
                0
            } else {
                replacement_store
                    .external_lease_census()
                    .map_err(map_map_update_point_persistent_rejection)?
                    .observation
                    .retained_words
            };
            // Without a supplied baseline, preserve the original zero-delta
            // proof and complete-root fallback for binary-bearing Stores.
            (words == 0 || baseline.is_some()).then_some(words)
        } else {
            None
        };
        if let Some(append_store_words) = append_store_words {
            let result_plan = DescriptorRecordPlan {
                kind: DescriptorRecordKind::HamtMap,
                index: new_result_index,
            };
            let origin_plan = (!removing).then_some(DescriptorRecordPlan {
                kind: DescriptorRecordKind::ResidentMapOrigin,
                index: new_result_index + 1,
            });
            {
                let binary_vheap_words = if let Some(baseline) = baseline {
                    (
                        baseline
                            .young_binary_words
                            .checked_add(append_store_words)
                            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?,
                        baseline.old_binary_words,
                    )
                } else {
                    let scan = self
                        .scan_binary_vheap(existing_roots)
                        .map_err(map_map_update_point_relocation_rejection)?;
                    (scan.young_words, scan.old_words)
                };
                faults
                    .check(RelocationFaultPoint::BeforeCandidateValidation)
                    .map_err(map_map_update_point_relocation_rejection)?;
                faults
                    .check(RelocationFaultPoint::AfterCandidateValidation)
                    .map_err(map_map_update_point_relocation_rejection)?;
                faults
                    .check(RelocationFaultPoint::BeforeSwap)
                    .map_err(map_map_update_point_relocation_rejection)?;
                let result_word = ExecutionWord::external(
                    ExternalKind::Boxed,
                    u32::try_from(new_result_index + 1)
                        .map_err(|_| RegionSetMapUpdatePointRejection::RootOrdinal)?,
                    0,
                )
                .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
                let origin = if removing {
                    None
                } else {
                    Some(ResidentMapOriginDescriptor::new([key, value]))
                };
                let result = HamtDescriptor::relocated(
                    replacement_store,
                    HamtSemanticAuthority::Hybrid {
                        plan: Arc::clone(descriptor.semantic_plan()),
                    },
                    replacement_overlay,
                    BinaryLeaseGeneration::Young,
                );
                return Ok(PreparedRegionSetMapUpdatePoint::Append {
                    result,
                    origin,
                    result_plan,
                    origin_plan,
                    result_word,
                    result_root_ordinal: receipt.current_map_role,
                    new_cold_len,
                    binary_vheap_words,
                    allocation_words: 0,
                });
            }
        }
        if matches!(root_coverage, MapUpdatePointRootCoverage::Local) {
            return Ok(PreparedRegionSetMapUpdatePoint::NeedsInventory);
        }
        let source = LiveB5Source::open(self).map_err(map_map_update_point_relocation_rejection)?;
        let cold_capacity = source.descriptor.cold_capacity.max(
            new_cold_len
                .checked_next_power_of_two()
                .ok_or(RegionSetMapUpdatePointRejection::Allocation)?,
        );
        let descriptor_layout = CanonicalDescriptor {
            young_len: source.descriptor.young_len,
            young_fragment_words: source.descriptor.young_fragment_words,
            young_survivor_words: source.descriptor.young_survivor_words,
            young_capacity: source.descriptor.young_capacity,
            old_len: source.descriptor.old_len,
            old_capacity: source.descriptor.old_capacity,
            cold_len: new_cold_len,
            cold_capacity,
        };
        validate_canonical_descriptor_for_build(descriptor_layout)
            .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(new_cold_len)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        if !has_exact_capacity(&record_kinds, new_cold_len) {
            return Err(RegionSetMapUpdatePointRejection::Allocation);
        }
        record_kinds.extend(source.record_kinds());
        record_kinds.push(DescriptorRecordKind::HamtMap);
        if !removing {
            record_kinds.push(DescriptorRecordKind::ResidentMapOrigin);
        }
        let layout = B5LayoutPlan::prepare_descriptor(Some(descriptor_layout), &record_kinds)
            .map_err(map_map_update_point_build_rejection)?;
        let mut draft = begin_stopped_replacement(
            Some(lease),
            &source,
            Some(descriptor_layout),
            layout,
            faults,
            None,
            None,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            DirectSpace::Young,
            descriptor_layout.young_capacity,
            faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        initialize_relocated_direct_space(
            &mut draft,
            &source,
            DirectSpace::Old,
            descriptor_layout.old_capacity,
            faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        let mut rewritten_roots =
            rewrite_stopped_roots(existing_roots, &source, draft.core(), faults, &mut work)
                .map_err(map_map_update_point_relocation_rejection)?;
        let replacement = HamtDescriptor::relocated(
            replacement_store,
            HamtSemanticAuthority::Hybrid {
                plan: Arc::clone(descriptor.semantic_plan()),
            },
            replacement_overlay,
            BinaryLeaseGeneration::Young,
        );
        initialize_relocated_descriptors(&mut draft, &source, None, faults, &mut work)
            .map_err(map_map_update_point_relocation_rejection)?;
        let result_plan = draft
            .plan
            .records
            .get(new_result_index)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::OwnerStorage)?;
        if result_plan.kind != DescriptorRecordKind::HamtMap
            || new_result_index != draft.core().cold.len()
        {
            return Err(RegionSetMapUpdatePointRejection::OwnerStorage);
        }
        // the private draft reserves this exact next Hamt record and
        // the initialized prefix excludes it.
        write_hamt_descriptor_record(draft.core_mut(), result_plan, replacement)
            .expect("the private draft reserves the checked HAMT extent");
        initialize_relocated_descriptor_slot(
            &mut draft,
            new_result_index,
            DescriptorSlotGeneration::INITIAL,
            HeapObjectAge::Fresh,
            HeapObjectPlacement::Heap,
            result_plan,
            faults,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        if !removing {
            let origin = ResidentMapOriginDescriptor::new([
                rewritten_roots[receipt.key_role],
                rewritten_roots[receipt.value_role],
            ]);
            let origin_plan = write_resident_descriptor_record(
                &mut draft,
                new_origin_index,
                ResidentDescriptorInput::MapOrigin(origin),
            )
            .map_err(map_map_update_point_build_rejection)?;
            initialize_relocated_descriptor_slot(
                &mut draft,
                new_origin_index,
                DescriptorSlotGeneration::INITIAL,
                HeapObjectAge::Fresh,
                HeapObjectPlacement::Heap,
                origin_plan,
                faults,
            )
            .map_err(map_map_update_point_relocation_rejection)?;
        }
        rewritten_roots[receipt.current_map_role] = ExecutionWord::external(
            ExternalKind::Boxed,
            u32::try_from(new_result_index + 1)
                .map_err(|_| RegionSetMapUpdatePointRejection::RootOrdinal)?,
            0,
        )
        .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
        draft
            .validate_before_publication(Some(descriptor_layout))
            .map_err(map_map_update_point_build_rejection)?;
        faults
            .check(RelocationFaultPoint::BeforeCandidateValidation)
            .map_err(map_map_update_point_relocation_rejection)?;
        let retirement = source.retirement_plan();
        let candidate = draft
            .publish()
            .map_err(map_map_update_point_relocation_rejection)?;
        let binary_vheap = candidate
            .scan_binary_vheap(&rewritten_roots)
            .map_err(map_map_update_point_relocation_rejection)?;
        faults
            .check(RelocationFaultPoint::AfterCandidateValidation)
            .map_err(map_map_update_point_relocation_rejection)?;
        faults
            .check(RelocationFaultPoint::BeforeSwap)
            .map_err(map_map_update_point_relocation_rejection)?;
        Ok(PreparedRegionSetMapUpdatePoint::Changed {
            candidate,
            rewritten_roots,
            result_root_ordinal: receipt.current_map_role,
            binary_vheap_words: (binary_vheap.young_words, binary_vheap.old_words),
            retirement,
            allocation_words: 0,
        })
    }

    fn prepare_flat_map_update_point_candidate(
        &self,
        lease: &SchedulerTermLease,
        existing_roots: &[ExecutionWord],
        receipt: &PreparedMapUpdatePointReceipt,
        baseline: Option<RegionSetFragmentInstallVHeapBase>,
        faults: &RelocationFaultSelector,
        root_coverage: MapUpdatePointRootCoverage,
    ) -> Result<PreparedRegionSetMapUpdatePoint, RegionSetMapUpdatePointRejection> {
        let current_map = existing_roots
            .get(receipt.current_map_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let membership_pair = match receipt.route {
            PreparedMapUpdatePointRoute::FlatReplace { pair, .. }
            | PreparedMapUpdatePointRoute::FlatRemove { pair, .. } => Some(pair),
            _ => None,
        };
        if let Some(view) = self
            .map_update_direct_flat_view(current_map, membership_pair)
            .map_err(|rejection| match rejection {
                PreparedMapUpdateSemanticPlanRejection::Allocation => {
                    RegionSetMapUpdatePointRejection::Allocation
                }
                _ => RegionSetMapUpdatePointRejection::SourceChanged,
            })?
        {
            return self.prepare_direct_flat_map_update_point_candidate(
                lease,
                existing_roots,
                receipt,
                view,
                baseline,
                faults,
                root_coverage,
            );
        }

        // A legacy cold Flat descriptor has no shared keys tuple. Convert its
        // checked physical pairs into the same direct-map writer used by
        // Fragment and LiteralArea Flat maps. The replacement receives a real
        // keys Tuple and never publishes another cold Flat descriptor.
        let (reference, descriptor) = self
            .map_update_flat_descriptor(current_map)
            .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?;
        if descriptor.order != FlatMapPhysicalOrder::CanonicalAtBuild
            || descriptor.pair_count != receipt.base_candidate_count
        {
            return Err(RegionSetMapUpdatePointRejection::RouteChanged);
        }
        let child_count = descriptor
            .pair_count
            .checked_mul(2)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        if descriptor.children.slots.len() != child_count {
            return Err(RegionSetMapUpdatePointRejection::SourceChanged);
        }
        let mut keys = Vec::new();
        let mut values = Vec::new();
        keys.try_reserve_exact(descriptor.pair_count)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        values
            .try_reserve_exact(descriptor.pair_count)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        let membership_physical_pair = membership_pair
            .filter(|pair| *pair < descriptor.pair_count)
            .map(|pair| {
                LiveRegionSemanticSource::flat_map_physical_pair(descriptor, pair)
                    .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)
            })
            .transpose()?;
        for physical_pair in 0..descriptor.pair_count {
            keys.push(
                LiveRegionSemanticSource::flat_map_loader_field_word(descriptor, physical_pair)
                    .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?,
            );
            values.push(
                LiveRegionSemanticSource::flat_map_loader_field_word(
                    descriptor,
                    descriptor.pair_count + physical_pair,
                )
                .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?,
            );
        }
        let view = DirectFlatMapUpdateView {
            source_word: current_map,
            pair_count: descriptor.pair_count,
            keys_tuple: None,
            descriptor_reference: Some(reference),
            source_hamt: false,
            membership_physical_pair,
            keys,
            values,
        };
        self.prepare_direct_flat_map_update_point_candidate(
            lease,
            existing_roots,
            receipt,
            view,
            baseline,
            faults,
            root_coverage,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one flat-map update candidate uses its exact source view, roles, baseline, and fault receipt"
    )]
    fn prepare_direct_flat_map_update_point_candidate(
        &self,
        lease: &SchedulerTermLease,
        existing_roots: &[ExecutionWord],
        receipt: &PreparedMapUpdatePointReceipt,
        view: DirectFlatMapUpdateView,
        baseline: Option<RegionSetFragmentInstallVHeapBase>,
        faults: &RelocationFaultSelector,
        root_coverage: MapUpdatePointRootCoverage,
    ) -> Result<PreparedRegionSetMapUpdatePoint, RegionSetMapUpdatePointRejection> {
        const FLAT_MAP_LIMIT: usize = 32;
        let expected_child_count = view
            .pair_count
            .checked_mul(2)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        if view.keys.len() != view.pair_count || view.values.len() != view.pair_count {
            return Err(RegionSetMapUpdatePointRejection::SourceChanged);
        }
        let incoming_key = existing_roots
            .get(receipt.key_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let incoming_value = existing_roots
            .get(receipt.value_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let (replace, remove, position, replacement_pair_count) = match receipt.route {
            PreparedMapUpdatePointRoute::FlatReplace { pair, pair_count }
                if pair_count == view.pair_count && pair < pair_count =>
            {
                let physical_pair = view
                    .membership_physical_pair
                    .ok_or(RegionSetMapUpdatePointRejection::RouteChanged)?;
                if incoming_value.raw() == view.values[physical_pair].raw() {
                    return Ok(PreparedRegionSetMapUpdatePoint::NoOp);
                }
                (true, false, physical_pair, pair_count)
            }
            PreparedMapUpdatePointRoute::FlatRemove { pair, pair_count }
            | PreparedMapUpdatePointRoute::DirectHamtRemove {
                candidate: pair,
                pair_count,
            } if pair_count == view.pair_count && pair < pair_count => {
                let physical_pair = view
                    .membership_physical_pair
                    .ok_or(RegionSetMapUpdatePointRejection::RouteChanged)?;
                (false, true, physical_pair, pair_count - 1)
            }
            PreparedMapUpdatePointRoute::FlatInsert {
                insertion,
                pair_count,
            } if pair_count == view.pair_count && insertion <= pair_count => {
                let replacement_pair_count = pair_count
                    .checked_add(1)
                    .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
                if replacement_pair_count > FLAT_MAP_LIMIT {
                    return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
                }
                (false, false, insertion, replacement_pair_count)
            }
            PreparedMapUpdatePointRoute::FlatPromote { .. } => {
                return self.prepare_direct_flat_map_promotion_candidate(
                    lease,
                    existing_roots,
                    receipt,
                    view,
                    baseline,
                    faults,
                    root_coverage,
                );
            }
            _ => return Err(RegionSetMapUpdatePointRejection::RouteChanged),
        };

        let map_words = replacement_pair_count
            .checked_add(3)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        let reuse_keys_tuple = replace && view.keys_tuple.is_some();
        let tuple_words = if reuse_keys_tuple || replacement_pair_count == 0 {
            0
        } else {
            replacement_pair_count
                .checked_add(1)
                .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?
        };
        let physical_words = map_words
            .checked_add(tuple_words)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        let allocation_words = physical_words;

        let mut keys = Vec::new();
        let mut values = Vec::new();
        keys.try_reserve_exact(replacement_pair_count)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        values
            .try_reserve_exact(replacement_pair_count)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        for output_pair in 0..replacement_pair_count {
            if !replace && !remove && output_pair == position {
                keys.push(incoming_key);
                values.push(incoming_value);
                continue;
            }
            let source_pair = if remove && output_pair >= position {
                output_pair + 1
            } else if !replace && output_pair > position {
                output_pair - 1
            } else {
                output_pair
            };
            keys.push(view.keys[source_pair]);
            values.push(if replace && output_pair == position {
                incoming_value
            } else {
                view.values[source_pair]
            });
        }

        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_map_update_point_relocation_rejection)?;
        let map_word = existing_roots
            .get(receipt.current_map_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        if map_word != view.source_word {
            return Err(RegionSetMapUpdatePointRejection::SourceChanged);
        }
        let source_matches = if view.source_hamt {
            self.map_update_direct_hamt_shape(map_word)
                .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?
                .is_some_and(|(_, pair_count)| pair_count == view.pair_count)
        } else if let Some(expected_reference) = view.descriptor_reference {
            self.map_update_flat_descriptor(map_word)
                .is_some_and(|(reference, descriptor)| {
                    reference == expected_reference
                        && descriptor.order == FlatMapPhysicalOrder::CanonicalAtBuild
                        && descriptor.pair_count == view.pair_count
                        && descriptor.children.slots.len() == expected_child_count
                })
        } else {
            self.map_update_direct_flat_shape(map_word)
                .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?
                .is_some_and(|shape| {
                    shape.source_word == view.source_word
                        && shape.pair_count == view.pair_count
                        && Some(shape.keys_tuple) == view.keys_tuple
                })
        };
        if !source_matches {
            return Err(RegionSetMapUpdatePointRejection::SourceChanged);
        }
        let descriptor = source.descriptor;
        let start = descriptor.young_len;
        let end = start
            .checked_add(physical_words)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        if matches!(root_coverage, MapUpdatePointRootCoverage::Local) && baseline.is_none() {
            return Ok(PreparedRegionSetMapUpdatePoint::NeedsInventory);
        }
        let binary_vheap_words = match baseline {
            Some(baseline) => (baseline.young_binary_words, baseline.old_binary_words),
            None => {
                let scan = collection::scan_reachable_binary_leases(&source, existing_roots)
                    .map_err(map_map_update_point_relocation_rejection)?;
                (scan.young_words, scan.old_words)
            }
        };
        if end <= descriptor.young_capacity
            && collection::direct_tail_fits(descriptor, end)
            && source
                .young_range_is_vacant(start, end)
                .map_err(map_map_update_point_relocation_rejection)?
        {
            let key_tuple = if reuse_keys_tuple {
                view.keys_tuple
                    .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?
            } else if replacement_pair_count == 0 {
                ExecutionWord::empty_tuple()
            } else {
                let tuple_start = start
                    .checked_add(map_words)
                    .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
                let pointer =
                    destination_direct_pointer(source.core, DirectSpace::Young, tuple_start)
                        .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
                ExecutionWord::direct(pointer, DirectKind::Boxed)
                    .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?
            };
            let mut words = BuildVec::new_in(capture_allocator());
            words
                .try_reserve_exact(physical_words)
                .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
            words.push(
                ObjectStorageWord::header(
                    ObjectKind::FlatMap,
                    u64::try_from(replacement_pair_count + 2)
                        .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
                )
                .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
            );
            words.push(ObjectStorageWord::from_raw(
                u64::try_from(replacement_pair_count)
                    .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
            ));
            words.push(ObjectStorageWord::execution(key_tuple));
            words.extend(values.iter().copied().map(ObjectStorageWord::execution));
            if tuple_words != 0 {
                words.push(
                    ObjectStorageWord::header(
                        ObjectKind::Tuple,
                        u64::try_from(replacement_pair_count)
                            .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
                    )
                    .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
                );
                words.extend(keys.iter().copied().map(ObjectStorageWord::execution));
            }
            let mut starts = BuildVec::new_in(capture_allocator());
            starts
                .try_reserve_exact(physical_words)
                .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
            starts.push(DirectStartMetadata::allocated(
                DirectStartShape::Boxed,
                HeapObjectPlacement::Heap,
            ));
            starts.extend((0..map_words - 1).map(|_| {
                DirectStartMetadata::allocated(
                    DirectStartShape::Interior,
                    HeapObjectPlacement::Heap,
                )
            }));
            if tuple_words != 0 {
                starts.push(DirectStartMetadata::allocated(
                    DirectStartShape::Boxed,
                    HeapObjectPlacement::Heap,
                ));
                starts.extend((0..replacement_pair_count).map(|_| {
                    DirectStartMetadata::allocated(
                        DirectStartShape::Interior,
                        HeapObjectPlacement::Heap,
                    )
                }));
            }
            let pointer = destination_direct_pointer(source.core, DirectSpace::Young, start)
                .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
            let result_word = ExecutionWord::direct(pointer, DirectKind::Boxed)
                .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
            faults
                .check(RelocationFaultPoint::BeforeCandidateValidation)
                .map_err(map_map_update_point_relocation_rejection)?;
            faults
                .check(RelocationFaultPoint::AfterCandidateValidation)
                .map_err(map_map_update_point_relocation_rejection)?;
            faults
                .check(RelocationFaultPoint::BeforeSwap)
                .map_err(map_map_update_point_relocation_rejection)?;
            return Ok(PreparedRegionSetMapUpdatePoint::FlatAppend {
                tail: PreparedTermBuildTail {
                    placement: HeapObjectPlacement::Heap,
                    publication: source.marker().pin_receipt(),
                    descriptor,
                    young_end: end,
                    cold_end: descriptor.cold_len,
                    words,
                    starts: PreparedTermTailStarts::Owned(starts),
                    records: BuildVec::new_in(capture_allocator()),
                },
                result_word,
                result_root_ordinal: receipt.current_map_role,
                binary_vheap_words,
                allocation_words,
            });
        }
        if matches!(root_coverage, MapUpdatePointRootCoverage::Local) {
            return Ok(PreparedRegionSetMapUpdatePoint::NeedsInventory);
        }

        // When the direct tail does not fit, reserve the canonical graph in a
        // stopped replacement and rewrite every child against the candidate
        // owner. A direct source may reuse its keys Tuple for a replacement;
        // a cold descriptor source must materialize a new Tuple.
        let (mut draft, descriptor_layout, mut rewritten_roots, mut work) =
            Self::prepare_map_point_direct_growth(
                lease,
                &source,
                existing_roots,
                physical_words,
                faults,
            )?;

        let rewrite_child = |word: ExecutionWord,
                             draft: &B5Draft,
                             work: &mut B5RelocationWork|
         -> Result<ExecutionWord, RegionSetMapUpdatePointRejection> {
            let rewritten = source
                .rewrite_execution_word(word, RelocationWordLocation::Root(0), draft.core(), work)
                .map_err(map_map_update_point_relocation_rejection)?;
            work.interior_words_rewritten = work
                .interior_words_rewritten
                .checked_add(1)
                .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
            Ok(rewritten)
        };
        let mut rewritten_keys = Vec::new();
        let mut rewritten_values = Vec::new();
        rewritten_keys
            .try_reserve_exact(replacement_pair_count)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        rewritten_values
            .try_reserve_exact(replacement_pair_count)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        for (key, value) in keys.iter().copied().zip(values.iter().copied()) {
            rewritten_keys.push(rewrite_child(key, &draft, &mut work)?);
            rewritten_values.push(rewrite_child(value, &draft, &mut work)?);
        }

        let key_tuple = if replacement_pair_count == 0 {
            ExecutionWord::empty_tuple()
        } else if reuse_keys_tuple {
            rewrite_child(
                view.keys_tuple
                    .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?,
                &draft,
                &mut work,
            )?
        } else {
            let tuple_start = start
                .checked_add(map_words)
                .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
            let pointer = destination_direct_pointer(draft.core(), DirectSpace::Young, tuple_start)
                .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
            ExecutionWord::direct(pointer, DirectKind::Boxed)
                .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?
        };
        let mut words = BuildVec::new_in(capture_allocator());
        words
            .try_reserve_exact(physical_words)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        words.push(
            ObjectStorageWord::header(
                ObjectKind::FlatMap,
                u64::try_from(replacement_pair_count + 2)
                    .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
            )
            .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
        );
        words.push(ObjectStorageWord::from_raw(
            u64::try_from(replacement_pair_count)
                .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
        ));
        words.push(ObjectStorageWord::execution(key_tuple));
        words.extend(
            rewritten_values
                .iter()
                .copied()
                .map(ObjectStorageWord::execution),
        );
        if tuple_words != 0 {
            words.push(
                ObjectStorageWord::header(
                    ObjectKind::Tuple,
                    u64::try_from(replacement_pair_count)
                        .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
                )
                .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?,
            );
            words.extend(
                rewritten_keys
                    .iter()
                    .copied()
                    .map(ObjectStorageWord::execution),
            );
        }
        if words.len() != physical_words {
            return Err(RegionSetMapUpdatePointRejection::OwnerStorage);
        }
        for (offset, word) in words.into_iter().enumerate() {
            write_relocated_direct_word(
                &mut draft,
                DirectSpace::Young,
                start + offset,
                word,
                faults,
            )
            .map_err(map_map_update_point_relocation_rejection)?;
            let shape = if offset == 0 || (tuple_words != 0 && offset == map_words) {
                DirectStartShape::Boxed
            } else {
                DirectStartShape::Interior
            };
            draft
                .core_mut()
                .young
                .set_start(
                    start + offset,
                    DirectStartMetadata::allocated(shape, HeapObjectPlacement::Heap),
                )
                .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
        }
        rewritten_roots[receipt.current_map_role] = ExecutionWord::direct(
            destination_direct_pointer(draft.core(), DirectSpace::Young, start)
                .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?,
            DirectKind::Boxed,
        )
        .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
        draft
            .validate_before_publication(Some(descriptor_layout))
            .map_err(map_map_update_point_build_rejection)?;
        faults
            .check(RelocationFaultPoint::BeforeCandidateValidation)
            .map_err(map_map_update_point_relocation_rejection)?;
        let retirement = source.retirement_plan();
        let candidate = draft
            .publish()
            .map_err(map_map_update_point_relocation_rejection)?;
        let binary_vheap = candidate
            .scan_binary_vheap(&rewritten_roots)
            .map_err(map_map_update_point_relocation_rejection)?;
        faults
            .check(RelocationFaultPoint::AfterCandidateValidation)
            .map_err(map_map_update_point_relocation_rejection)?;
        faults
            .check(RelocationFaultPoint::BeforeSwap)
            .map_err(map_map_update_point_relocation_rejection)?;
        Ok(PreparedRegionSetMapUpdatePoint::Changed {
            candidate,
            rewritten_roots,
            result_root_ordinal: receipt.current_map_role,
            binary_vheap_words: (binary_vheap.young_words, binary_vheap.old_words),
            retirement,
            allocation_words,
        })
    }

    #[allow(
        clippy::type_complexity,
        reason = "the private tuple is frozen growth output consumed by one candidate publication path"
    )]
    fn prepare_map_point_direct_growth(
        lease: &SchedulerTermLease,
        source: &LiveB5Source<'_>,
        existing_roots: &[ExecutionWord],
        physical_words: usize,
        faults: &RelocationFaultSelector,
    ) -> Result<
        (
            B5Draft,
            CanonicalDescriptor,
            Box<[ExecutionWord]>,
            B5RelocationWork,
        ),
        RegionSetMapUpdatePointRejection,
    > {
        let descriptor = source.descriptor;
        let end = descriptor
            .young_len
            .checked_add(physical_words)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        faults
            .check(RelocationFaultPoint::BeforeAllocation)
            .map_err(map_map_update_point_relocation_rejection)?;
        let young_capacity = if end > descriptor.young_capacity {
            Self::term_build_growth_capacity(descriptor, physical_words).map_err(|rejection| {
                match rejection {
                    RegionSetTermBuildRejection::Capacity => {
                        RegionSetMapUpdatePointRejection::CounterOverflow
                    }
                    RegionSetTermBuildRejection::Allocation => {
                        RegionSetMapUpdatePointRejection::Allocation
                    }
                    _ => RegionSetMapUpdatePointRejection::OwnerStorage,
                }
            })?
        } else {
            descriptor.young_capacity
        };
        let old_capacity = collection::physical_old_capacity(
            descriptor.old_capacity,
            descriptor.old_len,
            young_capacity,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        let descriptor_layout = CanonicalDescriptor {
            young_len: end,
            young_capacity,
            old_capacity,
            ..descriptor
        };
        validate_canonical_descriptor_for_build(descriptor_layout)
            .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
        let mut record_kinds = Vec::new();
        record_kinds
            .try_reserve_exact(descriptor_layout.cold_len)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        if !has_exact_capacity(&record_kinds, descriptor_layout.cold_len) {
            return Err(RegionSetMapUpdatePointRejection::Allocation);
        }
        record_kinds.extend(source.record_kinds());
        let layout = B5LayoutPlan::prepare_descriptor(Some(descriptor_layout), &record_kinds)
            .map_err(map_map_update_point_build_rejection)?;
        let mut draft = begin_stopped_replacement(
            Some(lease),
            source,
            Some(descriptor_layout),
            layout,
            faults,
            None,
            None,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        let mut work = B5RelocationWork::default();
        initialize_relocated_direct_space(
            &mut draft,
            source,
            DirectSpace::Young,
            young_capacity,
            faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        initialize_relocated_direct_space(
            &mut draft,
            source,
            DirectSpace::Old,
            descriptor_layout.old_capacity,
            faults,
            &mut work,
            DirectRelocationTail::PreserveCapacity,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        let rewritten_roots =
            rewrite_stopped_roots(existing_roots, source, draft.core(), faults, &mut work)
                .map_err(map_map_update_point_relocation_rejection)?;
        initialize_relocated_descriptors(&mut draft, source, None, faults, &mut work)
            .map_err(map_map_update_point_relocation_rejection)?;

        Ok((draft, descriptor_layout, rewritten_roots, work))
    }

    fn prepare_direct_hamt_map_update_point_candidate(
        &self,
        lease: &SchedulerTermLease,
        existing_roots: &[ExecutionWord],
        receipt: &PreparedMapUpdatePointReceipt,
        baseline: Option<RegionSetFragmentInstallVHeapBase>,
        faults: &RelocationFaultSelector,
        root_coverage: MapUpdatePointRootCoverage,
    ) -> Result<PreparedRegionSetMapUpdatePoint, RegionSetMapUpdatePointRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(|_| RegionSetMapUpdatePointRejection::TermDomain)?;
        let current_map = existing_roots
            .get(receipt.current_map_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        self.shallow_validate_root_word(&identity, current_map)
            .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?;
        let key = existing_roots
            .get(receipt.key_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let value = existing_roots
            .get(receipt.value_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let (root, pair_count) = self
            .map_update_direct_hamt_shape(current_map)
            .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?
            .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?;
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_map_update_point_relocation_rejection)?;
        let route = direct_hamt_point_route_from_node(&source, root, receipt.hash)
            .map_err(map_map_update_point_relocation_rejection)?;
        if route.candidate_count() != receipt.base_candidate_count
            || route.route_depth != receipt.base_depth
        {
            return Err(RegionSetMapUpdatePointRejection::RouteChanged);
        }
        let (new_pair_count, change) = match receipt.route {
            PreparedMapUpdatePointRoute::DirectHamtReplace {
                candidate,
                pair_count: expected,
            } if expected == pair_count && candidate < route.candidate_count() => {
                let current_value = route
                    .candidate_value(&source, candidate)
                    .map_err(map_map_update_point_relocation_rejection)?;
                if current_value.raw() == value.raw() {
                    return Ok(PreparedRegionSetMapUpdatePoint::NoOp);
                }
                (
                    pair_count,
                    DirectHamtPointChange::Replace {
                        candidate,
                        key,
                        value,
                    },
                )
            }
            PreparedMapUpdatePointRoute::DirectHamtInsert {
                pair_count: expected,
                route: insertion,
            } if expected == pair_count => (
                pair_count
                    .checked_add(1)
                    .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?,
                DirectHamtPointChange::Insert {
                    key,
                    value,
                    route: insertion,
                },
            ),
            PreparedMapUpdatePointRoute::DirectHamtRemove {
                candidate,
                pair_count: expected,
            } if expected == pair_count && candidate < route.candidate_count() => (
                pair_count
                    .checked_sub(1)
                    .ok_or(RegionSetMapUpdatePointRejection::RouteChanged)?,
                DirectHamtPointChange::Remove { candidate },
            ),
            _ => return Err(RegionSetMapUpdatePointRejection::RouteChanged),
        };
        if let DirectHamtPointChange::Remove { candidate } = change {
            if new_pair_count <= PERSISTENT_FLAT_MAP_LIMIT {
                // The boundary is small and fixed. Enumerate from the typed
                // public head, then use the ordinary Flat writer and its
                // existing failure/publication path.
                let removed_key = route
                    .candidate_key(&source, candidate)
                    .map_err(map_map_update_point_relocation_rejection)?;
                let mut cursor = DirectHamtPairCursor::new(pair_count);
                let mut pairs = Vec::new();
                pairs
                    .try_reserve_exact(pair_count)
                    .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
                while let Some(pair) = cursor
                    .next_pair(&source, root)
                    .map_err(map_map_update_point_relocation_rejection)?
                {
                    pairs.push(pair);
                }
                for next in 1..pairs.len() {
                    let mut at = next;
                    while at > 0 {
                        let left_word = pairs[at - 1][0];
                        let right_word = pairs[at][0];
                        let order = if left_word
                            .decode()
                            .is_ok_and(|value| matches!(value, DecodedExecutionWord::Atom(_)))
                            && right_word
                                .decode()
                                .is_ok_and(|value| matches!(value, DecodedExecutionWord::Atom(_)))
                        {
                            left_word.raw().cmp(&right_word.raw())
                        } else {
                            let left = LiveRegionSemanticSource::from_open_source(
                                self, &source, left_word,
                            )
                            .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?;
                            let right = LiveRegionSemanticSource::from_open_source(
                                self, &source, right_word,
                            )
                            .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?;
                            let operation = PreparedSemanticOperation::try_prepare_with_limit(
                                |_| Ok((left, right)),
                                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
                            )
                            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
                            semantic_compare_prepared_operation(&operation)
                                .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?
                                .0
                        };
                        if order != Ordering::Greater {
                            break;
                        }
                        pairs.swap(at - 1, at);
                        at -= 1;
                    }
                }
                let removed = pairs
                    .iter()
                    .position(|pair| pair[0] == removed_key)
                    .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?;
                let mut keys = Vec::new();
                let mut values = Vec::new();
                keys.try_reserve_exact(pair_count)
                    .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
                values
                    .try_reserve_exact(pair_count)
                    .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
                for [key, value] in pairs {
                    keys.push(key);
                    values.push(value);
                }
                return self.prepare_direct_flat_map_update_point_candidate(
                    lease,
                    existing_roots,
                    receipt,
                    DirectFlatMapUpdateView {
                        source_word: current_map,
                        pair_count,
                        keys_tuple: None,
                        descriptor_reference: None,
                        source_hamt: true,
                        membership_physical_pair: Some(removed),
                        keys,
                        values,
                    },
                    baseline,
                    faults,
                    root_coverage,
                );
            }
        }
        if !matches!(root_coverage, MapUpdatePointRootCoverage::Complete) && baseline.is_none() {
            return Ok(PreparedRegionSetMapUpdatePoint::NeedsInventory);
        }
        let descriptor = source.descriptor;
        let allocation_start = descriptor.young_len;
        let physical_words = map_allocation::direct_hamt_point_change_words(
            &route,
            receipt.hash,
            new_pair_count,
            change,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        let end = allocation_start
            .checked_add(physical_words)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        let fits = end <= descriptor.young_capacity
            && collection::direct_tail_fits(descriptor, end)
            && source
                .young_range_is_vacant(allocation_start, end)
                .map_err(map_map_update_point_relocation_rejection)?;
        if !fits {
            if matches!(root_coverage, MapUpdatePointRootCoverage::Local) {
                return Ok(PreparedRegionSetMapUpdatePoint::NeedsInventory);
            }
            let (mut draft, descriptor_layout, mut rewritten_roots, _) =
                Self::prepare_map_point_direct_growth(
                    lease,
                    &source,
                    existing_roots,
                    physical_words,
                    faults,
                )?;
            // The path retains its original typed node coordinates. Incoming
            // public fields come from the rewritten complete inventory.
            let change = match change {
                DirectHamtPointChange::Replace { candidate, .. } => {
                    DirectHamtPointChange::Replace {
                        candidate,
                        key: rewritten_roots[receipt.key_role],
                        value: rewritten_roots[receipt.value_role],
                    }
                }
                DirectHamtPointChange::Insert { route, .. } => DirectHamtPointChange::Insert {
                    route,
                    key: rewritten_roots[receipt.key_role],
                    value: rewritten_roots[receipt.value_role],
                },
                DirectHamtPointChange::Remove { candidate } => {
                    DirectHamtPointChange::Remove { candidate }
                }
            };
            let build = build_direct_hamt_point_change(
                &source,
                draft.core(),
                &route,
                receipt.hash,
                new_pair_count,
                allocation_start,
                change,
            )
            .map_err(map_map_update_point_relocation_rejection)?;
            if build.words.len() != physical_words || build.starts.len() != physical_words {
                return Err(RegionSetMapUpdatePointRejection::SourceChanged);
            }
            for (offset, word) in build.words.iter().copied().enumerate() {
                write_relocated_direct_word(
                    &mut draft,
                    DirectSpace::Young,
                    allocation_start + offset,
                    word,
                    faults,
                )
                .map_err(map_map_update_point_relocation_rejection)?;
                draft
                    .core_mut()
                    .young
                    .set_start(allocation_start + offset, build.starts[offset])
                    .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
            }
            rewritten_roots[receipt.current_map_role] = build.root;
            draft
                .validate_before_publication(Some(descriptor_layout))
                .map_err(map_map_update_point_build_rejection)?;
            faults
                .check(RelocationFaultPoint::BeforeCandidateValidation)
                .map_err(map_map_update_point_relocation_rejection)?;
            let retirement = source.retirement_plan();
            let candidate = draft
                .publish()
                .map_err(map_map_update_point_relocation_rejection)?;
            let binary_vheap_words = match baseline {
                Some(baseline) => (baseline.young_binary_words, baseline.old_binary_words),
                None => {
                    let scan = candidate
                        .scan_binary_vheap(&rewritten_roots)
                        .map_err(map_map_update_point_relocation_rejection)?;
                    (scan.young_words, scan.old_words)
                }
            };
            faults
                .check(RelocationFaultPoint::AfterCandidateValidation)
                .map_err(map_map_update_point_relocation_rejection)?;
            faults
                .check(RelocationFaultPoint::BeforeSwap)
                .map_err(map_map_update_point_relocation_rejection)?;
            let allocation_words = usize::try_from(build.semantic_words)
                .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?;
            return Ok(PreparedRegionSetMapUpdatePoint::Changed {
                candidate,
                rewritten_roots,
                result_root_ordinal: receipt.current_map_role,
                binary_vheap_words,
                retirement,
                allocation_words,
            });
        }
        faults
            .check(RelocationFaultPoint::BeforeAllocation)
            .map_err(map_map_update_point_relocation_rejection)?;
        let build = build_direct_hamt_point_change(
            &source,
            source.core,
            &route,
            receipt.hash,
            new_pair_count,
            allocation_start,
            change,
        )
        .map_err(map_map_update_point_relocation_rejection)?;
        if build.words.len() != physical_words || build.starts.len() != physical_words {
            return Err(RegionSetMapUpdatePointRejection::SourceChanged);
        }
        let binary_vheap_words = match baseline {
            Some(baseline) => (baseline.young_binary_words, baseline.old_binary_words),
            None => {
                let scan = collection::scan_reachable_binary_leases(&source, existing_roots)
                    .map_err(map_map_update_point_relocation_rejection)?;
                (scan.young_words, scan.old_words)
            }
        };
        let allocation_words = usize::try_from(build.semantic_words)
            .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?;
        faults
            .check(RelocationFaultPoint::BeforeCandidateValidation)
            .map_err(map_map_update_point_relocation_rejection)?;
        faults
            .check(RelocationFaultPoint::AfterCandidateValidation)
            .map_err(map_map_update_point_relocation_rejection)?;
        faults
            .check(RelocationFaultPoint::BeforeSwap)
            .map_err(map_map_update_point_relocation_rejection)?;
        Ok(PreparedRegionSetMapUpdatePoint::FlatAppend {
            tail: PreparedTermBuildTail {
                placement: HeapObjectPlacement::Heap,
                publication: source.marker().pin_receipt(),
                descriptor,
                young_end: end,
                cold_end: descriptor.cold_len,
                words: build.words,
                starts: PreparedTermTailStarts::Owned(build.starts),
                records: BuildVec::new_in(capture_allocator()),
            },
            result_word: build.root,
            result_root_ordinal: receipt.current_map_role,
            binary_vheap_words,
            allocation_words,
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "flat-map promotion binds its source route and root-coverage receipt to one candidate"
    )]
    fn prepare_direct_flat_map_promotion_candidate(
        &self,
        lease: &SchedulerTermLease,
        existing_roots: &[ExecutionWord],
        receipt: &PreparedMapUpdatePointReceipt,
        view: DirectFlatMapUpdateView,
        baseline: Option<RegionSetFragmentInstallVHeapBase>,
        faults: &RelocationFaultSelector,
        root_coverage: MapUpdatePointRootCoverage,
    ) -> Result<PreparedRegionSetMapUpdatePoint, RegionSetMapUpdatePointRejection> {
        const FLAT_MAP_LIMIT: usize = 32;
        let expected_child_count = view
            .pair_count
            .checked_mul(2)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        if view.keys.len() != view.pair_count || view.values.len() != view.pair_count {
            return Err(RegionSetMapUpdatePointRejection::SourceChanged);
        }

        let PreparedMapUpdatePointRoute::FlatPromote {
            insertion,
            pair_count,
        } = receipt.route
        else {
            return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
        };
        let promotion = receipt
            .flat_promotion
            .as_ref()
            .ok_or(RegionSetMapUpdatePointRejection::InvalidPoint)?;
        let replacement_pair_count = pair_count
            .checked_add(1)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        if pair_count < FLAT_MAP_LIMIT
            || pair_count != view.pair_count
            || insertion > pair_count
            || promotion.hashes.len() != pair_count
            || promotion.exact_order.len() != replacement_pair_count
        {
            return Err(RegionSetMapUpdatePointRejection::InvalidPoint);
        }

        let incoming_key = existing_roots
            .get(receipt.key_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let incoming_value = existing_roots
            .get(receipt.value_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        let mut entries = BuildVec::new_in(capture_allocator());
        entries
            .try_reserve_exact(replacement_pair_count)
            .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
        if !has_exact_build_capacity(&entries, replacement_pair_count) {
            return Err(RegionSetMapUpdatePointRejection::Allocation);
        }
        for output_pair in promotion.exact_order.iter().copied() {
            if output_pair == insertion {
                entries.push(DirectHamtBuildEntry {
                    hash: receipt.hash,
                    key: incoming_key,
                    value: incoming_value,
                });
                continue;
            }
            let source_pair = if output_pair > insertion {
                output_pair - 1
            } else {
                output_pair
            };
            entries.push(DirectHamtBuildEntry {
                hash: promotion
                    .hash(source_pair)
                    .ok_or(RegionSetMapUpdatePointRejection::InvalidPoint)?,
                key: *view
                    .keys
                    .get(source_pair)
                    .ok_or(RegionSetMapUpdatePointRejection::InvalidPoint)?,
                value: *view
                    .values
                    .get(source_pair)
                    .ok_or(RegionSetMapUpdatePointRejection::InvalidPoint)?,
            });
        }

        let map_word = existing_roots
            .get(receipt.current_map_role)
            .copied()
            .ok_or(RegionSetMapUpdatePointRejection::RootOrdinal)?;
        if map_word != view.source_word {
            return Err(RegionSetMapUpdatePointRejection::SourceChanged);
        }
        let source_matches = if let Some(expected_reference) = view.descriptor_reference {
            self.map_update_flat_descriptor(map_word)
                .is_some_and(|(reference, descriptor)| {
                    reference == expected_reference
                        && descriptor.order == FlatMapPhysicalOrder::CanonicalAtBuild
                        && descriptor.pair_count == view.pair_count
                        && descriptor.children.slots.len() == expected_child_count
                })
        } else {
            self.map_update_direct_flat_shape(map_word)
                .map_err(|_| RegionSetMapUpdatePointRejection::SourceChanged)?
                .is_some_and(|shape| {
                    shape.source_word == view.source_word
                        && shape.pair_count == view.pair_count
                        && Some(shape.keys_tuple) == view.keys_tuple
                })
        };
        if !source_matches {
            return Err(RegionSetMapUpdatePointRejection::SourceChanged);
        }

        self.prepare_direct_hamt_map_candidate(
            lease,
            existing_roots,
            receipt.current_map_role,
            &entries,
            baseline,
            faults,
            root_coverage,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_direct_hamt_map_candidate(
        &self,
        lease: &SchedulerTermLease,
        existing_roots: &[ExecutionWord],
        result_root_ordinal: usize,
        entries: &[DirectHamtBuildEntry],
        baseline: Option<RegionSetFragmentInstallVHeapBase>,
        faults: &RelocationFaultSelector,
        root_coverage: MapUpdatePointRootCoverage,
    ) -> Result<PreparedRegionSetMapUpdatePoint, RegionSetMapUpdatePointRejection> {
        let source = LiveB5Source::open_region_set_detach(self)
            .map_err(map_map_update_point_relocation_rejection)?;
        let descriptor = source.descriptor;
        let start = descriptor.young_len;
        let route = prepare_direct_hamt_route(entries)
            .map_err(map_map_update_point_relocation_rejection)?;
        let physical_words = route.physical_words();
        let end = start
            .checked_add(physical_words)
            .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
        if !matches!(root_coverage, MapUpdatePointRootCoverage::Complete) && baseline.is_none() {
            return Ok(PreparedRegionSetMapUpdatePoint::NeedsInventory);
        }
        let fits = end <= descriptor.young_capacity
            && collection::direct_tail_fits(descriptor, end)
            && source
                .young_range_is_vacant(start, end)
                .map_err(map_map_update_point_relocation_rejection)?;
        if !fits {
            if matches!(root_coverage, MapUpdatePointRootCoverage::Local) {
                return Ok(PreparedRegionSetMapUpdatePoint::NeedsInventory);
            }
            let (mut draft, descriptor_layout, mut rewritten_roots, mut work) =
                Self::prepare_map_point_direct_growth(
                    lease,
                    &source,
                    existing_roots,
                    physical_words,
                    faults,
                )?;

            let rewrite_child =
                |word: ExecutionWord,
                 draft: &B5Draft,
                 work: &mut B5RelocationWork|
                 -> Result<ExecutionWord, RegionSetMapUpdatePointRejection> {
                    let rewritten = source
                        .rewrite_execution_word(
                            word,
                            RelocationWordLocation::Root(0),
                            draft.core(),
                            work,
                        )
                        .map_err(map_map_update_point_relocation_rejection)?;
                    work.interior_words_rewritten = work
                        .interior_words_rewritten
                        .checked_add(1)
                        .ok_or(RegionSetMapUpdatePointRejection::CounterOverflow)?;
                    Ok(rewritten)
                };
            let mut rewritten_entries = BuildVec::new_in(capture_allocator());
            rewritten_entries
                .try_reserve_exact(entries.len())
                .map_err(|_| RegionSetMapUpdatePointRejection::Allocation)?;
            for entry in entries.iter().copied() {
                rewritten_entries.push(DirectHamtBuildEntry {
                    hash: entry.hash,
                    key: rewrite_child(entry.key, &draft, &mut work)?,
                    value: rewrite_child(entry.value, &draft, &mut work)?,
                });
            }
            let build = build_direct_hamt(draft.core(), start, &rewritten_entries, &route)
                .map_err(map_map_update_point_relocation_rejection)?;
            if build.words.len() != physical_words || build.starts.len() != physical_words {
                return Err(RegionSetMapUpdatePointRejection::SourceChanged);
            }
            for (offset, word) in build.words.iter().copied().enumerate() {
                write_relocated_direct_word(
                    &mut draft,
                    DirectSpace::Young,
                    start + offset,
                    word,
                    faults,
                )
                .map_err(map_map_update_point_relocation_rejection)?;
                draft
                    .core_mut()
                    .young
                    .set_start(
                        start + offset,
                        *build
                            .starts
                            .get(offset)
                            .ok_or(RegionSetMapUpdatePointRejection::SourceChanged)?,
                    )
                    .map_err(|_| RegionSetMapUpdatePointRejection::OwnerStorage)?;
            }
            rewritten_roots[result_root_ordinal] = build.root;
            draft
                .validate_before_publication(Some(descriptor_layout))
                .map_err(map_map_update_point_build_rejection)?;
            faults
                .check(RelocationFaultPoint::BeforeCandidateValidation)
                .map_err(map_map_update_point_relocation_rejection)?;
            let retirement = source.retirement_plan();
            let candidate = draft
                .publish()
                .map_err(map_map_update_point_relocation_rejection)?;
            let binary_vheap_words = match baseline {
                Some(baseline) => (baseline.young_binary_words, baseline.old_binary_words),
                None => {
                    let scan = candidate
                        .scan_binary_vheap(&rewritten_roots)
                        .map_err(map_map_update_point_relocation_rejection)?;
                    (scan.young_words, scan.old_words)
                }
            };
            faults
                .check(RelocationFaultPoint::AfterCandidateValidation)
                .map_err(map_map_update_point_relocation_rejection)?;
            faults
                .check(RelocationFaultPoint::BeforeSwap)
                .map_err(map_map_update_point_relocation_rejection)?;
            let allocation_words = usize::try_from(build.semantic_words)
                .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?;
            return Ok(PreparedRegionSetMapUpdatePoint::Changed {
                candidate,
                rewritten_roots,
                result_root_ordinal,
                binary_vheap_words,
                retirement,
                allocation_words,
            });
        }
        let binary_vheap_words = match baseline {
            Some(baseline) => (baseline.young_binary_words, baseline.old_binary_words),
            None => {
                let scan = collection::scan_reachable_binary_leases(&source, existing_roots)
                    .map_err(map_map_update_point_relocation_rejection)?;
                (scan.young_words, scan.old_words)
            }
        };
        faults
            .check(RelocationFaultPoint::BeforeAllocation)
            .map_err(map_map_update_point_relocation_rejection)?;
        let build = build_direct_hamt(source.core, start, entries, &route)
            .map_err(map_map_update_point_relocation_rejection)?;
        if build.words.len() != physical_words || build.starts.len() != physical_words {
            return Err(RegionSetMapUpdatePointRejection::SourceChanged);
        }
        let allocation_words = usize::try_from(build.semantic_words)
            .map_err(|_| RegionSetMapUpdatePointRejection::CounterOverflow)?;
        faults
            .check(RelocationFaultPoint::BeforeCandidateValidation)
            .map_err(map_map_update_point_relocation_rejection)?;
        faults
            .check(RelocationFaultPoint::AfterCandidateValidation)
            .map_err(map_map_update_point_relocation_rejection)?;
        faults
            .check(RelocationFaultPoint::BeforeSwap)
            .map_err(map_map_update_point_relocation_rejection)?;
        Ok(PreparedRegionSetMapUpdatePoint::FlatAppend {
            tail: PreparedTermBuildTail {
                placement: HeapObjectPlacement::Heap,
                publication: source.marker().pin_receipt(),
                descriptor,
                young_end: end,
                cold_end: descriptor.cold_len,
                words: build.words,
                starts: PreparedTermTailStarts::Owned(build.starts),
                records: BuildVec::new_in(capture_allocator()),
            },
            result_word: build.root,
            result_root_ordinal,
            binary_vheap_words,
            allocation_words,
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "route revalidation binds source identity and candidate ordinal to the exact semantic receipt"
    )]
    pub(super) fn revalidate_map_update_candidate_route<'receipt>(
        &self,
        lease: &SchedulerTermLease,
        receipt: &'receipt PreparedMapUpdateSemanticPlanReceipt,
        source: ExecutionWord,
        update_generation: u64,
        source_role: usize,
        hash: MapKeyHash64,
        candidate: usize,
        workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<PreparedMapUpdateCandidateRoute<'receipt>, PreparedMapUpdateSemanticPlanRejection>
    {
        let plan = match self.revalidate_map_update_semantic_plan(
            lease,
            receipt,
            source,
            update_generation,
            source_role,
        ) {
            Ok(plan) => plan,
            Err(rejection) => {
                workspace.clear();
                return Err(map_map_update_plan_rejection(rejection));
            }
        };
        let Some(descriptor) = self.map_update_hamt_descriptor(source) else {
            workspace.clear();
            return Err(PreparedMapUpdateSemanticPlanRejection::MapRoot);
        };
        let receipt_changed = workspace.receipt_update_generation
            != Some(receipt.update_generation)
            || workspace.receipt_pair.is_some()
            || workspace.receipt_source
                != Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(
                    receipt.source_role,
                ))
            || !std::ptr::eq(workspace.receipt_plan.as_ptr(), Arc::as_ptr(&receipt.plan))
            || !workspace.receipt_store.ptr_eq(&receipt.source_store);
        if receipt_changed || workspace.route_hash != Some(hash) {
            workspace.clear();
            workspace.receipt_update_generation = Some(receipt.update_generation);
            workspace.receipt_source = Some(PreparedMapUpdateSemanticReceiptSource::ResidentRole(
                receipt.source_role,
            ));
            workspace.receipt_plan = Arc::downgrade(&receipt.plan);
            workspace.receipt_store = receipt.source_store.clone();
            workspace.route_hash = Some(hash);
        }
        let base_route = match descriptor.store.prepare_map_update_query_route(hash) {
            Ok(route) => route,
            Err(rejection) => {
                workspace.clear();
                return Err(map_map_update_plan_rejection(rejection));
            }
        };
        let overlay_route = match descriptor.origins.map.prepare_query_route(hash) {
            Ok(route) => route,
            Err(rejection) => {
                workspace.clear();
                return Err(map_map_update_plan_rejection(map_overlay_query_rejection(
                    rejection,
                )));
            }
        };
        let base_candidate_count = base_route.candidate_count();
        let base_depth = base_route.route_depth();
        let overlay_candidate_count = overlay_route.candidate_count();
        let overlay_depth = overlay_route.report().route_depth;
        if workspace
            .route_base_candidate_count
            .is_some_and(|count| count != base_candidate_count)
            || workspace
                .route_base_depth
                .is_some_and(|depth| depth != base_depth)
            || workspace
                .route_overlay_candidate_count
                .is_some_and(|count| count != overlay_candidate_count)
            || workspace
                .route_overlay_depth
                .is_some_and(|depth| depth != overlay_depth)
        {
            workspace.clear();
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        workspace.route_base_candidate_count = Some(base_candidate_count);
        workspace.route_base_depth = Some(base_depth);
        workspace.route_overlay_candidate_count = Some(overlay_candidate_count);
        workspace.route_overlay_depth = Some(overlay_depth);
        let candidate_count = overlay_candidate_count
            .checked_add(base_candidate_count)
            .ok_or(PreparedMapUpdateSemanticPlanRejection::Candidate)?;
        if candidate >= candidate_count {
            workspace.clear();
            return Err(PreparedMapUpdateSemanticPlanRejection::Candidate);
        }
        if workspace.candidate != Some(candidate) {
            workspace.clear_candidate_state();
            workspace.candidate = Some(candidate);
        }
        Ok((plan, base_route, overlay_route))
    }
}
