//! Callback-free persistent hash storage used by selected ETS tables.
//!
//! This module is the term-owned half of the ETS copy boundary. It keeps
//! persistent hash roots private while exposing only [`OwnedTerm`] values
//! and move-only prepared versions to `dreamvm-ets`. The ETS layer is responsible
//! for object validation, access checks, table generations, and publication.

use super::OwnedTerm;
use super::fragment_lifecycle::OwnedTermStorage;
use super::persistent_map::{PersistentMapPairRoot, PersistentRoot};
use crate::VmIdentityDomain;
use crate::otp_hamt::{
    MapKeyHash64, OtpHamtBorrowedCandidates, OtpHamtCursor, OtpHamtError, OtpHamtMap,
    OtpHamtMissingInsertError, OtpHamtQueryRoute, OtpHamtSelectedQuery,
    OtpHamtSelectedRemovalError, OtpHamtSelectedReplacementError,
};
use std::sync::Arc;

/// Borrowed collision candidates under one immutable ETS hash version.
#[doc(hidden)]
pub struct ResidentEtsHashBorrowedCandidates<'a> {
    candidates: OtpHamtBorrowedCandidates<'a, PersistentRoot, ResidentEtsObjectBucket>,
}

/// Why a selected ETS Store operation could not complete.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsSetStoreRejection {
    /// Host allocation failed before publication.
    Allocation,
    /// A checked representation or accounting bound was exceeded.
    SystemLimit,
    /// An input belongs to another VM identity domain.
    ForeignVm,
    /// A private persistent-root invariant failed.
    Invariant,
}

/// Callback-free hash storage used by selected set and bag tables.
///
/// The caller computes the exact BEAM hash and compares collision candidates
/// through the resident semantic engine. This owner only retains immutable
/// roots and prepares fixed-depth HAMT path copies.
#[doc(hidden)]
#[must_use = "an ETS hash version owns every retained key and object root"]
pub struct ResidentEtsHashStoreVersion {
    vm: VmIdentityDomain,
    fixed: bool,
    map: OtpHamtMap<PersistentRoot, ResidentEtsObjectBucket>,
    object_count: usize,
    // Live buckets only; retained deleted-key seats are excluded.
    live_key_count: usize,
}

/// Exact canonical head-slot geometry of one selected ETS hash version.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResidentEtsHashStatistics {
    /// Number of canonical physical HAMT head slots, including empty slots.
    pub active_slots: usize,
    /// Mean live-object and retained-empty-seat occupancy per head slot.
    pub average: f64,
    /// Population standard deviation of head-slot occupancy.
    pub real_deviation: f64,
    /// Poisson-style expected deviation used by OTP's internal tuple.
    pub expected_deviation: f64,
    /// Smallest head-slot occupancy, including empty slots.
    pub minimum: usize,
    /// Largest head-slot occupancy.
    pub maximum: usize,
    /// Retained empty key seats kept by fixation, distinct from live objects.
    pub kept_items: usize,
}

impl Clone for ResidentEtsHashStoreVersion {
    fn clone(&self) -> Self {
        Self {
            vm: self.vm.clone(),
            fixed: self.fixed,
            map: self.map.clone(),
            object_count: self.object_count,
            live_key_count: self.live_key_count,
        }
    }
}

/// Bounded unpublished clear or final-fixation purge of canonical key seats.
#[doc(hidden)]
#[must_use = "a transform retains original and unpublished successor owners"]
pub struct ResidentEtsHashAnchorTransform {
    original: ResidentEtsHashStoreVersion,
    successor: ResidentEtsHashStoreVersion,
    cursor: OtpHamtCursor<PersistentRoot, ResidentEtsObjectBucket>,
    query: Option<OtpHamtQueryRoute<PersistentRoot, ResidentEtsObjectBucket>>,
    selected: Option<OtpHamtSelectedQuery<PersistentRoot, ResidentEtsObjectBucket>>,
    candidate: usize,
    clear: bool,
    advance: bool,
    complete: bool,
}

impl ResidentEtsHashAnchorTransform {
    /// Advance at most `budget` key-seat, collision, mutation or cursor steps.
    ///
    /// # Errors
    /// Allocation refusal retains the same uncommitted selected route.
    /// Checked bounds and private storage faults return typed rejections.
    ///
    /// # Panics
    /// Panics if an internal query phase loses its admitted route.
    pub fn resume(&mut self, budget: usize) -> Result<bool, ResidentEtsSetStoreRejection> {
        if self.complete {
            return Ok(true);
        }
        for _ in 0..budget {
            if self.advance {
                self.cursor.advance().map_err(ets_hamt_rejection)?;
                self.advance = false;
                continue;
            }
            let Some(entry) = self.cursor.current() else {
                self.successor.fixed = self.clear && self.original.fixed;
                self.complete = true;
                return Ok(true);
            };
            let objects = entry.value().objects().len();
            if let Some(selected) = self.selected.take() {
                let next_objects = if self.clear {
                    self.successor
                        .object_count
                        .checked_sub(objects)
                        .ok_or(ResidentEtsSetStoreRejection::Invariant)?
                } else {
                    self.successor.object_count
                };
                let next_keys = if self.clear {
                    self.successor
                        .live_key_count
                        .checked_sub(1)
                        .ok_or(ResidentEtsSetStoreRejection::Invariant)?
                } else {
                    self.successor.live_key_count
                };
                if self.clear && self.original.fixed {
                    match selected
                        .try_prepare_replace(entry.key().clone(), ResidentEtsObjectBucket(None))
                    {
                        Ok(prepared) => self.successor.map = prepared.commit().into_parts().map,
                        Err(error) => {
                            let (cause, selected, _, _) = error.into_parts();
                            self.selected = Some(selected);
                            return Err(ets_hamt_rejection(cause));
                        }
                    }
                } else {
                    match selected.try_prepare_remove() {
                        Ok(prepared) => self.successor.map = prepared.commit().map,
                        Err(error) => {
                            let (cause, selected) = error.into_parts();
                            self.selected = Some(selected);
                            return Err(ets_hamt_rejection(cause));
                        }
                    }
                }
                self.successor.object_count = next_objects;
                self.successor.live_key_count = next_keys;
                self.advance = true;
                continue;
            }
            if (self.clear && objects == 0) || (!self.clear && objects != 0) {
                self.advance = true;
                continue;
            }
            if self.query.is_none() {
                self.query = Some(
                    self.successor
                        .map
                        .prepare_query_route(entry.hash())
                        .map_err(ets_hamt_rejection)?,
                );
                self.candidate = 0;
                continue;
            }
            let query = self
                .query
                .as_ref()
                .expect("the current seat retains its query");
            let candidate = query
                .candidate(self.candidate)
                .map_err(ets_hamt_rejection)?
                .ok_or(ResidentEtsSetStoreRejection::Invariant)?;
            if !candidate.key().same_storage(entry.key()) {
                self.candidate = self
                    .candidate
                    .checked_add(1)
                    .ok_or(ResidentEtsSetStoreRejection::SystemLimit)?;
                continue;
            }
            self.selected = Some(
                self.query
                    .take()
                    .expect("qualified query")
                    .select(self.candidate)
                    .map_err(ets_hamt_rejection)?,
            );
        }
        Ok(false)
    }

    /// Withdraw a completed successor together with its original source.
    /// Both owners remain explicit until publication and postlease retirement.
    ///
    /// # Errors
    /// Returns the unchanged transform if traversal has not completed.
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the admitted transform without allocation"
    )]
    pub fn into_versions(
        self,
    ) -> Result<(ResidentEtsHashStoreVersion, ResidentEtsHashStoreVersion), Self> {
        if !self.complete {
            return Err(self);
        }
        Ok((self.successor, self.original))
    }
}

/// Current-call traversal over the canonical sixteen physical HAMT head slots.
/// A continuation carries only the next slot; a resumed call opens a fresh
/// version and never retains this cursor in its public continuation term.
#[doc(hidden)]
#[must_use = "a slot cursor owns its current-call source until postlease retirement"]
pub struct ResidentEtsHashSlotCursor {
    cursor: OtpHamtCursor<PersistentRoot, ResidentEtsObjectBucket>,
    slot: usize,
    object: usize,
    advance_key: bool,
    source: ResidentEtsHashStoreVersion,
}

