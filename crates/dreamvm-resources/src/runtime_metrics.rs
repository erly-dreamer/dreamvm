//! Per-VM counters and last-call baselines for `erlang:statistics/1`.
//!
//! Scheduler threads sharing a VM share one typed owner. Independently-created
//! VMs do not share totals, epochs, or destructive since-last-call baselines.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

#[derive(Debug, Default)]
struct LastCalls {
    wall_clock_ms: u64,
    reductions: u64,
    exact_reductions: u64,
}

/// VM-lifetime runtime statistics.
#[derive(Debug)]
pub struct RuntimeMetrics {
    started_at: Instant,
    reductions: AtomicU64,
    last: Mutex<LastCalls>,
}

impl RuntimeMetrics {
    /// Start a fresh VM metrics epoch with zero counters and baselines.
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            reductions: AtomicU64::new(0),
            last: Mutex::new(LastCalls::default()),
        }
    }

    /// Add reductions completed by interpreter/JIT, GC, or native scheduling.
    #[inline]
    pub fn add_reductions(&self, reductions: u64) {
        if reductions != 0 {
            self.reductions.fetch_add(reductions, Ordering::Relaxed);
        }
    }

    /// Reductions folded into the VM total at completed accounting boundaries.
    #[inline]
    pub fn reductions_total(&self) -> u64 {
        self.reductions.load(Ordering::Relaxed)
    }

    /// `{Total, SinceLastCall}` for the schedule-out-based counter.
    pub fn reductions(&self) -> (u64, u64) {
        self.observe_reductions(|value| Ok::<_, std::convert::Infallible>(value))
            .unwrap_or_else(|never| match never {})
    }

    /// Install a folded-reduction observation before committing its baseline.
    ///
    /// The synchronous destination operation must not reenter these metrics.
    /// A rejected destination leaves the since-last-call baseline unchanged.
    pub fn observe_reductions<T, E>(
        &self,
        install: impl FnOnce((u64, u64)) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let total = self.reductions_total();
        let result = install((total, total.saturating_sub(last.reductions)))?;
        last.reductions = total;
        Ok(result)
    }

    /// `{Total, SinceLastCall}` for the exact counter. `in_flight` is the
    /// caller's work in its current, not-yet-folded slot.
    pub fn exact_reductions(&self, in_flight: u64) -> (u64, u64) {
        let total = self.reductions_total().saturating_add(in_flight);
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let delta = total.saturating_sub(last.exact_reductions);
        last.exact_reductions = total;
        (total, delta)
    }

    /// `{Total, SinceLastCall}` milliseconds since this VM was created.
    pub fn wall_clock(&self) -> (u64, u64) {
        self.observe_wall_clock(|value| Ok::<_, std::convert::Infallible>(value))
            .unwrap_or_else(|never| match never {})
    }

    /// Install an elapsed-time observation before committing its baseline.
    ///
    /// The synchronous destination operation must not reenter these metrics.
    /// A rejected destination leaves the since-last-call baseline unchanged.
    pub fn observe_wall_clock<T, E>(
        &self,
        install: impl FnOnce((u64, u64)) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let total = self.started_at.elapsed().as_millis() as u64;
        let result = install((total, total.saturating_sub(last.wall_clock_ms)))?;
        last.wall_clock_ms = total;
        Ok(result)
    }
}

impl Default for RuntimeMetrics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::RuntimeMetrics;

    #[test]
    fn alternating_vms_and_recreation_do_not_share_totals_or_baselines() {
        {
            let a = RuntimeMetrics::new();
            let b = RuntimeMetrics::new();
            a.add_reductions(11);
            b.add_reductions(3);
            assert_eq!(a.reductions(), (11, 11));
            assert_eq!(b.reductions(), (3, 3));
            a.add_reductions(7);
            assert_eq!(
                a.observe_reductions(|_| Err::<(), _>("destination refusal")),
                Err("destination refusal")
            );
            assert_eq!(a.reductions(), (18, 7));
            assert_eq!(b.reductions(), (3, 0));
        }
        let recreated = RuntimeMetrics::new();
        assert_eq!(recreated.reductions(), (0, 0));
        assert_eq!(recreated.exact_reductions(5), (5, 5));
    }

    #[test]
    fn exact_has_an_independent_baseline_and_counts_caller_in_flight() {
        let metrics = RuntimeMetrics::new();
        metrics.add_reductions(20);
        assert_eq!(metrics.reductions(), (20, 20));
        assert_eq!(metrics.exact_reductions(4), (24, 24));
        assert_eq!(metrics.reductions(), (20, 0));
        assert_eq!(metrics.exact_reductions(7), (27, 3));
    }

    #[test]
    fn wall_epochs_and_baselines_are_per_vm() {
        let older_wall_total = {
            let older = RuntimeMetrics::new();
            std::thread::sleep(std::time::Duration::from_millis(10));
            let newer = RuntimeMetrics::new();

            let older_wall = older.wall_clock();
            let newer_wall = newer.wall_clock();
            assert_eq!(older_wall.0, older_wall.1, "first wall delta is total");
            assert_eq!(newer_wall.0, newer_wall.1, "first wall delta is total");
            assert!(
                older_wall.0 >= 5,
                "older VM must retain its own start epoch"
            );
            assert!(older_wall.0 >= newer_wall.0);

            assert_eq!(
                older.observe_wall_clock(|_| Err::<(), _>("refusal")),
                Err("refusal")
            );
            let next_wall = older.wall_clock();
            assert_eq!(next_wall.1, next_wall.0 - older_wall.0);
            older_wall.0
        };
        let recreated = RuntimeMetrics::new();
        let recreated_wall = recreated.wall_clock();
        assert_eq!(recreated_wall.0, recreated_wall.1);
        assert!(
            recreated_wall.0 < older_wall_total,
            "recreation starts a fresh epoch"
        );
    }
}
