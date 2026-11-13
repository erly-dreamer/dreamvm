//! Feature-gated observation of ordinary running-process GC root composition.
//!
//! Counters are plain integers owned by one scheduler thread. A runtime owner
//! reads or takes them only after stopping that scheduler, then merges stopped
//! sibling snapshots. Hibernate and taskless collections use separate root
//! assembly paths and deliberately do not contribute to this domain.

/// A stopped scheduler's ordinary running-process GC root composition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunningProcessGcRootSnapshot {
    running_process_collections: u64,
    collection_allocation_requests: u64,
    x_register_root_slots: u64,
    y_stack_root_slots: u64,
    other_root_slots: u64,
    max_x_register_extent: u64,
    max_y_stack_extent: u64,
    category_seal_enumerations: u64,
    category_seal_slots: u64,
    retained_zero_categories: u64,
    inbox_front_slots: u64,
    inbox_back_slots: u64,
}

impl RunningProcessGcRootSnapshot {
    /// Ordinary running-process collections observed at slot boundaries.
    pub const fn running_process_collections(self) -> u64 {
        self.running_process_collections
    }

    /// Allocation requests across root counting, admission, collection and
    /// original root writeback for completed running-process collections.
    ///
    /// The counter requires the observing global allocator. BIF invocation and
    /// its retained completion precede this boundary and are excluded.
    pub const fn collection_allocation_requests(self) -> u64 {
        self.collection_allocation_requests
    }

    /// X-register slots presented across ordinary running-process collections.
    pub const fn x_register_root_slots(self) -> u64 {
        self.x_register_root_slots
    }

    /// Y-stack slots presented across ordinary running-process collections.
    pub const fn y_stack_root_slots(self) -> u64 {
        self.y_stack_root_slots
    }

    /// Non-X and non-Y slots presented across ordinary running-process collections.
    pub const fn other_root_slots(self) -> u64 {
        self.other_root_slots
    }

    /// All slots presented across ordinary running-process collections.
    ///
    /// This is derived from the mutually exclusive X, Y, and other categories,
    /// so the composition remains exact after stopped-scheduler merges.
    pub const fn running_process_root_slots(self) -> u64 {
        self.x_register_root_slots
            .saturating_add(self.y_stack_root_slots)
            .saturating_add(self.other_root_slots)
    }

    /// Largest X-register extent examined by one observed collection.
    pub const fn max_x_register_extent(self) -> u64 {
        self.max_x_register_extent
    }

    /// Largest Y-stack extent examined by one observed collection.
    pub const fn max_y_stack_extent(self) -> u64 {
        self.max_y_stack_extent
    }

    /// Complete mutable provider enumerations consumed by the category seal.
    pub const fn category_seal_enumerations(self) -> u64 {
        self.category_seal_enumerations
    }

    /// Mutable slots placed into verified category-major ranges.
    pub const fn category_seal_slots(self) -> u64 {
        self.category_seal_slots
    }

    /// Typed zero-root category proofs retained through collection.
    pub const fn retained_zero_categories(self) -> u64 {
        self.retained_zero_categories
    }

    /// Inbox message slots placed from the front of the aggregate range.
    pub const fn inbox_front_slots(self) -> u64 {
        self.inbox_front_slots
    }

    /// Inbox sequence-label slots placed from the back of the aggregate range.
    pub const fn inbox_back_slots(self) -> u64 {
        self.inbox_back_slots
    }

    /// Merge another stopped scheduler's snapshot into this aggregate.
    pub fn merge_from(&mut self, other: Self) {
        self.running_process_collections = self
            .running_process_collections
            .saturating_add(other.running_process_collections);
        self.collection_allocation_requests = self
            .collection_allocation_requests
            .saturating_add(other.collection_allocation_requests);
        self.x_register_root_slots = self
            .x_register_root_slots
            .saturating_add(other.x_register_root_slots);
        self.y_stack_root_slots = self
            .y_stack_root_slots
            .saturating_add(other.y_stack_root_slots);
        self.other_root_slots = self.other_root_slots.saturating_add(other.other_root_slots);
        self.max_x_register_extent = self.max_x_register_extent.max(other.max_x_register_extent);
        self.max_y_stack_extent = self.max_y_stack_extent.max(other.max_y_stack_extent);
        self.category_seal_enumerations = self
            .category_seal_enumerations
            .saturating_add(other.category_seal_enumerations);
        self.category_seal_slots = self
            .category_seal_slots
            .saturating_add(other.category_seal_slots);
        self.retained_zero_categories = self
            .retained_zero_categories
            .saturating_add(other.retained_zero_categories);
        self.inbox_front_slots = self
            .inbox_front_slots
            .saturating_add(other.inbox_front_slots);
        self.inbox_back_slots = self.inbox_back_slots.saturating_add(other.inbox_back_slots);
    }
}

/// Mutable counters owned exclusively by one scheduler thread.
#[derive(Debug, Default)]
pub(crate) struct RunningProcessGcRootCounters {
    snapshot: RunningProcessGcRootSnapshot,
}

/// Verified scalar composition of one committed ordinary collection.
pub(crate) struct RunningProcessGcRootObservation {
    pub(crate) allocation_requests: u64,
    pub(crate) x_register_slots: usize,
    pub(crate) y_stack_slots: usize,
    pub(crate) other_slots: usize,
    pub(crate) x_register_extent: usize,
    pub(crate) y_stack_extent: usize,
    pub(crate) category_seal_enumerations: usize,
    pub(crate) category_seal_slots: usize,
    pub(crate) retained_zero_categories: usize,
    pub(crate) inbox_front_slots: usize,
    pub(crate) inbox_back_slots: usize,
}

