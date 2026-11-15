//! Resident yielding BIF requests, root slabs and settlement.

use crate::*;

pub(crate) enum PreparedYieldingBuildTargetKind {
    TraceResult {
        generation: core::num::NonZeroU64,
        resume_ip: usize,
    },
    MatchSpecResult {
        generation: core::num::NonZeroU64,
        resume_ip: usize,
    },
    Retained {
        wrapper_generation: core::num::NonZeroU64,
        slot_index: usize,
        slot_generation: core::num::NonZeroU64,
    },
    ReturnX {
        index: usize,
    },
    ReturnY {
        physical_index: usize,
    },
}

/// Allocation-complete unpublished destination for one yielding build.
///
/// This move-only token contains only validated scalar coordinates. It owns no
/// root word or register borrow and may cross the complete RootInventory
/// transaction. The ProcessImpl that minted it is the sole type that can turn
/// it into a postcommit publication partition.
#[doc(hidden)]
pub struct PreparedYieldingBuildTarget {
    pub(crate) kind: PreparedYieldingBuildTargetKind,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// One-shot postcommit publication partition for a yielding result.
#[doc(hidden)]
#[must_use = "a committed yielding result must publish into its reserved holder"]
pub struct YieldingBuildResultPartition<'slot> {
    slot: &'slot mut ProcessWord,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Allocation-complete validation for one resident map snapshot step.
///
/// The token owns only wrapper-qualified scalar coordinates and the selected
/// entry. It may be abandoned before heap commit. Its sole production consumer is the scheduler's complete-root map
/// snapshot terminal.
#[doc(hidden)]
pub struct PreparedYieldingMapSnapshotStep {
    snapshot: dreamvm_error::YieldingMapSnapshotId,
    map: dreamvm_error::YieldingRootId,
    accumulator: dreamvm_error::YieldingRootId,
    entry: dreamvm_term::PreparedResidentMapSnapshotEntry,
    pub(crate) position: usize,
    has_more: bool,
    direction: dreamvm_error::YieldingMapSnapshotDirection,
    role: dreamvm_error::YieldingMapSnapshotRole,
    retire_snapshot_root: bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Move-only proof for a bounded scalar snapshot prefix. No semantic child
/// roles are admitted, so publication advances only the snapshot cursor.
#[doc(hidden)]
pub struct PreparedYieldingMapSnapshotBatch {
    snapshot: dreamvm_error::YieldingMapSnapshotId,
    map: dreamvm_error::YieldingRootId,
    accumulator: dreamvm_error::YieldingRootId,
    position: usize,
    batch: Option<dreamvm_term::PreparedResidentScalarSnapshotBatch>,
    planned_associations: usize,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl PreparedYieldingMapSnapshotBatch {
    #[must_use]
    pub const fn snapshot(&self) -> dreamvm_error::YieldingMapSnapshotId {
        self.snapshot
    }

    #[must_use]
    pub const fn map_root(&self) -> dreamvm_error::YieldingRootId {
        self.map
    }

    #[must_use]
    pub const fn accumulator_root(&self) -> dreamvm_error::YieldingRootId {
        self.accumulator
    }

    #[must_use]
    pub fn planned_associations(&self) -> usize {
        self.planned_associations
    }

    /// Consume the retained owner batch for installation.
    ///
    /// # Panics
    ///
    /// Panics if the batch has already been taken.
    pub fn take_owner_batch(&mut self) -> dreamvm_term::PreparedResidentScalarSnapshotBatch {
        self.batch
            .take()
            .expect("a prepared batch is consumed once")
    }
}

/// One-shot publication of a batch that never admitted semantic roots.
#[doc(hidden)]
#[must_use = "a committed snapshot batch must publish its result and cursor"]
pub struct YieldingMapSnapshotBatchResultPartition<'slot> {
    result: &'slot mut ProcessWord,
    semantics: &'slot mut PreparedMapUpdateCandidateSemanticWorkspace,
    batch: Option<dreamvm_term::PreparedResidentScalarSnapshotBatch>,
    associations: usize,
    position: &'slot mut usize,
    next_position: usize,
    published: bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl YieldingMapSnapshotBatchResultPartition<'_> {
    /// Publish the built accumulator and its exact committed cursor once.
    ///
    /// # Panics
    /// Panics if the internal cursor has already been consumed.
    pub fn publish(mut self, result: dreamvm_gc::ProcessBuiltTerm) {
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(self.result);
        self.semantics.commit_scalar_snapshot_batch(
            self.batch.take().expect("one batch cursor publishes once"),
            self.associations,
        );
        *self.position = self.next_position;
        self.published = true;
        drop(literal_area_admissions);
    }
}

impl Drop for YieldingMapSnapshotBatchResultPartition<'_> {
    fn drop(&mut self) {
        assert!(self.published, "a committed snapshot batch must publish");
    }
}

/// Move-only admission for one snapshot-owned semantic root placeholder.
#[doc(hidden)]
pub struct YieldingMapSnapshotSemanticRootAdmission {
    snapshot: dreamvm_error::YieldingMapSnapshotId,
    generation: u64,
    semantic_ordinal: usize,
    map: dreamvm_error::YieldingRootId,
    need: PreparedMapUpdateResidentSemanticRootNeed,
    fulfilled: bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Move-only admission for one yielding semantic-pair descendant root.
#[doc(hidden)]
pub struct YieldingSemanticPairRootAdmission {
    generation: u64,
    semantic_ordinal: usize,
    source_role: usize,
    identity: (
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingSemanticPurpose,
    ),
    need: PreparedMapUpdateResidentSemanticRootNeed,
    fulfilled: bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Move-only admission for both children of one yielding semantic pair.
/// Both contiguous placeholders are prepared before either child is resolved.
#[doc(hidden)]
pub struct YieldingSemanticPairRootPairAdmission {
    generation: u64,
    semantic_ordinals: [usize; 2],
    source_roles: [usize; 2],
    identity: (
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingRootId,
        dreamvm_error::YieldingSemanticPurpose,
    ),
    needs: [PreparedMapUpdateResidentSemanticRootNeed; 2],
    fulfilled: bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

/// Admission selected for one pair request, including a capacity fallback.
#[doc(hidden)]
pub enum YieldingSemanticPairRootAdmissionOutcome {
    Pair(YieldingSemanticPairRootPairAdmission),
    Single(YieldingSemanticPairRootAdmission),
}

/// Exact capacity family requested by one unchanged snapshot continuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum YieldingMapSnapshotReservation {
    Pair,
    ResidentIdentity,
    Schedule,
}

/// Exact capacity family requested by one unchanged yielding comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum YieldingSemanticPairReservation {
    Pair,
    ResidentIdentity,
    Schedule,
    /// Bounded exact-hash traversal capacity.
    Hash,
}

impl PreparedYieldingMapSnapshotStep {
    #[doc(hidden)]
    #[must_use]
    pub const fn snapshot(&self) -> dreamvm_error::YieldingMapSnapshotId {
        self.snapshot
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn map_root(&self) -> dreamvm_error::YieldingRootId {
        self.map
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn accumulator_root(&self) -> dreamvm_error::YieldingRootId {
        self.accumulator
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn entry(&self) -> dreamvm_term::PreparedResidentMapSnapshotEntry {
        self.entry
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn has_more(&self) -> bool {
        self.has_more
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn direction(&self) -> dreamvm_error::YieldingMapSnapshotDirection {
        self.direction
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn role(&self) -> dreamvm_error::YieldingMapSnapshotRole {
        self.role
    }
}

/// One-shot postcommit publication for an advanced map snapshot.
#[doc(hidden)]
#[must_use = "an advanced map snapshot must publish its result and position"]
pub struct YieldingMapSnapshotResultPartition<'slot> {
    result: &'slot mut ProcessWord,
    semantic_roots: &'slot mut Vec<ProcessWord>,
    semantics: &'slot mut PreparedMapUpdateCandidateSemanticWorkspace,
    position: &'slot mut usize,
    ready_entry: &'slot mut Option<dreamvm_term::PreparedResidentMapSnapshotEntry>,
    ready_has_more: &'slot mut Option<bool>,
    entry: dreamvm_term::PreparedResidentMapSnapshotEntry,
    old_position: usize,
    direction: dreamvm_term::RegionSetPersistentMapSnapshotDirection,
    retire_snapshot_root: bool,
    role: dreamvm_term::RegionSetPersistentMapSnapshotRole,
    next_position: usize,
    published: bool,
    _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

impl YieldingMapSnapshotResultPartition<'_> {
    fn publish_progress(&mut self) {
        if self.retire_snapshot_root {
            self.semantics.retire_published_snapshot_root(
                0,
                self.old_position,
                self.direction,
                self.role,
                self.entry,
                self.semantic_roots.len(),
            );
            self.semantic_roots
                .pop()
                .expect("a prevalidated scalar snapshot root remains at the tail");
        }
        *self.position = self.next_position;
        *self.ready_entry = None;
        *self.ready_has_more = None;
        self.published = true;
    }

    /// Atomically publish the committed result and its matching progress.
    pub fn publish(mut self, result: dreamvm_gc::ProcessBuiltTerm) {
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(self.result);
        self.publish_progress();
        drop(literal_area_admissions);
    }

    /// Publish progress after the stopped heap transaction filled the exact
    /// accumulator root through the complete inventory.
    pub fn publish_committed(mut self) {
        self.publish_progress();
    }
}

impl Drop for YieldingMapSnapshotResultPartition<'_> {
    fn drop(&mut self) {
        assert!(
            self.published,
            "a committed map snapshot cannot abandon result publication"
        );
    }
}

impl YieldingBuildResultPartition<'_> {
    /// Infallibly publish one already committed process-owned result.
    pub fn publish(self, result: dreamvm_gc::ProcessBuiltTerm) {
        let mut result = result;
        let literal_area_admissions = result.take_literal_area_admission_custody();
        result.publish_into(self.slot);
        drop(literal_area_admissions);
    }
}

#[allow(
    dead_code,
    reason = "the body is a compile-time negative capability proof"
)]
pub(crate) fn assert_yielding_build_capabilities_are_move_only_and_thread_bound() {
    struct InvalidClone;
    trait AmbiguousIfClone<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfClone<()> for T {}
    impl<T: Clone> AmbiguousIfClone<InvalidClone> for T {}
    let _ = <PreparedYieldingBuildTarget as AmbiguousIfClone<_>>::check;
    let _ = <YieldingBuildResultPartition<'static> as AmbiguousIfClone<_>>::check;
    let _ = <PreparedYieldingMapSnapshotStep as AmbiguousIfClone<_>>::check;
    let _ = <YieldingMapSnapshotResultPartition<'static> as AmbiguousIfClone<_>>::check;

    struct InvalidSend;
    trait AmbiguousIfSend<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<InvalidSend> for T {}
    let _ = <PreparedYieldingBuildTarget as AmbiguousIfSend<_>>::check;
    let _ = <YieldingBuildResultPartition<'static> as AmbiguousIfSend<_>>::check;
    let _ = <PreparedYieldingMapSnapshotStep as AmbiguousIfSend<_>>::check;
    let _ = <YieldingMapSnapshotResultPartition<'static> as AmbiguousIfSend<_>>::check;

    struct InvalidSync;
    trait AmbiguousIfSync<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    impl<T: ?Sized + Sync> AmbiguousIfSync<InvalidSync> for T {}
    let _ = <PreparedYieldingBuildTarget as AmbiguousIfSync<_>>::check;
    let _ = <YieldingBuildResultPartition<'static> as AmbiguousIfSync<_>>::check;
    let _ = <PreparedYieldingMapSnapshotStep as AmbiguousIfSync<_>>::check;
    let _ = <YieldingMapSnapshotResultPartition<'static> as AmbiguousIfSync<_>>::check;
}

pub(crate) struct ResidentYieldingMapSnapshotSlot {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) map: Option<dreamvm_error::YieldingRootId>,
    pub(crate) direction: dreamvm_error::YieldingMapSnapshotDirection,
    pub(crate) role: dreamvm_error::YieldingMapSnapshotRole,
    pub(crate) position: usize,
    pub(crate) order: dreamvm_term::PreparedResidentMapSnapshotOrder,
    pub(crate) semantic_roots: Vec<ProcessWord>,
    pub(crate) semantic_root_admission: Option<usize>,
    pub(crate) semantics: PreparedMapUpdateCandidateSemanticWorkspace,
    pub(crate) ready_entry: Option<dreamvm_term::PreparedResidentMapSnapshotEntry>,
    pub(crate) ready_has_more: Option<bool>,
    pub(crate) postcollection_source_category_ordinal: Option<usize>,
}

/// Process-owned traversal state for selected immutable map snapshots.
///
/// A slot retains only the opaque ID of the exact map root already held by the
/// root slab. Physical progress remains a fixed-size allocation-free token
/// owned by `dreamvm-term`; no Store, HAMT node, execution word, or semantic
/// comparator crosses this boundary.
pub(crate) struct ResidentYieldingMapSnapshotSlab {
    pub(crate) wrapper_generation: core::num::NonZeroU64,
    pub(crate) slots: Vec<ResidentYieldingMapSnapshotSlot>,
}

impl ResidentYieldingMapSnapshotSlab {
    pub(crate) fn validate(
        &self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
    ) -> Result<usize, dreamvm_error::YieldingResumeFailure> {
        let (wrapper_generation, index, slot_generation) = snapshot.resident_parts();
        if wrapper_generation != self.wrapper_generation {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let Some(slot) = self.slots.get(index) else {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        };
        if slot.generation != slot_generation || slot.map.is_none() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        Ok(index)
    }

    pub(crate) fn open(
        &mut self,
        map: dreamvm_error::YieldingRootId,
        direction: dreamvm_error::YieldingMapSnapshotDirection,
        role: dreamvm_error::YieldingMapSnapshotRole,
        order: dreamvm_error::YieldingMapSnapshotOrder,
    ) -> Result<dreamvm_error::YieldingMapSnapshotId, dreamvm_error::YieldingResumeFailure> {
        let order = match order {
            dreamvm_error::YieldingMapSnapshotOrder::Representation => {
                dreamvm_term::PreparedResidentMapSnapshotOrder::Representation
            }
            dreamvm_error::YieldingMapSnapshotOrder::ExactKey => {
                dreamvm_term::PreparedResidentMapSnapshotOrder::ExactKey
            }
        };
        if self.slots.iter().any(|slot| slot.map == Some(map)) {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        if let Some((index, generation)) =
            self.slots.iter().enumerate().find_map(|(index, slot)| {
                slot.map
                    .is_none()
                    .then(|| slot.generation.get().checked_add(1))
                    .flatten()
                    .and_then(core::num::NonZeroU64::new)
                    .map(|generation| (index, generation))
            })
        {
            let slot = &mut self.slots[index];
            slot.generation = generation;
            slot.map = Some(map);
            slot.direction = direction;
            slot.role = role;
            slot.position = 0;
            slot.order = order;
            slot.semantic_roots.clear();
            slot.semantic_root_admission = None;
            slot.semantics.clear();
            slot.ready_entry = None;
            slot.ready_has_more = None;
            slot.postcollection_source_category_ordinal = None;
            return Ok(dreamvm_error::YieldingMapSnapshotId::from_resident_parts(
                self.wrapper_generation,
                index,
                generation,
            ));
        }
        self.slots
            .try_reserve(1)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        let index = self.slots.len();
        let generation = core::num::NonZeroU64::MIN;
        self.slots.push(ResidentYieldingMapSnapshotSlot {
            generation,
            map: Some(map),
            direction,
            role,
            position: 0,
            order,
            semantic_roots: Vec::new(),
            semantic_root_admission: None,
            semantics: PreparedMapUpdateCandidateSemanticWorkspace::new(),
            ready_entry: None,
            ready_has_more: None,
            postcollection_source_category_ordinal: None,
        });
        Ok(dreamvm_error::YieldingMapSnapshotId::from_resident_parts(
            self.wrapper_generation,
            index,
            generation,
        ))
    }

    pub(crate) fn retire(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        let index = self.validate(snapshot)?;
        let slot = &mut self.slots[index];
        if slot.semantic_root_admission.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        slot.semantic_roots.clear();
        slot.semantics.clear();
        slot.position = 0;
        slot.ready_entry = None;
        slot.ready_has_more = None;
        slot.postcollection_source_category_ordinal = None;
        slot.map
            .take()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)
    }
}

/// Ordinary lexical BIF identity and original arguments retained for an exact
/// synthetic exception frame after one or more yielding slices.
pub(crate) struct ResidentYieldingBifOrigin {
    pub(crate) bif: BifRef,
    pub(crate) site: ResidentStatelessBifSite,
    pub(crate) trap_arity: Option<u32>,
    pub(crate) trapped: bool,
    pub(crate) arguments: Box<[dreamvm_error::YieldingRootId]>,
}

/// Mutually exclusive purpose of the same yielding holder during host work.
pub(crate) enum ResidentYieldingParkedPurpose {
    DisplayString {
        prepared_true: dreamvm_error::YieldingRootId,
        target: PreparedYieldingBuildTarget,
    },
    RegexWaiting,
    RegexReady,
    TraceAdmissionWaiting,
    TraceAdmissionReady,
}

pub(crate) struct ResidentYieldingTraceChange {
    pub(crate) target: PreparedYieldingBuildTarget,
    pub(crate) returned: dreamvm_error::YieldingRootId,
    pub(crate) unchanged: Option<dreamvm_error::YieldingRootId>,
    pub(crate) continuation: ResidentYieldingTraceChangePurpose,
}

pub(crate) enum ResidentYieldingTraceChangePurpose {
    Target(dreamvm_process::SelectedTraceChangeContinuation),
    ProcessDomain {
        reservation: Option<dreamvm_resources::trace_lifecycle::TraceLifecycleReservation>,
        exclusive: Option<dreamvm_resources::trace_lifecycle::TraceLifecycleExclusive>,
        // Controls precede source retirement on every cancellation path.
        operation: Option<Arc<dreamvm_resources::trace_lifecycle::TraceLifecycleProcessOperation>>,
        include_ports: bool,
        completed: Option<usize>,
        failed: bool,
    },
}

impl ResidentYieldingTraceChangePurpose {
    pub(crate) fn take_unsubmitted_source(
        &mut self,
    ) -> Option<dreamvm_process::SelectedTraceChangeRequest> {
        match self {
            Self::Target(continuation) => continuation.take_unsubmitted_source(),
            Self::ProcessDomain { .. } => None,
        }
    }
}

/// Canonical process-resident owner of one selected yielding continuation and
/// every value it retains across slices.
pub(crate) struct ResidentYieldingBifInner {
    pub(crate) encode_fence: Option<dreamvm_gc::ProcessHeapEncodeFence>,
    pub(crate) continuation: Option<Box<dyn dreamvm_error::YieldingBifContinuation>>,
    pub(crate) roots: ResidentYieldingRootSlab,
    pub(crate) origin: Option<ResidentYieldingBifOrigin>,
    pub(crate) trace_origin: Option<(core::num::NonZeroU64, usize)>,
    pub(crate) match_spec_origin: Option<(core::num::NonZeroU64, usize)>,
    pub(crate) match_spec_diagnostic_origin: Option<(core::num::NonZeroU64, usize, usize)>,
    pub(crate) map_snapshots: ResidentYieldingMapSnapshotSlab,
    pub(crate) semantic_pair: ResidentYieldingSemanticPair,
    pub(crate) portable_hash: ResidentYieldingPortableHash,
    pub(crate) trace_change: Option<ResidentYieldingTraceChange>,
    pub(crate) trace_admission: Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
    pub(crate) trace_admission_retry: Option<dreamvm_code_server::CodePermissionRetry>,
    // Scalar publication coordinates; all values remain in the same root slab.
    pub(crate) parked_purpose: Option<ResidentYieldingParkedPurpose>,
    pub(crate) _thread_bound: core::marker::PhantomData<std::rc::Rc<()>>,
}

crate::resident_owner_transfer::cold_custody_box! {
    pub(crate) struct ResidentYieldingBif(pub(crate) ResidentYieldingBifInner);
}

impl ResidentYieldingBifInner {
    /// Refuse a root that open map-snapshot or semantic-pair work still names.
    ///
    /// Collection resolves those roots by id, so releasing or consuming one
    /// before its owner retires would leave the next root visit with a vacant
    /// slot. Retirement of the owning snapshot releases its root itself.
    pub(crate) fn ensure_root_unpinned(
        &self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let pinned = self
            .map_snapshots
            .slots
            .iter()
            .any(|snapshot| snapshot.map == Some(root))
            || self
                .semantic_pair
                .identity
                .is_some_and(|(left, right, _)| left == root || right == root);
        if pinned {
            Err(dreamvm_error::YieldingResumeFailure::InvalidRoot)
        } else {
            Ok(())
        }
    }
}

impl ResidentYieldingBif {
    // The caller owns an unchanged seed through every pre-bind refusal or
    // declaration panic. Only bind consumes it, after both root cohorts exist.
    pub(crate) fn prepare_retaining_start(
        wrapper_generation: core::num::NonZeroU64,
        retained: &mut Option<dreamvm_error::YieldingBifStart>,
        arguments: &[ProcessWord],
        origin_bif: Option<(BifRef, ResidentStatelessBifSite)>,
        nil: ProcessWord,
    ) -> Result<Self, dreamvm_error::YieldingResumeFailure> {
        let mut wrapper_storage = Vec::new();
        wrapper_storage
            .try_reserve_exact(1)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        if wrapper_storage.capacity() != 1 {
            return Err(dreamvm_error::YieldingResumeFailure::Allocation);
        }
        let start = retained
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let trap_arity = start.trap_arity();
        let (roots, ids, origin_arguments) = ResidentYieldingRootSlab::prepare(
            wrapper_generation,
            start,
            arguments,
            origin_bif.is_some(),
            nil,
        )?;
        let (map_snapshots, map_snapshot_ids) =
            ResidentYieldingMapSnapshotSlab::prepare(wrapper_generation, start, &roots, &ids)?;
        let continuation = retained
            .take()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .bind(&ids, &map_snapshot_ids)?;
        wrapper_storage.push(ResidentYieldingBifInner {
            encode_fence: None,
            continuation: Some(continuation),
            roots,
            origin: origin_bif.map(|(bif, site)| ResidentYieldingBifOrigin {
                bif,
                site,
                trap_arity,
                trapped: false,
                arguments: origin_arguments,
            }),
            map_snapshots,
            semantic_pair: ResidentYieldingSemanticPair::new(),
            portable_hash: ResidentYieldingPortableHash::new(),
            trace_change: None,
            trace_admission: None,
            trace_admission_retry: None,
            trace_origin: None,
            match_spec_origin: None,
            match_spec_diagnostic_origin: None,
            parked_purpose: None,
            _thread_bound: core::marker::PhantomData,
        });
        Ok(Self(
            wrapper_storage
                .into_boxed_slice()
                .try_into()
                .unwrap_or_else(|_| unreachable!("exact singleton yielding box")),
        ))
    }

