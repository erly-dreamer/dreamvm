//! Bounded resident portable-hash state, advancement and owner transfer.
//!
//! Projection uses the parent storage kernel's original checked operations.
//! This continuation does not own a raw storage reader or writer.

#![forbid(unsafe_code)]

use super::*;

/// OTP portable-hash algorithm retained by one resident continuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetPortableHashAlgorithm {
    /// The `make_hash2` core behind `phash2/1,2`.
    Hash2,
    /// The frozen `make_hash` core behind `phash/2`.
    Legacy,
}

/// Source-free host capacity requested by one unchanged portable-hash task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetPortableHashCapacityNeed {
    /// Total traversal-stack slots required.
    Traversal { required: usize },
    /// Total inventoried descendant-root slots required.
    ResidentRoots { required: usize },
    /// Total suspended resident-map frame slots required.
    MapFrames { required: usize },
    /// Total logical entries required by one map frame.
    MapEntries { frame: usize, required: usize },
    /// Total semantic-root placeholders required by one Hybrid frame.
    MapSemanticRoots { frame: usize, required: usize },
    /// One exact semantic pair-work request.
    MapPair { frame: usize },
    /// One exact semantic binding request.
    MapBinding { frame: usize },
    /// One exact resident-identity request.
    MapResidentIdentity { frame: usize },
    /// One exact Hybrid schedule request.
    MapSchedule { frame: usize },
    /// Total immutable-source visitor stack capacity required by the current
    /// top traversal task.
    ImmutableSource { required: usize },
    /// Canonical hash-frame capacity for this many source work units.
    HashFrames { event_allowance: usize },
}

/// One bounded resident portable-hash continuation outcome.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum RegionSetPortableHashProgress {
    /// More source work remains.
    Pending { work_charged: usize },
    /// The unchanged task needs host-only capacity before it can advance.
    NeedCapacity {
        work_charged: usize,
        need: RegionSetPortableHashCapacityNeed,
    },
    /// One Hybrid overlay child needs an inventoried placeholder and lexical
    /// fulfillment.
    NeedResidentSemanticRoot {
        work_charged: usize,
        frame: usize,
        need: PreparedMapUpdateResidentSemanticRootNeed,
        placeholder_prepared: bool,
    },
    /// The complete full-width OTP hash is ready.
    Ready { work_charged: usize, hash: u32 },
}

/// Why one resident portable-hash session could not continue.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum RegionSetPortableHashRejection {
    /// The caller supplied no work budget.
    EmptyWorkBudget,
    /// Host allocation or an index bound failed.
    Capacity,
    /// The resident or immutable graph violated its sealed shape.
    Projection,
    /// A resource or another DREAM-only value has no OTP portable hash.
    Unsupported,
    /// The canonical portable-hash stream rejected the semantic sequence.
    Hash(PortableHashError),
    /// The session no longer matches the current RegionSet publication.
    SourceChanged,
    /// A completed or failed session was reused.
    Terminal,
}

#[derive(Clone, Copy)]
enum RegionSetPortableHashRoot {
    Source,
    Descendant(usize),
}

enum RegionSetPortableHashEntryRoot {
    Resident(RegionSetPortableHashRoot),
    Persistent(PersistentMapPairRoot),
}

struct RegionSetPortableHashMapEntry {
    key: Option<RegionSetPortableHashEntryRoot>,
    value: Option<RegionSetPortableHashEntryRoot>,
}

pub(super) struct RegionSetPortableHashMapFrameIn<C: PinCustody> {
    source: RegionSetPortableHashRoot,
    position: usize,
    pair_count: usize,
    direct_cursor: Option<DirectHamtPairCursor>,
    entries: Vec<RegionSetPortableHashMapEntry>,
    pub(super) workspace: PreparedMapUpdateCandidateSemanticWorkspaceIn<C>,
    pub(super) semantic_roots: Vec<ExecutionWord>,
    pending_need: Option<(PreparedMapUpdateResidentSemanticRootNeed, Option<usize>)>,
    pub(super) ready: bool,
}

pub(super) type RegionSetPortableHashMapFrame = RegionSetPortableHashMapFrameIn<Seated>;

impl<C: PinCustody> RegionSetPortableHashMapFrameIn<C> {
    fn into_custody(
        self,
        storage: PreparedMapUpdateCandidateSemanticWorkspaceStorage<C::Other>,
    ) -> RegionSetPortableHashMapFrameIn<C::Other> {
        let Self {
            source,
            position,
            pair_count,
            direct_cursor,
            entries,
            workspace,
            semantic_roots,
            pending_need,
            ready,
        } = self;
        RegionSetPortableHashMapFrameIn {
            source,
            position,
            pair_count,
            direct_cursor,
            entries,
            workspace: workspace.into_custody(storage),
            semantic_roots,
            pending_need,
            ready,
        }
    }
}

enum RegionSetPortableHashWork {
    Resident(RegionSetPortableHashRoot),
    Persistent(PersistentMapPairRoot),
    Immutable(OwnedTermVisitCursor),
    ResidentChildren {
        source: RegionSetPortableHashRoot,
        next: usize,
        count: usize,
    },
    FlatMapChildren {
        source: RegionSetPortableHashRoot,
        next: usize,
        count: usize,
    },
    BigIntLimbs {
        source: RegionSetPortableHashRoot,
        next: usize,
        count: usize,
    },
    BinaryChunks {
        source: RegionSetPortableHashRoot,
        next_bit: u64,
        bit_len: u64,
    },
    NativeRecordFields {
        source: RegionSetPortableHashRoot,
        next: usize,
        count: usize,
    },
    NativeRecordValues {
        source: RegionSetPortableHashRoot,
        remaining: usize,
        scan: usize,
        count: usize,
        after: Option<(u32, usize)>,
        best: Option<(u32, usize)>,
    },
    ResidentMapCollect {
        frame: usize,
    },
    ResidentMapEntries {
        frame: usize,
        next: usize,
        value_next: bool,
    },
    StoreMapPairs {
        store: Arc<PersistentMapStore>,
        checkpoint: PersistentMapSnapshotCheckpoint,
    },
    EndBigInt,
    EndBinary,
    End,
}

/// Opaque original resident root plus a strictly bounded portable-hash walk.
///
/// Every resident child copied into the traversal frontier is inventoried by
/// [`Self::visit_roots_mut`]. Immutable Store and Fragment children retain
/// only their existing shared owner edges. No step detaches, rebuilds, or
/// materializes the source value.
#[doc(hidden)]
#[must_use = "a resident portable-hash session retains its exact source root"]
pub struct RegionSetPortableHashSessionIn<C: PinCustody> {
    identity: RegionRootScanIdentity,
    source: ExecutionWord,
    pub(super) descendants: Vec<ExecutionWord>,
    work: Vec<RegionSetPortableHashWork>,
    pub(super) maps: Vec<RegionSetPortableHashMapFrameIn<C>>,
    hash: Option<PortableHashStream>,
    started: bool,
    terminal: bool,
}

#[doc(hidden)]
pub type RegionSetPortableHashSession = RegionSetPortableHashSessionIn<Seated>;

/// Inert custody of the original portable-hash roots, stream and map progress.
/// Moving this value grants no projection or destination authority.
#[doc(hidden)]
pub type RegionSetPortableHashSessionTransfer = RegionSetPortableHashSessionIn<Detached>;

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<RegionSetPortableHashSessionTransfer>();
};

/// Scalar coordinates for one already-inventoried portable-hash semantic
/// root. The caller uses these only to join the placeholder to its complete
/// process root inventory; no resident word or owner capability escapes.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct RegionSetPortableHashSemanticRootAdmission {
    frame: usize,
    source_ordinal: usize,
    target_ordinal: usize,
    generation: u64,
    need: PreparedMapUpdateResidentSemanticRootNeed,
}

impl RegionSetPortableHashSemanticRootAdmission {
    /// Region-local ordinal of the map that owns the requested child.
    #[must_use]
    pub const fn source_ordinal(&self) -> usize {
        self.source_ordinal
    }

    /// Region-local ordinal of the already-inventoried destination slot.
    #[must_use]
    pub const fn target_ordinal(&self) -> usize {
        self.target_ordinal
    }

    /// Generation of the map semantic workspace that issued the need.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Exact lower semantic need retained by this admission.
    #[must_use]
    pub fn need(&self) -> &PreparedMapUpdateResidentSemanticRootNeed {
        &self.need
    }
}

