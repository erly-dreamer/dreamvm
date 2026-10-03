//! Per-VM counters and last-call baselines for `erlang:statistics/1`.
//!
//! Scheduler threads sharing a VM share one typed owner. Independently-created
//! VMs do not share totals, epochs, or destructive since-last-call baselines.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

#[derive(Debug, Default)]
struct LastCalls {
    wall_clock_ms: u64,
    reductions: u64,
    exact_reductions: u64,
    runtime_ms: u64,
}

#[derive(Clone, Copy)]
enum Observation {
    WallClock,
    Reductions,
    ExactReductions(u64),
    Runtime,
}

/// VM-lifetime runtime statistics.
#[derive(Debug)]
pub struct RuntimeMetrics {
    started_at: Instant,
    reductions: AtomicU64,
    user_cpu_us: AtomicU64,
    user_cpu_available: AtomicBool,
    context_switches: AtomicU64,
    last: Mutex<LastCalls>,
}

impl RuntimeMetrics {
    /// Start a fresh VM metrics epoch with zero counters and baselines.
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            reductions: AtomicU64::new(0),
            user_cpu_us: AtomicU64::new(0),
            user_cpu_available: AtomicBool::new(true),
            context_switches: AtomicU64::new(0),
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

    /// Fold actual user-mode CPU spent by one completed VM scheduling slot.
    pub fn add_user_cpu_us(&self, elapsed_us: u64) {
        self.user_cpu_us.fetch_add(elapsed_us, Ordering::Relaxed);
    }

    /// Mark user CPU unavailable when the host cannot supply a thread sample.
    pub fn mark_user_cpu_unavailable(&self) {
        self.user_cpu_available.store(false, Ordering::Relaxed);
    }

    /// Whether all completed slots have supplied user CPU samples.
    #[must_use]
    pub fn user_cpu_available(&self) -> bool {
        self.user_cpu_available.load(Ordering::Relaxed)
    }

    /// Count one actual opened scheduling slot.
    pub fn add_context_switch(&self) {
        self.context_switches.fetch_add(1, Ordering::Relaxed);
    }

    /// Actual opened scheduling slots across this VM's scheduler homes.
    #[must_use]
    pub fn context_switches(&self) -> u64 {
        self.context_switches.load(Ordering::Relaxed)
    }

    /// Prepare sampled VM user CPU milliseconds, then commit its baseline.
    ///
    /// # Errors
    ///
    /// Returns either callback's error without committing the runtime baseline.
    pub fn observe_runtime<C, T, E>(
        &self,
        prepare: impl FnMut((u64, u64)) -> Result<C, E>,
        install: impl FnOnce(C) -> Result<T, E>,
    ) -> Result<T, E> {
        self.observe(Observation::Runtime, prepare, install)
    }

    /// Reductions folded into the VM total at completed accounting boundaries.
    #[inline]
    pub fn reductions_total(&self) -> u64 {
        self.reductions.load(Ordering::Relaxed)
    }

    /// `{Total, SinceLastCall}` for the schedule-out-based counter.
    pub fn reductions(&self) -> (u64, u64) {
        self.observe_reductions(Ok::<_, std::convert::Infallible>, Ok)
            .unwrap_or_else(|never| match never {})
    }

    /// Prepare without a metrics lock, then install and commit the baseline.
    ///
    /// Preparation may allocate, retire resources, or reenter these metrics.
    /// If another observation changes the baseline, preparation repeats with
    /// the current delta. The final synchronous installation must not reenter
    /// metrics or invoke callbacks. A rejection preserves the baseline.
    ///
    /// # Errors
    ///
    /// Returns the preparation or installation callback's error unchanged,
    /// without committing the observed baseline.
    pub fn observe_reductions<C, T, E>(
        &self,
        prepare: impl FnMut((u64, u64)) -> Result<C, E>,
        install: impl FnOnce(C) -> Result<T, E>,
    ) -> Result<T, E> {
        self.observe(Observation::Reductions, prepare, install)
    }

    /// `{Total, SinceLastCall}` for the exact counter. `in_flight` is the
    /// caller's work in its current, not-yet-folded slot.
    pub fn exact_reductions(&self, in_flight: u64) -> (u64, u64) {
        self.observe_exact_reductions(in_flight, Ok::<_, std::convert::Infallible>, Ok)
            .unwrap_or_else(|never| match never {})
    }

