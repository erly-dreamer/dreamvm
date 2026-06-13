//! Node-wide GC accounting for `erlang:statistics(garbage_collection)`.
//!
//! OTP's `statistics(garbage_collection)` returns `{Number_of_GCs,
//! Words_Reclaimed, 0}` -- a *node-wide* aggregate across every process that
//! has ever run a collection, maintained by the global counters
//! `garbage_collection.no` and `garbage_collection.reclaimed`
//! (`erts/emulator/beam/erl_bif_info.c::statistics_1`, the `am_garbage_collection`
//! arm; the counters are bumped in `erl_gc.c::do_major_collection` /
//! `do_minor_collection` via `ERTS_GC_INFO_INC`). The third tuple element is
//! always `0` (historically "calls", now unused -- OTP hard-codes the literal).
//!
//! DREAM tracks the same two quantities here. The recorder is called from the
//! single GC trigger site in `dreamvm-sched`'s run loop after each
//! `gc_minor` / `gc_major` pass; the reader is `statistics(garbage_collection)`.
//!
//! ## "Words reclaimed" under DREAM's term model
//!
//! OTP counts *machine words* freed. DREAM's heap is a `Vec<Term>` of NaN-boxed
//! `Term` values -- each live or dead cell is exactly one machine word
//! (`std::mem::size_of::<Term>() == 8` on the supported 64-bit target). So a
//! `GcStats::total_dropped()` count of N reclaimed terms maps faithfully to N
//! reclaimed words under DREAM's packing. This is a *faithful* mapping, not an
//! approximation: the unit ("word") is identical because one DREAM heap cell is
//! one word. Boxed payloads behind a `Term` (large binaries, big maps) are not
//! separately word-counted -- DREAM has no flat word-addressed heap to walk --
//! so the count is a lower bound on byte-level reclamation for those terms. The
//! shape and the per-cell-word semantics match OTP; the boxed-payload nuance is
//! documented in `docs/crates/dreamvm-gc.md` and flagged in the design doc.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::GcStats;

/// Number of GC passes (minor + major) run node-wide since VM start.
static NUM_GCS: AtomicU64 = AtomicU64::new(0);
/// Total terms (== machine words; see module docs) reclaimed node-wide.
static WORDS_RECLAIMED: AtomicU64 = AtomicU64::new(0);

/// Record one completed GC pass into the node-wide aggregate.
///
/// Called from the scheduler's GC trigger site after every `gc_minor` /
/// `gc_major`. Increments the pass count by one and the reclaimed-words count
/// by the number of terms freed (`GcStats::total_dropped`).
///
/// `Relaxed` ordering is sufficient: the counters are monotone aggregates with
/// no happens-before dependency on other memory, and `statistics/1` only
/// promises eventual-consistency snapshots (OTP reads them without a lock too).
pub fn record_gc(stats: &GcStats) {
    NUM_GCS.fetch_add(1, Ordering::Relaxed);
    WORDS_RECLAIMED.fetch_add(stats.total_dropped() as u64, Ordering::Relaxed);
}

/// Snapshot the node-wide GC aggregate as `(number_of_gcs, words_reclaimed)`.
///
/// Maps directly onto the first two elements of OTP's
/// `statistics(garbage_collection)` tuple. The third element (always `0`) is
/// supplied by the caller in `dreamvm-interp`.
pub fn totals() -> (u64, u64) {
    (
        NUM_GCS.load(Ordering::Relaxed),
        WORDS_RECLAIMED.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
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

    // The accounting statics are process-global; this test asserts monotone
    // deltas rather than absolute values so it is robust to other tests in the
    // same binary having already recorded passes.
    #[test]
    fn record_gc_increments_count_and_words_by_dropped() {
        let (gcs0, words0) = totals();
        record_gc(&stats_with_dropped(7, 3));
        let (gcs1, words1) = totals();
        assert_eq!(gcs1 - gcs0, 1, "one pass recorded");
        assert_eq!(words1 - words0, 10, "young+old dropped counted as words");

        record_gc(&stats_with_dropped(5, 0));
        let (gcs2, words2) = totals();
        assert_eq!(gcs2 - gcs1, 1);
        assert_eq!(words2 - words1, 5);
    }
}