impl RegionSetPortableHashSession {
    /// Visit the original source and every resident traversal root.
    pub fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ExecutionWord),
    ) {
        visit(&mut self.source);
        for root in &mut self.descendants {
            visit(root);
        }
        for frame in &mut self.maps {
            for root in &mut frame.semantic_roots {
                visit(root);
            }
        }
    }

    /// Exact execution-root count exposed by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        1 + self.descendants.len()
            + self
                .maps
                .iter()
                .map(|frame| frame.semantic_roots.len())
                .sum::<usize>()
    }

    /// Recover the exact caller-supplied source after ready, rejection, or
    /// cancellation.
    #[must_use]
    pub fn into_source(self) -> ExecutionWord {
        self.source
    }

    fn word(&self, root: RegionSetPortableHashRoot) -> Option<ExecutionWord> {
        match root {
            RegionSetPortableHashRoot::Source => Some(self.source),
            RegionSetPortableHashRoot::Descendant(index) => self.descendants.get(index).copied(),
        }
    }

    fn root_ordinal(&self, root: RegionSetPortableHashRoot) -> Option<usize> {
        match root {
            RegionSetPortableHashRoot::Source => Some(0),
            RegionSetPortableHashRoot::Descendant(index) => index.checked_add(1),
        }
    }

    fn semantic_root_ordinal(&self, frame: usize, role: usize) -> Option<usize> {
        let preceding = self.maps.get(..frame)?;
        // Collect owns semantic roots until it has copied every map entry to
        // descendants. It clears them before queuing any child traversal, so
        // every earlier frame is ready and contributes no inventory prefix.
        // Yield, collection refresh and custody conversion preserve that phase.
        debug_assert!(
            preceding
                .iter()
                .all(|map| map.ready && map.semantic_roots.is_empty())
        );
        1usize
            .checked_add(self.descendants.len())?
            .checked_add(role.checked_sub(1)?)
    }

    fn map_generation(frame: usize) -> Result<u64, RegionSetPortableHashRejection> {
        u64::try_from(frame)
            .ok()
            .and_then(|frame| frame.checked_add(1))
            .ok_or(RegionSetPortableHashRejection::Capacity)
    }

    /// Reserve exactly the host-only storage requested by the last progress
    /// result. This method never projects the resident source or changes hash
    /// state.
    ///
    /// # Errors
    ///
    /// Returns `Capacity` if the requested storage cannot be reserved or would
    /// shrink below live work, `Terminal` if its active task is absent, or a
    /// projection/source rejection if a pending semantic task is invalid.
    pub fn try_reserve_capacity(
        &mut self,
        need: RegionSetPortableHashCapacityNeed,
    ) -> Result<(), RegionSetPortableHashRejection> {
        fn reserve<T>(
            values: &mut Vec<T>,
            required: usize,
        ) -> Result<(), RegionSetPortableHashRejection> {
            if required < values.len() {
                return Err(RegionSetPortableHashRejection::Capacity);
            }
            if values.capacity() < required {
                values
                    .try_reserve_exact(required - values.len())
                    .map_err(|_| RegionSetPortableHashRejection::Capacity)?;
            }
            Ok(())
        }

        match need {
            RegionSetPortableHashCapacityNeed::Traversal { required } => {
                reserve(&mut self.work, required)
            }
            RegionSetPortableHashCapacityNeed::ResidentRoots { required } => {
                reserve(&mut self.descendants, required)
            }
            RegionSetPortableHashCapacityNeed::MapFrames { required } => {
                reserve(&mut self.maps, required)
            }
            RegionSetPortableHashCapacityNeed::MapEntries { frame, required } => reserve(
                &mut self
                    .maps
                    .get_mut(frame)
                    .ok_or(RegionSetPortableHashRejection::Terminal)?
                    .entries,
                required,
            ),
            RegionSetPortableHashCapacityNeed::MapSemanticRoots { frame, required } => reserve(
                &mut self
                    .maps
                    .get_mut(frame)
                    .ok_or(RegionSetPortableHashRejection::Terminal)?
                    .semantic_roots,
                required,
            ),
            RegionSetPortableHashCapacityNeed::MapPair { frame } => self
                .maps
                .get_mut(frame)
                .ok_or(RegionSetPortableHashRejection::Terminal)?
                .workspace
                .try_reserve_pending_pair_capacity()
                .map_err(portable_hash_plan_rejection),
            RegionSetPortableHashCapacityNeed::MapBinding { frame } => self
                .maps
                .get_mut(frame)
                .ok_or(RegionSetPortableHashRejection::Terminal)?
                .workspace
                .try_reserve_pending_binding_capacity()
                .map_err(portable_hash_plan_rejection),
            RegionSetPortableHashCapacityNeed::MapResidentIdentity { frame } => self
                .maps
                .get_mut(frame)
                .ok_or(RegionSetPortableHashRejection::Terminal)?
                .workspace
                .try_reserve_pending_resident_identity_capacity()
                .map_err(portable_hash_plan_rejection),
            RegionSetPortableHashCapacityNeed::MapSchedule { frame } => self
                .maps
                .get_mut(frame)
                .ok_or(RegionSetPortableHashRejection::Terminal)?
                .workspace
                .try_reserve_pending_hybrid_schedule_capacity()
                .map_err(portable_hash_plan_rejection),
            RegionSetPortableHashCapacityNeed::ImmutableSource { required } => {
                let Some(RegionSetPortableHashWork::Immutable(cursor)) = self.work.last_mut()
                else {
                    return Err(RegionSetPortableHashRejection::Terminal);
                };
                cursor
                    .reserve_work_capacity(required)
                    .map_err(|rejection| match rejection {
                        OwnedTermVisitCursorCapacityRejection::Storage
                        | OwnedTermVisitCursorCapacityRejection::CapacityShrink => {
                            RegionSetPortableHashRejection::Capacity
                        }
                        OwnedTermVisitCursorCapacityRejection::Terminal => {
                            RegionSetPortableHashRejection::Terminal
                        }
                    })
            }
            RegionSetPortableHashCapacityNeed::HashFrames { event_allowance } => self
                .hash
                .as_mut()
                .ok_or(RegionSetPortableHashRejection::Terminal)?
                .try_reserve_events(event_allowance)
                .map_err(|rejection| match rejection {
                    PortableHashCapacityRejection::Overflow
                    | PortableHashCapacityRejection::Storage => {
                        RegionSetPortableHashRejection::Capacity
                    }
                    PortableHashCapacityRejection::Terminal => {
                        RegionSetPortableHashRejection::Terminal
                    }
                }),
        }
    }

    /// Prepare scalar root-inventory coordinates for the exact pending Hybrid
    /// child. The placeholder already belongs to this session's root visitor.
    ///
    /// # Errors
    ///
    /// Returns `Terminal` if the frame is absent, `Projection` if the pending
    /// child or root coordinates do not match, or `Capacity` on coordinate
    /// overflow.
    pub fn prepare_semantic_root_admission(
        &self,
        frame: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<RegionSetPortableHashSemanticRootAdmission, RegionSetPortableHashRejection> {
        let map = self
            .maps
            .get(frame)
            .ok_or(RegionSetPortableHashRejection::Terminal)?;
        let (pending, role) = map
            .pending_need
            .as_ref()
            .filter(|(pending, _)| pending.matches(need))
            .ok_or(RegionSetPortableHashRejection::Projection)?;
        let role = role.ok_or(RegionSetPortableHashRejection::Projection)?;
        if map
            .semantic_roots
            .get(
                role.checked_sub(1)
                    .ok_or(RegionSetPortableHashRejection::Projection)?,
            )
            .is_none()
        {
            return Err(RegionSetPortableHashRejection::Projection);
        }
        Ok(RegionSetPortableHashSemanticRootAdmission {
            frame,
            source_ordinal: self
                .root_ordinal(map.source)
                .ok_or(RegionSetPortableHashRejection::Projection)?,
            target_ordinal: self
                .semantic_root_ordinal(frame, role)
                .ok_or(RegionSetPortableHashRejection::Projection)?,
            generation: Self::map_generation(frame)?,
            need: pending.clone(),
        })
    }

    /// Bind one semantic root after the complete process inventory filled its
    /// prepared placeholder. This tail performs no allocation or projection.
    ///
    /// # Errors
    ///
    /// Returns a rejection if the frame or pending child no longer matches the
    /// admission, or the semantic workspace cannot bind its resident root.
    pub fn finish_semantic_root_admission(
        &mut self,
        admission: RegionSetPortableHashSemanticRootAdmission,
    ) -> Result<(), RegionSetPortableHashRejection> {
        let map = self
            .maps
            .get_mut(admission.frame)
            .ok_or(RegionSetPortableHashRejection::Terminal)?;
        let (pending, role) = map
            .pending_need
            .as_ref()
            .filter(|(pending, _)| pending.matches(&admission.need))
            .ok_or(RegionSetPortableHashRejection::Projection)?;
        let role = role.ok_or(RegionSetPortableHashRejection::Projection)?;
        map.workspace
            .bind_resident_semantic_root(pending, role)
            .map_err(portable_hash_plan_rejection)?;
        map.pending_need = None;
        Ok(())
    }
}

fn portable_hash_plan_rejection(
    rejection: PreparedMapUpdateSemanticPlanRejection,
) -> RegionSetPortableHashRejection {
    match rejection {
        PreparedMapUpdateSemanticPlanRejection::Allocation => {
            RegionSetPortableHashRejection::Capacity
        }
        PreparedMapUpdateSemanticPlanRejection::SourceChanged
        | PreparedMapUpdateSemanticPlanRejection::BindingExpired => {
            RegionSetPortableHashRejection::SourceChanged
        }
        _ => RegionSetPortableHashRejection::Projection,
    }
}

fn portable_hash_event_rejection(
    rejection: PortableHashEventRejection,
) -> RegionSetPortableHashRejection {
    match rejection {
        PortableHashEventRejection::Hash(error) => RegionSetPortableHashRejection::Hash(error),
        PortableHashEventRejection::NeedCapacity { .. } => RegionSetPortableHashRejection::Capacity,
        PortableHashEventRejection::Terminal => RegionSetPortableHashRejection::Terminal,
    }
}

fn portable_hash_projection(_: impl Sized) -> RegionSetPortableHashRejection {
    RegionSetPortableHashRejection::Projection
}

fn portable_hash_owned_rejection(
    rejection: OwnedTermVisitCursorRejection<PortableHashEventRejection>,
) -> RegionSetPortableHashRejection {
    match rejection {
        OwnedTermVisitCursorRejection::EmptyWorkBudget => {
            RegionSetPortableHashRejection::EmptyWorkBudget
        }
        OwnedTermVisitCursorRejection::Visitor(rejection) => {
            portable_hash_event_rejection(rejection)
        }
        OwnedTermVisitCursorRejection::Storage => RegionSetPortableHashRejection::Capacity,
        OwnedTermVisitCursorRejection::Projection => RegionSetPortableHashRejection::Projection,
        OwnedTermVisitCursorRejection::Resource | OwnedTermVisitCursorRejection::PrivateTerm => {
            RegionSetPortableHashRejection::Unsupported
        }
        OwnedTermVisitCursorRejection::MagicReferenceSave(_) => {
            RegionSetPortableHashRejection::Projection
        }
        OwnedTermVisitCursorRejection::Terminal => RegionSetPortableHashRejection::Terminal,
    }
}

impl RegionSetOwner {
    /// Start one portable-hash session over an exact resident root.
    ///
    /// The source remains inside the returned root inventory. Construction
    /// validates the current publication but allocates no traversal storage.
    ///
    /// # Errors
    ///
    /// Returns `SourceChanged` if the lease does not identify the current
    /// publication or the source is not a valid root of that publication.
    pub fn start_portable_hash_session(
        &self,
        lease: &SchedulerTermLease,
        source: ExecutionWord,
        algorithm: RegionSetPortableHashAlgorithm,
    ) -> Result<RegionSetPortableHashSession, RegionSetPortableHashRejection> {
        let identity = self
            .root_scan_identity(lease)
            .map_err(|_| RegionSetPortableHashRejection::SourceChanged)?;
        self.shallow_validate_root_word(&identity, source)
            .map_err(|_| RegionSetPortableHashRejection::SourceChanged)?;
        let algorithm = match algorithm {
            RegionSetPortableHashAlgorithm::Hash2 => PortableHashAlgorithm::Hash2,
            RegionSetPortableHashAlgorithm::Legacy => PortableHashAlgorithm::Legacy,
        };
        Ok(RegionSetPortableHashSession {
            identity,
            source,
            descendants: Vec::new(),
            work: Vec::new(),
            maps: Vec::new(),
            hash: Some(PortableHashStream::new(algorithm)),
            started: false,
            terminal: false,
        })
    }

