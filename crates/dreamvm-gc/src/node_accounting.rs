//! Per-VM GC accounting for `erlang:statistics(garbage_collection)`.
//!
//! OTP gathers completed collection counts and reclaimed words from every
//! scheduler in one VM. DREAM uses one typed owner shared by sibling schedulers
//! and explicitly records each completed production collection into it.
//!
//! Counts use machine words, matching OTP's public unit. Arena collection can
//! count reclaimed cons storage exactly and separately allocated boxed payloads
//! when the final direct reference is released. Nested boxes released only by a
//! parent box's destructor remain a representation-level residual.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::GcStats;

/// VM-lifetime aggregate of completed collections and reclaimed heap words.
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
        saturating_add(&self.collections, 1);
        let reclaimed = u64::try_from(stats.total_dropped()).unwrap_or(u64::MAX);
        saturating_add(&self.words_reclaimed, reclaimed);
    }

    /// Snapshot `(number_of_collections, reclaimed_words)` for this VM.
    pub fn totals(&self) -> (u64, u64) {
        (
            self.collections.load(Ordering::Relaxed),
            self.words_reclaimed.load(Ordering::Relaxed),
        )
    }
}

fn saturating_add(counter: &AtomicU64, amount: u64) {
    let _ = counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(amount))
    });
}

#[cfg(test)]
mod tests {
    use super::GcAccounting;
    use crate::GcStats;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    fn stats_with_dropped(young: usize, old: usize) -> GcStats {
        GcStats {
            young_kept: 0,
            young_dropped: young,
            old_kept: 0,
            old_dropped: old,
            unattributed_kept: 0,
            unattributed_dropped: 0,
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

    #[test]
    fn reclaimed_word_total_saturates_instead_of_wrapping() {
        let accounting = GcAccounting::new();
        accounting
            .words_reclaimed
            .store(u64::MAX, Ordering::Relaxed);
        accounting.record(&stats_with_dropped(1, 0));

        assert_eq!(accounting.totals(), (1, u64::MAX));
    }
}
