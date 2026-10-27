//! Feature-gated counters for focused garbage-collection measurements.
//!
//! Counters are local to the caller thread, use saturating arithmetic, and
//! retain no term contents or heap addresses. Taking a snapshot resets the
//! thread so independent focused runs do not inherit earlier activity.

use std::cell::Cell;

use dreamvm_term::RegionSetCollectionKind;

use crate::GcStats;

/// Exact caller-thread counts for garbage-collection requests and passes.
///
/// Request counters describe the selected collection kind admitted to the
/// RegionSet. Policy escalation occurs before this boundary, so
/// `minor_escalations` is reserved for a future scheduler observation join.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcObservationSnapshot {
    /// Calls to a minor-collection entry point.
    pub minor_requests: u64,
    /// Calls to an explicit major-collection entry point.
    pub major_requests: u64,
    /// Calls to a hibernate-collection entry point.
    pub hibernate_requests: u64,
    /// Minor requests redirected to a major/full sweep by collector policy.
    pub minor_escalations: u64,
    /// Completed minor collector passes.
    pub minor_passes: u64,
    /// Completed major/full-sweep collector passes, including hibernate.
    pub major_full_sweep_passes: u64,
    /// Root slots presented across collection requests, before recursive trace.
    pub root_slots_presented: u64,
    /// Physical Young direct-storage words retained by completed passes.
    pub young_kept_words: u64,
    /// Physical Young direct-storage words reclaimed by completed passes.
    pub young_dropped_words: u64,
    /// Physical Old direct-storage words retained by completed passes.
    pub old_kept_words: u64,
    /// Physical Old direct-storage words reclaimed by completed passes.
    pub old_dropped_words: u64,
    /// Physical Young survivor words reported by completed minor passes.
    pub minor_promoted_words: u64,
    /// Physical direct-storage words evacuated by completed full sweeps.
    ///
    /// The RegionSet physically moves these words into fresh young space.
    pub major_evacuated_words: u64,
    /// Committed semantic invoices for ordinary Minor and Full collections.
    ///
    /// Hibernate's caller computes its separate final-size invoice, so it
    /// contributes nothing here. Survivor counters cannot reconstruct this
    /// value because the invoice also qualifies exclusions and heap resizing.
    pub ordinary_reductions: u64,
}

impl GcObservationSnapshot {
    /// Merge another stopped-run snapshot into this one with saturation.
    ///
    /// This is the domain-owned join for combining caller-thread snapshots
    /// after their collection runs have stopped. It retains no per-thread or
    /// per-term identity.
    pub fn merge_from(&mut self, other: Self) {
        self.minor_requests = self.minor_requests.saturating_add(other.minor_requests);
        self.major_requests = self.major_requests.saturating_add(other.major_requests);
        self.hibernate_requests = self
            .hibernate_requests
            .saturating_add(other.hibernate_requests);
        self.minor_escalations = self
            .minor_escalations
            .saturating_add(other.minor_escalations);
        self.minor_passes = self.minor_passes.saturating_add(other.minor_passes);
        self.major_full_sweep_passes = self
            .major_full_sweep_passes
            .saturating_add(other.major_full_sweep_passes);
        self.root_slots_presented = self
            .root_slots_presented
            .saturating_add(other.root_slots_presented);
        self.young_kept_words = self.young_kept_words.saturating_add(other.young_kept_words);
        self.young_dropped_words = self
            .young_dropped_words
            .saturating_add(other.young_dropped_words);
        self.old_kept_words = self.old_kept_words.saturating_add(other.old_kept_words);
        self.old_dropped_words = self
            .old_dropped_words
            .saturating_add(other.old_dropped_words);
        self.minor_promoted_words = self
            .minor_promoted_words
            .saturating_add(other.minor_promoted_words);
        self.major_evacuated_words = self
            .major_evacuated_words
            .saturating_add(other.major_evacuated_words);
        self.ordinary_reductions = self
            .ordinary_reductions
            .saturating_add(other.ordinary_reductions);
    }
}

thread_local! {
    static GC_OBSERVATION: Cell<GcObservationSnapshot> =
        const { Cell::new(GcObservationSnapshot {
            minor_requests: 0,
            major_requests: 0,
            hibernate_requests: 0,
            minor_escalations: 0,
            minor_passes: 0,
            major_full_sweep_passes: 0,
            root_slots_presented: 0,
            young_kept_words: 0,
            young_dropped_words: 0,
            old_kept_words: 0,
            old_dropped_words: 0,
            minor_promoted_words: 0,
            major_evacuated_words: 0,
            ordinary_reductions: 0,
        }) };
}