    /// Rebind every logical cursor after the caller rewrites the inventoried
    /// roots during collection.
    ///
    /// # Errors
    ///
    /// Returns `Terminal` for a completed session, or a rejection if rewritten
    /// roots cannot be validated or pending map semantics cannot be rebound.
    pub fn refresh_portable_hash_session_after_collection(
        &self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetPortableHashSession,
    ) -> Result<usize, RegionSetPortableHashRejection> {
        if session.terminal {
            return Err(RegionSetPortableHashRejection::Terminal);
        }
        let observed = self
            .root_scan_identity(lease)
            .map_err(|_| RegionSetPortableHashRejection::SourceChanged)?;
        if session.identity.same_publication(&observed) {
            return Ok(0);
        }
        let identity = observed.clone();
        self.shallow_validate_root_word(&identity, session.source)
            .map_err(|_| RegionSetPortableHashRejection::SourceChanged)?;
        for root in session.descendants.iter().copied() {
            self.shallow_validate_root_word(&identity, root)
                .map_err(|_| RegionSetPortableHashRejection::SourceChanged)?;
        }
        for frame_index in 0..session.maps.len() {
            let (source_root, ready, workspace_clear) = session
                .maps
                .get(frame_index)
                .map(|frame| (frame.source, frame.ready, frame.workspace.is_clear()))
                .ok_or(RegionSetPortableHashRejection::SourceChanged)?;
            if ready || workspace_clear {
                continue;
            }
            let source = session
                .word(source_root)
                .ok_or(RegionSetPortableHashRejection::SourceChanged)?;
            let frame = session
                .maps
                .get_mut(frame_index)
                .ok_or(RegionSetPortableHashRejection::SourceChanged)?;
            self.refresh_map_update_candidate_semantics_after_collection(
                lease,
                RegionSetPortableHashSession::map_generation(frame_index)?,
                &mut frame.workspace,
                &[source],
                &frame.semantic_roots,
            )
            .map_err(portable_hash_plan_rejection)?;
        }
        session.identity = observed;
        Ok(session.root_count())
    }

