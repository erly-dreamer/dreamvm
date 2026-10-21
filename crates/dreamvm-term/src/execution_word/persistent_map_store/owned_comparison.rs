//! Exact immutable comparisons through the existing complete source schedule.

use super::super::fragment_lifecycle::{FragmentBuildRejection, SharedRootPublicationRejection};
use super::super::structural_fragment::StructuralFragmentSealRejection;
use super::*;

/// The result of one bounded exact-comparison slice.
#[doc(hidden)]
pub enum OwnedTermExactCompareProgress {
    /// The retained comparison needs another slice.
    Pending {
        /// Source and comparison units consumed by this slice.
        work_charged: usize,
    },
    /// The exact semantic ordering is available.
    Ready {
        /// Source and comparison units consumed by this slice.
        work_charged: usize,
        /// Exact ordering, including distinct numeric representations.
        ordering: Ordering,
    },
}

/// Structural container metadata for one selected detached source path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OwnedTermContainerShape {
    /// A tuple with its exact field count.
    Tuple {
        /// Exact tuple arity.
        arity: usize,
    },
    /// A cons cell.
    Cons,
    /// A map with its exact association count.
    Map {
        /// Exact map size.
        pair_count: usize,
    },
    /// A value outside the tuple, cons, and map families.
    Other,
}

/// The result of one bounded source-shape slice.
#[doc(hidden)]
pub enum OwnedTermContainerShapeProgress {
    /// The retained source needs another slice.
    Pending {
        /// Units consumed by this slice.
        work_charged: usize,
    },
    /// The selected structural metadata is available.
    Ready {
        /// Units consumed by this slice.
        work_charged: usize,
        /// Exact container metadata.
        shape: OwnedTermContainerShape,
    },
}

/// A refused slice with its charged work and retained continuation.
#[doc(hidden)]
pub struct OwnedTermExactCompareFailure {
    rejection: PersistentMapRejection,
    /// Units completed before the refused transition.
    pub work_charged: usize,
}

impl OwnedTermExactCompareFailure {
    /// Whether retrying after storage becomes available can make progress.
    pub fn is_storage_refusal(&self) -> bool {
        matches!(self.rejection, PersistentMapRejection::Storage { .. })
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Initial,
    Cross,
    Cohort,
    Schedule,
    Overrides,
    Left,
    Right,
    Compare,
    Shape,
    Lookup,
    Projection,
    Ready(Ordering),
}

/// Canonical owned sources and bounded traversal state for one exact pair.
///
/// Source paths contain semantic child ordinals. The complete cross-backing
/// census and map schedules precede path selection and comparison. Every
/// storage refusal preserves the canonical sources and the unconsumed edge;
/// no borrowed source or resident execution word survives a slice.
#[doc(hidden)]
pub struct OwnedTermExactCompareWorkspace {
    shape_only: bool,
    lookup_mode: bool,
    projection_mode: bool,
    projected: Option<OwnedSemanticRetainedMapValue>,
    lookup: Option<OwnedSemanticMapLookupCursor>,
    shape: Option<OwnedTermContainerShape>,
    left: OwnedTerm,
    right: OwnedTerm,
    phase: Phase,
    initial: Option<OwnedSemanticMapDiscovery>,
    cross: Option<OwnedSemanticCrossBackingDiscovery>,
    cohort: Option<OwnedSemanticFragmentScheduleCohort>,
    schedule: Option<OwnedSemanticCrossBackingSchedule>,
    left_path: OwnedSemanticRoleCursor,
    right_path: OwnedSemanticRoleCursor,
    pair: OwnedSemanticPairCursor<PreparedSemanticObject>,
}

impl OwnedTermExactCompareWorkspace {
    /// Retain two canonical sources and their semantic child paths.
    pub fn new(
        left: OwnedTerm,
        right: OwnedTerm,
        left_path: std::collections::VecDeque<usize>,
        right_path: std::collections::VecDeque<usize>,
    ) -> Self {
        let initial = Some(OwnedSemanticMapDiscovery::new(left.clone()));
        Self {
            shape_only: false,
            lookup_mode: false,
            projection_mode: false,
            projected: None,
            lookup: None,
            shape: None,
            left,
            right,
            initial,
            phase: Phase::Initial,
            cross: None,
            cohort: None,
            schedule: None,
            left_path: OwnedSemanticRoleCursor::new_deque(left_path),
            right_path: OwnedSemanticRoleCursor::new_deque(right_path),
            pair: OwnedSemanticPairCursor::new(),
        }
    }