/// One work-charged physical head-slot traversal outcome.
#[doc(hidden)]
pub enum ResidentEtsHashSlotStep {
    /// Seek or key work consumed the available slice.
    Pending { work: usize },
    /// One live object from the current physical slot.
    Object { object: OwnedTerm, work: usize },
    /// The whole current slot completed, including deleted-key anchors.
    SlotEnd { next_slot: usize, work: usize },
    /// No physical head slots remain.
    End { work: usize },
}

/// Typed refusal preserving the current unconsumed slot/object source.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentEtsHashSlotFailure {
    /// Existing storage refusal taxonomy.
    pub rejection: ResidentEtsSetStoreRejection,
    /// Work attempted in this slice before refusal.
    pub work: usize,
}

impl ResidentEtsHashSlotCursor {
    /// Examine at most `budget` seat, skip, advance or object steps.
    /// Empty fixed anchors are visited but never returned as objects.
    /// Within each key, objects advance in reverse lookup insertion order,
    /// matching the prepended physical bag chain used by OTP select.
    ///
    /// # Errors
    /// Returns typed source/cursor refusal and its attempted work. Object
    /// projection refusal never advances the object coordinate.
    pub fn advance(
        &mut self,
        budget: usize,
    ) -> Result<ResidentEtsHashSlotStep, ResidentEtsHashSlotFailure> {
        if self.slot == 16 {
            return Ok(ResidentEtsHashSlotStep::End { work: 0 });
        }
        for index in 0..budget {
            let work = index + 1;
            if self.advance_key {
                self.cursor
                    .advance()
                    .map_err(|rejection| ResidentEtsHashSlotFailure {
                        rejection: ets_hamt_rejection(rejection),
                        work,
                    })?;
                self.advance_key = false;
                self.object = 0;
                continue;
            }
            let Some(entry) = self.cursor.current() else {
                self.slot += 1;
                return Ok(ResidentEtsHashSlotStep::SlotEnd {
                    next_slot: self.slot,
                    work,
                });
            };
            let entry_slot = (entry.hash().get() & 15) as usize;
            if entry_slot < self.slot {
                self.advance_key = true;
                continue;
            }
            if entry_slot > self.slot {
                self.slot += 1;
                return Ok(ResidentEtsHashSlotStep::SlotEnd {
                    next_slot: self.slot,
                    work,
                });
            }
            // The canonical bucket retains lookup insertion order. OTP's
            // erl_db_hash.c Lnew prepends bag rows to its physical chain, so
            // select visits that same bucket from newest to oldest before
            // constructing its reversed match list and surplus buffer.
            let objects = entry.value().objects();
            let Some(root) = objects
                .len()
                .checked_sub(self.object)
                .and_then(|remaining| remaining.checked_sub(1))
                .and_then(|index| objects.get(index))
            else {
                self.advance_key = true;
                continue;
            };
            let object = ets_root_into_owned(root.clone());
            self.object += 1;
            return Ok(ResidentEtsHashSlotStep::Object { object, work });
        }
        Ok(ResidentEtsHashSlotStep::Pending { work: budget })
    }

    /// Current physical slot, always in the inclusive range zero through sixteen.
    #[must_use]
    pub const fn slot(&self) -> usize {
        self.slot
    }

    /// Live row count of the call-local source; this is not continuation state.
    #[must_use]
    pub const fn source_object_count(&self) -> usize {
        self.source.object_count
    }
}

/// One canonical hash key-seat traversal, including retained deleted anchors.
#[doc(hidden)]
#[must_use = "the key cursor retains its exact immutable version"]
pub struct ResidentEtsHashKeyCursor {
    cursor: OtpHamtCursor<PersistentRoot, ResidentEtsObjectBucket>,
    advance: bool,
    _source: ResidentEtsHashStoreVersion,
}

impl ResidentEtsHashKeyCursor {
    /// Borrow the current exact key and its immutable object bucket together.
    ///
    /// # Errors
    /// Returns projection refusal without advancing the retained key seat.
    pub fn current_key_objects(
        &self,
    ) -> Result<(OwnedTerm, ResidentEtsObjectCursor), ResidentEtsSetStoreRejection> {
        let entry = self
            .cursor
            .current()
            .ok_or(ResidentEtsSetStoreRejection::Invariant)?;
        let key = ets_root_into_owned(entry.key().clone());
        Ok((
            key,
            ResidentEtsObjectCursor {
                objects: entry.value().clone(),
                next: 0,
            },
        ))
    }

    /// Return one independently owned key and whether its bucket has live rows.
    ///
    /// # Errors
    /// Returns typed cursor or source projection refusal without consuming the
    /// current key. A successful key is advanced only on the following call.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<(OwnedTerm, bool)>, ResidentEtsSetStoreRejection> {
        if self.advance {
            self.cursor.advance().map_err(ets_hamt_rejection)?;
            self.advance = false;
        }
        let Some(entry) = self.cursor.current() else {
            return Ok(None);
        };
        let key = ets_root_into_owned(entry.key().clone());
        let live = !entry.value().objects().is_empty();
        self.advance = true;
        Ok(Some((key, live)))
    }
}

/// One immutable object vector retained under an exact ETS key.
#[derive(Clone)]
struct ResidentEtsObjectBucket(Option<Arc<[PersistentRoot]>>);

impl ResidentEtsObjectBucket {
    fn objects(&self) -> &[PersistentRoot] {
        self.0.as_deref().unwrap_or(&[])
    }

    fn from_owned(
        objects: Vec<OwnedTerm>,
    ) -> Result<Self, (Vec<OwnedTerm>, ResidentEtsSetStoreRejection)> {
        if objects.is_empty() {
            return Err((objects, ResidentEtsSetStoreRejection::Invariant));
        }
        let count = objects.len();
        let mut roots = Vec::new();
        if roots.try_reserve_exact(count).is_err() || roots.capacity() != count {
            return Err((objects, ResidentEtsSetStoreRejection::Allocation));
        }
        roots.extend(objects.into_iter().map(owned_into_ets_root));
        Ok(Self(Some(Arc::from(roots.into_boxed_slice()))))
    }
}

/// One immutable collision route selected by a caller-provided exact hash.
#[doc(hidden)]
#[must_use = "an ETS hash route retains its exact immutable source version"]
pub struct ResidentEtsHashQueryRoute {
    vm: VmIdentityDomain,
    fixed: bool,
    object_count: usize,
    live_key_count: usize,
    route: OtpHamtQueryRoute<PersistentRoot, ResidentEtsObjectBucket>,
}

/// One independently owned candidate key from an exact hash route.
#[doc(hidden)]
pub struct ResidentEtsHashCandidate {
    /// Candidate key for a bounded exact comparison.
    pub key: OwnedTerm,
    /// Number of objects retained under the candidate key.
    pub object_count: usize,
}

/// One semantically selected collision candidate.
#[doc(hidden)]
#[must_use = "a selected ETS route must prepare or retire its point operation"]
pub struct ResidentEtsHashSelectedRoute {
    vm: VmIdentityDomain,
    fixed: bool,
    object_count: usize,
    live_key_count: usize,
    selected: OtpHamtSelectedQuery<PersistentRoot, ResidentEtsObjectBucket>,
}

/// One version-bound snapshot of the objects under a selected key.
#[doc(hidden)]
#[must_use = "an ETS object cursor retains its selected immutable bucket"]
pub struct ResidentEtsObjectCursor {
    objects: ResidentEtsObjectBucket,
    next: usize,
}

/// One version-bound physical traversal of every object in a hash table.
#[doc(hidden)]
#[must_use = "an ETS hash snapshot retains its immutable Store version"]
pub struct ResidentEtsHashSnapshot {
    cursor: OtpHamtCursor<PersistentRoot, ResidentEtsObjectBucket>,
    objects: Option<Arc<[PersistentRoot]>>,
    object_position: usize,
    reverse: bool,
    len: usize,
}

/// One physical-work-bounded hash-table snapshot step.
#[doc(hidden)]
pub enum ResidentEtsHashSnapshotStep {
    /// The same immutable version has more physical work.
    Pending { work: usize },
    /// The immutable version has no remaining object.
    End { work: usize },
    /// One independently owned table object.
    Object { object: OwnedTerm, work: usize },
}