    pub(crate) fn root_count(&self) -> usize {
        self.map_snapshots
            .slots
            .iter()
            .filter(|slot| slot.map.is_some())
            .try_fold(self.roots.root_count(), |total, slot| {
                total.checked_add(slot.semantic_roots.len())
            })
            .and_then(|total| total.checked_add(self.semantic_pair.semantic_roots.len()))
            .and_then(|total| {
                total.checked_add(
                    self.portable_hash
                        .session
                        .as_ref()
                        .map_or(0, dreamvm_term::RegionSetPortableHashSession::root_count),
                )
            })
            .expect("yielding root count fits usize")
    }

    pub(crate) fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ProcessWord),
        mut retain_snapshot: impl FnMut(
            u64,
            usize,
            usize,
            usize,
            &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
        ),
        retain_semantic_pair: impl FnOnce(
            u64,
            usize,
            usize,
            usize,
            usize,
            &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
        ),
    ) {
        let this = &mut **self;
        for snapshot in &mut this.map_snapshots.slots {
            snapshot.postcollection_source_category_ordinal = snapshot.map.map(|map| {
                this.roots
                    .category_ordinal(map)
                    .expect("active yielding snapshot retains its exact map root")
            });
        }
        if let Some((left, right, purpose)) = this.semantic_pair.identity {
            if purpose == dreamvm_error::YieldingSemanticPurpose::FlatMapMerge {
                let maps = [
                    this.roots.word(left).expect("merge retains its left map"),
                    this.roots.word(right).expect("merge retains its right map"),
                ];
                this.semantic_pair
                    .semantics
                    .validate_flat_map_merge_sources(maps, &this.semantic_pair.semantic_roots)
                    .expect("merge sources match their original rooted operation");
            }
            this.semantic_pair.postcollection_left_category_ordinal = Some(
                this.roots
                    .category_ordinal(left)
                    .expect("active yielding semantic pair retains its left root"),
            );
            this.semantic_pair.postcollection_right_category_ordinal = Some(
                this.roots
                    .category_ordinal(right)
                    .expect("active yielding semantic pair retains its right root"),
            );
        }
        let wrapper_generation = this.roots.wrapper_generation().get();
        let base_root_count = this.roots.root_count();
        this.roots.visit_roots_mut(&mut visit);
        let mut preceding_semantic_roots = 0_usize;
        for snapshot in &mut this.map_snapshots.slots {
            let Some(_map) = snapshot.map else {
                assert!(
                    snapshot.postcollection_source_category_ordinal.is_none(),
                    "retired yielding snapshot cannot retain a source category ordinal"
                );
                continue;
            };
            let source_category_ordinal = snapshot
                .postcollection_source_category_ordinal
                .expect("active yielding snapshot has a category-filtered source ordinal");
            let semantic_category_start = base_root_count
                .checked_add(preceding_semantic_roots)
                .expect("yielding snapshot semantic category start fits usize");
            let semantic_roots_len = snapshot.semantic_roots.len();
            for root in &mut snapshot.semantic_roots {
                visit(root);
            }
            retain_snapshot(
                snapshot.generation.get(),
                source_category_ordinal,
                semantic_category_start,
                semantic_roots_len,
                &mut snapshot.semantics,
            );
            preceding_semantic_roots = preceding_semantic_roots
                .checked_add(semantic_roots_len)
                .expect("yielding snapshot semantic root count fits usize");
        }
        if this.semantic_pair.identity.is_some() {
            let left_category_ordinal = this
                .semantic_pair
                .postcollection_left_category_ordinal
                .expect("active yielding semantic pair retains its left category ordinal");
            let right_category_ordinal = this
                .semantic_pair
                .postcollection_right_category_ordinal
                .expect("active yielding semantic pair retains its right category ordinal");
            let semantic_category_start = base_root_count
                .checked_add(preceding_semantic_roots)
                .expect("yielding pair semantic category start fits usize");
            let semantic_roots_len = this.semantic_pair.semantic_roots.len();
            for root in &mut this.semantic_pair.semantic_roots {
                visit(root);
            }
            retain_semantic_pair(
                wrapper_generation,
                left_category_ordinal,
                right_category_ordinal,
                semantic_category_start,
                semantic_roots_len,
                &mut this.semantic_pair.semantics,
            );
        } else {
            assert!(this.semantic_pair.semantic_roots.is_empty());
            assert!(this.semantic_pair.semantic_root_admission.is_none());
            assert!(this.semantic_pair.semantics.is_clear());
            assert!(
                this.semantic_pair
                    .postcollection_left_category_ordinal
                    .is_none()
            );
            assert!(
                this.semantic_pair
                    .postcollection_right_category_ordinal
                    .is_none()
            );
        }
        if let Some(session) = this.portable_hash.session.as_mut() {
            session.visit_roots_mut(visit);
        } else {
            assert!(this.portable_hash.identity.is_none());
        }
    }

    fn take_continuation(
        &mut self,
    ) -> Result<Box<dyn dreamvm_error::YieldingBifContinuation>, dreamvm_error::YieldingResumeFailure>
    {
        self.continuation
            .take()
            .ok_or(dreamvm_error::YieldingResumeFailure::AlreadyTerminal)
    }

