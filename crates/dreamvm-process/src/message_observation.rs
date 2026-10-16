//! Feature-gated process-table lifecycle observation for `gen:call` traffic.
//!
//! One [`ProcessTable`](crate::ProcessTable) owns one set of plain counters.
//! The table records only work it performs on its caller thread. Runtime owners
//! read or take a snapshot after that table's drive loop has stopped, then merge
//! stopped sibling snapshots.

/// A stopped process-table snapshot of monitor, alias, timer and selective
/// receive work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MessageSnapshot {
    monitor_setups: u64,
    demonitor_operations: u64,
    alias_registrations: u64,
    alias_removals: u64,
    receive_timer_arms: u64,
    receive_timer_cancellations: u64,
    selective_receive_scans: u64,
    selective_receive_scan_hits: u64,
    selective_receive_removals: u64,
}

impl MessageSnapshot {
    fn assert_gc_field_contract(&self) {
        let Self {
            monitor_setups,
            demonitor_operations,
            alias_registrations,
            alias_removals,
            receive_timer_arms,
            receive_timer_cancellations,
            selective_receive_scans,
            selective_receive_scan_hits,
            selective_receive_removals,
        } = self;
        let _: &u64 = monitor_setups;
        let _: &u64 = demonitor_operations;
        let _: &u64 = alias_registrations;
        let _: &u64 = alias_removals;
        let _: &u64 = receive_timer_arms;
        let _: &u64 = receive_timer_cancellations;
        let _: &u64 = selective_receive_scans;
        let _: &u64 = selective_receive_scan_hits;
        let _: &u64 = selective_receive_removals;
    }

    /// Resident-table process-monitor relationships successfully established.
    pub const fn monitor_setups(self) -> u64 {
        self.monitor_setups
    }

    /// Demonitor requests accepted for a live local observer.
    pub const fn demonitor_operations(self) -> u64 {
        self.demonitor_operations
    }

    /// Process aliases successfully registered by this table.
    pub const fn alias_registrations(self) -> u64 {
        self.alias_registrations
    }

    /// Active process aliases successfully removed by this table.
    pub const fn alias_removals(self) -> u64 {
        self.alias_removals
    }

    /// Receive-after timers successfully armed for resident processes.
    pub const fn receive_timer_arms(self) -> u64 {
        self.receive_timer_arms
    }

    /// Armed receive-after timers cancelled through their retained ref.
    pub const fn receive_timer_cancellations(self) -> u64 {
        self.receive_timer_cancellations
    }

    /// BEAM selective-receive candidate peeks.
    pub const fn selective_receive_scans(self) -> u64 {
        self.selective_receive_scans
    }

    /// Selective-receive peeks that found a candidate message.
    pub const fn selective_receive_scan_hits(self) -> u64 {
        self.selective_receive_scan_hits
    }

    /// Messages removed after a successful selective-receive match.
    pub const fn selective_receive_removals(self) -> u64 {
        self.selective_receive_removals
    }

    /// Merge another stopped table's snapshot into this aggregate.
    pub fn merge_from(&mut self, other: Self) {
        self.monitor_setups = self.monitor_setups.saturating_add(other.monitor_setups);
        self.demonitor_operations = self
            .demonitor_operations
            .saturating_add(other.demonitor_operations);
        self.alias_registrations = self
            .alias_registrations
            .saturating_add(other.alias_registrations);
        self.alias_removals = self.alias_removals.saturating_add(other.alias_removals);
        self.receive_timer_arms = self
            .receive_timer_arms
            .saturating_add(other.receive_timer_arms);
        self.receive_timer_cancellations = self
            .receive_timer_cancellations
            .saturating_add(other.receive_timer_cancellations);
        self.selective_receive_scans = self
            .selective_receive_scans
            .saturating_add(other.selective_receive_scans);
        self.selective_receive_scan_hits = self
            .selective_receive_scan_hits
            .saturating_add(other.selective_receive_scan_hits);
        self.selective_receive_removals = self
            .selective_receive_removals
            .saturating_add(other.selective_receive_removals);
    }
}

/// Mutable counters owned exclusively by one process table's caller thread.
#[derive(Debug, Default)]
pub(crate) struct MessageCounters {
    snapshot: MessageSnapshot,
}

impl MessageCounters {
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self { snapshot } = self;
        let _: &MessageSnapshot = snapshot;
        let _: fn(&MessageSnapshot) = MessageSnapshot::assert_gc_field_contract;
    }

    #[inline]
    pub(crate) fn record_monitor_setup(&mut self) {
        self.snapshot.monitor_setups = self.snapshot.monitor_setups.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_demonitor(&mut self) {
        self.snapshot.demonitor_operations = self.snapshot.demonitor_operations.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_alias_registration(&mut self) {
        self.snapshot.alias_registrations = self.snapshot.alias_registrations.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_alias_removal(&mut self) {
        self.snapshot.alias_removals = self.snapshot.alias_removals.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_receive_timer_arm(&mut self) {
        self.snapshot.receive_timer_arms = self.snapshot.receive_timer_arms.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_receive_timer_cancellation(&mut self) {
        self.snapshot.receive_timer_cancellations =
            self.snapshot.receive_timer_cancellations.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_selective_receive_scan(&mut self, found: bool) {
        self.snapshot.selective_receive_scans =
            self.snapshot.selective_receive_scans.saturating_add(1);
        if found {
            self.snapshot.selective_receive_scan_hits =
                self.snapshot.selective_receive_scan_hits.saturating_add(1);
        }
    }

    #[inline]
    pub(crate) fn record_selective_receive_removal(&mut self) {
        self.snapshot.selective_receive_removals =
            self.snapshot.selective_receive_removals.saturating_add(1);
    }

    pub(crate) const fn snapshot(&self) -> MessageSnapshot {
        self.snapshot
    }

    pub(crate) fn take(&mut self) -> MessageSnapshot {
        std::mem::take(&mut self.snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_snapshots_merge_counter_by_counter() {
        let mut left = MessageCounters::default();
        left.record_monitor_setup();
        left.record_alias_registration();
        left.record_receive_timer_arm();
        let mut right = MessageCounters::default();
        right.record_demonitor();
        right.record_alias_removal();
        right.record_receive_timer_cancellation();
        right.record_selective_receive_scan(true);
        right.record_selective_receive_scan(false);
        right.record_selective_receive_removal();

        let mut merged = left.snapshot();
        merged.merge_from(right.snapshot());

        assert_eq!(merged.monitor_setups(), 1);
        assert_eq!(merged.demonitor_operations(), 1);
        assert_eq!(merged.alias_registrations(), 1);
        assert_eq!(merged.alias_removals(), 1);
        assert_eq!(merged.receive_timer_arms(), 1);
        assert_eq!(merged.receive_timer_cancellations(), 1);
        assert_eq!(merged.selective_receive_scans(), 2);
        assert_eq!(merged.selective_receive_scan_hits(), 1);
        assert_eq!(merged.selective_receive_removals(), 1);
    }
}