/// A snapshot refusal with the physical work attempted before refusal.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentEtsHashSnapshotFailure {
    /// Original storage refusal.
    pub rejection: ResidentEtsSetStoreRejection,
    /// Seat, advance or object steps attempted in this slice.
    pub work: usize,
}

#[allow(
    clippy::len_without_is_empty,
    reason = "length describes the retained version; bounded cursor progress reports exhaustion"
)]
impl ResidentEtsHashSnapshot {
    /// Number of objects in the retained immutable version.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Examine at most `budget` seat, advance or object steps.
    /// Empty fixation anchors consume work without becoming table objects.
    /// Object projection refusal preserves the original object coordinate.
    ///
    /// # Errors
    /// Returns original storage refusal and every attempted physical step.
    pub fn advance(
        &mut self,
        budget: usize,
    ) -> Result<ResidentEtsHashSnapshotStep, ResidentEtsHashSnapshotFailure> {
        for index in 0..budget {
            let work = index + 1;
            if let Some(objects) = self.objects.as_ref() {
                let index = if self.reverse {
                    self.object_position.checked_sub(1)
                } else if self.object_position < objects.len() {
                    Some(self.object_position)
                } else {
                    None
                };
                if let Some(index) = index {
                    let object = ets_root_into_owned(objects[index].clone());
                    self.object_position = if self.reverse { index } else { index + 1 };
                    return Ok(ResidentEtsHashSnapshotStep::Object { object, work });
                }
                self.cursor
                    .advance()
                    .map_err(|rejection| ResidentEtsHashSnapshotFailure {
                        rejection: ets_hamt_rejection(rejection),
                        work,
                    })?;
                self.objects = None;
                continue;
            }

            let Some(entry) = self.cursor.current() else {
                return Ok(ResidentEtsHashSnapshotStep::End { work });
            };
            let Some(objects) = entry.value().0.as_ref().map(Arc::clone) else {
                self.cursor
                    .advance()
                    .map_err(|rejection| ResidentEtsHashSnapshotFailure {
                        rejection: ets_hamt_rejection(rejection),
                        work,
                    })?;
                continue;
            };
            self.object_position = if self.reverse { objects.len() } else { 0 };
            self.objects = Some(objects);
        }
        Ok(ResidentEtsHashSnapshotStep::Pending { work: budget })
    }
}

impl ResidentEtsObjectCursor {
    /// Number of objects in this exact key bucket.
    #[must_use]
    pub fn len(&self) -> usize {
        self.objects.objects().len()
    }

    /// Whether no object remains in this cursor.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.next >= self.objects.objects().len()
    }

    /// Clone at most one independently owned object and advance.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    #[allow(
        clippy::should_implement_trait,
        reason = "this fallible bounded cursor reports typed progress and retains retry state"
    )]
    pub fn next(&mut self) -> Result<Option<OwnedTerm>, ResidentEtsSetStoreRejection> {
        let Some(root) = self.objects.objects().get(self.next).cloned() else {
            return Ok(None);
        };
        let object = ets_root_into_owned(root);
        self.next = self
            .next
            .checked_add(1)
            .ok_or(ResidentEtsSetStoreRejection::SystemLimit)?;
        Ok(Some(object))
    }
}

/// One allocation-complete callback-free hash mutation.
#[doc(hidden)]
#[must_use = "a prepared ETS hash mutation must publish or retire"]
pub struct ResidentEtsHashPreparedMutation {
    version: ResidentEtsHashStoreVersion,
    inserted: bool,
}

/// One allocation-complete callback-free exact-key removal.
#[doc(hidden)]
#[must_use = "a prepared ETS hash removal must publish or retire"]
pub struct ResidentEtsHashPreparedRemoval {
    version: ResidentEtsHashStoreVersion,
    removed_objects: usize,
}

impl ResidentEtsHashPreparedRemoval {
    /// Number of objects removed with the exact key.
    #[must_use]
    pub const fn removed_objects(&self) -> usize {
        self.removed_objects
    }

    /// Consume this receipt into the immutable unpublished version.
    pub fn into_version(self) -> ResidentEtsHashStoreVersion {
        self.version
    }
}

/// Reversible failure from a callback-free exact-key removal.
#[doc(hidden)]
#[must_use = "a rejected ETS hash removal retains its exact selected route"]
pub struct ResidentEtsHashRemovalFailure {
    route: ResidentEtsHashSelectedRoute,
    rejection: ResidentEtsSetStoreRejection,
}

impl ResidentEtsHashRemovalFailure {
    /// Why preparation stopped before publication.
    #[must_use]
    pub const fn rejection(&self) -> ResidentEtsSetStoreRejection {
        self.rejection
    }

    /// Retry the exact removal without reconstructing the selected route.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    pub fn retry(self) -> Result<ResidentEtsHashPreparedRemoval, Self> {
        self.route.prepare_remove()
    }
}

impl ResidentEtsHashPreparedMutation {
    /// Whether this operation inserted a new exact key.
    #[must_use]
    pub const fn inserted(&self) -> bool {
        self.inserted
    }

    /// Number of objects in the unpublished result.
    #[must_use]
    pub const fn object_count(&self) -> usize {
        self.version.object_count
    }

    /// Consume this receipt into the immutable unpublished version.
    pub fn into_version(self) -> ResidentEtsHashStoreVersion {
        self.version
    }
}

/// Reversible failure from a callback-free hash mutation preparation.
#[doc(hidden)]
#[must_use = "a rejected ETS hash mutation retains every input owner"]
pub struct ResidentEtsHashMutationFailure {
    route: ResidentEtsHashMutationRoute,
    inputs: ResidentEtsHashMutationInputs,
    rejection: ResidentEtsSetStoreRejection,
}

enum ResidentEtsHashMutationRoute {
    Missing {
        route: ResidentEtsHashQueryRoute,
        collision_insertion: usize,
    },
    Selected(ResidentEtsHashSelectedRoute),
}

enum ResidentEtsHashMutationInputs {
    Owned {
        key: OwnedTerm,
        objects: Vec<OwnedTerm>,
    },
    Persistent {
        key: PersistentRoot,
        bucket: ResidentEtsObjectBucket,
    },
}

impl ResidentEtsHashMutationInputs {
    fn persist(
        self,
    ) -> Result<(PersistentRoot, ResidentEtsObjectBucket), (Self, ResidentEtsSetStoreRejection)>
    {
        match self {
            Self::Persistent { key, bucket } => Ok((key, bucket)),
            Self::Owned { key, objects } => match ResidentEtsObjectBucket::from_owned(objects) {
                Ok(bucket) => Ok((owned_into_ets_root(key), bucket)),
                Err((objects, rejection)) => Err((Self::Owned { key, objects }, rejection)),
            },
        }
    }
}

impl ResidentEtsHashMutationFailure {
    /// Why preparation stopped before publication.
    #[must_use]
    pub const fn rejection(&self) -> ResidentEtsSetStoreRejection {
        self.rejection
    }

    /// Retry the exact preparation without reconstructing its input owners.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    #[allow(
        clippy::result_large_err,
        reason = "rejection preserves the exact move-only route and input owners without allocating"
    )]
    pub fn retry(self) -> Result<ResidentEtsHashPreparedMutation, ResidentEtsHashMutationFailure> {
        match self.route {
            ResidentEtsHashMutationRoute::Missing {
                route,
                collision_insertion,
            } => route.prepare_missing_insert_inputs(self.inputs, collision_insertion),
            ResidentEtsHashMutationRoute::Selected(route) => {
                route.prepare_replace_inputs(self.inputs)
            }
        }
    }
}

impl ResidentEtsHashStoreVersion {
    /// Create one empty exact-key hash version in one VM domain.
    pub fn new(vm: VmIdentityDomain) -> Self {
        Self {
            vm,
            fixed: false,
            map: OtpHamtMap::new(),
            object_count: 0,
            live_key_count: 0,
        }
    }

    /// Whether this version retains deleted-key anchors for fixation.
    #[must_use]
    pub const fn retains_deleted_anchors(&self) -> bool {
        self.fixed
    }

    /// Prepare the first-fix mode from this immutable version.
    /// The table publisher must commit it through its existing generation gate.
    pub fn prepare_fixed_version(&self) -> Self {
        let mut version = self.clone();
        version.fixed = true;
        version
    }

