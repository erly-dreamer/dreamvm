//! Test-only fault seams and fixtures for persistent_map_store.

use super::*;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::execution_word) enum PersistentMapFault {
    BeforeExternalLeaseObservation,
    BeforeTransitiveCensusReserve {
        ordinal: usize,
    },
    BeforeKernelMutation,
    BeforeOrderedMaterializationReserve {
        ordinal: usize,
    },
    AfterOrderedMaterializationRootClone {
        cloned: usize,
    },
    BeforeExactCompareReserve {
        ordinal: usize,
    },
    BeforeExactCompareSemantic {
        stage: PersistentMapExactCompareSemanticStage,
    },
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::execution_word) enum PersistentMapExactCompareSemanticStage {
    LeftOrder,
    RightOrder,
    Keys,
    Values,
}

#[cfg(test)]
std::thread_local! {
    pub(super) static ARMED_FAULT: Cell<Option<PersistentMapFault>> = const { Cell::new(None) };
    pub(super) static SEMANTIC_RESERVE_FAULT: Cell<(Option<usize>, usize)> = const {
        Cell::new((None, 0))
    };
    pub(super) static LINEAGE_RESERVE_FAULT: Cell<(Option<usize>, usize)> = const {
        Cell::new((None, 0))
    };
    pub(super) static FORCE_BULK_SEMANTIC_CONTRACT: Cell<bool> = const { Cell::new(false) };
    pub(super) static PAIR_LATCH_RESERVE_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(super) fn arm_bulk_semantic_contract_fault() {
    FORCE_BULK_SEMANTIC_CONTRACT.with(|armed| {
        assert!(!armed.replace(true));
    });
}

#[cfg(test)]
pub(in crate::execution_word) fn arm_semantic_reserve_fault(ordinal: usize) {
    SEMANTIC_RESERVE_FAULT.with(|control| {
        assert!(control.replace((Some(ordinal), 0)).0.is_none());
    });
}

#[cfg(test)]
pub(in crate::execution_word) fn clear_semantic_reserve_fault() -> (bool, usize) {
    SEMANTIC_RESERVE_FAULT.with(|control| {
        let (armed, attempts) = control.replace((None, 0));
        (armed.is_some(), attempts)
    })
}

#[cfg(test)]
pub(super) fn arm_lineage_reserve_fault(ordinal: usize) {
    LINEAGE_RESERVE_FAULT.with(|control| {
        assert!(control.replace((Some(ordinal), 0)).0.is_none());
    });
}

#[cfg(test)]
pub(super) fn clear_lineage_reserve_fault() -> (bool, usize) {
    LINEAGE_RESERVE_FAULT.with(|control| {
        let (armed, attempts) = control.replace((None, 0));
        (armed.is_some(), attempts)
    })
}

#[cfg(test)]
pub(super) fn lineage_reserve_attempt(stage: &'static str) -> Result<(), PersistentMapRejection> {
    LINEAGE_RESERVE_FAULT.with(|control| {
        let (armed, ordinal) = control.get();
        let next = ordinal
            .checked_add(1)
            .ok_or(PersistentMapRejection::CounterOverflow)?;
        if armed == Some(ordinal) {
            control.set((None, next));
            Err(PersistentMapRejection::Storage { stage })
        } else {
            control.set((armed, next));
            Ok(())
        }
    })
}

#[cfg(test)]
pub(super) fn record_pair_latch_reserve_attempt() {
    PAIR_LATCH_RESERVE_ATTEMPTS.with(|attempts| {
        attempts.set(attempts.get().saturating_add(1));
    });
}

#[cfg(test)]
pub(super) fn clear_pair_latch_reserve_attempts() -> usize {
    PAIR_LATCH_RESERVE_ATTEMPTS.with(|attempts| attempts.replace(0))
}

#[cfg(test)]
pub(in crate::execution_word) fn arm_fault(fault: PersistentMapFault) {
    ARMED_FAULT.with(|armed| {
        assert!(
            armed.replace(Some(fault)).is_none(),
            "persistent map fault already armed"
        );
    });
}

#[cfg(test)]
impl CanonicalFragmentMapScheduleReport {
    pub(in crate::execution_word) const fn schedule_inline_bytes(self) -> usize {
        self.schedule_inline_bytes
    }

    pub(in crate::execution_word) const fn builder_control_inline_bytes(self) -> usize {
        self.builder_control_inline_bytes
    }

    pub(in crate::execution_word) const fn map_count(self) -> usize {
        self.map_count
    }

    pub(in crate::execution_word) const fn pair_count(self) -> usize {
        self.pair_count
    }

    pub(in crate::execution_word) const fn simultaneous_peak_known_payload_bytes(self) -> u64 {
        self.simultaneous_peak_known_payload_bytes
    }

    pub(in crate::execution_word) const fn builder_map_capacity(self) -> usize {
        self.builder_map_capacity
    }

    pub(in crate::execution_word) const fn unavailable_axes_are_explicit(self) -> bool {
        self.hash_table_bucket_bytes.is_none()
            && self.allocator_header_bytes.is_none()
            && self.rss_bytes.is_none()
    }
}

#[cfg(test)]
pub(super) fn exact_semantic_hash_with_limit<Source>(
    routing: &FixedMapKeyState,
    source: &Source,
    configured_known_payload_bytes: usize,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    let mut operation =
        PreparedSemanticOperation::with_limit((routing, source), configured_known_payload_bytes);
    exact_semantic_hash_prepared(&mut operation)
}

#[cfg(test)]
pub(in crate::execution_word) fn semantic_hash_with<Source>(
    source: &Source,
) -> Result<(u64, SemanticWork), PersistentMapRejection>
where
    Source: ExactMapKeySemanticSource,
{
    exact_semantic_hash(&FixedMapKeyState, source)
}

#[cfg(test)]
pub(super) fn semantic_hash(
    routing: &FixedMapKeyState,
    root: &PersistentRoot,
) -> Result<(u64, SemanticWork), PersistentMapRejection> {
    exact_semantic_hash(routing, &PersistentRootSemanticSource::new(root)?)
}

#[cfg(test)]
pub(in crate::execution_word) fn exact_semantic_equal<Left, Right>(
    left_source: &Left,
    right_source: &Right,
) -> Result<(bool, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    semantic_equal_with(left_source, right_source, SemanticEquality::Exact)
}

#[cfg(test)]
pub(in crate::execution_word) fn exact_semantic_compare_for_test<Left, Right>(
    left_source: &Left,
    right_source: &Right,
) -> Result<(Ordering, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    exact_semantic_compare(left_source, right_source)
}

#[cfg(test)]
pub(super) fn semantic_equal(
    left: &PersistentRoot,
    right: &PersistentRoot,
) -> Result<(bool, SemanticWork), PersistentMapRejection> {
    exact_semantic_equal(
        &PersistentRootSemanticSource::new(left)?,
        &PersistentRootSemanticSource::new(right)?,
    )
}

#[cfg(test)]
pub(super) fn exact_semantic_compare<Left, Right>(
    left_source: &Left,
    right_source: &Right,
) -> Result<(Ordering, SemanticWork), PersistentMapRejection>
where
    Left: ExactMapKeySemanticSource,
    Right: ExactMapKeySemanticSource,
{
    exact_semantic_compare_using_budget(left_source, right_source, None)
}

#[cfg(test)]
pub(super) fn semantic_compare(
    left: &PersistentRoot,
    right: &PersistentRoot,
) -> Result<(Ordering, SemanticWork), PersistentMapRejection> {
    exact_semantic_compare(
        &PersistentRootSemanticSource::new(left)?,
        &PersistentRootSemanticSource::new(right)?,
    )
}

/// Detached accounting for one exact whole-store comparison.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg(test)]
pub(super) struct PersistentMapExactCompareReport {
    pub(super) left_len: usize,
    pub(super) right_len: usize,
    pub(super) left_order_comparisons: u64,
    pub(super) right_order_comparisons: u64,
    pub(super) key_comparisons: u64,
    pub(super) value_comparisons: u64,
    pub(super) semantic_work: SemanticWork,
    pub(super) left_entry_ref_capacity: usize,
    pub(super) left_order_capacity: usize,
    pub(super) right_entry_ref_capacity: usize,
    pub(super) right_order_capacity: usize,
    pub(super) shared_sort_scratch_capacity: usize,
    pub(super) transient_known_payload_bytes: u64,
    pub(super) known_simultaneous_peak_payload_bytes: u64,
    pub(super) retained_known_payload_bytes: u64,
    pub(super) retained_root_slots: usize,
    pub(super) retained_store_edges: usize,
    pub(super) retained_vm_edges: usize,
    pub(super) root_clone_operations: u64,
    pub(super) owner_clone_operations: u64,
    pub(super) allocator_header_bytes: Option<u64>,
    pub(super) hash_table_bucket_bytes: Option<u64>,
    pub(super) rss_bytes: Option<u64>,
}

/// Reborrows one Store key pair from immutable physical checkpoints. Its pair
/// cursor retains only semantic loci across reductions. Map-valued keys need
/// the full cross-backing prepared source and remain an explicit rejection.
#[cfg(test)]
pub(in crate::execution_word) struct OwnedSemanticNestedStoreSortComparator {
    active: Option<OwnedSemanticNestedStoreSortCompare>,
    pair: OwnedSemanticPairCursor<ResolvedFragmentRoot>,
}

#[cfg(test)]
impl OwnedSemanticNestedStoreSortComparator {
    pub(in crate::execution_word) fn new() -> Self {
        Self {
            active: None,
            pair: OwnedSemanticPairCursor::new(),
        }
    }

    pub(in crate::execution_word) fn reserve_capacity(
        &mut self,
        required_tasks: usize,
        required_seen: usize,
    ) -> Result<(), PersistentMapRejection> {
        self.pair.reserve_capacity(required_tasks, required_seen)
    }

    pub(in crate::execution_word) fn resume(
        &mut self,
        sorter: &mut OwnedSemanticNestedStoreSorter,
        work_budget: usize,
    ) -> Result<OwnedSemanticNestedStoreCompareProgress, PersistentMapRejection> {
        if work_budget == 0 {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store comparison needs work budget",
            });
        }
        let request = sorter
            .awaiting
            .ok_or(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store sorter has no comparison request",
            })?;
        if self.active.is_some_and(|active| active != request) {
            return Err(PersistentMapRejection::SemanticContract {
                message: "owned semantic nested Store comparison request changed",
            });
        }
        let result = {
            let order = sorter.current_order()?;
            let store = sorter
                .builder
                .discovery
                .stores
                .get(request.store)
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let left_checkpoint = *sorter
                .builder
                .discovery
                .entry_checkpoints
                .get(
                    order
                        .checkpoint_start
                        .checked_add(request.left_entry)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let right_checkpoint = *sorter
                .builder
                .discovery
                .entry_checkpoints
                .get(
                    order
                        .checkpoint_start
                        .checked_add(request.right_entry)
                        .ok_or(PersistentMapRejection::CounterOverflow)?,
                )
                .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
            let left = store
                .map
                .entry_from_checkpoint(left_checkpoint)
                .map_err(map_snapshot_resume_error)?;
            let right = store
                .map
                .entry_from_checkpoint(right_checkpoint)
                .map_err(map_snapshot_resume_error)?;
            let left_source = PersistentRootSemanticSource::new(left.key())?;
            let right_source = PersistentRootSemanticSource::new(right.key())?;
            self.pair.resume(&left_source, &right_source, work_budget)?
        };
        self.active = Some(request);
        match result {
            OwnedSemanticPairProgress::Pending { work_charged } => {
                Ok(OwnedSemanticNestedStoreCompareProgress::Pending { work_charged })
            }
            OwnedSemanticPairProgress::NeedCapacity {
                work_charged,
                required_tasks,
                required_seen,
            } => Ok(OwnedSemanticNestedStoreCompareProgress::NeedCapacity {
                work_charged,
                required_tasks,
                required_seen,
            }),
            OwnedSemanticPairProgress::Ready {
                work_charged,
                ordering,
            } => {
                sorter.supply_comparison(ordering)?;
                self.pair.reset_after_ready()?;
                self.active = None;
                Ok(OwnedSemanticNestedStoreCompareProgress::Ready { work_charged })
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg(test)]
pub(in crate::execution_word) struct ModuleLiteralHamtStoreCensusReport {
    pub(in crate::execution_word) store_count: usize,
    pub(in crate::execution_word) retained_requested_payload_bytes: u64,
    pub(in crate::execution_word) retained_requested_allocations: u64,
    pub(in crate::execution_word) transient_census_known_payload_bytes: u64,
    pub(in crate::execution_word) transient_census_known_allocations: u64,
    pub(in crate::execution_word) simultaneous_known_payload_bytes: u64,
    pub(in crate::execution_word) physical_event_walker_inline_bytes: usize,
    pub(in crate::execution_word) census_control_inline_bytes: usize,
    pub(in crate::execution_word) hash_table_bucket_bytes: Option<u64>,
    pub(in crate::execution_word) allocator_header_bytes: Option<u64>,
    pub(in crate::execution_word) rss_bytes: Option<u64>,
}

#[cfg(test)]
pub(in crate::execution_word) fn observe_module_literal_hamt_stores<'store>(
    stores: impl IntoIterator<Item = &'store Arc<PersistentMapStore>>,
) -> Result<ModuleLiteralHamtStoreCensusReport, PersistentMapRejection> {
    PersistentMapObservation::measure_store_roots(stores.into_iter().map(Arc::as_ref))?
        .module_literal_hamt_store_census_report()
}

#[cfg(test)]
pub(super) struct PersistentMapNestedRootError {
    pub(super) store: PersistentMapStore,
}

#[cfg(test)]
impl fmt::Debug for PersistentMapNestedRootError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PersistentMapNestedRootError::ForeignStoreScope")
    }
}

