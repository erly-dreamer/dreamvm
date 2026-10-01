//! Feature-gated trap-result ownership observation.
//!
//! Counters are plain integers owned by one stopped scheduler. They distinguish
//! results certified as already resident in the resuming process from generic
//! results that cross the ordinary deep-copy ownership boundary.

/// A stopped scheduler's trap-result ownership counters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TrapResultOwnershipSnapshot {
    certified_local_adoptions: u64,
    home_copy_operations: u64,
    home_copy_words: u64,
}

impl TrapResultOwnershipSnapshot {
    /// Certified process-local results installed without another deep copy.
    pub const fn certified_local_adoptions(self) -> u64 {
        self.certified_local_adoptions
    }

    /// Generic ready results sent through the home-copy boundary.
    pub const fn home_copy_operations(self) -> u64 {
        self.home_copy_operations
    }

    /// Young-region words allocated by generic result home copies.
    pub const fn home_copy_words(self) -> u64 {
        self.home_copy_words
    }

    /// Merge another stopped scheduler's snapshot into this aggregate.
    pub fn merge_from(&mut self, other: Self) {
        self.certified_local_adoptions = self
            .certified_local_adoptions
            .saturating_add(other.certified_local_adoptions);
        self.home_copy_operations = self
            .home_copy_operations
            .saturating_add(other.home_copy_operations);
        self.home_copy_words = self.home_copy_words.saturating_add(other.home_copy_words);
    }
}

/// Mutable counters owned exclusively by one scheduler thread.
#[derive(Debug, Default)]
pub(crate) struct TrapResultOwnershipCounters {
    snapshot: TrapResultOwnershipSnapshot,
}

impl TrapResultOwnershipCounters {
    #[cfg(test)]
    #[inline]
    pub(crate) fn record_certified_local_adoption(&mut self) {
        self.snapshot.certified_local_adoptions =
            self.snapshot.certified_local_adoptions.saturating_add(1);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn record_home_copy(&mut self, words: usize) {
        self.snapshot.home_copy_operations = self.snapshot.home_copy_operations.saturating_add(1);
        self.snapshot.home_copy_words = self
            .snapshot
            .home_copy_words
            .saturating_add(u64::try_from(words).unwrap_or(u64::MAX));
    }

    pub(crate) const fn snapshot(&self) -> TrapResultOwnershipSnapshot {
        self.snapshot
    }

    pub(crate) fn take(&mut self) -> TrapResultOwnershipSnapshot {
        std::mem::take(&mut self.snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_scheduler_snapshots_merge_and_take() {
        let mut left = TrapResultOwnershipCounters::default();
        left.record_certified_local_adoption();
        let mut right = TrapResultOwnershipCounters::default();
        right.record_home_copy(12);

        let mut merged = left.snapshot();
        merged.merge_from(right.take());

        assert_eq!(merged.certified_local_adoptions(), 1);
        assert_eq!(merged.home_copy_operations(), 1);
        assert_eq!(merged.home_copy_words(), 12);
        assert_eq!(right.snapshot(), TrapResultOwnershipSnapshot::default());
    }
}