    /// Fill and bind one already-inventoried Hybrid semantic root.
    ///
    /// # Errors
    ///
    /// Returns a rejection if the pending frame, child, or root coordinates no
    /// longer match, or resident-root projection and binding fail.
    pub fn fulfill_portable_hash_resident_semantic_root(
        &self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetPortableHashSession,
        frame_index: usize,
        need: &PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<(), RegionSetPortableHashRejection> {
        let admission = session.prepare_semantic_root_admission(frame_index, need)?;
        let source_root = session
            .maps
            .get(frame_index)
            .map(|frame| frame.source)
            .ok_or(RegionSetPortableHashRejection::Terminal)?;
        let source = session
            .word(source_root)
            .ok_or(RegionSetPortableHashRejection::SourceChanged)?;
        let frame = session
            .maps
            .get_mut(frame_index)
            .ok_or(RegionSetPortableHashRejection::Terminal)?;
        let (_pending, role) = frame
            .pending_need
            .as_ref()
            .filter(|(pending, _)| pending.matches(need))
            .ok_or(RegionSetPortableHashRejection::Projection)?;
        let role = role.ok_or(RegionSetPortableHashRejection::Projection)?;
        let placeholder = frame
            .semantic_roots
            .get_mut(
                role.checked_sub(1)
                    .ok_or(RegionSetPortableHashRejection::Projection)?,
            )
            .ok_or(RegionSetPortableHashRejection::Projection)?;
        self.fulfill_map_update_resident_semantic_root(
            lease,
            source,
            admission.generation(),
            0,
            admission.need(),
            placeholder,
        )
        .map_err(portable_hash_plan_rejection)?;
        session.finish_semantic_root_admission(admission)
    }

    fn portable_hash_resident_child(
        &self,
        source: ExecutionWord,
        index: usize,
    ) -> Result<ExecutionWord, RegionSetPortableHashRejection> {
        let semantic =
            LiveRegionSemanticSource::new(self, source).map_err(portable_hash_projection)?;
        let SemanticValue::Object(LiveSemanticObject::Resident(object)) =
            semantic.root_value().map_err(portable_hash_projection)?
        else {
            return Err(RegionSetPortableHashRejection::Projection);
        };
        semantic
            .resident_field_word(object, index)
            .map_err(portable_hash_projection)
    }

    fn portable_hash_base_entry(
        &self,
        source: ExecutionWord,
        checkpoint: RegionSetPersistentMapSnapshotCheckpoint,
    ) -> Result<(PersistentMapPairRoot, PersistentMapPairRoot), RegionSetPortableHashRejection>
    {
        let descriptor = self
            .map_update_hamt_descriptor(source)
            .ok_or(RegionSetPortableHashRejection::Projection)?;
        let selection = descriptor
            .store
            .prepare_representation_snapshot_import(
                checkpoint.inner,
                PersistentMapSnapshotDirection::Forward,
                PersistentMapSnapshotRole::Association,
            )
            .map_err(portable_hash_projection)?;
        let PersistentMapSnapshotSelection::Selected { import, .. } = selection else {
            return Err(RegionSetPortableHashRejection::Projection);
        };
        let PersistentMapSnapshotImport::Association { key, value } = import else {
            return Err(RegionSetPortableHashRejection::Projection);
        };
        Ok((key, value))
    }

    /// Advance no more than `work_budget` source actions.
    ///
    /// Every capacity outcome restores the exact current task before
    /// returning. The canonical hash stream reserves for the complete slice
    /// before any source or cursor state changes.
    ///
    /// # Errors
    ///
    /// Returns a rejection for a zero budget, a completed session, a changed
    /// publication, or invalid source projection or hash events. Capacity
    /// requests that can be retried are returned as progress outcomes.
    pub fn advance_portable_hash_session(
        &self,
        lease: &SchedulerTermLease,
        session: &mut RegionSetPortableHashSession,
        work_budget: usize,
    ) -> Result<RegionSetPortableHashProgress, RegionSetPortableHashRejection> {
        if work_budget == 0 {
            return Err(RegionSetPortableHashRejection::EmptyWorkBudget);
        }
        if session.terminal {
            return Err(RegionSetPortableHashRejection::Terminal);
        }
        let observed = self
            .root_scan_identity(lease)
            .map_err(|_| RegionSetPortableHashRejection::SourceChanged)?;
        if !session.identity.same_publication(&observed) {
            return Err(RegionSetPortableHashRejection::SourceChanged);
        }
        let hash = session
            .hash
            .as_mut()
            .ok_or(RegionSetPortableHashRejection::Terminal)?;
        match hash.try_reserve_events(work_budget) {
            Ok(()) => {}
            Err(PortableHashCapacityRejection::Storage) => {
                return Ok(RegionSetPortableHashProgress::NeedCapacity {
                    work_charged: 0,
                    need: RegionSetPortableHashCapacityNeed::HashFrames {
                        event_allowance: work_budget,
                    },
                });
            }
            Err(PortableHashCapacityRejection::Overflow) => {
                return Err(RegionSetPortableHashRejection::Capacity);
            }
            Err(PortableHashCapacityRejection::Terminal) => {
                return Err(RegionSetPortableHashRejection::Terminal);
            }
        }
        if !session.started {
            if session.work.capacity() < 1 {
                return Ok(RegionSetPortableHashProgress::NeedCapacity {
                    work_charged: 0,
                    need: RegionSetPortableHashCapacityNeed::Traversal { required: 1 },
                });
            }
            session.work.push(RegionSetPortableHashWork::Resident(
                RegionSetPortableHashRoot::Source,
            ));
            session.started = true;
        }

        macro_rules! need_traversal {
            ($additional:expr, $restore:expr, $charged:expr) => {{
                let required = session
                    .work
                    .len()
                    .checked_add($additional)
                    .ok_or(RegionSetPortableHashRejection::Capacity)?;
                if session.work.capacity() < required {
                    session.work.push($restore);
                    return Ok(RegionSetPortableHashProgress::NeedCapacity {
                        work_charged: $charged,
                        need: RegionSetPortableHashCapacityNeed::Traversal { required },
                    });
                }
            }};
        }
        macro_rules! emit {
            ($event:expr, $charged:ident) => {{
                session
                    .hash
                    .as_mut()
                    .ok_or(RegionSetPortableHashRejection::Terminal)?
                    .accept($event)
                    .map_err(portable_hash_event_rejection)?;
                $charged += 1;
            }};
        }

        let mut work_charged = 0_usize;
        while work_charged < work_budget {
            let Some(task) = session.work.pop() else {
                let hash = session
                    .hash
                    .take()
                    .ok_or(RegionSetPortableHashRejection::Terminal)?
                    .finish()
                    .map_err(RegionSetPortableHashRejection::Hash)?;
                session.terminal = true;
                return Ok(RegionSetPortableHashProgress::Ready { work_charged, hash });
            };
            match task {
                RegionSetPortableHashWork::End => {
                    emit!(PortableHashEvent::End, work_charged);
                }
                RegionSetPortableHashWork::EndBigInt => {
                    emit!(PortableHashEvent::EndBigInteger, work_charged);
                }
                RegionSetPortableHashWork::EndBinary => {
                    emit!(PortableHashEvent::EndBitString, work_charged);
                }
                RegionSetPortableHashWork::Resident(root) => {
                    let word = session
                        .word(root)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    match word.decode().map_err(portable_hash_projection)? {
                        DecodedExecutionWord::Small(value) => {
                            emit!(PortableHashEvent::Integer(value), work_charged);
                        }
                        DecodedExecutionWord::Atom(index) => {
                            let atom = crate::atom_registry::resolve(index)
                                .ok_or(RegionSetPortableHashRejection::Projection)?;
                            emit!(
                                PortableHashEvent::Atom(atom.name().as_bytes()),
                                work_charged
                            );
                        }
                        DecodedExecutionWord::EmptyTuple => {
                            need_traversal!(
                                1,
                                RegionSetPortableHashWork::Resident(root),
                                work_charged
                            );
                            session.work.push(RegionSetPortableHashWork::End);
                            emit!(PortableHashEvent::BeginTuple { arity: 0 }, work_charged);
                        }
                        DecodedExecutionWord::Nil => {
                            emit!(PortableHashEvent::Nil, work_charged);
                        }
                        DecodedExecutionWord::NonValue => {
                            return Err(RegionSetPortableHashRejection::Unsupported);
                        }
                        DecodedExecutionWord::Direct(reference) => {
                            let live = LiveB5Source::open_region_set_detach(self)
                                .map_err(portable_hash_projection)?;
                            let (space, start, kind) = live
                                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                                .map_err(portable_hash_projection)?;
                            match kind {
                                DirectKind::Cons => {
                                    need_traversal!(
                                        2,
                                        RegionSetPortableHashWork::Resident(root),
                                        work_charged
                                    );
                                    session.work.push(RegionSetPortableHashWork::End);
                                    session.work.push(
                                        RegionSetPortableHashWork::ResidentChildren {
                                            source: root,
                                            next: 0,
                                            count: 2,
                                        },
                                    );
                                    emit!(PortableHashEvent::BeginCons, work_charged);
                                }
                                DirectKind::Boxed => {
                                    let header = LiveRegionSemanticSource::direct_header(
                                        &live, space, start,
                                    )
                                    .map_err(portable_hash_projection)?;
                                    match header.kind() {
                                        ObjectKind::Tuple => {
                                            let arity = usize::try_from(header.payload_words())
                                                .map_err(|_| {
                                                    RegionSetPortableHashRejection::Capacity
                                                })?;
                                            let additional = 1 + usize::from(arity != 0);
                                            need_traversal!(
                                                additional,
                                                RegionSetPortableHashWork::Resident(root),
                                                work_charged
                                            );
                                            session.work.push(RegionSetPortableHashWork::End);
                                            if arity != 0 {
                                                session.work.push(
                                                    RegionSetPortableHashWork::ResidentChildren {
                                                        source: root,
                                                        next: 0,
                                                        count: arity,
                                                    },
                                                );
                                            }
                                            emit!(
                                                PortableHashEvent::BeginTuple { arity },
                                                work_charged
                                            );
                                        }
                                        ObjectKind::FlatMap => {
                                            let view =
                                                DirectMapAllocationView::at(&live, space, start)
                                                    .map_err(portable_hash_projection)?
                                                    .ok_or(
                                                        RegionSetPortableHashRejection::Projection,
                                                    )?;
                                            let DirectMapAllocationKind::FlatMap { pair_count } =
                                                view.kind()
                                            else {
                                                return Err(
                                                    RegionSetPortableHashRejection::Projection,
                                                );
                                            };
                                            if view.is_private() {
                                                return Err(
                                                    RegionSetPortableHashRejection::Projection,
                                                );
                                            }
                                            let child_count = pair_count
                                                .checked_mul(2)
                                                .ok_or(RegionSetPortableHashRejection::Capacity)?;
                                            let additional = 1 + usize::from(child_count != 0);
                                            need_traversal!(
                                                additional,
                                                RegionSetPortableHashWork::Resident(root),
                                                work_charged
                                            );
                                            session.work.push(RegionSetPortableHashWork::End);
                                            if child_count != 0 {
                                                session.work.push(
                                                    RegionSetPortableHashWork::FlatMapChildren {
                                                        source: root,
                                                        next: 0,
                                                        count: child_count,
                                                    },
                                                );
                                            }
                                            emit!(
                                                PortableHashEvent::BeginMap { pair_count },
                                                work_charged
                                            );
                                        }
                                        ObjectKind::HamtMap => {
                                            let view =
                                                DirectMapAllocationView::at(&live, space, start)
                                                    .map_err(portable_hash_projection)?
                                                    .ok_or(
                                                        RegionSetPortableHashRejection::Projection,
                                                    )?;
                                            let DirectMapAllocationKind::HamtHead {
                                                map_size, ..
                                            } = view.kind()
                                            else {
                                                return Err(
                                                    RegionSetPortableHashRejection::Projection,
                                                );
                                            };
                                            if view.is_private() {
                                                return Err(
                                                    RegionSetPortableHashRejection::Projection,
                                                );
                                            }
                                            let required_frames =
                                                session.maps.len().checked_add(1).ok_or(
                                                    RegionSetPortableHashRejection::Capacity,
                                                )?;
                                            if session.maps.capacity() < required_frames {
                                                session.work.push(
                                                    RegionSetPortableHashWork::Resident(root),
                                                );
                                                return Ok(
                                                    RegionSetPortableHashProgress::NeedCapacity {
                                                        work_charged,
                                                        need: RegionSetPortableHashCapacityNeed::MapFrames {
                                                            required: required_frames,
                                                        },
                                                    },
                                                );
                                            }
                                            need_traversal!(
                                                2,
                                                RegionSetPortableHashWork::Resident(root),
                                                work_charged
                                            );
                                            let frame = session.maps.len();
                                            session.maps.push(RegionSetPortableHashMapFrame {
                                                source: root,
                                                position: 0,
                                                pair_count: map_size,
                                                direct_cursor: Some(
                                                    DirectHamtPairCursor::new(map_size),
                                                ),
                                                entries: Vec::new(),
                                                workspace:
                                                    PreparedMapUpdateCandidateSemanticWorkspace::new(
                                                    ),
                                                semantic_roots: Vec::new(),
                                                pending_need: None,
                                                ready: false,
                                            });
                                            session.work.push(RegionSetPortableHashWork::End);
                                            session.work.push(
                                                RegionSetPortableHashWork::ResidentMapCollect {
                                                    frame,
                                                },
                                            );
                                            emit!(
                                                PortableHashEvent::BeginMap {
                                                    pair_count: map_size
                                                },
                                                work_charged
                                            );
                                        }
                                        ObjectKind::Binary | ObjectKind::BitBinary => {
                                            let window = live
                                                .validate_binary_window(space, start, header)
                                                .map_err(portable_hash_projection)?;
                                            let additional = 1 + usize::from(window.bit_len != 0);
                                            need_traversal!(
                                                additional,
                                                RegionSetPortableHashWork::Resident(root),
                                                work_charged
                                            );
                                            session.work.push(RegionSetPortableHashWork::EndBinary);
                                            if window.bit_len != 0 {
                                                session.work.push(
                                                    RegionSetPortableHashWork::BinaryChunks {
                                                        source: root,
                                                        next_bit: 0,
                                                        bit_len: window.bit_len,
                                                    },
                                                );
                                            }
                                            emit!(
                                                PortableHashEvent::BeginBitString {
                                                    bit_len: window.bit_len,
                                                },
                                                work_charged
                                            );
                                        }
                                        _ => {
                                            return Err(
                                                RegionSetPortableHashRejection::Unsupported,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        DecodedExecutionWord::External(reference) => {
                            let live = LiveB5Source::open_region_set_detach(self)
                                .map_err(portable_hash_projection)?;
                            let descriptor = LiveRegionSemanticSource::qualified_descriptor(
                                self, &live, reference,
                            )
                            .map_err(portable_hash_projection)?;
                            match descriptor.kind {
                                DescriptorRecordKind::ResidentBigInt => {
                                    let ResidentDescriptorView::BigInt(value) = self
                                        .project_descriptor_in_source(descriptor, Some(&live))
                                        .map_err(portable_hash_projection)?
                                    else {
                                        return Err(RegionSetPortableHashRejection::Projection);
                                    };
                                    let count = value.limbs.len();
                                    need_traversal!(
                                        2,
                                        RegionSetPortableHashWork::Resident(root),
                                        work_charged
                                    );
                                    session.work.push(RegionSetPortableHashWork::EndBigInt);
                                    session.work.push(RegionSetPortableHashWork::BigIntLimbs {
                                        source: root,
                                        next: 0,
                                        count,
                                    });
                                    emit!(
                                        PortableHashEvent::BeginBigInteger {
                                            negative: value.sign == ResidentBigIntSign::Negative,
                                            limb_count: count,
                                        },
                                        work_charged
                                    );
                                }
                                DescriptorRecordKind::ResidentFloat => {
                                    let ResidentDescriptorView::Float(value) = self
                                        .project_descriptor_in_source(descriptor, Some(&live))
                                        .map_err(portable_hash_projection)?
                                    else {
                                        return Err(RegionSetPortableHashRejection::Projection);
                                    };
                                    emit!(
                                        PortableHashEvent::Float(f64::from_bits(value.bits)),
                                        work_charged
                                    );
                                }
                                DescriptorRecordKind::ResidentRef
                                | DescriptorRecordKind::ResidentMagicRef => {
                                    let identity = match self
                                        .project_descriptor_in_source(descriptor, Some(&live))
                                        .map_err(portable_hash_projection)?
                                    {
                                        ResidentDescriptorView::Ref(value) => &value.identity,
                                        ResidentDescriptorView::MagicRef(value) => &value.identity,
                                        _ => {
                                            return Err(RegionSetPortableHashRejection::Projection);
                                        }
                                    };
                                    emit!(
                                        PortableHashEvent::Reference(
                                            identity.ids().first().copied().unwrap_or(0),
                                        ),
                                        work_charged
                                    );
                                }
                                DescriptorRecordKind::ResidentPort => {
                                    let ResidentDescriptorView::Port(value) = self
                                        .project_descriptor_in_source(descriptor, Some(&live))
                                        .map_err(portable_hash_projection)?
                                    else {
                                        return Err(RegionSetPortableHashRejection::Projection);
                                    };
                                    emit!(
                                        PortableHashEvent::Port(value.identity.id()),
                                        work_charged
                                    );
                                }
                                DescriptorRecordKind::ResidentPid => {
                                    let ResidentDescriptorView::Pid(value) = self
                                        .project_descriptor_in_source(descriptor, Some(&live))
                                        .map_err(portable_hash_projection)?
                                    else {
                                        return Err(RegionSetPortableHashRejection::Projection);
                                    };
                                    emit!(
                                        PortableHashEvent::Pid(value.identity.id()),
                                        work_charged
                                    );
                                }
                                DescriptorRecordKind::ResidentFun => {
                                    let fun = self
                                        .project_fun_descriptor_in_source(descriptor, Some(&live))
                                        .map_err(portable_hash_projection)?;
                                    let count = fun.environment.len();
                                    let additional = 1 + usize::from(count != 0);
                                    need_traversal!(
                                        additional,
                                        RegionSetPortableHashWork::Resident(root),
                                        work_charged
                                    );
                                    session.work.push(RegionSetPortableHashWork::End);
                                    if count != 0 {
                                        session.work.push(
                                            RegionSetPortableHashWork::ResidentChildren {
                                                source: root,
                                                next: 0,
                                                count,
                                            },
                                        );
                                    }
                                    match fun.kind {
                                        FunKind::Local => emit!(
                                            PortableHashEvent::BeginLocalFun {
                                                module: fun.module.atom().as_bytes(),
                                                index: fun.index,
                                                old_uniq: fun.old_uniq,
                                                env_len: count,
                                            },
                                            work_charged
                                        ),
                                        FunKind::External => emit!(
                                            PortableHashEvent::BeginExternalFun {
                                                module: fun.module.atom().as_bytes(),
                                                function: fun.function.atom().as_bytes(),
                                                arity: fun.arity,
                                            },
                                            work_charged
                                        ),
                                    }
                                }
                                DescriptorRecordKind::ResidentFlatMap => {
                                    let ResidentDescriptorView::FlatMap(map) = self
                                        .project_descriptor_in_source(descriptor, Some(&live))
                                        .map_err(portable_hash_projection)?
                                    else {
                                        return Err(RegionSetPortableHashRejection::Projection);
                                    };
                                    let count = map.children.len();
                                    let additional = 1 + usize::from(count != 0);
                                    need_traversal!(
                                        additional,
                                        RegionSetPortableHashWork::Resident(root),
                                        work_charged
                                    );
                                    session.work.push(RegionSetPortableHashWork::End);
                                    if count != 0 {
                                        session.work.push(
                                            RegionSetPortableHashWork::FlatMapChildren {
                                                source: root,
                                                next: 0,
                                                count,
                                            },
                                        );
                                    }
                                    emit!(
                                        PortableHashEvent::BeginMap {
                                            pair_count: map.pair_count,
                                        },
                                        work_charged
                                    );
                                }
                                DescriptorRecordKind::HamtMap => {
                                    let descriptor = self
                                        .project_hamt_descriptor(descriptor)
                                        .map_err(portable_hash_projection)?;
                                    let pair_count = descriptor
                                        .logical_len()
                                        .map_err(portable_hash_projection)?;
                                    let required_frames = session
                                        .maps
                                        .len()
                                        .checked_add(1)
                                        .ok_or(RegionSetPortableHashRejection::Capacity)?;
                                    if session.maps.capacity() < required_frames {
                                        session
                                            .work
                                            .push(RegionSetPortableHashWork::Resident(root));
                                        return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                            work_charged,
                                            need: RegionSetPortableHashCapacityNeed::MapFrames {
                                                required: required_frames,
                                            },
                                        });
                                    }
                                    need_traversal!(
                                        2,
                                        RegionSetPortableHashWork::Resident(root),
                                        work_charged
                                    );
                                    let frame = session.maps.len();
                                    session.maps.push(RegionSetPortableHashMapFrame {
                                        source: root,
                                        position: 0,
                                        pair_count,
                                        direct_cursor: None,
                                        entries: Vec::new(),
                                        workspace: PreparedMapUpdateCandidateSemanticWorkspace::new(
                                        ),
                                        semantic_roots: Vec::new(),
                                        pending_need: None,
                                        ready: false,
                                    });
                                    session.work.push(RegionSetPortableHashWork::End);
                                    session.work.push(
                                        RegionSetPortableHashWork::ResidentMapCollect { frame },
                                    );
                                    emit!(PortableHashEvent::BeginMap { pair_count }, work_charged);
                                }
                                DescriptorRecordKind::ResidentNativeRecord => {
                                    let ResidentDescriptorView::NativeRecord(record) = self
                                        .project_descriptor_in_source(descriptor, Some(&live))
                                        .map_err(portable_hash_projection)?
                                    else {
                                        return Err(RegionSetPortableHashRejection::Projection);
                                    };
                                    let definition = ResidentNativeRecordDefinition::new(
                                        NativeRecordDefinitionSource::Live(&live),
                                        record.definition(),
                                        record.field_count(),
                                    )
                                    .map_err(|_| RegionSetPortableHashRejection::Projection)?;
                                    let count = record.field_count();
                                    let additional = 1 + usize::from(count != 0) * 2;
                                    need_traversal!(
                                        additional,
                                        RegionSetPortableHashWork::Resident(root),
                                        work_charged
                                    );
                                    session.work.push(RegionSetPortableHashWork::End);
                                    if count != 0 {
                                        session.work.push(
                                            RegionSetPortableHashWork::NativeRecordValues {
                                                source: root,
                                                remaining: count,
                                                scan: 0,
                                                count,
                                                after: None,
                                                best: None,
                                            },
                                        );
                                        session.work.push(
                                            RegionSetPortableHashWork::NativeRecordFields {
                                                source: root,
                                                next: 0,
                                                count,
                                            },
                                        );
                                    }
                                    emit!(
                                        PortableHashEvent::BeginNativeRecord {
                                            module: definition.module().atom().as_bytes(),
                                            name: definition.name().atom().as_bytes(),
                                            exported: definition.is_exported(),
                                            field_count: count,
                                        },
                                        work_charged
                                    );
                                }
                                DescriptorRecordKind::ResidentLiteralArea => {
                                    let (_, area) = live
                                        .literal_area_binding(
                                            reference,
                                            RelocationWordLocation::Root(0),
                                        )
                                        .map_err(portable_hash_projection)?;
                                    let resolved = area
                                        .resolve_external_root(reference)
                                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                                    let selected = area
                                        .select_internal_root(resolved)
                                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                                    need_traversal!(
                                        1,
                                        RegionSetPortableHashWork::Resident(root),
                                        work_charged
                                    );
                                    session.work.push(RegionSetPortableHashWork::Immutable(
                                        OwnedTermVisitCursor::new_for_portable_hash(
                                            OwnedTerm::from_persistent_map_pair_fragment(selected),
                                        ),
                                    ));
                                    work_charged += 1;
                                }
                                DescriptorRecordKind::Vacant => {
                                    return Err(RegionSetPortableHashRejection::Projection);
                                }
                                DescriptorRecordKind::ResidentResource
                                | DescriptorRecordKind::ResidentMatchContext
                                | DescriptorRecordKind::ResidentMapOrigin
                                | DescriptorRecordKind::ResidentBinaryLease => {
                                    return Err(RegionSetPortableHashRejection::Unsupported);
                                }
                            }
                        }
                    }
                }
                RegionSetPortableHashWork::ResidentChildren {
                    source,
                    next,
                    count,
                } => {
                    if next >= count {
                        return Err(RegionSetPortableHashRejection::Projection);
                    }
                    let required_roots = session
                        .descendants
                        .len()
                        .checked_add(1)
                        .ok_or(RegionSetPortableHashRejection::Capacity)?;
                    if session.descendants.capacity() < required_roots {
                        session
                            .work
                            .push(RegionSetPortableHashWork::ResidentChildren {
                                source,
                                next,
                                count,
                            });
                        return Ok(RegionSetPortableHashProgress::NeedCapacity {
                            work_charged,
                            need: RegionSetPortableHashCapacityNeed::ResidentRoots {
                                required: required_roots,
                            },
                        });
                    }
                    let has_more = next + 1 < count;
                    let additional = 1 + usize::from(has_more);
                    need_traversal!(
                        additional,
                        RegionSetPortableHashWork::ResidentChildren {
                            source,
                            next,
                            count,
                        },
                        work_charged
                    );
                    let source_word = session
                        .word(source)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let child = self.portable_hash_resident_child(source_word, next)?;
                    let child_index = session.descendants.len();
                    session.descendants.push(child);
                    if has_more {
                        session
                            .work
                            .push(RegionSetPortableHashWork::ResidentChildren {
                                source,
                                next: next + 1,
                                count,
                            });
                    }
                    session.work.push(RegionSetPortableHashWork::Resident(
                        RegionSetPortableHashRoot::Descendant(child_index),
                    ));
                    work_charged += 1;
                }
                RegionSetPortableHashWork::FlatMapChildren {
                    source,
                    next,
                    count,
                } => {
                    if next >= count {
                        return Err(RegionSetPortableHashRejection::Projection);
                    }
                    let required_roots = session
                        .descendants
                        .len()
                        .checked_add(1)
                        .ok_or(RegionSetPortableHashRejection::Capacity)?;
                    if session.descendants.capacity() < required_roots {
                        session
                            .work
                            .push(RegionSetPortableHashWork::FlatMapChildren {
                                source,
                                next,
                                count,
                            });
                        return Ok(RegionSetPortableHashProgress::NeedCapacity {
                            work_charged,
                            need: RegionSetPortableHashCapacityNeed::ResidentRoots {
                                required: required_roots,
                            },
                        });
                    }
                    let has_more = next + 1 < count;
                    let additional = 1 + usize::from(has_more);
                    need_traversal!(
                        additional,
                        RegionSetPortableHashWork::FlatMapChildren {
                            source,
                            next,
                            count,
                        },
                        work_charged
                    );
                    let word = session
                        .word(source)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let live = LiveB5Source::open_region_set_detach(self)
                        .map_err(portable_hash_projection)?;
                    let semantic = LiveRegionSemanticSource::from_open_source(self, &live, word)
                        .map_err(portable_hash_projection)?;
                    let SemanticValue::Object(LiveSemanticObject::Resident(object)) =
                        semantic.root_value().map_err(portable_hash_projection)?
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    let SemanticObjectHeader::Map { pair_count, .. } = semantic
                        .object_header(LiveSemanticObject::Resident(object))
                        .map_err(portable_hash_projection)?
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    let expected_count = pair_count
                        .checked_mul(2)
                        .ok_or(RegionSetPortableHashRejection::Capacity)?;
                    if expected_count != count {
                        return Err(RegionSetPortableHashRejection::Projection);
                    }
                    let pair = next / 2;
                    let field = if next.is_multiple_of(2) {
                        pair
                    } else {
                        pair_count
                            .checked_add(pair)
                            .ok_or(RegionSetPortableHashRejection::Capacity)?
                    };
                    let child = semantic
                        .resident_loader_field_word(object, field)
                        .map_err(portable_hash_projection)?;
                    let child_index = session.descendants.len();
                    session.descendants.push(child);
                    if has_more {
                        session
                            .work
                            .push(RegionSetPortableHashWork::FlatMapChildren {
                                source,
                                next: next + 1,
                                count,
                            });
                    }
                    session.work.push(RegionSetPortableHashWork::Resident(
                        RegionSetPortableHashRoot::Descendant(child_index),
                    ));
                    work_charged += 1;
                }
                RegionSetPortableHashWork::BigIntLimbs {
                    source,
                    next,
                    count,
                } => {
                    if next >= count {
                        return Err(RegionSetPortableHashRejection::Projection);
                    }
                    let word = session
                        .word(source)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let DecodedExecutionWord::External(reference) =
                        word.decode().map_err(portable_hash_projection)?
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    let live = LiveB5Source::open_region_set_detach(self)
                        .map_err(portable_hash_projection)?;
                    let descriptor =
                        LiveRegionSemanticSource::qualified_descriptor(self, &live, reference)
                            .map_err(portable_hash_projection)?;
                    let ResidentDescriptorView::BigInt(value) = self
                        .project_descriptor_in_source(descriptor, Some(&live))
                        .map_err(portable_hash_projection)?
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    let limb = *value
                        .limbs
                        .get(next)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    if next + 1 < count {
                        session.work.push(RegionSetPortableHashWork::BigIntLimbs {
                            source,
                            next: next + 1,
                            count,
                        });
                    }
                    emit!(PortableHashEvent::BigIntegerLimb(limb), work_charged);
                }
                RegionSetPortableHashWork::BinaryChunks {
                    source,
                    next_bit,
                    bit_len,
                } => {
                    let word = session
                        .word(source)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let semantic = LiveRegionSemanticSource::new(self, word)
                        .map_err(portable_hash_projection)?;
                    let SemanticValue::Scalar(SemanticScalar::Binary(binary)) =
                        semantic.root_value().map_err(portable_hash_projection)?
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    if binary.bit_len() != bit_len || next_bit >= bit_len {
                        return Err(RegionSetPortableHashRejection::Projection);
                    }
                    let (bits, width) = binary
                        .chunk_bits(next_bit)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let next = next_bit
                        .checked_add(u64::from(width))
                        .filter(|next| *next <= bit_len)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    if next < bit_len {
                        session.work.push(RegionSetPortableHashWork::BinaryChunks {
                            source,
                            next_bit: next,
                            bit_len,
                        });
                    }
                    emit!(
                        PortableHashEvent::BitStringChunk { bits, width },
                        work_charged
                    );
                }
                RegionSetPortableHashWork::NativeRecordFields {
                    source,
                    next,
                    count,
                } => {
                    if next >= count {
                        return Err(RegionSetPortableHashRejection::Projection);
                    }
                    let word = session
                        .word(source)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let DecodedExecutionWord::External(reference) =
                        word.decode().map_err(portable_hash_projection)?
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    let live = LiveB5Source::open_region_set_detach(self)
                        .map_err(portable_hash_projection)?;
                    let descriptor =
                        LiveRegionSemanticSource::qualified_descriptor(self, &live, reference)
                            .map_err(portable_hash_projection)?;
                    let ResidentDescriptorView::NativeRecord(record) = self
                        .project_descriptor_in_source(descriptor, Some(&live))
                        .map_err(portable_hash_projection)?
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    let definition = ResidentNativeRecordDefinition::new(
                        NativeRecordDefinitionSource::Live(&live),
                        record.definition(),
                        record.field_count(),
                    )
                    .map_err(|_| RegionSetPortableHashRejection::Projection)?;
                    let field = definition
                        .field_name(next)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    if next + 1 < count {
                        session
                            .work
                            .push(RegionSetPortableHashWork::NativeRecordFields {
                                source,
                                next: next + 1,
                                count,
                            });
                    }
                    emit!(
                        PortableHashEvent::NativeRecordField {
                            name: field.atom().as_bytes(),
                            atom_table_index: field.index(),
                        },
                        work_charged
                    );
                }
                RegionSetPortableHashWork::NativeRecordValues {
                    source,
                    remaining,
                    scan,
                    count,
                    after,
                    mut best,
                } => {
                    if remaining == 0 || scan > count {
                        return Err(RegionSetPortableHashRejection::Projection);
                    }
                    let word = session
                        .word(source)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let DecodedExecutionWord::External(reference) =
                        word.decode().map_err(portable_hash_projection)?
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    let live = LiveB5Source::open_region_set_detach(self)
                        .map_err(portable_hash_projection)?;
                    let descriptor =
                        LiveRegionSemanticSource::qualified_descriptor(self, &live, reference)
                            .map_err(portable_hash_projection)?;
                    let ResidentDescriptorView::NativeRecord(record) = self
                        .project_descriptor_in_source(descriptor, Some(&live))
                        .map_err(portable_hash_projection)?
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    if record.field_count() != count {
                        return Err(RegionSetPortableHashRejection::Projection);
                    }
                    let definition = ResidentNativeRecordDefinition::new(
                        NativeRecordDefinitionSource::Live(&live),
                        record.definition(),
                        record.field_count(),
                    )
                    .map_err(|_| RegionSetPortableHashRejection::Projection)?;
                    if scan < count {
                        let index = definition
                            .field_name(scan)
                            .ok_or(RegionSetPortableHashRejection::Projection)?
                            .index();
                        if after.is_none_or(|after| (index, scan) > after)
                            && best.is_none_or(|best| (index, scan) < best)
                        {
                            best = Some((index, scan));
                        }
                        session
                            .work
                            .push(RegionSetPortableHashWork::NativeRecordValues {
                                source,
                                remaining,
                                scan: scan + 1,
                                count,
                                after,
                                best,
                            });
                        work_charged += 1;
                        continue;
                    }
                    let Some((atom_table_index, field_index)) = best else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    let required_roots = session
                        .descendants
                        .len()
                        .checked_add(1)
                        .ok_or(RegionSetPortableHashRejection::Capacity)?;
                    if session.descendants.capacity() < required_roots {
                        session
                            .work
                            .push(RegionSetPortableHashWork::NativeRecordValues {
                                source,
                                remaining,
                                scan,
                                count,
                                after,
                                best: Some((atom_table_index, field_index)),
                            });
                        return Ok(RegionSetPortableHashProgress::NeedCapacity {
                            work_charged,
                            need: RegionSetPortableHashCapacityNeed::ResidentRoots {
                                required: required_roots,
                            },
                        });
                    }
                    let additional = 1 + usize::from(remaining > 1);
                    need_traversal!(
                        additional,
                        RegionSetPortableHashWork::NativeRecordValues {
                            source,
                            remaining,
                            scan,
                            count,
                            after,
                            best: Some((atom_table_index, field_index)),
                        },
                        work_charged
                    );
                    let child = record
                        .values()
                        .get(
                            definition
                                .value_index(field_index)
                                .ok_or(RegionSetPortableHashRejection::Projection)?,
                        )
                        .copied()
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let child_index = session.descendants.len();
                    session.descendants.push(child);
                    if remaining > 1 {
                        session
                            .work
                            .push(RegionSetPortableHashWork::NativeRecordValues {
                                source,
                                remaining: remaining - 1,
                                scan: 0,
                                count,
                                after: Some((atom_table_index, field_index)),
                                best: None,
                            });
                    }
                    session.work.push(RegionSetPortableHashWork::Resident(
                        RegionSetPortableHashRoot::Descendant(child_index),
                    ));
                    emit!(
                        PortableHashEvent::NativeRecordValue { atom_table_index },
                        work_charged
                    );
                }
                RegionSetPortableHashWork::Persistent(root) => match root {
                    PersistentMapPairRoot::Inline(value) => {
                        if let Some(value) = value.as_small() {
                            emit!(PortableHashEvent::Integer(value), work_charged);
                        } else if let Some(atom) = value.as_atom() {
                            emit!(PortableHashEvent::Atom(atom.as_bytes()), work_charged);
                        } else if value.is_empty_tuple() {
                            need_traversal!(
                                1,
                                RegionSetPortableHashWork::Persistent(
                                    PersistentMapPairRoot::Inline(value)
                                ),
                                work_charged
                            );
                            session.work.push(RegionSetPortableHashWork::End);
                            emit!(PortableHashEvent::BeginTuple { arity: 0 }, work_charged);
                        } else if value.is_nil() {
                            emit!(PortableHashEvent::Nil, work_charged);
                        } else {
                            return Err(RegionSetPortableHashRejection::Projection);
                        }
                    }
                    PersistentMapPairRoot::Fragment(root) => {
                        need_traversal!(
                            1,
                            RegionSetPortableHashWork::Persistent(PersistentMapPairRoot::Fragment(
                                root
                            )),
                            work_charged
                        );
                        session.work.push(RegionSetPortableHashWork::Immutable(
                            OwnedTermVisitCursor::new_for_portable_hash(
                                OwnedTerm::from_persistent_map_pair_fragment(root),
                            ),
                        ));
                        work_charged += 1;
                    }
                    PersistentMapPairRoot::NestedMap(edge) => {
                        let store = edge.into_map_pair_store();
                        let pair_count = store.len();
                        let additional = 1 + usize::from(pair_count != 0);
                        let required = session
                            .work
                            .len()
                            .checked_add(additional)
                            .ok_or(RegionSetPortableHashRejection::Capacity)?;
                        if session.work.capacity() < required {
                            session.work.push(RegionSetPortableHashWork::Persistent(
                                PersistentMapPairRoot::NestedMap(
                                    PersistentNestedStoreEdge::from_shared(store),
                                ),
                            ));
                            return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                work_charged,
                                need: RegionSetPortableHashCapacityNeed::Traversal { required },
                            });
                        }
                        session.work.push(RegionSetPortableHashWork::End);
                        if pair_count != 0 {
                            session.work.push(RegionSetPortableHashWork::StoreMapPairs {
                                store,
                                checkpoint: PersistentMapSnapshotCheckpoint::Initial,
                            });
                        }
                        emit!(PortableHashEvent::BeginMap { pair_count }, work_charged);
                    }
                },
                RegionSetPortableHashWork::Immutable(mut cursor) => {
                    let progress = cursor
                        .resume(
                            &mut PortableHashVisitor {
                                hash: session
                                    .hash
                                    .as_mut()
                                    .ok_or(RegionSetPortableHashRejection::Terminal)?,
                            },
                            1,
                        )
                        .map_err(|failure| portable_hash_owned_rejection(failure.rejection))?;
                    match progress {
                        OwnedTermVisitCursorProgress::Pending {
                            work_charged: charged,
                        } => {
                            session
                                .work
                                .push(RegionSetPortableHashWork::Immutable(cursor));
                            work_charged += charged;
                        }
                        OwnedTermVisitCursorProgress::NeedCapacity {
                            work_charged: charged,
                            required,
                        } => {
                            session
                                .work
                                .push(RegionSetPortableHashWork::Immutable(cursor));
                            return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                work_charged: work_charged + charged,
                                need: RegionSetPortableHashCapacityNeed::ImmutableSource {
                                    required,
                                },
                            });
                        }
                        OwnedTermVisitCursorProgress::Ready {
                            work_charged: charged,
                        } => {
                            work_charged += charged;
                        }
                    }
                }
                RegionSetPortableHashWork::StoreMapPairs { store, checkpoint } => {
                    need_traversal!(
                        3,
                        RegionSetPortableHashWork::StoreMapPairs {
                            store: Arc::clone(&store),
                            checkpoint,
                        },
                        work_charged
                    );
                    let selection = store
                        .prepare_representation_snapshot_import(
                            checkpoint,
                            PersistentMapSnapshotDirection::Forward,
                            PersistentMapSnapshotRole::Association,
                        )
                        .map_err(portable_hash_projection)?;
                    let PersistentMapSnapshotSelection::Selected {
                        import,
                        next_checkpoint,
                        has_more,
                    } = selection
                    else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    let PersistentMapSnapshotImport::Association { key, value } = import else {
                        return Err(RegionSetPortableHashRejection::Projection);
                    };
                    if has_more {
                        session.work.push(RegionSetPortableHashWork::StoreMapPairs {
                            store,
                            checkpoint: next_checkpoint,
                        });
                    }
                    session
                        .work
                        .push(RegionSetPortableHashWork::Persistent(value));
                    session
                        .work
                        .push(RegionSetPortableHashWork::Persistent(key));
                    work_charged += 1;
                }
                RegionSetPortableHashWork::ResidentMapCollect { frame: frame_index } => {
                    let source_root = session
                        .maps
                        .get(frame_index)
                        .map(|frame| frame.source)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let source = session
                        .word(source_root)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let direct_pair_count = session
                        .maps
                        .get(frame_index)
                        .filter(|frame| frame.direct_cursor.is_some())
                        .map(|frame| frame.pair_count);
                    if let Some(pair_count) = direct_pair_count {
                        let entries_capacity = session
                            .maps
                            .get(frame_index)
                            .map(|frame| frame.entries.capacity())
                            .ok_or(RegionSetPortableHashRejection::Projection)?;
                        if entries_capacity < pair_count {
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                work_charged,
                                need: RegionSetPortableHashCapacityNeed::MapEntries {
                                    frame: frame_index,
                                    required: pair_count,
                                },
                            });
                        }
                        let required_roots = session
                            .descendants
                            .len()
                            .checked_add(2)
                            .ok_or(RegionSetPortableHashRejection::Capacity)?;
                        if session.descendants.capacity() < required_roots {
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                work_charged,
                                need: RegionSetPortableHashCapacityNeed::ResidentRoots {
                                    required: required_roots,
                                },
                            });
                        }
                        need_traversal!(
                            1,
                            RegionSetPortableHashWork::ResidentMapCollect { frame: frame_index },
                            work_charged
                        );
                        let live = LiveB5Source::open_region_set_detach(self)
                            .map_err(portable_hash_projection)?;
                        let semantic =
                            LiveRegionSemanticSource::from_open_source(self, &live, source)
                                .map_err(portable_hash_projection)?;
                        let SemanticValue::Object(LiveSemanticObject::Resident(object)) =
                            semantic.root_value().map_err(portable_hash_projection)?
                        else {
                            return Err(RegionSetPortableHashRejection::Projection);
                        };
                        let (root, observed_count) = semantic
                            .direct_hamt_root(LiveSemanticObject::Resident(object))
                            .map_err(portable_hash_projection)?
                            .ok_or(RegionSetPortableHashRejection::Projection)?;
                        if observed_count != pair_count {
                            return Err(RegionSetPortableHashRejection::Projection);
                        }
                        let pair = session
                            .maps
                            .get_mut(frame_index)
                            .and_then(|frame| frame.direct_cursor.as_mut())
                            .ok_or(RegionSetPortableHashRejection::Projection)?
                            .next_pair(&live, root)
                            .map_err(portable_hash_projection)?;
                        if let Some([key, value]) = pair {
                            let key_index = session.descendants.len();
                            session.descendants.push(key);
                            let value_index = session.descendants.len();
                            session.descendants.push(value);
                            let frame = session
                                .maps
                                .get_mut(frame_index)
                                .ok_or(RegionSetPortableHashRejection::Projection)?;
                            frame.entries.push(RegionSetPortableHashMapEntry {
                                key: Some(RegionSetPortableHashEntryRoot::Resident(
                                    RegionSetPortableHashRoot::Descendant(key_index),
                                )),
                                value: Some(RegionSetPortableHashEntryRoot::Resident(
                                    RegionSetPortableHashRoot::Descendant(value_index),
                                )),
                            });
                            frame.position = frame
                                .position
                                .checked_add(1)
                                .ok_or(RegionSetPortableHashRejection::Capacity)?;
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                        } else {
                            let frame = session
                                .maps
                                .get_mut(frame_index)
                                .ok_or(RegionSetPortableHashRejection::Projection)?;
                            if frame.position != pair_count || frame.entries.len() != pair_count {
                                return Err(RegionSetPortableHashRejection::Projection);
                            }
                            frame.ready = true;
                            if pair_count != 0 {
                                session
                                    .work
                                    .push(RegionSetPortableHashWork::ResidentMapEntries {
                                        frame: frame_index,
                                        next: 0,
                                        value_next: false,
                                    });
                            }
                        }
                        work_charged += 1;
                        continue;
                    }
                    let frame = session
                        .maps
                        .get_mut(frame_index)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    if frame.entries.capacity() < frame.pair_count {
                        session
                            .work
                            .push(RegionSetPortableHashWork::ResidentMapCollect {
                                frame: frame_index,
                            });
                        return Ok(RegionSetPortableHashProgress::NeedCapacity {
                            work_charged,
                            need: RegionSetPortableHashCapacityNeed::MapEntries {
                                frame: frame_index,
                                required: frame.pair_count,
                            },
                        });
                    }
                    if let Some((need, role)) = frame.pending_need.as_mut() {
                        if role.is_none() {
                            let required = frame
                                .semantic_roots
                                .len()
                                .checked_add(1)
                                .ok_or(RegionSetPortableHashRejection::Capacity)?;
                            if frame.semantic_roots.capacity() < required {
                                session
                                    .work
                                    .push(RegionSetPortableHashWork::ResidentMapCollect {
                                        frame: frame_index,
                                    });
                                return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                    work_charged,
                                    need: RegionSetPortableHashCapacityNeed::MapSemanticRoots {
                                        frame: frame_index,
                                        required,
                                    },
                                });
                            }
                            frame.semantic_roots.push(ExecutionWord::nil());
                            *role = Some(frame.semantic_roots.len());
                        }
                        session
                            .work
                            .push(RegionSetPortableHashWork::ResidentMapCollect {
                                frame: frame_index,
                            });
                        return Ok(RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                            work_charged,
                            frame: frame_index,
                            need: need.clone(),
                            placeholder_prepared: true,
                        });
                    }
                    let progress = self
                        .start_or_resume_resident_map_representation_snapshot(
                            lease,
                            RegionSetPortableHashSession::map_generation(frame_index)?,
                            &mut frame.workspace,
                            PreparedMapUpdateResidentRootSet::new(&[source], &frame.semantic_roots),
                            0,
                            frame.position,
                            RegionSetPersistentMapSnapshotRole::Association,
                            1,
                        )
                        .map_err(|failure| match failure.rejection {
                            PreparedMapUpdateCandidateSemanticRejection::Plan(rejection) => {
                                portable_hash_plan_rejection(rejection)
                            }
                            PreparedMapUpdateCandidateSemanticRejection::Semantic(
                                PreparedLexicalSemanticWorkspaceRejection::Allocation,
                            ) => RegionSetPortableHashRejection::Capacity,
                            _ => RegionSetPortableHashRejection::Projection,
                        })?;
                    match progress {
                        PreparedResidentMapSnapshotProgress::Pending {
                            work_charged: charged,
                        } => {
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            work_charged += charged;
                        }
                        PreparedResidentMapSnapshotProgress::NeedPairCapacity {
                            work_charged: charged,
                            ..
                        } => {
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                work_charged: work_charged + charged,
                                need: RegionSetPortableHashCapacityNeed::MapPair {
                                    frame: frame_index,
                                },
                            });
                        }
                        PreparedResidentMapSnapshotProgress::NeedBindingCapacity {
                            work_charged: charged,
                            ..
                        } => {
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                work_charged: work_charged + charged,
                                need: RegionSetPortableHashCapacityNeed::MapBinding {
                                    frame: frame_index,
                                },
                            });
                        }
                        PreparedResidentMapSnapshotProgress::NeedResidentIdentityCapacity {
                            work_charged: charged,
                        } => {
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                work_charged: work_charged + charged,
                                need: RegionSetPortableHashCapacityNeed::MapResidentIdentity {
                                    frame: frame_index,
                                },
                            });
                        }
                        PreparedResidentMapSnapshotProgress::NeedScheduleCapacity {
                            work_charged: charged,
                        } => {
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                work_charged: work_charged + charged,
                                need: RegionSetPortableHashCapacityNeed::MapSchedule {
                                    frame: frame_index,
                                },
                            });
                        }
                        PreparedResidentMapSnapshotProgress::NeedResidentSemanticRoot {
                            work_charged: charged,
                            need,
                        } => {
                            frame.pending_need = Some((need.clone(), None));
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            return Ok(RegionSetPortableHashProgress::NeedResidentSemanticRoot {
                                work_charged: work_charged + charged,
                                frame: frame_index,
                                need,
                                placeholder_prepared: false,
                            });
                        }
                        PreparedResidentMapSnapshotProgress::RetireDuplicateResidentRoot {
                            work_charged: charged,
                            duplicate_role,
                            ..
                        } => {
                            if duplicate_role != frame.semantic_roots.len()
                                || frame.semantic_roots.pop().is_none()
                            {
                                return Err(RegionSetPortableHashRejection::Projection);
                            }
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            work_charged += charged;
                        }
                        PreparedResidentMapSnapshotProgress::Ready {
                            work_charged: charged,
                            entry,
                            ..
                        } => {
                            let entry = if let Some(checkpoint) = entry.base_checkpoint() {
                                let (key, value) =
                                    self.portable_hash_base_entry(source, checkpoint)?;
                                RegionSetPortableHashMapEntry {
                                    key: Some(RegionSetPortableHashEntryRoot::Persistent(key)),
                                    value: Some(RegionSetPortableHashEntryRoot::Persistent(value)),
                                }
                            } else {
                                let source_roots = [source];
                                let roots = PreparedMapUpdateResidentRootSet::new(
                                    &source_roots,
                                    &frame.semantic_roots,
                                );
                                let key = roots
                                    .word(
                                        entry
                                            .key_role()
                                            .ok_or(RegionSetPortableHashRejection::Projection)?,
                                    )
                                    .ok_or(RegionSetPortableHashRejection::Projection)?;
                                let value = roots
                                    .word(
                                        entry
                                            .value_role()
                                            .ok_or(RegionSetPortableHashRejection::Projection)?,
                                    )
                                    .ok_or(RegionSetPortableHashRejection::Projection)?;
                                let required = session
                                    .descendants
                                    .len()
                                    .checked_add(2)
                                    .ok_or(RegionSetPortableHashRejection::Capacity)?;
                                if session.descendants.capacity() < required {
                                    session.work.push(
                                        RegionSetPortableHashWork::ResidentMapCollect {
                                            frame: frame_index,
                                        },
                                    );
                                    return Ok(RegionSetPortableHashProgress::NeedCapacity {
                                        work_charged: work_charged + charged,
                                        need: RegionSetPortableHashCapacityNeed::ResidentRoots {
                                            required,
                                        },
                                    });
                                }
                                let key_index = session.descendants.len();
                                session.descendants.push(key);
                                let value_index = session.descendants.len();
                                session.descendants.push(value);
                                RegionSetPortableHashMapEntry {
                                    key: Some(RegionSetPortableHashEntryRoot::Resident(
                                        RegionSetPortableHashRoot::Descendant(key_index),
                                    )),
                                    value: Some(RegionSetPortableHashEntryRoot::Resident(
                                        RegionSetPortableHashRoot::Descendant(value_index),
                                    )),
                                }
                            };
                            frame.entries.push(entry);
                            frame.position = frame
                                .position
                                .checked_add(1)
                                .ok_or(RegionSetPortableHashRejection::Capacity)?;
                            session
                                .work
                                .push(RegionSetPortableHashWork::ResidentMapCollect {
                                    frame: frame_index,
                                });
                            work_charged += charged.max(1);
                        }
                        PreparedResidentMapSnapshotProgress::End {
                            work_charged: charged,
                        } => {
                            if frame.entries.len() != frame.pair_count {
                                return Err(RegionSetPortableHashRejection::Projection);
                            }
                            frame.workspace.clear();
                            frame.semantic_roots.clear();
                            frame.ready = true;
                            if frame.pair_count != 0 {
                                session
                                    .work
                                    .push(RegionSetPortableHashWork::ResidentMapEntries {
                                        frame: frame_index,
                                        next: 0,
                                        value_next: false,
                                    });
                            }
                            work_charged += charged.max(1);
                        }
                    }
                }
                RegionSetPortableHashWork::ResidentMapEntries {
                    frame,
                    next,
                    value_next,
                } => {
                    let entry_count = session
                        .maps
                        .get(frame)
                        .filter(|frame| frame.ready)
                        .map(|frame| frame.entries.len())
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    if next >= entry_count {
                        return Err(RegionSetPortableHashRejection::Projection);
                    }
                    let has_continuation = !value_next || next + 1 < entry_count;
                    let required = session
                        .work
                        .len()
                        .checked_add(1 + usize::from(has_continuation))
                        .ok_or(RegionSetPortableHashRejection::Capacity)?;
                    if session.work.capacity() < required {
                        session
                            .work
                            .push(RegionSetPortableHashWork::ResidentMapEntries {
                                frame,
                                next,
                                value_next,
                            });
                        return Ok(RegionSetPortableHashProgress::NeedCapacity {
                            work_charged,
                            need: RegionSetPortableHashCapacityNeed::Traversal { required },
                        });
                    }
                    let map = session
                        .maps
                        .get_mut(frame)
                        .filter(|frame| frame.ready)
                        .ok_or(RegionSetPortableHashRejection::Projection)?;
                    let root = if value_next {
                        map.entries[next]
                            .value
                            .take()
                            .ok_or(RegionSetPortableHashRejection::Projection)?
                    } else {
                        map.entries[next]
                            .key
                            .take()
                            .ok_or(RegionSetPortableHashRejection::Projection)?
                    };
                    if !value_next {
                        session
                            .work
                            .push(RegionSetPortableHashWork::ResidentMapEntries {
                                frame,
                                next,
                                value_next: true,
                            });
                    } else if next + 1 < map.entries.len() {
                        session
                            .work
                            .push(RegionSetPortableHashWork::ResidentMapEntries {
                                frame,
                                next: next + 1,
                                value_next: false,
                            });
                    }
                    session.work.push(match root {
                        RegionSetPortableHashEntryRoot::Resident(root) => {
                            RegionSetPortableHashWork::Resident(root)
                        }
                        RegionSetPortableHashEntryRoot::Persistent(root) => {
                            RegionSetPortableHashWork::Persistent(root)
                        }
                    });
                    work_charged += 1;
                }
            }
            if session.work.is_empty() {
                let hash = session
                    .hash
                    .take()
                    .ok_or(RegionSetPortableHashRejection::Terminal)?
                    .finish()
                    .map_err(RegionSetPortableHashRejection::Hash)?;
                session.terminal = true;
                return Ok(RegionSetPortableHashProgress::Ready { work_charged, hash });
            }
        }
        Ok(RegionSetPortableHashProgress::Pending { work_charged })
    }
}