    /// Prepare bounded clear (`clear = true`) or final-fixation anchor purge.
    /// No published version changes while this retained transform advances.
    ///
    /// # Errors
    /// Returns the original owner if cursor admission fails.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the exact source owner"
    )]
    pub fn prepare_anchor_transform(
        self,
        clear: bool,
    ) -> Result<ResidentEtsHashAnchorTransform, (Self, ResidentEtsSetStoreRejection)> {
        let cursor = match self.map.cursor() {
            Ok(cursor) => cursor,
            Err(error) => return Err((self, ets_hamt_rejection(error))),
        };
        Ok(ResidentEtsHashAnchorTransform {
            successor: self.clone(),
            original: self,
            cursor,
            query: None,
            selected: None,
            candidate: 0,
            clear,
            advance: false,
            complete: false,
        })
    }

    /// Open this current version at a canonical physical head-slot coordinate.
    /// The sixteen low-hash-nibble slots keep their identity across ordinary
    /// insertions, head representation changes and fixed deleted anchors.
    ///
    /// # Errors
    /// Rejects coordinates above sixteen or typed cursor admission failure.
    pub fn begin_slots(
        &self,
        slot: usize,
    ) -> Result<ResidentEtsHashSlotCursor, ResidentEtsSetStoreRejection> {
        if slot > 16 {
            return Err(ResidentEtsSetStoreRejection::Invariant);
        }
        Ok(ResidentEtsHashSlotCursor {
            cursor: self.map.cursor().map_err(ets_hamt_rejection)?,
            slot,
            object: 0,
            advance_key: false,
            source: self.clone(),
        })
    }

    /// Begin canonical key-seat traversal including deleted fixation anchors.
    ///
    /// # Errors
    /// Returns typed cursor admission refusal without changing this version.
    pub fn begin_keys(&self) -> Result<ResidentEtsHashKeyCursor, ResidentEtsSetStoreRejection> {
        Ok(ResidentEtsHashKeyCursor {
            cursor: self.map.cursor().map_err(ets_hamt_rejection)?,
            advance: false,
            _source: self.clone(),
        })
    }

    /// Number of distinct exact keys.
    #[must_use]
    pub const fn key_count(&self) -> usize {
        self.live_key_count
    }

    /// Number of retained ETS objects across all keys.
    #[must_use]
    pub const fn object_count(&self) -> usize {
        self.object_count
    }

    /// Compute internal statistics from this version's sixteen canonical
    /// physical HAMT head slots, using the same low-hash-nibble partition as
    /// slot traversal. Empty slots contribute zero; each retained empty
    /// fixation seat contributes one kept item in its actual slot.
    ///
    /// OTP exposes backend-specific internal statistics. These values describe
    /// the selected HAMT topology, not OTP's chained linear-hash capacity or
    /// Rust allocator capacity. Traversal borrows the immutable version and
    /// uses only a fixed-size scalar histogram.
    #[must_use]
    pub fn statistics(&self) -> ResidentEtsHashStatistics {
        let mut histogram = [0_usize; 16];
        let mut kept_items = 0_usize;
        for entry in self.map.iter() {
            let objects = entry.value().objects().len();
            let occupancy = if objects == 0 {
                kept_items = kept_items.saturating_add(1);
                1
            } else {
                objects
            };
            let slot = (entry.hash().get() & 15) as usize;
            histogram[slot] = histogram[slot].saturating_add(occupancy);
        }
        let mut sum = 0_u128;
        let mut square_sum = 0_u128;
        let mut minimum = usize::MAX;
        let mut maximum = 0_usize;
        for count in histogram {
            sum = sum.saturating_add(count as u128);
            square_sum = square_sum.saturating_add((count as u128).saturating_mul(count as u128));
            minimum = minimum.min(count);
            maximum = maximum.max(count);
        }
        let active_slots = histogram.len();
        let slots = active_slots as f64;
        let average = sum as f64 / slots;
        let variance = (square_sum as f64 / slots - average * average).max(0.0);
        ResidentEtsHashStatistics {
            active_slots,
            average,
            real_deviation: variance.sqrt(),
            expected_deviation: (average * (1.0 - 1.0 / slots)).max(0.0).sqrt(),
            minimum,
            maximum,
            kept_items,
        }
    }

    /// Retain a bounded forward or reverse traversal of every table object.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    pub fn begin_snapshot(
        &self,
        reverse: bool,
    ) -> Result<ResidentEtsHashSnapshot, ResidentEtsSetStoreRejection> {
        let cursor = if reverse {
            self.map.cursor_rev()
        } else {
            self.map.cursor()
        }
        .map_err(ets_hamt_rejection)?;
        Ok(ResidentEtsHashSnapshot {
            cursor,
            objects: None,
            object_position: 0,
            reverse,
            len: self.object_count,
        })
    }

    /// Freeze one callback-free physical route for a bounded upper comparison.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    pub fn query(
        &self,
        exact_hash: u64,
    ) -> Result<ResidentEtsHashQueryRoute, ResidentEtsSetStoreRejection> {
        let route = self
            .map
            .prepare_query_route(MapKeyHash64::from_raw(exact_hash))
            .map_err(ets_hamt_rejection)?;
        Ok(ResidentEtsHashQueryRoute {
            vm: self.vm.clone(),
            fixed: self.fixed,
            object_count: self.object_count,
            live_key_count: self.live_key_count,
            route,
        })
    }

    /// Borrow candidates under one exact hash without cloning `Arc` roots.
    #[doc(hidden)]
    pub fn borrowed_candidates(
        &self,
        exact_hash: u64,
    ) -> Result<ResidentEtsHashBorrowedCandidates<'_>, ResidentEtsSetStoreRejection> {
        let candidates = self
            .map
            .borrowed_candidates(MapKeyHash64::from_raw(exact_hash))
            .map_err(ets_hamt_rejection)?;
        Ok(ResidentEtsHashBorrowedCandidates { candidates })
    }
}