    fn restore_continuation(
        &mut self,
        continuation: Box<dyn dreamvm_error::YieldingBifContinuation>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.continuation.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::AlreadyTerminal);
        }
        self.continuation = Some(continuation);
        Ok(())
    }
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    /// Transfer the completed regex invocation into ordinary call custody.
    ///
    /// The stateless holder roots every helper argument before this yielding
    /// body retires. Its closed purpose preserves the already-established CP
    /// while ordinary export preflight is pending, freeing this single slab
    /// for any yielding expression in that trace preflight.
    #[doc(hidden)]
    pub fn prepare_resident_yielding_beam_tail_call(
        &mut self,
        request: dreamvm_error::YieldingBeamTailCall,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let dreamvm_error::YieldingBeamTailCall::RegexGlobal { arguments } = request;
        let wrapper = self.yielding_bif.as_ref().ok_or(Failure::InvalidRoot)?;
        let origin = wrapper.origin.as_ref().ok_or(Failure::BackendInvariant)?;
        if wrapper.parked_purpose.is_some()
            || wrapper.trace_origin.is_some()
            || wrapper.match_spec_origin.is_some()
            || wrapper.match_spec_diagnostic_origin.is_some()
            || self.dispatch_module.is_none()
            || self.yielding_bif_dst != Register::X(0)
            || self.yielding_bif_fail != Label::NO_FAIL
            || !matches!(
                origin.site,
                ResidentStatelessBifSite::CallExt
                    | ResidentStatelessBifSite::CallExtOnly
                    | ResidentStatelessBifSite::TailApply
                    | ResidentStatelessBifSite::NifStartBifIntercept
            )
            || !self
                .bif_table
                .as_deref()
                .is_some_and(|table| table.is_selected_regex_run(origin.bif))
        {
            return Err(Failure::BackendInvariant);
        }
        let words = [
            wrapper.roots.word(arguments[0])?,
            wrapper.roots.word(arguments[1])?,
            wrapper.roots.word(arguments[2])?,
        ];
        if self.x_regs.len() < 3 {
            self.x_regs
                .try_reserve(3 - self.x_regs.len())
                .map_err(|_| Failure::Allocation)?;
            self.x_regs.resize(3, self.nil_word);
        }
        self.x_regs[..3].copy_from_slice(&words);
        let owner = self
            .dispatch_module
            .as_ref()
            .expect("validated native caller")
            .dispatch_borrow();
        self.prepare_resident_regex_global_trap(owner)
            .map_err(|error| match error {
                InterpError::StatelessBifDispatchFailed(
                    ResidentStatelessBifFailure::HolderAllocation
                    | ResidentStatelessBifFailure::DestinationReservation,
                ) => Failure::Allocation,
                InterpError::StatelessBifDispatchFailed(
                    ResidentStatelessBifFailure::RootInventory,
                ) => Failure::RootInventory,
                InterpError::StatelessBifDispatchFailed(
                    ResidentStatelessBifFailure::GenerationExhausted,
                ) => Failure::GenerationExhausted,
                _ => Failure::BackendInvariant,
            })
    }

    /// Admit one selected yielding continuation from the exact live X-argument
    /// prefix.
    ///
    /// Root slab growth, seed validation, and continuation binding all finish
    /// before either the process holder or its nonwrapping wrapper generation
    /// advances. Rejection therefore leaves registers, the prior holder, and
    /// generation state unchanged.
    pub(crate) fn install_yielding_bif_from_x_prefix(
        &mut self,
        start: dreamvm_error::YieldingBifStart,
        argument_count: usize,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let Self {
            x_regs,
            yielding_bif,
            next_yielding_bif_generation,
            nil_word,
            ..
        } = self;
        if argument_count > x_regs.len() || yielding_bif.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let wrapper_generation = next_yielding_bif_generation
            .ok_or(dreamvm_error::YieldingResumeFailure::GenerationExhausted)?;
        let candidate = ResidentYieldingBif::prepare(
            wrapper_generation,
            start,
            &x_regs[..argument_count],
            None,
            *nil_word,
        )?;
        *next_yielding_bif_generation = wrapper_generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        *yielding_bif = Some(candidate);
        Ok(())
    }

    pub(crate) fn install_yielding_bif_from_arguments(
        &mut self,
        start: &mut Option<dreamvm_error::YieldingBifStart>,
        arguments: &[ProcessWord],
        origin_bif: Option<(BifRef, ResidentStatelessBifSite)>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.yielding_bif.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let wrapper_generation = self
            .next_yielding_bif_generation
            .ok_or(dreamvm_error::YieldingResumeFailure::GenerationExhausted)?;
        let candidate = ResidentYieldingBif::prepare_retaining_start(
            wrapper_generation,
            start,
            arguments,
            origin_bif,
            self.nil_word,
        )?;
        self.next_yielding_bif_generation = wrapper_generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.yielding_bif = Some(candidate);
        Ok(())
    }

    /// Whether a selected yielding wrapper is resident on this interpreter.
    #[doc(hidden)]
    #[must_use]
    pub fn has_resident_yielding_bif(&self) -> bool {
        self.yielding_bif.is_some()
    }

    /// Rejoin the original encode holder to its actual process heap.
    #[doc(hidden)]
    pub fn validate_resident_encode_fence(
        &self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let holder = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::AlreadyTerminal)?;
        match holder.encode_fence.as_ref() {
            Some(claim) => scope
                .validate_encode_fence(lease, holder.roots.wrapper_generation(), claim)
                .map_err(|_| dreamvm_error::YieldingResumeFailure::BackendInvariant),
            None if scope.is_encode_fenced() => {
                Err(dreamvm_error::YieldingResumeFailure::BackendInvariant)
            }
            None => Ok(()),
        }
    }

    /// Run one raw encode slice under the original argument and heap loan.
    #[doc(hidden)]
    pub fn with_resident_etf_encode_reader(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        source: dreamvm_error::YieldingRootId,
        visit: &mut dreamvm_error::YieldingEtfEncodeReader<'_>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        self.validate_resident_encode_fence(scope, lease)?;
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::AlreadyTerminal)?
            .roots
            .word(source)?;
        let remaining = u32::try_from(self.fcalls.max(0)).unwrap_or(u32::MAX);
        let holder = self
            .yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::AlreadyTerminal)?;
        let retained = scope.with_term_read_loan(|reader| {
            visit(reader, word, remaining, &mut |words, ids| {
                holder.roots.insert_output_batch(words, ids)
            })
        })?;
        if retained {
            self.arm_resident_encode_fence(scope, lease)
        } else {
            self.release_resident_encode_fence(scope, lease)
        }
    }

    /// Revoke raw coordinates under the original joined owners, then retain
    /// the same body for destruction after the scheduler lease ends.
    #[doc(hidden)]
    pub fn retire_resident_yielding_body(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        mut body: Box<dyn dreamvm_error::YieldingBifContinuation>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        body.clear_etf_encode_traversal();
        let released = self.release_resident_encode_fence(scope, lease);
        let mut retirement = super::nif_init::ResidentTraceRetirement::empty();
        retirement.yielding_continuation = Some(body);
        self.retain_resident_code_mutation_retirement(
            ResidentCodeMutationRetirement::TraceCleanup(retirement),
        );
        released
    }

    /// Withdraw the original resumable body during selected owner exit.
    #[doc(hidden)]
    pub fn cancel_resident_yielding_body(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let body = self
            .yielding_bif
            .as_mut()
            .and_then(|holder| holder.continuation.take());
        if let Some(body) = body {
            self.retire_resident_yielding_body(scope, lease, body)?;
        } else if scope.is_encode_fenced()
            || self
                .yielding_bif
                .as_ref()
                .is_some_and(|holder| holder.encode_fence.is_some())
        {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        }
        Ok(())
    }

    /// Arm the original holder only when its codec retains raw traversal.
    #[doc(hidden)]
    pub fn arm_resident_encode_fence(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        self.validate_resident_encode_fence(scope, lease)?;
        let holder = self
            .yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::AlreadyTerminal)?;
        if holder.encode_fence.is_none() {
            holder.encode_fence = Some(
                scope
                    .arm_encode_fence(lease, holder.roots.wrapper_generation())
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::BackendInvariant)?,
            );
        }
        Ok(())
    }

    /// Release after raw traversal and its lexical reads have retired.
    #[doc(hidden)]
    pub fn release_resident_encode_fence(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        self.validate_resident_encode_fence(scope, lease)?;
        let holder = self
            .yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::AlreadyTerminal)?;
        if let Some(claim) = holder.encode_fence.as_ref() {
            scope
                .release_encode_fence(lease, holder.roots.wrapper_generation(), claim)
                .map_err(|_| dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
            holder.encode_fence = None;
        }
        Ok(())
    }

    /// Move the continuation body out for one bounded resume while retaining
    /// its canonical root slab in the complete resident inventory.
    #[doc(hidden)]
    pub fn take_resident_yielding_continuation(
        &mut self,
    ) -> Result<Box<dyn dreamvm_error::YieldingBifContinuation>, dreamvm_error::YieldingResumeFailure>
    {
        self.yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::AlreadyTerminal)?
            .take_continuation()
    }

    /// Restore one continuation after the original `Yielded`/active result.
    /// Publish its trap observation only after the exact restore succeeds.
    #[doc(hidden)]
    pub fn restore_resident_yielding_continuation(
        &mut self,
        continuation: Box<dyn dreamvm_error::YieldingBifContinuation>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let holder = self
            .yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::AlreadyTerminal)?;
        holder.restore_continuation(continuation)?;
        if let Some(origin) = holder.origin.as_mut() {
            origin.trapped = true;
        }
        Ok(())
    }

    /// Borrow this exact yielding owner's source-free trace transaction.
    #[doc(hidden)]
    pub fn resident_yielding_trace_admission(
        &self,
    ) -> Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>> {
        self.yielding_bif.as_ref()?.trace_admission.clone()
    }

    /// Replace only this wrapper's callback cohort, retaining the same permission.
    /// The displaced reference must be retired by the scheduler outside guards.
    #[doc(hidden)]
    pub fn replace_resident_yielding_trace_admission(
        &mut self,
        admission: Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>,
    ) -> Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>> {
        self.yielding_bif
            .as_mut()
            .expect("trace admission retains its wrapper")
            .trace_admission
            .replace(admission)
    }

    /// Retain the exact blocking permission's wakeable retry with this wrapper.
    #[doc(hidden)]
    pub fn retain_resident_yielding_trace_admission_retry(
        &mut self,
        retry: dreamvm_code_server::CodePermissionRetry,
    ) {
        let slot = &mut self
            .yielding_bif
            .as_mut()
            .expect("trace retry retains its wrapper")
            .trace_admission_retry;
        assert!(slot.is_none(), "one trace admission retry is outstanding");
        *slot = Some(retry);
    }

    /// Transfer the exact retry into the owner-bound parked future.
    #[doc(hidden)]
    pub fn take_resident_yielding_trace_admission_retry(
        &mut self,
    ) -> Option<dreamvm_code_server::CodePermissionRetry> {
        self.yielding_bif.as_mut()?.trace_admission_retry.take()
    }

    /// Retire the complete selected yielding wrapper after its return or
    /// exception has published.
    #[doc(hidden)]
    pub fn finish_resident_yielding_bif(&mut self) {
        let mut wrapper = self
            .yielding_bif
            .take()
            .expect("a yielding terminal retires one resident wrapper");
        assert!(
            wrapper.encode_fence.is_none(),
            "raw encode state retires before its holder"
        );
        if let Some(source) = wrapper
            .trace_change
            .as_mut()
            .and_then(|holder| holder.continuation.take_unsubmitted_source())
        {
            self.retain_unsubmitted_trace_source(source);
        }
        if let Some(change) = wrapper.trace_change.take() {
            self.retain_trace_process_domain_source(change.continuation);
        }
        if let Some(admission) = wrapper.trace_admission.take() {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::TraceAdmission(admission),
            );
        }
        assert!(
            wrapper.continuation.is_none(),
            "a yielding terminal cannot retire an unconsumed continuation"
        );
    }

    /// Classify and advance one retained list cursor under the exact heap.
    #[doc(hidden)]
    pub fn pop_resident_yielding_list_root(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingListCell, dreamvm_error::YieldingResumeFailure> {
        self.yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .pop_list_root(scope, source)
    }

    /// Drain consecutive byte cons cells from a retained list root into `buf`.
    #[doc(hidden)]
    pub fn drain_resident_yielding_byte_list_prefix(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        list_root: dreamvm_error::YieldingRootId,
        buf: &mut [u8],
    ) -> Result<usize, dreamvm_error::YieldingResumeFailure> {
        self.yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .drain_byte_list_prefix(scope, list_root, buf)
    }

    /// Return the arity of one retained tuple under the exact heap.
    #[doc(hidden)]
    pub fn resident_yielding_tuple_arity(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        tuple: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .tuple_arity(scope, tuple)
    }

    /// Return the byte length of one retained whole-byte binary view.
    #[doc(hidden)]
    pub fn resident_yielding_binary_len(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .binary_len(scope, root)
    }

    /// Retain immutable aligned bytes without keeping a process-heap loan.
    /// # Errors
    /// Rejects invalid root identity or malformed binary storage.
    #[doc(hidden)]
    pub fn retain_resident_yielding_binary_input(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
        maximum_bytes: usize,
    ) -> Result<Option<dreamvm_term::RegionSetBinaryInput>, dreamvm_error::YieldingResumeFailure>
    {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.retain_binary_input(maximum_bytes))
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Prepend one fitting binary-part cohort without a moving root build.
    ///
    /// Source words remain private to the original retained root owner. A
    /// capacity miss or unsupported backing drops the complete unpublished
    /// suffix before the scheduler selects its existing plan fallback.
    /// # Errors
    /// Rejects invalid retained roots or an inconsistent destination owner.
    #[doc(hidden)]
    pub fn try_prepend_resident_yielding_binary_parts(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        subject: dreamvm_error::YieldingRootId,
        parts: dreamvm_error::YieldingRootId,
        ranges: &[(u64, u64)],
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_term::{RegionSetTermBuildRejection as Rejected, YoungAllocError};
        let target = self.prepare_resident_yielding_build_target(
            dreamvm_error::YieldingBuildTarget::Retained(parts),
        )?;
        let (subject_word, parts_word) = {
            let roots = &self
                .yielding_bif
                .as_ref()
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
                .roots;
            (roots.word(subject)?, roots.word(parts)?)
        };
        let built = scope.with_young_built_term(ranges.len().saturating_mul(2), 0, |cursor| {
            let mut list = parts_word;
            for &(start, len) in ranges {
                let start = usize::try_from(start).map_err(|_| Rejected::InvalidBuiltTerm)?;
                let len = usize::try_from(len).map_err(|_| Rejected::InvalidBuiltTerm)?;
                let head = cursor.alloc_sub_binary(subject_word, start, len)?;
                list = cursor.alloc_cons(head, list)?;
            }
            Ok::<_, YoungAllocError>(list)
        });
        match built {
            Ok(Some(built)) => {
                self.resident_yielding_build_result_partition(target)
                    .publish(built);
                Ok(true)
            }
            Ok(None) | Err(Rejected::InvalidBuiltTerm) => Ok(false),
            Err(Rejected::Allocation) => Err(dreamvm_error::YieldingResumeFailure::Allocation),
            Err(_) => Err(dreamvm_error::YieldingResumeFailure::Build),
        }
    }

    /// Prepend `{pos, len}` 2-tuple pairs in reverse order onto `matches` directly
    /// in the young heap when capacity fits, returning `Ok(false)` on capacity miss.
    #[doc(hidden)]
    pub fn try_prepend_resident_yielding_match_pairs(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        matches: dreamvm_error::YieldingRootId,
        pairs: &[(u64, u64)],
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_term::{RegionSetTermBuildRejection as Rejected, YoungAllocError};
        let Some(needed_words) = pairs.len().checked_mul(5) else {
            return Ok(false);
        };
        let target = self.prepare_resident_yielding_build_target(
            dreamvm_error::YieldingBuildTarget::Retained(matches),
        )?;
        let matches_word = {
            self.yielding_bif
                .as_ref()
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
                .roots
                .word(matches)?
        };
        let built = scope.with_young_built_term(needed_words, 0, |cursor| {
            let mut list = matches_word;
            for &(pos, len) in pairs.iter().rev() {
                let pos_word = cursor.small(pos as i64)?;
                let len_word = cursor.small(len as i64)?;
                let pair = cursor.alloc_tuple_from_slice(&[pos_word, len_word])?;
                list = cursor.alloc_cons(pair, list)?;
            }
            Ok::<_, YoungAllocError>(list)
        });
        match built {
            Ok(Some(built)) => {
                self.resident_yielding_build_result_partition(target)
                    .publish(built);
                Ok(true)
            }
            Ok(None) | Err(Rejected::InvalidBuiltTerm) => Ok(false),
            Err(Rejected::Allocation) => Err(dreamvm_error::YieldingResumeFailure::Allocation),
            Err(_) => Err(dreamvm_error::YieldingResumeFailure::Build),
        }
    }

    /// Reproject a retained binary root into one exact source-relative part.
    ///
    /// The source keeps its typed backing lease until the scheduler's complete
    /// root build has installed the piece. Match-context cursors remain part
    /// of the view, so byte offsets start at the current cursor rather than
    /// at the underlying binary's first bit.
    #[doc(hidden)]
    pub fn resident_yielding_binary_part_source(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        subject: dreamvm_error::YieldingRootId,
        byte_start: u64,
        byte_len: u64,
    ) -> Result<
        Option<(
            dreamvm_term::PreparedResidentBinaryMatchSource,
            dreamvm_term::PreparedResidentBinaryMatchValue,
        )>,
        dreamvm_error::YieldingResumeFailure,
    > {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(subject)?;
        scope
            .with_term_ref(
                word,
                |term| -> Result<_, dreamvm_term::RegionSetTermProjectionRejection> {
                    let Some(source) = term.prepare_binary_match_source()? else {
                        return Ok(None);
                    };
                    if !source.bits_remaining().is_multiple_of(8) {
                        return Ok(None);
                    }
                    let Some(start_offset) = byte_start.checked_mul(8) else {
                        return Ok(None);
                    };
                    let Some(bit_len) = byte_len.checked_mul(8) else {
                        return Ok(None);
                    };
                    let Some(bit_start) = source.bit_position().checked_add(start_offset) else {
                        return Ok(None);
                    };
                    if bit_start
                        .checked_add(bit_len)
                        .is_none_or(|end| end > source.bit_end())
                    {
                        return Ok(None);
                    }
                    Ok(Some((
                        source,
                        dreamvm_term::PreparedResidentBinaryMatchValue::Binary {
                            bit_start,
                            bit_len,
                        },
                    )))
                },
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Copy one exact retained binary window into bounded host scratch.
    #[doc(hidden)]
    pub fn copy_resident_yielding_binary_window(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.copy_binary_window(start, destination))
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Lend one exact retained binary window to an object-safe visitor.
    #[doc(hidden)]
    pub fn visit_resident_yielding_binary_window(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        len: usize,
        visitor: &mut dyn dreamvm_error::YieldingBinaryWindowVisitor,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| {
                term.with_binary_window(start, len, |bytes| visitor.visit(bytes))
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|failure| match failure {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })
            .map(|window| window.is_some())
    }

    /// Lend two exact retained binary windows to one object-safe visitor.
    // Each source retains its own root and window offset under the same scope.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn visit_resident_yielding_binary_window_pair(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        left: dreamvm_error::YieldingRootId,
        left_start: usize,
        right: dreamvm_error::YieldingRootId,
        right_start: usize,
        len: usize,
        visitor: &mut dyn dreamvm_error::YieldingBinaryWindowPairVisitor,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let roots = &self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots;
        let left = roots.word(left)?;
        let right = roots.word(right)?;
        scope
            .with_term_ref_pair(left, right, |left, right| {
                left.with_binary_window(left_start, len, |left_bytes| {
                    right.with_binary_window(right_start, len, |right_bytes| {
                        visitor.visit(left_bytes, right_bytes);
                    })
                })
                .and_then(|window| match window {
                    Some(right_window) => right_window,
                    None => Ok(None),
                })
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
            .map(|window| window.is_some())
    }

    /// Project one retained small integer into host scalar state.
    #[doc(hidden)]
    pub fn resident_yielding_small_integer(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<i64>, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.as_small())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Project one retained integer or float into host-owned scalar state.
    #[doc(hidden)]
    pub fn resident_yielding_number(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_term::RegionSetNumber>, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.as_number())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Classify a retained integer without cloning its resident bigint.
    #[doc(hidden)]
    pub fn resident_yielding_integer_sign_magnitude(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_term::RegionSetIntegerSignMagnitude, dreamvm_error::YieldingResumeFailure>
    {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.integer_sign_magnitude())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Copy one bounded integer magnitude window from a retained root.
    #[doc(hidden)]
    pub fn resident_yielding_integer_limb_window(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        destination: &mut [u64],
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| {
                term.copy_integer_limb_window(start, destination)
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Project one retained yielding root as a canonical atom identity.
    #[doc(hidden)]
    pub fn resident_yielding_atom_identity(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<erly_symbols::Atom>, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.as_atom())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Project the exact lexical family of one retained yielding root.
    #[doc(hidden)]
    pub fn resident_yielding_etf_term_class(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_term::LexicalTermClass, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.class())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Project one retained socket message address under its exact root ID.
    #[doc(hidden)]
    pub fn resident_yielding_socket_message_address(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketAddress>,
        dreamvm_error::YieldingResumeFailure,
    > {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.socket_message_address())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|rejection| match rejection {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })
    }

    /// Project a bounded I/O-vector prefix from one retained socket message.
    #[doc(hidden)]
    pub fn resident_yielding_socket_message_iov_prefix(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
        max_cells: usize,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketIovPrefix>,
        dreamvm_error::YieldingResumeFailure,
    > {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.socket_message_iov_prefix(max_cells))
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|rejection| match rejection {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })
    }

    /// Project one retained socket message control list under its root ID.
    #[doc(hidden)]
    pub fn resident_yielding_socket_message_controls(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<Vec<dreamvm_term::LexicalSocketControlMessage>>,
        dreamvm_error::YieldingResumeFailure,
    > {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.socket_message_controls())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|rejection| match rejection {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })
    }

    /// Project canonical ETF identity without exposing its resident slot.
    #[doc(hidden)]
    pub fn resident_yielding_etf_identity(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_error::YieldingEtfIdentity>, dreamvm_error::YieldingResumeFailure>
    {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(
                word,
                |term| -> Result<
                    Option<dreamvm_error::YieldingEtfIdentity>,
                    dreamvm_term::RegionSetTermProjectionRejection,
                > {
                    if let Some(reference) = term.with_ordinary_ref(Clone::clone)? {
                        return Ok(Some(dreamvm_error::YieldingEtfIdentity::Reference(
                            reference,
                        )));
                    }
                    if let Some((reference, payload)) = term
                        .with_magic_ref(|reference, payload| (reference.clone(), payload.clone()))?
                    {
                        return Ok(Some(dreamvm_error::YieldingEtfIdentity::MagicReference {
                            reference,
                            payload,
                        }));
                    }
                    if let Some(port) = term.as_port()? {
                        return Ok(Some(dreamvm_error::YieldingEtfIdentity::Port(port)));
                    }
                    if let Some(pid) = term.with_pid(Clone::clone)? {
                        return Ok(Some(dreamvm_error::YieldingEtfIdentity::Pid(pid)));
                    }
                    Ok(None)
                },
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Project rootless callable ETF metadata.
    #[doc(hidden)]
    pub fn resident_yielding_etf_fun_header(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermFunHeader>, dreamvm_error::YieldingResumeFailure>
    {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| {
                term.fun_metadata().map(|metadata| {
                    metadata.map(|metadata| dreamvm_term::OwnedTermFunHeader {
                        kind: metadata.kind(),
                        module: metadata.module().atom().clone(),
                        function: metadata.function().atom().clone(),
                        arity: metadata.arity(),
                        fun_label: metadata.fun_label(),
                        index: metadata.index(),
                        old_index: metadata.old_index(),
                        old_uniq: metadata.old_uniq(),
                        new_uniq: metadata.new_uniq().copied(),
                        creator: metadata.creator().cloned(),
                        env_len: metadata.environment_len(),
                    })
                })
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Retain one callable environment child in the resident root slab.
    #[doc(hidden)]
    pub fn retain_resident_yielding_etf_fun_environment(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        let nil_word = self.nil_word;
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let fun_word = wrapper.roots.word(root)?;

        let mut child = nil_word;
        if !scope
            .project_fun_environment_element_into(fun_word, index, &mut child)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
        {
            return Err(dreamvm_error::YieldingResumeFailure::Projection);
        }
        wrapper.roots.insert(child)
    }

    /// Project rootless definition-order native-record metadata.
    #[doc(hidden)]
    pub fn resident_yielding_etf_native_record_header(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        Option<dreamvm_term::OwnedTermNativeRecordHeader>,
        dreamvm_error::YieldingResumeFailure,
    > {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| {
                term.with_native_record(|record| {
                    let mut field_names = Vec::new();
                    field_names
                        .try_reserve_exact(record.field_count())
                        .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
                    for index in 0..record.field_count() {
                        field_names.push(
                            record
                                .field_name(index)
                                .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?
                                .clone(),
                        );
                    }
                    Ok(dreamvm_term::OwnedTermNativeRecordHeader {
                        module: record.module().clone(),
                        name: record.name().clone(),
                        is_exported: record.is_exported(),
                        field_names: field_names.into_boxed_slice(),
                    })
                })
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .transpose()
    }

    /// Retain one definition-order native-record value in the root slab.
    #[doc(hidden)]
    pub fn retain_resident_yielding_etf_native_record_value_at(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        let nil_word = self.nil_word;
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let word = wrapper.roots.word(root)?;
        let mut output = nil_word;
        if !scope
            .project_native_record_value_into(word, index, &mut output)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
        {
            return Err(dreamvm_error::YieldingResumeFailure::Projection);
        }
        wrapper.roots.insert(output)
    }

    /// Project one binary or bitstring extent.
    #[doc(hidden)]
    pub fn resident_yielding_etf_bitstring_len(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<u64>, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.bitstring_bit_len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Observe OTP's iovec payload split without lending its resident lease.
    #[doc(hidden)]
    pub fn resident_yielding_etf_iovec_scattered_payload(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<bool>, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.etf_iovec_scattered_payload())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Retain the exact immutable binary owner for a scattered iovec part.
    #[doc(hidden)]
    pub fn resident_yielding_etf_iovec_binary_source(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        Option<dreamvm_term::PreparedResidentBinaryMatchSource>,
        dreamvm_error::YieldingResumeFailure,
    > {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.prepare_binary_match_source())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Copy one bounded bit chunk from the visible bitstring window. Match
    /// contexts can begin after the backing source's first bit, so the caller's
    /// offset is relative to the current cursor.
    #[doc(hidden)]
    pub fn resident_yielding_etf_bitstring_chunk(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
        bit_offset: u64,
        width: u8,
    ) -> Result<Option<u64>, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(
                word,
                |term| -> Result<Option<u64>, dreamvm_term::RegionSetTermProjectionRejection> {
                    let Some(mut source) = term.prepare_binary_match_source()? else {
                        return Ok(None);
                    };
                    let Some(position) = source.bit_position().checked_add(bit_offset) else {
                        return Ok(None);
                    };
                    if !source.set_bit_position(position) {
                        return Ok(None);
                    }
                    let Some(value) = source.get_integer(
                        u64::from(width),
                        dreamvm_term::ResidentBinaryMatchFlags::default(),
                    ) else {
                        return Ok(None);
                    };
                    let value = match value {
                        dreamvm_term::PreparedResidentBinaryMatchValue::Small(value) => {
                            return Ok(u64::try_from(value).ok());
                        }
                        dreamvm_term::PreparedResidentBinaryMatchValue::BigInt(value) => *value,
                        _ => return Ok(None),
                    };
                    let (_, digits) = value.to_u64_digits();
                    Ok((digits.len() <= 1).then(|| digits.first().copied().unwrap_or(0)))
                },
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Whether the current yielding holder already retains its trace request.
    #[doc(hidden)]
    pub fn has_resident_yielding_trace_change(&self) -> bool {
        self.yielding_bif
            .as_ref()
            .is_some_and(|holder| holder.trace_change.is_some())
    }

    /// Retain preadmitted trace return alternatives in the ordinary root slab.
    ///
    /// The request is not submitted until both scalar results and their return
    /// destination are retained. Collection visits these slots with every other
    /// yielding root; the completion holder retains only their qualified IDs.
    ///
    /// The target PID owns the service arrival slot. A Port request retains its
    /// separate exact Port subject and uses the original caller as service actor.
    ///
    /// # Errors
    ///
    /// Returns an existing yielding admission failure before any target effect.
    #[doc(hidden)]
    pub fn prepare_resident_yielding_trace_change(
        &mut self,
        target_pid: dreamvm_term::Pid,
        request: dreamvm_error::YieldingTrace4Request,
        session: Option<std::sync::Arc<dreamvm_trace::registry::SelectedTraceSessionHandle>>,
        target: PreparedYieldingBuildTarget,
        built: (
            dreamvm_gc::ProcessBuiltTerm,
            Option<dreamvm_gc::ProcessBuiltTerm>,
        ),
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let holder = self.yielding_bif.as_ref().ok_or(Failure::InvalidRoot)?;
        if holder.continuation.is_some() || holder.trace_change.is_some() {
            return Err(Failure::InvalidRoot);
        }
        // The target owns an independent reference to this same code transaction.
        // It remains valid if the caller retires before target publication.
        let admission = holder.trace_admission.clone();
        let returned = self.retain_resident_yielding_nil_root()?;
        let unchanged = if built.1.is_some() {
            match self.retain_resident_yielding_nil_root() {
                Ok(root) => Some(root),
                Err(failure) => {
                    self.release_resident_yielding_root(returned)?;
                    return Err(failure);
                }
            }
        } else {
            None
        };
        let return_slot = self.prepare_resident_yielding_build_target(
            dreamvm_error::YieldingBuildTarget::Retained(returned),
        )?;
        let false_slot = unchanged
            .map(|root| {
                self.prepare_resident_yielding_build_target(
                    dreamvm_error::YieldingBuildTarget::Retained(root),
                )
            })
            .transpose()?;
        self.resident_yielding_build_result_partition(return_slot)
            .publish(built.0);
        if let (Some(slot), Some(value)) = (false_slot, built.1) {
            self.resident_yielding_build_result_partition(slot)
                .publish(value);
        }
        self.yielding_bif
            .as_mut()
            .expect("trace preparation retains its yielding holder")
            .trace_change = Some(ResidentYieldingTraceChange {
            target,
            returned,
            unchanged,
            continuation: ResidentYieldingTraceChangePurpose::Target(
                dreamvm_process::SelectedTraceChangeContinuation::new_with_admission(
                    target_pid, request, session, admission,
                ),
            ),
        });
        Ok(())
    }

    /// Advance the sole retained yielding trace request without resubmission.
    ///
    /// # Errors
    ///
    /// Returns a publication cleanup incident intact, outside the backend visit.
    #[doc(hidden)]
    pub fn step_resident_yielding_trace_change(
        &mut self,
        residents: &mut dreamvm_process::ResidentOps<'_, '_>,
    ) -> std::thread::Result<Option<dreamvm_error::SelectedTraceChangeOutcome>> {
        match &mut self
            .yielding_bif
            .as_mut()
            .expect("trace polling retains its yielding holder")
            .trace_change
            .as_mut()
            .expect("trace polling retains its request")
            .continuation
        {
            ResidentYieldingTraceChangePurpose::Target(continuation) => {
                continuation.step(residents)
            }
            ResidentYieldingTraceChangePurpose::ProcessDomain { .. } => Ok(None),
        }
    }

    /// Retain the unique operation in the original yielding trace purpose.
    /// Existing input roots and preadmitted return slots remain in the same slab.
    /// This prepares only the process visit domain; it cannot publish an all
    /// terminal until canonical port and future-default work is joined.
    #[doc(hidden)]
    pub fn prepare_resident_yielding_trace_process_domain(
        &mut self,
        reservation: dreamvm_resources::trace_lifecycle::TraceLifecycleReservation,
        target: PreparedYieldingBuildTarget,
        returned: dreamvm_error::YieldingRootId,
        include_ports: bool,
        operation: Option<Arc<dreamvm_resources::trace_lifecycle::TraceLifecycleProcessOperation>>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let holder = self.yielding_bif.as_mut().ok_or(Failure::InvalidRoot)?;
        if holder.continuation.is_some() || holder.trace_change.is_some() {
            return Err(Failure::InvalidRoot);
        }
        holder.roots.validate(returned)?;
        holder.trace_change = Some(ResidentYieldingTraceChange {
            target,
            returned,
            unchanged: None,
            continuation: ResidentYieldingTraceChangePurpose::ProcessDomain {
                reservation: Some(reservation),
                exclusive: None,
                operation,
                include_ports,
                completed: None,
                failed: false,
            },
        });
        Ok(())
    }

    /// Poll exact Gathering and completed process visits without replaying a row.
    /// The original holder keeps the exclusive owner on Pending and completion;
    /// caller cancellation releases that same reservation through holder cleanup.
    #[doc(hidden)]
    pub fn step_resident_yielding_trace_process_domain(
        &mut self,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let purpose = &mut self
            .yielding_bif
            .as_mut()
            .ok_or(Failure::InvalidRoot)?
            .trace_change
            .as_mut()
            .ok_or(Failure::InvalidRoot)?
            .continuation;
        let ResidentYieldingTraceChangePurpose::ProcessDomain {
            reservation,
            exclusive,
            completed,
            failed,
            ..
        } = purpose
        else {
            return Err(Failure::InvalidRoot);
        };
        if *failed {
            return Err(Failure::BackendInvariant);
        }
        if let Some(count) = *completed {
            return Ok(Some(count));
        }
        if let Some(original) = reservation.take() {
            match original.try_exclusive() {
                Ok(granted) => *exclusive = Some(granted),
                Err(original) => {
                    *reservation = Some(original);
                    return Ok(None);
                }
            }
        }
        exclusive
            .as_ref()
            .ok_or(Failure::InvalidRoot)?
            .process_visit_count()
            .map_err(|_| Failure::BackendInvariant)
    }

    /// Service only the exact retained global-control purpose at a restored seat.
    /// This advances reservation state, never the continuation, opcode or result.
    #[doc(hidden)]
    pub fn poll_resident_yielding_trace_process_domain(
        &mut self,
        request: &dreamvm_resources::trace_lifecycle::TraceLifecycleRequest,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        let exact = self
            .yielding_bif
            .as_ref()
            .and_then(|holder| holder.trace_change.as_ref())
            .is_some_and(|change| match &change.continuation {
                ResidentYieldingTraceChangePurpose::ProcessDomain {
                    reservation: Some(original),
                    ..
                } => request.matches_reservation(original),
                ResidentYieldingTraceChangePurpose::ProcessDomain {
                    reservation: None,
                    exclusive: Some(original),
                    ..
                } => original.matches_request(request),
                _ => false,
            });
        if !exact {
            return Ok(None);
        }
        self.step_resident_yielding_trace_process_domain()
    }

    /// Borrow a strong share of the original issuer's process-domain input.
    #[doc(hidden)]
    pub fn resident_trace_process_domain_operation(
        &self,
    ) -> Option<Arc<dreamvm_resources::trace_lifecycle::TraceLifecycleProcessOperation>> {
        match &self
            .yielding_bif
            .as_ref()?
            .trace_change
            .as_ref()?
            .continuation
        {
            ResidentYieldingTraceChangePurpose::ProcessDomain { operation, .. } => {
                operation.clone()
            }
            _ => None,
        }
    }

    /// Whether this original operation counts the canonical Live port domain.
    #[doc(hidden)]
    pub fn resident_trace_process_domain_includes_ports(&self) -> bool {
        self.yielding_bif
            .as_ref()
            .and_then(|holder| holder.trace_change.as_ref())
            .is_some_and(|change| {
                matches!(
                    &change.continuation,
                    ResidentYieldingTraceChangePurpose::ProcessDomain {
                        include_ports: true,
                        ..
                    }
                )
            })
    }

    /// Borrow only the original exclusive publication authority. The callback
    /// must return every displaced owner for retirement after this task loan.
    #[doc(hidden)]
    pub fn with_resident_trace_process_domain_exclusive<R>(
        &self,
        publish: impl FnOnce(&dreamvm_resources::trace_lifecycle::TraceLifecycleExclusive) -> R,
    ) -> Option<R> {
        let purpose = &self
            .yielding_bif
            .as_ref()?
            .trace_change
            .as_ref()?
            .continuation;
        let ResidentYieldingTraceChangePurpose::ProcessDomain {
            exclusive: Some(exclusive),
            ..
        } = purpose
        else {
            return None;
        };
        Some(publish(exclusive))
    }

    /// Capture the exact blocked count and return the scalar exclusion owner.
    /// The caller releases it only after displaced default sources retire.
    #[doc(hidden)]
    pub fn complete_resident_trace_process_domain(
        &mut self,
        count: usize,
    ) -> Option<dreamvm_resources::trace_lifecycle::TraceLifecycleExclusive> {
        let purpose = &mut self
            .yielding_bif
            .as_mut()?
            .trace_change
            .as_mut()?
            .continuation;
        let ResidentYieldingTraceChangePurpose::ProcessDomain {
            completed,
            exclusive,
            ..
        } = purpose
        else {
            return None;
        };
        *completed = Some(count);
        exclusive.take()
    }

    /// Preserve the original call while returning revoked scalar control owners.
    #[doc(hidden)]
    pub fn fail_resident_trace_process_domain(
        &mut self,
    ) -> (
        Option<dreamvm_resources::trace_lifecycle::TraceLifecycleReservation>,
        Option<dreamvm_resources::trace_lifecycle::TraceLifecycleExclusive>,
    ) {
        let Some(change) = self
            .yielding_bif
            .as_mut()
            .and_then(|holder| holder.trace_change.as_mut())
        else {
            return (None, None);
        };
        let ResidentYieldingTraceChangePurpose::ProcessDomain {
            reservation,
            exclusive,
            failed,
            ..
        } = &mut change.continuation
        else {
            return (None, None);
        };
        *failed = true;
        (reservation.take(), exclusive.take())
    }

    /// Publish the prepared captured count through the original return root.
    #[doc(hidden)]
    pub fn finish_resident_trace_process_domain(
        &mut self,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let change = self
            .yielding_bif
            .as_ref()
            .and_then(|holder| holder.trace_change.as_ref())
            .ok_or(Failure::InvalidRoot)?;
        if !matches!(
            &change.continuation,
            ResidentYieldingTraceChangePurpose::ProcessDomain {
                completed: Some(_),
                exclusive: None,
                reservation: None,
                failed: false,
                ..
            }
        ) {
            return Err(Failure::InvalidRoot);
        }
        let root = change.returned;
        let target = self.prepare_resident_yielding_build_target(
            dreamvm_error::YieldingBuildTarget::Retained(root),
        )?;
        self.resident_yielding_build_result_partition(target)
            .publish(built);
        let change = self
            .yielding_bif
            .as_mut()
            .expect("same yielding holder")
            .trace_change
            .take()
            .expect("completed process control");
        self.publish_resident_yielding_return_root(change.target, change.returned);
        self.retain_trace_process_domain_source(change.continuation);
        Ok(())
    }

    pub(crate) fn retain_trace_process_domain_source(
        &mut self,
        purpose: ResidentYieldingTraceChangePurpose,
    ) {
        if let ResidentYieldingTraceChangePurpose::ProcessDomain {
            reservation,
            exclusive,
            operation,
            ..
        } = purpose
        {
            // Revoke before the original strong input can be retired.
            drop(reservation);
            drop(exclusive);
            if let Some(operation) = operation {
                let mut cleanup = ResidentTraceRetirement::empty();
                cleanup.source = Some(ResidentTraceSource::ProcessDomain(operation));
                self.retain_resident_code_mutation_retirement(
                    ResidentCodeMutationRetirement::TraceCleanup(cleanup),
                );
            }
        }
    }

    /// Publish an acknowledged change through its preadmitted scalar terminal.
    #[doc(hidden)]
    pub fn finish_resident_yielding_trace_change(&mut self, changed: bool) {
        assert!(
            self.yielding_bif
                .as_ref()
                .and_then(|holder| holder.trace_change.as_ref())
                .is_some_and(|change| matches!(
                    &change.continuation,
                    ResidentYieldingTraceChangePurpose::Target(_)
                )),
            "ordinary trace completion cannot consume a global-control purpose"
        );
        let holder = self
            .yielding_bif
            .as_mut()
            .expect("trace completion retains its yielding holder")
            .trace_change
            .take()
            .expect("one trace completion consumes its terminal");
        let source = if !changed {
            holder.unchanged.unwrap_or(holder.returned)
        } else {
            holder.returned
        };
        self.publish_resident_yielding_return_root(holder.target, source);
    }

    /// Retain an inert nil root for ETF snapshot and traversal state.
    #[doc(hidden)]
    pub fn retain_resident_yielding_nil_root(
        &mut self,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        let nil_word = self.nil_word;
        self.yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .insert(nil_word)
    }

    /// Inspect the exact retained native descriptor map without exporting words.
    /// Observed scan and digit work is debited before fallible output admission.
    #[doc(hidden)]
    pub fn resident_yielding_owner_resource_map_fields(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
        caller: &dreamvm_term::Pid,
        read_number: bool,
    ) -> Result<
        Option<dreamvm_term::RegionSetOwnerResourceMapFields>,
        dreamvm_error::YieldingResumeFailure,
    > {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        let keys = [
            erly_symbols::Atom::known("owner"),
            erly_symbols::Atom::known("handle"),
            erly_symbols::Atom::known("r_buffer"),
            erly_symbols::Atom::known("r_ahead_size"),
        ];
        scope
            .with_term_ref(word, |term| {
                term.owner_resource_map_fields(
                    caller,
                    [&keys[0], &keys[1], &keys[2], &keys[3]],
                    read_number,
                    |work| {
                        self.charge_resident_yielding_reductions(
                            u32::try_from(work).unwrap_or(u32::MAX),
                        )
                    },
                )
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|rejection| match rejection {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })
    }

    /// Project one retained yielding root as an opaque native resource.
    #[doc(hidden)]
    pub fn resident_yielding_resource_ref(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_term::ResourceRef>, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.as_resource_ref())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Whether the current yielding call may transfer into an async trap.
    ///
    /// A yielding guard call cannot suspend across an external readiness
    /// boundary because its failure label is a process-local bytecode
    /// coordinate. Zstd's NIF leaves enter through ordinary `CallExt` sites,
    /// so they always carry `NO_FAIL` here.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_yielding_trap_is_unguarded(&self) -> bool {
        self.yielding_bif.is_some() && self.yielding_bif_fail == Label::NO_FAIL
    }

    /// Park the same trace parser and roots while its permission is busy.
    #[doc(hidden)]
    pub fn park_resident_trace_admission(
        &mut self,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        if !self.resident_yielding_trap_is_unguarded() {
            return Err(Failure::InvalidRoot);
        }
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(Failure::InvalidRoot)?;
        if wrapper.continuation.is_none() || wrapper.parked_purpose.is_some() {
            return Err(Failure::InvalidRoot);
        }
        wrapper.parked_purpose = Some(ResidentYieldingParkedPurpose::TraceAdmissionWaiting);
        Ok(())
    }

    /// Restore only the exact parked trace admission purpose.
    #[doc(hidden)]
    pub fn restore_parked_trace_admission(
        &mut self,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(Failure::InvalidRoot)?;
        if wrapper.continuation.is_none()
            || !matches!(
                wrapper.parked_purpose,
                Some(ResidentYieldingParkedPurpose::TraceAdmissionWaiting)
            )
        {
            return Err(Failure::InvalidRoot);
        }
        wrapper.parked_purpose = Some(ResidentYieldingParkedPurpose::TraceAdmissionReady);
        Ok(())
    }

    /// Complete the owner-bound wake without replacing the parser or roots.
    #[doc(hidden)]
    pub fn finish_parked_trace_admission(&mut self) -> bool {
        let Some(wrapper) = self.yielding_bif.as_mut() else {
            return false;
        };
        if !matches!(
            wrapper.parked_purpose,
            Some(ResidentYieldingParkedPurpose::TraceAdmissionReady)
        ) {
            return false;
        }
        wrapper.parked_purpose = None;
        true
    }

    /// Park a regex worker without detaching the existing argument/root holder.
    #[doc(hidden)]
    pub fn park_resident_regex_trap(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        if !self.resident_yielding_trap_is_unguarded()
            || self.cold.parked_direct_process_bif_trap.is_some()
        {
            return Err(Failure::InvalidRoot);
        }
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(Failure::InvalidRoot)?;
        let origin = wrapper.origin.as_ref().ok_or(Failure::InvalidRoot)?;
        let entry = self
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(origin.bif))
            .ok_or(Failure::BackendInvariant)?;
        if wrapper.continuation.is_some()
            || wrapper.parked_purpose.is_some()
            || entry.module != "re"
        {
            return Err(Failure::InvalidRoot);
        }
        wrapper.parked_purpose = Some(ResidentYieldingParkedPurpose::RegexWaiting);
        Ok(())
    }

    /// Install a completed worker's builder into the exact parked regex holder.
    #[doc(hidden)]
    pub fn restore_parked_regex_continuation(
        &mut self,
        continuation: Box<dyn dreamvm_error::YieldingBifContinuation + Send>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(Failure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || !matches!(
                wrapper.parked_purpose,
                Some(ResidentYieldingParkedPurpose::RegexWaiting)
            )
        {
            return Err(Failure::InvalidRoot);
        }
        wrapper.continuation = Some(continuation);
        wrapper.parked_purpose = Some(ResidentYieldingParkedPurpose::RegexReady);
        Ok(())
    }

    /// Validate restored completion before the scheduler republishes the caller.
    #[doc(hidden)]
    pub fn finish_parked_regex_resume(&mut self) -> bool {
        let Some(wrapper) = self.yielding_bif.as_mut() else {
            return false;
        };
        if wrapper.continuation.is_none()
            || !matches!(
                wrapper.parked_purpose,
                Some(ResidentYieldingParkedPurpose::RegexReady)
            )
        {
            return false;
        }
        wrapper.parked_purpose = None;
        true
    }

    /// Retire a failed parked yielding call before installing its failure.
    #[doc(hidden)]
    pub fn retire_failed_parked_yielding_bif(&mut self) {
        if self
            .yielding_bif
            .as_ref()
            .is_some_and(|wrapper| wrapper.parked_purpose.is_some())
        {
            self.retire_resident_yielding_bif();
        }
    }

    /// Reserve the display-string destination and keep the sole yielding
    /// origin/root holder live while its host worker waits.
    ///
    /// Every value, including prepared `true`, already occupies this holder's
    /// ordinary root slab. The added state contains scalar coordinates only.
    #[doc(hidden)]
    pub fn park_resident_display_string_trap(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        prepared_true: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        if !self.resident_yielding_trap_is_unguarded() {
            return Err(Failure::InvalidRoot);
        }
        let wrapper = self.yielding_bif.as_ref().ok_or(Failure::InvalidRoot)?;
        let origin = wrapper.origin.as_ref().ok_or(Failure::InvalidRoot)?;
        let entry = self
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(origin.bif))
            .ok_or(Failure::BackendInvariant)?;
        if wrapper.continuation.is_some()
            || wrapper.parked_purpose.is_some()
            || origin.arguments.len() != 2
            || entry.module != "erlang"
            || entry.function != "display_string"
            || entry.arity != 2
        {
            return Err(Failure::InvalidRoot);
        }
        let word = wrapper.roots.word(prepared_true)?;
        let valid = scope
            .with_term_ref(word, |term| term.as_atom())
            .map_err(|_| Failure::Projection)?
            .map_err(|_| Failure::Projection)?
            .is_some_and(|atom| atom.as_str() == "true");
        if !valid {
            return Err(Failure::InvalidRoot);
        }
        let target = self
            .prepare_resident_yielding_build_target(dreamvm_error::YieldingBuildTarget::Return)?;
        self.yielding_bif
            .as_mut()
            .expect("display holder remains live")
            .parked_purpose = Some(ResidentYieldingParkedPurpose::DisplayString {
            prepared_true,
            target,
        });
        Ok(())
    }

    /// Select the two original BIF argument roots of one parked display write.
    #[doc(hidden)]
    pub fn resident_parked_display_string_arguments(
        &self,
    ) -> Result<[dreamvm_error::YieldingRootId; 2], dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let wrapper = self.yielding_bif.as_ref().ok_or(Failure::InvalidRoot)?;
        if !matches!(
            wrapper.parked_purpose,
            Some(ResidentYieldingParkedPurpose::DisplayString { .. })
        ) || wrapper.continuation.is_some()
        {
            return Err(Failure::InvalidRoot);
        }
        let origin = wrapper.origin.as_ref().ok_or(Failure::InvalidRoot)?;
        let [first, second] = origin.arguments.as_ref() else {
            return Err(Failure::InvalidRoot);
        };
        wrapper.roots.validate(*first)?;
        wrapper.roots.validate(*second)?;
        Ok([*first, *second])
    }

    /// Publish the pre-reserved display return and retire its original holder.
    #[doc(hidden)]
    pub fn publish_parked_display_string_return(&mut self) {
        let Some(ResidentYieldingParkedPurpose::DisplayString {
            prepared_true: source,
            target,
        }) = self
            .yielding_bif
            .as_mut()
            .expect("parked display holder")
            .parked_purpose
            .take()
        else {
            unreachable!("prepared display return");
        };
        self.publish_resident_yielding_return_root(target, source);
        self.complete_direct_yielding_tail_return();
        self.retire_resident_yielding_bif();
    }

    /// Detach and release one exact ordered yielding-root cohort.
    ///
    /// The resident slots remain occupied until the complete immutable cohort
    /// has been built. A failed detach therefore conserves the exact source,
    /// while success makes later continuation retry independent of the
    /// process heap without exposing an execution word.
    #[doc(hidden)]
    pub fn take_resident_yielding_owned_roots(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
        roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<Vec<dreamvm_term::OwnedTerm>, dreamvm_error::YieldingResumeFailure> {
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let wrapper = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let mut words = Vec::new();
        words
            .try_reserve_exact(roots.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        for root in roots {
            wrapper.ensure_root_unpinned(*root)?;
            words.push(wrapper.roots.word(*root)?);
        }
        let mut retirement = None;
        let detached = scope.detach_owned_term_cohort(lease, &words, &mut retirement);
        if let Some(cancellation) = retirement {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        let owned = detached
            .result
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?
            .into_exact_terms();
        if owned.len() != roots.len() {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        }
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        for root in roots {
            wrapper.roots.release(*root)?;
        }
        Ok(owned)
    }

    /// Compare two retained yielding roots under the requested BEAM relation.
    #[doc(hidden)]
    pub fn resident_yielding_roots_equal(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        relation: dreamvm_error::YieldingEquality,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let roots = &self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots;
        let left = roots.word(left)?;
        let right = roots.word(right)?;
        scope
            .with_term_ref_pair(left, right, |left, right| {
                // Both words were admitted under the original heap owner before
                // this lexical projection. Numeric graphs retain Equivalent's
                // ordinary Small/Float/BigInt comparison semantics.
                let left_small = left.as_small();
                let right_small = right.as_small();
                let left_atom = left.atom_registry_index();
                let right_atom = right.atom_registry_index();
                let left_nil = left.is_nil();
                let right_nil = right.is_nil();
                if (left_small.is_some() || left_atom.is_some() || left_nil)
                    && (right_small.is_some() || right_atom.is_some() || right_nil)
                {
                    // Pair admission checks the tagged atom form, while this
                    // lexical resolution preserves unknown-atom rejection.
                    let left_atom = match left_atom {
                        Some(index) => Some(dreamvm_term::atom_registry::resolve(index)
                            .ok_or(dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                            .atom_index().atom()),
                        None => None,
                    };
                    let right_atom = match right_atom {
                        Some(index) => Some(dreamvm_term::atom_registry::resolve(index)
                            .ok_or(dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed)?
                            .atom_index().atom()),
                        None => None,
                    };
                    let equal = match (left_small, right_small) {
                        (Some(left), Some(right)) => left == right,
                        _ => match (left_atom, right_atom) {
                            (Some(left), Some(right)) => left == right,
                            _ => left_nil && right_nil,
                        },
                    };
                    return Ok(equal);
                }
                match relation {
                    dreamvm_error::YieldingEquality::Exact => left.exact_equal(&right),
                    dreamvm_error::YieldingEquality::Equivalent => left.equivalent_equal(&right),
                }
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|error| match error {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })
    }

    /// Compare two retained roots under BEAM's exact total term order.
    ///
    /// # Errors
    ///
    /// Rejects invalid root identities or malformed owner projections. Local
    /// comparison scratch refusal retains the typed allocation rejection.
    #[doc(hidden)]
    pub fn resident_yielding_roots_total_cmp(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
    ) -> Result<core::cmp::Ordering, dreamvm_error::YieldingResumeFailure> {
        let roots = &self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots;
        let left = roots.word(left)?;
        let right = roots.word(right)?;
        scope
            .with_term_ref_pair(left, right, |left, right| left.total_cmp(&right))
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|failure| match failure {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })
    }

    /// Fast path for immediate scalar comparisons and hashes in yielding operations.
    ///
    /// When no multi-step semantic pair is currently active, immediate scalars
    /// (`Small`, `Atom`, `Nil`) can be compared or hashed directly without
    /// constructing a general semantic loan or touching `semantic_pair`.
    #[doc(hidden)]
    pub fn try_immediate_scalar_semantic_step(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
    ) -> Result<Option<dreamvm_error::YieldingSemanticStep>, dreamvm_error::YieldingResumeFailure>
    {
        let wrapper = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.semantic_pair.identity.is_some() {
            return Ok(None);
        }
        let left_word = wrapper.roots.word(left)?;
        let right_word = wrapper.roots.word(right)?;

        match purpose {
            dreamvm_error::YieldingSemanticPurpose::MapValue
            | dreamvm_error::YieldingSemanticPurpose::FlatMapMerge => Ok(None),
            dreamvm_error::YieldingSemanticPurpose::TotalOrder
            | dreamvm_error::YieldingSemanticPurpose::ArithmeticOrder => {
                let order = scope
                    .with_term_ref_pair(left_word, right_word, |left_ref, right_ref| {
                        let left_small = left_ref.as_small();
                        let right_small = right_ref.as_small();
                        let left_atom = left_ref.atom_registry_index();
                        let right_atom = right_ref.atom_registry_index();
                        let left_nil = left_ref.is_nil();
                        let right_nil = right_ref.is_nil();

                        let left_scalar = left_small.is_some() || left_atom.is_some() || left_nil;
                        let right_scalar =
                            right_small.is_some() || right_atom.is_some() || right_nil;
                        if !left_scalar || !right_scalar {
                            return Ok(None);
                        }

                        let order = if let (Some(l), Some(r)) = (left_small, right_small) {
                            l.cmp(&r)
                        } else if let (Some(l_idx), Some(r_idx)) = (left_atom, right_atom) {
                            if l_idx == r_idx {
                                core::cmp::Ordering::Equal
                            } else {
                                let l_entry = dreamvm_term::atom_registry::resolve(l_idx)
                                    .ok_or(dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                                let r_entry = dreamvm_term::atom_registry::resolve(r_idx)
                                    .ok_or(dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                                l_entry.atom_index().cmp(r_entry.atom_index())
                            }
                        } else if left_nil && right_nil {
                            core::cmp::Ordering::Equal
                        } else {
                            // BEAM total term order: number < atom < ... < nil
                            let left_pri = if left_small.is_some() {
                                0
                            } else if left_atom.is_some() {
                                1
                            } else {
                                2
                            };
                            let right_pri = if right_small.is_some() {
                                0
                            } else if right_atom.is_some() {
                                1
                            } else {
                                2
                            };
                            left_pri.cmp(&right_pri)
                        };
                        Ok::<Option<core::cmp::Ordering>, dreamvm_term::RegionSetTermProjectionRejection>(Some(order))
                    })
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;

                match order {
                    Some(order) => Ok(Some(dreamvm_error::YieldingSemanticStep::Ready {
                        result: dreamvm_error::YieldingSemanticResult::Ordering(order),
                        reductions: 0,
                    })),
                    None => Ok(None),
                }
            }
            dreamvm_error::YieldingSemanticPurpose::ExactHash => {
                if left != right {
                    return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
                }
                let hash = scope
                    .with_term_ref(left_word, |left_ref| {
                        let is_scalar = left_ref.as_small().is_some()
                            || left_ref.atom_registry_index().is_some()
                            || left_ref.is_nil();
                        if !is_scalar {
                            return Ok(None);
                        }
                        left_ref.exact_hash().map(Some)
                    })
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;

                match hash {
                    Some(hash) => Ok(Some(dreamvm_error::YieldingSemanticStep::Ready {
                        result: dreamvm_error::YieldingSemanticResult::Hash(hash),
                        reductions: 0,
                    })),
                    None => Ok(None),
                }
            }
            dreamvm_error::YieldingSemanticPurpose::ExactEquality => {
                let equal = scope
                    .with_term_ref_pair(left_word, right_word, |left_ref, right_ref| {
                        let left_small = left_ref.as_small();
                        let right_small = right_ref.as_small();
                        let left_atom = left_ref.atom_registry_index();
                        let right_atom = right_ref.atom_registry_index();
                        let left_nil = left_ref.is_nil();
                        let right_nil = right_ref.is_nil();

                        let left_scalar = left_small.is_some() || left_atom.is_some() || left_nil;
                        let right_scalar =
                            right_small.is_some() || right_atom.is_some() || right_nil;
                        if !left_scalar || !right_scalar {
                            return None;
                        }

                        let equal = match (left_small, right_small) {
                            (Some(l), Some(r)) => l == r,
                            _ => match (left_atom, right_atom) {
                                (Some(l_idx), Some(r_idx)) => l_idx == r_idx,
                                _ => left_nil && right_nil,
                            },
                        };
                        Some(equal)
                    })
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;

                match equal {
                    Some(equal) => Ok(Some(dreamvm_error::YieldingSemanticStep::Ready {
                        result: dreamvm_error::YieldingSemanticResult::Equality(equal),
                        reductions: 0,
                    })),
                    None => Ok(None),
                }
            }
        }
    }

    /// Advance one bounded rooted semantic pair retained by the yielding BIF.
    #[doc(hidden)]
    pub fn start_or_resume_resident_yielding_semantic_pair(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_error::YieldingResumeFailure,
    > {
        if purpose != dreamvm_error::YieldingSemanticPurpose::ExactHash {
            return terms.with_yielding_semantic_pair_loan(|loan| {
                self.start_or_resume_resident_yielding_semantic_pair_with_loan(
                    loan,
                    lease,
                    left,
                    right,
                    purpose,
                    work_budget,
                )
            });
        }
        let module = self
            .dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::activated_module)
            .or(self.module.as_deref())
            .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
        let capability = module.lexical_semantic_capability();
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some() || work_budget == 0 {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let identity = (left, right, purpose);
        match wrapper.semantic_pair.identity {
            None if wrapper.semantic_pair.semantics.is_clear()
                && wrapper.semantic_pair.semantic_roots.is_empty()
                && wrapper.semantic_pair.semantic_root_admission.is_none() =>
            {
                wrapper.roots.validate(left)?;
                wrapper.roots.validate(right)?;
                wrapper.semantic_pair.identity = Some(identity);
            }
            Some(retained) if retained == identity => {}
            _ => return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot),
        }
        let left_word = wrapper.roots.word(left)?;
        let right_word = wrapper.roots.word(right)?;
        let base_roots = [left_word, right_word];
        if left != right {
            wrapper.semantic_pair.clear();
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let progress = terms.start_or_resume_map_update_rooted_hash(
            lease,
            wrapper.roots.wrapper_generation().get(),
            0,
            PreparedMapUpdateResidentRootSet::new(
                &base_roots,
                &wrapper.semantic_pair.semantic_roots,
            ),
            &mut wrapper.semantic_pair.semantics,
            &capability,
            work_budget,
        );
        if progress.is_err() {
            wrapper.semantic_pair.clear();
        }
        progress.map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Advance a non-hash pair through an already-open process semantic loan.
    #[doc(hidden)]
    pub fn start_or_resume_resident_yielding_semantic_pair_with_loan(
        &mut self,
        loan: &mut dreamvm_term::RegionSetSemanticPairLoan<'_>,
        lease: &SchedulerTermLease,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
        dreamvm_error::YieldingResumeFailure,
    > {
        if matches!(
            purpose,
            dreamvm_error::YieldingSemanticPurpose::ExactHash
                | dreamvm_error::YieldingSemanticPurpose::MapValue
                | dreamvm_error::YieldingSemanticPurpose::FlatMapMerge
        ) || work_budget == 0
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let module = self
            .dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::activated_module)
            .or(self.module.as_deref())
            .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
        let capability = module.lexical_semantic_capability();
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let identity = (left, right, purpose);
        match wrapper.semantic_pair.identity {
            None if wrapper.semantic_pair.semantics.is_clear()
                && wrapper.semantic_pair.semantic_roots.is_empty()
                && wrapper.semantic_pair.semantic_root_admission.is_none() =>
            {
                wrapper.roots.validate(left)?;
                wrapper.roots.validate(right)?;
                wrapper.semantic_pair.identity = Some(identity);
            }
            Some(retained) if retained == identity => {}
            _ => return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot),
        }
        let left_word = wrapper.roots.word(left)?;
        let right_word = wrapper.roots.word(right)?;
        let base_roots = [left_word, right_word];
        let purpose = match purpose {
            dreamvm_error::YieldingSemanticPurpose::ExactEquality => {
                PreparedLexicalSemanticPurpose::ExactEquality
            }
            dreamvm_error::YieldingSemanticPurpose::ArithmeticOrder => {
                PreparedLexicalSemanticPurpose::ArithmeticOrder
            }
            dreamvm_error::YieldingSemanticPurpose::TotalOrder => {
                PreparedLexicalSemanticPurpose::TotalOrder
            }
            dreamvm_error::YieldingSemanticPurpose::MapValue => {
                unreachable!("map value selection uses its rooted query")
            }
            dreamvm_error::YieldingSemanticPurpose::ExactHash => {
                unreachable!("hash remains on its rooted operation path")
            }
            dreamvm_error::YieldingSemanticPurpose::FlatMapMerge => {
                unreachable!("merge reuse owns its separate operation")
            }
        };
        let progress = loan.advance(
            lease,
            wrapper.roots.wrapper_generation().get(),
            &mut wrapper.semantic_pair.semantics,
            PreparedMapUpdateResidentRootSet::new(
                &base_roots,
                &wrapper.semantic_pair.semantic_roots,
            ),
            &capability,
            purpose,
            PreparedLexicalSemanticOperandRef::Resident(left_word),
            Some(0),
            None,
            PreparedLexicalSemanticOperandRef::Resident(right_word),
            Some(1),
            None,
            work_budget,
        );
        if progress.is_err() {
            wrapper.semantic_pair.clear();
        }
        progress.map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)
    }

    /// Advance a non-hash semantic pair while the term loan owns its complete
    /// descendant-root append and binding transaction.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn start_or_resume_resident_yielding_semantic_pair_with_root_bank_loan(
        &mut self,
        loan: &mut dreamvm_term::RegionSetSemanticPairLoan<'_>,
        lease: &SchedulerTermLease,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: usize,
        allow_root_reservation: impl FnMut(usize) -> bool,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankStep,
        dreamvm_error::YieldingResumeFailure,
    > {
        if purpose == dreamvm_error::YieldingSemanticPurpose::ExactHash || work_budget == 0 {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let module = self
            .dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::activated_module)
            .or(self.module.as_deref())
            .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
        let capability = module.lexical_semantic_capability();
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some() || wrapper.semantic_pair.semantic_root_admission.is_some()
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        wrapper.semantic_pair.advance_activated_comparison(
            &mut wrapper.roots,
            loan,
            lease,
            left,
            right,
            purpose,
            work_budget,
            &capability,
            allow_root_reservation,
        )
    }

    /// Advance the existing yielding pair as one exact map point query.
    #[doc(hidden)]
    pub fn start_or_resume_resident_yielding_map_value(
        &mut self,
        loan: &mut dreamvm_term::RegionSetSemanticPairLoan<'_>,
        lease: &SchedulerTermLease,
        map: dreamvm_error::YieldingRootId,
        key: dreamvm_error::YieldingRootId,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticRootBankStep,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.start_or_resume_resident_yielding_semantic_pair_with_root_bank_loan(
            loan,
            lease,
            map,
            key,
            dreamvm_error::YieldingSemanticPurpose::MapValue,
            work_budget,
            |_| true,
        )
    }

    /// Advance the original pair of rooted maps through the owner-bound merge.
    #[doc(hidden)]
    pub fn start_or_resume_resident_yielding_flat_merge(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        maps: [dreamvm_error::YieldingRootId; 2],
        work_budget: usize,
    ) -> Result<dreamvm_term::RegionSetFlatMapMergeReuseStep, dreamvm_error::YieldingResumeFailure>
    {
        use dreamvm_error::{YieldingResumeFailure as Failure, YieldingSemanticPurpose};
        if work_budget == 0 {
            return Err(Failure::InvalidRoot);
        }
        let module = self
            .dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::activated_module)
            .or(self.module.as_deref())
            .ok_or(Failure::Projection)?;
        let capability = module.lexical_semantic_capability();
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(Failure::InvalidRoot)?;
        if wrapper.continuation.is_some() || wrapper.semantic_pair.semantic_root_admission.is_some()
        {
            return Err(Failure::InvalidRoot);
        }
        let identity = (maps[0], maps[1], YieldingSemanticPurpose::FlatMapMerge);
        match wrapper.semantic_pair.identity {
            None if wrapper.semantic_pair.semantics.is_clear()
                && wrapper.semantic_pair.semantic_roots.is_empty() =>
            {
                wrapper.roots.validate(maps[0])?;
                wrapper.roots.validate(maps[1])?;
                wrapper.semantic_pair.identity = Some(identity);
            }
            Some(retained) if retained == identity => {}
            _ => return Err(Failure::InvalidRoot),
        }
        let words = [wrapper.roots.word(maps[0])?, wrapper.roots.word(maps[1])?];
        let progress = scope.advance_flat_map_merge_reuse(
            lease,
            wrapper.roots.wrapper_generation().get(),
            &mut wrapper.semantic_pair.semantics,
            words,
            &mut wrapper.semantic_pair.semantic_roots,
            &capability,
            work_budget,
        );
        match progress {
            Ok(progress) => Ok(progress),
            Err(_) => {
                wrapper.semantic_pair.clear();
                Err(Failure::Projection)
            }
        }
    }

    /// Qualify the destination before a point-query install can move roots.
    #[doc(hidden)]
    pub fn validate_resident_yielding_map_value_target(
        &self,
        map: dreamvm_error::YieldingRootId,
        key: dreamvm_error::YieldingRootId,
        target: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let wrapper = self.yielding_bif.as_ref().ok_or(Failure::InvalidRoot)?;
        if wrapper.continuation.is_some() || target == map || target == key {
            return Err(Failure::InvalidRoot);
        }
        wrapper.roots.validate(map)?;
        wrapper.roots.validate(key)?;
        wrapper.roots.validate(target)?;
        Ok(())
    }

    /// Complete a found point query under its original map/key roots.
    #[doc(hidden)]
    pub fn take_resident_yielding_map_value_selection(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        map: dreamvm_error::YieldingRootId,
        key: dreamvm_error::YieldingRootId,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatch,
        dreamvm_error::YieldingResumeFailure,
    > {
        use dreamvm_error::{YieldingResumeFailure as Failure, YieldingSemanticPurpose};
        let module = self
            .dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::activated_module)
            .or(self.module.as_deref())
            .ok_or(Failure::Projection)?;
        let capability = module.lexical_semantic_capability();
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(Failure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || wrapper.semantic_pair.identity != Some((map, key, YieldingSemanticPurpose::MapValue))
            || wrapper.semantic_pair.semantic_root_admission.is_some()
        {
            return Err(Failure::InvalidRoot);
        }
        let map_word = wrapper.roots.word(map)?;
        let key_word = wrapper.roots.word(key)?;
        let base = [map_word, key_word];
        let selection = terms.finish_map_update_get_map_elements_selection(
            lease,
            wrapper.roots.wrapper_generation().get(),
            &mut wrapper.semantic_pair.semantics,
            PreparedMapUpdateResidentRootSet::new(&base, &wrapper.semantic_pair.semantic_roots),
            &capability,
            PreparedLexicalSemanticOperandRef::Resident(map_word),
            Some(0),
            None,
        );
        if selection.is_err() {
            wrapper.semantic_pair.clear();
        }
        selection.map_err(|_| Failure::Projection)
    }

    /// Publish one installed value after the point query has retired.
    #[doc(hidden)]
    pub fn publish_resident_yielding_map_value(
        &mut self,
        map: dreamvm_error::YieldingRootId,
        key: dreamvm_error::YieldingRootId,
        target: dreamvm_error::YieldingRootId,
        values: dreamvm_gc::ProcessBuiltTermCohort,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(Failure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || wrapper.semantic_pair.identity.is_some()
            || target == map
            || target == key
            || values.len() != 1
        {
            return Err(Failure::InvalidRoot);
        }
        wrapper.roots.validate(map)?;
        wrapper.roots.validate(key)?;
        let slot = wrapper.roots.word_mut(target)?;
        let mut values = values.into_values();
        let mut value = values.next().ok_or(Failure::BackendInvariant)?;
        let literal_area_admissions = value.take_literal_area_admission_custody();
        value.publish_into(slot);
        drop(literal_area_admissions);
        Ok(())
    }

    /// Reserve one yielding semantic-pair descendant-root placeholder.
    #[doc(hidden)]
    pub fn prepare_resident_yielding_semantic_pair_root(
        &mut self,
        need: PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<YieldingSemanticPairRootAdmission, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let identity @ (left, right, _) = wrapper
            .semantic_pair
            .identity
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || wrapper.semantic_pair.semantic_root_admission.is_some()
            || !wrapper
                .semantic_pair
                .semantics
                .expects_resident_semantic_root(&need)
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        if wrapper.semantic_pair.semantic_roots.len()
            == wrapper.semantic_pair.semantic_roots.capacity()
        {
            wrapper
                .semantic_pair
                .semantic_roots
                .try_reserve(1)
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        }
        let source_role = need.source_role();
        match source_role {
            0 => {
                wrapper.roots.validate(left)?;
            }
            1 => {
                wrapper.roots.validate(right)?;
            }
            role => {
                if role - 2 >= wrapper.semantic_pair.semantic_roots.len() {
                    return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
                }
            }
        }
        let semantic_ordinal = wrapper.semantic_pair.semantic_roots.len();
        wrapper.semantic_pair.semantic_roots.push(self.nil_word);
        wrapper.semantic_pair.semantic_root_admission = Some(semantic_ordinal);
        Ok(YieldingSemanticPairRootAdmission {
            generation: wrapper.roots.wrapper_generation().get(),
            semantic_ordinal,
            source_role,
            identity,
            need,
            fulfilled: false,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Lend one exact comparison descendant source and pending nil tail.
    /// The lower projection must preserve owner storage and assign only on success.
    #[doc(hidden)]
    pub fn with_resident_yielding_semantic_pair_root_slots<Error>(
        &mut self,
        admission: &mut YieldingSemanticPairRootAdmission,
        project: impl FnOnce(
            u64,
            usize,
            &PreparedMapUpdateResidentSemanticRootNeed,
            ProcessWord,
            &mut ProcessWord,
        ) -> Result<(), Error>,
    ) -> Result<Result<(), Error>, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || wrapper.roots.wrapper_generation().get() != admission.generation
            || wrapper.semantic_pair.identity != Some(admission.identity)
            || admission.fulfilled
            || wrapper.semantic_pair.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.semantic_ordinal.checked_add(1)
                != Some(wrapper.semantic_pair.semantic_roots.len())
            || admission.source_role != admission.need.source_role()
            || admission.source_role
                >= admission
                    .semantic_ordinal
                    .checked_add(2)
                    .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            || wrapper
                .semantic_pair
                .semantic_roots
                .get(admission.semantic_ordinal)
                .copied()
                != Some(self.nil_word)
            || !wrapper
                .semantic_pair
                .semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let (left, right, _) = admission.identity;
        let left_word = wrapper.roots.word(left)?;
        let right_word = wrapper.roots.word(right)?;
        let source = match admission.source_role {
            0 => left_word,
            1 => right_word,
            role => *wrapper
                .semantic_pair
                .semantic_roots
                .get(role - 2)
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?,
        };
        let outcome = project(
            admission.generation,
            admission.source_role,
            &admission.need,
            source,
            &mut wrapper.semantic_pair.semantic_roots[admission.semantic_ordinal],
        );
        if outcome.is_ok() {
            admission.fulfilled = true;
        }
        Ok(outcome)
    }

    /// Bind one fulfilled semantic-pair descendant root.
    #[doc(hidden)]
    pub fn finish_resident_yielding_semantic_pair_root(
        &mut self,
        admission: YieldingSemanticPairRootAdmission,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || wrapper.semantic_pair.identity != Some(admission.identity)
            || admission.generation != wrapper.roots.wrapper_generation().get()
            || !admission.fulfilled
            || wrapper.semantic_pair.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.semantic_ordinal.checked_add(1)
                != Some(wrapper.semantic_pair.semantic_roots.len())
            || !wrapper
                .semantic_pair
                .semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        wrapper
            .semantic_pair
            .semantics
            .bind_resident_semantic_root(
                &admission.need,
                admission
                    .semantic_ordinal
                    .checked_add(2)
                    .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?,
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;
        wrapper.semantic_pair.semantic_root_admission = None;
        Ok(())
    }

    /// Retire one unfulfilled semantic-pair descendant-root placeholder.
    #[doc(hidden)]
    pub fn cancel_resident_yielding_semantic_pair_root(
        &mut self,
        admission: YieldingSemanticPairRootAdmission,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || wrapper.semantic_pair.identity != Some(admission.identity)
            || admission.fulfilled
            || admission.generation != wrapper.roots.wrapper_generation().get()
            || wrapper.semantic_pair.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.semantic_ordinal.checked_add(1)
                != Some(wrapper.semantic_pair.semantic_roots.len())
            || !wrapper
                .semantic_pair
                .semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        wrapper.semantic_pair.semantic_roots.pop();
        wrapper.semantic_pair.semantic_root_admission = None;
        Ok(())
    }

    /// Reserve both exact descendant placeholders before either is projected.
    /// If pair capacity is unavailable, retain and admit the first need through
    /// the existing single-root path without advancing the semantic task.
    #[doc(hidden)]
    pub fn prepare_resident_yielding_semantic_pair_roots(
        &mut self,
        needs: [PreparedMapUpdateResidentSemanticRootNeed; 2],
    ) -> Result<YieldingSemanticPairRootAdmissionOutcome, dreamvm_error::YieldingResumeFailure>
    {
        self.prepare_resident_yielding_semantic_pair_roots_with_reservation(needs, |roots| {
            roots.try_reserve(2).is_ok()
        })
    }

    fn prepare_resident_yielding_semantic_pair_roots_with_reservation(
        &mut self,
        needs: [PreparedMapUpdateResidentSemanticRootNeed; 2],
        reserve_pair: impl FnOnce(&mut Vec<ProcessWord>) -> bool,
    ) -> Result<YieldingSemanticPairRootAdmissionOutcome, dreamvm_error::YieldingResumeFailure>
    {
        let nil_word = self.nil_word;
        let pair_admission = {
            let wrapper = self
                .yielding_bif
                .as_mut()
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
            let identity @ (left, right, _) = wrapper
                .semantic_pair
                .identity
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
            if wrapper.continuation.is_some()
                || wrapper.semantic_pair.semantic_root_admission.is_some()
                || !wrapper
                    .semantic_pair
                    .semantics
                    .expects_resident_semantic_root_pair(&needs)
            {
                return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
            }

            let source_roles = [needs[0].source_role(), needs[1].source_role()];
            for source_role in source_roles {
                match source_role {
                    0 => {
                        wrapper.roots.validate(left)?;
                    }
                    1 => {
                        wrapper.roots.validate(right)?;
                    }
                    role if role - 2 < wrapper.semantic_pair.semantic_roots.len() => {}
                    _ => return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot),
                }
            }

            let first_ordinal = wrapper.semantic_pair.semantic_roots.len();
            let first_child_role = first_ordinal
                .checked_add(2)
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
            let second_ordinal = first_ordinal
                .checked_add(1)
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
            if source_roles.iter().any(|role| *role >= first_child_role) {
                return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
            }
            if !reserve_pair(&mut wrapper.semantic_pair.semantic_roots) {
                None
            } else {
                wrapper.semantic_pair.semantic_roots.push(nil_word);
                wrapper.semantic_pair.semantic_roots.push(nil_word);
                wrapper.semantic_pair.semantic_root_admission = Some(first_ordinal);
                Some(YieldingSemanticPairRootAdmissionOutcome::Pair(
                    YieldingSemanticPairRootPairAdmission {
                        generation: wrapper.roots.wrapper_generation().get(),
                        semantic_ordinals: [first_ordinal, second_ordinal],
                        source_roles,
                        identity,
                        needs: needs.clone(),
                        fulfilled: false,
                        _thread_bound: core::marker::PhantomData,
                    },
                ))
            }
        };
        if let Some(admission) = pair_admission {
            return Ok(admission);
        }

        let first_need = {
            let wrapper = self
                .yielding_bif
                .as_mut()
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
            wrapper
                .semantic_pair
                .semantics
                .downgrade_resident_semantic_root_pair_to_single(&needs)
                .map_err(|_| dreamvm_error::YieldingResumeFailure::InvalidRoot)?
        };
        let admission = self.prepare_resident_yielding_semantic_pair_root(first_need)?;
        Ok(YieldingSemanticPairRootAdmissionOutcome::Single(admission))
    }

    /// Resolve both children through the original GC authority while their
    /// contiguous semantic-root slots remain unpublished.
    #[doc(hidden)]
    pub fn with_resident_yielding_semantic_pair_root_pair_slots<Error>(
        &mut self,
        admission: &mut YieldingSemanticPairRootPairAdmission,
        mut project: impl FnMut(
            u64,
            usize,
            &PreparedMapUpdateResidentSemanticRootNeed,
            ProcessWord,
            &mut ProcessWord,
        ) -> Result<(), Error>,
    ) -> Result<Result<(), Error>, dreamvm_error::YieldingResumeFailure> {
        let nil_word = self.nil_word;
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let [first_ordinal, second_ordinal] = admission.semantic_ordinals;
        let pair_end = second_ordinal
            .checked_add(1)
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let first_child_role = first_ordinal
            .checked_add(2)
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || wrapper.roots.wrapper_generation().get() != admission.generation
            || wrapper.semantic_pair.identity != Some(admission.identity)
            || admission.fulfilled
            || first_ordinal.checked_add(1) != Some(second_ordinal)
            || wrapper.semantic_pair.semantic_root_admission != Some(first_ordinal)
            || wrapper.semantic_pair.semantic_roots.len() != pair_end
            || admission.source_roles
                != [
                    admission.needs[0].source_role(),
                    admission.needs[1].source_role(),
                ]
            || admission
                .source_roles
                .iter()
                .any(|role| *role >= first_child_role)
            || !wrapper
                .semantic_pair
                .semantic_roots
                .get(first_ordinal..pair_end)
                .is_some_and(|slots| slots.len() == 2 && slots.iter().all(|slot| *slot == nil_word))
            || !wrapper
                .semantic_pair
                .semantics
                .expects_resident_semantic_root_pair(&admission.needs)
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }

        let (left, right, _) = admission.identity;
        let left_word = wrapper.roots.word(left)?;
        let right_word = wrapper.roots.word(right)?;
        let sources = [
            match admission.source_roles[0] {
                0 => left_word,
                1 => right_word,
                role => *wrapper
                    .semantic_pair
                    .semantic_roots
                    .get(role - 2)
                    .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?,
            },
            match admission.source_roles[1] {
                0 => left_word,
                1 => right_word,
                role => *wrapper
                    .semantic_pair
                    .semantic_roots
                    .get(role - 2)
                    .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?,
            },
        ];
        let targets = wrapper
            .semantic_pair
            .semantic_roots
            .get_mut(first_ordinal..pair_end)
            .and_then(|slots| <&mut [ProcessWord; 2]>::try_from(slots).ok())
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;

        let first = project(
            admission.generation,
            admission.source_roles[0],
            &admission.needs[0],
            sources[0],
            &mut targets[0],
        );
        let outcome = match first {
            Err(error) => Err(error),
            Ok(()) => project(
                admission.generation,
                admission.source_roles[1],
                &admission.needs[1],
                sources[1],
                &mut targets[1],
            ),
        };
        if outcome.is_err() {
            targets.fill(nil_word);
            return Ok(outcome);
        }
        admission.fulfilled = true;
        Ok(outcome)
    }

    /// Bind both successfully projected children in one semantic transition.
    #[doc(hidden)]
    pub fn finish_resident_yielding_semantic_pair_roots(
        &mut self,
        admission: YieldingSemanticPairRootPairAdmission,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let nil_word = self.nil_word;
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let [first_ordinal, second_ordinal] = admission.semantic_ordinals;
        let pair_end = second_ordinal
            .checked_add(1)
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || wrapper.semantic_pair.identity != Some(admission.identity)
            || admission.generation != wrapper.roots.wrapper_generation().get()
            || !admission.fulfilled
            || first_ordinal.checked_add(1) != Some(second_ordinal)
            || wrapper.semantic_pair.semantic_root_admission != Some(first_ordinal)
            || wrapper.semantic_pair.semantic_roots.len() != pair_end
            || !wrapper
                .semantic_pair
                .semantics
                .expects_resident_semantic_root_pair(&admission.needs)
        {
            if admission.generation == wrapper.roots.wrapper_generation().get()
                && wrapper.semantic_pair.identity == Some(admission.identity)
                && wrapper.semantic_pair.semantic_root_admission == Some(first_ordinal)
                && wrapper.semantic_pair.semantic_roots.len() == pair_end
            {
                wrapper.semantic_pair.semantic_roots[first_ordinal..pair_end].fill(nil_word);
                wrapper.semantic_pair.semantic_roots.truncate(first_ordinal);
                wrapper.semantic_pair.semantic_root_admission = None;
            }
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let child_roles = [
            first_ordinal
                .checked_add(2)
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?,
            second_ordinal
                .checked_add(2)
                .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?,
        ];
        let bind_result = wrapper
            .semantic_pair
            .semantics
            .bind_resident_semantic_root_pair(&admission.needs, child_roles);
        if bind_result.is_err() {
            wrapper.semantic_pair.semantic_roots[first_ordinal..pair_end].fill(nil_word);
            wrapper.semantic_pair.semantic_roots.truncate(first_ordinal);
            wrapper.semantic_pair.semantic_root_admission = None;
            return Err(dreamvm_error::YieldingResumeFailure::Projection);
        }
        wrapper.semantic_pair.semantic_root_admission = None;
        Ok(())
    }

    /// Remove both unfulfilled tail placeholders after a refused pair resolve.
    #[doc(hidden)]
    pub fn cancel_resident_yielding_semantic_pair_roots(
        &mut self,
        admission: YieldingSemanticPairRootPairAdmission,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let [first_ordinal, second_ordinal] = admission.semantic_ordinals;
        let pair_end = second_ordinal
            .checked_add(1)
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let nil_word = self.nil_word;
        if wrapper.continuation.is_some()
            || wrapper.semantic_pair.identity != Some(admission.identity)
            || admission.fulfilled
            || admission.generation != wrapper.roots.wrapper_generation().get()
            || first_ordinal.checked_add(1) != Some(second_ordinal)
            || wrapper.semantic_pair.semantic_root_admission != Some(first_ordinal)
            || wrapper.semantic_pair.semantic_roots.len() != pair_end
            || !wrapper
                .semantic_pair
                .semantic_roots
                .get(first_ordinal..pair_end)
                .is_some_and(|slots| slots.len() == 2 && slots.iter().all(|slot| *slot == nil_word))
            || !wrapper
                .semantic_pair
                .semantics
                .expects_resident_semantic_root_pair(&admission.needs)
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        wrapper.semantic_pair.semantic_roots.truncate(first_ordinal);
        wrapper.semantic_pair.semantic_root_admission = None;
        Ok(())
    }

    /// Retire a newly admitted duplicate semantic-pair role from the tail.
    #[doc(hidden)]
    pub fn retire_resident_yielding_semantic_pair_duplicate_root(
        &mut self,
        duplicate_role: usize,
        canonical_role: usize,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let expected_duplicate = wrapper
            .semantic_pair
            .semantic_roots
            .len()
            .checked_add(1)
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if duplicate_role != expected_duplicate
            || duplicate_role < 2
            || canonical_role >= duplicate_role
            || wrapper.semantic_pair.semantic_root_admission.is_some()
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        wrapper.semantic_pair.semantic_roots.pop();
        Ok(())
    }

    /// Reserve the exact capacity requested by one unchanged comparison.
    #[doc(hidden)]
    pub fn reserve_resident_yielding_semantic_pair(
        &mut self,
        reservation: YieldingSemanticPairReservation,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let pair = &mut self
            .yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .semantic_pair;
        if pair.identity.is_none() || pair.semantic_root_admission.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let reserved = match reservation {
            YieldingSemanticPairReservation::Hash => {
                pair.semantics.try_reserve_pending_hash_capacity()
            }
            YieldingSemanticPairReservation::Pair => {
                pair.semantics.try_reserve_pending_pair_capacity()
            }
            YieldingSemanticPairReservation::ResidentIdentity => pair
                .semantics
                .try_reserve_pending_resident_identity_capacity(),
            YieldingSemanticPairReservation::Schedule => {
                pair.semantics.try_reserve_pending_map_schedule_capacity()
            }
        };
        reserved.map_err(|rejection| match rejection {
            dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation => {
                dreamvm_error::YieldingResumeFailure::Allocation
            }
            _ => dreamvm_error::YieldingResumeFailure::Projection,
        })
    }

    /// Retire one completed semantic comparison and every descendant root.
    #[doc(hidden)]
    pub fn finish_resident_yielding_semantic_pair(
        &mut self,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let pair = &mut self
            .yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .semantic_pair;
        if pair.identity.is_none() || pair.semantic_root_admission.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        pair.clear();
        Ok(())
    }

    /// Read one OTP portable-hash range from an exact retained root.
    #[doc(hidden)]
    pub fn resident_yielding_portable_hash_range(
        &self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<u64>, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        let mut result = None;
        let mut rejection = None;
        terms
            .with_term_ref(word, &mut |term| match term.as_number() {
                Ok(Some(dreamvm_term::RegionSetNumber::Small(value))) => {
                    result = u64::try_from(value)
                        .ok()
                        .filter(|value| (1..=(1u64 << 32)).contains(value));
                }
                Ok(Some(dreamvm_term::RegionSetNumber::BigInt(value))) => {
                    result = u64::try_from(value)
                        .ok()
                        .filter(|value| (1..=(1u64 << 32)).contains(value));
                }
                Ok(Some(dreamvm_term::RegionSetNumber::Float(_)) | None) => {}
                Err(error) => rejection = Some(error),
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;
        if rejection.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::Projection);
        }
        Ok(result)
    }

    /// Start or resume one bounded portable hash over an exact yielding root.
    #[doc(hidden)]
    pub fn start_or_resume_resident_yielding_portable_hash(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        source: dreamvm_error::YieldingRootId,
        algorithm: dreamvm_error::YieldingPortableHashAlgorithm,
        work_budget: usize,
    ) -> Result<ResidentYieldingPortableHashAdvance, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some()
            || wrapper.portable_hash.semantic_root_admission
            || work_budget == 0
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let identity = (source, algorithm);
        if wrapper.portable_hash.session.is_none() {
            if wrapper.portable_hash.identity.is_some() {
                return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
            }
            wrapper.ensure_root_unpinned(source)?;
            let source_word = wrapper.roots.take(source)?;
            let lower_algorithm = match algorithm {
                dreamvm_error::YieldingPortableHashAlgorithm::Hash2 => {
                    dreamvm_term::RegionSetPortableHashAlgorithm::Hash2
                }
                dreamvm_error::YieldingPortableHashAlgorithm::Legacy => {
                    dreamvm_term::RegionSetPortableHashAlgorithm::Legacy
                }
            };
            let session =
                match terms.start_portable_hash_session(lease, source_word, lower_algorithm) {
                    Ok(session) => session,
                    Err(_) => {
                        wrapper.roots.restore_taken(source, source_word)?;
                        return Err(dreamvm_error::YieldingResumeFailure::Projection);
                    }
                };
            wrapper.portable_hash.identity = Some(identity);
            wrapper.portable_hash.session = Some(session);
        } else if wrapper.portable_hash.identity != Some(identity) {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let session = wrapper
            .portable_hash
            .session
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        terms
            .refresh_portable_hash_session_after_collection(lease, session)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;
        match terms.advance_portable_hash_session(lease, session, work_budget) {
            Ok(progress) => Ok(ResidentYieldingPortableHashAdvance::Progress(progress)),
            Err(
                dreamvm_term::RegionSetPortableHashRejection::Unsupported
                | dreamvm_term::RegionSetPortableHashRejection::Hash(_),
            ) => Ok(ResidentYieldingPortableHashAdvance::Badarg),
            Err(dreamvm_term::RegionSetPortableHashRejection::Capacity) => {
                Err(dreamvm_error::YieldingResumeFailure::Allocation)
            }
            Err(_) => Err(dreamvm_error::YieldingResumeFailure::Projection),
        }
    }

    /// Reserve exactly the host capacity requested by the unchanged hash.
    #[doc(hidden)]
    pub fn reserve_resident_yielding_portable_hash(
        &mut self,
        need: dreamvm_term::RegionSetPortableHashCapacityNeed,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let hash = &mut self
            .yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .portable_hash;
        if hash.semantic_root_admission {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        hash.session
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .try_reserve_capacity(need)
            .map_err(|rejection| match rejection {
                dreamvm_term::RegionSetPortableHashRejection::Capacity => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })
    }

    /// Fulfill and bind an exact pending hash descendant without moving storage.
    #[doc(hidden)]
    pub fn with_resident_yielding_portable_hash_session<Error>(
        &mut self,
        source: dreamvm_error::YieldingRootId,
        algorithm: dreamvm_error::YieldingPortableHashAlgorithm,
        project: impl FnOnce(&mut dreamvm_term::RegionSetPortableHashSession) -> Result<(), Error>,
    ) -> Result<Result<(), Error>, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let (generation, _, _) = source.resident_parts();
        if wrapper.continuation.is_some()
            || generation != wrapper.roots.wrapper_generation()
            || wrapper.portable_hash.identity != Some((source, algorithm))
            || wrapper.portable_hash.semantic_root_admission
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let session = wrapper
            .portable_hash
            .session
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        wrapper.portable_hash.semantic_root_admission = true;
        let outcome = project(session);
        wrapper.portable_hash.semantic_root_admission = false;
        Ok(outcome)
    }

    /// Retire one terminal portable-hash session and all of its roots.
    #[doc(hidden)]
    pub fn finish_resident_yielding_portable_hash(
        &mut self,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let hash = &mut self
            .yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .portable_hash;
        if hash.identity.is_none() || hash.session.is_none() || hash.semantic_root_admission {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        hash.clear();
        Ok(())
    }

    /// Transfer one retained map root into a dynamically opened snapshot.
    #[doc(hidden)]
    pub fn open_resident_yielding_map_snapshot(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        map: dreamvm_error::YieldingRootId,
        direction: dreamvm_error::YieldingMapSnapshotDirection,
        role: dreamvm_error::YieldingMapSnapshotRole,
        order: dreamvm_error::YieldingMapSnapshotOrder,
    ) -> Result<Option<dreamvm_error::YieldingMapSnapshotId>, dreamvm_error::YieldingResumeFailure>
    {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let word = wrapper.roots.word(map)?;
        let is_map = scope
            .with_term_ref(word, |term| {
                term.class()
                    .map(|class| matches!(class, dreamvm_term::LexicalTermClass::Map { .. }))
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;
        if !is_map {
            return Ok(None);
        }
        wrapper
            .map_snapshots
            .open(map, direction, role, order)
            .map(Some)
    }

    /// Borrow one checked union terminal from the original retained map root.
    #[doc(hidden)]
    pub fn select_resident_yielding_map_iteration_run(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        map: dreamvm_error::YieldingRootId,
        path: [u64; 2],
        reverse: bool,
    ) -> Result<
        dreamvm_term::PreparedResidentMapIterationSelection,
        dreamvm_error::YieldingResumeFailure,
    > {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let wrapper = self.yielding_bif.as_ref().ok_or(Failure::InvalidRoot)?;
        let word = wrapper.roots.word(map)?;
        scope
            .with_term_ref(word, |term| term.prepare_map_iteration_run(path, reverse))
            .map_err(|_| Failure::Projection)?
            .map_err(|rejection| match rejection {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => Failure::Allocation,
                _ => Failure::Projection,
            })
    }

    /// Bind one selected physical association to the existing snapshot owner.
    /// Failure restores the unopened map seat without releasing its root.
    #[doc(hidden)]
    pub fn open_resident_yielding_map_iteration_entry(
        &mut self,
        map: dreamvm_error::YieldingRootId,
        run: &dreamvm_term::PreparedResidentMapIterationRun,
        member: usize,
    ) -> Result<dreamvm_error::YieldingMapSnapshotId, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(Failure::InvalidRoot)?;
        wrapper.roots.validate(map)?;
        let snapshot = wrapper.map_snapshots.open(
            map,
            dreamvm_error::YieldingMapSnapshotDirection::Forward,
            dreamvm_error::YieldingMapSnapshotRole::Association,
            dreamvm_error::YieldingMapSnapshotOrder::Representation,
        )?;
        let index = wrapper.map_snapshots.validate(snapshot)?;
        let slot = &mut wrapper.map_snapshots.slots[index];
        let configured = slot.semantics.configure_resident_map_iteration_entry(
            slot.generation.get(),
            0,
            run,
            member,
        );
        if let Err(rejection) = configured {
            let returned = wrapper.map_snapshots.retire(snapshot)?;
            debug_assert_eq!(returned, map);
            return Err(match rejection {
                dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation => {
                    Failure::Allocation
                }
                _ => Failure::Projection,
            });
        }
        Ok(snapshot)
    }

    /// Advance the source-free schedule for one resident yielding snapshot.
    #[doc(hidden)]
    pub fn start_or_resume_resident_yielding_map_snapshot(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        lease: &SchedulerTermLease,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        work_budget: usize,
    ) -> Result<
        dreamvm_term::PreparedResidentMapSnapshotProgress,
        dreamvm_error::YieldingResumeFailure,
    > {
        let module = self
            .dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::activated_module)
            .or(self.module.as_deref())
            .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
        let capability = module.lexical_semantic_capability();
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let snapshot_index = wrapper.map_snapshots.validate(snapshot)?;
        let slot = &mut wrapper.map_snapshots.slots[snapshot_index];
        if slot.semantic_root_admission.is_some()
            || slot.ready_entry.is_some()
            || slot.ready_has_more.is_some()
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let map = slot
            .map
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let map_word = wrapper.roots.word(map)?;
        let map_roots = [map_word];
        let direction = match slot.direction {
            dreamvm_error::YieldingMapSnapshotDirection::Forward => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Forward
            }
            dreamvm_error::YieldingMapSnapshotDirection::Reverse => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Reverse
            }
        };
        let role = match slot.role {
            dreamvm_error::YieldingMapSnapshotRole::Association => {
                dreamvm_term::RegionSetPersistentMapSnapshotRole::Association
            }
            dreamvm_error::YieldingMapSnapshotRole::Key => {
                dreamvm_term::RegionSetPersistentMapSnapshotRole::Key
            }
            dreamvm_error::YieldingMapSnapshotRole::Value => {
                dreamvm_term::RegionSetPersistentMapSnapshotRole::Value
            }
        };
        let progress = terms
            .start_or_resume_resident_map_snapshot(
                lease,
                slot.generation.get(),
                &mut slot.semantics,
                PreparedMapUpdateResidentRootSet::new(&map_roots, &slot.semantic_roots),
                &capability,
                0,
                slot.position,
                direction,
                role,
                slot.order,
                work_budget,
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;
        if let dreamvm_term::PreparedResidentMapSnapshotProgress::Ready {
            entry, has_more, ..
        } = &progress
        {
            slot.ready_entry = Some(*entry);
            slot.ready_has_more = Some(*has_more);
        }
        Ok(progress)
    }

    /// Whether one live snapshot has a fully prepared unpublished entry.
    #[doc(hidden)]
    pub fn resident_yielding_map_snapshot_is_ready(
        &self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let snapshot_index = wrapper.map_snapshots.validate(snapshot)?;
        let slot = &wrapper.map_snapshots.slots[snapshot_index];
        match (slot.ready_entry.is_some(), slot.ready_has_more.is_some()) {
            (false, false) => Ok(false),
            (true, true) => Ok(true),
            _ => Err(dreamvm_error::YieldingResumeFailure::InvalidRoot),
        }
    }

    /// Reserve one snapshot-owned semantic-root placeholder.
    #[doc(hidden)]
    pub fn prepare_resident_yielding_map_snapshot_semantic_root(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        need: PreparedMapUpdateResidentSemanticRootNeed,
    ) -> Result<YieldingMapSnapshotSemanticRootAdmission, dreamvm_error::YieldingResumeFailure>
    {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let snapshot_index = wrapper.map_snapshots.validate(snapshot)?;
        let slot = &mut wrapper.map_snapshots.slots[snapshot_index];
        let map = slot
            .map
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        wrapper.roots.validate(map)?;
        if slot.semantic_root_admission.is_some()
            || slot.ready_entry.is_some()
            || need.source_role() > slot.semantic_roots.len()
            || !slot.semantics.expects_resident_semantic_root(&need)
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        if slot.semantic_roots.len() == slot.semantic_roots.capacity() {
            slot.semantic_roots
                .try_reserve(1)
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        }
        let semantic_ordinal = slot.semantic_roots.len();
        slot.semantic_roots.push(self.nil_word);
        slot.semantic_root_admission = Some(semantic_ordinal);
        Ok(YieldingMapSnapshotSemanticRootAdmission {
            snapshot,
            generation: slot.generation.get(),
            semantic_ordinal,
            map,
            need,
            fulfilled: false,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Lend the exact snapshot source and pending nil tail for lexical projection.
    /// The callback may resolve a child without moving existing storage or roles.
    #[doc(hidden)]
    pub fn with_resident_yielding_map_snapshot_semantic_root_slots<Error>(
        &mut self,
        admission: &mut YieldingMapSnapshotSemanticRootAdmission,
        project: impl FnOnce(
            u64,
            usize,
            &PreparedMapUpdateResidentSemanticRootNeed,
            ProcessWord,
            &mut ProcessWord,
        ) -> Result<(), Error>,
    ) -> Result<Result<(), Error>, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let snapshot_index = wrapper.map_snapshots.validate(admission.snapshot)?;
        let map_source = wrapper.roots.word(admission.map)?;
        let slot = &mut wrapper.map_snapshots.slots[snapshot_index];
        if wrapper.continuation.is_some()
            || admission.fulfilled
            || slot.generation.get() != admission.generation
            || slot.map != Some(admission.map)
            || slot.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.semantic_ordinal.checked_add(1) != Some(slot.semantic_roots.len())
            || slot.ready_entry.is_some()
            || admission.need.source_role() > admission.semantic_ordinal
            || !slot
                .semantics
                .expects_resident_semantic_root(&admission.need)
            || slot.semantic_roots[admission.semantic_ordinal] != self.nil_word
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        // Role zero is the map; later roles name the existing semantic prefix.
        // The reserved tail cannot serve as its own source.
        let source_role = admission.need.source_role();
        let source = if source_role == 0 {
            map_source
        } else {
            slot.semantic_roots[source_role - 1]
        };
        let result = project(
            admission.generation,
            source_role,
            &admission.need,
            source,
            &mut slot.semantic_roots[admission.semantic_ordinal],
        );
        if result.is_ok() {
            admission.fulfilled = true;
        }
        Ok(result)
    }

    /// Bind one fulfilled snapshot semantic root to its unchanged schedule.
    #[doc(hidden)]
    pub fn finish_resident_yielding_map_snapshot_semantic_root(
        &mut self,
        admission: YieldingMapSnapshotSemanticRootAdmission,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let snapshot_index = wrapper.map_snapshots.validate(admission.snapshot)?;
        let slot = &mut wrapper.map_snapshots.slots[snapshot_index];
        if !admission.fulfilled
            || slot.generation.get() != admission.generation
            || slot.map != Some(admission.map)
            || slot.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.semantic_ordinal.checked_add(1) != Some(slot.semantic_roots.len())
            || !slot
                .semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        slot.semantics
            .bind_resident_semantic_root(
                &admission.need,
                admission
                    .semantic_ordinal
                    .checked_add(1)
                    .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?,
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;
        slot.semantic_root_admission = None;
        Ok(())
    }

    /// Retire one unfulfilled snapshot semantic-root placeholder.
    #[doc(hidden)]
    pub fn cancel_resident_yielding_map_snapshot_semantic_root(
        &mut self,
        admission: YieldingMapSnapshotSemanticRootAdmission,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let snapshot_index = wrapper.map_snapshots.validate(admission.snapshot)?;
        let slot = &mut wrapper.map_snapshots.slots[snapshot_index];
        if admission.fulfilled
            || slot.generation.get() != admission.generation
            || slot.map != Some(admission.map)
            || slot.semantic_root_admission != Some(admission.semantic_ordinal)
            || admission.semantic_ordinal.checked_add(1) != Some(slot.semantic_roots.len())
            || !slot
                .semantics
                .expects_resident_semantic_root(&admission.need)
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        slot.semantic_roots.pop();
        slot.semantic_root_admission = None;
        Ok(())
    }

    /// Retire a newly admitted duplicate snapshot role from the exact tail.
    #[doc(hidden)]
    pub fn retire_resident_yielding_map_snapshot_duplicate_root(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        duplicate_role: usize,
        canonical_role: usize,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let snapshot_index = wrapper.map_snapshots.validate(snapshot)?;
        let slot = &mut wrapper.map_snapshots.slots[snapshot_index];
        if duplicate_role == 0
            || canonical_role >= duplicate_role
            || duplicate_role != slot.semantic_roots.len()
            || slot.semantic_root_admission.is_some()
        {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        slot.semantic_roots.pop();
        Ok(())
    }

    /// Reserve the exact capacity requested by one snapshot schedule.
    #[doc(hidden)]
    pub fn reserve_resident_yielding_map_snapshot(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        reservation: YieldingMapSnapshotReservation,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let snapshot_index = wrapper.map_snapshots.validate(snapshot)?;
        let slot = &mut wrapper.map_snapshots.slots[snapshot_index];
        let reserved = match reservation {
            YieldingMapSnapshotReservation::Pair => {
                slot.semantics.try_reserve_pending_pair_capacity()
            }
            YieldingMapSnapshotReservation::ResidentIdentity => slot
                .semantics
                .try_reserve_pending_resident_identity_capacity(),
            YieldingMapSnapshotReservation::Schedule => {
                slot.semantics.try_reserve_pending_map_schedule_capacity()
            }
        };
        reserved.map_err(|rejection| match rejection {
            dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation => {
                dreamvm_error::YieldingResumeFailure::Allocation
            }
            _ => dreamvm_error::YieldingResumeFailure::Projection,
        })
    }

    /// Hash one retained yielding root under exact BEAM semantics.
    #[doc(hidden)]
    pub fn resident_yielding_root_hash(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<u64, dreamvm_error::YieldingResumeFailure> {
        let word = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .word(root)?;
        scope
            .with_term_ref(word, |term| term.exact_hash())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
            .map_err(|error| match error {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })
    }

    /// Retain one tuple element in a newly reserved slab slot.
    #[doc(hidden)]
    pub fn retain_resident_yielding_tuple_element(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        tuple: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let output = wrapper.roots.retain(tuple)?;
        let tuple_word = wrapper.roots.word(tuple)?;
        let projected = {
            let output_slot = wrapper.roots.word_mut(output)?;
            scope.project_tuple_element_into(tuple_word, index, output_slot)
        };
        match projected {
            Ok(true) => Ok(output),
            Ok(false) | Err(_) => {
                wrapper.roots.release(output)?;
                Err(dreamvm_error::YieldingResumeFailure::Projection)
            }
        }
    }

    /// Retain the original key tuple of a checked Flat map in a slab slot.
    #[doc(hidden)]
    pub fn retain_resident_yielding_flat_map_keys(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        map: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_error::YieldingRootId>, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let output = wrapper.roots.retain(map)?;
        let map_word = wrapper.roots.word(map)?;
        let projected = {
            let output_slot = wrapper.roots.word_mut(output)?;
            scope.project_flat_map_keys_into(map_word, output_slot)
        };
        match projected {
            Ok(true) => Ok(Some(output)),
            Ok(false) => {
                wrapper.roots.release(output)?;
                Ok(None)
            }
            Err(_) => {
                wrapper.roots.release(output)?;
                Err(dreamvm_error::YieldingResumeFailure::Projection)
            }
        }
    }

    /// Retain another slab slot containing one current resident value.
    #[doc(hidden)]
    pub fn retain_resident_yielding_root(
        &mut self,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.yielding_bif
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots
            .retain(source)
    }

    /// Release one selected yielding root without allocation.
    #[doc(hidden)]
    pub fn release_resident_yielding_root(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        wrapper.ensure_root_unpinned(root)?;
        wrapper.roots.release(root)
    }

    /// Capture a selected cohort as opaque transaction-local pins.
    ///
    /// Generations validate before any projection. The slab keeps every source
    /// live until the same stopped term transaction publishes its result.
    /// Pin storage reserves fallibly for the validated cohort's actual length.
    #[doc(hidden)]
    pub fn pin_resident_yielding_roots(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<Vec<dreamvm_term::RegionSetPinnedTerm>, dreamvm_error::YieldingResumeFailure> {
        let slab = &self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots;
        for root in roots {
            slab.validate(*root)?;
        }
        let mut pins = Vec::new();
        pins.try_reserve_exact(roots.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        for root in roots {
            let word = slab.word(*root)?;
            let pin = scope
                .with_term_ref(word, |value| {
                    dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
                })
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Projection)?;
            pins.push(pin);
        }
        Ok(pins)
    }

    /// Physical root and snapshot slots examined by complete-root traversal.
    #[doc(hidden)]
    pub fn resident_yielding_root_storage_extent(
        &self,
    ) -> Result<usize, dreamvm_error::YieldingResumeFailure> {
        let holder = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        Ok(holder
            .roots
            .storage_extent()
            .saturating_add(holder.map_snapshots.slots.len()))
    }

    /// Physical yielding slots visited by a complete running root inventory.
    ///
    /// An absent yielding holder contributes no storage. A present holder
    /// includes vacant root and snapshot slots examined during traversal.
    #[doc(hidden)]
    pub fn optional_resident_yielding_root_storage_extent(&self) -> usize {
        self.yielding_bif.as_ref().map_or(0, |holder| {
            holder
                .roots
                .storage_extent()
                .saturating_add(holder.map_snapshots.slots.len())
        })
    }

    /// Validate retained yielding roots without building an ordinal mapping.
    ///
    /// Checks the current holder and each root's wrapper generation, slot
    /// generation and occupied state in slice order. No roots are consumed or
    /// changed, and no term projection or storage reservation is performed.
    ///
    /// # Errors
    ///
    /// Returns `InvalidRoot` if the holder is absent or any root is foreign,
    /// released or stale.
    #[doc(hidden)]
    pub fn validate_resident_yielding_roots(
        &self,
        roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let slab = &self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots;
        for root in roots {
            slab.validate(*root)?;
        }
        Ok(())
    }

    /// Translate continuation-local root IDs into their category ordinals.
    ///
    /// This is the sole bridge into the scheduler's verified category-major
    /// RootInventory. It validates every ID before returning any mapping and
    /// exact-boxes the transient ordinal cohort.
    #[doc(hidden)]
    pub fn resident_yielding_root_category_ordinals(
        &self,
        roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<Box<[usize]>, dreamvm_error::YieldingResumeFailure> {
        let slab = &self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?
            .roots;
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(roots.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        for root in roots {
            ordinals.push(slab.category_ordinal(*root)?);
        }
        if ordinals.capacity() != roots.len() {
            return Err(dreamvm_error::YieldingResumeFailure::Allocation);
        }
        Ok(ordinals.into_boxed_slice())
    }

    /// Return the ordinary lexical BIF row and retained original arguments
    /// paired with this yielding continuation.
    #[doc(hidden)]
    pub fn resident_yielding_bif_origin(
        &self,
    ) -> Option<(BifRef, &[dreamvm_error::YieldingRootId])> {
        self.yielding_bif
            .as_ref()?
            .origin
            .as_ref()
            .map(|origin| (origin.bif, origin.arguments.as_ref()))
    }

    /// Project the current trap export only for a suspended BIF call.
    /// Inline opcode origins retain their exception arguments but no export
    /// frame for scheduling. Projection never changes the retained origin.
    #[doc(hidden)]
    pub fn resident_yielding_bif_scheduling_mfa(&self) -> Option<erly_symbols::Mfa> {
        let holder = self.yielding_bif.as_ref()?;
        let origin = holder.origin.as_ref()?;
        match origin.site {
            ResidentStatelessBifSite::Bif | ResidentStatelessBifSite::GcBif => return None,
            ResidentStatelessBifSite::CallExt
            | ResidentStatelessBifSite::CallExtOnly
            | ResidentStatelessBifSite::TailApply
            | ResidentStatelessBifSite::NifStartBifIntercept => {}
        }
        let entry = self
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(origin.bif))
            .expect("a resident yielding BIF retains its original dispatch row");
        Some(erly_symbols::Mfa {
            module: erly_symbols::Atom::from_utf8(entry.module.as_bytes())
                .expect("the registered BIF module is a canonical atom"),
            function: erly_symbols::Atom::from_utf8(entry.function.as_bytes())
                .expect("the registered BIF function is a canonical atom"),
            arity: if origin.trapped {
                origin.trap_arity.unwrap_or(entry.arity)
            } else {
                entry.arity
            },
        })
    }

    /// Prepare OTP's private `erlang:memory_1/2` improper-tail trace.
    ///
    /// The qualified `memory/1` BIF replaces the preloaded wrapper. Its
    /// continuation supplies only the retained tail and one source-free
    /// snapshot; this owner reconstructs the private helper's argument frame,
    /// its recursive arity frame, the wrapper frame, and the live caller stack.
    ///
    /// # Errors
    ///
    /// Returns a typed refusal for a foreign BIF origin, absent current
    /// dispatch, or failure to prepare the unchanged destination-only plan.
    #[doc(hidden)]
    pub fn prepare_memory_function_clause_plan(
        &self,
        record: dreamvm_error::YieldingMemoryRecord,
    ) -> Result<PreparedTermBuildPlan, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure;

        let (bif, arguments) = self
            .resident_yielding_bif_origin()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let entry = self
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(bif))
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if entry.module != "erlang"
            || entry.function != "memory"
            || entry.arity != 1
            || entry.visibility != dreamvm_bif_traits::BifVisibility::Public
            || entry.native_impl != "dreamvm-bif-erlang"
            || arguments.len() != 1
        {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let current = self
            .dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::dispatch_borrow)
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let cap = dreamvm_bif_erlang::vm_registries::spawn_defaults_snapshot()
            .backtrace_depth
            .max(1);
        // The private helper retains one recursive arity frame, regardless
        // of the length of the validated prefix. OTP 29's preloaded wrapper
        // contributes the third frame before the actual caller.
        let prefix_len = 3.min(cap);
        let omit_raise_site = matches!(
            current.instructions.get(self.ip),
            Some(
                dreamvm_ir::Instruction::CallExtOnly { .. }
                    | dreamvm_ir::Instruction::ApplyLast { .. }
                    | dreamvm_ir::Instruction::CallFunLast { .. }
                    | dreamvm_ir::Instruction::CallFun2Last { .. }
            )
        );
        let frames = self
            .resident_stacktrace_frames(&current, omit_raise_site, cap.saturating_sub(prefix_len))
            .map_err(|_| YieldingResumeFailure::Build)?;
        PreparedTermBuildPlan::build(1, move |builder, roots| {
            let tail = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let memory = builder.atom(Atom::known("memory"))?;
            let total = builder.unsigned_integer(record.total)?;
            let processes = builder.unsigned_integer(record.processes)?;
            let processes_used = builder.unsigned_integer(record.processes_used)?;
            let system = builder.unsigned_integer(record.system)?;
            let atom = builder.unsigned_integer(record.atom)?;
            let atom_used = builder.unsigned_integer(record.atom_used)?;
            let binary = builder.unsigned_integer(record.binary)?;
            let code = builder.unsigned_integer(record.code)?;
            let ets = builder.unsigned_integer(record.ets)?;
            let record = builder.tuple(&[
                memory,
                total,
                processes,
                processes_used,
                system,
                atom,
                atom_used,
                binary,
                code,
                ets,
            ])?;
            let mut stack = builder.nil()?;
            for frame in frames.iter().rev() {
                let module = builder.atom(frame.module.clone())?;
                let function = builder.atom(frame.function.clone())?;
                let arity = builder.small(frame.arity)?;
                let mut location = builder.nil()?;
                if let Some(file) = frame.file.as_ref() {
                    let line_key = builder.atom(Atom::known("line"))?;
                    let line = builder.small(i64::from(frame.line))?;
                    let line_row = builder.tuple(&[line_key, line])?;
                    location = builder.cons(line_row, location)?;
                    let mut chars = builder.nil()?;
                    for character in file.chars().rev() {
                        let character = builder.small(i64::from(u32::from(character)))?;
                        chars = builder.cons(character, chars)?;
                    }
                    let file_key = builder.atom(Atom::known("file"))?;
                    let file_row = builder.tuple(&[file_key, chars])?;
                    location = builder.cons(file_row, location)?;
                }
                let frame = builder.tuple(&[module, function, arity, location])?;
                stack = builder.cons(frame, stack)?;
            }
            for ordinal in (0..prefix_len).rev() {
                let module = builder.atom(Atom::known("erlang"))?;
                let function = builder.atom(Atom::known(if ordinal == 2 {
                    "memory"
                } else {
                    "memory_1"
                }))?;
                let args_or_arity = if ordinal == 0 {
                    let nil = builder.nil()?;
                    let args = builder.cons(record, nil)?;
                    builder.cons(tail, args)?
                } else {
                    builder.small(if ordinal == 1 { 2 } else { 1 })?
                };
                let location = builder.nil()?;
                let frame = builder.tuple(&[module, function, args_or_arity, location])?;
                stack = builder.cons(frame, stack)?;
            }
            let reason = builder.atom(Atom::known("function_clause"))?;
            let roles = builder.tuple(&[reason, stack])?;
            builder.select_result(roles)
        })
        .map_err(|_| YieldingResumeFailure::Build)
    }

    /// Prepare the classic statistics parser's qualified improper-tail stack.
    ///
    /// The argument failure uses the original socket and Stats roles; an
    /// improper-list failure uses one exact retained tail role. The `prim_inet`
    /// prefix follows its preloaded parser: one failing `enc_stats/1` argument
    /// frame, one recursive frame per validated name, then `encode_stats/1`
    /// and `getstat/2`. These pinned preloaded frames carry no line locations.
    /// The remaining frames come from the same canonical execution owners as
    /// ordinary exception unwind and share its configured backtrace bound.
    ///
    /// # Errors
    ///
    /// Returns a typed refusal for a foreign origin, missing current dispatch,
    /// or failure to prepare the unchanged destination-only plan.
    #[doc(hidden)]
    pub fn prepare_inet_stats_function_clause_plan(
        &self,
        kind: dreamvm_error::InetStatsFunctionClauseKind,
    ) -> Result<PreparedTermBuildPlan, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{InetStatsFunctionClauseKind, YieldingResumeFailure};
        let (bif, arguments) = self
            .resident_yielding_bif_origin()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let entry = self
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(bif))
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if entry.module != "inet"
            || entry.function != "getstat"
            || !matches!(entry.arity, 1 | 2)
            || entry.visibility != dreamvm_bif_traits::BifVisibility::Public
            || entry.native_impl != "dreamvm-bif-inet"
            || usize::try_from(entry.arity).ok() != Some(arguments.len())
            || matches!(kind, InetStatsFunctionClauseKind::ImproperTail { .. }) && entry.arity != 2
        {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let current = self
            .dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::dispatch_borrow)
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let cap = dreamvm_bif_erlang::vm_registries::spawn_defaults_snapshot()
            .backtrace_depth
            .max(1);
        let (root_count, prefix_len) = match kind {
            InetStatsFunctionClauseKind::Argument => (2, 1),
            InetStatsFunctionClauseKind::ImproperTail { encoded_names } => {
                (1, encoded_names.saturating_add(3).min(cap))
            }
        };
        let omit_raise_site = matches!(
            current.instructions.get(self.ip),
            Some(
                dreamvm_ir::Instruction::CallExtOnly { .. }
                    | dreamvm_ir::Instruction::ApplyLast { .. }
                    | dreamvm_ir::Instruction::CallFunLast { .. }
                    | dreamvm_ir::Instruction::CallFun2Last { .. }
            )
        );
        let frames = self
            .resident_stacktrace_frames(&current, omit_raise_site, cap.saturating_sub(prefix_len))
            .map_err(|_| YieldingResumeFailure::Build)?;
        PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let tail = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let mut stack = builder.nil()?;
            for frame in frames.iter().rev() {
                let module = builder.atom(frame.module.clone())?;
                let function = builder.atom(frame.function.clone())?;
                let arity = builder.small(frame.arity)?;
                let mut location = builder.nil()?;
                if let Some(file) = frame.file.as_ref() {
                    let line_key = builder.atom(Atom::known("line"))?;
                    let line = builder.small(i64::from(frame.line))?;
                    let line_row = builder.tuple(&[line_key, line])?;
                    location = builder.cons(line_row, location)?;
                    let mut chars = builder.nil()?;
                    for character in file.chars().rev() {
                        let character = builder.small(i64::from(u32::from(character)))?;
                        chars = builder.cons(character, chars)?;
                    }
                    let file_key = builder.atom(Atom::known("file"))?;
                    let file_row = builder.tuple(&[file_key, chars])?;
                    location = builder.cons(file_row, location)?;
                }
                let frame = builder.tuple(&[module, function, arity, location])?;
                stack = builder.cons(frame, stack)?;
            }
            // prim_inet.erl enc_stats/1 constructs each cons after the recursive
            // call. Unlike tail delegation in inet:getstat/2, these frames stay.
            for ordinal in (0..prefix_len).rev() {
                let module = builder.atom(Atom::known("prim_inet"))?;
                let (name, arity) = match kind {
                    InetStatsFunctionClauseKind::Argument => ("getstat", 2),
                    InetStatsFunctionClauseKind::ImproperTail { encoded_names } => {
                        if ordinal <= encoded_names {
                            ("enc_stats", 1)
                        } else if ordinal == encoded_names.saturating_add(1) {
                            ("encode_stats", 1)
                        } else {
                            ("getstat", 2)
                        }
                    }
                };
                let function = builder.atom(Atom::known(name))?;
                let args_or_arity = if ordinal == 0 {
                    let nil = builder.nil()?;
                    match kind {
                        InetStatsFunctionClauseKind::Argument => {
                            let stats = builder.existing(
                                roots
                                    .get(1)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?;
                            let stats_args = builder.cons(stats, nil)?;
                            builder.cons(tail, stats_args)?
                        }
                        InetStatsFunctionClauseKind::ImproperTail { .. } => {
                            builder.cons(tail, nil)?
                        }
                    }
                } else {
                    builder.small(arity)?
                };
                let location = builder.nil()?;
                let frame = builder.tuple(&[module, function, args_or_arity, location])?;
                stack = builder.cons(frame, stack)?;
            }
            let reason = builder.atom(Atom::known("function_clause"))?;
            let roles = builder.tuple(&[reason, stack])?;
            builder.select_result(roles)
        })
        .map_err(|_| YieldingResumeFailure::Build)
    }

    /// Prepare the exact prim_inet option parser stack at a qualified origin.
    ///
    /// # Errors
    /// Returns a source-preserving build refusal or an invalid native origin.
    #[doc(hidden)]
    pub fn prepare_inet_options_function_clause_plan(
        &self,
        kind: dreamvm_error::InetOptionsFunctionClauseKind,
        encoded_arities: &[u8],
    ) -> Result<PreparedTermBuildPlan, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{InetOptionsFunctionClauseKind, YieldingResumeFailure};
        let (bif, arguments) = self
            .resident_yielding_bif_origin()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let entry = self
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(bif))
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if !matches!(entry.module, "inet" | "prim_inet")
            || entry.function != "getopts"
            || entry.arity != 2
            || entry.visibility != dreamvm_bif_traits::BifVisibility::Public
            || entry.native_impl != "dreamvm-bif-inet"
            || usize::try_from(entry.arity).ok() != Some(arguments.len())
        {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let wrapper_frames = usize::from(entry.module == "inet");
        let current = self
            .dispatch_module
            .as_ref()
            .map(ExecutionModuleOwner::dispatch_borrow)
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let cap = dreamvm_bif_erlang::vm_registries::spawn_defaults_snapshot()
            .backtrace_depth
            .max(1);
        // Only encoder frames retained by the configured trace bound are read.
        // Earlier omitted frames cannot affect this source-defined prefix.
        if encoded_arities
            .iter()
            .rev()
            .take(cap.saturating_sub(1))
            .any(|arity| !matches!(arity, 2 | 3))
        {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let (root_count, prefix_len) = match kind {
            InetOptionsFunctionClauseKind::Argument => (2, (1 + wrapper_frames).min(cap)),
            InetOptionsFunctionClauseKind::ImproperTail => (
                1,
                encoded_arities
                    .len()
                    .saturating_add(3 + wrapper_frames)
                    .min(cap),
            ),
        };
        let omit_raise_site = matches!(
            current.instructions.get(self.ip),
            Some(
                dreamvm_ir::Instruction::CallExtOnly { .. }
                    | dreamvm_ir::Instruction::ApplyLast { .. }
                    | dreamvm_ir::Instruction::CallFunLast { .. }
                    | dreamvm_ir::Instruction::CallFun2Last { .. }
            )
        );
        let frames = self
            .resident_stacktrace_frames(&current, omit_raise_site, cap.saturating_sub(prefix_len))
            .map_err(|_| YieldingResumeFailure::Build)?;
        PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let tail = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let mut stack = builder.nil()?;
            for frame in frames.iter().rev() {
                let module = builder.atom(frame.module.clone())?;
                let function = builder.atom(frame.function.clone())?;
                let arity = builder.small(frame.arity)?;
                let mut location = builder.nil()?;
                if let Some(file) = frame.file.as_ref() {
                    let line_key = builder.atom(Atom::known("line"))?;
                    let line = builder.small(i64::from(frame.line))?;
                    let line_row = builder.tuple(&[line_key, line])?;
                    location = builder.cons(line_row, location)?;
                    let mut chars = builder.nil()?;
                    for character in file.chars().rev() {
                        let character = builder.small(i64::from(u32::from(character)))?;
                        chars = builder.cons(character, chars)?;
                    }
                    let file_key = builder.atom(Atom::known("file"))?;
                    let file_row = builder.tuple(&[file_key, chars])?;
                    location = builder.cons(file_row, location)?;
                }
                let frame = builder.tuple(&[module, function, arity, location])?;
                stack = builder.cons(frame, stack)?;
            }
            // enc_opts delegates tail-wise to its 2/3-argument encoder,
            // which retains its continuation while the next list cell encodes.
            for ordinal in (0..prefix_len).rev() {
                let (module, name, arity) = match kind {
                    InetOptionsFunctionClauseKind::Argument => {
                        if ordinal == 0 {
                            ("prim_inet", "getopts", 2)
                        } else {
                            ("inet", "getopts", 2)
                        }
                    }
                    InetOptionsFunctionClauseKind::ImproperTail => {
                        if ordinal == 0 {
                            ("prim_inet", "enc_opts", 1)
                        } else if ordinal <= encoded_arities.len() {
                            (
                                "prim_inet",
                                "enc_opts",
                                i64::from(encoded_arities[encoded_arities.len() - ordinal]),
                            )
                        } else if ordinal == encoded_arities.len().saturating_add(1) {
                            ("prim_inet", "encode_opts", 1)
                        } else if ordinal == encoded_arities.len().saturating_add(2) {
                            ("prim_inet", "getopts", 2)
                        } else {
                            ("inet", "getopts", 2)
                        }
                    }
                };
                let inet_wrapper = module == "inet";
                let module = builder.atom(Atom::known(module))?;
                let function = builder.atom(Atom::known(name))?;
                let args_or_arity = if ordinal == 0 {
                    let nil = builder.nil()?;
                    match kind {
                        InetOptionsFunctionClauseKind::Argument => {
                            let stats = builder.existing(
                                roots
                                    .get(1)
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                            )?;
                            let stats_args = builder.cons(stats, nil)?;
                            builder.cons(tail, stats_args)?
                        }
                        InetOptionsFunctionClauseKind::ImproperTail => builder.cons(tail, nil)?,
                    }
                } else {
                    builder.small(arity)?
                };
                let mut location = builder.nil()?;
                if inet_wrapper {
                    // This qualified native entry replaces the pinned OTP
                    // 29.0.5 inet:getopts/2 wrapper, whose prim_inet call is
                    // inet.erl:1623. The wrapper need not be activated, so no
                    // loaded generation can supply this synthetic frame's
                    // line map. Keep its source-defined location, while the
                    // ordinary caller frames above use their actual owners.
                    let line_key = builder.atom(Atom::known("line"))?;
                    let line = builder.small(1623)?;
                    let line_row = builder.tuple(&[line_key, line])?;
                    location = builder.cons(line_row, location)?;
                    let mut file = builder.nil()?;
                    for character in "inet.erl".chars().rev() {
                        let character = builder.small(i64::from(u32::from(character)))?;
                        file = builder.cons(character, file)?;
                    }
                    let file_key = builder.atom(Atom::known("file"))?;
                    let file_row = builder.tuple(&[file_key, file])?;
                    location = builder.cons(file_row, location)?;
                }
                let frame = builder.tuple(&[module, function, args_or_arity, location])?;
                stack = builder.cons(frame, stack)?;
            }
            let reason = builder.atom(Atom::known("function_clause"))?;
            let roles = builder.tuple(&[reason, stack])?;
            builder.select_result(roles)
        })
        .map_err(|_| YieldingResumeFailure::Build)
    }

    /// Select a scalar representation prefix before per-entry semantic
    /// root admission. A missing prefix leaves the ordinary step untouched.
    #[doc(hidden)]
    pub fn prepare_resident_yielding_map_snapshot_batch(
        &self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        accumulator: dreamvm_error::YieldingRootId,
        limit: usize,
    ) -> Result<Option<PreparedYieldingMapSnapshotBatch>, dreamvm_error::YieldingResumeFailure>
    {
        let wrapper = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let index = wrapper.map_snapshots.validate(snapshot)?;
        wrapper.roots.validate(accumulator)?;
        let slot = &wrapper.map_snapshots.slots[index];
        let map = slot
            .map
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        wrapper.roots.validate(map)?;
        if map == accumulator {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        if slot.order != dreamvm_term::PreparedResidentMapSnapshotOrder::Representation
            || slot.role == dreamvm_error::YieldingMapSnapshotRole::Association
            || slot.semantic_root_admission.is_some()
            || slot.ready_entry.is_some()
            || slot.ready_has_more.is_some()
        {
            return Ok(None);
        }
        let direction = match slot.direction {
            dreamvm_error::YieldingMapSnapshotDirection::Forward => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Forward
            }
            dreamvm_error::YieldingMapSnapshotDirection::Reverse => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Reverse
            }
        };
        let batch = slot
            .semantics
            .prepare_scalar_snapshot_batch(
                slot.generation.get(),
                0,
                slot.position,
                direction,
                match slot.role {
                    dreamvm_error::YieldingMapSnapshotRole::Key => {
                        dreamvm_term::RegionSetPersistentMapSnapshotRole::Key
                    }
                    dreamvm_error::YieldingMapSnapshotRole::Value => {
                        dreamvm_term::RegionSetPersistentMapSnapshotRole::Value
                    }
                    dreamvm_error::YieldingMapSnapshotRole::Association => {
                        unreachable!("batch role checked above")
                    }
                },
                limit,
            )
            .map_err(|failure| match failure {
                dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Projection,
            })?;
        Ok(batch.map(|batch| PreparedYieldingMapSnapshotBatch {
            snapshot,
            map,
            accumulator,
            position: slot.position,
            planned_associations: batch.len(),
            batch: Some(batch),
            _thread_bound: core::marker::PhantomData,
        }))
    }

    /// Mint the infallible publication partition after one committed scalar
    /// prefix. No child roles or ready-entry state changed in this path.
    #[doc(hidden)]
    pub fn resident_yielding_map_snapshot_batch_result_partition(
        &mut self,
        prepared: PreparedYieldingMapSnapshotBatch,
        associations: usize,
        batch: dreamvm_term::PreparedResidentScalarSnapshotBatch,
    ) -> YieldingMapSnapshotBatchResultPartition<'_> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .expect("a prepared batch retains its yielding wrapper");
        let index = wrapper
            .map_snapshots
            .validate(prepared.snapshot)
            .expect("a prepared batch retains its exact snapshot");
        let _accumulator_index = wrapper
            .roots
            .validate(prepared.accumulator)
            .expect("a prepared batch retains its exact accumulator");
        let slot = &mut wrapper.map_snapshots.slots[index];
        assert_eq!(slot.map, Some(prepared.map));
        assert_eq!(slot.position, prepared.position);
        assert_ne!(
            slot.role,
            dreamvm_error::YieldingMapSnapshotRole::Association
        );
        assert_eq!(
            slot.order,
            dreamvm_term::PreparedResidentMapSnapshotOrder::Representation
        );
        assert!(slot.semantic_root_admission.is_none());
        assert!(slot.ready_entry.is_none() && slot.ready_has_more.is_none());
        assert!(associations > 0 && associations <= prepared.planned_associations());
        let next_position = prepared
            .position
            .checked_add(associations)
            .expect("a prepared batch position is bounded by its schedule");
        let result = wrapper
            .roots
            .word_mut(prepared.accumulator)
            .expect("a prepared batch retains its accumulator");
        YieldingMapSnapshotBatchResultPartition {
            result,
            semantics: &mut slot.semantics,
            batch: Some(batch),
            associations,
            position: &mut slot.position,
            next_position,
            published: false,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Validate one opaque map snapshot and its exact accumulator before the
    /// scheduler enters complete RootInventory.
    #[doc(hidden)]
    pub fn prepare_resident_yielding_map_snapshot_step(
        &self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        accumulator: dreamvm_error::YieldingRootId,
    ) -> Result<PreparedYieldingMapSnapshotStep, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let snapshot_index = wrapper.map_snapshots.validate(snapshot)?;
        wrapper.roots.validate(accumulator)?;
        let slot = &wrapper.map_snapshots.slots[snapshot_index];
        let map = slot
            .map
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        wrapper.roots.validate(map)?;
        if map == accumulator {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let entry = slot
            .ready_entry
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let has_more = slot
            .ready_has_more
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        let term_direction = match slot.direction {
            dreamvm_error::YieldingMapSnapshotDirection::Forward => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Forward
            }
            dreamvm_error::YieldingMapSnapshotDirection::Reverse => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Reverse
            }
        };
        let retire_snapshot_root = slot.order
            == dreamvm_term::PreparedResidentMapSnapshotOrder::Representation
            && slot.role != dreamvm_error::YieldingMapSnapshotRole::Association
            && slot.semantics.can_retire_snapshot_root(
                0,
                slot.position,
                term_direction,
                match slot.role {
                    dreamvm_error::YieldingMapSnapshotRole::Key => {
                        dreamvm_term::RegionSetPersistentMapSnapshotRole::Key
                    }
                    dreamvm_error::YieldingMapSnapshotRole::Value => {
                        dreamvm_term::RegionSetPersistentMapSnapshotRole::Value
                    }
                    dreamvm_error::YieldingMapSnapshotRole::Association => {
                        unreachable!("scalar retirement excludes associations")
                    }
                },
                entry,
                slot.semantic_roots.len(),
            );
        Ok(PreparedYieldingMapSnapshotStep {
            snapshot,
            map,
            accumulator,
            entry,
            position: slot.position,
            has_more,
            direction: slot.direction,
            role: slot.role,
            retire_snapshot_root,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Pin the exact ready snapshot inputs and accumulator for a nonmoving build.
    /// The ready snapshot remains unpublished until its existing result
    /// partition commits the result and cursor together.
    #[doc(hidden)]
    pub fn pin_resident_yielding_map_snapshot_inputs(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        prepared: &PreparedYieldingMapSnapshotStep,
    ) -> Result<Vec<dreamvm_term::RegionSetPinnedTerm>, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let current = self
            .prepare_resident_yielding_map_snapshot_step(prepared.snapshot, prepared.accumulator)?;
        if current.map != prepared.map
            || current.entry != prepared.entry
            || current.position != prepared.position
            || current.has_more != prepared.has_more
            || current.direction != prepared.direction
            || current.role != prepared.role
            || current.retire_snapshot_root != prepared.retire_snapshot_root
        {
            return Err(Failure::InvalidRoot);
        }
        let wrapper = self.yielding_bif.as_ref().ok_or(Failure::InvalidRoot)?;
        let snapshot_index = wrapper.map_snapshots.validate(prepared.snapshot)?;
        let slot = &wrapper.map_snapshots.slots[snapshot_index];
        if slot.semantic_root_admission.is_some() {
            return Err(Failure::InvalidRoot);
        }
        let rooted = |role: Option<usize>| {
            role.and_then(|role| role.checked_sub(1))
                .and_then(|index| slot.semantic_roots.get(index))
                .copied()
                .ok_or(Failure::InvalidRoot)
        };
        let accumulator = wrapper.roots.word(prepared.accumulator)?;
        let inputs = match current.role {
            dreamvm_error::YieldingMapSnapshotRole::Association => [
                Some(rooted(current.entry.key_role())?),
                Some(rooted(current.entry.value_role())?),
                Some(accumulator),
            ],
            dreamvm_error::YieldingMapSnapshotRole::Key => [
                Some(rooted(current.entry.key_role())?),
                Some(accumulator),
                None,
            ],
            dreamvm_error::YieldingMapSnapshotRole::Value => [
                Some(rooted(current.entry.value_role())?),
                Some(accumulator),
                None,
            ],
        };
        let mut pins = Vec::new();
        pins.try_reserve_exact(inputs.iter().flatten().count())
            .map_err(|_| Failure::Allocation)?;
        for word in inputs.into_iter().flatten() {
            let pin = scope
                .with_term_ref(word, |value| {
                    dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
                })
                .map_err(|_| Failure::Projection)?
                .map_err(|_| Failure::Projection)?;
            pins.push(pin);
        }
        Ok(pins)
    }

    /// Revalidate one precommit snapshot token and mint the mandatory
    /// allocation-free publication partition after the heap commit.
    #[doc(hidden)]
    pub fn resident_yielding_map_snapshot_result_partition(
        &mut self,
        prepared: PreparedYieldingMapSnapshotStep,
    ) -> YieldingMapSnapshotResultPartition<'_> {
        let wrapper = self
            .yielding_bif
            .as_deref_mut()
            .expect("a prepared map snapshot retains its resident wrapper");
        let snapshot_index = wrapper
            .map_snapshots
            .validate(prepared.snapshot)
            .expect("a prepared map snapshot retains its exact snapshot slot");
        let _accumulator_index = wrapper
            .roots
            .validate(prepared.accumulator)
            .expect("a prepared map snapshot retains its exact accumulator");
        let snapshot_slot = &mut wrapper.map_snapshots.slots[snapshot_index];
        assert_eq!(snapshot_slot.map, Some(prepared.map));
        assert_eq!(snapshot_slot.direction, prepared.direction);
        assert_eq!(snapshot_slot.role, prepared.role);
        assert_eq!(snapshot_slot.position, prepared.position);
        assert_eq!(snapshot_slot.ready_entry, Some(prepared.entry));
        assert_eq!(snapshot_slot.ready_has_more, Some(prepared.has_more));
        let next_position = prepared
            .position
            .checked_add(1)
            .expect("a prepared map snapshot position remains bounded");
        let result = wrapper
            .roots
            .word_mut(prepared.accumulator)
            .expect("a prepared map accumulator remains occupied");
        let direction = match prepared.direction {
            dreamvm_error::YieldingMapSnapshotDirection::Forward => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Forward
            }
            dreamvm_error::YieldingMapSnapshotDirection::Reverse => {
                dreamvm_term::RegionSetPersistentMapSnapshotDirection::Reverse
            }
        };
        YieldingMapSnapshotResultPartition {
            result,
            semantic_roots: &mut snapshot_slot.semantic_roots,
            semantics: &mut snapshot_slot.semantics,
            position: &mut snapshot_slot.position,
            ready_entry: &mut snapshot_slot.ready_entry,
            ready_has_more: &mut snapshot_slot.ready_has_more,
            entry: prepared.entry,
            old_position: prepared.position,
            direction,
            retire_snapshot_root: prepared.retire_snapshot_root,
            role: match prepared.role {
                dreamvm_error::YieldingMapSnapshotRole::Key => {
                    dreamvm_term::RegionSetPersistentMapSnapshotRole::Key
                }
                dreamvm_error::YieldingMapSnapshotRole::Value => {
                    dreamvm_term::RegionSetPersistentMapSnapshotRole::Value
                }
                dreamvm_error::YieldingMapSnapshotRole::Association => {
                    dreamvm_term::RegionSetPersistentMapSnapshotRole::Association
                }
            },
            next_position,
            published: false,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Retire one exhausted map snapshot and its transferred map root.
    #[doc(hidden)]
    pub fn retire_resident_yielding_map_snapshot(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
    ) {
        let wrapper = self
            .yielding_bif
            .as_mut()
            .expect("an exhausted snapshot retains its yielding wrapper");
        let map = wrapper
            .map_snapshots
            .retire(snapshot)
            .expect("an exhausted snapshot retains its exact slot");
        wrapper
            .roots
            .release(map)
            .expect("an exhausted snapshot owns one live map root");
    }

    /// Consume a validated canonical-map pair cohort after target publication.
    #[doc(hidden)]
    pub fn consume_resident_yielding_canonical_map_roots(
        &mut self,
        pairs: &[(dreamvm_error::YieldingRootId, dreamvm_error::YieldingRootId)],
    ) {
        let wrapper = self
            .yielding_bif
            .as_mut()
            .expect("a published canonical map retains its yielding wrapper");
        let first_value = pairs.first().map(|p| p.1);
        let same_value = first_value.is_some_and(|first| pairs.iter().all(|p| p.1 == first));
        if same_value {
            if let Some(val) = first_value {
                wrapper
                    .roots
                    .release(val)
                    .expect("a validated canonical-map value remains occupied until commit");
            }
            for (key, _) in pairs.iter().copied() {
                wrapper
                    .roots
                    .release(key)
                    .expect("a validated canonical-map key remains occupied until commit");
            }
        } else {
            let mut released = std::collections::HashSet::new();
            for (key, value) in pairs.iter().copied() {
                wrapper
                    .roots
                    .release(key)
                    .expect("a validated canonical-map key remains occupied until commit");
                if released.insert(value) {
                    wrapper
                        .roots
                        .release(value)
                        .expect("a validated canonical-map value remains occupied until commit");
                }
            }
        }
    }

    /// Reserve and validate one unpublished yielding publication target.
    ///
    /// An X destination beyond the current live prefix reserves backing
    /// capacity without extending the root set. The eventual postcommit
    /// partition can therefore fill the owner-minted nil gap and result
    /// without allocation. Every other branch is read-only.
    #[doc(hidden)]
    pub fn prepare_resident_yielding_build_target(
        &mut self,
        target: dreamvm_error::YieldingBuildTarget,
    ) -> Result<PreparedYieldingBuildTarget, dreamvm_error::YieldingResumeFailure> {
        let wrapper = self
            .yielding_bif
            .as_ref()
            .ok_or(dreamvm_error::YieldingResumeFailure::InvalidRoot)?;
        if wrapper.continuation.is_some() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        let kind = match target {
            dreamvm_error::YieldingBuildTarget::Retained(root) => {
                wrapper.roots.validate(root)?;
                let (wrapper_generation, slot_index, slot_generation) = root.resident_parts();
                PreparedYieldingBuildTargetKind::Retained {
                    wrapper_generation,
                    slot_index,
                    slot_generation,
                }
            }
            dreamvm_error::YieldingBuildTarget::Return if wrapper.match_spec_origin.is_some() => {
                let (generation, resume_ip) = wrapper
                    .match_spec_origin
                    .expect("match-spec return owns its origin");
                let holder = self
                    .selected_match_spec_test
                    .as_ref()
                    .map(SelectedMatchSpecOwner::holder)
                    .filter(|holder| {
                        holder.generation == generation
                            && holder.resume_ip == resume_ip
                            && self.ip == resume_ip
                    })
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                if !matches!(
                    &holder.stage,
                    SelectedMatchSpecStage::Evaluating {
                        primitive: Some(primitive),
                        ..
                    } if matches!(primitive.result, Some(SelectedCallTraceSource::Building(_)))
                ) {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                PreparedYieldingBuildTargetKind::MatchSpecResult {
                    generation,
                    resume_ip,
                }
            }
            dreamvm_error::YieldingBuildTarget::Return if wrapper.trace_origin.is_some() => {
                let (generation, resume_ip) =
                    wrapper.trace_origin.expect("trace return owns its origin");
                let holder = self
                    .selected_call_trace
                    .as_ref()
                    .filter(|holder| {
                        holder.generation == generation
                            && holder.resume_ip == resume_ip
                            && self.ip == resume_ip
                    })
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                if !holder.primitive.as_ref().is_some_and(|primitive| {
                    matches!(primitive.result, Some(SelectedCallTraceSource::Building(_)))
                }) {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                PreparedYieldingBuildTargetKind::TraceResult {
                    generation,
                    resume_ip,
                }
            }
            dreamvm_error::YieldingBuildTarget::Return => match self.yielding_bif_dst {
                Register::X(index) => {
                    let index = usize::from(index);
                    if index >= X_REG_COUNT {
                        return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
                    }
                    if index >= self.x_regs.len() {
                        self.x_regs
                            .try_reserve(index + 1 - self.x_regs.len())
                            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
                    }
                    PreparedYieldingBuildTargetKind::ReturnX { index }
                }
                Register::Y(index) => {
                    let index = usize::from(index);
                    if index >= self.y_top {
                        return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
                    }
                    PreparedYieldingBuildTargetKind::ReturnY {
                        physical_index: self.y_top - 1 - index,
                    }
                }
            },
        };
        Ok(PreparedYieldingBuildTarget {
            kind,
            _thread_bound: core::marker::PhantomData,
        })
    }

    fn resident_yielding_target_slot(
        &mut self,
        target: PreparedYieldingBuildTarget,
    ) -> &mut ProcessWord {
        match target.kind {
            PreparedYieldingBuildTargetKind::TraceResult {
                generation,
                resume_ip,
            } => {
                let holder = self
                    .selected_call_trace
                    .as_mut()
                    .filter(|holder| {
                        holder.generation == generation
                            && holder.resume_ip == resume_ip
                            && self.ip == resume_ip
                    })
                    .expect("prepared trace result retains its exact call owner");
                let holder: &mut SelectedCallTraceEvaluationHolder = holder;
                let Some(SelectedCallTraceSource::Building(root)) = holder
                    .primitive
                    .as_mut()
                    .and_then(|primitive| primitive.result.as_mut())
                else {
                    panic!("prepared trace result retains its exact seat");
                };
                root
            }
            PreparedYieldingBuildTargetKind::MatchSpecResult {
                generation,
                resume_ip,
            } => {
                let holder = self
                    .selected_match_spec_test
                    .as_mut()
                    .map(SelectedMatchSpecOwner::holder_mut)
                    .filter(|holder| {
                        holder.generation == generation
                            && holder.resume_ip == resume_ip
                            && self.ip == resume_ip
                    })
                    .expect("prepared match-spec result retains its exact owner");
                let SelectedMatchSpecStage::Evaluating {
                    primitive: Some(primitive),
                    ..
                } = &mut holder.stage
                else {
                    panic!("prepared match-spec result retains its exact seat");
                };
                let Some(SelectedCallTraceSource::Building(root)) = &mut primitive.result else {
                    panic!("prepared match-spec result retains its exact seat");
                };
                root
            }
            PreparedYieldingBuildTargetKind::Retained {
                wrapper_generation,
                slot_index,
                slot_generation,
            } => {
                let wrapper = self
                    .yielding_bif
                    .as_mut()
                    .expect("a prepared yielding target retains its wrapper");
                assert_eq!(
                    wrapper.roots.wrapper_generation(),
                    wrapper_generation,
                    "a prepared yielding target cannot cross wrapper generations"
                );
                let root = dreamvm_error::YieldingRootId::from_resident_parts(
                    wrapper_generation,
                    slot_index,
                    slot_generation,
                );
                wrapper
                    .roots
                    .word_mut(root)
                    .expect("a prepared yielding target retains its exact occupied slot")
            }
            PreparedYieldingBuildTargetKind::ReturnX { index } => {
                if index >= self.x_regs.len() {
                    assert!(
                        self.x_regs.capacity() > index,
                        "a prepared X result owns enough publication capacity"
                    );
                    self.x_regs.resize(index + 1, self.nil_word);
                }
                &mut self.x_regs[index]
            }
            PreparedYieldingBuildTargetKind::ReturnY { physical_index } => self
                .y_stack
                .get_mut(physical_index)
                .expect("a prepared Y result retains its live physical slot"),
        }
    }

    /// Mint the sole postcommit partition for one prepared yielding target.
    #[doc(hidden)]
    pub fn resident_yielding_build_result_partition(
        &mut self,
        target: PreparedYieldingBuildTarget,
    ) -> YieldingBuildResultPartition<'_> {
        let slot = self.resident_yielding_target_slot(target);
        YieldingBuildResultPartition {
            slot,
            _thread_bound: core::marker::PhantomData,
        }
    }

    /// Publish one already-resident root as the final yielding result.
    #[doc(hidden)]
    pub fn publish_resident_yielding_return_root(
        &mut self,
        target: PreparedYieldingBuildTarget,
        source: dreamvm_error::YieldingRootId,
    ) {
        let word = self
            .yielding_bif
            .as_ref()
            .expect("a yielding return retains its wrapper")
            .roots
            .word(source)
            .expect("the destination validated the return root before publication");
        *self.resident_yielding_target_slot(target) = word;
    }

    /// Read the actual restored body's OTP encode accounting contract.
    #[doc(hidden)]
    #[must_use]
    pub fn resident_yielding_uses_otp_encode_accounting(&self) -> bool {
        self.yielding_bif
            .as_ref()
            .and_then(|holder| holder.continuation.as_ref())
            .is_some_and(|body| body.uses_otp_encode_accounting())
    }

    /// Charge one completed yielding slice exactly once.
    #[doc(hidden)]
    pub fn charge_resident_yielding_reductions(&mut self, reductions: u32) {
        self.charge_raw_reductions(reductions);
    }

    /// Charge the original light-BIF tail return after a successful terminal.
    ///
    /// The completion consumer calls this once before retiring the wrapper.
    /// Retained sentinel returns only restore control; they do not charge again.
    #[doc(hidden)]
    pub fn charge_resident_yielding_tail_return(&mut self) {
        let origin = self
            .yielding_bif
            .as_ref()
            .and_then(|holder| holder.origin.as_ref())
            .map(|origin| (origin.bif, origin.site));
        if let Some((bif, site)) = origin {
            self.charge_resident_stateless_tail_return(bif, site);
        }
    }

    /// Charge a consumed successful canonical stateless tail terminal once.
    pub(crate) fn charge_resident_stateless_tail_return(
        &mut self,
        bif: BifRef,
        site: ResidentStatelessBifSite,
    ) {
        if matches!(
            site,
            ResidentStatelessBifSite::CallExtOnly | ResidentStatelessBifSite::NifStartBifIntercept
        ) && self
            .bif_table
            .as_ref()
            .and_then(|table| table.saved_call_dispatch(bif))
            == Some(dreamvm_bif_erlang::SavedCallDispatch::Ordinary)
        {
            // OTP-29.0.5 emu/bif_instrs.tab: call_light_bif_only executes
            // $return() on success, after the separate light-BIF entry debit.
            self.charge_raw_reductions(StandardCost::cost(&Instruction::Return));
        }
    }

    /// Charge selected system-task work against this running slot.
    #[doc(hidden)]
    pub fn charge_resident_system_task_reductions(&mut self, reductions: u32) {
        self.charge_raw_reductions(reductions);
    }

    /// Charge exact bounded Rustler load-info work without opcode replay.
    #[doc(hidden)]
    pub fn charge_resident_nif_init_reductions(&mut self, reductions: u32) {
        self.charge_raw_reductions(reductions);
    }

    /// Resolve a yielding guard failure without allocating an exception.
    #[doc(hidden)]
    pub fn publish_resident_yielding_guard_failure(
        &mut self,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        if self.publish_selected_call_trace_yielding_exception()?
            || self.publish_selected_match_spec_yielding_exception()?
        {
            return Ok(true);
        }
        if self.yielding_bif_fail == Label::NO_FAIL {
            return Ok(false);
        }
        let fail = self.yielding_bif_fail;
        let target = self
            .current_dispatch_module()
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)
            .and_then(|module| {
                resolve_label(module, fail)
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::BackendInvariant)
            })?;
        self.ip = target;
        self.yielding_bif_fail = Label::NO_FAIL;
        Ok(true)
    }

    /// Retire a terminal or failed resident yielding holder.
    #[doc(hidden)]
    pub fn retire_resident_yielding_bif(&mut self) {
        self.finish_resident_yielding_bif();
        self.yielding_bif_dst = Register::X(0);
        self.yielding_bif_fail = Label::NO_FAIL;
        self.direct_tail_return_after_yielding = false;
    }

    /// Promote a completed direct yielding tail call to the canonical return
    /// continuation consumed by the next immediate dispatcher prologue.
    #[doc(hidden)]
    pub fn complete_direct_yielding_tail_return(&mut self) {
        if self.direct_tail_return_after_yielding {
            debug_assert!(!self.direct_tail_return_pending);
            self.direct_tail_return_after_yielding = false;
            self.direct_tail_return_pending = true;
        }
    }
}