/// Empty conversion buffers. This grants no root or heap authority.
#[doc(hidden)]
pub struct RegionSetPortableHashSessionStorage<D: PinCustody> {
    frames: Vec<RegionSetPortableHashMapFrameIn<D>>,
    workspaces: Vec<PreparedMapUpdateCandidateSemanticWorkspaceStorage<D>>,
}

#[doc(hidden)]
pub type RegionSetPortableHashSessionOwnerTransferStorage =
    RegionSetPortableHashSessionStorage<Detached>;
#[doc(hidden)]
pub type RegionSetPortableHashSessionOwnerRestoreStorage =
    RegionSetPortableHashSessionStorage<Seated>;

#[cfg(test)]
impl<D: PinCustody> RegionSetPortableHashSessionStorage<D> {
    pub(super) fn frames_pointer_for_test(&self) -> *const () {
        self.frames.as_ptr().cast()
    }

    pub(super) fn workspaces_for_test(
        &self,
    ) -> &[PreparedMapUpdateCandidateSemanticWorkspaceStorage<D>] {
        &self.workspaces
    }
}

impl<C: PinCustody> RegionSetPortableHashSessionIn<C> {
    fn validate_custody(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        validate_semantic_transfer_identity(owner, lease, Some(&self.identity))?;
        for frame in &self.maps {
            frame.workspace.validate_custody(owner, lease)?;
        }
        Ok(())
    }

