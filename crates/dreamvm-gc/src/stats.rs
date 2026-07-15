//! Per-collection diagnostic statistics.

use std::time::Duration;

/// OTP `gc_cost` -- the reduction cost of a completed collection.
///
/// Reproduces `erts/emulator/beam/erl_gc.c:219-230` exactly:
///
/// ```c
/// static ERTS_INLINE int
/// gc_cost(Uint gc_moved_live_words, Uint resize_moved_words)
/// {
///     Sint reds;
///     reds = gc_moved_live_words/10;
///     reds += resize_moved_words/100;
///     if (reds < 1) return 1;
///     if (reds > INT_MAX) return INT_MAX;
///     return (int) reds;
/// }
/// ```
///
/// `live_words` is the live heap size after the collection (OTP's
/// `size_after`, passed by both the minor return at `erl_gc.c:1539`
/// -- `gc_cost(size_after, adjust_size)` -- and the major return at
/// `:1928` -- `gc_cost(size_after, adjusted ? size_after : 0)`).
/// `resize_words` is the words moved by a heap resize/grow (OTP's
/// `adjust_size`; zero when the heap was not resized).
///
/// The result is floored at one and capped at `i32::MAX`, matching OTP's
/// signed-int return type. Intermediate arithmetic saturates so diagnostic or
/// synthetic inputs cannot overflow before the cap is applied.
#[must_use]
pub fn gc_cost(live_words: usize, resize_words: usize) -> usize {
    (live_words / 10)
        .saturating_add(resize_words / 100)
        .clamp(1, i32::MAX as usize)
}

// ---------------------------------------------------------------------------
// GcStats
// ---------------------------------------------------------------------------

/// Diagnostic counters produced by a single GC pass.
///
/// Returned by the minor, major, and hibernate collection methods on
/// [`crate::ProcessHeap`].
///
/// ## Interpreting the counters
///
/// - `young_kept` / `old_kept`: machine words that survived, attributed to the
///   generation which owned them before collection.
/// - `young_dropped` / `old_dropped`: machine words that were not reachable
///   from the root set and were freed (their `Drop` impl runs).
///   `ResourceRef` terms among these trigger the registered drop hook
///   before their `Term` is dropped.
/// - `unattributed_kept` / `unattributed_dropped`: machine words represented by
///   arena boxed payloads. Those allocations live outside the young and old
///   regions, so the collector does not invent generation provenance. Snapshot
///   collection attributes the complete flat term size to its source generation
///   and leaves these fields at zero. Arena reclamation cannot observe a nested
///   box released only by its parent box's destructor, so `unattributed_dropped`
///   remains a lower bound in that case.
/// - `elapsed`: wall-clock time for the entire collection pass,
///   including root-set scanning, copying, and drop-hook invocations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcStats {
    /// Young-generation machine words that survived the collection.
    pub young_kept: usize,
    /// Young-generation machine words that were freed.
    pub young_dropped: usize,
    /// Old-generation machine words that survived a major collection
    /// (zero for minor collections).
    pub old_kept: usize,
    /// Old-generation machine words freed during a major collection
    /// (zero for minor collections).
    pub old_dropped: usize,
    /// Machine words counted without source-generation provenance.
    pub unattributed_kept: usize,
    /// Reclaimed machine words counted without source-generation provenance.
    pub unattributed_dropped: usize,
    /// Wall-clock time for the entire GC pass.
    pub elapsed: Duration,
}

impl GcStats {
    /// Total machine words that survived the collection.
    pub fn total_kept(&self) -> usize {
        self.young_kept
            .saturating_add(self.old_kept)
            .saturating_add(self.unattributed_kept)
    }

    /// Total machine words that were freed.
    pub fn total_dropped(&self) -> usize {
        self.young_dropped
            .saturating_add(self.old_dropped)
            .saturating_add(self.unattributed_dropped)
    }

    /// Reduction cost to charge the process for this collection.
    ///
    /// Matches C BEAM: a GC is not free, it is charged to the running
    /// process's reduction budget proportional to the live data it moved,
    /// so a GC-heavy process yields the scheduler sooner instead of
    /// out-competing allocation-light processes
    /// (`erts/emulator/beam/erl_gc.c:962` `BUMP_REDS(p, reds)` after
    /// `garbage_collect`).
    ///
    /// `live_words` is [`total_kept`](Self::total_kept). The arena collector
    /// counts every moved cons as two words and distinct reachable boxed
    /// payloads reached by the trace by their shallow BEAM footprint.
    /// `resize_words` is 0: DREAM's collector reclaims into a fresh region
    /// rather than performing OTP's separate
    /// `grow_new_heap`/`adjust_after_fullsweep` resize-move, so there is no
    /// distinct resize-word count to charge (design:
    /// `reduction-cost-model.md` 3.3). This stays faithful in OTP's
    /// proportionality: where OTP charges the resize term, that term is at
    /// most `size_after/100` and never changes the dominant `size_after/10`
    /// component (e.g. `gc_cost(50, 50) == gc_cost(50, 0) == 5`).
    ///
    /// Both collectors therefore charge the same physical unit. See the crate
    /// scope document for the remaining representation-level counting limits.
    pub fn reduction_cost(&self) -> usize {
        gc_cost(self.total_kept(), 0)
    }

    /// Reduction cost to charge the process for a hibernate full sweep.
    ///
    /// OTP `erts_garbage_collect_hibernate` (`erl_gc.c:1098-1102`) calls
    /// `gc_cost(final_size, final_size)`, where `final_size` is the
    /// compacted heap after the full sweep.  The double-charge (both
    /// arguments equal) reflects that hibernate compacts to an exact-size
    /// heap: the live-word traversal AND the heap-copy step are both
    /// proportional to `final_size`, so OTP counts both with
    /// `final_size/10 + final_size/100`, or roughly `0.11 * final_size`.
    ///
    /// DREAM's analogue of `final_size` is [`total_kept`](Self::total_kept):
    /// the terms that survived both generations after the full sweep. The
    /// stack words OTP folds into `final_size` have no direct equivalent
    /// here (DREAM's y-stack is register-file state, not heap-resident), so
    /// `total_kept` is the closest faithful approximation.
    pub fn hibernate_reduction_cost(&self) -> usize {
        let live = self.total_kept();
        gc_cost(live, live)
    }
}

#[cfg(test)]
mod tests {
    use super::{GcStats, gc_cost};
    use std::time::Duration;

    #[test]
    fn gc_cost_applies_the_otp_floor_and_ceiling_without_overflow() {
        assert_eq!(gc_cost(0, 0), 1);
        assert_eq!(gc_cost(100, 100), 11);
        assert_eq!(gc_cost(usize::MAX, usize::MAX), i32::MAX as usize);
    }

    #[test]
    fn aggregate_totals_saturate_for_synthetic_diagnostics() {
        let stats = GcStats {
            young_kept: usize::MAX,
            young_dropped: usize::MAX,
            old_kept: 1,
            old_dropped: 1,
            unattributed_kept: 1,
            unattributed_dropped: 1,
            elapsed: Duration::ZERO,
        };

        assert_eq!(stats.total_kept(), usize::MAX);
        assert_eq!(stats.total_dropped(), usize::MAX);
        assert_eq!(stats.reduction_cost(), i32::MAX as usize);
        assert_eq!(stats.hibernate_reduction_cost(), i32::MAX as usize);
    }
}