    /// Prepare exact reductions before committing the independent baseline.
    ///
    /// `in_flight` is the exact caller's work not yet folded at schedule-out.
    /// Preparation follows [`Self::observe_reductions`]; only successful
    /// synchronous result installation changes the baseline.
    ///
    /// # Errors
    ///
    /// Returns a preparation or installation error without changing the baseline.
    pub fn observe_exact_reductions<C, T, E>(
        &self,
        in_flight: u64,
        prepare: impl FnMut((u64, u64)) -> Result<C, E>,
        install: impl FnOnce(C) -> Result<T, E>,
    ) -> Result<T, E> {
        self.observe(Observation::ExactReductions(in_flight), prepare, install)
    }

    /// `{Total, SinceLastCall}` milliseconds since this VM was created.
    pub fn wall_clock(&self) -> (u64, u64) {
        self.observe_wall_clock(Ok::<_, std::convert::Infallible>, Ok)
            .unwrap_or_else(|never| match never {})
    }

    /// Prepare an elapsed-time result, then install and commit its baseline.
    ///
    /// Preparation follows the unlocked retry contract of
    /// [`Self::observe_reductions`]; only final installation holds the lock.
    ///
    /// # Errors
    ///
    /// Returns the preparation or installation callback's error unchanged,
    /// without committing the observed baseline.
    pub fn observe_wall_clock<C, T, E>(
        &self,
        prepare: impl FnMut((u64, u64)) -> Result<C, E>,
        install: impl FnOnce(C) -> Result<T, E>,
    ) -> Result<T, E> {
        self.observe(Observation::WallClock, prepare, install)
    }

    fn observe<C, T, E>(
        &self,
        observation: Observation,
        mut prepare: impl FnMut((u64, u64)) -> Result<C, E>,
        install: impl FnOnce(C) -> Result<T, E>,
    ) -> Result<T, E> {
        loop {
            let (baseline, total) = {
                let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
                match observation {
                    Observation::WallClock => (
                        last.wall_clock_ms,
                        self.started_at.elapsed().as_millis() as u64,
                    ),
                    Observation::Reductions => (last.reductions, self.reductions_total()),
                    Observation::Runtime => (
                        last.runtime_ms,
                        self.user_cpu_us.load(Ordering::Relaxed) / 1_000,
                    ),
                    Observation::ExactReductions(in_flight) => (
                        last.exact_reductions,
                        self.reductions_total().saturating_add(in_flight),
                    ),
                }
            };
            let prepared = prepare((total, total.saturating_sub(baseline)))?;
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            let current = match observation {
                Observation::WallClock => &mut last.wall_clock_ms,
                Observation::Reductions => &mut last.reductions,
                Observation::ExactReductions(_) => &mut last.exact_reductions,
                Observation::Runtime => &mut last.runtime_ms,
            };
            if *current != baseline {
                // Destroy the abandoned preparation outside the owner lock.
                drop(last);
                drop(prepared);
                continue;
            }
            let result = install(prepared)?;
            *current = total;
            return Ok(result);
        }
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
                a.observe_reductions(|_| Ok(()), |_| Err::<(), _>("destination refusal")),
                Err("destination refusal")
            );
            assert_eq!(a.reductions(), (18, 7));
            assert_eq!(b.reductions(), (3, 0));
            a.add_reductions(2);
            let mut first = true;
            let observed = a.observe_reductions(
                |value| {
                    if first {
                        first = false;
                        assert_eq!(a.reductions(), (20, 2));
                        a.add_reductions(5);
                    }
                    Ok::<_, std::convert::Infallible>(value)
                },
                Ok,
            );
            assert_eq!(observed.unwrap(), (25, 5));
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
    fn sampled_runtime_prefixes_and_refused_results_share_one_total() {
        let metrics = RuntimeMetrics::new();
        // One home publishes its observed prefix before another home asks.
        metrics.add_user_cpu_us(10_000);
        assert_eq!(metrics.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (10, 10));
        std::thread::scope(|scope| {
            scope
                .spawn(|| metrics.add_user_cpu_us(1_000))
                .join()
                .unwrap();
        });
        assert_eq!(metrics.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (11, 1));
        metrics.add_user_cpu_us(2_000);
        assert_eq!(
            metrics.observe_runtime(|_| Ok(()), |_| Err::<(), _>("refusal")),
            Err("refusal")
        );
        assert_eq!(metrics.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (13, 2));
        metrics.add_user_cpu_us(3_000); // The original home's remaining suffix.
        assert_eq!(metrics.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (16, 3));
        metrics.add_context_switch();
        assert_eq!(metrics.context_switches(), 1);
        let other_vm = RuntimeMetrics::new();
        assert_eq!(other_vm.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (0, 0));
        assert_eq!(other_vm.context_switches(), 0);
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
                older.observe_wall_clock(|_| Ok(()), |_| Err::<(), _>("refusal")),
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
