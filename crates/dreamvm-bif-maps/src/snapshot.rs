//! Selected direct-map snapshot continuations.
//!
//! The continuation retains only one opaque process-owned map snapshot and its
//! accumulating result. Store selection, term construction, complete root
//! admission, and publication stay behind `YieldingResumeContext`.

use dreamvm_error::{
    NativeOutcome, YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingMapSnapshotDirection, YieldingMapSnapshotId, YieldingMapSnapshotRole,
    YieldingMapSnapshotBatchStep, YieldingMapSnapshotSeed, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};

const REDUCTIONS_PER_ASSOCIATION: u32 = 4;
const REDUCTIONS_PER_SLICE: usize = 4_000;
const ASSOCIATIONS_PER_SLICE: usize = REDUCTIONS_PER_SLICE / REDUCTIONS_PER_ASSOCIATION as usize;

pub(crate) fn start_map_snapshot(role: YieldingMapSnapshotRole) -> NativeOutcome {
    NativeOutcome::Yielding(selected_map_snapshot_start(role))
}

pub(crate) fn selected_map_snapshot_start(role: YieldingMapSnapshotRole) -> YieldingBifStart {
    YieldingBifStart::new(MapSnapshotSeed { role })
}

struct MapSnapshotSeed {
    role: YieldingMapSnapshotRole,
}

impl YieldingBifSeed for MapSnapshotSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [YieldingRootSeed::Argument(0), YieldingRootSeed::Nil]
            .get(index)
            .copied()
    }

    fn map_snapshot_seed_count(&self) -> usize {
        1
    }

    fn map_snapshot_seed(&self, index: usize) -> Option<YieldingMapSnapshotSeed> {
        (index == 0).then_some(YieldingMapSnapshotSeed::new(
            0,
            YieldingMapSnapshotDirection::Reverse,
            self.role,
        ))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [_map, accumulator] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        let [snapshot] = map_snapshots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        Ok(Box::new(MapSnapshotContinuation {
            snapshot: *snapshot,
            accumulator: *accumulator,
        }))
    }
}

struct MapSnapshotContinuation {
    snapshot: YieldingMapSnapshotId,
    accumulator: YieldingRootId,
}

impl YieldingBifContinuation for MapSnapshotContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut completed = 0;
        while completed < ASSOCIATIONS_PER_SLICE {
            let limit = (ASSOCIATIONS_PER_SLICE - completed).min(64);
            match context.advance_map_snapshot_batch(self.snapshot, self.accumulator, limit)? {
                YieldingMapSnapshotBatchStep::Pending { reductions } => {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: reductions_for(completed).saturating_add(
                            u32::try_from(reductions.max(1)).unwrap_or(u32::MAX),
                        ),
                    });
                }
                YieldingMapSnapshotBatchStep::End => {
                    context.return_root(self.accumulator)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: reductions_for(completed),
                    });
                }
                YieldingMapSnapshotBatchStep::Advanced {
                    associations,
                    has_more,
                } => {
                    if associations == 0 || associations > limit {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                    completed += associations;
                    if !has_more {
                        context.return_root(self.accumulator)?;
                        return Ok(YieldingBifStep::Complete {
                            reductions: reductions_for(completed),
                        });
                    }
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: REDUCTIONS_PER_SLICE as u32,
        })
    }
}