pub(crate) fn record_completed_collection(
    kind: RegionSetCollectionKind,
    root_slots: usize,
    stats: &GcStats,
    reduction_cost: usize,
) {
    let count = |value: usize| u64::try_from(value).unwrap_or(u64::MAX);
    GC_OBSERVATION.with(|cell| {
        let mut counts = cell.get();
        if kind != RegionSetCollectionKind::Hibernate {
            counts.ordinary_reductions = counts
                .ordinary_reductions
                .saturating_add(count(reduction_cost));
        }
        match kind {
            RegionSetCollectionKind::Minor => {
                counts.minor_requests = counts.minor_requests.saturating_add(1);
                counts.minor_passes = counts.minor_passes.saturating_add(1);
                counts.minor_promoted_words = counts
                    .minor_promoted_words
                    .saturating_add(count(stats.young_kept));
            }
            RegionSetCollectionKind::Full | RegionSetCollectionKind::Hibernate => {
                if kind == RegionSetCollectionKind::Hibernate {
                    counts.hibernate_requests = counts.hibernate_requests.saturating_add(1);
                } else {
                    counts.major_requests = counts.major_requests.saturating_add(1);
                }
                counts.major_full_sweep_passes = counts.major_full_sweep_passes.saturating_add(1);
                counts.major_evacuated_words = counts
                    .major_evacuated_words
                    .saturating_add(count(stats.total_kept()));
            }
        }
        counts.root_slots_presented = counts
            .root_slots_presented
            .saturating_add(count(root_slots));
        counts.young_kept_words = counts
            .young_kept_words
            .saturating_add(count(stats.young_kept));
        counts.young_dropped_words = counts
            .young_dropped_words
            .saturating_add(count(stats.young_dropped));
        counts.old_kept_words = counts.old_kept_words.saturating_add(count(stats.old_kept));
        counts.old_dropped_words = counts
            .old_dropped_words
            .saturating_add(count(stats.old_dropped));
        cell.set(counts);
    });
}

/// Reset garbage-collection observation for the calling thread.
pub fn reset_gc_observation() {
    GC_OBSERVATION.with(|cell| cell.set(GcObservationSnapshot::default()));
}

/// Take and reset garbage-collection observation for the calling thread.
///
/// Taking leaves the next focused run at zero. Other threads have independent
/// counters and are unaffected.
pub fn take_gc_observation() -> GcObservationSnapshot {
    GC_OBSERVATION.with(|cell| cell.replace(GcObservationSnapshot::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot(scale: u64) -> GcObservationSnapshot {
        GcObservationSnapshot {
            minor_requests: scale,
            major_requests: scale.saturating_mul(2),
            hibernate_requests: scale.saturating_mul(3),
            minor_escalations: scale.saturating_mul(4),
            minor_passes: scale.saturating_mul(5),
            major_full_sweep_passes: scale.saturating_mul(6),
            root_slots_presented: scale.saturating_mul(7),
            young_kept_words: scale.saturating_mul(8),
            young_dropped_words: scale.saturating_mul(9),
            old_kept_words: scale.saturating_mul(10),
            old_dropped_words: scale.saturating_mul(11),
            minor_promoted_words: scale.saturating_mul(12),
            major_evacuated_words: scale.saturating_mul(13),
            ordinary_reductions: scale.saturating_mul(14),
        }
    }

    #[test]
    fn stopped_run_snapshots_merge_fieldwise_and_saturate() {
        let mut merged = sample_snapshot(1);
        merged.merge_from(sample_snapshot(2));
        assert_eq!(merged, sample_snapshot(3));

        let mut saturated = GcObservationSnapshot {
            minor_requests: u64::MAX,
            major_requests: u64::MAX,
            hibernate_requests: u64::MAX,
            minor_escalations: u64::MAX,
            minor_passes: u64::MAX,
            major_full_sweep_passes: u64::MAX,
            root_slots_presented: u64::MAX,
            young_kept_words: u64::MAX,
            young_dropped_words: u64::MAX,
            old_kept_words: u64::MAX,
            old_dropped_words: u64::MAX,
            minor_promoted_words: u64::MAX,
            major_evacuated_words: u64::MAX,
            ordinary_reductions: u64::MAX,
        };
        saturated.merge_from(sample_snapshot(1));
        assert!(
            [
                saturated.minor_requests,
                saturated.major_requests,
                saturated.hibernate_requests,
                saturated.minor_escalations,
                saturated.minor_passes,
                saturated.major_full_sweep_passes,
                saturated.root_slots_presented,
                saturated.young_kept_words,
                saturated.young_dropped_words,
                saturated.old_kept_words,
                saturated.old_dropped_words,
                saturated.minor_promoted_words,
                saturated.major_evacuated_words,
                saturated.ordinary_reductions,
            ]
            .into_iter()
            .all(|count| count == u64::MAX)
        );
    }
}
