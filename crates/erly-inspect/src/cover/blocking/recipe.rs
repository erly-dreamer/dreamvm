//! Coverage session recipes.
//!
//! Provides `CoverSession::between` (closure-scoped coverage) and
//! `CoverageWatcher` (interval-driven snapshots).

use std::time::{Duration, Instant};

use crate::deps::erly_erldist::Adapter;

use crate::cover::blocking::error::CoverClientError;
use crate::cover::blocking::session::CoverSession;
use crate::cover::blocking::types::{CoverConfig, CoverageSnapshot};

impl<'a, A: Adapter> CoverSession<'a, A> {
    /// Measure coverage during a closure: begin + run + snapshot + end.
    ///
    /// Cleanup runs even if the closure panics (via `catch_unwind`). The
    /// panic is re-raised after cleanup completes.
    ///
    /// Returns `(closure_result, snapshot)` where the snapshot reflects
    /// coverage accumulated during the closure's execution.
    ///
    /// # Note on closure signature
    ///
    /// The closure is `FnOnce() -> R` rather than `FnOnce(&mut A) -> R`.
    /// The session holds the adapter borrow for its lifetime; handing a
    /// second `&mut A` into the closure would require aliased mutable
    /// borrows. Callers that need adapter access during the measured
    /// window should use `begin` + `end` directly.
    pub fn between<F, R>(
        rpc: &'a mut crate::deps::erly_rpc::Rpc,
        adapter: &'a mut A,
        config: CoverConfig,
        timeout: Duration,
        f: F,
    ) -> Result<(R, CoverageSnapshot), CoverClientError>
    where
        F: FnOnce() -> R,
    {
        // Box the closure so it can be moved into `catch_unwind` without
        // needing `F: UnwindSafe` (we mark the whole thing AssertUnwindSafe).
        let session = CoverSession::begin(rpc, adapter, config, timeout)?;
        between_inner(session, f, timeout)
    }

    /// Start an interval-driven watcher. Consumes the session.
    pub fn watch(self, interval: Duration) -> CoverageWatcher<'a, A> {
        CoverageWatcher {
            session: self,
            interval,
            last_tick: Instant::now(),
        }
    }
}

fn between_inner<'a, A, F, R>(
    session: CoverSession<'a, A>,
    f: F,
    timeout: Duration,
) -> Result<(R, CoverageSnapshot), CoverClientError>
where
    A: Adapter,
    F: FnOnce() -> R,
{
    use std::panic::{self, AssertUnwindSafe};

    // `f` is the user's closure. `session` lives independently outside the
    // catch_unwind block; there is no overlap in capture.
    let result_or_panic = panic::catch_unwind(AssertUnwindSafe(f));

    match result_or_panic {
        Ok(r) => {
            let snap = session.end(timeout)?;
            Ok((r, snap))
        }
        Err(payload) => {
            // Best-effort cleanup; ignore errors so the panic propagates.
            let _ = session.end(timeout);
            panic::resume_unwind(payload);
        }
    }
}

// ---------------------------------------------------------------------------
// CoverageWatcher
// ---------------------------------------------------------------------------

/// An interval-driven coverage watcher.
///
/// Yields snapshots at `interval`-spaced ticks. Created by
/// [`CoverSession::watch`].
pub struct CoverageWatcher<'a, A: Adapter> {
    session: CoverSession<'a, A>,
    interval: Duration,
    last_tick: Instant,
}

impl<'a, A: Adapter> CoverageWatcher<'a, A> {
    /// Block until the next interval elapses, then return a snapshot.
    ///
    /// If `timeout` elapses before the next interval, returns a snapshot
    /// immediately.
    pub fn next_snapshot(
        &mut self,
        timeout: Duration,
    ) -> Result<CoverageSnapshot, CoverClientError> {
        let wait = wait_for_next_tick(self.last_tick.elapsed(), self.interval, timeout);
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        self.last_tick = Instant::now();
        self.session.snapshot(timeout)
    }

    /// Stop the watcher and run end-of-session cleanup. Returns a final
    /// snapshot.
    pub fn end(self, timeout: Duration) -> Result<CoverageSnapshot, CoverClientError> {
        self.session.end(timeout)
    }
}

/// How long to sleep before the next interval tick: the interval's
/// remainder after `elapsed`, clamped to `timeout`. Computed with
/// saturating subtraction so an interval beyond `Duration`'s useful range
/// (or any huge value) simply waits the full clamp instead of panicking
/// on an `Instant` addition.
fn wait_for_next_tick(elapsed: Duration, interval: Duration, timeout: Duration) -> Duration {
    interval.saturating_sub(elapsed).min(timeout)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::wait_for_next_tick;

    #[test]
    fn huge_interval_waits_the_full_timeout() {
        // An interval whose Instant addition would overflow still waits
        // the documented clamp: the tick is far in the future, not due.
        assert_eq!(
            wait_for_next_tick(
                Duration::ZERO,
                Duration::from_secs(u64::MAX),
                Duration::from_secs(1)
            ),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn pending_interval_waits_up_to_timeout() {
        // A pending tick waits its remainder, clamped to the timeout.
        assert_eq!(
            wait_for_next_tick(
                Duration::ZERO,
                Duration::from_millis(50),
                Duration::from_secs(5)
            ),
            Duration::from_millis(50)
        );
        assert_eq!(
            wait_for_next_tick(
                Duration::ZERO,
                Duration::from_secs(60),
                Duration::from_millis(10)
            ),
            Duration::from_millis(10)
        );
        // A tick due now (or an elapsed past the interval) does not wait.
        assert_eq!(
            wait_for_next_tick(
                Duration::from_secs(60),
                Duration::from_secs(50),
                Duration::from_secs(5)
            ),
            Duration::ZERO
        );
    }
}
