//! Feature-gated observation at resident process-authority boundaries.
//!
//! One resident owner belongs to one scheduler thread. The counters use
//! interior mutability only because read lookups are themselves observed; they
//! are read or taken only after that owner stops. Ordinary builds omit this
//! module, its fields, and every recording statement. The standalone
//! `ProcessTable` reference backend and production `ResidentStore` share the
//! same observation vocabulary.

use std::cell::Cell;

/// A stopped resident owner's physical lookup and cross-scheduler route work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessAuthoritySnapshot {
    resident_read_lookups: u64,
    resident_read_hits: u64,
    resident_write_lookups: u64,
    resident_write_hits: u64,
    exact_delivery_saturated: bool,
    exact_delivery_inconclusive: bool,
    wake_posts: u64,
    staged_delivery_commits: u64,
    exact_wake_posts: u64,
    exact_wake_reposts: u64,
}

impl ProcessAuthoritySnapshot {
    /// Immutable resident-map probes.
    pub const fn resident_read_lookups(self) -> u64 {
        self.resident_read_lookups
    }
    /// Immutable resident-map probes that found a process.
    pub const fn resident_read_hits(self) -> u64 {
        self.resident_read_hits
    }
    /// Mutable resident-map probes, counting both keys of a disjoint pair.
    pub const fn resident_write_lookups(self) -> u64 {
        self.resident_write_lookups
    }
    /// Mutable resident-map probes that found a process.
    pub const fn resident_write_hits(self) -> u64 {
        self.resident_write_hits
    }
    /// Exact-route wakes posted or reposted to scheduler inboxes.
    pub const fn wake_posts(self) -> u64 {
        self.wake_posts
    }
    /// Accepted staged-delivery transactions.
    pub const fn staged_delivery_commits(self) -> u64 {
        self.staged_delivery_commits
    }
    /// Initial exact wakes paired with accepted staged delivery.
    pub const fn exact_wake_posts(self) -> u64 {
        self.exact_wake_posts
    }
    /// Exact wakes reposted only after receiver classification.
    pub const fn exact_wake_reposts(self) -> u64 {
        self.exact_wake_reposts
    }
    /// Whether any exact-delivery counter exceeded its representable range.
    pub const fn exact_delivery_is_saturated(self) -> bool {
        self.exact_delivery_saturated
    }
    /// Whether exact-delivery conservation has lost conclusive evidence.
    pub const fn exact_delivery_is_inconclusive(self) -> bool {
        self.exact_delivery_inconclusive || self.exact_delivery_saturated
    }
    /// Whether stopped initial-stage and exact-wake accounting conserves.
    pub const fn exact_delivery_wakes_conserve(self) -> Option<bool> {
        if self.exact_delivery_is_inconclusive() {
            None
        } else {
            Some(self.staged_delivery_commits == self.exact_wake_posts)
        }
    }

    /// Read probes that missed the resident map.
    pub const fn resident_read_misses(self) -> u64 {
        self.resident_read_lookups
            .saturating_sub(self.resident_read_hits)
    }

    /// Mutable probes that missed the resident map.
    pub const fn resident_write_misses(self) -> u64 {
        self.resident_write_lookups
            .saturating_sub(self.resident_write_hits)
    }

    /// Merge another stopped table's snapshot.
    pub fn merge_from(&mut self, other: Self) {
        self.resident_read_lookups = self
            .resident_read_lookups
            .saturating_add(other.resident_read_lookups);
        self.resident_read_hits = self
            .resident_read_hits
            .saturating_add(other.resident_read_hits);
        self.resident_write_lookups = self
            .resident_write_lookups
            .saturating_add(other.resident_write_lookups);
        self.resident_write_hits = self
            .resident_write_hits
            .saturating_add(other.resident_write_hits);
        self.exact_delivery_saturated |= other.exact_delivery_saturated;
        self.exact_delivery_inconclusive |= other.exact_delivery_inconclusive;
        macro_rules! merge_exact_delivery_fields {
            ($($field:ident),+ $(,)?) => {
                $(match self.$field.checked_add(other.$field) {
                    Some(merged) => self.$field = merged,
                    None => {
                        self.$field = u64::MAX;
                        self.exact_delivery_saturated = true;
                        self.exact_delivery_inconclusive = true;
                    }
                })+
            };
        }
        merge_exact_delivery_fields! {
            wake_posts,
            staged_delivery_commits,
            exact_wake_posts,
            exact_wake_reposts,
        }
    }
}

#[doc(hidden)]
#[derive(Debug, Default)]
pub struct ResidentLookupCounters {
    read_lookups: Cell<u64>,
    read_hits: Cell<u64>,
    write_lookups: Cell<u64>,
    write_hits: Cell<u64>,
}

impl ResidentLookupCounters {
    pub fn record_read(&self, hit: bool) {
        self.read_lookups
            .set(self.read_lookups.get().saturating_add(1));
        if hit {
            self.read_hits.set(self.read_hits.get().saturating_add(1));
        }
    }

    pub fn record_writes(&self, hits: usize, lookups: usize) {
        let lookups = u64::try_from(lookups).unwrap_or(u64::MAX);
        let hits = u64::try_from(hits).unwrap_or(u64::MAX);
        self.write_lookups
            .set(self.write_lookups.get().saturating_add(lookups));
        self.write_hits
            .set(self.write_hits.get().saturating_add(hits));
    }

    pub fn snapshot(&self) -> ProcessAuthoritySnapshot {
        ProcessAuthoritySnapshot {
            resident_read_lookups: self.read_lookups.get(),
            resident_read_hits: self.read_hits.get(),
            resident_write_lookups: self.write_lookups.get(),
            resident_write_hits: self.write_hits.get(),
            ..ProcessAuthoritySnapshot::default()
        }
    }

