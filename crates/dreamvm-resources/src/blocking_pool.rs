//! Process-wide blocking-pool accounting: configured ceiling and active DREAM
//! offload work (v0.8 F2).
//!
//! # Why a stamp and not a read
//!
//! DREAM's dirty/offload traps land on tokio's blocking pool
//! (`Handle::spawn_blocking`). Tokio does not expose that pool's CAP through any
//! runtime handle: `RuntimeMetrics` answers `num_blocking_threads()` (how many
//! exist right now) and `num_idle_blocking_threads()`, both of which are the
//! pool's momentary POPULATION, not its ceiling. Reporting a live population as
//! `pool_size` would be a plausible lie of exactly the kind
//! `08-observability.md` forbids -- it reads low on an idle node and climbs
//! under load, so an operator would draw the wrong conclusion from every sample.
//!
//! The ceiling is knowable, but only at the one place that decides it: the
//! composition root that builds the runtime. So it is STAMPED there, by the same
//! first-write-wins `OnceLock` pattern (and for the same layering reason) as
//! [`crate::build_info`]: the writer is the CLI's daemon boot (layer 9), the
//! reader is `dreamvm:blocking_pool_info/0` in `dreamvm-bif-erlang` (layer 6),
//! and a shared low crate is the only home that does not force an upward edge.
//!
//! An unstamped process -- an embedding host that built its own runtime, a unit
//! test -- answers [`None`], and the BIF answers the `unknown` atom. That is
//! honest: nobody told it, and it has no way to find out.
//!
//! The active count is different: DREAM owns its offload submission sites, so
//! each blocking closure enters [`run_tracked`] on the pool thread. This measures
//! busy DREAM work directly. Counting `Process.pending_trap` instead is wrong
//! because the same slot also holds ordinary async socket and TLS waits.
//! Tokio-internal work (for example an embedder's own `spawn_blocking`) is outside
//! this gauge: DREAM cannot instrument closures it does not submit.

use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
};

static BLOCKING_POOL_SIZE: OnceLock<usize> = OnceLock::new();
static BLOCKING_POOL_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// Record the blocking pool's configured ceiling. Called by the composition root
/// with the SAME value it hands `tokio::runtime::Builder::max_blocking_threads`,
/// so the stamp cannot drift from the runtime it describes.
///
/// First write wins; a second stamp is ignored.
pub fn stamp_blocking_pool_size(max_blocking_threads: usize) {
    let _ = BLOCKING_POOL_SIZE.set(max_blocking_threads);
}

/// The blocking pool's configured ceiling, or [`None`] if nothing stamped one.
pub fn blocking_pool_size() -> Option<usize> {
    BLOCKING_POOL_SIZE.get().copied()
}

/// Number of DREAM blocking/offload closures currently running on pool threads.
///
/// This counts the work itself, not the BEAM processes parked waiting for it.
/// Async socket traps therefore do not inflate the gauge, and a cancelled dirty
/// closure remains counted until it actually observes cancellation and returns.
/// Work submitted directly by an embedding host or inside tokio is not included.
pub fn blocking_pool_in_flight() -> usize {
    BLOCKING_POOL_IN_FLIGHT.load(Ordering::Relaxed)
}

/// Run one blocking-pool closure while accounting it as in flight.
///
/// Blocking/offload submission sites call this *inside* their `spawn_blocking`
/// closure. Counting there measures active pool work rather than queued jobs.
/// The guard decrements on ordinary return and unwind.
#[doc(hidden)]
pub fn run_tracked<T>(work: impl FnOnce() -> T) -> T {
    struct InFlightGuard;

    impl Drop for InFlightGuard {
        fn drop(&mut self) {
            let previous = BLOCKING_POOL_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
            debug_assert!(previous > 0, "blocking-pool in-flight counter underflow");
        }
    }

    BLOCKING_POOL_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
    let _guard = InFlightGuard;
    work()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// An unstamped process answers `None` -- the honest "nobody told me". The
    /// BIF turns this into the `unknown` sentinel rather than guessing tokio's
    /// default, because a DREAM binary that did not stamp is precisely a binary
    /// whose runtime DREAM did not build.
    ///
    /// (Stamping is a process-global one-shot, so the positive case is proven
    /// where it actually happens -- the daemon boot -- not by racing a `OnceLock`
    /// against sibling tests in this binary.)
    #[test]
    fn an_unstamped_process_reports_no_pool_size() {
        assert_eq!(
            blocking_pool_size(),
            None,
            "nothing in this test binary builds a DREAM daemon runtime, so no \
             pool size has been stamped"
        );
    }

    #[test]
    fn tracked_work_is_counted_only_while_the_closure_runs() {
        let _lock = counter_lock();
        assert_eq!(blocking_pool_in_flight(), 0);
        let answer = run_tracked(|| {
            assert_eq!(
                blocking_pool_in_flight(),
                1,
                "the running closure occupies one pool worker"
            );
            42
        });
        assert_eq!(answer, 42);
        assert_eq!(
            blocking_pool_in_flight(),
            0,
            "returning from the closure releases the worker count"
        );
    }

    #[test]
    fn tracked_work_releases_the_count_on_unwind() {
        let _lock = counter_lock();
        let result = std::panic::catch_unwind(|| {
            run_tracked(|| panic!("simulated blocking worker panic"));
        });

        assert!(result.is_err());
        assert_eq!(
            blocking_pool_in_flight(),
            0,
            "the RAII guard releases accounting while unwinding"
        );
    }
}
