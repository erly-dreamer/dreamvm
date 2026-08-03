//! Feature-gated scheduler authority-boundary observation.
//!
//! These are literal counters for the mechanism that exists today. In
//! particular, they do not imply a route epoch, wake sequence frontier, or
//! dirty-register publication protocol. Runtime owners read or take them only
//! after the scheduler drive loop stops, then merge stopped sibling snapshots.

/// A stopped scheduler's routing, wake, and register-boundary work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedulerAuthoritySnapshot {
    stale_home_forwards: u64,
    inbound_migration_retries: u64,
    wake_drains: u64,
    wake_forwards: u64,
    wake_membership_attempts: u64,
    wake_membership_enqueues: u64,
    wake_membership_coalesces: u64,
    wake_missing_tasks: u64,
    schedule_boundaries: u64,
    boundary_x_register_slots: u64,
    boundary_live_y_register_words: u64,
    task_register_bank_handoffs: u64,
    handoff_x_register_slots: u64,
    handoff_live_y_register_words: u64,
}

macro_rules! getters {
    ($($name:ident => $doc:literal),+ $(,)?) => {
        $(
            #[doc = $doc]
            pub const fn $name(self) -> u64 { self.$name }
        )+
    };
}

impl SchedulerAuthoritySnapshot {
    getters! {
        stale_home_forwards => "Signals forwarded after physical residency rejected their stale home.",
        inbound_migration_retries => "Signals buffered until an inbound Task and process record arrive.",
        wake_drains => "Payload-free Wake signals drained by this scheduler.",
        wake_forwards => "Drained Wake signals forwarded from a stale home.",
        wake_membership_attempts => "Wake operations that consulted run-queue membership.",
        wake_membership_enqueues => "Wake operations that inserted a new run-queue token.",
        wake_membership_coalesces => "Wake operations suppressed by existing queue membership.",
        wake_missing_tasks => "Wake operations whose pool had no resident Task.",
        schedule_boundaries => "Dispatcher returns whose resident register extents were observed.",
        boundary_x_register_slots => "Resident X-register slots exposed at schedule boundaries.",
        boundary_live_y_register_words => "Logically live Y-register words exposed at schedule boundaries.",
        task_register_bank_handoffs => "Migration handoffs that moved one Task and its register bank.",
        handoff_x_register_slots => "X-register slots moved inside Task migration handoffs.",
        handoff_live_y_register_words => "Logically live Y-register words moved inside Task migration handoffs.",
    }

    /// Merge another stopped scheduler's snapshot into this aggregate.
    pub fn merge_from(&mut self, other: Self) {
        macro_rules! merge_fields {
            ($($field:ident),+ $(,)?) => {
                $(self.$field = self.$field.saturating_add(other.$field);)+
            };
        }
        merge_fields! {
            stale_home_forwards,
            inbound_migration_retries,
            wake_drains,
            wake_forwards,
            wake_membership_attempts,
            wake_membership_enqueues,
            wake_membership_coalesces,
            wake_missing_tasks,
            schedule_boundaries,
            boundary_x_register_slots,
            boundary_live_y_register_words,
            task_register_bank_handoffs,
            handoff_x_register_slots,
            handoff_live_y_register_words,
        }
    }

    pub(crate) fn merge_wake_membership(&mut self, wake: WakeMembershipSnapshot) {
        self.wake_membership_attempts = self.wake_membership_attempts.saturating_add(wake.attempts);
        self.wake_membership_enqueues = self.wake_membership_enqueues.saturating_add(wake.enqueues);
        self.wake_membership_coalesces = self
            .wake_membership_coalesces
            .saturating_add(wake.coalesces);
        self.wake_missing_tasks = self.wake_missing_tasks.saturating_add(wake.missing_tasks);
    }
}

/// Mutable counters owned exclusively by one scheduler thread.
#[derive(Debug, Default)]
pub(crate) struct SchedulerAuthorityCounters {
    snapshot: SchedulerAuthoritySnapshot,
}

impl SchedulerAuthorityCounters {
    pub(crate) fn record_stale_home_forward(&mut self, wake: bool) {
        self.snapshot.stale_home_forwards = self.snapshot.stale_home_forwards.saturating_add(1);
        if wake {
            self.snapshot.wake_forwards = self.snapshot.wake_forwards.saturating_add(1);
        }
    }

    pub(crate) fn record_inbound_migration_retry(&mut self) {
        self.snapshot.inbound_migration_retries =
            self.snapshot.inbound_migration_retries.saturating_add(1);
    }

    pub(crate) fn record_wake_drain(&mut self) {
        self.snapshot.wake_drains = self.snapshot.wake_drains.saturating_add(1);
    }

