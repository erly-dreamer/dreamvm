//! Per-collection diagnostic statistics.

use std::time::Duration;

// ---------------------------------------------------------------------------
// GcStats
// ---------------------------------------------------------------------------

/// Diagnostic counters produced by a single GC pass.
///
/// Returned by [`ProcessHeap::gc_minor`] and [`ProcessHeap::gc_major`].
/// Every field is zero-cost to produce; the elapsed time uses
/// [`std::time::Instant`] and is accurate to the OS timer resolution.
///
/// ## Interpreting the counters
///
/// - `young_kept` / `old_kept`: terms that survived into the next
///   generation. Under minor GC, survivors are promoted to old; under
///   major GC, they land in a freshly compacted old generation.
/// - `young_dropped` / `old_dropped`: terms that were not reachable
///   from the root set and were freed (their `Drop` impl runs).
///   `ResourceRef` terms among these trigger the registered drop hook
///   before their `Term` is dropped.
/// - `elapsed`: wall-clock time for the entire collection pass,
///   including root-set scanning, copying, and drop-hook invocations.
///   Used by the criterion benchmark harness (C4 chunk) to build pause
///   histograms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcStats {
    /// Number of young-generation terms that survived the collection.
    pub young_kept: usize,
    /// Number of young-generation terms that were freed.
    pub young_dropped: usize,
    /// Number of old-generation terms that survived a major collection
    /// (zero for minor collections).
    pub old_kept: usize,
    /// Number of old-generation terms freed during a major collection
    /// (zero for minor collections).
    pub old_dropped: usize,
    /// Wall-clock time for the entire GC pass.
    pub elapsed: Duration,
}

impl GcStats {
    /// Total number of terms that survived the collection.
    pub fn total_kept(&self) -> usize {
        self.young_kept + self.old_kept
    }

    /// Total number of terms that were freed.
    pub fn total_dropped(&self) -> usize {
        self.young_dropped + self.old_dropped
    }
}