fn reductions_for(associations: usize) -> u32 {
    u32::try_from(associations)
        .expect("one map snapshot slice is bounded")
        .saturating_mul(REDUCTIONS_PER_ASSOCIATION)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use dreamvm_error::{
        YieldingBuildTarget, YieldingEquality, YieldingListCell, YieldingMapSnapshotStep,
        YieldingResumeDestination,
    };

    use super::*;

    fn root(index: usize) -> YieldingRootId {
        YieldingRootId::from_resident_parts(
            NonZeroU64::new(1).unwrap(),
            index,
            NonZeroU64::new(1).unwrap(),
        )
    }

    struct SnapshotDestination {
        end: usize,
        visited: usize,
        pending_once: Option<usize>,
        calls: Vec<(YieldingMapSnapshotId, YieldingRootId)>,
        returned: Option<YieldingRootId>,
    }

    impl SnapshotDestination {
        fn new(end: usize) -> Self {
            Self {
                end,
                visited: 0,
                pending_once: None,
                calls: Vec::new(),
                returned: None,
            }
        }
    }

    impl YieldingResumeDestination for SnapshotDestination {
        fn pop_list_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingListCell, YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn tuple_arity(
            &mut self,
            _tuple: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn retain_tuple_element(
            &mut self,
            _tuple: YieldingRootId,
            _index: usize,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn retain_root(
            &mut self,
            _source: YieldingRootId,
        ) -> Result<YieldingRootId, YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn release_root(&mut self, _root: YieldingRootId) -> Result<(), YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn roots_equal(
            &mut self,
            _left: YieldingRootId,
            _right: YieldingRootId,
            _relation: YieldingEquality,
        ) -> Result<bool, YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn root_hash(&mut self, _root: YieldingRootId) -> Result<u64, YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn binary_len(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<usize>, YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn copy_binary_window(
            &mut self,
            _root: YieldingRootId,
            _start: usize,
            _destination: &mut [u8],
        ) -> Result<bool, YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn small_integer(
            &mut self,
            _root: YieldingRootId,
        ) -> Result<Option<i64>, YieldingResumeFailure> {
            Err(YieldingResumeFailure::InvalidRoot)
        }

        fn install_map_snapshot_step(
            &mut self,
            snapshot: YieldingMapSnapshotId,
            accumulator: YieldingRootId,
        ) -> Result<YieldingMapSnapshotStep, YieldingResumeFailure> {
            self.calls.push((snapshot, accumulator));
            if let Some(reductions) = self.pending_once.take() {
                return Ok(YieldingMapSnapshotStep::Pending { reductions });
            }
            if self.visited >= self.end {
                return Ok(YieldingMapSnapshotStep::End);
            }
            self.visited += 1;
            Ok(YieldingMapSnapshotStep::Advanced {
                has_more: self.visited < self.end,
            })
        }

        fn install_term_plan(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
            _local_roots: &[YieldingRootId],
            _target: YieldingBuildTarget,
        ) -> Result<(), YieldingResumeFailure> {
            Err(YieldingResumeFailure::Build)
        }

        fn install_return_root(
            &mut self,
            root: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            self.returned = Some(root);
            Ok(())
        }

        fn install_badarg(&mut self) -> Result<(), YieldingResumeFailure> {
            Err(YieldingResumeFailure::Build)
        }

        fn install_length_badarg(
            &mut self,
            _original: YieldingRootId,
        ) -> Result<(), YieldingResumeFailure> {
            Err(YieldingResumeFailure::Build)
        }
    }

    fn continuation(role: YieldingMapSnapshotRole) -> Box<dyn YieldingBifContinuation> {
        let NativeOutcome::Yielding(start) = start_map_snapshot(role) else {
            panic!("selected map snapshots always yield an admission")
        };
        assert_eq!(start.root_seed_count(), 2);
        assert_eq!(start.root_seed(0), Some(YieldingRootSeed::Argument(0)));
        assert_eq!(start.root_seed(1), Some(YieldingRootSeed::Nil));
        assert_eq!(start.map_snapshot_seed_count(), 1);
        assert_eq!(
            start.map_snapshot_seed(0),
            Some(YieldingMapSnapshotSeed::new(
                0,
                YieldingMapSnapshotDirection::Reverse,
                role,
            ))
        );
        start.bind(&[root(0), root(1)], &[snapshot(0)]).unwrap()
    }

    fn snapshot(index: usize) -> YieldingMapSnapshotId {
        YieldingMapSnapshotId::from_resident_parts(
            NonZeroU64::new(1).unwrap(),
            index,
            NonZeroU64::new(1).unwrap(),
        )
    }

    #[test]
    fn each_result_role_uses_reverse_store_order_and_exact_end() {
        for role in [
            YieldingMapSnapshotRole::Association,
            YieldingMapSnapshotRole::Key,
            YieldingMapSnapshotRole::Value,
        ] {
            let mut continuation = continuation(role);
            let mut destination = SnapshotDestination::new(3);
            let mut context = YieldingResumeContext::new(&mut destination);
            assert!(matches!(
                continuation.resume(&mut context).unwrap(),
                YieldingBifStep::Complete { reductions: 12 }
            ));
            assert_eq!(
                context.into_terminal(),
                dreamvm_error::YieldingResumeTerminal::Returned
            );
            assert_eq!(destination.returned, Some(root(1)));
            assert_eq!(destination.calls, vec![(snapshot(0), root(1)); 3]);
        }
    }

    #[test]
    fn exact_slice_boundary_yields_without_lookahead_then_completes() {
        let mut continuation = continuation(YieldingMapSnapshotRole::Association);
        let mut destination = SnapshotDestination::new(ASSOCIATIONS_PER_SLICE + 1);
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Yielded { reductions: 4_000 }
        ));
        assert_eq!(
            context.into_terminal(),
            dreamvm_error::YieldingResumeTerminal::Active
        );
        assert_eq!(destination.calls.len(), ASSOCIATIONS_PER_SLICE);

        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 4 }
        ));
        assert_eq!(destination.calls.len(), ASSOCIATIONS_PER_SLICE + 1);
        assert_eq!(destination.returned, Some(root(1)));
    }

    #[test]
    fn empty_snapshot_returns_seeded_nil_without_mutating_lookahead() {
        let mut continuation = continuation(YieldingMapSnapshotRole::Value);
        let mut destination = SnapshotDestination::new(0);
        let mut context = YieldingResumeContext::new(&mut destination);
        assert!(matches!(
            continuation.resume(&mut context).unwrap(),
            YieldingBifStep::Complete { reductions: 0 }
        ));
        assert_eq!(destination.calls.len(), 1);
        assert_eq!(destination.returned, Some(root(1)));
    }

    #[test]
    fn pending_semantic_snapshot_preserves_accumulator_and_exact_charge() {
        for role in [
            YieldingMapSnapshotRole::Association,
            YieldingMapSnapshotRole::Key,
            YieldingMapSnapshotRole::Value,
        ] {
            let mut continuation = continuation(role);
            let mut destination = SnapshotDestination::new(1);
            destination.pending_once = Some(7);
            let mut context = YieldingResumeContext::new(&mut destination);
            assert!(matches!(
                continuation.resume(&mut context).unwrap(),
                YieldingBifStep::Yielded { reductions: 7 }
            ));
            assert_eq!(
                context.into_terminal(),
                dreamvm_error::YieldingResumeTerminal::Active
            );
            assert_eq!(destination.visited, 0);
            assert_eq!(destination.returned, None);

            let mut context = YieldingResumeContext::new(&mut destination);
            assert!(matches!(
                continuation.resume(&mut context).unwrap(),
                YieldingBifStep::Complete { reductions: 4 }
            ));
            assert_eq!(destination.visited, 1);
            assert_eq!(destination.returned, Some(root(1)));
            assert_eq!(destination.calls, vec![(snapshot(0), root(1)); 2]);
        }
    }
}