    pub(crate) fn record_schedule_boundary(&mut self, x_slots: usize, live_y_words: usize) {
        self.snapshot.schedule_boundaries = self.snapshot.schedule_boundaries.saturating_add(1);
        self.snapshot.boundary_x_register_slots = self
            .snapshot
            .boundary_x_register_slots
            .saturating_add(u64::try_from(x_slots).unwrap_or(u64::MAX));
        self.snapshot.boundary_live_y_register_words = self
            .snapshot
            .boundary_live_y_register_words
            .saturating_add(u64::try_from(live_y_words).unwrap_or(u64::MAX));
    }

    pub(crate) fn record_task_register_bank_handoff(
        &mut self,
        x_slots: usize,
        live_y_words: usize,
    ) {
        self.snapshot.task_register_bank_handoffs =
            self.snapshot.task_register_bank_handoffs.saturating_add(1);
        self.snapshot.handoff_x_register_slots = self
            .snapshot
            .handoff_x_register_slots
            .saturating_add(u64::try_from(x_slots).unwrap_or(u64::MAX));
        self.snapshot.handoff_live_y_register_words = self
            .snapshot
            .handoff_live_y_register_words
            .saturating_add(u64::try_from(live_y_words).unwrap_or(u64::MAX));
    }

    pub(crate) const fn snapshot(&self) -> SchedulerAuthoritySnapshot {
        self.snapshot
    }

    pub(crate) fn take(&mut self) -> SchedulerAuthoritySnapshot {
        std::mem::take(&mut self.snapshot)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WakeMembershipSnapshot {
    pub(crate) attempts: u64,
    pub(crate) enqueues: u64,
    pub(crate) coalesces: u64,
    pub(crate) missing_tasks: u64,
}

#[derive(Debug, Default)]
pub(crate) struct WakeMembershipCounters {
    snapshot: WakeMembershipSnapshot,
}

impl WakeMembershipCounters {
    pub(crate) fn record_enqueue(&mut self) {
        self.snapshot.attempts = self.snapshot.attempts.saturating_add(1);
        self.snapshot.enqueues = self.snapshot.enqueues.saturating_add(1);
    }

    pub(crate) fn record_coalesce(&mut self) {
        self.snapshot.attempts = self.snapshot.attempts.saturating_add(1);
        self.snapshot.coalesces = self.snapshot.coalesces.saturating_add(1);
    }

    pub(crate) fn record_missing_task(&mut self) {
        self.snapshot.attempts = self.snapshot.attempts.saturating_add(1);
        self.snapshot.missing_tasks = self.snapshot.missing_tasks.saturating_add(1);
    }

    pub(crate) const fn snapshot(&self) -> WakeMembershipSnapshot {
        self.snapshot
    }

    pub(crate) fn take(&mut self) -> WakeMembershipSnapshot {
        std::mem::take(&mut self.snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_scheduler_snapshot_merges_literal_authority_work() {
        let mut counters = SchedulerAuthorityCounters::default();
        counters.record_stale_home_forward(true);
        counters.record_inbound_migration_retry();
        counters.record_wake_drain();
        counters.record_schedule_boundary(1024, 3);
        counters.record_task_register_bank_handoff(1024, 2);
        let mut wake = WakeMembershipCounters::default();
        wake.record_enqueue();
        wake.record_coalesce();
        wake.record_missing_task();

        let mut snapshot = counters.take();
        snapshot.merge_wake_membership(wake.take());
        assert_eq!(snapshot.stale_home_forwards(), 1);
        assert_eq!(snapshot.wake_forwards(), 1);
        assert_eq!(snapshot.inbound_migration_retries(), 1);
        assert_eq!(snapshot.wake_drains(), 1);
        assert_eq!(snapshot.wake_membership_attempts(), 3);
        assert_eq!(snapshot.wake_membership_enqueues(), 1);
        assert_eq!(snapshot.wake_membership_coalesces(), 1);
        assert_eq!(snapshot.wake_missing_tasks(), 1);
        assert_eq!(snapshot.schedule_boundaries(), 1);
        assert_eq!(snapshot.boundary_x_register_slots(), 1024);
        assert_eq!(snapshot.boundary_live_y_register_words(), 3);
        assert_eq!(snapshot.task_register_bank_handoffs(), 1);
        assert_eq!(snapshot.handoff_x_register_slots(), 1024);
        assert_eq!(snapshot.handoff_live_y_register_words(), 2);
        assert_eq!(counters.snapshot(), SchedulerAuthoritySnapshot::default());
        assert_eq!(wake.snapshot(), WakeMembershipSnapshot::default());
    }
}
