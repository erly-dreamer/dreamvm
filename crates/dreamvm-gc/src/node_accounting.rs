//! Per-VM GC accounting for `erlang:statistics(garbage_collection)`.
//!
//! OTP gathers completed collection counts and reclaimed words from every
//! scheduler in one VM. DREAM uses one typed owner shared by sibling schedulers
//! and explicitly records each completed production collection into it.
//!
//! ## Reclaimed-word unit
//!
//! OTP counts machine words freed. A DREAM heap cell is one NaN-boxed `Term`,
//! also one machine word on the supported 64-bit target, so
//! `GcStats::total_dropped()` is the reclaimed-cell word count. Boxed payloads
//! behind a term are not separately walked because DREAM has no flat
//! word-addressed heap. The result is therefore a lower bound on byte-level
//! reclamation for binaries, maps, and other boxed payloads.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::GcStats;

/// VM-lifetime aggregate of completed collections and reclaimed heap cells.
#[derive(Debug, Default)]
pub struct GcAccounting {
    collections: AtomicU64,
    words_reclaimed: AtomicU64,
}

impl GcAccounting {
    /// Create a fresh aggregate for one VM.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one completed collection.
    ///
    /// Relaxed ordering is sufficient: these are monotone statistical counters
    /// with no happens-before relationship to heap contents.
    pub fn record(&self, stats: &GcStats) {
        self.collections.fetch_add(1, Ordering::Relaxed);
        self.words_reclaimed
            .fetch_add(stats.total_dropped() as u64, Ordering::Relaxed);
    }

    /// Snapshot `(number_of_collections, reclaimed_words)` for this VM.
    pub fn totals(&self) -> (u64, u64) {
        (
            self.collections.load(Ordering::Relaxed),
            self.words_reclaimed.load(Ordering::Relaxed),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::GcAccounting;
    use crate::GcStats;
    use std::time::Duration;

    fn stats_with_dropped(young: usize, old: usize) -> GcStats {
        GcStats {
            young_kept: 0,
            young_dropped: young,
            old_kept: 0,
            old_dropped: old,
            elapsed: Duration::ZERO,
        }
    }

    #[test]
    fn aggregates_are_independent_and_recreation_starts_empty() {
        let a = GcAccounting::new();
        let b = GcAccounting::new();
        a.record(&stats_with_dropped(7, 3));
        b.record(&stats_with_dropped(5, 0));
        assert_eq!(a.totals(), (1, 10));
        assert_eq!(b.totals(), (1, 5));
        a.record(&stats_with_dropped(2, 1));
        assert_eq!(a.totals(), (2, 13));
        assert_eq!(b.totals(), (1, 5));

        let recreated = GcAccounting::new();
        assert_eq!(recreated.totals(), (0, 0));
    }
}