#[cfg(test)]
impl PersistentMapNestedRootError {
    pub(super) fn into_store(self) -> PersistentMapStore {
        self.store
    }
}

#[derive(Clone, Copy, Default)]
#[cfg(test)]
pub(super) struct PersistentMapExactCompareProgress {
    pub(super) left_len: usize,
    pub(super) right_len: usize,
    pub(super) shared_sort_scratch_capacity: usize,
    pub(super) left_order_comparisons: u64,
    pub(super) right_order_comparisons: u64,
    pub(super) key_comparisons: u64,
    pub(super) value_comparisons: u64,
}

#[cfg(test)]
pub(super) fn exact_compare_report(
    progress: PersistentMapExactCompareProgress,
    left: Option<&PersistentMapBorrowedOrder<'_>>,
    right: Option<&PersistentMapBorrowedOrder<'_>>,
    semantic_work: SemanticWork,
) -> Result<PersistentMapExactCompareReport, PersistentMapRejection> {
    let left_entry_ref_capacity = left.map_or(0, PersistentMapBorrowedOrder::entry_ref_capacity);
    let left_order_capacity = left.map_or(0, PersistentMapBorrowedOrder::order_capacity);
    let right_entry_ref_capacity = right.map_or(0, PersistentMapBorrowedOrder::entry_ref_capacity);
    let right_order_capacity = right.map_or(0, PersistentMapBorrowedOrder::order_capacity);
    let transient_known_payload_bytes = payload_bytes(
        left_entry_ref_capacity,
        size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
    )?
    .checked_add(payload_bytes(left_order_capacity, size_of::<usize>())?)
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(
                right_entry_ref_capacity,
                size_of::<&OtpHamtEntry<PersistentRoot, PersistentRoot>>(),
            )
            .ok()?,
        )
    })
    .and_then(|bytes| {
        bytes.checked_add(payload_bytes(right_order_capacity, size_of::<usize>()).ok()?)
    })
    .and_then(|bytes| {
        bytes.checked_add(
            payload_bytes(progress.shared_sort_scratch_capacity, size_of::<usize>()).ok()?,
        )
    })
    .and_then(|bytes| bytes.checked_add(semantic_work.scratch_peak_known_payload_bytes))
    .ok_or(PersistentMapRejection::CounterOverflow)?;
    let report = PersistentMapExactCompareReport {
        left_len: progress.left_len,
        right_len: progress.right_len,
        left_order_comparisons: progress.left_order_comparisons,
        right_order_comparisons: progress.right_order_comparisons,
        key_comparisons: progress.key_comparisons,
        value_comparisons: progress.value_comparisons,
        semantic_work,
        left_entry_ref_capacity,
        left_order_capacity,
        right_entry_ref_capacity,
        right_order_capacity,
        shared_sort_scratch_capacity: progress.shared_sort_scratch_capacity,
        transient_known_payload_bytes,
        known_simultaneous_peak_payload_bytes: transient_known_payload_bytes,
        retained_known_payload_bytes: 0,
        retained_root_slots: 0,
        retained_store_edges: 0,
        retained_vm_edges: 0,
        root_clone_operations: 0,
        owner_clone_operations: 0,
        allocator_header_bytes: None,
        hash_table_bucket_bytes: None,
        rss_bytes: None,
    };
    Ok(report)
}

#[cfg(test)]
pub(super) struct PersistentMapLookup {
    pub(super) entry: Arc<OtpHamtEntry<PersistentRoot, PersistentRoot>>,
}

#[cfg(test)]
impl PersistentMapLookup {
    pub(super) fn key(&self) -> &PersistentRoot {
        self.entry.key()
    }

    pub(super) fn value(&self) -> &PersistentRoot {
        self.entry.value()
    }
}