    pub fn take(&self) -> ProcessAuthoritySnapshot {
        let snapshot = self.snapshot();
        self.read_lookups.set(0);
        self.read_hits.set(0);
        self.write_lookups.set(0);
        self.write_hits.set(0);
        snapshot
    }
}

#[derive(Debug, Default)]
pub(crate) struct RouteWakeCounters {
    saturated: Cell<bool>,
    inconclusive: Cell<bool>,
    wake_posts: Cell<u64>,
    staged_delivery_commits: Cell<u64>,
    exact_wake_posts: Cell<u64>,
    exact_wake_reposts: Cell<u64>,
}

impl RouteWakeCounters {
    fn increment(&self, counter: &Cell<u64>) {
        let Some(next) = counter.get().checked_add(1) else {
            self.saturated.set(true);
            self.inconclusive.set(true);
            return;
        };
        counter.set(next);
    }

    pub(crate) fn record_delivery_stage(&self) {
        self.increment(&self.staged_delivery_commits);
    }

    pub(crate) fn record_exact_wake_post(&self) {
        self.increment(&self.wake_posts);
        self.increment(&self.exact_wake_posts);
    }

    pub(crate) fn record_exact_wake_repost(&self) {
        self.increment(&self.wake_posts);
        self.increment(&self.exact_wake_reposts);
    }

    pub(crate) fn snapshot(&self) -> ProcessAuthoritySnapshot {
        ProcessAuthoritySnapshot {
            exact_delivery_saturated: self.saturated.get(),
            exact_delivery_inconclusive: self.inconclusive.get(),
            wake_posts: self.wake_posts.get(),
            staged_delivery_commits: self.staged_delivery_commits.get(),
            exact_wake_posts: self.exact_wake_posts.get(),
            exact_wake_reposts: self.exact_wake_reposts.get(),
            ..ProcessAuthoritySnapshot::default()
        }
    }

    pub(crate) fn take(&self) -> ProcessAuthoritySnapshot {
        let snapshot = self.snapshot();
        self.saturated.set(false);
        self.inconclusive.set(false);
        self.wake_posts.set(0);
        self.staged_delivery_commits.set(0);
        self.exact_wake_posts.set(0);
        self.exact_wake_reposts.set(0);
        snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_table_snapshots_merge_and_take() {
        let lookups = ResidentLookupCounters::default();
        lookups.record_read(true);
        lookups.record_read(false);
        lookups.record_writes(1, 2);
        let routes = RouteWakeCounters::default();
        routes.record_delivery_stage();
        routes.record_exact_wake_post();
        routes.record_exact_wake_repost();

        let mut snapshot = lookups.take();
        snapshot.merge_from(routes.take());
        assert_eq!(snapshot.resident_read_lookups(), 2);
        assert_eq!(snapshot.resident_read_hits(), 1);
        assert_eq!(snapshot.resident_read_misses(), 1);
        assert_eq!(snapshot.resident_write_lookups(), 2);
        assert_eq!(snapshot.resident_write_hits(), 1);
        assert_eq!(snapshot.resident_write_misses(), 1);
        assert_eq!(snapshot.wake_posts(), 2);
        assert_eq!(snapshot.staged_delivery_commits(), 1);
        assert_eq!(snapshot.exact_wake_posts(), 1);
        assert_eq!(snapshot.exact_wake_reposts(), 1);
        assert_eq!(snapshot.exact_delivery_wakes_conserve(), Some(true));
        assert_eq!(lookups.snapshot(), ProcessAuthoritySnapshot::default());
        assert_eq!(routes.snapshot(), ProcessAuthoritySnapshot::default());
    }

    #[test]
    fn exact_delivery_saturation_is_sticky_through_snapshot_and_take() {
        let routes = RouteWakeCounters::default();
        routes.staged_delivery_commits.set(u64::MAX - 1);
        routes.record_delivery_stage();
        assert!(!routes.snapshot().exact_delivery_is_saturated());

        routes.record_delivery_stage();
        routes.staged_delivery_commits.set(0);
        let saturated = routes.snapshot();
        assert!(saturated.exact_delivery_is_saturated());
        assert!(saturated.exact_delivery_is_inconclusive());
        assert_eq!(saturated.exact_delivery_wakes_conserve(), None);

        let taken = routes.take();
        assert!(taken.exact_delivery_is_saturated());
        assert!(taken.exact_delivery_is_inconclusive());
        assert_eq!(taken.exact_delivery_wakes_conserve(), None);
        assert_eq!(routes.snapshot(), ProcessAuthoritySnapshot::default());
    }

    #[test]
    fn exact_delivery_merge_overflow_is_inconclusive() {
        let mut merged = ProcessAuthoritySnapshot {
            staged_delivery_commits: u64::MAX,
            exact_wake_posts: u64::MAX,
            ..ProcessAuthoritySnapshot::default()
        };
        merged.merge_from(ProcessAuthoritySnapshot {
            staged_delivery_commits: 1,
            exact_wake_posts: 1,
            ..ProcessAuthoritySnapshot::default()
        });

        assert_eq!(merged.staged_delivery_commits(), u64::MAX);
        assert_eq!(merged.exact_wake_posts(), u64::MAX);
        assert!(merged.exact_delivery_is_saturated());
        assert!(merged.exact_delivery_is_inconclusive());
        assert_eq!(merged.exact_delivery_wakes_conserve(), None);
    }
}
