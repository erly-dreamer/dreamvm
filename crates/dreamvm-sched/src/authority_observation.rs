//! Feature-gated scheduler authority-boundary observation.
//!
//! These are literal counters for the mechanism that exists today. Exact
//! delivery wakes carry a route epoch, but the counters do not imply the final
//! arrival-to-drain wake frontier or a dirty-register publication protocol.
//! Runtime owners read or take them only after the scheduler drive loop stops,
//! then merge stopped sibling snapshots.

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
    routed_wake_saturated: bool,
    routed_wake_inconclusive: bool,
    routed_wake_observations: u64,
    routed_wake_current: u64,
    routed_wake_superseded: u64,
    routed_wake_not_live: u64,
    routed_wake_stale_generation: u64,
    routed_wake_stale_producer: u64,
    routed_wake_future_epoch: u64,
    routed_wake_corrupt_transition: u64,
    routed_wake_unexpected_moving: u64,
    routed_wake_applied: u64,
    routed_wake_reposts: u64,
    routed_wake_buffers: u64,
    routed_wake_unroutable: u64,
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
        routed_wake_observations => "Exact routed wakes re-resolved by this scheduler.",
        routed_wake_current => "Exact routed wakes whose observation remained current.",
        routed_wake_superseded => "Exact routed wakes restamped after a valid route advance.",
        routed_wake_not_live => "Exact routed wakes terminalized because the PID was not live.",
        routed_wake_stale_generation => "Exact routed wakes terminalized at another PID generation.",
        routed_wake_stale_producer => "Exact routed wakes terminalized at a changed producer.",
        routed_wake_future_epoch => "Exact routed wakes rejected for a future epoch.",
        routed_wake_corrupt_transition => "Exact routed wakes rejected for a corrupt transition.",
        routed_wake_unexpected_moving => "Exact routed wakes rejected on an unadopted Moving state.",
        routed_wake_applied => "Current exact wakes applied to a physical resident.",
        routed_wake_reposts => "Classified exact wakes reposted with retained or refreshed observations.",
        routed_wake_buffers => "Classified exact wakes retained during inbound migration transit.",
        routed_wake_unroutable => "Current or superseded exact wakes that failed closed without an action.",
        schedule_boundaries => "Dispatcher returns whose resident register extents were observed.",
        boundary_x_register_slots => "Resident X-register slots exposed at schedule boundaries.",
        boundary_live_y_register_words => "Logically live Y-register words exposed at schedule boundaries.",
        task_register_bank_handoffs => "Migration handoffs that moved one Task and its register bank.",
        handoff_x_register_slots => "X-register slots moved inside Task migration handoffs.",
        handoff_live_y_register_words => "Logically live Y-register words moved inside Task migration handoffs.",
    }

    /// Whether any routed-wake counter exceeded its representable range.
    pub const fn routed_wake_is_saturated(self) -> bool {
        self.routed_wake_saturated
    }

    /// Whether routed-wake conservation has lost conclusive evidence.
    pub const fn routed_wake_is_inconclusive(self) -> bool {
        self.routed_wake_inconclusive || self.routed_wake_saturated
    }

    /// Whether every exact wake observation has one route classification.
    pub const fn routed_wake_classifications_conserve(self) -> Option<bool> {
        if self.routed_wake_is_inconclusive() {
            return None;
        }
        let Some(classifications) = self
            .routed_wake_current
            .checked_add(self.routed_wake_superseded)
        else {
            return None;
        };
        let Some(classifications) = classifications.checked_add(self.routed_wake_not_live) else {
            return None;
        };
        let Some(classifications) = classifications.checked_add(self.routed_wake_stale_generation)
        else {
            return None;
        };
        let Some(classifications) = classifications.checked_add(self.routed_wake_stale_producer)
        else {
            return None;
        };
        let Some(classifications) = classifications.checked_add(self.routed_wake_future_epoch)
        else {
            return None;
        };
        let Some(classifications) = classifications.checked_add(self.routed_wake_corrupt_transition)
        else {
            return None;
        };
        match classifications.checked_add(self.routed_wake_unexpected_moving) {
            Some(classifications) => Some(self.routed_wake_observations == classifications),
            None => None,
        }
    }

    /// Whether every nonterminal exact wake classification has one owner action.
    pub const fn routed_wake_actions_conserve(self) -> Option<bool> {
        if self.routed_wake_is_inconclusive() {
            return None;
        }
        let Some(nonterminal) = self
            .routed_wake_current
            .checked_add(self.routed_wake_superseded)
        else {
            return None;
        };
        let Some(actions) = self
            .routed_wake_applied
            .checked_add(self.routed_wake_reposts)
        else {
            return None;
        };
        let Some(actions) = actions.checked_add(self.routed_wake_buffers) else {
            return None;
        };
        match actions.checked_add(self.routed_wake_unroutable) {
            Some(actions) => Some(nonterminal == actions),
            None => None,
        }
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
        self.routed_wake_saturated |= other.routed_wake_saturated;
        self.routed_wake_inconclusive |= other.routed_wake_inconclusive;
        macro_rules! merge_routed_wake_fields {
            ($($field:ident),+ $(,)?) => {
                $(match self.$field.checked_add(other.$field) {
                    Some(merged) => self.$field = merged,
                    None => {
                        self.$field = u64::MAX;
                        self.routed_wake_saturated = true;
                        self.routed_wake_inconclusive = true;
                    }
                })+
            };
        }
        merge_routed_wake_fields! {
            routed_wake_observations,
            routed_wake_current,
            routed_wake_superseded,
            routed_wake_not_live,
            routed_wake_stale_generation,
            routed_wake_stale_producer,
            routed_wake_future_epoch,
            routed_wake_corrupt_transition,
            routed_wake_unexpected_moving,
            routed_wake_applied,
            routed_wake_reposts,
            routed_wake_buffers,
            routed_wake_unroutable,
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

macro_rules! record_routed_terminal {
    ($name:ident, $field:ident) => {
        pub(crate) fn $name(&mut self) {
            increment_routed_wake!(self, routed_wake_observations);
            increment_routed_wake!(self, $field);
        }
    };
}

macro_rules! increment_routed_wake {
    ($self:ident, $field:ident) => {
        match $self.snapshot.$field.checked_add(1) {
            Some(next) => $self.snapshot.$field = next,
            None => {
                $self.snapshot.routed_wake_saturated = true;
                $self.snapshot.routed_wake_inconclusive = true;
            }
        }
    };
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

    pub(crate) fn record_routed_wake_current(&mut self) {
        increment_routed_wake!(self, routed_wake_observations);
        increment_routed_wake!(self, routed_wake_current);
    }

    pub(crate) fn record_routed_wake_superseded(&mut self) {
        increment_routed_wake!(self, routed_wake_observations);
        increment_routed_wake!(self, routed_wake_superseded);
    }

    record_routed_terminal!(record_routed_wake_not_live, routed_wake_not_live);
    record_routed_terminal!(
        record_routed_wake_stale_generation,
        routed_wake_stale_generation
    );
    record_routed_terminal!(record_routed_wake_stale_producer, routed_wake_stale_producer);
    record_routed_terminal!(record_routed_wake_future_epoch, routed_wake_future_epoch);
    record_routed_terminal!(
        record_routed_wake_corrupt_transition,
        routed_wake_corrupt_transition
    );
    record_routed_terminal!(
        record_routed_wake_unexpected_moving,
        routed_wake_unexpected_moving
    );

    pub(crate) fn record_routed_wake_applied(&mut self) {
        increment_routed_wake!(self, routed_wake_applied);
    }

    pub(crate) fn record_routed_wake_repost(&mut self) {
        increment_routed_wake!(self, routed_wake_reposts);
    }

    pub(crate) fn record_routed_wake_buffer(&mut self) {
        increment_routed_wake!(self, routed_wake_buffers);
    }

    pub(crate) fn record_routed_wake_unroutable(&mut self) {
        increment_routed_wake!(self, routed_wake_unroutable);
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
        counters.record_routed_wake_current();
        counters.record_routed_wake_superseded();
        counters.record_routed_wake_not_live();
        counters.record_routed_wake_stale_generation();
        counters.record_routed_wake_stale_producer();
        counters.record_routed_wake_future_epoch();
        counters.record_routed_wake_corrupt_transition();
        counters.record_routed_wake_unexpected_moving();
        counters.record_routed_wake_applied();
        counters.record_routed_wake_repost();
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
        assert_eq!(snapshot.routed_wake_observations(), 8);
        assert_eq!(snapshot.routed_wake_current(), 1);
        assert_eq!(snapshot.routed_wake_superseded(), 1);
        assert_eq!(snapshot.routed_wake_not_live(), 1);
        assert_eq!(snapshot.routed_wake_stale_generation(), 1);
        assert_eq!(snapshot.routed_wake_stale_producer(), 1);
        assert_eq!(snapshot.routed_wake_future_epoch(), 1);
        assert_eq!(snapshot.routed_wake_corrupt_transition(), 1);
        assert_eq!(snapshot.routed_wake_unexpected_moving(), 1);
        assert_eq!(snapshot.routed_wake_applied(), 1);
        assert_eq!(snapshot.routed_wake_reposts(), 1);
        assert_eq!(snapshot.routed_wake_classifications_conserve(), Some(true));
        assert_eq!(snapshot.routed_wake_actions_conserve(), Some(true));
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

    #[test]
    fn routed_wake_saturation_is_sticky_through_snapshot_and_take() {
        let mut counters = SchedulerAuthorityCounters::default();
        counters.snapshot.routed_wake_observations = u64::MAX - 1;
        counters.record_routed_wake_current();
        assert!(!counters.snapshot().routed_wake_is_saturated());

        counters.record_routed_wake_current();
        counters.snapshot.routed_wake_observations = 0;
        let saturated = counters.snapshot();
        assert!(saturated.routed_wake_is_saturated());
        assert!(saturated.routed_wake_is_inconclusive());
        assert_eq!(saturated.routed_wake_classifications_conserve(), None);
        assert_eq!(saturated.routed_wake_actions_conserve(), None);

        let taken = counters.take();
        assert!(taken.routed_wake_is_saturated());
        assert!(taken.routed_wake_is_inconclusive());
        assert_eq!(taken.routed_wake_classifications_conserve(), None);
        assert_eq!(taken.routed_wake_actions_conserve(), None);
        assert_eq!(counters.snapshot(), SchedulerAuthoritySnapshot::default());
    }

    #[test]
    fn routed_wake_merge_and_sum_overflow_are_inconclusive() {
        let mut merged = SchedulerAuthoritySnapshot {
            routed_wake_observations: u64::MAX,
            routed_wake_current: u64::MAX,
            ..SchedulerAuthoritySnapshot::default()
        };
        merged.merge_from(SchedulerAuthoritySnapshot {
            routed_wake_observations: 1,
            routed_wake_current: 1,
            ..SchedulerAuthoritySnapshot::default()
        });
        assert_eq!(merged.routed_wake_observations(), u64::MAX);
        assert_eq!(merged.routed_wake_current(), u64::MAX);
        assert!(merged.routed_wake_is_saturated());
        assert!(merged.routed_wake_is_inconclusive());
        assert_eq!(merged.routed_wake_classifications_conserve(), None);
        assert_eq!(merged.routed_wake_actions_conserve(), None);

        let sum_overflow = SchedulerAuthoritySnapshot {
            routed_wake_current: u64::MAX,
            routed_wake_superseded: 1,
            ..SchedulerAuthoritySnapshot::default()
        };
        assert_eq!(sum_overflow.routed_wake_classifications_conserve(), None);
        assert_eq!(sum_overflow.routed_wake_actions_conserve(), None);
    }
}
