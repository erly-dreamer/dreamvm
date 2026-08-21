//! Feature-gated scheduler-local work observation.
//!
//! Counters are plain integers owned by one scheduler thread. A runtime owner
//! reads or takes them only after stopping that scheduler, then merges stopped
//! sibling snapshots. Ordinary builds omit the counters and every recording
//! statement at compile time.

/// A stopped scheduler's work and queue counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedulerWorkSnapshot {
    normal_process_slots: u64,
    park_attempts: u64,
    cross_home_process_signals: u64,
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
        park_attempts => "Entries into either scheduler idle-park path.",
        cross_home_process_signals => "Process-targeted cross-scheduler envelopes drained by this owner.",
    }

    /// Process slots that reached the dispatcher through Store selection.
    pub const fn useful_process_slots(self) -> u64 {
        self.normal_process_slots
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
            park_attempts,
            cross_home_process_signals,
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
        record_park_attempt => park_attempts,
        record_cross_home_process_signal => cross_home_process_signals,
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

        let mut right = SchedulerWorkCounters::default();
        right.record_park_attempt();

        let mut merged = left.snapshot();
        merged.merge_from(right.take());

        assert_eq!(merged.useful_process_slots(), 1);
        assert_eq!(merged.park_attempts(), 1);
        assert_eq!(right.snapshot(), SchedulerWorkSnapshot::default());
    }
}