impl ResidentEtsHashBorrowedCandidates<'_> {
    /// Number of same-hash candidates in this borrowed leaf.
    #[must_use]
    pub fn candidate_count(&self) -> usize {
        self.candidates.len()
    }

    /// Compare candidate `index` against `probe_key` with exact BEAM equality
    /// (`=:=`) without cloning persistent roots or allocating an `OwnedTerm`,
    /// returning `Some((matched, live_object_count, work_charged))` when
    /// decided within `max_work`.
    #[doc(hidden)]
    pub fn compare_candidate_key_bounded(
        &self,
        index: usize,
        probe_key: &crate::RegionSetTermRef<'_>,
        max_work: usize,
    ) -> Result<Option<(bool, usize, usize)>, ResidentEtsSetStoreRejection> {
        use super::DecodedExecutionWord;
        use super::fragment_storage::DecodedFragmentStorageWord;
        use super::persistent_map::PersistentRootProjection;
        use super::structural_fragment::{
            FragmentBackingV1, FragmentBinaryProjection, FragmentObjectShape, ResolvedFragmentRoot,
        };

        fn compare_fragment_word(
            backing: &FragmentBackingV1,
            frag_word: super::fragment_storage::FragmentStorageWord,
            probe: &crate::RegionSetTermRef<'_>,
            work: &mut usize,
            max_work: usize,
            depth: usize,
        ) -> Result<Option<bool>, ResidentEtsSetStoreRejection> {
            if *work >= max_work || depth > 8 {
                return Ok(None);
            }
            *work += 1;
            let probe_decoded = probe
                .execution_word()
                .decode()
                .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?;
            match frag_word
                .decode()
                .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?
            {
                DecodedFragmentStorageWord::Small(v) => Ok(Some(
                    matches!(probe_decoded, DecodedExecutionWord::Small(pv) if pv == v),
                )),
                DecodedFragmentStorageWord::Atom(idx) => Ok(Some(
                    matches!(probe_decoded, DecodedExecutionWord::Atom(pidx) if pidx == idx),
                )),
                DecodedFragmentStorageWord::Nil => {
                    Ok(Some(matches!(probe_decoded, DecodedExecutionWord::Nil)))
                }
                DecodedFragmentStorageWord::EmptyTuple => Ok(Some(matches!(
                    probe_decoded,
                    DecodedExecutionWord::EmptyTuple
                ))),
                DecodedFragmentStorageWord::Local(reference) => {
                    if matches!(
                        probe_decoded,
                        DecodedExecutionWord::Small(_)
                            | DecodedExecutionWord::Atom(_)
                            | DecodedExecutionWord::Nil
                            | DecodedExecutionWord::EmptyTuple
                    ) {
                        return Ok(Some(false));
                    }
                    let resolved = backing
                        .resolve_reference(reference)
                        .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?;
                    compare_fragment_object(backing, resolved, probe, work, max_work, depth + 1)
                }
                DecodedFragmentStorageWord::Header(_) => {
                    Err(ResidentEtsSetStoreRejection::Invariant)
                }
            }
        }

        fn compare_fragment_object(
            backing: &FragmentBackingV1,
            resolved: ResolvedFragmentRoot,
            probe: &crate::RegionSetTermRef<'_>,
            work: &mut usize,
            max_work: usize,
            depth: usize,
        ) -> Result<Option<bool>, ResidentEtsSetStoreRejection> {
            if *work >= max_work || depth > 8 {
                return Ok(None);
            }
            match resolved.shape() {
                FragmentObjectShape::Tuple => {
                    let fields = backing
                        .object_fields(resolved)
                        .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?;
                    let Some(probe_arity) = probe
                        .tuple_arity()
                        .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?
                    else {
                        return Ok(Some(false));
                    };
                    if probe_arity != fields.len() {
                        return Ok(Some(false));
                    }
                    for (i, &field) in fields.iter().enumerate() {
                        let cmp = probe
                            .with_tuple_element(i, |child| {
                                compare_fragment_word(backing, field, &child, work, max_work, depth)
                            })
                            .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?
                            .ok_or(ResidentEtsSetStoreRejection::Invariant)??;
                        match cmp {
                            Some(true) => {}
                            Some(false) => return Ok(Some(false)),
                            None => return Ok(None),
                        }
                    }
                    Ok(Some(true))
                }
                FragmentObjectShape::Cons => {
                    let fields = backing
                        .object_fields(resolved)
                        .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?;
                    let [head_f, tail_f] = *fields else {
                        return Err(ResidentEtsSetStoreRejection::Invariant);
                    };
                    let cmp = probe
                        .with_cons(|p_head, p_tail| {
                            let h = compare_fragment_word(
                                backing, head_f, &p_head, work, max_work, depth,
                            )?;
                            match h {
                                Some(true) => compare_fragment_word(
                                    backing, tail_f, &p_tail, work, max_work, depth,
                                ),
                                other => Ok(other),
                            }
                        })
                        .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?;
                    match cmp {
                        Some(res) => res,
                        None => Ok(Some(false)),
                    }
                }
                FragmentObjectShape::Binary => {
                    let FragmentBinaryProjection::Inline {
                        kind: _,
                        bit_len,
                        data,
                    } = backing
                        .binary_projection(resolved)
                        .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?
                    else {
                        return Ok(None);
                    };
                    if !bit_len.is_multiple_of(8) || bit_len > 512 {
                        return Ok(None);
                    }
                    let byte_len = (bit_len / 8) as usize;
                    let mut frag_bytes = [0_u8; 64];
                    for (w, word) in data.iter().enumerate() {
                        let raw = word.scalar_payload_bits().to_be_bytes();
                        let off = w * 8;
                        if off >= byte_len {
                            break;
                        }
                        let n = (byte_len - off).min(8);
                        frag_bytes[off..off + n].copy_from_slice(&raw[..n]);
                    }
                    let matched = probe
                        .with_binary_bytes(|p_bytes| p_bytes == &frag_bytes[..byte_len])
                        .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?
                        .unwrap_or(false);
                    Ok(Some(matched))
                }
                _ => Ok(None),
            }
        }

        if max_work == 0 {
            return Ok(None);
        }
        let Some(candidate) = self.candidates.get(index) else {
            return Ok(None);
        };
        let object_count = candidate.value().objects().len();
        let probe_decoded = probe_key
            .execution_word()
            .decode()
            .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?;
        match candidate
            .key()
            .project()
            .map_err(|_| ResidentEtsSetStoreRejection::Invariant)?
        {
            PersistentRootProjection::Inline(imm) => {
                let matched = if let Some(v) = imm.as_small() {
                    matches!(probe_decoded, DecodedExecutionWord::Small(pv) if pv == v)
                } else if let Some(atom) = imm.as_atom() {
                    match probe_decoded {
                        DecodedExecutionWord::Atom(pidx) => {
                            crate::atom_registry::resolve(pidx)
                                .ok_or(ResidentEtsSetStoreRejection::Invariant)?
                                .name()
                                == atom.as_str()
                        }
                        _ => false,
                    }
                } else if imm.is_nil() {
                    matches!(probe_decoded, DecodedExecutionWord::Nil)
                } else if imm.is_empty_tuple() {
                    matches!(probe_decoded, DecodedExecutionWord::EmptyTuple)
                } else {
                    return Ok(None);
                };
                Ok(Some((matched, object_count, 1)))
            }
            PersistentRootProjection::Fragment { backing, resolved } => {
                if matches!(
                    probe_decoded,
                    DecodedExecutionWord::Small(_)
                        | DecodedExecutionWord::Atom(_)
                        | DecodedExecutionWord::Nil
                        | DecodedExecutionWord::EmptyTuple
                ) {
                    return Ok(Some((false, object_count, 1)));
                }
                let mut work = 1_usize;
                let Some(matched) =
                    compare_fragment_object(backing, resolved, probe_key, &mut work, max_work, 0)?
                else {
                    return Ok(None);
                };
                Ok(Some((matched, object_count, work)))
            }
            PersistentRootProjection::NestedMap => Ok(None),
        }
    }

    /// Copy the live objects of candidate `index` directly into `segment`'s
    /// vacant young tail as a proper list, returning
    /// `Some((list_word, physical_words, policy_words))` when all objects fit.
    #[doc(hidden)]
    pub fn try_append_candidate_bucket_to_segment(
        &self,
        index: usize,
        segment: &mut crate::RegionSetSegment<'_>,
    ) -> Result<Option<(crate::ExecutionWord, usize, usize)>, ResidentEtsSetStoreRejection> {
        let Some(candidate) = self.candidates.get(index) else {
            return Ok(None);
        };
        segment
            .try_append_ets_roots_list(candidate.value().objects())
            .map_err(|rejection| match rejection {
                crate::RegionSetTermBuildRejection::Allocation => {
                    ResidentEtsSetStoreRejection::Allocation
                }
                crate::RegionSetTermBuildRejection::Capacity => {
                    ResidentEtsSetStoreRejection::SystemLimit
                }
                _ => ResidentEtsSetStoreRejection::Invariant,
            })
    }
}

impl ResidentEtsHashQueryRoute {
    /// Number of same-hash candidates to compare exactly.
    #[must_use]
    pub fn candidate_count(&self) -> usize {
        self.route.candidate_count()
    }

