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
/// The floor of 1 matches OTP's `if (reds < 1) return 1`; OTP's `int`
/// ceiling (`INT_MAX`) is not reproduced because DREAM's reduction
/// budget is `usize`-wide and a single collection cannot move more than
/// `usize::MAX` words.
#[must_use]
pub fn gc_cost(live_words: usize, resize_words: usize) -> usize {
    (live_words / 10 + resize_words / 100).max(1)
}

// ---------------------------------------------------------------------------
// GcStats
// ---------------------------------------------------------------------------

/// Diagnostic counters produced by a single GC pass.
///
/// Returned by [`crate::ProcessHeap::gc_minor`] and [`crate::ProcessHeap::gc_major`].
/// Every field is zero-cost to produce; the elapsed time uses
/// [`std::time::Instant`] and is accurate to the OS timer resolution.
///
/// ## Interpreting the counters
///
/// - `young_kept` / `old_kept`: collector units that survived. The snapshot
///   collector records exact source-generation provenance. Arena minor
///   collection does too, but arena major collection currently derives the
///   split from aggregate generation sizes; only its total is exact.
/// - `young_dropped` / `old_dropped`: collector units that were not reachable
///   from the root set and were freed (their `Drop` impl runs).
///   `ResourceRef` terms among these trigger the registered drop hook
///   before their `Term` is dropped.
/// - `elapsed`: wall-clock time for the entire collection pass,
///   including root-set scanning, copying, and drop-hook invocations.
///   Used by the criterion benchmark harness (C4 chunk) to build pause
///   histograms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcStats {
    /// Young-generation collector units that survived the collection.
    pub young_kept: usize,
    /// Young-generation collector units that were freed.
    pub young_dropped: usize,
    /// Old-generation collector units that survived a major collection
    /// (zero for minor collections).
    pub old_kept: usize,
    /// Old-generation collector units freed during a major collection
    /// (zero for minor collections).
    pub old_dropped: usize,
    /// Wall-clock time for the entire GC pass.
    pub elapsed: Duration,
}

impl GcStats {
    /// Total collector units that survived the collection.
    pub fn total_kept(&self) -> usize {
        self.young_kept + self.old_kept
    }

    /// Total collector units that were freed.
    pub fn total_dropped(&self) -> usize {
        self.young_dropped + self.old_dropped
    }

    /// Reduction cost to charge the process for this collection (K3 Gap A).
    ///
    /// Matches C BEAM: a GC is not free, it is charged to the running
    /// process's reduction budget proportional to the live data it moved,
    /// so a GC-heavy process yields the scheduler sooner instead of
    /// out-competing allocation-light processes
    /// (`erts/emulator/beam/erl_gc.c:962` `BUMP_REDS(p, reds)` after
    /// `garbage_collect`).
    ///
    /// `live_words` is currently approximated by
    /// [`total_kept`](Self::total_kept). The snapshot collector counts
    /// top-level terms; the arena collector counts cons cells, not the two words
    /// in each cell, and neither includes boxed payload words. `resize_words`
    /// is 0: DREAM's collector
    /// reclaims into a fresh region rather than performing OTP's separate
    /// `grow_new_heap`/`adjust_after_fullsweep` resize-move, so there is no
    /// distinct resize-word count to charge (design:
    /// `reduction-cost-model.md` 3.3). This stays faithful in OTP's
    /// proportionality: where OTP charges the resize term, that term is at
    /// most `size_after/100` and never changes the dominant `size_after/10`
    /// component (e.g. `gc_cost(50, 50) == gc_cost(50, 0) == 5`).
    ///
    /// The cost is independent of which collector is active: the default
    /// snapshot collector and the `unsafe-arena` Cheney collector both
    /// report `young_kept`/`old_kept`, so each is charged its own faithful
    /// live-word count.
    pub fn reduction_cost(&self) -> usize {
        gc_cost(self.total_kept(), 0)
    }

    /// Reduction cost to charge the process for a hibernate full-sweep (K3 residual).
    ///
    /// OTP `erts_garbage_collect_hibernate` (`erl_gc.c:1098-1102`) calls
    /// `gc_cost(final_size, final_size)`, where `final_size` is the
    /// compacted heap after the full sweep.  The double-charge (both
    /// arguments equal) reflects that hibernate compacts to an exact-size
    /// heap: the live-word traversal AND the heap-copy step are both
    /// proportional to `final_size`, so OTP counts both with
    /// `final_size/10 + final_size/100 ≈ 0.11 * final_size`.
    ///
    /// DREAM's analogue of `final_size` is [`total_kept`](Self::total_kept):
    /// the terms that survived both generations after the full sweep.  The
    /// stack words OTP folds into `final_size` have no direct equivalent
    /// here (DREAM's y-stack is register-file state, not heap-resident), so
    /// `total_kept` is the closest faithful approximation.
    pub fn hibernate_reduction_cost(&self) -> usize {
        let live = self.total_kept();
        gc_cost(live, live)
    }
}
