//! Per-VM counters and last-call baselines for `erlang:statistics/1`.
//!
//! Scheduler threads sharing a VM share one typed owner. Independently-created
//! VMs do not share totals, epochs, or destructive since-last-call baselines.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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

struct UserCpuSeat {
    id: u64,
    metrics: Arc<RuntimeMetrics>,
    sample: fn() -> Option<u64>,
    start_us: Option<u64>,
}

impl UserCpuSeat {
    fn fold_to(&mut self, end_us: Option<u64>) {
        match (self.start_us, end_us) {
            (Some(start), Some(end)) => self.metrics.add_user_cpu_us(end.saturating_sub(start)),
            _ => self.metrics.mark_user_cpu_unavailable(),
        }
        self.start_us = end_us;
    }
}

thread_local! {
    static CURRENT_USER_CPU: std::cell::RefCell<Option<UserCpuSeat>> =
        const { std::cell::RefCell::new(None) };
    // Scope identity only, never a BEAM-visible counter or retained authority.
    static NEXT_USER_CPU_SCOPE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Attribute one synchronous interval to the exact VM metrics owner.
///
/// Both scheduler drives and blocking callbacks use this scope. Nested entry
/// folds and suspends the outer interval; returning or unwinding resumes it
/// after the inner suffix is folded. Sampling is supplied by the runtime and
/// must report current-thread user CPU microseconds, without changing context
/// or panicking, including during unwind settlement.
#[doc(hidden)]
pub struct UserCpuScope {
    id: u64,
    sample: fn() -> Option<u64>,
    previous: Option<UserCpuSeat>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl UserCpuScope {
    /// Open a scope using the runtime's safe user-mode thread sampler.
    ///
    /// # Panics
    ///
    /// Panics if nested scopes use different sampling coordinates or the
    /// thread exhausts its scope identities. Scopes must close in stack order.
    pub fn enter(metrics: Arc<RuntimeMetrics>, sample: fn() -> Option<u64>) -> Self {
        CURRENT_USER_CPU.with(|current| {
            if let Some(outer) = current.borrow().as_ref() {
                assert!(
                    std::ptr::fn_addr_eq(outer.sample, sample),
                    "nested CPU scopes keep one current-thread sampling coordinate"
                );
            }
        });
        let id = NEXT_USER_CPU_SCOPE.with(|next| {
            let id = next
                .get()
                .checked_add(1)
                .expect("CPU scope identity exhausted");
            next.set(id);
            id
        });
        let sampled = sample();
        let previous = CURRENT_USER_CPU.with(|current| {
            let mut slot = current.borrow_mut();
            let mut previous = slot.take();
            if let Some(outer) = previous.as_mut() {
                outer.fold_to(sampled);
                outer.start_us = None;
            }
            if sampled.is_none() {
                metrics.mark_user_cpu_unavailable();
            }
            *slot = Some(UserCpuSeat {
                id,
                metrics,
                sample,
                start_us: sampled,
            });
            previous
        });
        Self {
            id,
            sample,
            previous,
            _thread: std::marker::PhantomData,
        }
    }

    /// Fold the current prefix into the same total before observing its baseline.
    ///
    /// # Panics
    ///
    /// Panics outside a CPU scope or if the query names another VM's owner.
    pub fn charge_current_prefix(metrics: &Arc<RuntimeMetrics>) -> bool {
        let sample = CURRENT_USER_CPU.with(|current| {
            let slot = current.borrow();
            let seat = slot
                .as_ref()
                .expect("runtime statistics retains a CPU scope");
            assert!(
                Arc::ptr_eq(&seat.metrics, metrics),
                "runtime statistics keeps the current VM metrics owner"
            );
            seat.sample
        });
        let sampled = sample();
        CURRENT_USER_CPU.with(|current| {
            let mut slot = current.borrow_mut();
            let seat = slot
                .as_mut()
                .expect("the sampler preserves the current CPU scope");
            seat.fold_to(sampled);
            seat.metrics.user_cpu_available()
        })
    }
}

impl Drop for UserCpuScope {
    fn drop(&mut self) {
        let sampled = (self.sample)();
        CURRENT_USER_CPU.with(|current| {
            let mut slot = current.borrow_mut();
            assert_eq!(
                slot.as_ref().map(|seat| seat.id),
                Some(self.id),
                "CPU scopes close in calling-stack order"
            );
            let mut finished = slot.take().expect("a CPU scope retains its current seat");
            finished.fold_to(sampled);
            if let Some(outer) = self.previous.as_mut() {
                outer.start_us = sampled;
                if sampled.is_none() {
                    outer.metrics.mark_user_cpu_unavailable();
                }
            }
            *slot = self.previous.take();
        });
    }
}

/// The declared kind of an admitted off-scheduler native call.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub enum DirtyWorkKind {
    Cpu,
    Io,
}

/// Queued and executing native work for one declared dirty kind.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DirtyWorkCounts {
    pub queued: u64,
    pub executing: u64,
}

/// One exact dirty-call admission, retired on refusal, completion, or unwind.
#[doc(hidden)]
pub struct DirtyWorkScope {
    metrics: Arc<RuntimeMetrics>,
    index: usize,
    executing: bool,
}

impl DirtyWorkScope {
    /// Transfer this admitted call from its queue to actual worker execution.
    ///
    /// # Panics
    ///
    /// Panics if invoked twice or the executing count overflows.
    pub fn start(&mut self) {
        assert!(!self.executing, "one admitted dirty call starts once");
        let mut counts = self
            .metrics
            .dirty_work
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = &mut counts[self.index];
        let queued = count
            .queued
            .checked_sub(1)
            .expect("an admitted dirty queue seat");
        let executing = count
            .executing
            .checked_add(1)
            .expect("dirty active count overflow");
        count.queued = queued;
        count.executing = executing;
        self.executing = true;
    }
}