    /// Clone one candidate key without exposing its persistent root.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    pub fn candidate(
        &self,
        index: usize,
    ) -> Result<Option<ResidentEtsHashCandidate>, ResidentEtsSetStoreRejection> {
        let candidate = self.route.candidate(index).map_err(ets_hamt_rejection)?;
        candidate
            .map(|candidate| {
                Ok(ResidentEtsHashCandidate {
                    key: ets_root_into_owned(candidate.key().clone()),
                    object_count: candidate.value().objects().len(),
                })
            })
            .transpose()
    }

    /// Select one exactly equal candidate proven by the upper semantic engine.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    pub fn select(
        self,
        index: usize,
    ) -> Result<ResidentEtsHashSelectedRoute, ResidentEtsSetStoreRejection> {
        let selected = self.route.select(index).map_err(ets_hamt_rejection)?;
        Ok(ResidentEtsHashSelectedRoute {
            vm: self.vm,
            fixed: self.fixed,
            object_count: self.object_count,
            live_key_count: self.live_key_count,
            selected,
        })
    }

    /// Prepare a callback-free absent-key insertion in exact collision order.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    #[allow(
        clippy::result_large_err,
        reason = "rejection preserves the exact move-only route and input owners without allocating"
    )]
    pub fn prepare_missing_insert(
        self,
        key: OwnedTerm,
        objects: Vec<OwnedTerm>,
        collision_insertion: usize,
    ) -> Result<ResidentEtsHashPreparedMutation, ResidentEtsHashMutationFailure> {
        self.prepare_missing_insert_inputs(
            ResidentEtsHashMutationInputs::Owned { key, objects },
            collision_insertion,
        )
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection preserves the exact move-only route and input owners without allocating"
    )]
    fn prepare_missing_insert_inputs(
        self,
        inputs: ResidentEtsHashMutationInputs,
        collision_insertion: usize,
    ) -> Result<ResidentEtsHashPreparedMutation, ResidentEtsHashMutationFailure> {
        let (key, bucket) = match inputs.persist() {
            Ok(inputs) => inputs,
            Err((inputs, rejection)) => {
                return Err(ResidentEtsHashMutationFailure {
                    route: ResidentEtsHashMutationRoute::Missing {
                        route: self,
                        collision_insertion,
                    },
                    inputs,
                    rejection,
                });
            }
        };
        let added = bucket.objects().len();
        let next_count = match self.object_count.checked_add(added) {
            Some(count) => count,
            None => {
                return Err(hash_missing_failure(
                    self,
                    key,
                    bucket,
                    collision_insertion,
                    ResidentEtsSetStoreRejection::SystemLimit,
                ));
            }
        };
        let Some(next_keys) = self.live_key_count.checked_add(1) else {
            return Err(hash_missing_failure(
                self,
                key,
                bucket,
                collision_insertion,
                ResidentEtsSetStoreRejection::SystemLimit,
            ));
        };
        match self
            .route
            .try_prepare_missing_insert(key, bucket, collision_insertion)
        {
            Ok(prepared) => {
                let mutation = prepared.commit().into_parts();
                Ok(ResidentEtsHashPreparedMutation {
                    version: ResidentEtsHashStoreVersion {
                        vm: self.vm,
                        fixed: self.fixed,
                        map: mutation.map,
                        object_count: next_count,
                        live_key_count: next_keys,
                    },
                    inserted: mutation.inserted,
                })
            }
            Err(error) => Err(hash_missing_error(
                self.vm,
                self.fixed,
                self.object_count,
                self.live_key_count,
                error,
            )),
        }
    }
}

impl ResidentEtsHashSelectedRoute {
    /// Clone a version-bound cursor over the selected bucket.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    pub fn objects(&self) -> Result<ResidentEtsObjectCursor, ResidentEtsSetStoreRejection> {
        let bucket = self.selected.value().map_err(ets_hamt_rejection)?;
        Ok(ResidentEtsObjectCursor {
            objects: bucket.clone(),
            next: 0,
        })
    }

    /// Replace the selected exact key and object bucket without callbacks.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    #[allow(
        clippy::result_large_err,
        reason = "rejection preserves the exact move-only route and input owners without allocating"
    )]
    pub fn prepare_replace(
        self,
        key: OwnedTerm,
        objects: Vec<OwnedTerm>,
    ) -> Result<ResidentEtsHashPreparedMutation, ResidentEtsHashMutationFailure> {
        self.prepare_replace_inputs(ResidentEtsHashMutationInputs::Owned { key, objects })
    }

    #[allow(
        clippy::result_large_err,
        reason = "rejection preserves the exact move-only route and input owners without allocating"
    )]
    fn prepare_replace_inputs(
        self,
        inputs: ResidentEtsHashMutationInputs,
    ) -> Result<ResidentEtsHashPreparedMutation, ResidentEtsHashMutationFailure> {
        let (key, bucket) = match inputs.persist() {
            Ok(inputs) => inputs,
            Err((inputs, rejection)) => {
                return Err(ResidentEtsHashMutationFailure {
                    route: ResidentEtsHashMutationRoute::Selected(self),
                    inputs,
                    rejection,
                });
            }
        };
        let old_len = match self.selected.value() {
            Ok(previous) => previous.objects().len(),
            Err(error) => {
                return Err(hash_selected_failure(
                    self,
                    key,
                    bucket,
                    ets_hamt_rejection(error),
                ));
            }
        };
        let Some(without_previous) = self.object_count.checked_sub(old_len) else {
            return Err(hash_selected_failure(
                self,
                key,
                bucket,
                ResidentEtsSetStoreRejection::Invariant,
            ));
        };
        let Some(next_count) = without_previous.checked_add(bucket.objects().len()) else {
            return Err(hash_selected_failure(
                self,
                key,
                bucket,
                ResidentEtsSetStoreRejection::SystemLimit,
            ));
        };
        let Some(next_keys) = self.live_key_count.checked_add(usize::from(old_len == 0)) else {
            return Err(hash_selected_failure(
                self,
                key,
                bucket,
                ResidentEtsSetStoreRejection::SystemLimit,
            ));
        };
        match self.selected.try_prepare_replace(key, bucket) {
            Ok(prepared) => {
                let mutation = prepared.commit().into_parts();
                Ok(ResidentEtsHashPreparedMutation {
                    version: ResidentEtsHashStoreVersion {
                        vm: self.vm,
                        fixed: self.fixed,
                        map: mutation.map,
                        object_count: next_count,
                        live_key_count: next_keys,
                    },
                    inserted: mutation.inserted,
                })
            }
            Err(error) => Err(hash_selected_error(
                self.vm,
                self.fixed,
                self.object_count,
                self.live_key_count,
                error,
            )),
        }
    }

    /// Prepare removal of the exactly selected key without callbacks.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection if storage admission, checked bounds, or
    /// VM-qualified term validation prevents completion.
    pub fn prepare_remove(
        self,
    ) -> Result<ResidentEtsHashPreparedRemoval, ResidentEtsHashRemovalFailure> {
        let removed_objects = match self.selected.value() {
            Ok(previous) => previous.objects().len(),
            Err(error) => {
                return Err(ResidentEtsHashRemovalFailure {
                    route: self,
                    rejection: ets_hamt_rejection(error),
                });
            }
        };
        let Some(next_count) = self.object_count.checked_sub(removed_objects) else {
            return Err(ResidentEtsHashRemovalFailure {
                route: self,
                rejection: ResidentEtsSetStoreRejection::Invariant,
            });
        };
        let Some(next_keys) = self
            .live_key_count
            .checked_sub(usize::from(removed_objects != 0))
        else {
            return Err(ResidentEtsHashRemovalFailure {
                route: self,
                rejection: ResidentEtsSetStoreRejection::Invariant,
            });
        };
        if self.fixed {
            let key = match self.selected.key() {
                Ok(key) => key.clone(),
                Err(error) => {
                    return Err(ResidentEtsHashRemovalFailure {
                        route: self,
                        rejection: ets_hamt_rejection(error),
                    });
                }
            };
            // Retain the canonical key seat, without retaining deleted rows.
            // A later traversal can qualify this deleted-key anchor until the
            // final fixation publishes its purge version.
            let empty = ResidentEtsObjectBucket(None);
            return match self.selected.try_prepare_replace(key, empty) {
                Ok(prepared) => {
                    let mutation = prepared.commit().into_parts();
                    Ok(ResidentEtsHashPreparedRemoval {
                        version: ResidentEtsHashStoreVersion {
                            vm: self.vm,
                            fixed: true,
                            map: mutation.map,
                            object_count: next_count,
                            live_key_count: next_keys,
                        },
                        removed_objects,
                    })
                }
                Err(error) => {
                    let (cause, selected, _key, _bucket) = error.into_parts();
                    Err(ResidentEtsHashRemovalFailure {
                        route: ResidentEtsHashSelectedRoute {
                            vm: self.vm,
                            fixed: true,
                            object_count: self.object_count,
                            live_key_count: self.live_key_count,
                            selected,
                        },
                        rejection: ets_hamt_rejection(cause),
                    })
                }
            };
        }
        match self.selected.try_prepare_remove() {
            Ok(prepared) => {
                let removed = prepared.commit();
                Ok(ResidentEtsHashPreparedRemoval {
                    version: ResidentEtsHashStoreVersion {
                        vm: self.vm,
                        fixed: self.fixed,
                        map: removed.map,
                        object_count: next_count,
                        live_key_count: next_keys,
                    },
                    removed_objects,
                })
            }
            Err(error) => Err(hash_removal_error(
                self.vm,
                self.fixed,
                self.object_count,
                self.live_key_count,
                error,
            )),
        }
    }
}