    /// Retain one source and path for structural container projection.
    pub fn for_container_shape(source: OwnedTerm, path: std::collections::VecDeque<usize>) -> Self {
        let mut workspace = Self::new(source.clone(), source, path, Default::default());
        workspace.shape_only = true;
        workspace
    }

    /// Retain one canonical source and select an independently owned child.
    pub fn for_value_projection(
        source: OwnedTerm,
        path: std::collections::VecDeque<usize>,
    ) -> Self {
        let mut workspace = Self::new(source.clone(), source, path, Default::default());
        workspace.projection_mode = true;
        workspace
    }

    /// Advance an exact value selection through the complete source schedule.
    ///
    /// # Errors
    ///
    /// Returns a typed semantic, source, or storage failure when the workspace
    /// mode, work budget, or retained graph cannot complete this bounded step.
    /// The failure reports work already charged and retains the source owners.
    pub fn resume_value_projection(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedTermValueProjectionProgress, OwnedTermExactCompareFailure> {
        if !self.projection_mode {
            return Err(OwnedTermExactCompareFailure {
                rejection: PersistentMapRejection::SemanticContract {
                    message: "workspace is not a value projection",
                },
                work_charged: 0,
            });
        }
        match self.resume_slice(work_budget)? {
            OwnedTermExactCompareProgress::Pending { work_charged } => {
                Ok(OwnedTermValueProjectionProgress::Pending { work_charged })
            }
            OwnedTermExactCompareProgress::Ready { work_charged, .. } => {
                Ok(OwnedTermValueProjectionProgress::Ready { work_charged })
            }
        }
    }

    /// Transfer the exact selected value, retaining its source on refusal.
    ///
    /// # Errors
    ///
    /// Returns a non-storage failure if value projection is incomplete or has
    /// the wrong workspace mode. Publication refusal retains the selected source
    /// and distinguishes storage admission failure from an invalid projection.
    pub fn finish_value_projection(
        &mut self,
        lease: &SchedulerTermLease,
    ) -> Result<OwnedTerm, OwnedTermMapLookupFinishFailure> {
        if !self.projection_mode || !matches!(self.phase, Phase::Ready(_)) {
            return Err(OwnedTermMapLookupFinishFailure { storage: false });
        }
        let source = self
            .projected
            .take()
            .ok_or(OwnedTermMapLookupFinishFailure { storage: false })?;
        match source.into_owned(lease) {
            Ok(value) => Ok(value),
            Err((source, error)) => {
                self.projected = Some(source);
                Err(map_projection_failure(error))
            }
        }
    }

    /// Retain a map path and canonical key for the existing exact lookup cursor.
    pub fn for_map_lookup(
        map: OwnedTerm,
        key: OwnedTerm,
        path: std::collections::VecDeque<usize>,
    ) -> Self {
        let mut workspace = Self::new(map, key, path, Default::default());
        workspace.lookup_mode = true;
        workspace
    }

    /// Advance map lookup through the complete source schedule and exact keys.
    ///
    /// # Errors
    ///
    /// Returns a typed semantic, source, or storage failure when the workspace
    /// mode, work budget, or retained graph cannot complete this bounded step.
    /// The failure reports work already charged and retains the source owners.
    pub fn resume_map_lookup(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedTermExactCompareProgress, OwnedTermExactCompareFailure> {
        if !self.lookup_mode {
            return Err(OwnedTermExactCompareFailure {
                rejection: PersistentMapRejection::SemanticContract {
                    message: "workspace is not a map lookup",
                },
                work_charged: 0,
            });
        }
        self.resume_slice(work_budget)
    }

    /// Transfer a completed map value once, retaining its exact source on refusal.
    /// A missing key returns `None`; failed publication never changes that result.
    ///
    /// # Errors
    ///
    /// Returns a non-storage failure if map lookup is incomplete or has the
    /// wrong workspace mode. Source or publication rejection retains the exact
    /// lookup result and distinguishes storage failure from other refusals.
    ///
    /// # Panics
    ///
    /// Panics only if a completed lookup has lost its retained schedule or
    /// lookup cursor, an internal invariant violation.
    pub fn finish_map_lookup(
        &mut self,
        lease: &SchedulerTermLease,
    ) -> Result<Option<OwnedTerm>, OwnedTermMapLookupFinishFailure> {
        if !self.lookup_mode || !matches!(self.phase, Phase::Ready(_)) {
            return Err(OwnedTermMapLookupFinishFailure { storage: false });
        }
        let schedule = self
            .schedule
            .as_ref()
            .expect("complete map lookup schedule");
        let fragment_edge = |owner: usize| {
            schedule
                .fragments
                .get(owner)
                .and_then(|sorter| sorter.builder.discovery.edge.as_ref())
        };
        let nested_store = |store: usize| {
            let Some(OwnedSemanticCrossBackingStoreState::Ready(sorter)) = schedule.store.as_ref()
            else {
                return None;
            };
            sorter.builder.discovery.stores.get(store)
        };
        let (left, _) = schedule
            .borrowed_pair_sources(&fragment_edge, &nested_store)
            .map_err(|error| OwnedTermMapLookupFinishFailure {
                storage: matches!(error, PersistentMapRejection::Storage { .. }),
            })?;
        self.lookup
            .as_mut()
            .expect("completed map lookup cursor")
            .finish_owned(&left, lease)
            .map_err(|error| {
                let storage = matches!(
                    error,
                    OwnedSemanticMapLookupFinishRejection::Lookup(
                        PersistentMapRejection::Storage { .. },
                    ) | OwnedSemanticMapLookupFinishRejection::Projection(
                        OwnedSemanticResultProjectionRejection::Detach(
                            RegionSetFragmentDetachRejection::AllocationFailure,
                        ),
                    ) | OwnedSemanticMapLookupFinishRejection::Projection(
                        OwnedSemanticResultProjectionRejection::Detach(
                            RegionSetFragmentDetachRejection::Structural(
                                StructuralFragmentSealRejection::TemporaryAllocation,
                            ),
                        ),
                    ) | OwnedSemanticMapLookupFinishRejection::Projection(
                        OwnedSemanticResultProjectionRejection::Detach(
                            RegionSetFragmentDetachRejection::Fragment(
                                FragmentBuildRejection::ManifestStorage,
                            ),
                        ),
                    ) | OwnedSemanticMapLookupFinishRejection::Projection(
                        OwnedSemanticResultProjectionRejection::Publish(
                            OwnedTermPublicationRejection::Roots(
                                SharedRootPublicationRejection::Storage
                                    | SharedRootPublicationRejection::FaultInjected,
                            ),
                        ),
                    )
                );
                OwnedTermMapLookupFinishFailure { storage }
            })
    }

    /// A refused transition can restart its read-only census from the exact
    /// retained sources. No externally visible action has occurred.
    fn restart_census(&mut self) {
        self.initial = Some(OwnedSemanticMapDiscovery::new(self.left.clone()));
        self.cross = None;
        self.cohort = None;
        self.schedule = None;
        self.phase = Phase::Initial;
    }

    fn step(&mut self) -> Result<Option<Ordering>, PersistentMapRejection> {
        match self.phase {
            Phase::Initial => {
                let stage = self.initial.as_mut().expect("initial comparison census");
                match stage.resume(1)? {
                    OwnedSemanticMapDiscoveryProgress::Pending { .. } => {}
                    OwnedSemanticMapDiscoveryProgress::NeedCapacity { required, .. } => {
                        stage.reserve_capacity(required)?
                    }
                    OwnedSemanticMapDiscoveryProgress::Ready { .. } => {
                        let initial = self.initial.take().expect("completed initial census");
                        match OwnedSemanticCrossBackingDiscovery::new_pair(
                            initial,
                            self.right.clone(),
                        ) {
                            Ok(cross) => {
                                self.cross = Some(cross);
                                self.phase = Phase::Cross;
                            }
                            Err(error) => {
                                self.restart_census();
                                return Err(error);
                            }
                        }
                    }
                }
            }
            Phase::Cross => {
                let stage = self
                    .cross
                    .as_mut()
                    .expect("cross-backing comparison census");
                match stage.resume(1)? {
                    OwnedSemanticCrossBackingProgress::Pending { .. } => {}
                    OwnedSemanticCrossBackingProgress::NeedInitialCapacity { required, .. } => {
                        stage.reserve_initial_capacity(required)?
                    }
                    OwnedSemanticCrossBackingProgress::NeedStoreCapacity { required, .. } => {
                        stage.reserve_store_capacity(required)?
                    }
                    OwnedSemanticCrossBackingProgress::NeedForeignCapacity {
                        required_sources,
                        required_indices,
                        ..
                    } => stage.reserve_foreign_capacity(required_sources, required_indices)?,
                    OwnedSemanticCrossBackingProgress::NeedMapCapacity {
                        source, required, ..
                    } => stage.reserve_map_capacity(source, required)?,
                    OwnedSemanticCrossBackingProgress::Ready { .. } => {
                        let cross = self.cross.take().expect("completed cross-backing census");
                        match OwnedSemanticFragmentScheduleCohort::new(cross) {
                            Ok(cohort) => {
                                self.cohort = Some(cohort);
                                self.phase = Phase::Cohort;
                            }
                            Err(error) => {
                                self.restart_census();
                                return Err(error);
                            }
                        }
                    }
                }
            }
            Phase::Cohort => {
                let stage = self.cohort.as_mut().expect("comparison Fragment schedules");
                match stage.resume(1)? {
                    OwnedSemanticFragmentCohortProgress::Pending { .. } => {}
                    OwnedSemanticFragmentCohortProgress::NeedCapacity {
                        required_sorted, ..
                    } => stage.reserve_sorted(required_sorted)?,
                    OwnedSemanticFragmentCohortProgress::NeedOrderCapacity { required, .. } => {
                        stage.reserve_order_capacity(required)?
                    }
                    OwnedSemanticFragmentCohortProgress::NeedScratch { required, .. } => {
                        stage.reserve_scratch(required)?
                    }
                    OwnedSemanticFragmentCohortProgress::NeedPairCapacity {
                        required_tasks,
                        required_seen,
                        ..
                    } => stage.reserve_pair_capacity(required_tasks, required_seen)?,
                    OwnedSemanticFragmentCohortProgress::Ready { .. } => {
                        let cohort = self.cohort.take().expect("completed Fragment schedules");
                        match OwnedSemanticCrossBackingSchedule::new(cohort) {
                            Ok(schedule) => {
                                self.schedule = Some(schedule);
                                self.phase = Phase::Schedule;
                            }
                            Err(error) => {
                                self.restart_census();
                                return Err(error);
                            }
                        }
                    }
                }
            }
            Phase::Schedule => {
                let stage = self.schedule.as_mut().expect("comparison Store schedule");
                match stage.resume(1)? {
                    OwnedSemanticCrossBackingScheduleProgress::Pending { .. } => {}
                    OwnedSemanticCrossBackingScheduleProgress::NeedOrderCapacity {
                        required,
                        ..
                    } => stage.reserve_order_capacity(required)?,
                    OwnedSemanticCrossBackingScheduleProgress::NeedOverrideCapacity {
                        required,
                        ..
                    } => stage.reserve_override_capacity(required)?,
                    OwnedSemanticCrossBackingScheduleProgress::NeedDependencyCapacity {
                        required,
                        ..
                    } => stage.reserve_dependency_capacity(required)?,
                    OwnedSemanticCrossBackingScheduleProgress::NeedDependencyGraphCapacity {
                        required_ranges,
                        required_edges,
                        ..
                    } => {
                        stage.reserve_dependency_graph_capacity(required_ranges, required_edges)?
                    }
                    OwnedSemanticCrossBackingScheduleProgress::NeedFragmentDependencyCapacity {
                        required,
                        ..
                    } => stage.reserve_fragment_dependency_capacity(required)?,
                    OwnedSemanticCrossBackingScheduleProgress::NeedScratch { required, .. } => {
                        stage.reserve_scratch(required)?
                    }
                    OwnedSemanticCrossBackingScheduleProgress::NeedPairCapacity {
                        required_tasks,
                        required_seen,
                        ..
                    } => stage.reserve_pair_capacity(required_tasks, required_seen)?,
                    OwnedSemanticCrossBackingScheduleProgress::Ready { .. } => {
                        self.phase = Phase::Overrides
                    }
                }
            }
            Phase::Overrides => {
                let stage = self
                    .schedule
                    .as_mut()
                    .expect("comparison opaque-map routing");
                match stage.resume_overrides(1)? {
                    OwnedSemanticOverrideProgress::Pending { .. } => {}
                    OwnedSemanticOverrideProgress::NeedCapacity { required, .. } => {
                        stage.reserve_override_capacity(required)?
                    }
                    OwnedSemanticOverrideProgress::Ready { .. } => self.phase = Phase::Left,
                }
            }
            Phase::Left
            | Phase::Right
            | Phase::Compare
            | Phase::Shape
            | Phase::Lookup
            | Phase::Projection => {
                let schedule = self
                    .schedule
                    .as_ref()
                    .expect("complete comparison schedule");
                let fragment_edge = |owner: usize| {
                    schedule
                        .fragments
                        .get(owner)
                        .and_then(|sorter| sorter.builder.discovery.edge.as_ref())
                };
                let nested_store = |store: usize| {
                    let Some(OwnedSemanticCrossBackingStoreState::Ready(sorter)) =
                        schedule.store.as_ref()
                    else {
                        return None;
                    };
                    sorter.builder.discovery.stores.get(store)
                };
                let (left, right) =
                    schedule.borrowed_pair_sources(&fragment_edge, &nested_store)?;
                match self.phase {
                    Phase::Left => match self.left_path.resume(&left, 1)? {
                        OwnedSemanticRoleProgress::Pending { .. } => {}
                        OwnedSemanticRoleProgress::Ready { .. } => {
                            self.phase = if self.projection_mode {
                                Phase::Projection
                            } else if self.shape_only {
                                Phase::Shape
                            } else {
                                Phase::Right
                            }
                        }
                    },
                    Phase::Right => match self.right_path.resume(&right, 1)? {
                        OwnedSemanticRoleProgress::Pending { .. } => {}
                        OwnedSemanticRoleProgress::Ready { .. } => {
                            if self.lookup_mode {
                                self.lookup = Some(OwnedSemanticMapLookupCursor::new(
                                    self.left_path.selected()?,
                                    self.right_path.selected()?,
                                ));
                                self.phase = Phase::Lookup;
                            } else {
                                self.phase = Phase::Compare;
                            }
                        }
                    },
                    Phase::Projection => {
                        self.projected = Some(retain_source_locus(
                            &left,
                            self.left_path.selected()?,
                            &self.left,
                        )?);
                        self.phase = Phase::Ready(Ordering::Equal);
                        return Ok(Some(Ordering::Equal));
                    }
                    Phase::Shape => {
                        let value = OwnedSemanticPairCursor::<PreparedSemanticObject>::value_at(
                            &left,
                            self.left_path.selected()?,
                        )?;
                        self.shape = Some(match value {
                            SemanticValue::Scalar(SemanticScalar::EmptyTuple) => {
                                OwnedTermContainerShape::Tuple { arity: 0 }
                            }
                            SemanticValue::Scalar(_) => OwnedTermContainerShape::Other,
                            SemanticValue::Object(object) => {
                                match left.object_header_borrowed(object)? {
                                    SemanticObjectHeader::Tuple { arity } => {
                                        OwnedTermContainerShape::Tuple { arity }
                                    }
                                    SemanticObjectHeader::Cons => OwnedTermContainerShape::Cons,
                                    SemanticObjectHeader::Map { pair_count, .. } => {
                                        OwnedTermContainerShape::Map { pair_count }
                                    }
                                    _ => OwnedTermContainerShape::Other,
                                }
                            }
                        });
                        self.phase = Phase::Ready(Ordering::Equal);
                        return Ok(Some(Ordering::Equal));
                    }
                    Phase::Lookup => {
                        let cursor = self.lookup.as_mut().expect("retained map lookup cursor");
                        match cursor.resume(&left, &right, 1)? {
                            OwnedSemanticMapLookupProgress::Pending { .. } => {}
                            OwnedSemanticMapLookupProgress::NeedCapacity {
                                required_tasks,
                                required_seen,
                                ..
                            } => cursor.reserve_capacity(required_tasks, required_seen)?,
                            OwnedSemanticMapLookupProgress::Found { .. } => {
                                self.phase = Phase::Ready(Ordering::Equal);
                                return Ok(Some(Ordering::Equal));
                            }
                            OwnedSemanticMapLookupProgress::Missing { .. } => {
                                self.phase = Phase::Ready(Ordering::Less);
                                return Ok(Some(Ordering::Less));
                            }
                        }
                    }
                    Phase::Compare => {
                        let left = PreparedSemanticLocusSource {
                            source: &left,
                            locus: self.left_path.selected()?,
                        };
                        let right = PreparedSemanticLocusSource {
                            source: &right,
                            locus: self.right_path.selected()?,
                        };
                        match self.pair.resume(&left, &right, 1)? {
                            OwnedSemanticPairProgress::Pending { .. } => {}
                            OwnedSemanticPairProgress::NeedCapacity {
                                required_tasks,
                                required_seen,
                                ..
                            } => self.pair.reserve_capacity(required_tasks, required_seen)?,
                            OwnedSemanticPairProgress::Ready { ordering, .. } => {
                                self.phase = Phase::Ready(ordering);
                                return Ok(Some(ordering));
                            }
                        }
                    }
                    _ => unreachable!("selected comparison phase"),
                }
            }
            Phase::Ready(ordering) => return Ok(Some(ordering)),
        }
        Ok(None)
    }

    /// Advance a structural projection through the same bounded source stages.
    ///
    /// # Errors
    ///
    /// Returns a typed semantic, source, or storage failure when the workspace
    /// mode, work budget, or retained graph cannot complete this bounded step.
    /// The failure reports work already charged and retains the source owners.
    ///
    /// # Panics
    ///
    /// Panics only if a completed shape projection has no recorded shape, an
    /// internal invariant violation.
    pub fn resume_container_shape(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedTermContainerShapeProgress, OwnedTermExactCompareFailure> {
        if !self.shape_only {
            return Err(OwnedTermExactCompareFailure {
                rejection: PersistentMapRejection::SemanticContract {
                    message: "comparison workspace is not a shape projection",
                },
                work_charged: 0,
            });
        }
        match self.resume_slice(work_budget)? {
            OwnedTermExactCompareProgress::Pending { work_charged } => {
                Ok(OwnedTermContainerShapeProgress::Pending { work_charged })
            }
            OwnedTermExactCompareProgress::Ready { work_charged, .. } => {
                Ok(OwnedTermContainerShapeProgress::Ready {
                    work_charged,
                    shape: self.shape.expect("completed selected shape projection"),
                })
            }
        }
    }

    /// Advance an exact pair through at most `work_budget` bounded units.
    /// A workspace constructed for container metadata refuses this operation.
    ///
    /// # Errors
    ///
    /// Returns a typed semantic, source, or storage failure when the workspace
    /// mode, work budget, or retained graph cannot complete this bounded step.
    /// The failure reports work already charged and retains the source owners.
    pub fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedTermExactCompareProgress, OwnedTermExactCompareFailure> {
        if self.shape_only || self.lookup_mode || self.projection_mode {
            return Err(OwnedTermExactCompareFailure {
                rejection: PersistentMapRejection::SemanticContract {
                    message: "shape workspace is not an exact comparison",
                },
                work_charged: 0,
            });
        }
        self.resume_slice(work_budget)
    }

    /// Advance at most `work_budget` existing source or pair units. Capacity
    /// handling and source-stage transitions each consume one unit as well.
    fn resume_slice(
        &mut self,
        work_budget: usize,
    ) -> Result<OwnedTermExactCompareProgress, OwnedTermExactCompareFailure> {
        if work_budget == 0 {
            return Err(OwnedTermExactCompareFailure {
                rejection: PersistentMapRejection::SemanticContract {
                    message: "owned comparison needs work budget",
                },
                work_charged: 0,
            });
        }
        for work_charged in 0..work_budget {
            match self.step() {
                Ok(Some(ordering)) => {
                    return Ok(OwnedTermExactCompareProgress::Ready {
                        work_charged: work_charged + 1,
                        ordering,
                    });
                }
                Ok(None) => {}
                Err(rejection) => {
                    return Err(OwnedTermExactCompareFailure {
                        rejection,
                        work_charged,
                    });
                }
            }
        }
        Ok(OwnedTermExactCompareProgress::Pending {
            work_charged: work_budget,
        })
    }
}

/// Refusal of the retained map value's canonical publication.
#[doc(hidden)]
pub struct OwnedTermMapLookupFinishFailure {
    storage: bool,
}
impl OwnedTermMapLookupFinishFailure {
    /// Whether the retained value can be retried after storage becomes available.
    pub fn is_storage_refusal(&self) -> bool {
        self.storage
    }
}

/// Progress of a bounded canonical source-value selection.
#[doc(hidden)]
pub enum OwnedTermValueProjectionProgress {
    /// Selection retains its source and requires another slice.
    Pending {
        /// Source units completed in this slice.
        work_charged: usize,
    },
    /// Selection is ready for its single canonical publication.
    Ready {
        /// Source units completed in this slice.
        work_charged: usize,
    },
}

fn map_projection_failure(
    error: OwnedSemanticResultProjectionRejection,
) -> OwnedTermMapLookupFinishFailure {
    let storage = matches!(
        error,
        OwnedSemanticResultProjectionRejection::Detach(
            RegionSetFragmentDetachRejection::AllocationFailure
        ) | OwnedSemanticResultProjectionRejection::Detach(
            RegionSetFragmentDetachRejection::Structural(
                StructuralFragmentSealRejection::TemporaryAllocation
            )
        ) | OwnedSemanticResultProjectionRejection::Detach(
            RegionSetFragmentDetachRejection::Fragment(FragmentBuildRejection::ManifestStorage)
        ) | OwnedSemanticResultProjectionRejection::Publish(OwnedTermPublicationRejection::Roots(
            SharedRootPublicationRejection::Storage | SharedRootPublicationRejection::FaultInjected
        ))
    );
    OwnedTermMapLookupFinishFailure { storage }
}

fn retain_source_locus(
    source: &PreparedSemanticSource<'_>,
    locus: OwnedSemanticValueLocus<PreparedSemanticObject>,
    root: &OwnedTerm,
) -> Result<OwnedSemanticRetainedMapValue, PersistentMapRejection> {
    let OwnedSemanticValueLocus::Child { object, index } = locus else {
        return Ok(OwnedSemanticRetainedMapValue::Owned(root.clone()));
    };
    let (owner, word) = match object {
        PreparedSemanticObject::Map(SemanticMapLocation::Store(store)) => {
            let count = source.nested_order(store)?.len;
            let (pair, side) = if index < count {
                (index, NestedRootSide::Key)
            } else {
                (
                    index
                        .checked_sub(count)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                    NestedRootSide::Value,
                )
            };
            return match source
                .nested_root(store, pair, side)?
                .clone_for_map_pair_import()
            {
                PersistentMapPairRoot::Inline(value) => {
                    Ok(OwnedSemanticRetainedMapValue::Owned(OwnedTerm {
                        storage: OwnedTermStorage::Inline(value),
                    }))
                }
                PersistentMapPairRoot::Fragment(value) => {
                    Ok(OwnedSemanticRetainedMapValue::Owned(OwnedTerm {
                        storage: OwnedTermStorage::FragmentRoot(value),
                    }))
                }
                PersistentMapPairRoot::NestedMap(value) => {
                    Ok(OwnedSemanticRetainedMapValue::Nested(value))
                }
            };
        }
        PreparedSemanticObject::Map(SemanticMapLocation::Fragment { owner, map }) => {
            let plan = source.fragment_plan(owner)?;
            let object = *plan
                .maps
                .get(map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let order = plan
                .order(map)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            if index >= order.field_count {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            let pair = if index < order.pair_count {
                index
            } else {
                index - order.pair_count
            };
            let (key, value) = plan.ordered_pair(source.fragment_edge(owner)?, object, pair)?;
            (owner, if index < order.pair_count { key } else { value })
        }
        PreparedSemanticObject::Fragment { owner, object } => {
            let backing = source.fragment_edge(owner)?.fragment_backing()?;
            let word = if object.shape() == FragmentObjectShape::NativeRecord {
                backing
                    .native_record_projection(object)?
                    .value(index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            } else {
                *backing
                    .object_fields(object)?
                    .get(index)
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?
            };
            (owner, word)
        }
    };
    let owned = match word.decode()? {
        DecodedFragmentStorageWord::Small(value) => OwnedTerm::portable_small(value)
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?,
        DecodedFragmentStorageWord::Atom(index) => OwnedTerm::portable_atom(
            atom_registry::resolve(index)
                .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index })?
                .atom_index()
                .atom()
                .clone(),
        ),
        DecodedFragmentStorageWord::EmptyTuple => OwnedTerm::portable_empty_tuple(),
        DecodedFragmentStorageWord::Nil => OwnedTerm::portable_nil(),
        DecodedFragmentStorageWord::Local(reference) => {
            let edge = source.fragment_edge(owner)?;
            let object = edge.fragment_backing()?.resolve_reference(reference)?;
            if let Some(store) = source
                .fragment_map_store_overrides
                .and_then(|overrides| overrides.get(&(owner, object)))
                .copied()
            {
                return Ok(OwnedSemanticRetainedMapValue::Nested(
                    source.nested_store_edge(store)?.clone_for_root(),
                ));
            }
            OwnedTerm::from_persistent_map_pair_fragment(
                edge.select_semantic_child(object)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
            )
        }
        DecodedFragmentStorageWord::Header(_) => {
            return Err(PersistentMapRejection::InvalidFragmentWord);
        }
    };
    Ok(OwnedSemanticRetainedMapValue::Owned(owned))
}