impl Drop for DirtyWorkScope {
    fn drop(&mut self) {
        let mut counts = self
            .metrics
            .dirty_work
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = &mut counts[self.index];
        let occupied = if self.executing {
            &mut count.executing
        } else {
            &mut count.queued
        };
        *occupied = occupied
            .checked_sub(1)
            .expect("one exact dirty admission retires once");
    }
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
    dirty_work: Mutex<[DirtyWorkCounts; 2]>,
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
            dirty_work: Mutex::new([DirtyWorkCounts::default(); 2]),
        }
    }

    /// Reserve the actual kind-tagged native queue seat before submission.
    ///
    /// # Panics
    ///
    /// Panics if the count overflows.
    pub fn admit_dirty_work(self: &Arc<Self>, kind: DirtyWorkKind) -> DirtyWorkScope {
        let index = match kind {
            DirtyWorkKind::Cpu => 0,
            DirtyWorkKind::Io => 1,
        };
        let mut counts = self
            .dirty_work
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        counts[index].queued = counts[index]
            .queued
            .checked_add(1)
            .expect("dirty queue count overflow");
        DirtyWorkScope {
            metrics: Arc::clone(self),
            index,
            executing: false,
        }
    }

    /// Read CPU and IO queue and execution counts from their sole VM owner.
    pub fn dirty_work_snapshot(&self) -> [DirtyWorkCounts; 2] {
        *self
            .dirty_work
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
    use super::{RuntimeMetrics, UserCpuScope};
    use std::sync::{Arc, atomic::Ordering};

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

        // Queue ownership is independent of CPU sampling and host pool jobs.
        let queued_vm = Arc::new(RuntimeMetrics::new());
        let isolated_vm = Arc::new(RuntimeMetrics::new());
        let cpu = queued_vm.admit_dirty_work(super::DirtyWorkKind::Cpu);
        assert_eq!(queued_vm.dirty_work_snapshot()[0].queued, 1);
        assert_eq!(isolated_vm.dirty_work_snapshot()[0].queued, 0);
        drop(cpu); // Submission refusal or cancellation before execution.
        assert_eq!(queued_vm.dirty_work_snapshot()[0].queued, 0);
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut io = queued_vm.admit_dirty_work(super::DirtyWorkKind::Io);
            io.start();
            let snapshot = queued_vm.dirty_work_snapshot();
            assert_eq!(snapshot[1].queued, 0);
            assert_eq!(snapshot[1].executing, 1);
            panic!("exercise dirty callback retirement");
        }));
        assert!(unwind.is_err());
        assert_eq!(queued_vm.dirty_work_snapshot()[1].executing, 0);

        // Constructed scalar-clock evidence for ownership partitioning. This
        // is not a physical CPU or OTP timing oracle.
        thread_local! {
            static SCRIPTED_CPU_US: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        }
        fn sample_scripted_cpu() -> Option<u64> {
            Some(SCRIPTED_CPU_US.with(std::cell::Cell::get))
        }
        let parent = Arc::new(RuntimeMetrics::new());
        let child = Arc::new(RuntimeMetrics::new());
        let blocking = crate::blocking_pool::BlockingPoolAccounting::default();
        blocking.install_cpu_observer(Arc::clone(&parent), sample_scripted_cpu);
        SCRIPTED_CPU_US.with(|clock| clock.set(0));
        blocking.run_tracked(|| {
            SCRIPTED_CPU_US.with(|clock| clock.set(10_000));
            assert!(UserCpuScope::charge_current_prefix(&parent));
            assert_eq!(parent.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (10, 10));
            SCRIPTED_CPU_US.with(|clock| clock.set(20_000));
            {
                let _nested = UserCpuScope::enter(Arc::clone(&child), sample_scripted_cpu);
                SCRIPTED_CPU_US.with(|clock| clock.set(30_000));
                assert!(UserCpuScope::charge_current_prefix(&child));
                assert_eq!(child.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (10, 10));
                SCRIPTED_CPU_US.with(|clock| clock.set(40_000));
            }
            SCRIPTED_CPU_US.with(|clock| clock.set(50_000));
            assert!(UserCpuScope::charge_current_prefix(&parent));
            assert_eq!(parent.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (30, 20));
            SCRIPTED_CPU_US.with(|clock| clock.set(60_000));
            assert!(UserCpuScope::charge_current_prefix(&parent));
            assert_eq!(
                parent.observe_runtime(|_| Ok(()), |_| Err::<(), _>("refusal")),
                Err("refusal"),
            );
            SCRIPTED_CPU_US.with(|clock| clock.set(70_000));
            let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _nested = UserCpuScope::enter(Arc::clone(&child), sample_scripted_cpu);
                SCRIPTED_CPU_US.with(|clock| clock.set(80_000));
                panic!("injected nested VM unwind within blocking work");
            }));
            assert!(unwound.is_err());
            SCRIPTED_CPU_US.with(|clock| clock.set(90_000));
        });
        assert_eq!(blocking.in_flight(), 0);
        assert_eq!(parent.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (60, 30));
        assert_eq!(child.observe_runtime(Ok::<_, ()>, Ok).unwrap(), (30, 20));
        assert_eq!(
            parent.user_cpu_us.load(Ordering::Relaxed) + child.user_cpu_us.load(Ordering::Relaxed),
            90_000,
            "nested work partitions the one thread interval without overlap",
        );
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