fn hash_removal_error(
    vm: VmIdentityDomain,
    fixed: bool,
    object_count: usize,
    live_key_count: usize,
    error: OtpHamtSelectedRemovalError<PersistentRoot, ResidentEtsObjectBucket>,
) -> ResidentEtsHashRemovalFailure {
    let (cause, selected) = error.into_parts();
    ResidentEtsHashRemovalFailure {
        route: ResidentEtsHashSelectedRoute {
            vm,
            fixed,
            object_count,
            live_key_count,
            selected,
        },
        rejection: ets_hamt_rejection(cause),
    }
}

fn hash_missing_error(
    vm: VmIdentityDomain,
    fixed: bool,
    object_count: usize,
    live_key_count: usize,
    error: OtpHamtMissingInsertError<PersistentRoot, ResidentEtsObjectBucket>,
) -> ResidentEtsHashMutationFailure {
    let (cause, route, key, bucket, _insertion) = error.into_parts();
    ResidentEtsHashMutationFailure {
        route: ResidentEtsHashMutationRoute::Missing {
            route: ResidentEtsHashQueryRoute {
                vm,
                fixed,
                object_count,
                live_key_count,
                route,
            },
            collision_insertion: _insertion,
        },
        inputs: ResidentEtsHashMutationInputs::Persistent { key, bucket },
        rejection: ets_hamt_rejection(cause),
    }
}

fn hash_selected_error(
    vm: VmIdentityDomain,
    fixed: bool,
    object_count: usize,
    live_key_count: usize,
    error: OtpHamtSelectedReplacementError<PersistentRoot, ResidentEtsObjectBucket>,
) -> ResidentEtsHashMutationFailure {
    let (cause, selected, key, bucket) = error.into_parts();
    ResidentEtsHashMutationFailure {
        route: ResidentEtsHashMutationRoute::Selected(ResidentEtsHashSelectedRoute {
            vm,
            fixed,
            object_count,
            live_key_count,
            selected,
        }),
        inputs: ResidentEtsHashMutationInputs::Persistent { key, bucket },
        rejection: ets_hamt_rejection(cause),
    }
}

fn hash_missing_failure(
    route: ResidentEtsHashQueryRoute,
    key: PersistentRoot,
    bucket: ResidentEtsObjectBucket,
    collision_insertion: usize,
    rejection: ResidentEtsSetStoreRejection,
) -> ResidentEtsHashMutationFailure {
    ResidentEtsHashMutationFailure {
        route: ResidentEtsHashMutationRoute::Missing {
            route,
            collision_insertion,
        },
        inputs: ResidentEtsHashMutationInputs::Persistent { key, bucket },
        rejection,
    }
}

fn hash_selected_failure(
    route: ResidentEtsHashSelectedRoute,
    key: PersistentRoot,
    bucket: ResidentEtsObjectBucket,
    rejection: ResidentEtsSetStoreRejection,
) -> ResidentEtsHashMutationFailure {
    ResidentEtsHashMutationFailure {
        route: ResidentEtsHashMutationRoute::Selected(route),
        inputs: ResidentEtsHashMutationInputs::Persistent { key, bucket },
        rejection,
    }
}

fn ets_hamt_rejection(
    rejection: OtpHamtError<core::convert::Infallible>,
) -> ResidentEtsSetStoreRejection {
    match rejection {
        OtpHamtError::Storage(_) => ResidentEtsSetStoreRejection::Allocation,
        OtpHamtError::Semantic(error) => match error {},
        OtpHamtError::SemanticContract(_)
        | OtpHamtError::DuplicateKey
        | OtpHamtError::MissingKey
        | OtpHamtError::Invariant(_) => ResidentEtsSetStoreRejection::Invariant,
    }
}

fn owned_into_ets_root(owned: OwnedTerm) -> PersistentRoot {
    match owned.storage {
        OwnedTermStorage::Inline(immediate) => PersistentRoot::inline(immediate),
        OwnedTermStorage::FragmentRoot(root) => PersistentRoot::from_module_literal_fragment(root),
        OwnedTermStorage::PersistentTermValue(source) => {
            PersistentRoot::from_persistent_term_source(source)
        }
        OwnedTermStorage::PersistentMap(edge) => PersistentRoot::from_nested_store_edge(edge),
    }
}