    /// Validate, then admit empty storage for the destination side `D`.
    fn custody_storage<D: PinCustody>(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<RegionSetPortableHashSessionStorage<D>, RegionSetSemanticWorkspaceTransferRejection>
    {
        validate_semantic_transfer_identity(owner, lease, Some(&self.identity))?;
        let mut frames = Vec::new();
        let mut workspaces = Vec::new();
        frames
            .try_reserve_exact(self.maps.capacity())
            .map_err(|_| RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        workspaces
            .try_reserve_exact(self.maps.len())
            .map_err(|_| RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        for frame in &self.maps {
            workspaces.push(frame.workspace.custody_storage::<D>(owner, lease)?);
        }
        Ok(RegionSetPortableHashSessionStorage { frames, workspaces })
    }

    fn into_custody(
        self,
        storage: RegionSetPortableHashSessionStorage<C::Other>,
    ) -> RegionSetPortableHashSessionIn<C::Other> {
        let RegionSetPortableHashSessionStorage {
            mut frames,
            workspaces,
        } = storage;
        assert!(frames.is_empty());
        assert!(frames.capacity() >= self.maps.len());
        assert_eq!(workspaces.len(), self.maps.len());
        let Self {
            identity,
            source,
            descendants,
            work,
            maps,
            hash,
            started,
            terminal,
        } = self;
        for (frame, storage) in maps.into_iter().zip(workspaces) {
            frames.push(frame.into_custody(storage));
        }
        RegionSetPortableHashSessionIn {
            identity,
            source,
            descendants,
            work,
            maps: frames,
            hash,
            started,
            terminal,
        }
    }
}

impl RegionSetPortableHashSession {
    /// Admit all conversion storage before consuming any original state.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        RegionSetPortableHashSessionOwnerTransferStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Admit empty inverse buffers while the complete source remains intact.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_rollback_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        RegionSetPortableHashSessionOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Convert the unchanged source using all its preadmitted storage.
    ///
    /// # Panics
    /// Panics if the storage has incompatible shape or capacity.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: RegionSetPortableHashSessionOwnerTransferStorage,
    ) -> RegionSetPortableHashSessionTransfer {
        self.into_custody(storage)
    }
}

impl RegionSetPortableHashSessionTransfer {
    /// Admit all conversion storage before consuming any original state.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        RegionSetPortableHashSessionOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Revalidate exact custody without allocating inverse buffers.
    ///
    /// # Errors
    /// Returns lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        self.validate_custody(owner, lease)
    }

    /// Convert the unchanged source using all its preadmitted storage.
    ///
    /// # Panics
    /// Panics if the storage has incompatible shape or capacity.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: RegionSetPortableHashSessionOwnerRestoreStorage,
    ) -> RegionSetPortableHashSession {
        self.into_custody(storage)
    }
}
