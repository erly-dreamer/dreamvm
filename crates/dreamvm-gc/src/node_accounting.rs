//! Per-VM GC accounting for `erlang:statistics(garbage_collection)`.
//!
//! OTP gathers completed collection counts and reclaimed words from every
//! scheduler in one VM. DREAM uses one typed owner shared by sibling schedulers
//! and explicitly records each completed production collection into it.
//!
//! Reclaimed words are the semantic receipt from the completed ordinary
//! collection. Physical collection diagnostics remain separate.

use std::sync::atomic::{AtomicU64, Ordering};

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
    pub fn record(&self, reclaimed_words: usize) {
        saturating_add(&self.collections, 1);
        let reclaimed = u64::try_from(reclaimed_words).unwrap_or(u64::MAX);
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
    use std::sync::atomic::Ordering;

    #[test]
    fn aggregates_are_independent_and_recreation_starts_empty() {
        let a = GcAccounting::new();
        let b = GcAccounting::new();
        a.record(10);
        b.record(5);
        assert_eq!(a.totals(), (1, 10));
        assert_eq!(b.totals(), (1, 5));
        a.record(3);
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
        accounting.record(1);

        assert_eq!(accounting.totals(), (1, u64::MAX));
    }
}