fn ets_root_into_owned(root: PersistentRoot) -> OwnedTerm {
    match root.into_map_pair_root() {
        PersistentMapPairRoot::Inline(immediate) => OwnedTerm {
            storage: OwnedTermStorage::Inline(immediate),
        },
        PersistentMapPairRoot::Fragment(root) => OwnedTerm {
            storage: OwnedTermStorage::FragmentRoot(root),
        },
        PersistentMapPairRoot::NestedMap(edge) => OwnedTerm {
            storage: OwnedTermStorage::PersistentMap(edge),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small(value: i64) -> OwnedTerm {
        OwnedTerm::portable_small(value).unwrap()
    }

    #[test]
    fn hash_routes_retain_opaque_inputs_across_refusal_and_remove_exactly() {
        let empty = ResidentEtsHashStoreVersion::new(VmIdentityDomain::new());
        let refusal =
            match empty
                .query(0x1234)
                .unwrap()
                .prepare_missing_insert(small(1), vec![small(10)], 1)
            {
                Ok(_) => panic!("invalid collision position must be rejected"),
                Err(failure) => failure,
            };
        assert_eq!(refusal.rejection(), ResidentEtsSetStoreRejection::Invariant);
        let refusal = match refusal.retry() {
            Ok(_) => panic!("retry must retain the invalid collision position"),
            Err(failure) => failure,
        };
        assert_eq!(refusal.rejection(), ResidentEtsSetStoreRejection::Invariant);
        drop(refusal);

        let one =
            match empty
                .query(0x1234)
                .unwrap()
                .prepare_missing_insert(small(1), vec![small(10)], 0)
            {
                Ok(prepared) => prepared.into_version(),
                Err(_) => panic!("valid missing insertion must prepare"),
            };
        assert_eq!(one.key_count(), 1);
        assert_eq!(one.object_count(), 1);
        let mut slots = one.begin_slots(4).unwrap();
        assert!(matches!(
            slots.advance(1).unwrap(),
            ResidentEtsHashSlotStep::Object { work: 1, .. }
        ));
        assert!(matches!(
            slots.advance(1).unwrap(),
            ResidentEtsHashSlotStep::Pending { work: 1 }
        ));
        assert!(matches!(
            slots.advance(1).unwrap(),
            ResidentEtsHashSlotStep::Pending { work: 1 }
        ));
        assert!(matches!(
            slots.advance(1).unwrap(),
            ResidentEtsHashSlotStep::SlotEnd {
                next_slot: 5,
                work: 1
            }
        ));
        assert!(one.begin_slots(17).is_err());
        let route = one.query(0x1234).unwrap();
        assert_eq!(route.candidate_count(), 1);
        assert_eq!(route.candidate(0).unwrap().unwrap().object_count, 1);
        let selected = route.select(0).unwrap();
        let removed = match selected.prepare_remove() {
            Ok(prepared) => prepared,
            Err(_) => panic!("selected key removal must prepare"),
        };
        assert_eq!(removed.removed_objects(), 1);
        assert_eq!(removed.into_version().key_count(), 0);

        let fixed = one.prepare_fixed_version();
        let removed = match fixed
            .query(0x1234)
            .unwrap()
            .select(0)
            .unwrap()
            .prepare_remove()
        {
            Ok(prepared) => prepared,
            Err(_) => panic!("fixed removal must retain its selected anchor"),
        };
        let anchored = removed.into_version();
        assert!(anchored.retains_deleted_anchors());
        let mut keys = anchored.begin_keys().unwrap();
        assert!(!keys.next().unwrap().unwrap().1);
        assert!(keys.next().unwrap().is_none());
        assert_eq!(anchored.object_count(), 0);
        assert_eq!(anchored.key_count(), 0);
        let route = anchored.query(0x1234).unwrap();
        assert_eq!(route.candidate_count(), 1);
        assert_eq!(route.candidate(0).unwrap().unwrap().object_count, 0);
        assert!(route.select(0).unwrap().objects().unwrap().is_empty());
        let revived = match anchored
            .query(0x1234)
            .unwrap()
            .select(0)
            .unwrap()
            .prepare_replace(small(1), vec![small(30)])
        {
            Ok(prepared) => prepared.into_version(),
            Err(_) => panic!("an anchor replacement must restore one live key"),
        };
        assert_eq!(revived.key_count(), 1);
        assert_eq!(revived.object_count(), 1);
        assert_eq!(anchored.key_count(), 0);

        let mut clear = match revived.prepare_anchor_transform(true) {
            Ok(transform) => transform,
            Err(_) => panic!("fixed clear cursor must admit"),
        };
        while !clear.resume(1).unwrap() {}
        let (cleared, original) = match clear.into_versions() {
            Ok(versions) => versions,
            Err(_) => panic!("completed clear must withdraw both versions"),
        };
        assert_eq!(original.object_count(), 1);
        assert_eq!(cleared.object_count(), 0);
        assert_eq!(cleared.key_count(), 0);
        assert_eq!(cleared.query(0x1234).unwrap().candidate_count(), 1);
        let mut purge = match cleared.prepare_anchor_transform(false) {
            Ok(transform) => transform,
            Err(_) => panic!("final purge cursor must admit"),
        };
        while !purge.resume(1).unwrap() {}
        let (purged, fixed_source) = match purge.into_versions() {
            Ok(versions) => versions,
            Err(_) => panic!("completed purge must retain its fixed source"),
        };
        assert!(fixed_source.retains_deleted_anchors());
        assert!(!purged.retains_deleted_anchors());
        assert_eq!(purged.query(0x1234).unwrap().candidate_count(), 0);

        assert_eq!(one.object_count(), 1, "old versions retain their live rows");
    }

    #[test]
    fn hash_bucket_replacement_preserves_the_callers_exact_object_multiplicity() {
        let empty = ResidentEtsHashStoreVersion::new(VmIdentityDomain::new());
        let one = match empty.query(0x84).unwrap().prepare_missing_insert(
            small(1),
            vec![small(10), small(20)],
            0,
        ) {
            Ok(prepared) => prepared.into_version(),
            Err(_) => panic!("one bag bucket must prepare"),
        };
        assert_eq!(one.object_count(), 2);
        let selected = one.query(0x84).unwrap().select(0).unwrap();
        let replaced =
            match selected.prepare_replace(small(1), vec![small(30), small(30), small(40)]) {
                Ok(prepared) => prepared.into_version(),
                Err(_) => panic!("one duplicate-bag bucket must prepare"),
            };
        assert_eq!(replaced.key_count(), 1);
        assert_eq!(replaced.object_count(), 3);
        let mut objects = replaced
            .query(0x84)
            .unwrap()
            .select(0)
            .unwrap()
            .objects()
            .unwrap();
        assert_eq!(objects.len(), 3);
        assert!(objects.next().unwrap().is_some());
        assert!(objects.next().unwrap().is_some());
        assert!(objects.next().unwrap().is_some());
        assert!(objects.next().unwrap().is_none());
    }

    #[test]
    fn hash_snapshot_budgets_sparse_fixed_anchors_in_both_directions() {
        let mut version = ResidentEtsHashStoreVersion::new(VmIdentityDomain::new());
        for key in 0..33 {
            version = match version.query(key as u64).unwrap().prepare_missing_insert(
                small(key),
                vec![small(key * 10), small(key * 10 + 1)],
                0,
            ) {
                Ok(prepared) => prepared.into_version(),
                Err(_) => panic!("original snapshot bucket prepares"),
            };
        }
        version = version.prepare_fixed_version();
        for key in 0..33 {
            if key == 16 {
                continue;
            }
            version = match version
                .query(key)
                .unwrap()
                .select(0)
                .unwrap()
                .prepare_remove()
            {
                Ok(prepared) => prepared.into_version(),
                Err(_) => panic!("fixed deletion prepares"),
            };
        }
        assert_eq!(version.statistics().kept_items, 32);
        for reverse in [false, true] {
            for budget in [1, 2, 7] {
                let mut cursor = version.begin_snapshot(reverse).unwrap();
                assert!(matches!(
                    cursor.advance(0).unwrap(),
                    ResidentEtsHashSnapshotStep::Pending { work: 0 }
                ));
                let mut values = Vec::new();
                let mut total = 0;
                let mut pending = 0;
                loop {
                    match cursor.advance(budget).unwrap() {
                        ResidentEtsHashSnapshotStep::Pending { work } => {
                            assert_eq!(work, budget);
                            total += work;
                            pending += 1;
                        }
                        ResidentEtsHashSnapshotStep::Object { object, work } => {
                            assert!((1..=budget).contains(&work));
                            total += work;
                            values.push(object.as_portable_small().unwrap());
                        }
                        ResidentEtsHashSnapshotStep::End { work } => {
                            assert!((1..=budget).contains(&work));
                            total += work;
                            break;
                        }
                    }
                }
                assert!(pending > 0, "sparse anchors retain a continuation");
                assert_eq!(total, 37, "each seat, object, advance and End is charged");
                assert_eq!(
                    values,
                    if reverse {
                        vec![161, 160]
                    } else {
                        vec![160, 161]
                    }
                );
            }
        }
    }

    #[test]
    fn hash_snapshot_retains_nested_store_objects_and_reports_work() {
        use super::super::persistent_map_store::{PersistentMapStore, PersistentNestedStoreEdge};
        let vm = VmIdentityDomain::new();
        let version = ResidentEtsHashStoreVersion::new(vm.clone());
        let store =
            Arc::new(PersistentMapStore::from_hamt_pairs_last_wins(vm, Vec::new()).unwrap());
        let edge = PersistentNestedStoreEdge::from_shared(Arc::clone(&store));
        let nested = PersistentRoot::from_nested_store_edge(edge.clone_for_root());
        let mut cursor = version.begin_snapshot(false).unwrap();
        cursor.objects = Some(Arc::from([nested]));
        let object = match cursor.advance(1).unwrap() {
            ResidentEtsHashSnapshotStep::Object { object, work: 1 } => object,
            _ => panic!("the nested Store root is one object"),
        };
        let OwnedTermStorage::PersistentMap(projected) = object.storage else {
            panic!("the exact nested Store owner remains opaque")
        };
        assert!(projected.same_store(&edge));
        assert_eq!(cursor.object_position, 1);
        assert!(matches!(
            cursor.advance(1).unwrap(),
            ResidentEtsHashSnapshotStep::Pending { work: 1 }
        ));
        assert!(matches!(
            cursor.advance(1).unwrap(),
            ResidentEtsHashSnapshotStep::End { work: 1 }
        ));
    }

    #[test]
    fn hash_snapshot_reverses_keys_and_objects_without_skipping_a_bucket() {
        let empty = ResidentEtsHashStoreVersion::new(VmIdentityDomain::new());
        let one = match empty.query(0x11).unwrap().prepare_missing_insert(
            small(1),
            vec![small(10), small(11)],
            0,
        ) {
            Ok(prepared) => prepared.into_version(),
            Err(_) => panic!("first snapshot bucket prepares"),
        };
        let two = match one.query(0x22).unwrap().prepare_missing_insert(
            small(2),
            vec![small(20), small(21)],
            0,
        ) {
            Ok(prepared) => prepared.into_version(),
            Err(_) => panic!("second snapshot bucket prepares"),
        };
        let collect = |reverse| {
            let mut snapshot = two.begin_snapshot(reverse).unwrap();
            let mut values = Vec::new();
            loop {
                match snapshot.advance(1).unwrap() {
                    ResidentEtsHashSnapshotStep::End { .. } => return values,
                    ResidentEtsHashSnapshotStep::Pending { .. } => continue,
                    ResidentEtsHashSnapshotStep::Object { object, .. } => {
                        let OwnedTermStorage::Inline(value) = object.storage else {
                            panic!("fixture objects are immediate")
                        };
                        values.push(value.as_small().unwrap());
                    }
                }
            }
        };
        let forward = collect(false);
        let mut reversed = forward.clone();
        reversed.reverse();
        assert_eq!(collect(true), reversed);
    }
}
