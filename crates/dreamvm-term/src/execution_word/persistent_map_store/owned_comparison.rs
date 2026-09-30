//! Exact immutable comparisons through the existing complete source schedule.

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
            Phase::Left | Phase::Right | Phase::Compare => {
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
                        OwnedSemanticRoleProgress::Ready { .. } => self.phase = Phase::Right,
                    },
                    Phase::Right => match self.right_path.resume(&right, 1)? {
                        OwnedSemanticRoleProgress::Pending { .. } => {}
                        OwnedSemanticRoleProgress::Ready { .. } => self.phase = Phase::Compare,
                    },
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

    /// Advance at most `work_budget` existing source or pair units. Capacity
    /// handling and source-stage transitions each consume one unit as well.
    pub fn resume(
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
