//! Feature-gated scheduler-local work and migration observation.
//!
//! Counters are plain integers owned by one scheduler thread. A runtime owner
//! reads or takes them only after stopping that scheduler, then merges stopped
//! sibling snapshots. Ordinary builds omit the counters and every recording
//! statement at compile time.

/// A stopped scheduler's work, queue, and migration counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedulerWorkSnapshot {
    normal_process_slots: u64,
    inline_process_slots: u64,
    run_queue_dequeues: u64,
    empty_run_queue_polls: u64,
    park_attempts: u64,
    cross_home_process_signals: u64,
    idle_steal_probes: u64,
    idle_steal_candidates: u64,
    push_rebalance_probes: u64,
    push_rebalance_candidates: u64,
    migration_requests: u64,
    migration_grants: u64,
    migration_declines: u64,
    pull_migrations_routed: u64,
    push_migrations_routed: u64,
    offline_migrations_routed: u64,
    spawn_placement_migrations_routed: u64,
    migrations_installed: u64,
    migration_token_restores: u64,
}

macro_rules! snapshot_getters {
    ($($name:ident => $doc:literal),+ $(,)?) => {
        $(
            #[doc = $doc]
            pub const fn $name(self) -> u64 {
                self.$name
            }
        )+
    };
}

impl SchedulerWorkSnapshot {
    snapshot_getters! {
        normal_process_slots => "Process slots reached through the normal dequeue path.",
        inline_process_slots => "Process slots reached through same-process or receiver continuation.",
        run_queue_dequeues => "Run-queue tokens successfully dequeued by the process driver.",
        empty_run_queue_polls => "Normal dequeue attempts that found no run-queue token.",
        park_attempts => "Entries into either scheduler idle-park path.",
        cross_home_process_signals => "Process-targeted cross-scheduler envelopes drained by this owner.",
        idle_steal_probes => "Enabled, wired idle-pull victim probes.",
        idle_steal_candidates => "Victim run-queue tokens raw-popped by idle-pull probes.",
        push_rebalance_probes => "Enabled, wired push-rebalance probes.",
        push_rebalance_candidates => "Local run-queue tokens raw-popped by push-rebalance probes.",
        migration_requests => "Idle-pull migration requests received by this source owner.",
        migration_grants => "Received migration requests granted by this source owner.",
        migration_declines => "Received migration requests declined by this source owner.",
        pull_migrations_routed => "Migration handoffs routed after idle-pull grants.",
        push_migrations_routed => "Migration handoffs routed by push rebalancing.",
        offline_migrations_routed => "Migration handoffs routed by offline-worker evacuation.",
        spawn_placement_migrations_routed => "Migration handoffs routed by spawn placement.",
        migrations_installed => "Migration handoffs installed by this destination owner.",
        migration_token_restores => "Forced run-queue token restores after a migration decline.",
    }

    /// Process slots that reached the dispatcher through either entry path.
    pub const fn useful_process_slots(self) -> u64 {
        self.normal_process_slots
            .saturating_add(self.inline_process_slots)
    }

    /// Merge another stopped scheduler's snapshot into this aggregate.
    pub fn merge_from(&mut self, other: Self) {
        macro_rules! merge_fields {
            ($($field:ident),+ $(,)?) => {
                $(self.$field = self.$field.saturating_add(other.$field);)+
            };
        }
        merge_fields! {
            normal_process_slots,
            inline_process_slots,
            run_queue_dequeues,
            empty_run_queue_polls,
            park_attempts,
            cross_home_process_signals,
            idle_steal_probes,
            idle_steal_candidates,
            push_rebalance_probes,
            push_rebalance_candidates,
            migration_requests,
            migration_grants,
            migration_declines,
            pull_migrations_routed,
            push_migrations_routed,
            offline_migrations_routed,
            spawn_placement_migrations_routed,
            migrations_installed,
            migration_token_restores,
        }
    }
}

/// Mutable counters owned exclusively by one scheduler thread.
#[derive(Debug, Default)]
pub(crate) struct SchedulerWorkCounters {
    snapshot: SchedulerWorkSnapshot,
}

macro_rules! recorders {
    ($($name:ident => $field:ident),+ $(,)?) => {
        $(
            #[inline]
            pub(crate) fn $name(&mut self) {
                self.snapshot.$field = self.snapshot.$field.saturating_add(1);
            }
        )+
    };
}

impl SchedulerWorkCounters {
    recorders! {
        record_normal_process_slot => normal_process_slots,
        record_inline_process_slot => inline_process_slots,
        record_run_queue_dequeue => run_queue_dequeues,
        record_empty_run_queue_poll => empty_run_queue_polls,
        record_park_attempt => park_attempts,
        record_cross_home_process_signal => cross_home_process_signals,
        record_idle_steal_probe => idle_steal_probes,
        record_push_rebalance_probe => push_rebalance_probes,
        record_migration_request => migration_requests,
        record_migration_grant => migration_grants,
        record_migration_decline => migration_declines,
        record_pull_migration_routed => pull_migrations_routed,
        record_push_migration_routed => push_migrations_routed,
        record_offline_migration_routed => offline_migrations_routed,
        record_spawn_placement_migration_routed => spawn_placement_migrations_routed,
        record_migration_installed => migrations_installed,
        record_migration_token_restore => migration_token_restores,
    }

    #[inline]
    pub(crate) fn record_idle_steal_candidates(&mut self, count: usize) {
        let count = u64::try_from(count).unwrap_or(u64::MAX);
        self.snapshot.idle_steal_candidates = self
            .snapshot
            .idle_steal_candidates
            .saturating_add(count);
    }

    #[inline]
    pub(crate) fn record_push_rebalance_candidates(&mut self, count: usize) {
        let count = u64::try_from(count).unwrap_or(u64::MAX);
        self.snapshot.push_rebalance_candidates = self
            .snapshot
            .push_rebalance_candidates
            .saturating_add(count);
    }

    pub(crate) const fn snapshot(&self) -> SchedulerWorkSnapshot {
        self.snapshot
    }

    pub(crate) fn take(&mut self) -> SchedulerWorkSnapshot {
        std::mem::take(&mut self.snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_scheduler_snapshots_merge_and_take() {
        let mut left = SchedulerWorkCounters::default();
        left.record_normal_process_slot();
        left.record_idle_steal_candidates(3);
        left.record_migration_decline();
        left.record_migration_token_restore();

        let mut right = SchedulerWorkCounters::default();
        right.record_inline_process_slot();
        right.record_push_rebalance_candidates(2);
        right.record_migration_installed();

        let mut merged = left.snapshot();
        merged.merge_from(right.take());

        assert_eq!(merged.useful_process_slots(), 2);
        assert_eq!(merged.idle_steal_candidates(), 3);
        assert_eq!(merged.push_rebalance_candidates(), 2);
        assert_eq!(merged.migration_declines(), 1);
        assert_eq!(merged.migration_token_restores(), 1);
        assert_eq!(merged.migrations_installed(), 1);
        assert_eq!(right.snapshot(), SchedulerWorkSnapshot::default());
    }
}