impl RunningProcessGcRootCounters {
    #[inline]
    pub(crate) fn record_collection(&mut self, observation: RunningProcessGcRootObservation) {
        let RunningProcessGcRootObservation {
            allocation_requests,
            x_register_slots,
            y_stack_slots,
            other_slots,
            x_register_extent,
            y_stack_extent,
            category_seal_enumerations,
            category_seal_slots,
            retained_zero_categories,
            inbox_front_slots,
            inbox_back_slots,
        } = observation;
        let x_register_slots = u64::try_from(x_register_slots).unwrap_or(u64::MAX);
        let y_stack_slots = u64::try_from(y_stack_slots).unwrap_or(u64::MAX);
        let other_slots = u64::try_from(other_slots).unwrap_or(u64::MAX);
        let x_register_extent = u64::try_from(x_register_extent).unwrap_or(u64::MAX);
        let y_stack_extent = u64::try_from(y_stack_extent).unwrap_or(u64::MAX);
        let category_seal_enumerations =
            u64::try_from(category_seal_enumerations).unwrap_or(u64::MAX);
        let category_seal_slots = u64::try_from(category_seal_slots).unwrap_or(u64::MAX);
        let retained_zero_categories = u64::try_from(retained_zero_categories).unwrap_or(u64::MAX);
        let inbox_front_slots = u64::try_from(inbox_front_slots).unwrap_or(u64::MAX);
        let inbox_back_slots = u64::try_from(inbox_back_slots).unwrap_or(u64::MAX);

        self.snapshot.running_process_collections =
            self.snapshot.running_process_collections.saturating_add(1);
        self.snapshot.collection_allocation_requests = self
            .snapshot.collection_allocation_requests
            .saturating_add(allocation_requests);
        self.snapshot.x_register_root_slots = self
            .snapshot
            .x_register_root_slots
            .saturating_add(x_register_slots);
        self.snapshot.y_stack_root_slots = self
            .snapshot
            .y_stack_root_slots
            .saturating_add(y_stack_slots);
        self.snapshot.other_root_slots = self.snapshot.other_root_slots.saturating_add(other_slots);
        self.snapshot.max_x_register_extent =
            self.snapshot.max_x_register_extent.max(x_register_extent);
        self.snapshot.max_y_stack_extent = self.snapshot.max_y_stack_extent.max(y_stack_extent);
        self.snapshot.category_seal_enumerations = self
            .snapshot
            .category_seal_enumerations
            .saturating_add(category_seal_enumerations);
        self.snapshot.category_seal_slots = self
            .snapshot
            .category_seal_slots
            .saturating_add(category_seal_slots);
        self.snapshot.retained_zero_categories = self
            .snapshot
            .retained_zero_categories
            .saturating_add(retained_zero_categories);
        self.snapshot.inbox_front_slots = self
            .snapshot
            .inbox_front_slots
            .saturating_add(inbox_front_slots);
        self.snapshot.inbox_back_slots = self
            .snapshot
            .inbox_back_slots
            .saturating_add(inbox_back_slots);
    }

    pub(crate) const fn snapshot(&self) -> RunningProcessGcRootSnapshot {
        self.snapshot
    }

    pub(crate) fn take(&mut self) -> RunningProcessGcRootSnapshot {
        std::mem::take(&mut self.snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_scheduler_snapshots_merge_and_take_with_exact_composition() {
        let mut left = RunningProcessGcRootCounters::default();
        left.record_collection(RunningProcessGcRootObservation {
            allocation_requests: 2,
            x_register_slots: 3,
            y_stack_slots: 2,
            other_slots: 5,
            x_register_extent: 8,
            y_stack_extent: 6,
            category_seal_enumerations: 1,
            category_seal_slots: 10,
            retained_zero_categories: 11,
            inbox_front_slots: 2,
            inbox_back_slots: 1,
        });
        left.record_collection(RunningProcessGcRootObservation {
            allocation_requests: 2,
            x_register_slots: 1,
            y_stack_slots: 4,
            other_slots: 2,
            x_register_extent: 4,
            y_stack_extent: 7,
            category_seal_enumerations: 1,
            category_seal_slots: 7,
            retained_zero_categories: 11,
            inbox_front_slots: 1,
            inbox_back_slots: 0,
        });

        let mut right = RunningProcessGcRootCounters::default();
        right.record_collection(RunningProcessGcRootObservation {
            allocation_requests: 2,
            x_register_slots: 8,
            y_stack_slots: 1,
            other_slots: 3,
            x_register_extent: 12,
            y_stack_extent: 3,
            category_seal_enumerations: 1,
            category_seal_slots: 12,
            retained_zero_categories: 11,
            inbox_front_slots: 4,
            inbox_back_slots: 2,
        });

        let mut merged = left.snapshot();
        merged.merge_from(right.take());

        assert_eq!(merged.running_process_collections(), 3);
        assert_eq!(merged.collection_allocation_requests(), 6);
        assert_eq!(merged.x_register_root_slots(), 12);
        assert_eq!(merged.y_stack_root_slots(), 7);
        assert_eq!(merged.other_root_slots(), 10);
        assert_eq!(merged.running_process_root_slots(), 12 + 7 + 10);
        assert_eq!(merged.max_x_register_extent(), 12);
        assert_eq!(merged.max_y_stack_extent(), 7);
        assert_eq!(merged.category_seal_enumerations(), 3);
        assert_eq!(merged.category_seal_slots(), 29);
        assert_eq!(merged.retained_zero_categories(), 33);
        assert_eq!(merged.inbox_front_slots(), 7);
        assert_eq!(merged.inbox_back_slots(), 3);
        assert_eq!(right.snapshot(), RunningProcessGcRootSnapshot::default());
    }
}
