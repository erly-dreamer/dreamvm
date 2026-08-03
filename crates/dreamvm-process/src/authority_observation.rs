//! Feature-gated observation at process-table authority boundaries.
//!
//! One process table and its resident map belong to one scheduler thread. The
//! counters use interior mutability only because read lookups are themselves
//! observed; they are read or taken only after that owner stops. Ordinary
//! builds omit this module, its fields, and every recording statement.

use std::cell::Cell;

/// A stopped process table's physical lookup and cross-scheduler route work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessAuthoritySnapshot {
    resident_read_lookups: u64,
    resident_read_hits: u64,
    resident_write_lookups: u64,
    resident_write_hits: u64,
    wake_posts: u64,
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
    /// Payload-free `CrossSchedSignal::Wake` values posted to scheduler inboxes.
    pub const fn wake_posts(self) -> u64 {
        self.wake_posts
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
        self.wake_posts = self.wake_posts.saturating_add(other.wake_posts);
    }
}

#[derive(Debug, Default)]
pub(crate) struct ResidentLookupCounters {
    read_lookups: Cell<u64>,
    read_hits: Cell<u64>,
    write_lookups: Cell<u64>,
    write_hits: Cell<u64>,
}

impl ResidentLookupCounters {
    pub(crate) fn record_read(&self, hit: bool) {
        self.read_lookups
            .set(self.read_lookups.get().saturating_add(1));
        if hit {
            self.read_hits.set(self.read_hits.get().saturating_add(1));
        }
    }

    pub(crate) fn record_writes(&self, hits: usize, lookups: usize) {
        let lookups = u64::try_from(lookups).unwrap_or(u64::MAX);
        let hits = u64::try_from(hits).unwrap_or(u64::MAX);
        self.write_lookups
            .set(self.write_lookups.get().saturating_add(lookups));
        self.write_hits
            .set(self.write_hits.get().saturating_add(hits));
    }

    pub(crate) fn snapshot(&self) -> ProcessAuthoritySnapshot {
        ProcessAuthoritySnapshot {
            resident_read_lookups: self.read_lookups.get(),
            resident_read_hits: self.read_hits.get(),
            resident_write_lookups: self.write_lookups.get(),
            resident_write_hits: self.write_hits.get(),
            ..ProcessAuthoritySnapshot::default()
        }
    }

    pub(crate) fn take(&self) -> ProcessAuthoritySnapshot {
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
    wake_posts: Cell<u64>,
}

impl RouteWakeCounters {
    pub(crate) fn record_wake_post(&self) {
        self.wake_posts.set(self.wake_posts.get().saturating_add(1));
    }

    pub(crate) fn snapshot(&self) -> ProcessAuthoritySnapshot {
        ProcessAuthoritySnapshot {
            wake_posts: self.wake_posts.get(),
            ..ProcessAuthoritySnapshot::default()
        }
    }

    pub(crate) fn take(&self) -> ProcessAuthoritySnapshot {
        let snapshot = self.snapshot();
        self.wake_posts.set(0);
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
        routes.record_wake_post();

        let mut snapshot = lookups.take();
        snapshot.merge_from(routes.take());
        assert_eq!(snapshot.resident_read_lookups(), 2);
        assert_eq!(snapshot.resident_read_hits(), 1);
        assert_eq!(snapshot.resident_read_misses(), 1);
        assert_eq!(snapshot.resident_write_lookups(), 2);
        assert_eq!(snapshot.resident_write_hits(), 1);
        assert_eq!(snapshot.resident_write_misses(), 1);
        assert_eq!(snapshot.wake_posts(), 1);
        assert_eq!(lookups.snapshot(), ProcessAuthoritySnapshot::default());
        assert_eq!(routes.snapshot(), ProcessAuthoritySnapshot::default());
    }
}
