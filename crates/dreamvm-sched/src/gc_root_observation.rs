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
    x_register_root_slots: u64,
    y_stack_root_slots: u64,
    other_root_slots: u64,
    max_x_register_extent: u64,
    max_y_stack_extent: u64,
}

impl RunningProcessGcRootSnapshot {
    /// Ordinary running-process collections observed at slot boundaries.
    pub const fn running_process_collections(self) -> u64 {
        self.running_process_collections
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

    /// Merge another stopped scheduler's snapshot into this aggregate.
    pub fn merge_from(&mut self, other: Self) {
        self.running_process_collections = self
            .running_process_collections
            .saturating_add(other.running_process_collections);
        self.x_register_root_slots = self
            .x_register_root_slots
            .saturating_add(other.x_register_root_slots);
        self.y_stack_root_slots = self
            .y_stack_root_slots
            .saturating_add(other.y_stack_root_slots);
        self.other_root_slots = self
            .other_root_slots
            .saturating_add(other.other_root_slots);
        self.max_x_register_extent = self
            .max_x_register_extent
            .max(other.max_x_register_extent);
        self.max_y_stack_extent = self.max_y_stack_extent.max(other.max_y_stack_extent);
    }
}

/// Mutable counters owned exclusively by one scheduler thread.
#[derive(Debug, Default)]
pub(crate) struct RunningProcessGcRootCounters {
    snapshot: RunningProcessGcRootSnapshot,
}

impl RunningProcessGcRootCounters {
    #[inline]
    pub(crate) fn record_collection(
        &mut self,
        x_register_slots: usize,
        y_stack_slots: usize,
        other_slots: usize,
        x_register_extent: usize,
        y_stack_extent: usize,
    ) {
        let x_register_slots = u64::try_from(x_register_slots).unwrap_or(u64::MAX);
        let y_stack_slots = u64::try_from(y_stack_slots).unwrap_or(u64::MAX);
        let other_slots = u64::try_from(other_slots).unwrap_or(u64::MAX);
        let x_register_extent = u64::try_from(x_register_extent).unwrap_or(u64::MAX);
        let y_stack_extent = u64::try_from(y_stack_extent).unwrap_or(u64::MAX);

        self.snapshot.running_process_collections = self
            .snapshot
            .running_process_collections
            .saturating_add(1);
        self.snapshot.x_register_root_slots = self
            .snapshot
            .x_register_root_slots
            .saturating_add(x_register_slots);
        self.snapshot.y_stack_root_slots = self
            .snapshot
            .y_stack_root_slots
            .saturating_add(y_stack_slots);
        self.snapshot.other_root_slots = self
            .snapshot
            .other_root_slots
            .saturating_add(other_slots);
        self.snapshot.max_x_register_extent = self
            .snapshot
            .max_x_register_extent
            .max(x_register_extent);
        self.snapshot.max_y_stack_extent =
            self.snapshot.max_y_stack_extent.max(y_stack_extent);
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
        left.record_collection(3, 2, 5, 8, 6);
        left.record_collection(1, 4, 2, 4, 7);

        let mut right = RunningProcessGcRootCounters::default();
        right.record_collection(8, 1, 3, 12, 3);

        let mut merged = left.snapshot();
        merged.merge_from(right.take());

        assert_eq!(merged.running_process_collections(), 3);
        assert_eq!(merged.x_register_root_slots(), 12);
        assert_eq!(merged.y_stack_root_slots(), 7);
        assert_eq!(merged.other_root_slots(), 10);
        assert_eq!(merged.running_process_root_slots(), 12 + 7 + 10);
        assert_eq!(merged.max_x_register_extent(), 12);
        assert_eq!(merged.max_y_stack_extent(), 7);
        assert_eq!(right.snapshot(), RunningProcessGcRootSnapshot::default());
    }
}
