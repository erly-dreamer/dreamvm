//! Feature-gated counters for focused garbage-collection measurements.
//!
//! Counters are local to the caller thread, use saturating arithmetic, and
//! retain no term contents or heap addresses. Taking a snapshot resets the
//! thread so independent focused runs do not inherit earlier activity.

use std::cell::Cell;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::GcStats;

/// Exact caller-thread counts for garbage-collection requests and passes.
///
/// Request counters describe public collection entry points. Pass counters
/// describe the collector core that actually ran, so a minor request that
/// escalates contributes one minor request, one escalation, and one major/full
/// sweep pass.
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
    /// Young-generation BEAM words retained by completed passes.
    pub young_kept_words: u64,
    /// Young-generation BEAM words reclaimed by completed passes.
    pub young_dropped_words: u64,
    /// Old-generation BEAM words retained by completed passes.
    pub old_kept_words: u64,
    /// Old-generation BEAM words reclaimed by completed passes.
    pub old_dropped_words: u64,
    /// Young-generation survivor words promoted by completed minor passes.
    pub minor_promoted_words: u64,
    /// Survivor words evacuated by completed major/full-sweep passes.
    ///
    /// The selected RegionSet physically moves these words into fresh young
    /// space. The inverse-gated snapshot model records the corresponding BEAM-word
    /// claims moved into its fresh young-generation vector; it has no physical
    /// tagged-pointer evacuation.
    pub major_evacuated_words: u64,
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
        }) };
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Clone, Copy)]
pub(crate) enum GcRequestKind {
    Minor,
    Major,
    Hibernate,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Clone, Copy)]
pub(crate) enum GcPassKind {
    Minor,
    MajorFullSweep,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn count_from_usize(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn record_request(kind: GcRequestKind, root_slots: usize) {
    GC_OBSERVATION.with(|cell| {
        let mut counts = cell.get();
        let request = match kind {
            GcRequestKind::Minor => &mut counts.minor_requests,
            GcRequestKind::Major => &mut counts.major_requests,
            GcRequestKind::Hibernate => &mut counts.hibernate_requests,
        };
        *request = request.saturating_add(1);
        counts.root_slots_presented = counts
            .root_slots_presented
            .saturating_add(count_from_usize(root_slots));
        cell.set(counts);
    });
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn record_minor_escalation() {
    GC_OBSERVATION.with(|cell| {
        let mut counts = cell.get();
        counts.minor_escalations = counts.minor_escalations.saturating_add(1);
        cell.set(counts);
    });
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn record_completed_pass(kind: GcPassKind, stats: &GcStats) {
    GC_OBSERVATION.with(|cell| {
        let mut counts = cell.get();
        counts.young_kept_words = counts
            .young_kept_words
            .saturating_add(count_from_usize(stats.young_kept));
        counts.young_dropped_words = counts
            .young_dropped_words
            .saturating_add(count_from_usize(stats.young_dropped));
        counts.old_kept_words = counts
            .old_kept_words
            .saturating_add(count_from_usize(stats.old_kept));
        counts.old_dropped_words = counts
            .old_dropped_words
            .saturating_add(count_from_usize(stats.old_dropped));
        match kind {
            GcPassKind::Minor => {
                counts.minor_passes = counts.minor_passes.saturating_add(1);
                counts.minor_promoted_words = counts
                    .minor_promoted_words
                    .saturating_add(count_from_usize(stats.young_kept));
            }
            GcPassKind::MajorFullSweep => {
                counts.major_full_sweep_passes = counts.major_full_sweep_passes.saturating_add(1);
                counts.major_evacuated_words = counts
                    .major_evacuated_words
                    .saturating_add(count_from_usize(stats.total_kept()));
            }
        }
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use std::time::Duration;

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
            ]
            .into_iter()
            .all(|count| count == u64::MAX)
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn observation_arithmetic_saturates() {
        GC_OBSERVATION.with(|cell| {
            cell.set(GcObservationSnapshot {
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
            });
        });

        record_request(GcRequestKind::Minor, usize::MAX);
        record_request(GcRequestKind::Major, usize::MAX);
        record_request(GcRequestKind::Hibernate, usize::MAX);
        record_minor_escalation();
        let stats = GcStats {
            young_kept: usize::MAX,
            young_dropped: usize::MAX,
            old_kept: usize::MAX,
            old_dropped: usize::MAX,
            elapsed: Duration::ZERO,
        };
        record_completed_pass(GcPassKind::Minor, &stats);
        record_completed_pass(GcPassKind::MajorFullSweep, &stats);

        let counts = take_gc_observation();
        assert!(
            [
                counts.minor_requests,
                counts.major_requests,
                counts.hibernate_requests,
                counts.minor_escalations,
                counts.minor_passes,
                counts.major_full_sweep_passes,
                counts.root_slots_presented,
                counts.young_kept_words,
                counts.young_dropped_words,
                counts.old_kept_words,
                counts.old_dropped_words,
                counts.minor_promoted_words,
                counts.major_evacuated_words,
            ]
            .into_iter()
            .all(|count| count == u64::MAX)
        );
        assert_eq!(take_gc_observation(), GcObservationSnapshot::default());
    }
}
